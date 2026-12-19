use std::time::Duration;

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
pub const DISPLAY_DISCORD: &str = "discord_status";
pub const DISPLAY_TYPES: &[&str] = &[
    DISPLAY_NONE,
    DISPLAY_TEXT,
    DISPLAY_IMAGE,
    DISPLAY_VOLUME,
    DISPLAY_MEDIA,
    DISPLAY_DISCORD,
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
    /// A toggle's screen response after switching on: any display kind. Empty means the
    /// older `image_on` picture (or nothing) is used.
    pub display_on: String,
    pub display_on_value: String,
    pub display_off: String,
    pub display_off_value: String,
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
            display_on: String::new(),
            display_on_value: String::new(),
            display_off: String::new(),
            display_off_value: String::new(),
        }
    }
}

impl Action {
    pub fn validate(&self) -> Result<(), String> {
        if !ACTION_TYPES.contains(&self.kind.as_str())
            || !DISPLAY_TYPES.contains(&self.display.as_str())
        {
            return Err("Unknown action or display kind".into());
        }
        if [&self.display_on, &self.display_off]
            .iter()
            .any(|display| !display.is_empty() && !DISPLAY_TYPES.contains(&display.as_str()))
        {
            return Err("Unknown toggle display kind".into());
        }
        if self.kind == ACTION_DISCORD && !DISCORD_VALUES.contains(&self.value.as_str()) {
            return Err("Unknown Discord action".into());
        }
        if self.kind == ACTION_TOGGLE {
            ActionRunner::compile_string(&self.action_on)?;
            ActionRunner::compile_string(&self.action_off)?;
        } else {
            ActionRunner::compile(self)?;
        }
        if [
            &self.value,
            &self.display_value,
            &self.image_on,
            &self.image_off,
            &self.display_on_value,
            &self.display_off_value,
        ]
        .iter()
        .any(|value| value.len() > 65_536)
        {
            return Err("Action text exceeds 64 KiB".into());
        }
        Ok(())
    }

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
        if [DISPLAY_VOLUME, DISPLAY_MEDIA, DISPLAY_DISCORD].contains(&self.display.as_str()) {
            return true;
        }
        self.display != DISPLAY_NONE && !self.display_value.trim().is_empty()
    }

    /// The screen response a toggle shows after switching to `state`, as (display kind, value).
    pub fn toggle_display(&self, state: bool) -> (String, String) {
        let (display, value, image) = if state {
            (&self.display_on, &self.display_on_value, &self.image_on)
        } else {
            (&self.display_off, &self.display_off_value, &self.image_off)
        };
        if !display.is_empty() {
            (display.clone(), value.clone())
        } else if !image.trim().is_empty() {
            (DISPLAY_IMAGE.into(), image.clone())
        } else {
            (DISPLAY_NONE.into(), String::new())
        }
    }

    pub fn default_display_for_kind(kind: &str) -> &'static str {
        match kind {
            ACTION_VOLUME => DISPLAY_VOLUME,
            ACTION_MEDIA => DISPLAY_MEDIA,
            ACTION_DISCORD => DISPLAY_DISCORD,
            _ => DISPLAY_NONE,
        }
    }
}

