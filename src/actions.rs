use std::{thread, time::Duration};

use enigo::{Direction, Enigo, Key, Keyboard, Settings};
use serde::{Deserialize, Serialize};

pub const ACTION_DISABLED: &str = "disabled";
pub const ACTION_HOTKEY: &str = "hotkey";
pub const ACTION_MACRO: &str = "macro";
pub const ACTION_VOLUME: &str = "volume";
pub const ACTION_MEDIA: &str = "media";
pub const ACTION_TOGGLE: &str = "toggle";
pub const ACTION_DISCORD: &str = "discord";
pub const ACTION_TYPES: &[&str] = &[
    ACTION_DISABLED,
    ACTION_HOTKEY,
    ACTION_MACRO,
    ACTION_VOLUME,
    ACTION_MEDIA,
    ACTION_TOGGLE,
    ACTION_DISCORD,
];

pub const VOLUME_VALUES: &[&str] = &["volume_up", "volume_down", "volume_mute"];
pub const MEDIA_VALUES: &[&str] = &[
    "media_play_pause",
    "media_next",
    "media_previous",
    "media_stop",
];
pub const DISCORD_VALUES: &[&str] = &[
    "discord-mute",
    "discord-deafen",
    "discord-agc",
    "discord-echo",
    "discord-noise",
    "discord-qos",
    "discord-silence",
    "discord-ptt",
    "discord-volume-up",
    "discord-volume-down",
    "discord-output-up",
    "discord-output-down",
];

pub const DISPLAY_NONE: &str = "none";
pub const DISPLAY_TEXT: &str = "text";
pub const DISPLAY_IMAGE: &str = "image";
pub const DISPLAY_VOLUME: &str = "volume_bar";
pub const DISPLAY_MEDIA: &str = "media_info";
pub const DISPLAY_TYPES: &[&str] = &[
    DISPLAY_NONE,
    DISPLAY_TEXT,
    DISPLAY_IMAGE,
    DISPLAY_VOLUME,
    DISPLAY_MEDIA,
];

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Action {
    pub kind: String,
    pub value: String,
    pub display: String,
    pub display_value: String,
    pub state: bool,
    pub action_on: String,
    pub action_off: String,
    pub image_on: String,
    pub image_off: String,
}

impl Default for Action {
    fn default() -> Self {
        Self {
            kind: ACTION_DISABLED.into(),
            value: String::new(),
            display: DISPLAY_NONE.into(),
            display_value: String::new(),
            state: false,
            action_on: String::new(),
            action_off: String::new(),
            image_on: String::new(),
            image_off: String::new(),
        }
    }
}

impl Action {
    pub fn normalized(mut self) -> Self {
        if !ACTION_TYPES.contains(&self.kind.as_str()) {
            self.kind = ACTION_DISABLED.into();
        }
        if !DISPLAY_TYPES.contains(&self.display.as_str()) {
            self.display = DISPLAY_NONE.into();
        }
        self
    }

    pub fn enabled(&self) -> bool {
        if self.kind == ACTION_TOGGLE {
            return true;
        }
        if self.kind != ACTION_DISABLED && !self.value.trim().is_empty() {
            return true;
        }
        if [DISPLAY_VOLUME, DISPLAY_MEDIA].contains(&self.display.as_str()) {
            return true;
        }
        self.display != DISPLAY_NONE && !self.display_value.trim().is_empty()
    }

    pub fn default_display_for_kind(kind: &str) -> &'static str {
        match kind {
            ACTION_VOLUME => DISPLAY_VOLUME,
            ACTION_MEDIA => DISPLAY_MEDIA,
            _ => DISPLAY_NONE,
        }
    }
}

pub fn event_id_from_message(message: &serde_json::Value) -> Option<String> {
    match message["type"].as_str()? {
        "key" => {
            let key = message["key"].as_i64()?;
            let event = message["event"].as_str()?;
            matches!(event, "down" | "up").then(|| format!("key:{key}:{event}"))
        }
        "encoder" => match message["event"].as_str()? {
            "turn" => match message["delta"].as_i64().unwrap_or(0).cmp(&0) {
                std::cmp::Ordering::Greater => Some("encoder:cw".into()),
                std::cmp::Ordering::Less => Some("encoder:ccw".into()),
                std::cmp::Ordering::Equal => None,
            },
            event @ ("button_down" | "button_up") => Some(format!("encoder:{event}")),
            _ => None,
        },
        _ => None,
    }
}

