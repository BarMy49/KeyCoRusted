use std::{
    collections::{BTreeMap, VecDeque},
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::{
    actions::{
        ACTION_DISABLED, ACTION_DISCORD, ACTION_TOGGLE, Action, ActionRunner, DISPLAY_DISCORD,
        DISPLAY_IMAGE, DISPLAY_MEDIA, DISPLAY_NONE, DISPLAY_TEXT, DISPLAY_VOLUME,
        discord_status_lines, discord_status_screen, discord_toggle_state,
        discord_voice_fields_for_steps, discord_voice_state, display_lines_from_value,
        event_id_from_message,
    },
    discord::{AuthState, DiscordSession},
    events::UiEventSender,
    execution::{ActionWorker, Work, WorkerEvent},
    protocol::{self, DeviceInfo},
    splash::{self, SPLASH_MODE_CLOCK, SPLASH_MODE_CUSTOM, SPLASH_MODE_STATIC, SplashConfig},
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
    Status {
        text: String,
        connected: bool,
        port: Option<String>,
    },
    DeviceMode(bool),
    Log(String),
    KeyState {
        key: i64,
        pressed: bool,
    },
    EncoderState {
        direction: Option<String>,
        steps: i64,
        pressed: Option<bool>,
    },
    DisplayLines(Vec<String>),
    DisplayBuffer(Vec<u8>),
    Ports {
        ports: Vec<PortInfo>,
        preferred_port: Option<String>,
    },
    Actions(BTreeMap<String, Action>),
    ToggleState {
        event_id: String,
        state: bool,
    },
    OperationResult {
        operation: String,
        result: Result<(), String>,
    },
    SplashSaved(SplashConfig),
    SplashBufferSaved(Vec<u8>),
    ActionCleared(String),
}

pub enum EngineCommand {
    Connect(Option<String>),
    ToggleConnection(Option<String>),
    RefreshPorts,
    SetAutoReconnect(bool),
    /// Screen language and date format settings, as stored in settings.json.
    SetLocale(String, String),
    SetAction(String, Action),
    ClearAction(String),
    RunAction(Action),
    ActionDisplay(u64, Vec<String>),
    ActionCompleted(u64, Result<(), String>),
    SystemStatusReady(u64, Vec<String>, Option<Vec<u8>>),
    SetSplash(SplashConfig),
    SaveSplash(Vec<u8>),
    SendBuffer(Vec<u8>),
    PreviewSplash,
    ApplyPresence(PresenceSettings),
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceMode {
    Normal,
    Secret,
}

struct PendingKeyOneTap {
    down: Option<Value>,
    up: Option<Value>,
    dispatch_at: Option<Instant>,
}

/// What to show once Discord confirms a Discord action's change.
struct DiscordStatusRequest {
    value: String,
    image_on: String,
    image_off: String,
    deadline: Instant,
}

struct QueuedAction {
    event_id: Option<String>,
    action: Action,
    steps: u64,
}

trait Transport: Read + Write + Send {}
impl<T: Read + Write + Send> Transport for T {}

const KEY_ONE_RELEASE_GRACE: Duration = Duration::from_millis(120);
const MAX_ENCODER_ACTION_STEPS: u64 = 32;
const SECRET_MODE_KEY: i64 = 1;

#[derive(Clone)]
pub struct EngineHandle {
    sender: Sender<EngineCommand>,
    lifetime: Arc<EngineLifetime>,
}

struct EngineLifetime {
    sender: Sender<EngineCommand>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Drop for EngineLifetime {
    fn drop(&mut self) {
        let _ = self.sender.send(EngineCommand::Stop);
        if let Ok(thread) = self.thread.get_mut()
            && let Some(thread) = thread.take()
        {
            let _ = thread.join();
        }
    }
}

impl EngineHandle {
    pub fn start(
        data_dir: PathBuf,
        action_path: PathBuf,
        initial_port: Option<String>,
        events: UiEventSender,
    ) -> Result<Self, String> {
        let (sender, receiver) = mpsc::channel();
        let actor_sender = sender.clone();
        let thread = thread::Builder::new()
            .name("keycorusted-engine".into())
            .spawn(move || {
                EngineActor::new(
                    receiver,
                    actor_sender,
                    events,
                    data_dir,
                    action_path,
                    initial_port,
                )
                .run();
            })
            .map_err(|error| error.to_string())?;
        Ok(Self {
            lifetime: Arc::new(EngineLifetime {
                sender: sender.clone(),
                thread: Mutex::new(Some(thread)),
            }),
            sender,
        })
    }

    pub fn send(&self, command: EngineCommand) {
        let _ = self.sender.send(command);
    }

    pub fn stop(&self) {
        let _ = self.sender.send(EngineCommand::Stop);
    }

    pub fn shutdown(&self) {
        self.stop();
        if let Ok(mut thread) = self.lifetime.thread.lock()
            && let Some(thread) = thread.take()
        {
            let _ = thread.join();
        }
    }
}

struct EngineActor {
    receiver: Receiver<EngineCommand>,
    sender: Sender<EngineCommand>,
    events: UiEventSender,
    port: Option<Box<dyn Transport>>,
    port_name: Option<String>,
    last_port: Option<String>,
    serial_buffer: protocol::LineDecoder,
    last_rx: Instant,
    next_ping: Instant,
    reconnect_at: Option<Instant>,
    auto_reconnect: bool,
    device_responding: bool,
    device_mode: DeviceMode,
    device_info: Option<DeviceInfo>,
    pending_key_one_tap: Option<PendingKeyOneTap>,
    completed_key_one_taps: VecDeque<PendingKeyOneTap>,
    store: ActionStore,
    splash_config: SplashConfig,
    /// (language, date format) settings; "system" parts are resolved from Windows when used.
    locale_settings: (String, String),
    data_dir: PathBuf,
    in_splash_mode: bool,
    next_splash: Option<Instant>,
    /// A Discord action that asked to show its result, and until when to wait for Discord's
    /// confirmation.
    discord_status_request: Option<DiscordStatusRequest>,
    /// Mute and deafen as last confirmed by Discord.
    discord_voice_state: Option<(bool, bool)>,
    discord: Option<DiscordSession>,
    presence_settings: PresenceSettings,
    last_status_line: String,
    session_start: i64,
    actions: VecDeque<QueuedAction>,
    worker: Option<ActionWorker>,
    active_action: Option<(u64, Action)>,
    worker_in_flight: Option<u64>,
    action_sequence: u64,
    display_sequence: u64,
    status_in_flight: bool,
    status_thread: Option<thread::JoinHandle<()>>,
    pending_status: Option<(u64, String)>,
    display_pending: bool,
    next_display: Option<Value>,
    display_deadline: Option<Instant>,
    probe_delay: Duration,
}

impl EngineActor {
    fn new(
        receiver: Receiver<EngineCommand>,
        sender: Sender<EngineCommand>,
        events: UiEventSender,
        data_dir: PathBuf,
        action_path: PathBuf,
        initial_port: Option<String>,
    ) -> Self {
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
            serial_buffer: protocol::LineDecoder::default(),
            last_rx: Instant::now(),
            next_ping: Instant::now(),
            reconnect_at: None,
            auto_reconnect: app_settings.connect_on_start,
            device_responding: false,
            device_mode: DeviceMode::Normal,
            device_info: None,
            pending_key_one_tap: None,
            completed_key_one_taps: VecDeque::new(),
            store,
            splash_config,
            locale_settings: ("system".into(), "system".into()),
            data_dir,
            in_splash_mode: false,
            next_splash: None,
            discord_status_request: None,
            discord_voice_state: None,
            discord: None,
            presence_settings: app_settings.presence,
            last_status_line: String::new(),
            session_start: chrono::Local::now().timestamp(),
            actions: VecDeque::new(),
            worker: None,
            active_action: None,
            worker_in_flight: None,
            action_sequence: 0,
            display_sequence: 0,
            status_in_flight: false,
            status_thread: None,
            pending_status: None,
            display_pending: false,
            next_display: None,
            display_deadline: None,
            probe_delay: Duration::from_secs(1),
        };
        if let Some(error) = &engine.store.load_error {
            engine.log(error.clone());
        }
        if let Err(error) = AppSettings::try_load(&engine.data_dir.join("settings.json")) {
            engine.log(error);
        }
        if let Err(error) = splash::try_load_config(&engine.data_dir.join("splash_config.json")) {
            engine.log(error);
        }
        let _ = engine
            .events
            .send(UiEvent::Actions(engine.store.actions.clone()));
        engine
    }

    fn run(mut self) {
        let _ = self.events.send(UiEvent::Status {
            text: "Disconnected".into(),
            connected: false,
            port: None,
        });
        self.apply_presence(self.presence_settings.clone());
        loop {
            for _ in 0..256 {
                let Ok(command) = self.receiver.try_recv() else {
                    break;
                };
                if matches!(command, EngineCommand::Stop) {
                    self.disconnect(false);
                    self.clear_presence_activity();
                    self.discord = None;
                    self.worker.take();
                    if let Some(worker) = self.status_thread.take() {
                        let _ = worker.join();
                    }
                    return;
                }
                self.handle_command(command);
            }
            self.poll_serial();
            self.tick_timers();
            self.tick_discord();
            self.start_next_action();
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn handle_command(&mut self, command: EngineCommand) {
        match command {
            EngineCommand::Connect(port) => self.connect(port),
            EngineCommand::ToggleConnection(port) => {
                if self.port.is_some() {
                    self.disconnect(true);
                } else {
                    self.connect(port);
                }
            }
            EngineCommand::RefreshPorts => self.refresh_ports(),
            EngineCommand::SetLocale(language, date_format) => {
                self.locale_settings = (language, date_format);
                if self.in_splash_mode {
                    self.send_splash();
                }
            }
            EngineCommand::SetAutoReconnect(enabled) => {
                self.auto_reconnect = enabled;
                if !enabled {
                    self.reconnect_at = None;
                } else if self.port.is_none() && self.last_port.is_some() {
                    self.schedule_reconnect();
                }
            }
            EngineCommand::SetAction(event_id, action) => {
                let result = action
                    .validate()
                    .and_then(|()| self.store.set(event_id.clone(), action));
                self.operation_result(format!("Save action {event_id}"), result);
                self.emit_actions();
            }
            EngineCommand::ClearAction(event_id) => {
                let result = self.store.clear(&event_id);
                if result.is_ok() {
                    let _ = self.events.send(UiEvent::ActionCleared(event_id.clone()));
                }
                self.operation_result(format!("Clear action {event_id}"), result);
                self.emit_actions();
            }
            EngineCommand::RunAction(action) => self.enqueue_action(None, action, 1),
            EngineCommand::ActionDisplay(sequence, lines) => {
                if self
                    .active_action
                    .as_ref()
                    .is_some_and(|(active, _)| *active == sequence)
                {
                    self.display_from_action(lines);
                }
            }
            EngineCommand::ActionCompleted(sequence, result) => {
                if self.worker_in_flight == Some(sequence) {
                    self.worker_in_flight = None;
                }
                if self
                    .active_action
                    .as_ref()
                    .is_some_and(|(active, _)| *active == sequence)
                {
                    let (_, action) = self.active_action.take().unwrap();
                    if let Err(error) = result {
                        self.log(format!("ACTION ERROR: {error}"));
                    } else {
                        let display = if action.display == DISPLAY_NONE {
                            Action::default_display_for_kind(&action.kind)
                        } else {
                            &action.display
                        };
                        self.apply_display(display, &action.display_value);
                    }
                }
            }
            EngineCommand::SystemStatusReady(sequence, lines, buffer) => {
                self.status_in_flight = false;
                if let Some(worker) = self.status_thread.take() {
                    let _ = worker.join();
                }
                if sequence == self.display_sequence {
                    self.complete_system_status(lines, buffer);
                }
                if let Some((pending_sequence, kind)) = self.pending_status.take()
                    && pending_sequence == self.display_sequence
                {
                    self.start_system_status(pending_sequence, kind);
                }
            }
            EngineCommand::SetSplash(config) => {
                let config = config.normalized();
                let result =
                    splash::save_config(&self.data_dir.join("splash_config.json"), &config);
                if result.is_ok() {
                    self.splash_config = config.clone();
                    self.arm_splash_timer();
                    let _ = self.events.send(UiEvent::SplashSaved(config));
                }
                self.operation_result("Save splash configuration".into(), result);
            }
            EngineCommand::SaveSplash(buffer) => {
                let result = splash::save_buffer(&self.data_dir.join("splash.bin"), &buffer);
                if result.is_ok() {
                    let _ = self.events.send(UiEvent::SplashBufferSaved(buffer));
                }
                self.operation_result("Save splash image".into(), result);
            }
            EngineCommand::SendBuffer(buffer) => self.send_buffer(buffer),
            EngineCommand::PreviewSplash => {
                self.send_splash();
            }
            EngineCommand::ApplyPresence(settings) => self.apply_presence(settings),
            EngineCommand::Stop => self.disconnect(false),
        }
    }

    fn connect(&mut self, requested_port: Option<String>) {
        if self.port.is_some() {
            self.disconnect(false);
        }
        self.cancel_actions();
        self.serial_buffer.clear();
        self.reset_display_session();
        self.probe_delay = Duration::from_secs(1);
        self.reconnect_at = None;
        self.device_mode = DeviceMode::Normal;
        self.device_info = None;
        self.device_responding = false;
        self.pending_key_one_tap = None;
        let _ = self.events.send(UiEvent::DeviceMode(false));
        let selected = requested_port
            .filter(|port| !port.trim().is_empty())
            .or_else(|| self.last_port.clone())
            .or_else(Self::autodetect_port);
        let Some(selected) = selected else {
            self.log("No serial port selected and autodetect found nothing".into());
            let _ = self.events.send(UiEvent::Status {
                text: "No serial port selected".into(),
                connected: false,
                port: None,
            });
            return;
        };
        self.last_port = Some(selected.clone());
        let _ = self.events.send(UiEvent::Status {
            text: "Connecting...".into(),
            connected: false,
            port: None,
        });
        match crate::transport::SerialTransport::open(&selected) {
            Ok(port) => {
                self.port = Some(Box::new(port));
                self.port_name = Some(selected.clone());
                self.last_rx = Instant::now();
                self.next_ping = Instant::now() + self.probe_delay;
                self.publish_device_status();
                self.log(format!("Connected to {selected}"));
                self.send_json(&protocol::build_ping());
                self.arm_splash_timer();
                self.update_presence_activity();
            }
            Err(error) => {
                self.log(format!("Connection failed: {error}"));
                let _ = self.events.send(UiEvent::Status {
                    text: "Disconnected".into(),
                    connected: false,
                    port: None,
                });
                self.schedule_reconnect();
            }
        }
    }

    fn disconnect(&mut self, report: bool) {
        let clear_presence = report || self.port.is_some();
        self.reconnect_at = None;
        self.next_splash = None;
        self.in_splash_mode = false;
        if self.device_mode == DeviceMode::Normal
            && self.device_responding
            && let Some(port) = self.port.as_mut()
        {
            let _ = port.write_all(&protocol::encode_command(&json!({"type":"disconnect"})));
        }
        self.port = None;
        self.cancel_actions();
        self.serial_buffer.clear();
        self.reset_display_session();
        self.reset_input_feedback();
        self.port_name = None;
        self.device_mode = DeviceMode::Normal;
        self.device_responding = false;
        self.device_info = None;
        self.pending_key_one_tap = None;
        let _ = self.events.send(UiEvent::DeviceMode(false));
        if report {
            let _ = self.events.send(UiEvent::Status {
                text: "Disconnected".into(),
                connected: false,
                port: None,
            });
            self.log("Disconnected".into());
        }
        if clear_presence {
            self.clear_presence_activity();
        }
    }

    fn schedule_reconnect(&mut self) {
        if self.auto_reconnect
            && self.last_port.is_some()
            && self.port.is_none()
            && self.reconnect_at.is_none()
        {
            self.reconnect_at = Some(Instant::now() + Duration::from_secs(5));
        }
    }

    fn refresh_ports(&mut self) {
        let ports = match serialport::available_ports() {
            Ok(ports) => ports
                .into_iter()
                .map(|port| PortInfo {
                    device: port.port_name.clone(),
                    label: format!("{} - {:?}", port.port_name, port.port_type),
                })
                .collect::<Vec<_>>(),
            Err(error) => {
                self.log(format!("Serial port scan failed: {error}"));
                Vec::new()
            }
        };
        for port in &ports {
            self.log(port.label.clone());
        }
        if self.last_port.as_deref().unwrap_or("").is_empty() {
            self.last_port = Self::autodetect_port();
        }
        let _ = self.events.send(UiEvent::Ports {
            ports,
            preferred_port: self.last_port.clone(),
        });
    }

    fn autodetect_port() -> Option<String> {
        let ports = serialport::available_ports().ok()?;
        let mut candidates = ports.into_iter().filter(|port| matches!(&port.port_type, serialport::SerialPortType::UsbPort(info) if info.vid == 0x2e8a));
        let first = candidates.next()?;
        candidates.next().is_none().then_some(first.port_name)
    }

    fn poll_serial(&mut self) {
        let Some(port) = self.port.as_mut() else {
            return;
        };
        let mut bytes = [0u8; 1024];
        match port.read(&mut bytes) {
            Ok(count) if count > 0 => {
                for message in self.serial_buffer.feed(&bytes[..count]) {
                    self.handle_message(message);
                }
            }
            Ok(_) => {}
            Err(error)
                if error.kind() == std::io::ErrorKind::TimedOut
                    || error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => self.connection_failed(format!("Serial read failed: {error}")),
        }
    }

    fn connection_failed(&mut self, error: String) {
        self.port = None;
        self.disconnect(false);
        self.log(error);
        let _ = self.events.send(UiEvent::Status {
            text: "Disconnected".into(),
            connected: false,
            port: None,
        });
        self.schedule_reconnect();
    }

    fn reset_display_session(&mut self) {
        self.display_pending = false;
        self.next_display = None;
        self.display_deadline = None;
    }

    fn reset_input_feedback(&self) {
        for key in 1..=12 {
            let _ = self.events.send(UiEvent::KeyState {
                key,
                pressed: false,
            });
        }
        let _ = self.events.send(UiEvent::EncoderState {
            direction: Some(String::new()),
            steps: 0,
            pressed: Some(false),
        });
    }

    fn handle_message(&mut self, message: Value) {
        if !protocol::valid_device_message(&message) {
            if message["type"] == "hello" {
                self.cancel_actions();
                self.reset_display_session();
                self.device_responding = false;
                self.device_info = DeviceInfo::from_hello(&message);
                self.log(
                    "Unsupported firmware identity or protocol; waiting for compatible firmware"
                        .into(),
                );
            } else if message["type"] != "empty" {
                self.log(
                    message
                        .get("message")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("Ignored invalid firmware message: {message}")),
                );
            }
            return;
        }
        if message["type"] != "hello"
            && self.device_info.as_ref().is_some_and(|info| {
                info.protocol.is_some_and(|version| version != 1)
                    || info
                        .device
                        .as_deref()
                        .is_some_and(|device| !crate::protocol::is_known_device(device))
            })
        {
            return;
        }
        self.last_rx = Instant::now();
        self.probe_delay = Duration::from_secs(1);
        if !self.device_responding {
            self.device_responding = true;
            self.publish_device_status();
            self.arm_splash_timer();
        }
        match message["type"].as_str().unwrap_or("") {
            "hello" => {
                self.cancel_actions();
                self.reset_display_session();
                self.reset_input_feedback();
                if let Some(info) = DeviceInfo::from_hello(&message) {
                    self.device_info = Some(info.clone());
                    self.device_responding = true;
                    if self.device_mode == DeviceMode::Secret {
                        self.device_mode = DeviceMode::Normal;
                        let _ = self.events.send(UiEvent::DeviceMode(false));
                    }
                    self.publish_device_status();
                    if info.protocol != Some(1) {
                        self.log(format!(
                            "Firmware protocol {:?}; this app supports protocol 1",
                            info.protocol
                        ));
                    } else {
                        self.log(format!(
                            "Firmware {} connected (protocol 1)",
                            info.device.as_deref().unwrap_or("device")
                        ));
                    }
                    if info.has_display_geometry() && !info.has_supported_display() {
                        self.log(format!(
                            "Unsupported OLED geometry: {:?}x{:?}, {:?} bytes",
                            info.display_width, info.display_height, info.display_buffer_bytes
                        ));
                    }
                }
            }
            "key" => {
                if self.device_mode == DeviceMode::Secret {
                    return;
                }
                self.exit_splash_mode();
                self.arm_splash_timer();
                let key = message["key"].as_i64().unwrap_or(0);
                let pressed = message["event"].as_str() == Some("down");
                let _ = self.events.send(UiEvent::KeyState { key, pressed });
                if key == SECRET_MODE_KEY {
                    self.buffer_key_one_tap(message, pressed);
                } else {
                    self.run_event_action(&message);
                }
            }
            "encoder" => {
                if self.device_mode == DeviceMode::Secret {
                    return;
                }
                self.exit_splash_mode();
                self.arm_splash_timer();
                match message["event"].as_str().unwrap_or("") {
                    "turn" => {
                        let delta = message["delta"].as_i64().unwrap_or(0);
                        let direction = (delta != 0)
                            .then(|| if delta > 0 { "cw".into() } else { "ccw".into() });
                        let _ = self.events.send(UiEvent::EncoderState {
                            direction,
                            steps: delta,
                            pressed: None,
                        });
                        let steps = delta.unsigned_abs().min(MAX_ENCODER_ACTION_STEPS);
                        if delta.unsigned_abs() > MAX_ENCODER_ACTION_STEPS {
                            self.log(format!(
                                "Encoder movement capped at {MAX_ENCODER_ACTION_STEPS} actions"
                            ));
                        }
                        self.run_event_action_steps(&message, steps);
                    }
                    "button_down" | "button_up" => {
                        let pressed = message["pressed"]
                            .as_bool()
                            .unwrap_or(message["event"] == "button_down");
                        let _ = self.events.send(UiEvent::EncoderState {
                            direction: None,
                            steps: 0,
                            pressed: Some(pressed),
                        });
                        self.run_event_action(&message);
                    }
                    _ => {}
                }
            }
            "ack" => {
                self.display_pending = false;
                self.display_deadline = None;
                if message["command"].as_str() == Some("display") {
                    self.update_display_status(true, None);
                }
                let command = message["command"].as_str().unwrap_or("command");
                let detail = message
                    .get("result")
                    .filter(|value| !value.is_null())
                    .map(Value::to_string)
                    .unwrap_or_else(|| "ok".into());
                self.log(format!("ACK {command}: {detail}"));
            }
            "error" => {
                let where_ = message["where"].as_str().unwrap_or("device");
                let error = message["message"]
                    .as_str()
                    .unwrap_or("Unknown firmware error");
                if where_ == "display" {
                    self.display_pending = false;
                    self.display_deadline = None;
                    self.update_display_status(false, Some(error.to_owned()));
                }
                self.log(format!("ERROR {where_}: {error}"));
            }
            "pong" | "empty" => {}
            "mode" => match message["state"].as_str().unwrap_or("") {
                "secret" => {
                    self.cancel_actions();
                    self.reset_display_session();
                    self.reset_input_feedback();
                    self.device_mode = DeviceMode::Secret;
                    self.pending_key_one_tap = None;
                    self.next_splash = None;
                    self.in_splash_mode = false;
                    let _ = self.events.send(UiEvent::DeviceMode(true));
                    self.publish_device_status();
                    self.log("Built-in game mode active; hold Key 1 to return to the app".into());
                }
                "normal" => {
                    self.reset_display_session();
                    self.pending_key_one_tap = None;
                    self.device_mode = DeviceMode::Normal;
                    self.device_responding = true;
                    self.last_rx = Instant::now();
                    self.next_ping = Instant::now();
                    let _ = self.events.send(UiEvent::DeviceMode(false));
                    self.publish_device_status();
                    self.arm_splash_timer();
                    self.log("Keypad returned to normal mode".into());
                }
                _ => {}
            },
            _ => self.log(
                message
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| message.to_string()),
            ),
        }
    }

    fn buffer_key_one_tap(&mut self, message: Value, pressed: bool) {
        if pressed {
            if let Some(previous) = self
                .pending_key_one_tap
                .take()
                .filter(|pending| pending.up.is_some())
            {
                if self.completed_key_one_taps.len() < 128 {
                    self.completed_key_one_taps.push_back(previous);
                } else {
                    self.log("Key 1 tap queue full; previous tap rejected".into());
                }
            }
            self.pending_key_one_tap = Some(PendingKeyOneTap {
                down: Some(message),
                up: None,
                dispatch_at: None,
            });
        } else {
            let pending = self.pending_key_one_tap.get_or_insert(PendingKeyOneTap {
                down: None,
                up: None,
                dispatch_at: None,
            });
            pending.up = Some(message);
            pending.dispatch_at = Some(Instant::now() + KEY_ONE_RELEASE_GRACE);
        }
    }

    fn flush_key_one_tap(&mut self) {
        if self.device_mode == DeviceMode::Secret {
            self.pending_key_one_tap = None;
            self.completed_key_one_taps.clear();
            return;
        }
        while self
            .completed_key_one_taps
            .front()
            .and_then(|pending| pending.dispatch_at)
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            let pending = self.completed_key_one_taps.pop_front().unwrap();
            self.dispatch_key_one_tap(pending);
        }
        let ready = self
            .pending_key_one_tap
            .as_ref()
            .and_then(|pending| pending.dispatch_at)
            .is_some_and(|dispatch_at| Instant::now() >= dispatch_at);
        if !ready {
            return;
        }
        if let Some(pending) = self.pending_key_one_tap.take() {
            self.dispatch_key_one_tap(pending);
        }
    }

    fn dispatch_key_one_tap(&mut self, pending: PendingKeyOneTap) {
        if let Some(down) = pending.down {
            self.run_event_action(&down);
        }
        if let Some(up) = pending.up {
            self.run_event_action(&up);
        }
    }

    fn publish_device_status(&self) {
        let Some(port) = self.port_name.as_ref() else {
            return;
        };
        let text = match self.device_mode {
            DeviceMode::Secret => "Built-in game mode active · hold Key 1 to return".to_owned(),
            DeviceMode::Normal if !self.device_responding => {
                format!("Connected to {port} · waiting for firmware")
            }
            DeviceMode::Normal => match self
                .device_info
                .as_ref()
                .and_then(|info| info.display_ready)
            {
                Some(true) => format!("Connected to {port} · OLED ready"),
                Some(false) => format!("Connected to {port} · OLED unavailable"),
                None => format!("Connected to {port}"),
            },
        };
        let _ = self.events.send(UiEvent::Status {
            text,
            connected: true,
            port: Some(port.clone()),
        });
    }

    fn update_display_status(&mut self, ready: bool, error: Option<String>) {
        let info = self.device_info.get_or_insert_with(DeviceInfo::default);
        info.display_ready = Some(ready);
        info.display_error = error;
        self.publish_device_status();
    }

    fn run_event_action(&mut self, message: &Value) {
        self.run_event_action_steps(message, 1);
    }

    fn run_event_action_steps(&mut self, message: &Value, steps: u64) {
        if steps == 0 {
            return;
        }
        let Some(event_id) = event_id_from_message(message) else {
            return;
        };
        let action = self.store.get(&event_id);
        if !action.enabled() {
            return;
        }
        self.enqueue_action(Some(event_id), action, steps);
    }

    fn enqueue_action(&mut self, event_id: Option<String>, action: Action, steps: u64) {
        if self.device_mode == DeviceMode::Secret {
            self.log("Actions are paused in game mode".into());
            return;
        }
        if let Err(error) = action.validate() {
            self.log(format!("Invalid action: {error}"));
            return;
        }
        if self.actions.len() >= 256 {
            self.log("Action queue full (256 pending jobs); new action rejected".into());
            return;
        }
        self.actions.push_back(QueuedAction {
            event_id,
            action,
            steps,
        });
        self.start_next_action();
    }

    fn start_next_action(&mut self) {
        while self.active_action.is_none() && self.worker_in_flight.is_none() {
            let next_is_discord = self
                .actions
                .front()
                .is_some_and(|request| request.action.kind == ACTION_DISCORD);
            if self.discord.as_ref().is_some_and(|client| {
                client.voice_action_pending() || (next_is_discord && client.voice_pending())
            }) {
                break;
            }
            let Some(mut request) = self.actions.pop_front() else {
                break;
            };
            if let Some(event_id) = request.event_id {
                request.action.state = self.store.get(&event_id).state;
                match request.action.kind.as_str() {
                    ACTION_DISCORD => {
                        self.run_discord_action_steps(&event_id, request.action, request.steps)
                    }
                    ACTION_TOGGLE => {
                        self.run_toggle_action_steps(&event_id, request.action, request.steps)
                    }
                    _ => self.run_regular_action_steps(request.action, request.steps),
                }
            } else {
                self.run_action(request.action);
            }
        }
    }

    fn cancel_actions(&mut self) {
        self.actions.clear();
        self.pending_key_one_tap = None;
        self.completed_key_one_taps.clear();
        self.active_action = None;
        if let Some(worker) = &mut self.worker {
            worker.cancel();
        }
        self.display_sequence = self.display_sequence.wrapping_add(1);
        self.pending_status = None;
    }

    fn submit_action(
        &mut self,
        instructions: Vec<crate::actions::Instruction>,
        steps: u64,
        action: Action,
    ) {
        if self.worker.is_none() {
            match ActionWorker::start() {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    self.log(format!("Cannot start action worker: {error}"));
                    return;
                }
            }
        }
        let Some(worker) = &self.worker else {
            return;
        };
        self.action_sequence = self.action_sequence.wrapping_add(1);
        let sequence = self.action_sequence;
        let sender = self.sender.clone();
        let work = Work {
            instructions,
            steps,
            cancellation: worker.token(),
            notify: Box::new(move |event| {
                let command = match event {
                    WorkerEvent::Display(lines) => EngineCommand::ActionDisplay(sequence, lines),
                    WorkerEvent::Completed(result) => {
                        EngineCommand::ActionCompleted(sequence, result)
                    }
                };
                let _ = sender.send(command);
            }),
        };
        match worker.submit(work) {
            Ok(()) => {
                self.worker_in_flight = Some(sequence);
                self.active_action = Some((sequence, action));
            }
            Err(error) => self.log(error),
        }
    }

    fn run_toggle_action_steps(&mut self, event_id: &str, mut action: Action, steps: u64) {
        let mut branches = Vec::with_capacity(steps as usize);
        if steps == 1 {
            match self.store.toggle_state(event_id) {
                Ok(state) => action.state = state,
                Err(error) => {
                    self.log(format!("Failed to save toggle state: {error}"));
                    return;
                }
            }
        } else {
            if steps % 2 == 1 {
                action.state = !action.state;
            }
            if let Err(error) = self.store.set(event_id.into(), action.clone()) {
                self.log(format!("Failed to save toggle state: {error}"));
                return;
            }
        }
        let first_state = action.state ^ steps.is_multiple_of(2);
        for step in 0..steps {
            let state = if step % 2 == 0 {
                first_state
            } else {
                !first_state
            };
            branches.push(if state {
                action.action_on.clone()
            } else {
                action.action_off.clone()
            });
        }
        let _ = self.events.send(UiEvent::ToggleState {
            event_id: event_id.into(),
            state: action.state,
        });
        self.emit_actions();
        let (display, display_value) = action.toggle_display(action.state);
        let completion = Action {
            display,
            display_value,
            ..Action::default()
        };
        self.run_action_strings_async(branches, completion);
    }

    fn run_discord_action_steps(&mut self, event_id: &str, action: Action, steps: u64) {
        let _ = event_id;
        let value = action.value.trim().to_owned();
        let snapshot = self
            .discord
            .as_ref()
            .map(|client| client.voice_settings.clone())
            .unwrap_or_else(|| json!({}));
        let known = match value.as_str() {
            "discord-volume-up" | "discord-volume-down" => snapshot
                .pointer("/input/volume")
                .and_then(Value::as_f64)
                .is_some(),
            "discord-output-up" | "discord-output-down" => snapshot
                .pointer("/output/volume")
                .and_then(Value::as_f64)
                .is_some(),
            _ => discord_toggle_state(&value, &snapshot).is_some(),
        };
        if !known {
            let reason = self.discord.as_ref().map_or_else(
                || "Discord voice actions need Rich Presence turned on in Settings".to_owned(),
                DiscordSession::voice_unavailable_reason,
            );
            self.log(format!("Discord voice action skipped: {reason}"));
            return;
        }
        let fields = discord_voice_fields_for_steps(&value, &snapshot, steps);
        if fields.as_object().is_some_and(serde_json::Map::is_empty) {
            return;
        }
        let result = self
            .discord
            .as_mut()
            .ok_or_else(|| "Discord integration is disabled".to_owned())
            .and_then(|discord| discord.set_voice_settings(fields));
        if let Err(error) = result {
            self.log(format!("Discord voice action failed: {error}"));
            return;
        }
        let display = if action.display == DISPLAY_NONE {
            Action::default_display_for_kind(&action.kind)
        } else {
            &action.display
        };
        if display == DISPLAY_DISCORD {
            // Shown once Discord confirms the change, so the OLED never shows a guess.
            self.discord_status_request = Some(DiscordStatusRequest {
                value,
                image_on: action.image_on.clone(),
                image_off: action.image_off.clone(),
                deadline: Instant::now() + Duration::from_secs(5),
            });
        } else {
            self.apply_display(display, &action.display_value);
        }
        self.update_presence_activity();
    }

    fn run_regular_action_steps(&mut self, action: Action, steps: u64) {
        if action.kind != ACTION_DISABLED && !action.value.trim().is_empty() {
            self.run_action_steps_async(action.clone(), steps);
            return;
        }
        let display = if action.display == DISPLAY_NONE {
            Action::default_display_for_kind(&action.kind)
        } else {
            &action.display
        };
        self.apply_display(display, &action.display_value);
    }

    fn run_action(&mut self, action: Action) {
        if !action.enabled() {
            return;
        }
        if action.kind == ACTION_DISCORD {
            self.run_discord_action_steps("", action, 1);
        } else {
            self.run_action_async(action.clone());
        }
    }

    fn run_action_async(&mut self, action: Action) {
        self.run_action_steps_async(action, 1);
    }

    fn run_action_steps_async(&mut self, action: Action, steps: u64) {
        match ActionRunner::compile(&action) {
            Ok(instructions) => self.submit_action(instructions, steps, action),
            Err(error) => self.log(format!("Invalid action: {error}")),
        }
    }

    fn run_action_strings_async(&mut self, actions: Vec<String>, completion: Action) {
        let instructions = actions
            .iter()
            .map(|action| ActionRunner::compile_string(action))
            .collect::<Result<Vec<_>, _>>();
        match instructions {
            Ok(instructions) => {
                self.submit_action(instructions.into_iter().flatten().collect(), 1, completion)
            }
            Err(error) => self.log(format!("Invalid toggle action: {error}")),
        }
    }

    fn apply_display(&mut self, display: &str, value: &str) {
        match display {
            DISPLAY_TEXT => self.send_text(display_lines_from_value(value)),
            DISPLAY_IMAGE => self.send_image(value),
            DISPLAY_VOLUME => self.send_system_status(DISPLAY_VOLUME),
            DISPLAY_MEDIA => self.send_system_status(DISPLAY_MEDIA),
            DISPLAY_DISCORD => {
                let settings = self
                    .discord
                    .as_ref()
                    .map(|client| client.voice_settings.clone());
                let shown = settings
                    .is_some_and(|settings| self.send_discord_status("discord-mute", &settings));
                if !shown {
                    self.send_text(vec![
                        "DISCORD".into(),
                        self.locale().text("not_signed_in").into(),
                    ]);
                }
            }
            _ => {}
        }
    }

    fn send_system_status(&mut self, kind: &str) {
        self.display_sequence = self.display_sequence.wrapping_add(1);
        if self.status_in_flight {
            self.pending_status = Some((self.display_sequence, kind.into()));
        } else {
            self.start_system_status(self.display_sequence, kind.into());
        }
    }

    fn start_system_status(&mut self, sequence: u64, kind: String) {
        self.status_in_flight = true;
        let sender = self.sender.clone();
        let is_media = kind == DISPLAY_MEDIA;
        let locale = self.locale();
        match thread::Builder::new()
            .name("keycorusted-status".into())
            .spawn(move || {
                if is_media {
                    thread::sleep(Duration::from_millis(300));
                }
                let (lines, buffer) = if is_media {
                    let status = system::media_status();
                    let buffer = splash::media_buffer(&system::media_screen(&status, &locale)).ok();
                    (system::media_display_lines(&status, &locale), buffer)
                } else {
                    let status = system::volume_status();
                    let buffer = splash::volume_buffer(&status, &locale).ok();
                    (system::volume_display_lines(&status, &locale), buffer)
                };
                let _ = sender.send(EngineCommand::SystemStatusReady(sequence, lines, buffer));
            }) {
            Ok(worker) => self.status_thread = Some(worker),
            Err(error) => {
                self.status_in_flight = false;
                self.log(format!("Cannot start status worker: {error}"));
            }
        }
    }

    fn complete_system_status(&mut self, lines: Vec<String>, buffer: Option<Vec<u8>>) {
        let lines = self.render_display_lines(lines);
        let image = buffer
            .filter(|_| {
                !self.device_info.as_ref().is_some_and(|info| {
                    info.has_display_geometry() && !info.has_supported_display()
                })
            })
            .and_then(|buffer| Some((protocol::build_display_image(&buffer).ok()?, buffer)));
        if let Some((message, buffer)) = image {
            let _ = self.events.send(UiEvent::DisplayBuffer(buffer));
            let _ = self.send_json(&message);
        } else {
            let _ = self.events.send(UiEvent::DisplayLines(lines.clone()));
            let _ = self.send_json(&protocol::build_display_text(&lines, true));
        }
        self.arm_splash_timer();
        self.last_status_line = lines.join(" ").trim().to_owned();
        self.update_presence_activity();
    }

    fn display_from_action(&mut self, lines: Vec<String>) {
        self.display_sequence = self.display_sequence.wrapping_add(1);
        let lines = self.render_display_lines(lines);
        let lines = if lines.is_empty() {
            vec![String::new()]
        } else {
            lines
        };
        if self.port.is_some() {
            let _ = self.send_json(&protocol::build_display_text(&lines, true));
        }
        let _ = self.events.send(UiEvent::DisplayLines(lines));
        self.arm_splash_timer();
    }

    fn send_text(&mut self, lines: Vec<String>) {
        self.display_sequence = self.display_sequence.wrapping_add(1);
        let lines = self.render_display_lines(lines);
        let lines = if lines.is_empty() {
            vec![String::new()]
        } else {
            lines
        };
        if self.send_json(&protocol::build_display_text(&lines, true)) {
            let _ = self.events.send(UiEvent::DisplayLines(lines));
            self.arm_splash_timer();
        }
    }

    fn send_image(&mut self, path: &str) {
        if path.trim().is_empty() {
            return;
        }
        match splash::open_image(path).and_then(|image| splash::image_to_oled_buffer(&image, true))
        {
            Ok(buffer) => self.send_buffer(buffer),
            Err(error) => self.log(format!("Failed to load display image: {error}")),
        }
    }

    fn send_buffer(&mut self, buffer: Vec<u8>) {
        self.display_sequence = self.display_sequence.wrapping_add(1);
        if self
            .device_info
            .as_ref()
            .is_some_and(|info| info.has_display_geometry() && !info.has_supported_display())
        {
            self.log(
                "Image update skipped: this app supports a 128x32 OLED (512-byte buffer)".into(),
            );
            return;
        }
        if let Ok(message) = protocol::build_display_image(&buffer)
            && self.send_json(&message)
        {
            let _ = self.events.send(UiEvent::DisplayBuffer(buffer));
            self.arm_splash_timer();
        }
    }

    fn send_splash(&mut self) {
        if self.device_mode == DeviceMode::Secret {
            return;
        }
        self.display_sequence = self.display_sequence.wrapping_add(1);
        let time = splash::time_info(&self.locale());
        let buffer = match self.splash_config.mode.as_str() {
            SPLASH_MODE_STATIC => Ok(splash::load_buffer(&self.data_dir.join("splash.bin"))),
            SPLASH_MODE_CLOCK => splash::clock_buffer(&time).map(Some),
            splash::SPLASH_MODE_DATE_TIME => {
                splash::date_time_buffer(&time, &self.splash_config).map(Some)
            }
            SPLASH_MODE_CUSTOM => splash::text_buffer(
                &splash::render_template(&self.splash_config.template, &time),
                self.splash_config.font_size,
                &self.splash_config.alignment,
                self.splash_config.line_spacing,
            )
            .map(Some),
            _ => Ok(None),
        };
        let buffer = match buffer {
            Ok(buffer) => buffer,
            Err(error) => {
                self.log(error);
                return;
            }
        };
        if let Some(buffer) = buffer {
            let _ = self.events.send(UiEvent::DisplayBuffer(buffer.clone()));
            if let Ok(message) = protocol::build_display_image(&buffer) {
                let _ = self.send_json(&message);
            }
        }
    }

    fn locale(&self) -> crate::i18n::Locale {
        crate::i18n::Locale::from_settings(&self.locale_settings.0, &self.locale_settings.1)
    }

    fn render_display_lines(&self, lines: Vec<String>) -> Vec<String> {
        let needs_volume = lines
            .iter()
            .any(|line| line.contains("{volume}") || line.contains("{mute}"));
        let volume = needs_volume.then(system::volume_status);
        let rendered = lines
            .into_iter()
            .map(|mut line| {
                if let Some(status) = &volume {
                    if status.available {
                        line = line
                            .replace("{volume}", &status.level.to_string())
                            .replace("{mute}", if status.muted { "MUTE" } else { "" });
                    } else {
                        line = line.replace("{volume}", "?").replace("{mute}", "");
                    }
                }
                line
            })
            .collect::<Vec<_>>();
        protocol::normalize_display_text(&rendered)
    }

    fn send_json(&mut self, message: &Value) -> bool {
        if self.device_mode == DeviceMode::Secret {
            return false;
        }
        if message["type"] == "display" {
            if !self.device_responding || self.port.is_none() {
                return false;
            }
            if self.display_pending {
                self.next_display = Some(message.clone());
                return true;
            }
        }
        let sent = self.write_json(message);
        if sent && message["type"] == "display" {
            self.display_pending = true;
            self.display_deadline = Some(Instant::now() + Duration::from_secs(5));
        }
        sent
    }

    fn write_json(&mut self, message: &Value) -> bool {
        let Some(port) = self.port.as_mut() else {
            return false;
        };
        if let Err(error) = port.write_all(&protocol::encode_command(message)) {
            self.connection_failed(format!("Serial write failed: {error}"));
            false
        } else {
            true
        }
    }

    fn arm_splash_timer(&mut self) {
        self.next_splash = Some(
            Instant::now() + Duration::from_secs_f64(self.splash_config.idle_timeout.max(0.2)),
        );
    }

    fn exit_splash_mode(&mut self) {
        self.in_splash_mode = false;
        self.next_splash = None;
    }

    fn tick_timers(&mut self) {
        self.flush_key_one_tap();
        if self
            .display_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            self.reset_display_session();
            self.log("Display acknowledgement timed out; pending update discarded".into());
        }
        if !self.display_pending
            && let Some(message) = self.next_display.take()
        {
            self.send_json(&message);
        }
        if self.port.is_some()
            && self.device_mode == DeviceMode::Normal
            && Instant::now() >= self.next_ping
        {
            let _ = self.send_json(&protocol::build_ping());
            let responding =
                self.last_rx.elapsed() <= Duration::from_secs(5) && self.device_responding;
            if responding != self.device_responding {
                self.device_responding = responding;
                self.cancel_actions();
                self.reset_display_session();
                self.publish_device_status();
            }
            self.probe_delay = if self.device_responding {
                Duration::from_secs(1)
            } else {
                (self.probe_delay * 2).min(Duration::from_secs(30))
            };
            self.next_ping = Instant::now() + self.probe_delay;
        }
        if self.reconnect_at.is_some_and(|at| Instant::now() >= at) {
            self.reconnect_at = None;
            if self.auto_reconnect {
                self.log(format!(
                    "Retry connecting to {}...",
                    self.last_port.as_deref().unwrap_or("")
                ));
                let port = serialport::available_ports()
                    .ok()
                    .and_then(|ports| {
                        self.last_port
                            .clone()
                            .filter(|last| ports.iter().any(|port| &port.port_name == last))
                    })
                    .or_else(Self::autodetect_port)
                    .or_else(|| self.last_port.clone());
                self.connect(port);
            }
        }
        if self.next_splash.is_some_and(|at| Instant::now() >= at) {
            self.next_splash = None;
            self.in_splash_mode = true;
            if self.device_responding {
                self.send_splash();
            }
            if self.splash_config.mode != SPLASH_MODE_STATIC {
                self.next_splash = Some(
                    Instant::now() + Duration::from_secs_f64(self.splash_config.interval.max(0.2)),
                );
            }
        }
    }

    fn apply_presence(&mut self, settings: PresenceSettings) {
        self.presence_settings = settings;
        let client_id = self.presence_settings.client_id.trim();
        let client_secret = self.presence_settings.client_secret.trim();
        if self.presence_settings.enabled && !client_id.is_empty() {
            if self.discord.as_ref().is_none_or(|client| {
                client.client_id != client_id
                    || client.client_secret != client_secret
                    || client.auth == AuthState::Unavailable
            }) {
                self.discord = Some(DiscordSession::with_auth(
                    client_id.to_owned(),
                    client_secret.to_owned(),
                    Some(self.data_dir.join("discord_token.json")),
                ));
                self.discord_voice_state = None;
                self.discord_status_request = None;
                self.log("Discord presence started".into());
            }
            self.update_presence_activity();
        } else {
            self.discord = None;
        }
    }

    fn tick_discord(&mut self) {
        let Some(client) = self.discord.as_mut() else {
            return;
        };
        let (updates, error) = client.tick();
        let notices = client.take_notices();
        for notice in notices {
            self.log(notice);
        }
        if let Some(error) = error {
            self.log(format!("Discord IPC: {error}"));
        }
        for update in updates {
            let shown = self.show_discord_status(&update.settings);
            self.sync_discord_toggle_states(&update.settings, !shown);
            self.update_presence_activity();
        }
    }

    /// Shows the voice state on the OLED after a confirmed change: the result of a Discord
    /// action with the "discord_status" display, or a mute/deafen change made in Discord itself
    /// while a mute or deafen key uses that display. The action's own picture for the new
    /// state (Image when on/off) is shown instead of the text when one is set. Returns whether
    /// anything was shown.
    fn show_discord_status(&mut self, settings: &Value) -> bool {
        let previous = self.discord_voice_state;
        let current = discord_voice_state(settings);
        if current.is_some() {
            self.discord_voice_state = current;
        }
        let request = self
            .discord_status_request
            .take()
            .filter(|request| Instant::now() <= request.deadline);
        let (value, images) = match request {
            Some(request) => (request.value, Some((request.image_on, request.image_off))),
            None if previous.is_some()
                && current.is_some()
                && previous != current
                && self.discord_status_mapped() =>
            {
                let deaf_changed = previous.map(|state| state.1) != current.map(|state| state.1);
                let value = if deaf_changed {
                    "discord-deafen"
                } else {
                    "discord-mute"
                };
                (value.to_owned(), self.mapped_discord_images(value))
            }
            None => return false,
        };
        if let Some((image_on, image_off)) = images
            && let Some(state) = discord_toggle_state(&value, settings)
        {
            let image = if state { image_on } else { image_off };
            if !image.trim().is_empty() {
                self.send_image(&image);
                return true;
            }
        }
        self.send_discord_status(&value, settings)
    }

    /// Shows the default Discord status screen for `value`: the drawn icon screen, or its
    /// text lines when the screen cannot be drawn (for example with no fonts installed).
    fn send_discord_status(&mut self, value: &str, settings: &Value) -> bool {
        let locale = self.locale();
        if let Some(buffer) = discord_status_screen(value, settings, &locale)
            .and_then(|screen| splash::discord_buffer(&screen).ok())
        {
            self.send_buffer(buffer);
            return true;
        }
        match discord_status_lines(value, settings, &locale) {
            Some(lines) => {
                self.send_text(lines);
                true
            }
            None => false,
        }
    }

    /// The on/off pictures of the mapped Discord action for `value` that shows its status.
    fn mapped_discord_images(&self, value: &str) -> Option<(String, String)> {
        self.store
            .actions
            .values()
            .find(|action| {
                action.kind == ACTION_DISCORD
                    && action.value.trim() == value
                    && Self::shows_discord_status(action)
            })
            .map(|action| (action.image_on.clone(), action.image_off.clone()))
    }

    fn shows_discord_status(action: &Action) -> bool {
        action.display == DISPLAY_DISCORD
            || (action.display == DISPLAY_NONE
                && Action::default_display_for_kind(&action.kind) == DISPLAY_DISCORD)
    }

    fn discord_status_mapped(&self) -> bool {
        self.store.actions.values().any(|action| {
            action.kind == ACTION_DISCORD
                && matches!(action.value.trim(), "discord-mute" | "discord-deafen")
                && Self::shows_discord_status(action)
        })
    }

    fn sync_discord_toggle_states(&mut self, settings: &Value, show_images: bool) {
        let mut changed = false;
        let mut image = None;
        let ids = self.store.actions.keys().cloned().collect::<Vec<_>>();
        for event_id in ids {
            let Some(action) = self.store.actions.get_mut(&event_id) else {
                continue;
            };
            let value = action.value.trim();
            if action.kind != ACTION_DISCORD
                || !matches!(
                    value,
                    "discord-mute"
                        | "discord-deafen"
                        | "discord-agc"
                        | "discord-echo"
                        | "discord-noise"
                        | "discord-qos"
                        | "discord-silence"
                        | "discord-ptt"
                )
            {
                continue;
            }
            let Some(state) = discord_toggle_state(value, settings) else {
                continue;
            };
            if action.state != state {
                action.state = state;
                let selected = if state {
                    &action.image_on
                } else {
                    &action.image_off
                };
                if !selected.trim().is_empty() {
                    image = Some(selected.clone());
                }
                let _ = self.events.send(UiEvent::ToggleState {
                    event_id: event_id.clone(),
                    state,
                });
                changed = true;
            }
        }
        if changed {
            if let Err(error) = self.store.save() {
                self.log(format!("Failed to save Discord state: {error}"));
            }
            self.emit_actions();
            self.update_presence_activity();
        }
        if show_images && let Some(image) = image {
            self.send_image(&image);
        }
    }

    fn update_presence_activity(&mut self) {
        let Some(client) = self.discord.as_mut() else {
            return;
        };
        let mut parts = Vec::new();
        if self.presence_settings.show_toggles {
            let mute = client
                .voice_settings
                .pointer("/mute")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let deaf = client
                .voice_settings
                .pointer("/deaf")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut flags = Vec::new();
            if mute {
                flags.push("MUTED");
            }
            if deaf {
                flags.push("DEAFENED");
            }
            if !flags.is_empty() {
                parts.push(flags.join(" · "));
            }
        }
        if !self.last_status_line.is_empty()
            && (self.presence_settings.show_volume || self.presence_settings.show_media)
        {
            parts.push(self.last_status_line.clone());
        }
        let state = parts.join("  |  ");
        let mut activity = json!({"details":"KeyCo", "timestamps":{"start":self.session_start}});
        if !state.is_empty() {
            activity["state"] = json!(state.chars().take(128).collect::<String>());
        }
        client.set_activity(Some(activity));
    }

    fn clear_presence_activity(&mut self) {
        if let Some(client) = self.discord.as_mut() {
            client.set_activity(None);
        }
    }

    fn emit_actions(&self) {
        let _ = self
            .events
            .send(UiEvent::Actions(self.store.actions.clone()));
    }
    fn operation_result(&self, operation: String, result: Result<(), String>) {
        let _ = self
            .events
            .send(UiEvent::OperationResult { operation, result });
    }
    fn log(&self, text: String) {
        let _ = self.events.send(UiEvent::Log(text));
    }
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod reliability_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static NEXT_TEST_DIRECTORY: AtomicU64 = AtomicU64::new(0);

    fn actor_fixture() -> (EngineActor, crate::events::UiEventReceiver, PathBuf) {
        let directory = std::env::temp_dir().join(format!(
            "keycorusted-engine-test-{}-{}",
            std::process::id(),
            NEXT_TEST_DIRECTORY.fetch_add(1, Ordering::Relaxed),
        ));
        fs::create_dir_all(&directory).unwrap();
        let (command_sender, command_receiver) = mpsc::channel();
        let (event_sender, event_receiver) = crate::events::channel();
        let actor = EngineActor::new(
            command_receiver,
            command_sender,
            event_sender,
            directory.clone(),
            directory.join("actions.json"),
            None,
        );
        (actor, event_receiver, directory)
    }

    fn toggle_action() -> Action {
        Action {
            kind: ACTION_TOGGLE.into(),
            action_on: "clear_display".into(),
            action_off: "clear_display".into(),
            ..Action::default()
        }
    }

    #[test]
    fn key_one_tap_actions_wait_for_release_and_are_cancelled_in_game_mode() {
        let (mut actor, events, directory) = actor_fixture();
        actor.port_name = Some("COM5".into());
        actor
            .store
            .actions
            .insert("key:1:down".into(), toggle_action());
        actor
            .store
            .actions
            .insert("key:1:up".into(), toggle_action());

        actor.handle_message(json!({"type":"key", "key":1, "event":"down"}));
        actor.handle_message(json!({"type":"key", "key":1, "event":"up"}));
        assert!(
            actor
                .pending_key_one_tap
                .as_ref()
                .is_some_and(|pending| pending.down.is_some() && pending.up.is_some())
        );
        assert!(!actor.store.get("key:1:down").state);

        actor.handle_message(json!({"type":"mode", "state":"secret"}));
        assert_eq!(actor.device_mode, DeviceMode::Secret);
        assert!(actor.pending_key_one_tap.is_none());
        assert!(!actor.store.get("key:1:down").state);
        assert!(!actor.send_json(&protocol::build_ping()));
        assert!(events.try_iter().any(|event| matches!(event, UiEvent::Status { connected: true, text, .. } if text.contains("game mode"))));
        drop(actor);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn encoder_delta_repeats_toggle_action_steps() {
        let (mut actor, _events, directory) = actor_fixture();
        actor
            .store
            .actions
            .insert("encoder:cw".into(), toggle_action());
        actor
            .store
            .actions
            .insert("encoder:ccw".into(), toggle_action());

        actor.run_event_action_steps(&json!({"type":"encoder", "event":"turn", "delta":3}), 3);
        assert!(actor.store.get("encoder:cw").state);
        actor.run_event_action_steps(&json!({"type":"encoder", "event":"turn", "delta":-2}), 2);
        assert!(actor.store.get("encoder:cw").state);
        assert!(!actor.store.get("encoder:ccw").state);
        drop(actor);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn discord_status_prefers_the_actions_picture_for_the_confirmed_state() {
        let (mut actor, events, directory) = actor_fixture();
        let picture = directory.join("deafened-missing.png");
        actor.discord_voice_state = Some((false, false));
        actor.discord_status_request = Some(DiscordStatusRequest {
            value: "discord-deafen".into(),
            image_on: picture.display().to_string(),
            image_off: String::new(),
            deadline: Instant::now() + Duration::from_secs(5),
        });
        assert!(actor.show_discord_status(&json!({"mute":true, "deaf":true})));
        assert!(events.try_iter().any(|event| matches!(
            event,
            UiEvent::Log(text) if text.contains("Failed to load display image")
        )));
        assert_eq!(actor.discord_voice_state, Some((true, true)));

        // A change made in Discord itself shows nothing unless a mute/deafen key shows status.
        assert!(!actor.show_discord_status(&json!({"mute":false, "deaf":false})));
        actor.store.actions.insert(
            "key:12:up".into(),
            Action {
                kind: ACTION_DISCORD.into(),
                value: "discord-deafen".into(),
                display: DISPLAY_DISCORD.into(),
                image_off: picture.display().to_string(),
                ..Action::default()
            },
        );
        assert!(actor.show_discord_status(&json!({"mute":true, "deaf":true})));
        assert_eq!(
            actor.mapped_discord_images("discord-deafen").unwrap().1,
            picture.display().to_string()
        );
        drop(actor);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn display_acknowledgements_and_errors_update_device_readiness() {
        let (mut actor, _events, directory) = actor_fixture();
        actor.port_name = Some("COM5".into());
        actor.device_responding = true;
        actor.handle_message(json!({
            "type":"hello", "device":"keyco", "protocol":1,
            "display":{"ready":false,"width":128,"height":32,"buffer_bytes":512,"error":"not found"},
            "matrix":{"rows":3,"cols":4,"row_pins":[18,17,16],"col_pins":[22,21,20,19]},
            "encoder":{"a_pin":26,"b_pin":27,"button_pin":28}
        }));
        actor.handle_message(
            json!({"type":"ack", "command":"display", "result":{"mode":"image","bytes":512}}),
        );
        assert_eq!(
            actor.device_info.as_ref().unwrap().display_ready,
            Some(true)
        );
        actor.handle_message(
            json!({"type":"error", "where":"display", "message":"I2C write failed"}),
        );
        let info = actor.device_info.as_ref().unwrap();
        assert_eq!(info.display_ready, Some(false));
        assert_eq!(info.display_error.as_deref(), Some("I2C write failed"));
        drop(actor);
        fs::remove_dir_all(directory).unwrap();
    }
}
