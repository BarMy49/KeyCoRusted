use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use image::{GrayImage, RgbaImage};
use slint::{SharedPixelBuffer, SharedString};
use tray_icon::{
    Icon, TrayIconBuilder,
    menu::{Menu, MenuEvent, MenuItem},
};

use crate::{
    actions::{
        self, ACTION_DISABLED, ACTION_DISCORD, ACTION_HOTKEY, ACTION_MACRO, ACTION_MEDIA,
        ACTION_TOGGLE, ACTION_VOLUME, Action, DISCORD_VALUES, DISPLAY_DISCORD, DISPLAY_IMAGE,
        DISPLAY_MEDIA, DISPLAY_NONE, DISPLAY_TEXT, DISPLAY_VOLUME, MEDIA_VALUES, VOLUME_VALUES,
    },
    engine::{EngineCommand, EngineHandle, PortInfo, UiEvent},
    protocol::{DISPLAY_HEIGHT, DISPLAY_WIDTH, DeviceInfo},
    splash::{self, SPLASH_MODE_STATIC, SPLASH_MODES, SplashConfig},
    store::{
        ActionStore, AppSettings, EVENTS, PresenceSettings, app_data_dir, event_id, event_label,
    },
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
    #[arg(long)]
    pub data_dir: Option<PathBuf>,
}

struct UiState {
    engine: EngineHandle,
    events: crate::events::UiEventReceiver,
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
    run_with_setup(args, |_, _| {})
}

fn run_with_setup(
    args: Args,
    setup: impl FnOnce(&MainWindow, &Rc<RefCell<UiState>>),
) -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = args.data_dir.unwrap_or_else(app_data_dir);
    let _data_lock = crate::storage::DataLock::acquire(&data_dir)?;
    let settings_path = data_dir.join("settings.json");
    let settings = AppSettings::load(&settings_path);
    let initial_port = args.port.clone().or_else(|| settings.port.clone());
    let start_minimized = args.minimized || settings.start_minimized;
    let action_path = args
        .actions
        .unwrap_or_else(|| data_dir.join("actions.json"));
    let action_parent = action_path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let _action_lock =
        if std::fs::canonicalize(action_parent).ok() != std::fs::canonicalize(&data_dir).ok() {
            Some(crate::storage::DataLock::acquire(action_parent)?)
        } else {
            None
        };
    let actions = ActionStore::load(action_path.clone()).actions;
    let (event_sender, event_receiver) = crate::events::channel();
    let ui = MainWindow::new()?;
    let engine = EngineHandle::start(
        data_dir.clone(),
        action_path.clone(),
        initial_port.clone(),
        event_sender,
    )?;
    engine.send(EngineCommand::ApplyPresence(settings.presence.clone()));
    engine.send(EngineCommand::SetAutoReconnect(settings.connect_on_start));
    engine.send(EngineCommand::RefreshPorts);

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
        engine.send(EngineCommand::Connect(initial_port));
    }

    if let Some(buffer) = state.borrow().splash_buffer.clone() {
        if let Ok(preview) = splash::image_buffer_preview(&buffer) {
            set_preview(&ui, &state, &preview);
        }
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
    menu_timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(100),
        move || {
            for event in menu_receiver.try_iter() {
                let id = event.id().0.as_str();
                if id == "show" {
                    if let Some(window) = weak.upgrade() {
                        let _ = window.show();
                    }
                } else if id == "quit" {
                    engine_for_tray.stop();
                    slint::quit_event_loop().ok();
                }
            }
        },
    );

    setup(&ui, &state);
    let result = slint::run_event_loop_until_quit();
    engine.shutdown();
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
    ui.set_device_busy(false);
    ui.set_encoder_step_label(SharedString::default());
    set_device_details(ui, None);
    ui.set_action_events(model(
        EVENTS
            .iter()
            .map(|(_, label)| SharedString::from(*label))
            .collect(),
    ));
    ui.set_action_kinds(model(
        actions::ACTION_TYPES
            .iter()
            .map(|kind| SharedString::from(*kind))
            .collect(),
    ));
    ui.set_volume_values(model(
        VOLUME_VALUES
            .iter()
            .map(|value| SharedString::from(*value))
            .collect(),
    ));
    ui.set_media_values(model(
        MEDIA_VALUES
            .iter()
            .map(|value| SharedString::from(*value))
            .collect(),
    ));
    ui.set_discord_values(model(
        DISCORD_VALUES
            .iter()
            .map(|value| SharedString::from(*value))
            .collect(),
    ));
    ui.set_display_kinds(model(
        actions::DISPLAY_TYPES
            .iter()
            .map(|value| SharedString::from(*value))
            .collect(),
    ));
    ui.set_splash_modes(model(
        SPLASH_MODES
            .iter()
            .map(|value| SharedString::from(*value))
            .collect(),
    ));
    ui.set_splash_alignments(model(vec!["left".into(), "center".into()]));
    ui.set_action_event("Key 1 press".into());
    ui.set_action_kind(ACTION_DISABLED.into());
    ui.set_volume_value(VOLUME_VALUES[0].into());
    ui.set_media_value(MEDIA_VALUES[0].into());
    ui.set_discord_value(DISCORD_VALUES[0].into());
    ui.set_display_kind(DISPLAY_NONE.into());
    ui.set_presence_enabled(settings.presence.enabled);
    ui.set_presence_client_id(settings.presence.client_id.into());
    ui.set_presence_client_secret(settings.presence.client_secret.into());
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
    load_action_into_widgets(
        ui,
        &state
            .borrow()
            .actions
            .get("key:1:down")
            .cloned()
            .unwrap_or_default(),
    );
    refresh_actions_list(ui, state);
    ui.set_wd_timer_running(false);
}