pub fn event_id_from_message(message: &serde_json::Value) -> Option<String> {
    match message["type"].as_str()? {
        "key" => {
            let key = message["key"].as_i64()?;
            let event = message["event"].as_str()?;
            ((1..=12).contains(&key) && matches!(event, "down" | "up"))
                .then(|| format!("key:{key}:{event}"))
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
    let (number, multiplier) = if let Some(number) = value.strip_suffix("ms") {
        (number, 1.0)
    } else if let Some(number) = value.strip_suffix('s') {
        (number, 1000.0)
    } else {
        (value.as_str(), 1.0)
    };
    let milliseconds = number
        .trim()
        .parse::<f64>()
        .map_err(|error| error.to_string())?
        * multiplier;
    if !milliseconds.is_finite() || !(0.0..=86_400_000.0).contains(&milliseconds) {
        return Err("Delay must be finite and between zero and 24 hours".into());
    }
    Ok(milliseconds as u64)
}

pub fn display_lines_from_value(value: &str) -> Vec<String> {
    let text = value.replace("\\n", "\n");
    let lines = if !text.contains('\n') && text.contains('|') {
        text.split('|').collect::<Vec<_>>()
    } else {
        text.lines().collect::<Vec<_>>()
    };
    lines
        .into_iter()
        .take(4)
        .map(|line| line.trim().to_owned())
        .collect()
}

pub struct ActionRunner;

#[derive(Clone, Debug)]
pub enum Instruction {
    Hotkey(Vec<Key>),
    Text(String),
    Display(Vec<String>),
    Wait(Duration),
}

pub trait KeyboardSink {
    fn key(&mut self, key: Key, direction: Direction) -> Result<(), String>;
    fn text(&mut self, text: &str) -> Result<(), String>;
}

#[derive(Default)]
pub struct NativeKeyboard {
    enigo: Option<Enigo>,
}

impl NativeKeyboard {
    fn input(&mut self) -> Result<&mut Enigo, String> {
        if self.enigo.is_none() {
            self.enigo = Some(Enigo::new(&Settings::default()).map_err(|error| error.to_string())?);
        }
        self.enigo
            .as_mut()
            .ok_or_else(|| "Keyboard initialization failed".into())
    }
}

impl KeyboardSink for NativeKeyboard {
    fn key(&mut self, key: Key, direction: Direction) -> Result<(), String> {
        self.input()?
            .key(key, direction)
            .map_err(|error| error.to_string())
    }
    fn text(&mut self, text: &str) -> Result<(), String> {
        self.input()?.text(text).map_err(|error| error.to_string())
    }
}

impl ActionRunner {
    pub fn compile(action: &Action) -> Result<Vec<Instruction>, String> {
        if !action.enabled() {
            return Ok(Vec::new());
        }
        match action.kind.as_str() {
            ACTION_DISABLED | ACTION_DISCORD => Ok(Vec::new()),
            ACTION_HOTKEY => Ok(vec![Self::hotkey(&action.value)?]),
            ACTION_MACRO => Self::compile_macro(&action.value),
            ACTION_VOLUME | ACTION_MEDIA => Ok(vec![Instruction::Hotkey(vec![key_from_name(
                action.value.trim(),
            )?])]),
            ACTION_TOGGLE => {
                let branch = if action.state {
                    &action.action_on
                } else {
                    &action.action_off
                };
                Self::compile_string(branch)
            }
            _ => Err(format!("Unsupported action kind: {}", action.kind)),
        }
    }

    pub fn compile_string(value: &str) -> Result<Vec<Instruction>, String> {
        if value.len() > 65_536 {
            return Err("Toggle action exceeds 64 KiB".into());
        }
        if value.trim().is_empty() {
            return Ok(Vec::new());
        }
        let (command, argument) = split_macro_line(value);
        if command == "macro" {
            return Self::compile_macro(&argument);
        }
        match Self::compile_line(&command, &argument) {
            Some(result) => result.map(|instruction| vec![instruction]),
            None => Ok(vec![Self::hotkey(value.trim())?]),
        }
    }

    fn compile_macro(script: &str) -> Result<Vec<Instruction>, String> {
        if script.len() > 65_536 {
            return Err("Macro exceeds 64 KiB".into());
        }
        let mut instructions = Vec::new();
        for (index, raw_line) in script.lines().enumerate() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (command, value) = split_macro_line(line);
            let instruction = Self::compile_line(&command, &value)
                .ok_or_else(|| format!("Unknown macro command: {command}"))?
                .map_err(|error| format!("Macro line {}: {error}", index + 1))?;
            instructions.push(instruction);
            if instructions.len() > 1024 {
                return Err("Macro exceeds 1024 instructions".into());
            }
        }
        Ok(instructions)
    }

    fn compile_line(command: &str, value: &str) -> Option<Result<Instruction, String>> {
        Some(match command {
            "hotkey" | "combo" => Self::hotkey(value),
            "key" | "press" | "function" | "volume" | "media" => {
                key_from_name(value.trim()).map(|key| Instruction::Hotkey(vec![key]))
            }
            "text" | "type" => Ok(Instruction::Text(value.into())),
            "display" | "oled" | "screen" => {
                Ok(Instruction::Display(display_lines_from_value(value)))
            }
            "clear_display" | "clear_oled" | "clear_screen" => {
                Ok(Instruction::Display(vec![String::new()]))
            }
            "sleep" | "wait" | "delay" => {
                parse_delay(value).map(|delay| Instruction::Wait(Duration::from_millis(delay)))
            }
            _ => return None,
        })
    }

    fn hotkey(value: &str) -> Result<Instruction, String> {
        let parts = parse_hotkey(value);
        if parts.is_empty() || parts.len() > 16 {
            return Err("Hotkey must contain between 1 and 16 keys".into());
        }
        let keys = parts
            .iter()
            .map(|part| key_from_name(part))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Instruction::Hotkey(keys))
    }

    pub fn execute(
        instructions: &[Instruction],
        keyboard: &mut impl KeyboardSink,
        cancel: &crate::execution::Cancellation,
        on_display: &mut impl FnMut(Vec<String>),
    ) -> Result<(), String> {
        for instruction in instructions {
            cancel.check()?;
            match instruction {
                Instruction::Hotkey(keys) => {
                    let mut attempted = Vec::new();
                    let mut result = Ok(());
                    for &key in keys {
                        if let Err(error) = cancel.check() {
                            result = Err(error);
                            break;
                        }
                        attempted.push(key);
                        if let Err(error) = keyboard.key(key, Direction::Press) {
                            result = Err(error);
                            break;
                        }
                    }
                    for key in attempted.into_iter().rev() {
                        if let Err(error) = keyboard.key(key, Direction::Release) {
                            let _ = keyboard.key(key, Direction::Release);
                            if result.is_ok() {
                                result = Err(error);
                            }
                        }
                    }
                    result?;
                }
                Instruction::Text(text) => {
                    for character in text.chars() {
                        cancel.check()?;
                        keyboard.text(&character.to_string())?;
                    }
                }
                Instruction::Display(lines) => on_display(lines.clone()),
                Instruction::Wait(duration) => cancel.wait(*duration)?,
            }
        }
        Ok(())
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
                'a' => Key::A,
                'b' => Key::B,
                'c' => Key::C,
                'd' => Key::D,
                'e' => Key::E,
                'f' => Key::F,
                'g' => Key::G,
                'h' => Key::H,
                'i' => Key::I,
                'j' => Key::J,
                'k' => Key::K,
                'l' => Key::L,
                'm' => Key::M,
                'n' => Key::N,
                'o' => Key::O,
                'p' => Key::P,
                'q' => Key::Q,
                'r' => Key::R,
                's' => Key::S,
                't' => Key::T,
                'u' => Key::U,
                'v' => Key::V,
                'w' => Key::W,
                'x' => Key::X,
                'y' => Key::Y,
                _ => Key::Z,
            }
        }
        _ if lower.len() == 1 && lower.as_bytes()[0].is_ascii_digit() => {
            match lower.as_bytes()[0] {
                b'0' => Key::Num0,
                b'1' => Key::Num1,
                b'2' => Key::Num2,
                b'3' => Key::Num3,
                b'4' => Key::Num4,
                b'5' => Key::Num5,
                b'6' => Key::Num6,
                b'7' => Key::Num7,
                b'8' => Key::Num8,
                _ => Key::Num9,
            }
        }
        _ if lower.starts_with('f') => {
            let function = lower[1..]
                .parse::<u8>()
                .map_err(|_| format!("Unknown key: {name}"))?;
            match function {
                1 => Key::F1,
                2 => Key::F2,
                3 => Key::F3,
                4 => Key::F4,
                5 => Key::F5,
                6 => Key::F6,
                7 => Key::F7,
                8 => Key::F8,
                9 => Key::F9,
                10 => Key::F10,
                11 => Key::F11,
                12 => Key::F12,
                13 => Key::F13,
                14 => Key::F14,
                15 => Key::F15,
                16 => Key::F16,
                17 => Key::F17,
                18 => Key::F18,
                19 => Key::F19,
                20 => Key::F20,
                21 => Key::F21,
                22 => Key::F22,
                23 => Key::F23,
                24 => Key::F24,
                _ => return Err(format!("Unknown key: {name}")),
            }
        }
        _ => return Err(format!("Unknown key: {name}")),
    };
    Ok(key)
}

