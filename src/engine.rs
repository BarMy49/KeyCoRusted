use std::{collections::BTreeMap, io::{Read, Write}, path::PathBuf, sync::mpsc::{self, Receiver, Sender}, thread, time::{Duration, Instant}};

use serde_json::{Value, json};
use serialport::{ClearBuffer, SerialPort};

use crate::{
    actions::{Action, ActionRunner, ACTION_DISCORD, ACTION_DISABLED, ACTION_TOGGLE, DISPLAY_IMAGE, DISPLAY_MEDIA, DISPLAY_NONE, DISPLAY_TEXT, DISPLAY_VOLUME, discord_toggle_state, discord_voice_fields, display_lines_from_value, event_id_from_message},
    discord::DiscordSession,
    protocol,
    splash::{self, SplashConfig, SPLASH_MODE_CLOCK, SPLASH_MODE_CUSTOM, SPLASH_MODE_STATIC, SPLASH_MODE_TEXT},
    store::{ActionStore, AppSettings, PresenceSettings},
    system,
};

#[derive(Clone, Debug)]
pub struct PortInfo {
    pub device: String,
    pub label: String,
}

#[derive(Clone, Debug)]
pub enum UiEvent {
    Status { text: String, connected: bool, port: Option<String> },
    Log(String),
    KeyState { key: i64, pressed: bool },
    EncoderState { direction: Option<String>, pressed: Option<bool> },
    DisplayLines(Vec<String>),
    DisplayBuffer(Vec<u8>),
    Ports { ports: Vec<PortInfo>, preferred_port: Option<String> },
    Actions(BTreeMap<String, Action>),
    ToggleState { event_id: String, state: bool },
}

pub enum EngineCommand {
    Connect(Option<String>),
    ToggleConnection(Option<String>),
    RefreshPorts,
    SetAutoReconnect(bool),
    SetAction(String, Action),
    ClearAction(String),
    RunAction(Action),
    SendText(Vec<String>),
    SystemStatusReady(Vec<String>),
    SetSplash(SplashConfig),
    SaveSplash(Vec<u8>),
    SendBuffer(Vec<u8>),
    PreviewSplash,
    ApplyPresence(PresenceSettings),
    Stop,
}

#[derive(Clone)]
pub struct EngineHandle {
    sender: Sender<EngineCommand>,
}

impl EngineHandle {
    pub fn start(data_dir: PathBuf, action_path: PathBuf, initial_port: Option<String>, events: Sender<UiEvent>) -> Self {
        let (sender, receiver) = mpsc::channel();
        let actor_sender = sender.clone();
        thread::Builder::new().name("keycorusted-engine".into()).spawn(move || {
            EngineActor::new(receiver, actor_sender, events, data_dir, action_path, initial_port).run();
        }).expect("failed to start device engine");
        Self { sender }
    }

    pub fn send(&self, command: EngineCommand) {
        let _ = self.sender.send(command);
    }

    pub fn stop(&self) {
        let _ = self.sender.send(EngineCommand::Stop);
    }
}

struct EngineActor {
    receiver: Receiver<EngineCommand>,
    sender: Sender<EngineCommand>,
    events: Sender<UiEvent>,
    port: Option<Box<dyn SerialPort>>,
    port_name: Option<String>,
    last_port: Option<String>,
    serial_buffer: Vec<u8>,
    last_rx: Instant,
    next_ping: Instant,
    reconnect_at: Option<Instant>,
    auto_reconnect: bool,
    dev_busy: bool,
    ready_status: Option<String>,
    store: ActionStore,
    splash_config: SplashConfig,
    data_dir: PathBuf,
    in_splash_mode: bool,
    next_splash: Option<Instant>,
    discord: Option<DiscordSession>,
    presence_settings: PresenceSettings,
    last_status_line: String,
    session_start: i64,
}

