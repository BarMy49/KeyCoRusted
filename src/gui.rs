use std::{cell::{Cell, RefCell}, collections::BTreeMap, path::PathBuf, rc::Rc, sync::mpsc::{self, Receiver}, time::Duration};

use image::{GrayImage, RgbaImage};
use slint::{SharedPixelBuffer, SharedString};
use tray_icon::{Icon, TrayIconBuilder, menu::{Menu, MenuEvent, MenuItem}};

use crate::{
    actions::{self, Action, ACTION_DISABLED, ACTION_DISCORD, ACTION_HOTKEY, ACTION_MACRO, ACTION_MEDIA, ACTION_TOGGLE, ACTION_VOLUME, DISPLAY_IMAGE, DISPLAY_MEDIA, DISPLAY_NONE, DISPLAY_TEXT, DISPLAY_VOLUME, DISCORD_VALUES, MEDIA_VALUES, VOLUME_VALUES},
    engine::{EngineCommand, EngineHandle, PortInfo, UiEvent},
    protocol::{DISPLAY_WIDTH, DISPLAY_HEIGHT},
    splash::{self, SplashConfig, SPLASH_MODE_STATIC, SPLASH_MODES},
    store::{app_data_dir, ActionStore, AppSettings, EVENTS, PresenceSettings, event_id, event_label},
};

slint::include_modules!();

#[derive(clap::Parser)]
#[command(name = "Pico Keypad", about = "Pico keypad desktop application")]
pub struct Args {
    #[arg(long)]
    pub port: Option<String>,
    #[arg(short = 'm', long)]
    pub minimized: bool,
    #[arg(long)]
    pub actions: Option<PathBuf>,
}

struct UiState {
    engine: EngineHandle,
    events: Receiver<UiEvent>,
    data_dir: PathBuf,
    settings_path: PathBuf,
    settings: AppSettings,
    actions: BTreeMap<String, Action>,
    selected_event: String,
    encoder_feedback_generation: Cell<u64>,
    preview_counter: Cell<u64>,
    logs: Vec<SharedString>,
    splash_buffer: Option<Vec<u8>>,
}

pub fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = app_data_dir();
    let settings_path = data_dir.join("settings.json");
    let mut settings = AppSettings::load(&settings_path);
    let initial_port = args.port.clone().or_else(|| settings.port.clone());
    let start_minimized = args.minimized || settings.start_minimized;
    let action_path = args.actions.unwrap_or_else(|| data_dir.join("actions.json"));
    let actions = ActionStore::load(action_path.clone()).actions;
    let (event_sender, event_receiver) = mpsc::channel();
    let engine = EngineHandle::start(data_dir.clone(), action_path.clone(), initial_port.clone(), event_sender);
    engine.send(EngineCommand::ApplyPresence(settings.presence.clone()));
    engine.send(EngineCommand::SetAutoReconnect(settings.connect_on_start));
    engine.send(EngineCommand::RefreshPorts);

    let ui = MainWindow::new()?;
    let state = Rc::new(RefCell::new(UiState {
        engine: engine.clone(),
        events: event_receiver,
        data_dir: data_dir.clone(),
        settings_path,
        settings: settings.clone(),
        actions,
        selected_event: "key:1:down".into(),
        encoder_feedback_generation: Cell::new(0),
        preview_counter: Cell::new(0),
        logs: Vec::new(),
        splash_buffer: splash::load_buffer(&data_dir.join("splash.bin")),
    }));

    initialize_window(&ui, &state);
    wire_callbacks(&ui, &state);
    let tray = create_tray().ok();
    wire_window_close(&ui, engine.clone(), tray.is_some());

    if settings.connect_on_start {
        if let Some(port) = initial_port { engine.send(EngineCommand::Connect(Some(port))); }
    }

    if let Some(buffer) = state.borrow().splash_buffer.clone() {
        if let Ok(preview) = splash::image_buffer_preview(&buffer) { set_preview(&ui, &state, &preview); }
    } else {
        let blank = GrayImage::new(DISPLAY_WIDTH as u32, DISPLAY_HEIGHT as u32);
        set_preview(&ui, &state, &splash::preview_rgba(&blank));
    }

    if start_minimized && tray.is_some() {
        log_line(&ui, &state, "Application started minimized to system tray");
        ui.window().hide().ok();
    } else {
        ui.show()?;
    }
    ui.set_msg_timer_running(true);
    let menu_receiver = MenuEvent::receiver();
    let weak = ui.as_weak();
    let engine_for_tray = engine.clone();
    let menu_timer = slint::Timer::default();
    menu_timer.start(slint::TimerMode::Repeated, Duration::from_millis(100), move || {
        for event in menu_receiver.try_iter() {
            let id = event.id().0.as_str();
            if id == "show" {
                if let Some(window) = weak.upgrade() { let _ = window.show(); }
            } else if id == "quit" {
                engine_for_tray.stop();
                slint::quit_event_loop().ok();
            }
        }
    });

    let result = slint::run_event_loop();
    engine.stop();
    settings = state.borrow().settings.clone();
    let _ = settings.save(&state.borrow().settings_path);
    drop(tray);
    result?;
    Ok(())
}