pub fn split_macro_line(line: &str) -> (String, String) {
    let (command, value) = if let Some((command, value)) = line.split_once(':') {
        (command, value)
    } else if let Some((command, value)) = line.split_once(char::is_whitespace) {
        (command, value)
    } else {
        (line, "")
    };
    (command.trim().to_ascii_lowercase(), value.trim().to_owned())
}

pub fn parse_hotkey(value: &str) -> Vec<String> {
    value
        .split(|character: char| character == '+' || character == ',' || character.is_whitespace())
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| !part.is_empty())
        .collect()
}

pub fn parse_delay(value: &str) -> Result<u64, String> {
    let value = value.trim().to_ascii_lowercase();
    if let Some(number) = value.strip_suffix("ms") {
        return Ok(number.trim().parse::<f64>().map_err(|error| error.to_string())?.max(0.0) as u64);
    }
    if let Some(number) = value.strip_suffix('s') {
        return Ok((number.trim().parse::<f64>().map_err(|error| error.to_string())?.max(0.0) * 1000.0) as u64);
    }
    Ok(value.parse::<f64>().map_err(|error| error.to_string())?.max(0.0) as u64)
}

pub fn display_lines_from_value(value: &str) -> Vec<String> {
    let text = value.replace("\\n", "\n");
    let lines = if !text.contains('\n') && text.contains('|') {
        text.split('|').collect::<Vec<_>>()
    } else {
        text.lines().collect::<Vec<_>>()
    };
    lines.into_iter().take(4).map(|line| line.trim().to_owned()).collect()
}

pub struct ActionRunner;

impl ActionRunner {
    pub fn run(action: &Action, on_display: &mut impl FnMut(Vec<String>)) -> Result<(), String> {
        if !action.enabled() {
            return Ok(());
        }
        match action.kind.as_str() {
            ACTION_HOTKEY => Self::press_hotkey(&action.value),
            ACTION_MACRO => Self::run_macro(&action.value, on_display),
            ACTION_VOLUME | ACTION_MEDIA => Self::press_key(&action.value),
            ACTION_TOGGLE => {
                let branch = if action.state { &action.action_on } else { &action.action_off };
                Self::run_string_action(branch, on_display)
            }
            _ => Err(format!("Unsupported action kind: {}", action.kind)),
        }
    }

    pub fn run_string_action(value: &str, on_display: &mut impl FnMut(Vec<String>)) -> Result<(), String> {
        let (command, argument) = split_macro_line(value);
        match command.as_str() {
            "hotkey" | "combo" => Self::press_hotkey(&argument),
            "key" | "press" | "function" | "volume" | "media" => Self::press_key(&argument),
            "text" | "type" => Self::type_text(&argument),
            "macro" => Self::run_macro(&argument, on_display),
            _ => Self::press_hotkey(value.trim()),
        }
    }