#[cfg(test)]
pub fn discord_voice_fields(value: &str, settings: &serde_json::Value) -> serde_json::Value {
    discord_voice_fields_for_steps(value, settings, 1)
}

pub fn discord_voice_fields_for_steps(
    value: &str,
    settings: &serde_json::Value,
    steps: u64,
) -> serde_json::Value {
    if steps == 0 {
        return serde_json::json!({});
    }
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
        if steps.is_multiple_of(2) {
            return serde_json::json!({});
        }
        let current = if field == "mode" {
            settings
                .pointer("/mode/type")
                .and_then(|value| value.as_str())
                == Some("PUSH_TO_TALK")
        } else {
            settings
                .get(field)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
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
    let current = settings
        .pointer(&format!("/{}/volume", field))
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0);
    serde_json::json!({field: {"volume": (current + delta * steps as f64).clamp(0.0, max)}})
}

/// Mute and deafen as Discord reports them, when it has reported both.
pub fn discord_voice_state(settings: &serde_json::Value) -> Option<(bool, bool)> {
    Some((
        settings.get("mute")?.as_bool()?,
        settings.get("deaf")?.as_bool()?,
    ))
}

/// OLED lines for the "discord_status" display response. Mute and deafen show the combined
/// voice state; the other Discord actions show the setting they changed.
pub fn discord_status_lines(
    value: &str,
    settings: &serde_json::Value,
    locale: &crate::i18n::Locale,
) -> Option<Vec<String>> {
    let text = |key: &str| locale.text(key).to_owned();
    let on_off = |state: bool| text(if state { "on" } else { "off" });
    let lines = match value {
        "discord-agc" | "discord-echo" | "discord-noise" | "discord-qos" | "discord-silence" => {
            let label = match value {
                "discord-agc" => "auto_gain",
                "discord-echo" => "echo_cancel",
                "discord-noise" => "noise_suppress",
                "discord-qos" => "qos_priority",
                _ => "silence_warning",
            };
            vec![text(label), on_off(discord_toggle_state(value, settings)?)]
        }
        "discord-ptt" => vec![
            text("input_mode"),
            text(if discord_toggle_state(value, settings)? {
                "push_to_talk"
            } else {
                "voice_activity"
            }),
        ],
        "discord-volume-up" | "discord-volume-down" => vec![
            text("mic_volume"),
            format!("{:.0}%", settings.pointer("/input/volume")?.as_f64()?),
        ],
        "discord-output-up" | "discord-output-down" => vec![
            text("output_volume"),
            format!("{:.0}%", settings.pointer("/output/volume")?.as_f64()?),
        ],
        _ => {
            let (mute, deaf) = discord_voice_state(settings)?;
            if deaf {
                vec![text("deafened"), text("mic_sound_off")]
            } else if mute {
                vec![text("muted"), text("mic_off")]
            } else {
                vec![text("unmuted"), text("mic_on")]
            }
        }
    };
    Some(lines)
}