fn initialize_window(ui: &MainWindow, state: &Rc<RefCell<UiState>>) {
    let settings = state.borrow().settings.clone();
    ui.set_port_list(model(Vec::new()));
    ui.set_port_index(-1);
    ui.set_port_text(SharedString::default());
    ui.set_status_text("Disconnected".into());
    ui.set_connected(false);
    ui.set_action_events(model(EVENTS.iter().map(|(_, label)| SharedString::from(*label)).collect()));
    ui.set_action_kinds(model(actions::ACTION_TYPES.iter().map(|kind| SharedString::from(*kind)).collect()));
    ui.set_volume_values(model(VOLUME_VALUES.iter().map(|value| SharedString::from(*value)).collect()));
    ui.set_media_values(model(MEDIA_VALUES.iter().map(|value| SharedString::from(*value)).collect()));
    ui.set_discord_values(model(DISCORD_VALUES.iter().map(|value| SharedString::from(*value)).collect()));
    ui.set_display_kinds(model(actions::DISPLAY_TYPES.iter().map(|value| SharedString::from(*value)).collect()));
    ui.set_splash_modes(model(SPLASH_MODES.iter().map(|value| SharedString::from(*value)).collect()));
    ui.set_splash_alignments(model(vec!["left".into(), "center".into()]));
    ui.set_action_event("Key 1 press".into());
    ui.set_action_kind(ACTION_DISABLED.into());
    ui.set_volume_value(VOLUME_VALUES[0].into());
    ui.set_media_value(MEDIA_VALUES[0].into());
    ui.set_discord_value(DISCORD_VALUES[0].into());
    ui.set_display_kind(DISPLAY_NONE.into());
    ui.set_presence_enabled(settings.presence.enabled);
    ui.set_presence_client_id(settings.presence.client_id.into());
    ui.set_presence_show_volume(settings.presence.show_volume);
    ui.set_presence_show_media(settings.presence.show_media);
    ui.set_presence_show_toggles(settings.presence.show_toggles);
    ui.set_connect_on_start(settings.connect_on_start);
    ui.set_start_minimized(settings.start_minimized);
    let mut available_keys = Vec::<SharedString>::new();
    for (group_name, keys) in key_groups() {
        available_keys.push(format!("--- {group_name} ---").into());
        available_keys.extend(keys.into_iter().map(Into::into));
    }
    ui.set_available_keys(model(available_keys));
    ui.set_log_lines(model(Vec::new()));
    ui.set_actions_model(model(Vec::new()));
    ui.set_splash_status(splash_status(state).into());
    let config = splash::load_config(&state.borrow().data_dir.join("splash_config.json"));
    set_splash_fields(ui, &config);
    load_action_into_widgets(ui, &state.borrow().actions.get("key:1:down").cloned().unwrap_or_default());
    refresh_actions_list(ui, state);
    ui.set_wd_timer_running(false);
}