fn wire_callbacks(ui: &MainWindow, state: &Rc<RefCell<UiState>>) {
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_toggle_connection(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if window.get_connected() {
            app.borrow()
                .engine
                .send(EngineCommand::ToggleConnection(None));
        } else {
            let port = window.get_port_text().to_string();
            window.set_status_text("Connecting...".into());
            app.borrow()
                .engine
                .send(EngineCommand::ToggleConnection(Some(port)));
        }
    });

    let app = state.clone();
    ui.on_refresh_ports(move || app.borrow().engine.send(EngineCommand::RefreshPorts));

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_key_clicked(move |key| {
        if let Some(window) = weak.upgrade() {
            select_action(&window, &app, &format!("key:{key}:down"));
        }
    });
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_encoder_ccw_clicked(move || {
        if let Some(window) = weak.upgrade() {
            select_action(&window, &app, "encoder:ccw");
        }
    });
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_encoder_cw_clicked(move || {
        if let Some(window) = weak.upgrade() {
            select_action(&window, &app, "encoder:cw");
        }
    });
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_encoder_btn_clicked(move || {
        if let Some(window) = weak.upgrade() {
            select_action(&window, &app, "encoder:button_down");
        }
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_action_event_changed(move |label| {
        if let Some(window) = weak.upgrade() {
            load_selected_action(&window, &app, label.to_string());
        }
    });
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_action_kind_changed(move |kind| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if kind == ACTION_VOLUME {
            if window.get_volume_value().is_empty() {
                window.set_volume_value(VOLUME_VALUES[0].into());
            }
            if window.get_display_kind() == DISPLAY_NONE {
                window.set_display_kind(DISPLAY_VOLUME.into());
            }
        } else if kind == ACTION_MEDIA {
            if window.get_media_value().is_empty() {
                window.set_media_value(MEDIA_VALUES[0].into());
            }
            if window.get_display_kind() == DISPLAY_NONE {
                window.set_display_kind(DISPLAY_MEDIA.into());
            }
        } else if kind == ACTION_DISCORD {
            if window.get_discord_value().is_empty() {
                window.set_discord_value(DISCORD_VALUES[0].into());
            }
            if window.get_display_kind() == DISPLAY_NONE {
                window.set_display_kind(DISPLAY_DISCORD.into());
            }
        } else if kind == ACTION_MACRO && window.get_action_value().is_empty() {
            window.set_action_value(
                "hotkey: ctrl+c\nsleep: 100\nhotkey: ctrl+v\ndisplay: COPIED | TO CLIPBOARD".into(),
            );
        }
        let _ = &app;
    });
    let weak = ui.as_weak();
    ui.on_display_kind_changed(move |kind| {
        if let Some(window) = weak.upgrade()
            && kind == DISPLAY_TEXT
            && window.get_display_value().is_empty()
        {
            window.set_display_value("Button {volume}%\n{mute}".into());
        }
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_action_item_selected(move |index| {
        if index < 0 {
            return;
        }
        let Some(window) = weak.upgrade() else {
            return;
        };
        let action_items = app
            .borrow()
            .actions
            .iter()
            .map(|(event, action)| (event.clone(), action.clone()))
            .collect::<Vec<_>>();
        if let Some((selected, _)) = action_items.get(index as usize) {
            select_action(&window, &app, selected);
        }
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_save_action(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let event_id = event_id(&window.get_action_event()).to_owned();
        let mut action = build_action_from_widgets(&window);
        if let Some(previous) = app.borrow().actions.get(&event_id)
            && previous.kind == action.kind
            && matches!(action.kind.as_str(), ACTION_TOGGLE | ACTION_DISCORD)
        {
            action.state = previous.state;
        }
        if let Err(error) = action.validate() {
            log_line(&window, &app, &format!("Invalid action: {error}"));
            return;
        }
        app.borrow()
            .engine
            .send(EngineCommand::SetAction(event_id, action));
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_clear_action(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let event_id = event_id(&window.get_action_event()).to_owned();
        app.borrow()
            .engine
            .send(EngineCommand::ClearAction(event_id));
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_test_action(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let action = build_action_from_widgets(&window);
        if !action.enabled() {
            log_line(&window, &app, "No action to test");
            return;
        }
        app.borrow().engine.send(EngineCommand::RunAction(action));
    });

    let weak = ui.as_weak();
    ui.on_insert_key(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let key = window.get_selected_key().to_string();
        if key.is_empty() || key.starts_with("---") {
            return;
        }
        if window.get_action_kind() == ACTION_HOTKEY {
            let current = window.get_action_value().to_string();
            let separator = if !current.is_empty() && !current.ends_with(['+', ' ', '\n']) {
                "+"
            } else {
                ""
            };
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
        ("browse_display_image", 0),
        ("browse_toggle_image_on", 1),
        ("browse_toggle_image_off", 2),
        ("browse_toggle_display_on", 3),
        ("browse_toggle_display_off", 4),
    ] {
        let weak = ui.as_weak();
        match callback {
            0 => ui.on_browse_display_image(move || {
                if let Some(window) = weak.upgrade() {
                    browse_image(&window, 0);
                }
            }),
            1 => ui.on_browse_toggle_image_on(move || {
                if let Some(window) = weak.upgrade() {
                    browse_image(&window, 1);
                }
            }),
            2 => ui.on_browse_toggle_image_off(move || {
                if let Some(window) = weak.upgrade() {
                    browse_image(&window, 2);
                }
            }),
            3 => ui.on_browse_toggle_display_on(move || {
                if let Some(window) = weak.upgrade() {
                    browse_image(&window, 3);
                }
            }),
            _ => ui.on_browse_toggle_display_off(move || {
                if let Some(window) = weak.upgrade() {
                    browse_image(&window, 4);
                }
            }),
        }
        let _ = name;
    }

    let weak = ui.as_weak();
    ui.on_load_splash_image(move || {
        let weak = weak.clone();
        pick_file_in_background("PNG images", &["png"], move |path| {
            if let Some(window) = weak.upgrade() {
                window.invoke_splash_image_chosen(path.display().to_string().into());
            }
        });
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_splash_image_chosen(move |path| {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let result =
            splash::open_image(&path).and_then(|image| splash::image_to_oled_buffer(&image, true));
        match result {
            Ok(buffer) => {
                app.borrow()
                    .engine
                    .send(EngineCommand::SaveSplash(buffer.clone()));
                if let Ok(preview) = splash::image_buffer_preview(&buffer) {
                    set_preview(&window, &app, &preview);
                }
                if window.get_connected() {
                    app.borrow().engine.send(EngineCommand::SendBuffer(buffer));
                }
            }
            Err(error) => log_line(
                &window,
                &app,
                &format!("Failed to load splash image: {error}"),
            ),
        }
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_splash_save(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let config = splash_config_from_widgets(&window);
        app.borrow()
            .engine
            .send(EngineCommand::SetSplash(config.clone()));
        set_splash_fields(&window, &config);
        app.borrow().engine.send(EngineCommand::PreviewSplash);
    });
    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_splash_preview(move || {
        if weak.upgrade().is_some() {
            app.borrow().engine.send(EngineCommand::PreviewSplash);
        }
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_presence_changed(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let presence = PresenceSettings {
            enabled: window.get_presence_enabled(),
            client_id: window.get_presence_client_id().to_string(),
            client_secret: window.get_presence_client_secret().trim().to_string(),
            show_volume: window.get_presence_show_volume(),
            show_media: window.get_presence_show_media(),
            show_toggles: window.get_presence_show_toggles(),
        };
        let mut settings = app.borrow().settings.clone();
        settings.presence = presence.clone();
        if !persist_settings(&window, &app, settings) {
            return;
        }
        app.borrow()
            .engine
            .send(EngineCommand::ApplyPresence(presence.clone()));
        let enabled = presence.enabled && !presence.client_id.is_empty();
        log_line(
            &window,
            &app,
            if enabled {
                "Discord presence enabled"
            } else {
                "Discord presence disabled"
            },
        );
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_settings_changed(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let mut settings = app.borrow().settings.clone();
        settings.connect_on_start = window.get_connect_on_start();
        settings.start_minimized = window.get_start_minimized();
        if persist_settings(&window, &app, settings.clone()) {
            app.borrow()
                .engine
                .send(EngineCommand::SetAutoReconnect(settings.connect_on_start));
        }
    });

    let weak = ui.as_weak();
    let app = state.clone();
    ui.on_poll_messages(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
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
    let events = state
        .borrow()
        .events
        .try_iter()
        .take(256)
        .collect::<Vec<_>>();
    for event in events {
        match event {
            UiEvent::Status {
                text,
                connected,
                port,
            } => {
                ui.set_status_text(text.into());
                ui.set_connected(connected);
                if let Some(port) = port {
                    let mut settings = state.borrow().settings.clone();
                    if settings.connect_on_start && settings.port.as_ref() != Some(&port) {
                        settings.port = Some(port);
                        persist_settings(ui, state, settings);
                    }
                }
            }
            UiEvent::DeviceInfo(info) => set_device_details(ui, info.as_ref()),
            UiEvent::DeviceMode(busy) => ui.set_device_busy(busy),
            UiEvent::Log(message) => log_line(ui, state, &message),
            UiEvent::KeyState { key, pressed } if (1..=12).contains(&key) => {
                set_key_pressed(ui, key as i32, pressed)
            }
            UiEvent::EncoderState {
                direction,
                steps,
                pressed,
            } => {
                if let Some(direction) = direction {
                    ui.set_encoder_direction(direction.into());
                    let label = if steps.unsigned_abs() > 1 {
                        format!("×{}", steps.unsigned_abs())
                    } else {
                        Default::default()
                    };
                    ui.set_encoder_step_label(label.into());
                    let generation = state
                        .borrow()
                        .encoder_feedback_generation
                        .get()
                        .wrapping_add(1);
                    state.borrow().encoder_feedback_generation.set(generation);
                    let weak = ui.as_weak();
                    let app = state.clone();
                    slint::Timer::single_shot(Duration::from_millis(350), move || {
                        if app.borrow().encoder_feedback_generation.get() == generation
                            && let Some(window) = weak.upgrade()
                        {
                            window.set_encoder_direction("".into());
                            window.set_encoder_step_label(SharedString::default());
                        }
                    });
                }
                if let Some(pressed) = pressed {
                    ui.set_encoder_btn_pressed(pressed);
                    ui.set_encoder_step_label(SharedString::default());
                }
            }
            UiEvent::DisplayLines(lines) => match splash::lines_image(&lines) {
                Ok(image) => set_preview(ui, state, &splash::preview_rgba(&image)),
                Err(error) => log_line(ui, state, &error),
            },
            UiEvent::DisplayBuffer(buffer) => match splash::image_buffer_preview(&buffer) {
                Ok(preview) => set_preview(ui, state, &preview),
                Err(error) => log_line(ui, state, &format!("Invalid display buffer: {error}")),
            },
            UiEvent::Ports {
                ports,
                preferred_port,
            } => set_ports(ui, ports, preferred_port),
            UiEvent::Actions(actions) => {
                state.borrow_mut().actions = actions;
                refresh_actions_list(ui, state);
            }
            UiEvent::ToggleState {
                event_id,
                state: current,
            } => {
                if let Some(action) = state.borrow_mut().actions.get_mut(&event_id) {
                    action.state = current;
                }
                refresh_actions_list(ui, state);
            }
            UiEvent::KeyState { .. } => {}
            UiEvent::OperationResult { operation, result } => {
                let message = match result {
                    Ok(()) => format!("{operation}: saved"),
                    Err(error) => format!("{operation} failed: {error}"),
                };
                log_line(ui, state, &message);
            }
            UiEvent::SplashSaved(config) => {
                set_splash_fields(ui, &config);
                ui.set_splash_status(splash_status(state).into());
            }
            UiEvent::SplashBufferSaved(buffer) => {
                state.borrow_mut().splash_buffer = Some(buffer);
                ui.set_splash_status(splash_status(state).into());
            }
            UiEvent::ActionCleared(event_id) => {
                if state.borrow().selected_event == event_id {
                    load_action_into_widgets(ui, &Action::default());
                }
            }
        }
    }
}

fn set_device_details(ui: &MainWindow, info: Option<&DeviceInfo>) {
    let Some(info) = info else {
        ui.set_device_name("Not detected".into());
        ui.set_device_protocol("Waiting for firmware metadata".into());
        ui.set_device_display_details("Display information unavailable".into());
        ui.set_device_matrix_details("Matrix information unavailable".into());
        ui.set_device_encoder_details("Encoder information unavailable".into());
        ui.set_device_info_note("Firmware sends hardware details only at device startup. A later connection works without them.".into());
        ui.set_device_info_warning(false);
        return;
    };

    ui.set_device_name(info.device.as_deref().unwrap_or("Unknown firmware").into());
    let protocol = info
        .protocol
        .map(|version| format!("Protocol {version}"))
        .unwrap_or_else(|| "Protocol unknown".into());
    ui.set_device_protocol(protocol.into());

    let display = match (
        info.display_ready,
        info.display_width,
        info.display_height,
        info.display_buffer_bytes,
    ) {
        (Some(ready), Some(width), Some(height), Some(bytes)) => format!(
            "{} · {width} × {height} px · {bytes} bytes",
            if ready { "Ready" } else { "Unavailable" },
        ),
        (Some(ready), _, _, _) => {
            if ready {
                "Ready".into()
            } else {
                "Unavailable".into()
            }
        }
        _ => "Not reported".into(),
    };
    ui.set_device_display_details(display.into());

    let rows = if info.row_pins.is_empty() {
        "rows unknown".into()
    } else {
        format!("rows GP{}", join_pins(&info.row_pins))
    };
    let cols = if info.col_pins.is_empty() {
        "columns unknown".into()
    } else {
        format!("columns GP{}", join_pins(&info.col_pins))
    };
    let matrix_size = match (info.matrix_rows, info.matrix_cols) {
        (Some(rows), Some(cols)) => format!("{rows} × {cols}"),
        _ => "Matrix".into(),
    };
    ui.set_device_matrix_details(format!("{matrix_size} · {rows} · {cols}").into());

    let pin = |name: &str, value: Option<i64>| value.map(|pin| format!("{name} GP{pin}"));
    let encoder_pins = [
        pin("A", info.encoder_a_pin),
        pin("B", info.encoder_b_pin),
        pin("Button", info.encoder_button_pin),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>();
    ui.set_device_encoder_details(if encoder_pins.is_empty() {
        "Not reported".into()
    } else {
        encoder_pins.join(" · ").into()
    });

    let mut warnings = Vec::new();
    let unsupported_protocol = info.protocol.is_some_and(|version| version != 1);
    let unsupported_display = info.has_display_geometry() && !info.has_supported_display();
    if unsupported_protocol {
        warnings.push("This app supports firmware protocol 1".to_owned());
    }
    if unsupported_display {
        warnings.push(format!(
            "This app expects a {DISPLAY_WIDTH}×{DISPLAY_HEIGHT} OLED with a {}-byte buffer",
            crate::protocol::DISPLAY_BUFFER_SIZE
        ));
    }
    if let Some(error) = &info.display_error {
        warnings.push(format!("OLED error: {error}"));
    }
    if warnings.is_empty() && info.protocol.is_none() {
        warnings.push("Firmware metadata is incomplete.".to_owned());
    }
    if warnings.is_empty() && info.display_ready == Some(false) {
        warnings
            .push("The display is unavailable; the firmware will retry initialization.".to_owned());
    }
    let warning = !warnings.is_empty();
    ui.set_device_info_note(warnings.join(" ").into());
    ui.set_device_info_warning(warning);
}

fn join_pins(pins: &[i64]) -> String {
    pins.iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", GP")
}

fn set_key_pressed(ui: &MainWindow, key: i32, pressed: bool) {
    match key {
        1 => ui.set_key_1_pressed(pressed),
        2 => ui.set_key_2_pressed(pressed),
        3 => ui.set_key_3_pressed(pressed),
        4 => ui.set_key_4_pressed(pressed),
        5 => ui.set_key_5_pressed(pressed),
        6 => ui.set_key_6_pressed(pressed),
        7 => ui.set_key_7_pressed(pressed),
        8 => ui.set_key_8_pressed(pressed),
        9 => ui.set_key_9_pressed(pressed),
        10 => ui.set_key_10_pressed(pressed),
        11 => ui.set_key_11_pressed(pressed),
        12 => ui.set_key_12_pressed(pressed),
        _ => {}
    }
}

fn set_ports(ui: &MainWindow, ports: Vec<PortInfo>, preferred_port: Option<String>) {
    let current_port = ui.get_port_text().to_string();
    let devices = ports
        .iter()
        .map(|port| SharedString::from(port.device.clone()))
        .collect::<Vec<_>>();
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

fn select_port_index(
    ports: &[PortInfo],
    current_port: &str,
    preferred_port: Option<&str>,
) -> Option<usize> {
    ports
        .iter()
        .position(|port| port.device == current_port)
        .or_else(|| {
            preferred_port
                .and_then(|preferred| ports.iter().position(|port| port.device == preferred))
        })
        .or_else(|| (!ports.is_empty()).then_some(0))
}

fn select_action(ui: &MainWindow, state: &Rc<RefCell<UiState>>, selected: &str) {
    load_selected_action(ui, state, event_label(selected).to_owned());
    let event = selected.to_owned();
    let index = state
        .borrow()
        .actions
        .keys()
        .position(|item| *item == event)
        .map(|index| index as i32)
        .unwrap_or(-1);
    ui.set_selected_action_index(index);
}

fn load_selected_action(ui: &MainWindow, state: &Rc<RefCell<UiState>>, label: String) {
    let event = event_id(&label).to_owned();
    state.borrow_mut().selected_event = event.clone();
    ui.set_action_event(label.into());
    let action = state
        .borrow()
        .actions
        .get(&event)
        .cloned()
        .unwrap_or_default();
    load_action_into_widgets(ui, &action);
}

fn load_action_into_widgets(ui: &MainWindow, action: &Action) {
    let action = action.clone().normalized();
    let [(on, on_value), (off, off_value)] =
        [action.toggle_display(true), action.toggle_display(false)];
    ui.set_action_kind(action.kind.clone().into());
    ui.set_action_value(
        if matches!(action.kind.as_str(), ACTION_HOTKEY | ACTION_MACRO) {
            action.value.clone().into()
        } else {
            SharedString::default()
        },
    );
    if action.kind == ACTION_VOLUME && VOLUME_VALUES.contains(&action.value.as_str()) {
        ui.set_volume_value(action.value.clone().into());
    }
    if action.kind == ACTION_MEDIA && MEDIA_VALUES.contains(&action.value.as_str()) {
        ui.set_media_value(action.value.clone().into());
    }
    if action.kind == ACTION_DISCORD && DISCORD_VALUES.contains(&action.value.as_str()) {
        ui.set_discord_value(action.value.clone().into());
    }
    ui.set_toggle_action_on(action.action_on.into());
    ui.set_toggle_action_off(action.action_off.into());
    ui.set_discord_response(
        if action.kind == ACTION_DISCORD
            && (!action.image_on.trim().is_empty() || !action.image_off.trim().is_empty())
        {
            DISCORD_RESPONSE_CUSTOM
        } else {
            DISCORD_RESPONSE_DEFAULT
        }
        .into(),
    );
    ui.set_toggle_display_on(on.into());
    ui.set_toggle_display_on_value(on_value.into());
    ui.set_toggle_display_off(off.into());
    ui.set_toggle_display_off_value(off_value.into());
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
    // Volume, media and Discord actions always show their own status; only a Discord toggle
    // can swap the default text for the person's own pictures.
    let display = match kind.as_str() {
        ACTION_VOLUME => DISPLAY_VOLUME.to_owned(),
        ACTION_MEDIA => DISPLAY_MEDIA.to_owned(),
        ACTION_DISCORD => DISPLAY_DISCORD.to_owned(),
        _ => valid_or(&ui.get_display_kind(), actions::DISPLAY_TYPES, DISPLAY_NONE),
    };
    let keep_images = match kind.as_str() {
        ACTION_DISCORD => {
            ui.get_discord_response() == DISCORD_RESPONSE_CUSTOM
                && !value.contains("volume")
                && !value.contains("output")
        }
        // A toggle's pictures now live in its per-state screen responses.
        ACTION_TOGGLE => false,
        _ => true,
    };
    let toggle_display = |kind: SharedString, value: SharedString| {
        let kind = valid_or(&kind, actions::DISPLAY_TYPES, DISPLAY_NONE);
        let value = if kind == DISPLAY_TEXT || kind == DISPLAY_IMAGE {
            value.to_string()
        } else {
            String::new()
        };
        (kind, value)
    };
    let (display_on, display_on_value) = if kind == ACTION_TOGGLE {
        toggle_display(ui.get_toggle_display_on(), ui.get_toggle_display_on_value())
    } else {
        Default::default()
    };
    let (display_off, display_off_value) = if kind == ACTION_TOGGLE {
        toggle_display(
            ui.get_toggle_display_off(),
            ui.get_toggle_display_off_value(),
        )
    } else {
        Default::default()
    };
    let display = if kind == ACTION_TOGGLE {
        DISPLAY_NONE.to_owned()
    } else {
        display
    };
    Action {
        kind: valid_or(
            &ui.get_action_kind(),
            actions::ACTION_TYPES,
            ACTION_DISABLED,
        ),
        value,
        display: display.clone(),
        display_value: if display == DISPLAY_TEXT || display == DISPLAY_IMAGE {
            ui.get_display_value().to_string()
        } else {
            String::new()
        },
        state: false,
        action_on: ui.get_toggle_action_on().to_string(),
        action_off: ui.get_toggle_action_off().to_string(),
        image_on: if keep_images {
            ui.get_toggle_image_on().to_string()
        } else {
            String::new()
        },
        image_off: if keep_images {
            ui.get_toggle_image_off().to_string()
        } else {
            String::new()
        },
        display_on,
        display_on_value,
        display_off,
        display_off_value,
    }
}

const DISCORD_RESPONSE_DEFAULT: &str = "Default";
const DISCORD_RESPONSE_CUSTOM: &str = "Custom images";

fn valid_or(value: &str, valid: &[&str], fallback: &str) -> String {
    if valid.contains(&value) {
        value.to_owned()
    } else {
        fallback.to_owned()
    }
}

fn refresh_actions_list(ui: &MainWindow, state: &Rc<RefCell<UiState>>) {
    let selected_index = {
        let app = state.borrow();
        app.actions
            .keys()
            .position(|event_id| event_id == &app.selected_event)
            .map(|index| index as i32)
            .unwrap_or(-1)
    };
    ui.set_selected_action_index(selected_index);
    let actions = state
        .borrow()
        .actions
        .iter()
        .map(|(event_id, action)| {
            let label = event_label(event_id);
            let detail = if action.kind == ACTION_TOGGLE {
                if action.state {
                    "ON".to_owned()
                } else {
                    "OFF".to_owned()
                }
            } else {
                short_value(&action.value, 56)
            };
            format!("{label}  |  {}  |  {detail}", action.kind)
        })
        .map(SharedString::from)
        .collect();
    ui.set_actions_model(model(actions));
}

fn short_value(value: &str, limit: usize) -> String {
    let value = value.lines().collect::<Vec<_>>().join(" ");
    if value.chars().count() <= limit {
        return value;
    }
    format!("{}...", value.chars().take(limit - 3).collect::<String>())
}

static FILE_DIALOG_OPEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Opens a file picker on its own thread and hands the chosen file to `chosen` on the UI
/// thread. A dialog shown from the UI thread runs its own message loop there, and with some
/// shell file-dialog replacements that loop spins on the blocked Slint window's paint messages
/// and the app hangs with an invisible dialog.
fn pick_file_in_background(
    filter_name: &'static str,
    extensions: &'static [&'static str],
    chosen: impl FnOnce(std::path::PathBuf) + Send + 'static,
) {
    use std::sync::atomic::Ordering;
    if FILE_DIALOG_OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("keycorusted-file-dialog".into())
        .spawn(move || {
            let path = rfd::FileDialog::new()
                .add_filter(filter_name, extensions)
                .pick_file();
            FILE_DIALOG_OPEN.store(false, Ordering::SeqCst);
            if let Some(path) = path {
                let _ = slint::invoke_from_event_loop(move || chosen(path));
            }
        });
    if spawned.is_err() {
        FILE_DIALOG_OPEN.store(false, Ordering::SeqCst);
    }
}

fn browse_image(ui: &MainWindow, field: u8) {
    let weak = ui.as_weak();
    pick_file_in_background(
        "Images",
        &["png", "gif", "ppm", "pgm", "jpg", "jpeg", "bmp"],
        move |path| {
            if let Some(window) = weak.upgrade() {
                set_browsed_image(&window, field, &path);
            }
        },
    );
}

fn set_browsed_image(ui: &MainWindow, field: u8, path: &std::path::Path) {
    match field {
        0 => {
            ui.set_display_kind(DISPLAY_IMAGE.into());
            ui.set_display_value(path.display().to_string().into());
        }
        1 => ui.set_toggle_image_on(path.display().to_string().into()),
        2 => ui.set_toggle_image_off(path.display().to_string().into()),
        3 => ui.set_toggle_display_on_value(path.display().to_string().into()),
        _ => ui.set_toggle_display_off_value(path.display().to_string().into()),
    }
}

fn splash_config_from_widgets(ui: &MainWindow) -> SplashConfig {
    let parse_float = |value: SharedString| {
        value
            .to_string()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .unwrap_or(2.0)
            .max(0.2)
    };
    let parse_int = |value: SharedString, low: u32, high: u32, default: u32| {
        value
            .to_string()
            .parse::<f64>()
            .ok()
            .map(|value| value as u32)
            .unwrap_or(default)
            .clamp(low, high)
    };
    SplashConfig {
        mode: valid_or(&ui.get_splash_mode(), SPLASH_MODES, SPLASH_MODE_STATIC),
        interval: parse_float(ui.get_splash_interval()),
        idle_timeout: parse_float(ui.get_splash_idle()),
        template: ui.get_splash_template().to_string(),
        font_size: parse_int(ui.get_splash_font_size(), 8, 24, 12),
        alignment: valid_or(&ui.get_splash_alignment(), &["left", "center"], "left"),
        line_spacing: parse_int(ui.get_splash_line_spacing(), 0, 8, 2),
    }
    .normalized()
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
        if let Some(buffer) = &app.splash_buffer {
            return format!(
                "Splash ready: {} ({} bytes)",
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("splash.bin"),
                buffer.len()
            );
        }
        if path.exists() {
            return format!(
                "Splash file present: {}",
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("splash.bin")
            );
        }
        format!(
            "No splash saved at {}",
            path.file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("splash.bin")
        )
    } else {
        format!("Splash mode: {} (auto-refresh)", config.mode)
    }
}

fn persist_settings(ui: &MainWindow, state: &Rc<RefCell<UiState>>, settings: AppSettings) -> bool {
    let result = settings.save(&state.borrow().settings_path);
    match result {
        Ok(()) => {
            state.borrow_mut().settings = settings;
            true
        }
        Err(error) => {
            let previous = state.borrow().settings.clone();
            ui.set_connect_on_start(previous.connect_on_start);
            ui.set_start_minimized(previous.start_minimized);
            ui.set_presence_enabled(previous.presence.enabled);
            ui.set_presence_client_id(previous.presence.client_id.into());
            ui.set_presence_client_secret(previous.presence.client_secret.into());
            ui.set_presence_show_volume(previous.presence.show_volume);
            ui.set_presence_show_media(previous.presence.show_media);
            ui.set_presence_show_toggles(previous.presence.show_toggles);
            log_line(ui, state, &format!("Failed to save settings: {error}"));
            false
        }
    }
}

fn log_line(ui: &MainWindow, state: &Rc<RefCell<UiState>>, message: &str) {
    let mut app = state.borrow_mut();
    app.logs.insert(0, message.into());
    app.logs.truncate(500);
    ui.set_log_lines(model(app.logs.clone()));
}

fn set_preview(ui: &MainWindow, state: &Rc<RefCell<UiState>>, preview: &RgbaImage) {
    let pixels =
        SharedPixelBuffer::clone_from_slice(preview.as_raw(), preview.width(), preview.height());
    ui.set_oled_preview_image(slint::Image::from_rgba8(pixels));
    state
        .borrow()
        .preview_counter
        .set(state.borrow().preview_counter.get() + 1);
}

fn key_groups() -> Vec<(&'static str, Vec<String>)> {
    let letters = ('a'..='z').map(|letter| letter.to_string()).collect();
    let digits = (0..=9).map(|number| number.to_string()).collect();
    let functions = (1..=24).map(|number| format!("f{number}")).collect();
    vec![
        (
            "Modifiers",
            ["ctrl", "shift", "alt", "win"].map(str::to_owned).to_vec(),
        ),
        ("Letters", letters),
        ("Digits", digits),
        ("Function keys", functions),
        (
            "Navigation",
            [
                "left", "right", "up", "down", "home", "end", "pageup", "pagedown",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
        (
            "Editing",
            [
                "backspace",
                "tab",
                "enter",
                "esc",
                "space",
                "insert",
                "delete",
                "printscreen",
                "pause",
                "capslock",
                "menu",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
        (
            "Numpad",
            [
                "numpad0", "numpad1", "numpad2", "numpad3", "numpad4", "numpad5", "numpad6",
                "numpad7", "numpad8", "numpad9", "add", "subtract", "multiply", "divide",
                "decimal",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
        (
            "Media / browser",
            [
                "media_play_pause",
                "media_next",
                "media_previous",
                "media_stop",
                "volume_up",
                "volume_down",
                "volume_mute",
                "browser_back",
                "browser_forward",
                "browser_refresh",
            ]
            .map(str::to_owned)
            .to_vec(),
        ),
    ]
}

fn model(values: Vec<SharedString>) -> slint::ModelRc<SharedString> {
    slint::ModelRc::new(slint::VecModel::from(values))
}

fn create_tray() -> Result<tray_icon::TrayIcon, Box<dyn std::error::Error>> {
    let icon_image = image::load_from_memory(include_bytes!("ui/icon_win.png"))?.to_rgba8();
    let icon = Icon::from_rgba(
        icon_image.as_raw().clone(),
        icon_image.width(),
        icon_image.height(),
    )?;
    let menu = Menu::new();
    let show = MenuItem::with_id("show", "Show", true, None);
    let quit = MenuItem::with_id("quit", "Quit", true, None);
    menu.append(&show)?;
    menu.append(&quit)?;
    Ok(TrayIconBuilder::new()
        .with_icon(icon)
        .with_tooltip("Pico Keypad")
        .with_menu(Box::new(menu))
        .build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Live desktop lifecycle check; requires KEYCORUSTED_LIVE_PORT and an available Windows desktop"]
    fn live_desktop_connection_lifecycle() {
        let port =
            std::env::var("KEYCORUSTED_LIVE_PORT").expect("Set KEYCORUSTED_LIVE_PORT explicitly");
        let directory = crate::storage::test_directory("live-desktop");
        AppSettings {
            port: Some(port.clone()),
            connect_on_start: true,
            start_minimized: true,
            ..AppSettings::default()
        }
        .save(&directory.join("settings.json"))
        .unwrap();
        let failure = Rc::new(RefCell::new(None));
        let completed = Rc::new(Cell::new(0));
        let timer = slint::Timer::default();
        let result = run_with_setup(
            Args {
                port: None,
                minimized: false,
                actions: None,
                data_dir: Some(directory.clone()),
            },
            |ui, state| {
                let weak = ui.as_weak();
                let state = state.clone();
                let failure = failure.clone();
                let completed = completed.clone();
                let phase = Cell::new(0);
                let deadline = Cell::new(std::time::Instant::now() + Duration::from_secs(20));
                timer.start(
                    slint::TimerMode::Repeated,
                    Duration::from_millis(100),
                    move || {
                        let Some(ui) = weak.upgrade() else { return };
                        if std::time::Instant::now() >= deadline.get() {
                            *failure.borrow_mut() = Some(format!(
                                "Phase {} timed out: status={}, port={}, logs={:?}",
                                phase.get(),
                                ui.get_status_text(),
                                ui.get_port_text(),
                                state.borrow().logs
                            ));
                            slint::quit_event_loop().unwrap();
                            return;
                        }
                        let ready = ui.get_connected() && !ui.get_status_text().contains("waiting");
                        match phase.get() {
                            0 if ready => {
                                if ui.get_port_text() != port {
                                    *failure.borrow_mut() = Some(format!(
                                        "Selected wrong port: {}",
                                        ui.get_port_text()
                                    ));
                                    slint::quit_event_loop().unwrap();
                                    return;
                                }
                                println!(
                                    "desktop connected cycle={} status={}",
                                    completed.get(),
                                    ui.get_status_text()
                                );
                                state.borrow_mut().logs.clear();
                                ui.set_action_kind(ACTION_MACRO.into());
                                ui.set_action_value("display: DESKTOP COM TEST".into());
                                ui.invoke_test_action();
                                phase.set(1);
                                deadline.set(std::time::Instant::now() + Duration::from_secs(10));
                            }
                            1 if state
                                .borrow()
                                .logs
                                .iter()
                                .any(|line| line.contains("ACK display:")) =>
                            {
                                ui.show().unwrap();
                                phase.set(2);
                            }
                            2 => {
                                ui.hide().unwrap();
                                phase.set(3);
                            }
                            3 => {
                                ui.invoke_toggle_connection();
                                phase.set(4);
                            }
                            4 if !ui.get_connected() => {
                                completed.set(completed.get() + 1);
                                println!("desktop disconnected cycle={}", completed.get());
                                if completed.get() == 10 {
                                    slint::quit_event_loop().unwrap();
                                } else {
                                    ui.invoke_toggle_connection();
                                    phase.set(0);
                                    deadline
                                        .set(std::time::Instant::now() + Duration::from_secs(20));
                                }
                            }
                            _ => {}
                        }
                    },
                );
            },
        );
        timer.stop();
        std::fs::remove_dir_all(directory).unwrap();
        result.unwrap();
        assert_eq!(*failure.borrow(), None);
        assert_eq!(
            completed.get(),
            10,
            "Desktop event loop exited before all connection cycles completed"
        );
    }

    #[test]
    fn ui_callbacks_report_real_save_results_and_recover_from_settings_errors() {
        i_slint_backend_testing::init_no_event_loop();
        let directory = crate::storage::test_directory("ui-callbacks");
        let (events, receiver) = crate::events::channel();
        let engine = EngineHandle::start(
            directory.clone(),
            directory.join("actions.json"),
            None,
            events,
        )
        .unwrap();
        let ui = MainWindow::new().unwrap();
        let settings = AppSettings {
            connect_on_start: false,
            ..AppSettings::default()
        };
        let state = Rc::new(RefCell::new(UiState {
            engine: engine.clone(),
            events: receiver,
            data_dir: directory.clone(),
            settings_path: directory.join("settings.json"),
            settings,
            actions: BTreeMap::new(),
            selected_event: "key:1:down".into(),
            encoder_feedback_generation: Cell::new(0),
            preview_counter: Cell::new(0),
            logs: Vec::new(),
            splash_buffer: None,
        }));
        initialize_window(&ui, &state);
        wire_callbacks(&ui, &state);
        ui.set_action_kind(ACTION_MACRO.into());
        ui.set_action_value("display: CALLBACK".into());
        ui.invoke_save_action();
        assert!(state.borrow().actions.is_empty());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !state.borrow().actions.contains_key("key:1:down") {
            poll_engine_events(&ui, &state);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            state
                .borrow()
                .logs
                .iter()
                .any(|line| line.contains("Save action key:1:down: saved"))
        );
        let saved = ActionStore::load(directory.join("actions.json"));
        assert_eq!(saved.get("key:1:down").value, "display: CALLBACK");

        state.borrow_mut().settings_path = directory.clone();
        ui.set_start_minimized(true);
        ui.invoke_settings_changed();
        assert!(!ui.get_start_minimized());
        assert!(!state.borrow().settings.start_minimized);
        assert!(
            state
                .borrow()
                .logs
                .iter()
                .any(|line| line.contains("Failed to save settings"))
        );

        ui.set_action_kind(ACTION_MACRO.into());
        ui.set_action_value("sleep: inf".into());
        ui.invoke_save_action();
        assert_eq!(
            state.borrow().actions["key:1:down"].value,
            "display: CALLBACK"
        );
        assert!(
            state
                .borrow()
                .logs
                .iter()
                .any(|line| line.contains("Invalid action"))
        );
        ui.invoke_clear_action();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while state.borrow().actions.contains_key("key:1:down") {
            poll_engine_events(&ui, &state);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(ui.get_action_kind(), ACTION_DISABLED);
        assert!(ui.get_action_value().is_empty());
        assert_eq!(ui.get_selected_action_index(), -1);
        engine.shutdown();
        drop(ui);
        drop(state);
        std::fs::remove_dir_all(directory).unwrap();
    }

    fn ports(devices: &[&str]) -> Vec<PortInfo> {
        devices
            .iter()
            .map(|device| PortInfo {
                device: (*device).into(),
                label: String::new(),
            })
            .collect()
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