/// What the default Discord status screen shows: an icon, crossed out when that thing is
/// off, a title, a detail line and, for volumes, how full the bar is (0.0–1.0).
#[derive(Clone, Debug, PartialEq)]
pub struct DiscordScreen {
    pub headphones: bool,
    pub crossed: bool,
    pub title: String,
    pub detail: String,
    pub level: Option<f32>,
}

pub fn discord_status_screen(
    value: &str,
    settings: &serde_json::Value,
    locale: &crate::i18n::Locale,
) -> Option<DiscordScreen> {
    let lines = discord_status_lines(value, settings, locale)?;
    let volume = |pointer: &str, max: f64| {
        settings
            .pointer(pointer)
            .and_then(serde_json::Value::as_f64)
            .map(|volume| (volume / max).clamp(0.0, 1.0) as f32)
    };
    let (headphones, crossed, level) = match value {
        "discord-volume-up" | "discord-volume-down" => {
            (false, false, volume("/input/volume", 100.0))
        }
        "discord-output-up" | "discord-output-down" => {
            (true, false, volume("/output/volume", 100.0))
        }
        "discord-agc" | "discord-echo" | "discord-noise" | "discord-qos" | "discord-silence" => {
            (false, !discord_toggle_state(value, settings)?, None)
        }
        "discord-ptt" => (false, false, None),
        _ => {
            let (mute, deaf) = discord_voice_state(settings)?;
            (deaf, mute || deaf, None)
        }
    };
    Some(DiscordScreen {
        headphones,
        crossed,
        title: lines.first().cloned().unwrap_or_default(),
        detail: lines.get(1).cloned().unwrap_or_default(),
        level,
    })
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
        "discord-ptt" => {
            return settings
                .pointer("/mode/type")
                .and_then(serde_json::Value::as_str)
                .map(|mode| mode == "PUSH_TO_TALK");
        }
        _ => return None,
    };
    settings.get(field).and_then(serde_json::Value::as_bool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Default)]
    struct FakeKeyboard {
        operations: Vec<String>,
        presses: usize,
    }

    impl KeyboardSink for FakeKeyboard {
        fn key(&mut self, key: Key, direction: Direction) -> Result<(), String> {
            self.operations.push(format!("{key:?}:{direction:?}"));
            if direction == Direction::Press {
                self.presses += 1;
                if self.presses == 2 {
                    return Err("Injected press failure".into());
                }
            }
            Ok(())
        }
        fn text(&mut self, text: &str) -> Result<(), String> {
            self.operations.push(text.into());
            Ok(())
        }
    }

    #[test]
    fn hotkey_failure_still_releases_every_attempted_key() {
        let mut keyboard = FakeKeyboard::default();
        let instructions = ActionRunner::compile_string("ctrl+shift+a").unwrap();
        let result = ActionRunner::execute(
            &instructions,
            &mut keyboard,
            &crate::execution::Cancellation::new(),
            &mut |_| {},
        );
        assert!(result.is_err());
        assert_eq!(
            keyboard.operations,
            [
                "Control:Press",
                "Shift:Press",
                "Shift:Release",
                "Control:Release"
            ]
        );
    }

    #[test]
    fn macro_validation_happens_before_any_execution() {
        let action = Action {
            kind: ACTION_MACRO.into(),
            value: "text: hello\nsleep: NaNs\nkey: a".into(),
            ..Action::default()
        };
        assert!(action.validate().is_err());
        for delay in ["NaN", "inf", "-1", "1e100s"] {
            assert!(parse_delay(delay).is_err());
        }
        assert!(ActionRunner::compile_string("clear_display").is_ok());
        assert!(ActionRunner::compile_string("").unwrap().is_empty());
    }

    #[test]
    fn event_mapping_matches_keypad_wire_events() {
        assert_eq!(
            event_id_from_message(&json!({"type":"key","key":2,"event":"down"})).as_deref(),
            Some("key:2:down")
        );
        assert_eq!(
            event_id_from_message(&json!({"type":"encoder","event":"turn","delta":-1})).as_deref(),
            Some("encoder:ccw")
        );
        assert_eq!(
            event_id_from_message(&json!({"type":"encoder","event":"turn","delta":0})),
            None
        );
    }

    #[test]
    fn action_defaults_and_enabled_rules_match_legacy() {
        assert!(!Action::default().enabled());
        assert!(
            Action {
                kind: ACTION_TOGGLE.into(),
                ..Action::default()
            }
            .enabled()
        );
        assert!(
            Action {
                display: DISPLAY_VOLUME.into(),
                ..Action::default()
            }
            .enabled()
        );
    }

    #[test]
    fn macro_helpers_keep_legacy_formatting() {
        assert_eq!(
            split_macro_line("sleep: 0.1s"),
            ("sleep".into(), "0.1s".into())
        );
        assert_eq!(parse_delay("1.5s").unwrap(), 1500);
        assert_eq!(display_lines_from_value("ONE | TWO"), vec!["ONE", "TWO"]);
        assert_eq!(parse_hotkey("CTRL + shift,a"), vec!["ctrl", "shift", "a"]);
    }

    #[test]
    fn toggle_display_uses_per_state_responses_and_falls_back_to_old_images() {
        let mut action = Action {
            kind: ACTION_TOGGLE.into(),
            image_on: "on.png".into(),
            ..Action::default()
        };
        assert_eq!(
            action.toggle_display(true),
            (DISPLAY_IMAGE.to_owned(), "on.png".to_owned())
        );
        assert_eq!(action.toggle_display(false).0, DISPLAY_NONE);
        action.display_on = DISPLAY_TEXT.into();
        action.display_on_value = "MIC | ON".into();
        action.display_off = DISPLAY_VOLUME.into();
        assert_eq!(action.toggle_display(true).1, "MIC | ON");
        assert_eq!(action.toggle_display(false).0, DISPLAY_VOLUME);
        assert!(action.validate().is_ok());
        action.display_off = "sparkles".into();
        assert!(action.validate().is_err());
    }

    #[test]
    fn discord_status_lines_describe_the_confirmed_state() {
        let state = |mute, deaf| json!({"mute":mute, "deaf":deaf, "input":{"volume":42.4}});
        assert_eq!(
            discord_status_lines(
                "discord-deafen",
                &state(true, true),
                &crate::i18n::Locale::default()
            )
            .unwrap()[0],
            "DEAFENED"
        );
        assert_eq!(
            discord_status_lines(
                "discord-mute",
                &state(true, false),
                &crate::i18n::Locale::default()
            )
            .unwrap()[0],
            "MUTED"
        );
        assert_eq!(
            discord_status_lines(
                "discord-deafen",
                &state(false, false),
                &crate::i18n::Locale::default()
            )
            .unwrap()[0],
            "UNMUTED"
        );
        assert_eq!(
            discord_status_lines(
                "discord-volume-up",
                &state(false, false),
                &crate::i18n::Locale::default()
            )
            .unwrap()[1],
            "42%"
        );
        assert!(
            discord_status_lines("discord-mute", &json!({}), &crate::i18n::Locale::default())
                .is_none()
        );
        assert_eq!(
            Action::default_display_for_kind(ACTION_DISCORD),
            DISPLAY_DISCORD
        );
    }

    #[test]
    fn discord_voice_actions_flip_and_clamp() {
        assert_eq!(
            discord_voice_fields("discord-mute", &json!({"mute":false}))["mute"],
            true
        );
        assert_eq!(
            discord_voice_fields("discord-ptt", &json!({"mode":{"type":"VOICE_ACTIVITY"}}))["mode"]
                ["type"],
            "PUSH_TO_TALK"
        );
        assert_eq!(
            discord_voice_fields("discord-output-up", &json!({"output":{"volume":198.0}}))["output"]
                ["volume"],
            200.0
        );
        assert_eq!(
            discord_voice_fields("discord-volume-up", &json!({}))["input"]["volume"],
            5.0
        );
        assert_eq!(
            discord_toggle_state("discord-mute", &json!({"mute":true})),
            Some(true)
        );
        assert_eq!(
            discord_toggle_state("discord-ptt", &json!({"mode":{"type":"PUSH_TO_TALK"}})),
            Some(true)
        );
        assert_eq!(
            discord_voice_fields_for_steps("discord-mute", &json!({"mute":false}), 2),
            json!({})
        );
        assert_eq!(
            discord_voice_fields_for_steps(
                "discord-volume-up",
                &json!({"input":{"volume":10.0}}),
                3
            )["input"]["volume"],
            25.0
        );
    }
}