fn wire_callbacks(ui: &MainWindow, state: &Rc<RefCell<UiState>>) {
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_toggle_connection(move || {
        let Some(window) = weak.upgrade() else { return; };
        if window.get_connected() {
            app.borrow().engine.send(EngineCommand::ToggleConnection(None));
        } else {
            let port = window.get_port_text().to_string();
            window.set_status_text("Connecting...".into());
            app.borrow().engine.send(EngineCommand::ToggleConnection(Some(port)));
        }
    });

    let app = state.clone();
    ui.on_refresh_ports(move || app.borrow().engine.send(EngineCommand::RefreshPorts));

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_key_clicked(move |key| {
        if let Some(window) = weak.upgrade() { select_action(&window, &app, &format!("key:{key}:down")); }
    });
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_encoder_ccw_clicked(move || { if let Some(window) = weak.upgrade() { select_action(&window, &app, "encoder:ccw"); } });
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_encoder_cw_clicked(move || { if let Some(window) = weak.upgrade() { select_action(&window, &app, "encoder:cw"); } });
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_encoder_btn_clicked(move || { if let Some(window) = weak.upgrade() { select_action(&window, &app, "encoder:button_down"); } });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_action_event_changed(move |label| {
        if let Some(window) = weak.upgrade() { load_selected_action(&window, &app, label.to_string()); }
    });
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_action_kind_changed(move |kind| {
        let Some(window) = weak.upgrade() else { return; };
        if kind == ACTION_VOLUME {
            if window.get_volume_value().is_empty() { window.set_volume_value(VOLUME_VALUES[0].into()); }
            if window.get_display_kind() == DISPLAY_NONE { window.set_display_kind(DISPLAY_VOLUME.into()); }
        } else if kind == ACTION_MEDIA {
            if window.get_media_value().is_empty() { window.set_media_value(MEDIA_VALUES[0].into()); }
            if window.get_display_kind() == DISPLAY_NONE { window.set_display_kind(DISPLAY_MEDIA.into()); }
        } else if kind == ACTION_DISCORD {
            if window.get_discord_value().is_empty() { window.set_discord_value(DISCORD_VALUES[0].into()); }
        } else if kind == ACTION_MACRO && window.get_action_value().is_empty() {
            window.set_action_value("hotkey: ctrl+c\nsleep: 100\nhotkey: ctrl+v\ndisplay: COPIED | TO CLIPBOARD".into());
        }
        let _ = &app;
    });
    let weak = ui.as_weak();
    ui.on_display_kind_changed(move |kind| {
        if let Some(window) = weak.upgrade() {
            if kind == DISPLAY_TEXT && window.get_display_value().is_empty() { window.set_display_value("Button {volume}%\n{mute}".into()); }
        }
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_action_item_selected(move |index| {
        let Some(window) = weak.upgrade() else { return; };
        let action_items = app.borrow().actions.iter().map(|(event, action)| (event.clone(), action.clone())).collect::<Vec<_>>();
        if let Some((selected, _)) = action_items.get(index.max(0) as usize) { select_action(&window, &app, selected); }
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_save_action(move || {
        let Some(window) = weak.upgrade() else { return; };
        let event_id = event_id(&window.get_action_event()).to_owned();
        let mut action = build_action_from_widgets(&window);
        if let Some(previous) = app.borrow().actions.get(&event_id) {
            if previous.kind == ACTION_TOGGLE && action.kind == ACTION_TOGGLE { action.state = previous.state; }
        }
        app.borrow_mut().actions.insert(event_id.clone(), action.clone());
        app.borrow().engine.send(EngineCommand::SetAction(event_id, action));
        refresh_actions_list(&window, &app);
        log_line(&window, &app, &format!("Saved action {}", window.get_action_event()));
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_clear_action(move || {
        let Some(window) = weak.upgrade() else { return; };
        let event_id = event_id(&window.get_action_event()).to_owned();
        app.borrow_mut().actions.remove(&event_id);
        app.borrow().engine.send(EngineCommand::ClearAction(event_id));
        load_action_into_widgets(&window, &Action::default());
        refresh_actions_list(&window, &app);
        log_line(&window, &app, &format!("Cleared action {}", window.get_action_event()));
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_test_action(move || {
        let Some(window) = weak.upgrade() else { return; };
        let action = build_action_from_widgets(&window);
        if !action.enabled() { log_line(&window, &app, "No action to test"); return; }
        app.borrow().engine.send(EngineCommand::RunAction(action));
    });

    let weak = ui.as_weak();
    ui.on_insert_key(move || {
        let Some(window) = weak.upgrade() else { return; };
        let key = window.get_selected_key().to_string();
        if key.is_empty() || key.starts_with("---") { return; }
        if window.get_action_kind() == ACTION_HOTKEY {
            let current = window.get_action_value().to_string();
            let separator = if !current.is_empty() && !current.ends_with(['+', ' ', '\n']) { "+" } else { "" };
            window.set_action_value(format!("{current}{separator}{key}").into());
        } else if window.get_action_kind() == ACTION_MACRO {
            let current = window.get_action_value().to_string();
            window.set_action_value(format!("{current}{key}").into());
        } else {
            window.set_action_kind(ACTION_HOTKEY.into());
            window.set_action_value(key.into());
        }
    });

    for (name, callback) in [
        ("browse_display_image", 0), ("browse_toggle_image_on", 1), ("browse_toggle_image_off", 2),
    ] {
        let weak = ui.as_weak();
        match callback {
            0 => ui.on_browse_display_image(move || { if let Some(window) = weak.upgrade() { browse_image(&window, 0); } }),
            1 => ui.on_browse_toggle_image_on(move || { if let Some(window) = weak.upgrade() { browse_image(&window, 1); } }),
            _ => ui.on_browse_toggle_image_off(move || { if let Some(window) = weak.upgrade() { browse_image(&window, 2); } }),
        }
        let _ = name;
    }

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_load_splash_image(move || {
        let Some(window) = weak.upgrade() else { return; };
        let Some(path) = rfd::FileDialog::new().add_filter("PNG images", &["png"]).pick_file() else { return; };
        let result = image::open(&path).map_err(|error| error.to_string()).and_then(|image| splash::image_to_oled_buffer(&image, true));
        match result {
            Ok(buffer) => {
                app.borrow_mut().splash_buffer = Some(buffer.clone());
                app.borrow().engine.send(EngineCommand::SaveSplash(buffer.clone()));
                if let Ok(preview) = splash::image_buffer_preview(&buffer) { set_preview(&window, &app, &preview); }
                window.set_splash_status(splash_status(&app).into());
                if window.get_connected() { app.borrow().engine.send(EngineCommand::SendBuffer(buffer)); }
                log_line(&window, &app, &format!("Loaded and saved splash from {}", path.display()));
            }
            Err(error) => log_line(&window, &app, &format!("Failed to load splash image: {error}")),
        }
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_splash_save(move || {
        let Some(window) = weak.upgrade() else { return; };
        let config = splash_config_from_widgets(&window);
        app.borrow().engine.send(EngineCommand::SetSplash(config.clone()));
        set_splash_fields(&window, &config);
        window.set_splash_status(splash_status(&app).into());
        log_line(&window, &app, &format!("Saved splash config: mode={} interval={}s idle={}s", config.mode, config.interval, config.idle_timeout));
        if !window.get_connected() { app.borrow().engine.send(EngineCommand::PreviewSplash); }
    });
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_splash_preview(move || {
        if let Some(window) = weak.upgrade() {
            if !window.get_connected() { app.borrow().engine.send(EngineCommand::PreviewSplash); }
        }
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_presence_changed(move || {
        let Some(window) = weak.upgrade() else { return; };
        let presence = PresenceSettings {
            enabled: window.get_presence_enabled(),
            client_id: window.get_presence_client_id().to_string(),
            show_volume: window.get_presence_show_volume(),
            show_media: window.get_presence_show_media(),
            show_toggles: window.get_presence_show_toggles(),
        };
        app.borrow_mut().settings.presence = presence.clone();
        persist_settings(&window, &app);
        app.borrow().engine.send(EngineCommand::ApplyPresence(presence.clone()));
        let enabled = presence.enabled && !presence.client_id.is_empty();
        log_line(&window, &app, if enabled { "Discord presence enabled" } else { "Discord presence disabled" });
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_settings_changed(move || {
        let Some(window) = weak.upgrade() else { return; };
        let mut state = app.borrow_mut();
        state.settings.connect_on_start = window.get_connect_on_start();
        state.settings.start_minimized = window.get_start_minimized();
        let _ = state.settings.save(&state.settings_path);
        state.engine.send(EngineCommand::SetAutoReconnect(state.settings.connect_on_start));
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_poll_messages(move || {
        let Some(window) = weak.upgrade() else { return; };
        poll_engine_events(&window, &app);
    });
    ui.on_watchdog_tick(|| {});
}

fn wire_window_close(ui: &MainWindow, engine: EngineHandle, has_tray: bool) {
    ui.window().on_close_requested(move || {
        if !has_tray {
            engine.stop();
            slint::quit_event_loop().ok();
        }
        slint::CloseRequestResponse::HideWindow
    });
}

fn poll_engine_events(ui: &MainWindow, state: &Rc<RefCell<UiState>>) {
    let events = state.borrow().events.try_iter().collect::<Vec<_>>();
    for event in events {
        match event {
            UiEvent::Status { text, connected, port } => {
                ui.set_status_text(text.into());
                ui.set_connected(connected);
                if let Some(port) = port {
                    let mut app = state.borrow_mut();
                    if app.settings.connect_on_start {
                        app.settings.port = Some(port);
                        let _ = app.settings.save(&app.settings_path);
                    }
                }
            }
            UiEvent::Log(message) => log_line(ui, state, &message),
            UiEvent::KeyState { key, pressed } if (1..=12).contains(&key) => set_key_pressed(ui, key as i32, pressed),
            UiEvent::EncoderState { direction, pressed } => {
                if let Some(direction) = direction {
                    ui.set_encoder_direction(direction.into());
                    let generation = state.borrow().encoder_feedback_generation.get().wrapping_add(1);
                    state.borrow().encoder_feedback_generation.set(generation);
                    let weak = ui.as_weak();
                    let app = state.clone();
                    slint::Timer::single_shot(Duration::from_millis(350), move || {
                        if app.borrow().encoder_feedback_generation.get() == generation {
                            if let Some(window) = weak.upgrade() { window.set_encoder_direction("".into()); }
                        }
                    });
                }
                if let Some(pressed) = pressed { ui.set_encoder_btn_pressed(pressed); }
            }
            UiEvent::DisplayLines(lines) => set_preview(ui, state, &splash::preview_rgba(&splash::lines_image(&lines))),
            UiEvent::DisplayBuffer(buffer) => match splash::image_buffer_preview(&buffer) {
                Ok(preview) => set_preview(ui, state, &preview),
                Err(error) => log_line(ui, state, &format!("Invalid display buffer: {error}")),
            },
            UiEvent::Ports { ports, preferred_port } => set_ports(ui, ports, preferred_port),
            UiEvent::Actions(actions) => {
                state.borrow_mut().actions = actions;
                refresh_actions_list(ui, state);
            }
            UiEvent::ToggleState { event_id, state: current } => {
                if let Some(action) = state.borrow_mut().actions.get_mut(&event_id) { action.state = current; }
                refresh_actions_list(ui, state);
            }
            UiEvent::KeyState { .. } => {}
        }
    }
}

fn set_key_pressed(ui: &MainWindow, key: i32, pressed: bool) {
    match key {
        1 => ui.set_key_1_pressed(pressed), 2 => ui.set_key_2_pressed(pressed),
        3 => ui.set_key_3_pressed(pressed), 4 => ui.set_key_4_pressed(pressed),
        5 => ui.set_key_5_pressed(pressed), 6 => ui.set_key_6_pressed(pressed),
        7 => ui.set_key_7_pressed(pressed), 8 => ui.set_key_8_pressed(pressed),
        9 => ui.set_key_9_pressed(pressed), 10 => ui.set_key_10_pressed(pressed),
        11 => ui.set_key_11_pressed(pressed), 12 => ui.set_key_12_pressed(pressed),
        _ => {}
    }
}

fn set_ports(ui: &MainWindow, ports: Vec<PortInfo>, preferred_port: Option<String>) {
    let current_port = ui.get_port_text().to_string();
    let devices = ports.iter().map(|port| SharedString::from(port.device.clone())).collect::<Vec<_>>();
    let selected_index = select_port_index(&ports, &current_port, preferred_port.as_deref());
    ui.set_port_list(model(devices.clone()));
    if let Some(index) = selected_index {
        ui.set_port_index(index as i32);
        ui.set_port_text(devices[index].clone());
    } else {
        ui.set_port_index(-1);
        ui.set_port_text(SharedString::default());
    }
}

fn select_port_index(ports: &[PortInfo], current_port: &str, preferred_port: Option<&str>) -> Option<usize> {
    ports.iter().position(|port| port.device == current_port)
        .or_else(|| preferred_port.and_then(|preferred| ports.iter().position(|port| port.device == preferred)))
        .or_else(|| (!ports.is_empty()).then_some(0))
}

fn select_action(ui: &MainWindow, state: &Rc<RefCell<UiState>>, selected: &str) {
    load_selected_action(ui, state, event_label(selected).to_owned());
    let event = selected.to_owned();
    let index = state.borrow().actions.keys().position(|item| *item == event).map(|index| index as i32).unwrap_or(-1);
    ui.set_selected_action_index(index);
}

fn load_selected_action(ui: &MainWindow, state: &Rc<RefCell<UiState>>, label: String) {
    let event = event_id(&label).to_owned();
    state.borrow_mut().selected_event = event.clone();
    ui.set_action_event(label.into());
    let action = state.borrow().actions.get(&event).cloned().unwrap_or_default();
    load_action_into_widgets(ui, &action);
}

fn load_action_into_widgets(ui: &MainWindow, action: &Action) {
    let action = action.clone().normalized();
    ui.set_action_kind(action.kind.clone().into());
    ui.set_action_value(if matches!(action.kind.as_str(), ACTION_HOTKEY | ACTION_MACRO) { action.value.clone().into() } else { SharedString::default() });
    if action.kind == ACTION_VOLUME && VOLUME_VALUES.contains(&action.value.as_str()) { ui.set_volume_value(action.value.clone().into()); }
    if action.kind == ACTION_MEDIA && MEDIA_VALUES.contains(&action.value.as_str()) { ui.set_media_value(action.value.clone().into()); }
    if action.kind == ACTION_DISCORD && DISCORD_VALUES.contains(&action.value.as_str()) { ui.set_discord_value(action.value.clone().into()); }
    ui.set_toggle_action_on(action.action_on.into());
    ui.set_toggle_action_off(action.action_off.into());
    ui.set_toggle_image_on(action.image_on.into());
    ui.set_toggle_image_off(action.image_off.into());
    ui.set_display_kind(action.display.into());
    ui.set_display_value(action.display_value.into());
}

fn build_action_from_widgets(ui: &MainWindow) -> Action {
    let kind = ui.get_action_kind().to_string();
    let value = match kind.as_str() {
        ACTION_VOLUME => valid_or(&ui.get_volume_value(), VOLUME_VALUES, VOLUME_VALUES[0]),
        ACTION_MEDIA => valid_or(&ui.get_media_value(), MEDIA_VALUES, MEDIA_VALUES[0]),
        ACTION_DISCORD => valid_or(&ui.get_discord_value(), DISCORD_VALUES, DISCORD_VALUES[0]),
        ACTION_TOGGLE => String::new(),
        _ => ui.get_action_value().to_string(),
    };
    let display = valid_or(&ui.get_display_kind(), actions::DISPLAY_TYPES, DISPLAY_NONE);
    Action {
        kind: valid_or(&ui.get_action_kind(), actions::ACTION_TYPES, ACTION_DISABLED),
        value,
        display: display.clone(),
        display_value: if display == DISPLAY_TEXT || display == DISPLAY_IMAGE { ui.get_display_value().to_string() } else { String::new() },
        state: false,
        action_on: ui.get_toggle_action_on().to_string(),
        action_off: ui.get_toggle_action_off().to_string(),
        image_on: ui.get_toggle_image_on().to_string(),
        image_off: ui.get_toggle_image_off().to_string(),
    }
}

fn valid_or(value: &str, valid: &[&str], fallback: &str) -> String {
    if valid.contains(&value) { value.to_owned() } else { fallback.to_owned() }
}

fn refresh_actions_list(ui: &MainWindow, state: &Rc<RefCell<UiState>>) {
    let actions = state.borrow().actions.iter().map(|(event_id, action)| {
        let label = event_label(event_id);
        let detail = if action.kind == ACTION_TOGGLE { if action.state { "ON".to_owned() } else { "OFF".to_owned() } } else { short_value(&action.value, 56) };
        format!("{label}  |  {}  |  {detail}", action.kind)
    }).map(SharedString::from).collect();
    ui.set_actions_model(model(actions));
}

fn short_value(value: &str, limit: usize) -> String {
    let value = value.lines().collect::<Vec<_>>().join(" ");
    if value.chars().count() <= limit { return value; }
    format!("{}...", value.chars().take(limit - 3).collect::<String>())
}

fn browse_image(ui: &MainWindow, field: u8) {
    let Some(path) = rfd::FileDialog::new().add_filter("Images", &["png", "gif", "ppm", "pgm", "jpg", "jpeg", "bmp"]).pick_file() else { return; };
    match field {
        0 => { ui.set_display_kind(DISPLAY_IMAGE.into()); ui.set_display_value(path.display().to_string().into()); }
        1 => ui.set_toggle_image_on(path.display().to_string().into()),
        _ => ui.set_toggle_image_off(path.display().to_string().into()),
    }
}

fn splash_config_from_widgets(ui: &MainWindow) -> SplashConfig {
    let parse_float = |value: SharedString| value.to_string().parse::<f64>().ok().filter(|value| value.is_finite()).unwrap_or(2.0).max(0.2);
    let parse_int = |value: SharedString, low: u32, high: u32, default: u32| value.to_string().parse::<f64>().ok().map(|value| value as u32).unwrap_or(default).clamp(low, high);
    SplashConfig {
        mode: valid_or(&ui.get_splash_mode(), SPLASH_MODES, SPLASH_MODE_STATIC),
        interval: parse_float(ui.get_splash_interval()),
        idle_timeout: parse_float(ui.get_splash_idle()),
        template: ui.get_splash_template().to_string(),
        font_size: parse_int(ui.get_splash_font_size(), 8, 24, 12),
        alignment: valid_or(&ui.get_splash_alignment(), &["left", "center"], "left"),
        line_spacing: parse_int(ui.get_splash_line_spacing(), 0, 8, 2),
    }.normalized()
}

fn set_splash_fields(ui: &MainWindow, config: &SplashConfig) {
    ui.set_splash_mode(config.mode.clone().into());
    ui.set_splash_interval(format_float(config.interval).into());
    ui.set_splash_idle(format_float(config.idle_timeout).into());
    ui.set_splash_template(config.template.clone().into());
    ui.set_splash_font_size(config.font_size.to_string().into());
    ui.set_splash_line_spacing(config.line_spacing.to_string().into());
    ui.set_splash_alignment(config.alignment.clone().into());
}

fn format_float(value: f64) -> String {
    let text = format!("{value:.1}");
    text.strip_suffix(".0").unwrap_or(&text).to_owned()
}

fn splash_status(state: &Rc<RefCell<UiState>>) -> String {
    let app = state.borrow();
    let config = splash::load_config(&app.data_dir.join("splash_config.json"));
    if config.mode == SPLASH_MODE_STATIC {
        let path = app.data_dir.join("splash.bin");
        if let Some(buffer) = &app.splash_buffer { return format!("Splash ready: {} ({} bytes)", path.file_name().and_then(|name| name.to_str()).unwrap_or("splash.bin"), buffer.len()); }
        if path.exists() { return format!("Splash file present: {}", path.file_name().and_then(|name| name.to_str()).unwrap_or("splash.bin")); }
        format!("No splash saved at {}", path.file_name().and_then(|name| name.to_str()).unwrap_or("splash.bin"))
    } else { format!("Splash mode: {} (auto-refresh)", config.mode) }
}

fn persist_settings(ui: &MainWindow, state: &Rc<RefCell<UiState>>) {
    let app = state.borrow();
    if let Err(error) = app.settings.save(&app.settings_path) { log_line(ui, state, &format!("Failed to save settings: {error}")); }
}

fn log_line(ui: &MainWindow, state: &Rc<RefCell<UiState>>, message: &str) {
    let mut app = state.borrow_mut();
    app.logs.insert(0, message.into());
    app.logs.truncate(500);
    ui.set_log_lines(model(app.logs.clone()));
}

fn set_preview(ui: &MainWindow, state: &Rc<RefCell<UiState>>, preview: &RgbaImage) {
    let pixels = SharedPixelBuffer::clone_from_slice(preview.as_raw(), preview.width(), preview.height());
    ui.set_oled_preview_image(slint::Image::from_rgba8(pixels));
    state.borrow().preview_counter.set(state.borrow().preview_counter.get() + 1);
}

fn key_groups() -> Vec<(&'static str, Vec<String>)> {
    let letters = ('a'..='z').map(|letter| letter.to_string()).collect();
    let digits = (0..=9).map(|number| number.to_string()).collect();
    let functions = (1..=24).map(|number| format!("f{number}")).collect();
    vec![
        ("Modifiers", ["ctrl", "shift", "alt", "win"].map(str::to_owned).to_vec()),
        ("Letters", letters),
        ("Digits", digits),
        ("Function keys", functions),
        ("Navigation", ["left", "right", "up", "down", "home", "end", "pageup", "pagedown"].map(str::to_owned).to_vec()),
        ("Editing", ["backspace", "tab", "enter", "esc", "space", "insert", "delete", "printscreen", "pause", "capslock", "menu"].map(str::to_owned).to_vec()),
        ("Numpad", ["numpad0", "numpad1", "numpad2", "numpad3", "numpad4", "numpad5", "numpad6", "numpad7", "numpad8", "numpad9", "add", "subtract", "multiply", "divide", "decimal"].map(str::to_owned).to_vec()),
        ("Media / browser", ["media_play_pause", "media_next", "media_previous", "media_stop", "volume_up", "volume_down", "volume_mute", "browser_back", "browser_forward", "browser_refresh"].map(str::to_owned).to_vec()),
    ]
}

fn model(values: Vec<SharedString>) -> slint::ModelRc<SharedString> {
    slint::ModelRc::new(slint::VecModel::from(values))
}

fn create_tray() -> Result<tray_icon::TrayIcon, Box<dyn std::error::Error>> {
    let icon_image = image::load_from_memory(include_bytes!("ui/icon_win.png"))?.to_rgba8();
    let icon = Icon::from_rgba(icon_image.as_raw().clone(), icon_image.width(), icon_image.height())?;
    let menu = Menu::new();
    let show = MenuItem::with_id("show", "Show", true, None);
    let quit = MenuItem::with_id("quit", "Quit", true, None);
    menu.append(&show)?;
    menu.append(&quit)?;
    Ok(TrayIconBuilder::new().with_icon(icon).with_tooltip("Pico Keypad").with_menu(Box::new(menu)).build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ports(devices: &[&str]) -> Vec<PortInfo> {
        devices.iter().map(|device| PortInfo { device: (*device).into(), label: String::new() }).collect()
    }

    #[test]
    fn keeps_current_port_when_it_is_detected() {
        let detected = ports(&["COM3", "COM5"]);
        assert_eq!(select_port_index(&detected, "COM5", Some("COM3")), Some(1));
    }

    #[test]
    fn selects_detected_preferred_port_when_current_is_missing() {
        let detected = ports(&["COM3", "COM5"]);
        assert_eq!(select_port_index(&detected, "", Some("COM5")), Some(1));
    }

    #[test]
    fn falls_back_to_first_detected_port_when_saved_port_is_stale() {
        let detected = ports(&["COM3", "COM7"]);
        assert_eq!(select_port_index(&detected, "COM5", Some("COM5")), Some(0));
    }

    #[test]
    fn leaves_selection_empty_when_no_ports_are_detected() {
        assert_eq!(select_port_index(&[], "COM5", Some("COM5")), None);
    }
}