    fn run_macro(script: &str, on_display: &mut impl FnMut(Vec<String>)) -> Result<(), String> {
        for (index, raw_line) in script.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (command, value) = split_macro_line(line);
            match command.as_str() {
                "hotkey" | "combo" => Self::press_hotkey(&value)?,
                "key" | "press" | "function" | "volume" | "media" => Self::press_key(&value)?,
                "text" | "type" => Self::type_text(&value)?,
                "display" | "oled" | "screen" => on_display(display_lines_from_value(&value)),
                "clear_display" | "clear_oled" | "clear_screen" => on_display(vec![String::new()]),
                "sleep" | "wait" | "delay" => thread::sleep(Duration::from_millis(parse_delay(&value)?)),
                _ => return Err(format!("Macro line {} has unknown command: {command}", index + 1)),
            }
        }
        Ok(())
    }

    fn press_hotkey(value: &str) -> Result<(), String> {
        let parts = parse_hotkey(value);
        if parts.is_empty() {
            return Err("Hotkey is empty".into());
        }
        let mut enigo = Enigo::new(&Settings::default()).map_err(|error| error.to_string())?;
        let keys = parts.iter().map(|part| key_from_name(part)).collect::<Result<Vec<_>, _>>()?;
        for key in &keys {
            enigo.key(*key, Direction::Press).map_err(|error| error.to_string())?;
        }
        for key in keys.iter().rev() {
            enigo.key(*key, Direction::Release).map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    fn press_key(value: &str) -> Result<(), String> {
        let key = key_from_name(value.trim())?;
        let mut enigo = Enigo::new(&Settings::default()).map_err(|error| error.to_string())?;
        enigo.key(key, Direction::Click).map_err(|error| error.to_string())
    }

    fn type_text(value: &str) -> Result<(), String> {
        let mut enigo = Enigo::new(&Settings::default()).map_err(|error| error.to_string())?;
        enigo.text(value).map_err(|error| error.to_string())
    }
}

fn key_from_name(name: &str) -> Result<Key, String> {
    let lower = name.to_ascii_lowercase();
    let key = match lower.as_str() {
        "ctrl" | "control" => Key::Control,
        "shift" => Key::Shift,
        "alt" => Key::Alt,
        "win" | "meta" | "command" => Key::Meta,
        "enter" | "return" => Key::Return,
        "esc" | "escape" => Key::Escape,
        "space" => Key::Space,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "delete" => Key::Delete,
        "insert" => Key::Insert,
        "printscreen" => Key::PrintScr,
        "pause" => Key::Pause,
        "capslock" => Key::CapsLock,
        "menu" => Key::Apps,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "left" => Key::LeftArrow,
        "right" => Key::RightArrow,
        "up" => Key::UpArrow,
        "down" => Key::DownArrow,
        "volume_up" => Key::VolumeUp,
        "volume_down" => Key::VolumeDown,
        "volume_mute" => Key::VolumeMute,
        "media_play_pause" => Key::MediaPlayPause,
        "media_next" => Key::MediaNextTrack,
        "media_previous" => Key::MediaPrevTrack,
        "media_stop" => Key::MediaStop,
        "browser_back" => Key::BrowserBack,
        "browser_forward" => Key::BrowserForward,
        "browser_refresh" => Key::BrowserRefresh,
        "numpad0" => Key::Numpad0,
        "numpad1" => Key::Numpad1,
        "numpad2" => Key::Numpad2,
        "numpad3" => Key::Numpad3,
        "numpad4" => Key::Numpad4,
        "numpad5" => Key::Numpad5,
        "numpad6" => Key::Numpad6,
        "numpad7" => Key::Numpad7,
        "numpad8" => Key::Numpad8,
        "numpad9" => Key::Numpad9,
        "add" => Key::Add,
        "subtract" => Key::Subtract,
        "multiply" => Key::Multiply,
        "divide" => Key::Divide,
        "decimal" => Key::Decimal,
        _ if lower.len() == 1 && lower.as_bytes()[0].is_ascii_alphabetic() => {
            match lower.as_bytes()[0] as char {
                'a' => Key::A, 'b' => Key::B, 'c' => Key::C, 'd' => Key::D, 'e' => Key::E,
                'f' => Key::F, 'g' => Key::G, 'h' => Key::H, 'i' => Key::I, 'j' => Key::J,
                'k' => Key::K, 'l' => Key::L, 'm' => Key::M, 'n' => Key::N, 'o' => Key::O,
                'p' => Key::P, 'q' => Key::Q, 'r' => Key::R, 's' => Key::S, 't' => Key::T,
                'u' => Key::U, 'v' => Key::V, 'w' => Key::W, 'x' => Key::X, 'y' => Key::Y,
                _ => Key::Z,
            }
        }
        _ if lower.len() == 1 && lower.as_bytes()[0].is_ascii_digit() => match lower.as_bytes()[0] {
            b'0' => Key::Num0, b'1' => Key::Num1, b'2' => Key::Num2, b'3' => Key::Num3,
            b'4' => Key::Num4, b'5' => Key::Num5, b'6' => Key::Num6, b'7' => Key::Num7,
            b'8' => Key::Num8, _ => Key::Num9,
        },
        _ if lower.starts_with('f') => {
            let function = lower[1..].parse::<u8>().map_err(|_| format!("Unknown key: {name}"))?;
            match function {
                1 => Key::F1, 2 => Key::F2, 3 => Key::F3, 4 => Key::F4,
                5 => Key::F5, 6 => Key::F6, 7 => Key::F7, 8 => Key::F8,
                9 => Key::F9, 10 => Key::F10, 11 => Key::F11, 12 => Key::F12,
                13 => Key::F13, 14 => Key::F14, 15 => Key::F15, 16 => Key::F16,
                17 => Key::F17, 18 => Key::F18, 19 => Key::F19, 20 => Key::F20,
                21 => Key::F21, 22 => Key::F22, 23 => Key::F23, 24 => Key::F24,
                _ => return Err(format!("Unknown key: {name}")),
            }
        }
        _ => return Err(format!("Unknown key: {name}")),
    };
    Ok(key)
}

pub fn discord_voice_fields(value: &str, settings: &serde_json::Value) -> serde_json::Value {
    let bool_field = match value {
        "discord-mute" => Some("mute"),
        "discord-deafen" => Some("deaf"),
        "discord-agc" => Some("automatic_gain_control"),
        "discord-echo" => Some("echo_cancellation"),
        "discord-noise" => Some("noise_suppression"),
        "discord-qos" => Some("qos"),
        "discord-silence" => Some("silence_warning"),
        "discord-ptt" => Some("mode"),
        _ => None,
    };
    if let Some(field) = bool_field {
        let current = if field == "mode" {
            settings.pointer("/mode/type").and_then(|value| value.as_str()) == Some("PUSH_TO_TALK")
        } else {
            settings.get(field).and_then(serde_json::Value::as_bool).unwrap_or(false)
        };
        if field == "mode" {
            return serde_json::json!({"mode": {"type": if current {"VOICE_ACTIVITY"} else {"PUSH_TO_TALK"}}});
        }
        return serde_json::json!({field: !current});
    }
    let (field, delta, max) = match value {
        "discord-volume-up" => ("input", 5.0, 100.0),
        "discord-volume-down" => ("input", -5.0, 100.0),
        "discord-output-up" => ("output", 5.0, 200.0),
        "discord-output-down" => ("output", -5.0, 200.0),
        _ => return serde_json::json!({}),
    };
    let current = settings.pointer(&format!("/{}/volume", field)).and_then(|value| value.as_f64()).unwrap_or(0.0);
    serde_json::json!({field: {"volume": (current + delta).clamp(0.0, max)}})
}

pub fn discord_toggle_state(value: &str, settings: &serde_json::Value) -> Option<bool> {
    let field = match value {
        "discord-mute" => "mute",
        "discord-deafen" => "deaf",
        "discord-agc" => "automatic_gain_control",
        "discord-echo" => "echo_cancellation",
        "discord-noise" => "noise_suppression",
        "discord-qos" => "qos",
        "discord-silence" => "silence_warning",
        "discord-ptt" => return Some(settings.pointer("/mode/type").and_then(serde_json::Value::as_str) == Some("PUSH_TO_TALK")),
        _ => return None,
    };
    Some(settings.get(field).and_then(serde_json::Value::as_bool).unwrap_or(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn event_mapping_matches_keypad_wire_events() {
        assert_eq!(event_id_from_message(&json!({"type":"key","key":2,"event":"down"})).as_deref(), Some("key:2:down"));
        assert_eq!(event_id_from_message(&json!({"type":"encoder","event":"turn","delta":-1})).as_deref(), Some("encoder:ccw"));
        assert_eq!(event_id_from_message(&json!({"type":"encoder","event":"turn","delta":0})), None);
    }

    #[test]
    fn action_defaults_and_enabled_rules_match_legacy() {
        assert!(!Action::default().enabled());
        assert!(Action { kind: ACTION_TOGGLE.into(), ..Action::default() }.enabled());
        assert!(Action { display: DISPLAY_VOLUME.into(), ..Action::default() }.enabled());
    }

    #[test]
    fn macro_helpers_keep_legacy_formatting() {
        assert_eq!(split_macro_line("sleep: 0.1s"), ("sleep".into(), "0.1s".into()));
        assert_eq!(parse_delay("1.5s").unwrap(), 1500);
        assert_eq!(display_lines_from_value("ONE | TWO"), vec!["ONE", "TWO"]);
        assert_eq!(parse_hotkey("CTRL + shift,a"), vec!["ctrl", "shift", "a"]);
    }

    #[test]
    fn discord_voice_actions_flip_and_clamp() {
        assert_eq!(discord_voice_fields("discord-mute", &json!({"mute":false}))["mute"], true);
        assert_eq!(discord_voice_fields("discord-ptt", &json!({"mode":{"type":"VOICE_ACTIVITY"}}))["mode"]["type"], "PUSH_TO_TALK");
        assert_eq!(discord_voice_fields("discord-output-up", &json!({"output":{"volume":198.0}}))["output"]["volume"], 200.0);
        assert_eq!(discord_voice_fields("discord-volume-up", &json!({}))["input"]["volume"], 5.0);
        assert_eq!(discord_toggle_state("discord-mute", &json!({"mute":true})), Some(true));
        assert_eq!(discord_toggle_state("discord-ptt", &json!({"mode":{"type":"PUSH_TO_TALK"}})), Some(true));
    }
}