impl EngineActor {
    fn new(receiver: Receiver<EngineCommand>, sender: Sender<EngineCommand>, events: Sender<UiEvent>, data_dir: PathBuf, action_path: PathBuf, initial_port: Option<String>) -> Self {
        let store = ActionStore::load(action_path);
        let splash_config = splash::load_config(&data_dir.join("splash_config.json"));
        let app_settings = AppSettings::load(&data_dir.join("settings.json"));
        let engine = Self {
            receiver,
            sender,
            events,
            port: None,
            port_name: None,
            last_port: initial_port.or(app_settings.port),
            serial_buffer: Vec::new(),
            last_rx: Instant::now(),
            next_ping: Instant::now(),
            reconnect_at: None,
            auto_reconnect: app_settings.connect_on_start,
            dev_busy: false,
            ready_status: None,
            store,
            splash_config,
            data_dir,
            in_splash_mode: false,
            next_splash: None,
            discord: None,
            presence_settings: app_settings.presence,
            last_status_line: String::new(),
            session_start: chrono::Local::now().timestamp(),
        };
        let _ = engine.events.send(UiEvent::Actions(engine.store.actions.clone()));
        engine
    }

    fn run(mut self) {
        let _ = self.events.send(UiEvent::Status { text: "Disconnected".into(), connected: false, port: None });
        self.apply_presence(self.presence_settings.clone());
        loop {
            while let Ok(command) = self.receiver.try_recv() {
                if matches!(command, EngineCommand::Stop) {
                    self.disconnect(false);
                    self.clear_presence_activity();
                    self.discord = None;
                    return;
                }
                self.handle_command(command);
            }
            self.poll_serial();
            self.tick_timers();
            self.tick_discord();
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn handle_command(&mut self, command: EngineCommand) {
        match command {
            EngineCommand::Connect(port) => self.connect(port),
            EngineCommand::ToggleConnection(port) => {
                if self.port.is_some() { self.disconnect(true); } else { self.connect(port); }
            }
            EngineCommand::RefreshPorts => self.refresh_ports(),
            EngineCommand::SetAutoReconnect(enabled) => {
                self.auto_reconnect = enabled;
                if !enabled { self.reconnect_at = None; }
                else if self.port.is_none() && self.last_port.is_some() { self.schedule_reconnect(); }
            }
            EngineCommand::SetAction(event_id, action) => {
                if let Err(error) = self.store.set(event_id.clone(), action) { self.log(format!("Failed to save action: {error}")); }
                self.emit_actions();
            }
            EngineCommand::ClearAction(event_id) => {
                if let Err(error) = self.store.clear(&event_id) { self.log(format!("Failed to clear action: {error}")); }
                self.emit_actions();
            }
            EngineCommand::RunAction(action) => self.run_action(action),
            EngineCommand::SendText(lines) => self.display_from_action(lines),
            EngineCommand::SystemStatusReady(lines) => self.complete_system_status(lines),
            EngineCommand::SetSplash(config) => {
                self.splash_config = config.normalized();
                if let Err(error) = splash::save_config(&self.data_dir.join("splash_config.json"), &self.splash_config) { self.log(format!("Failed to save splash config: {error}")); }
            }
            EngineCommand::SaveSplash(buffer) => {
                if let Err(error) = splash::save_buffer(&self.data_dir.join("splash.bin"), &buffer) { self.log(format!("Failed to save splash image: {error}")); }
            }
            EngineCommand::SendBuffer(buffer) => self.send_buffer(buffer),
            EngineCommand::PreviewSplash => { self.send_splash(); }
            EngineCommand::ApplyPresence(settings) => self.apply_presence(settings),
            EngineCommand::Stop => self.disconnect(false),
        }
    }

    fn connect(&mut self, requested_port: Option<String>) {
        if self.port.is_some() { self.disconnect(false); }
        self.reconnect_at = None;
        let selected = requested_port.filter(|port| !port.trim().is_empty()).or_else(|| self.last_port.clone()).or_else(Self::autodetect_port);
        let Some(selected) = selected else {
            self.log("No serial port selected and autodetect found nothing".into());
            let _ = self.events.send(UiEvent::Status { text: "No serial port selected".into(), connected: false, port: None });
            return;
        };
        self.last_port = Some(selected.clone());
        let _ = self.events.send(UiEvent::Status { text: "Connecting...".into(), connected: false, port: None });
        match serialport::new(&selected, 115_200).timeout(Duration::from_millis(5)).open() {
            Ok(port) => {
                let _ = port.clear(ClearBuffer::Input);
                self.port = Some(port);
                self.port_name = Some(selected.clone());
                self.last_rx = Instant::now();
                self.next_ping = Instant::now();
                self.ready_status = None;
                self.dev_busy = false;
                let _ = self.events.send(UiEvent::Status { text: format!("Connected to {selected}"), connected: true, port: Some(selected.clone()) });
                self.log(format!("Connected to {selected}"));
                self.send_json(&protocol::build_ping());
                self.arm_splash_timer();
                self.update_presence_activity();
            }
            Err(error) => {
                self.log(format!("Connection failed: {error}"));
                let _ = self.events.send(UiEvent::Status { text: "Disconnected".into(), connected: false, port: None });
                self.schedule_reconnect();
            }
        }
    }

    fn disconnect(&mut self, report: bool) {
        let clear_presence = report || self.port.is_some();
        self.reconnect_at = None;
        self.next_splash = None;
        self.in_splash_mode = false;
        if let Some(port) = self.port.as_mut() {
            let _ = port.write_all(&protocol::encode_command(&json!({"type":"disconnect"})));
            let _ = port.flush();
        }
        self.port = None;
        self.port_name = None;
        self.dev_busy = false;
        if report {
            let _ = self.events.send(UiEvent::Status { text: "Disconnected".into(), connected: false, port: None });
            self.log("Disconnected".into());
        }
        if clear_presence { self.clear_presence_activity(); }
    }

    fn schedule_reconnect(&mut self) {
        if self.auto_reconnect && self.last_port.is_some() && self.port.is_none() && self.reconnect_at.is_none() {
            self.reconnect_at = Some(Instant::now() + Duration::from_secs(5));
        }
    }

    fn refresh_ports(&mut self) {
        let ports = match serialport::available_ports() {
            Ok(ports) => ports.into_iter().map(|port| PortInfo { device: port.port_name.clone(), label: format!("{} - {:?}", port.port_name, port.port_type) }).collect::<Vec<_>>(),
            Err(error) => {
                self.log(format!("Serial port scan failed: {error}"));
                Vec::new()
            }
        };
        for port in &ports { self.log(port.label.clone()); }
        if self.last_port.as_deref().unwrap_or("").is_empty() {
            self.last_port = Self::autodetect_port().or_else(|| ports.first().map(|port| port.device.clone()));
        }
        let _ = self.events.send(UiEvent::Ports { ports, preferred_port: self.last_port.clone() });
    }

    fn autodetect_port() -> Option<String> {
        let ports = serialport::available_ports().ok()?;
        for port in &ports {
            let description = format!("{} {:?}", port.port_name, port.port_type).to_ascii_lowercase();
            if ["pico", "rp2040", "micropython", "circuitpython", "usb serial device"].iter().any(|hint| description.contains(hint)) {
                return Some(port.port_name.clone());
            }
        }
        (ports.len() == 1).then(|| ports[0].port_name.clone())
    }

    fn poll_serial(&mut self) {
        let Some(port) = self.port.as_mut() else { return; };
        let mut bytes = [0u8; 1024];
        match port.read(&mut bytes) {
            Ok(count) if count > 0 => {
                self.last_rx = Instant::now();
                self.serial_buffer.extend_from_slice(&bytes[..count]);
                while let Some(newline) = self.serial_buffer.iter().position(|byte| *byte == b'\n') {
                    let line = self.serial_buffer.drain(..=newline).collect::<Vec<_>>();
                    let message = protocol::parse_serial_line(&line);
                    self.handle_message(message);
                }
                if self.serial_buffer.len() > 16_384 { self.serial_buffer.clear(); }
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut || error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => {
                self.log(format!("Connection error: {error}"));
                self.port = None;
                self.port_name = None;
                self.dev_busy = false;
                let _ = self.events.send(UiEvent::Status { text: "Disconnected".into(), connected: false, port: None });
                self.schedule_reconnect();
            }
        }
    }

    fn handle_message(&mut self, message: Value) {
        match message["type"].as_str().unwrap_or("") {
            "hello" => {
                let ready = if message.pointer("/display/ready").and_then(Value::as_bool).unwrap_or(false) { "ready" } else { "not ready" };
                self.ready_status = Some(format!("Connected, display {ready}"));
                if !self.dev_busy { let _ = self.events.send(UiEvent::Status { text: self.ready_status.clone().unwrap_or_default(), connected: true, port: self.port_name.clone() }); }
                self.log(message.to_string());
            }
            "key" => {
                self.arm_splash_timer();
                self.exit_splash_mode();
                let key = message["key"].as_i64().unwrap_or(0);
                let pressed = message["event"].as_str() == Some("down");
                let _ = self.events.send(UiEvent::KeyState { key, pressed });
                self.run_event_action(&message);
            }
            "encoder" => {
                self.arm_splash_timer();
                self.exit_splash_mode();
                match message["event"].as_str().unwrap_or("") {
                    "turn" => {
                        let delta = message["delta"].as_i64().unwrap_or(0);
                        let direction = (delta != 0).then(|| if delta > 0 { "cw".into() } else { "ccw".into() });
                        let _ = self.events.send(UiEvent::EncoderState { direction, pressed: None });
                    }
                    "button_down" | "button_up" => {
                        let pressed = message["pressed"].as_bool().unwrap_or(message["event"] == "button_down");
                        let _ = self.events.send(UiEvent::EncoderState { direction: None, pressed: Some(pressed) });
                    }
                    _ => {}
                }
                self.run_event_action(&message);
            }
            "ack" => self.log(format!("ACK {}", message["result"].as_str().unwrap_or(""))),
            "error" => self.log(format!("ERROR {}: {}", message["where"].as_str().unwrap_or(""), message["message"].as_str().unwrap_or(""))),
            "pong" | "empty" => {}
            "mode" => match message["state"].as_str().unwrap_or("") {
                "secret" => {
                    self.dev_busy = true;
                    let _ = self.events.send(UiEvent::Status { text: "Game mode active - keypad offline".into(), connected: false, port: None });
                    self.log("Keypad entered game mode (K1 held)".into());
                }
                "normal" => {
                    self.dev_busy = false;
                    let text = self.ready_status.clone().unwrap_or_else(|| format!("Connected to {}", self.port_name.as_deref().unwrap_or("device")));
                    let _ = self.events.send(UiEvent::Status { text, connected: true, port: self.port_name.clone() });
                    self.log("Keypad returned to normal mode".into());
                }
                _ => {}
            },
            _ => self.log(message.get("message").and_then(Value::as_str).map(str::to_owned).unwrap_or_else(|| message.to_string())),
        }
    }

    fn run_event_action(&mut self, message: &Value) {
        let Some(event_id) = event_id_from_message(message) else { return; };
        let action = self.store.get(&event_id);
        if !action.enabled() { return; }
        match action.kind.as_str() {
            ACTION_DISCORD => self.run_discord_action(&event_id, action),
            ACTION_TOGGLE => self.run_toggle_action(&event_id, action),
            _ => self.run_regular_action(action),
        }
    }

    fn run_toggle_action(&mut self, event_id: &str, mut action: Action) {
        match self.store.toggle_state(event_id) {
            Ok(new_state) => {
                action.state = new_state;
                let _ = self.events.send(UiEvent::ToggleState { event_id: event_id.into(), state: new_state });
                self.emit_actions();
            }
            Err(error) => self.log(format!("Failed to save toggle state: {error}")),
        }
        let branch = if action.state { action.action_on.clone() } else { action.action_off.clone() };
        self.run_action_string_async(branch);
        let image = if action.state { action.image_on } else { action.image_off };
        if !image.trim().is_empty() { self.send_image(&image); }
    }

    fn run_discord_action(&mut self, event_id: &str, mut action: Action) {
        let value = action.value.trim().to_owned();
        let snapshot = self.discord.as_ref().map(|client| client.voice_settings.clone()).unwrap_or_else(|| json!({}));
        let fields = discord_voice_fields(&value, &snapshot);
        if matches!(value.as_str(), "discord-mute" | "discord-deafen" | "discord-agc" | "discord-echo" | "discord-noise" | "discord-qos" | "discord-silence" | "discord-ptt") {
            let state = discord_toggle_state(&value, &fields).unwrap_or(!action.state);
            action.state = state;
            if let Err(error) = self.store.set(event_id.into(), action.clone()) { self.log(format!("Failed to save Discord toggle: {error}")); }
            let _ = self.events.send(UiEvent::ToggleState { event_id: event_id.into(), state });
            self.emit_actions();
            let image = if state { &action.image_on } else { &action.image_off };
            if !image.trim().is_empty() { self.send_image(image); }
        }
        if !fields.as_object().is_some_and(serde_json::Map::is_empty) {
            if let Some(discord) = self.discord.as_mut() {
                if let Err(error) = discord.set_voice_settings(fields) { self.log(format!("Discord voice action failed: {error}")); }
            }
        }
        self.update_presence_activity();
    }

    fn run_regular_action(&mut self, action: Action) {
        if action.kind != ACTION_DISABLED && !action.value.trim().is_empty() {
            self.run_action_async(action.clone());
        }
        let display = if action.display == DISPLAY_NONE { Action::default_display_for_kind(&action.kind) } else { &action.display };
        self.apply_display(display, &action.display_value);
    }

    fn run_action(&mut self, action: Action) {
        if !action.enabled() { return; }
        if action.kind == ACTION_DISCORD {
            let fields = self.discord.as_ref().map(|client| discord_voice_fields(action.value.trim(), &client.voice_settings)).unwrap_or_else(|| json!({}));
            if let Some(discord) = self.discord.as_mut() {
                if !fields.as_object().is_some_and(serde_json::Map::is_empty) {
                    if let Err(error) = discord.set_voice_settings(fields) { self.log(format!("Discord voice action failed: {error}")); }
                }
            }
        } else {
            self.run_action_async(action.clone());
        }
        let display = if action.display == DISPLAY_NONE { Action::default_display_for_kind(&action.kind) } else { &action.display };
        self.apply_display(display, &action.display_value);
    }

    fn run_action_async(&self, action: Action) {
        let sender = self.sender.clone();
        let events = self.events.clone();
        thread::spawn(move || {
            let result = ActionRunner::run(&action, &mut |lines| { let _ = sender.send(EngineCommand::SendText(lines)); });
            if let Err(error) = result { let _ = events.send(UiEvent::Log(format!("ACTION ERROR: {error}"))); }
        });
    }

    fn run_action_string_async(&self, action: String) {
        let sender = self.sender.clone();
        let events = self.events.clone();
        thread::spawn(move || {
            let result = ActionRunner::run_string_action(&action, &mut |lines| { let _ = sender.send(EngineCommand::SendText(lines)); });
            if let Err(error) = result { let _ = events.send(UiEvent::Log(format!("ACTION ERROR: {error}"))); }
        });
    }

    fn apply_display(&mut self, display: &str, value: &str) {
        match display {
            DISPLAY_TEXT => self.send_text(display_lines_from_value(value)),
            DISPLAY_IMAGE => self.send_image(value),
            DISPLAY_VOLUME => self.send_system_status(DISPLAY_VOLUME),
            DISPLAY_MEDIA => self.send_system_status(DISPLAY_MEDIA),
            _ => {}
        }
    }

    fn send_system_status(&mut self, kind: &str) {
        let sender = self.sender.clone();
        let is_media = kind == DISPLAY_MEDIA;
        thread::spawn(move || {
            if is_media { thread::sleep(Duration::from_millis(300)); }
            let lines = if is_media {
                system::media_display_lines(&system::media_status())
            } else {
                system::volume_display_lines(&system::volume_status())
            };
            let _ = sender.send(EngineCommand::SystemStatusReady(lines));
        });
    }

    fn complete_system_status(&mut self, lines: Vec<String>) {
        let lines = if lines.is_empty() { vec![String::new()] } else { lines };
        let _ = self.events.send(UiEvent::DisplayLines(lines.clone()));
        let _ = self.send_json(&protocol::build_display_text(&lines, true));
        self.arm_splash_timer();
        self.last_status_line = lines.join(" ").trim().to_owned();
        self.update_presence_activity();
    }

    fn display_from_action(&mut self, lines: Vec<String>) {
        let lines = self.render_display_lines(lines);
        let lines = if lines.is_empty() { vec![String::new()] } else { lines };
        if self.port.is_some() {
            let _ = self.send_json(&protocol::build_display_text(&lines, true));
        }
        let _ = self.events.send(UiEvent::DisplayLines(lines));
        self.arm_splash_timer();
    }

    fn send_text(&mut self, lines: Vec<String>) {
        let lines = self.render_display_lines(lines);
        let lines = if lines.is_empty() { vec![String::new()] } else { lines };
        if self.send_json(&protocol::build_display_text(&lines, true)) {
            let _ = self.events.send(UiEvent::DisplayLines(lines));
            self.arm_splash_timer();
        }
    }

    fn send_image(&mut self, path: &str) {
        if path.trim().is_empty() { return; }
        match image::open(path).map_err(|error| error.to_string()).and_then(|image| splash::image_to_oled_buffer(&image, true)) {
            Ok(buffer) => self.send_buffer(buffer),
            Err(error) => self.log(format!("Failed to load display image: {error}")),
        }
    }

    fn send_buffer(&mut self, buffer: Vec<u8>) {
        if let Ok(message) = protocol::build_display_image(&buffer) {
            if self.send_json(&message) {
                let _ = self.events.send(UiEvent::DisplayBuffer(buffer));
                self.arm_splash_timer();
            }
        }
    }

    fn send_splash(&mut self) {
        let buffer = match self.splash_config.mode.as_str() {
            SPLASH_MODE_STATIC => splash::load_buffer(&self.data_dir.join("splash.bin")),
            SPLASH_MODE_CLOCK => Some(splash::clock_buffer(&splash::time_info())),
            SPLASH_MODE_TEXT => Some(splash::text_buffer(&splash::clock_lines(&splash::time_info()), self.splash_config.font_size, &self.splash_config.alignment, self.splash_config.line_spacing)),
            SPLASH_MODE_CUSTOM => Some(splash::text_buffer(&splash::render_template(&self.splash_config.template, &splash::time_info()), self.splash_config.font_size, &self.splash_config.alignment, self.splash_config.line_spacing)),
            _ => None,
        };
        if let Some(buffer) = buffer {
            let _ = self.events.send(UiEvent::DisplayBuffer(buffer.clone()));
            if let Ok(message) = protocol::build_display_image(&buffer) { let _ = self.send_json(&message); }
        }
    }

    fn render_display_lines(&self, lines: Vec<String>) -> Vec<String> {
        let needs_volume = lines.iter().any(|line| line.contains("{volume}") || line.contains("{mute}"));
        let volume = needs_volume.then(system::volume_status);
        lines.into_iter().map(|mut line| {
            if let Some(status) = &volume {
                if status.available {
                    line = line.replace("{volume}", &status.level.to_string()).replace("{mute}", if status.muted { "MUTE" } else { "" });
                } else {
                    line = line.replace("{volume}", "?").replace("{mute}", "");
                }
            }
            line
        }).collect()
    }

    fn send_json(&mut self, message: &Value) -> bool {
        let Some(port) = self.port.as_mut() else { return false; };
        if let Err(error) = port.write_all(&protocol::encode_command(message)).and_then(|()| port.flush()) {
            self.log(format!("Serial write failed: {error}"));
            false
        } else { true }
    }

    fn arm_splash_timer(&mut self) {
        self.next_splash = Some(Instant::now() + Duration::from_secs_f64(self.splash_config.idle_timeout.max(0.2)));
    }

    fn exit_splash_mode(&mut self) {
        self.in_splash_mode = false;
        self.next_splash = None;
    }

    fn tick_timers(&mut self) {
        if self.port.is_some() && Instant::now() >= self.next_ping {
            let _ = self.send_json(&protocol::build_ping());
            self.next_ping = Instant::now() + Duration::from_millis(50);
            let busy = self.last_rx.elapsed() > Duration::from_millis(2500);
            self.dev_busy = busy;
        }
        if self.reconnect_at.is_some_and(|at| Instant::now() >= at) {
            self.reconnect_at = None;
            if self.auto_reconnect {
                self.log(format!("Retry connecting to {}...", self.last_port.as_deref().unwrap_or("")));
                self.connect(self.last_port.clone());
            }
        }
        if self.next_splash.is_some_and(|at| Instant::now() >= at) {
            self.next_splash = None;
            self.in_splash_mode = true;
            self.send_splash();
            if self.splash_config.mode != SPLASH_MODE_STATIC {
                self.next_splash = Some(Instant::now() + Duration::from_secs_f64(self.splash_config.interval.max(0.2)));
            }
        }
    }

    fn apply_presence(&mut self, settings: PresenceSettings) {
        self.presence_settings = settings;
        let client_id = self.presence_settings.client_id.trim();
        if self.presence_settings.enabled && !client_id.is_empty() {
            if self.discord.as_ref().is_none_or(|client| client.client_id != client_id) {
                self.discord = Some(DiscordSession::new(client_id.to_owned()));
                self.log("Discord presence started".into());
            }
            self.update_presence_activity();
        } else {
            self.discord = None;
        }
    }

    fn tick_discord(&mut self) {
        let Some(client) = self.discord.as_mut() else { return; };
        let (updates, error) = client.tick();
        if let Some(error) = error { self.log(format!("Discord IPC: {error}")); }
        for update in updates {
            self.sync_discord_toggle_states(&update.settings);
            self.update_presence_activity();
        }
    }

    fn sync_discord_toggle_states(&mut self, settings: &Value) {
        let mut changed = false;
        let ids = self.store.actions.keys().cloned().collect::<Vec<_>>();
        for event_id in ids {
            let Some(action) = self.store.actions.get_mut(&event_id) else { continue; };
            let value = action.value.trim();
            if action.kind != ACTION_DISCORD || !matches!(value, "discord-mute" | "discord-deafen" | "discord-agc" | "discord-echo" | "discord-noise" | "discord-qos" | "discord-silence" | "discord-ptt") { continue; }
            let Some(state) = discord_toggle_state(value, settings) else { continue; };
            if action.state != state {
                action.state = state;
                let _ = self.events.send(UiEvent::ToggleState { event_id: event_id.clone(), state });
                changed = true;
            }
        }
        if changed {
            if let Err(error) = self.store.save() { self.log(format!("Failed to save Discord state: {error}")); }
            self.emit_actions();
            self.update_presence_activity();
        }
    }

    fn update_presence_activity(&mut self) {
        let Some(client) = self.discord.as_mut() else { return; };
        let mut parts = Vec::new();
        if self.presence_settings.show_toggles {
            let mute = client.voice_settings.pointer("/mute").and_then(Value::as_bool).unwrap_or(false);
            let deaf = client.voice_settings.pointer("/deaf").and_then(Value::as_bool).unwrap_or(false);
            let mut flags = Vec::new();
            if mute { flags.push("MUTED"); }
            if deaf { flags.push("DEAFENED"); }
            if !flags.is_empty() { parts.push(flags.join(" · ")); }
        }
        if !self.last_status_line.is_empty() && (self.presence_settings.show_volume || self.presence_settings.show_media) {
            parts.push(self.last_status_line.clone());
        }
        let state = parts.join("  |  ");
        let mut activity = json!({"details":"Pico Keypad", "timestamps":{"start":self.session_start}});
        if !state.is_empty() { activity["state"] = json!(state.chars().take(128).collect::<String>()); }
        client.set_activity(Some(activity));
    }

    fn clear_presence_activity(&mut self) {
        if let Some(client) = self.discord.as_mut() { client.set_activity(None); }
    }

    fn emit_actions(&self) { let _ = self.events.send(UiEvent::Actions(self.store.actions.clone())); }
    fn log(&self, text: String) { let _ = self.events.send(UiEvent::Log(text)); }
}
