use base64::Engine as _;
use serde_json::{Map, Value, json};

pub const DISPLAY_WIDTH: usize = 128;
pub const DISPLAY_HEIGHT: usize = 32;
pub const DISPLAY_BUFFER_SIZE: usize = DISPLAY_WIDTH * DISPLAY_HEIGHT / 8;
pub const DISPLAY_TEXT_MAX_CHARS: usize = 16;
pub const MAX_SERIAL_LINE: usize = 4096;

#[derive(Default)]
pub struct LineDecoder {
    buffer: Vec<u8>,
    discarding: bool,
}

impl LineDecoder {
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Value> {
        let mut messages = Vec::new();
        for &byte in bytes {
            if byte == b'\n' {
                if !self.discarding {
                    messages.push(parse_serial_line(&self.buffer));
                }
                self.buffer.clear();
                self.discarding = false;
            } else if !self.discarding {
                if self.buffer.len() == MAX_SERIAL_LINE {
                    self.buffer.clear();
                    self.discarding = true;
                    messages.push(json!({"type":"log", "message":"Serial line exceeded 4096 bytes; discarded until newline"}));
                } else {
                    self.buffer.push(byte);
                }
            }
        }
        messages
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
        self.discarding = false;
    }
}

/// Device ids the desktop accepts in `hello`: the current KeyCo id and the
/// id older firmware sent before the rename.
pub const DEVICE_IDS: &[&str] = &["keyco", "pico-keypad"];

pub fn is_known_device(device: &str) -> bool {
    DEVICE_IDS.contains(&device)
}

pub fn valid_device_message(message: &Value) -> bool {
    match message.get("type").and_then(Value::as_str) {
        Some("hello") => {
            message["device"].as_str().is_some_and(is_known_device) && message["protocol"] == 1
        }
        Some("pong") => true,
        Some("key") => {
            message["key"]
                .as_i64()
                .is_some_and(|key| (1..=12).contains(&key))
                && matches!(message["event"].as_str(), Some("down" | "up"))
        }
        Some("encoder") => match message["event"].as_str() {
            Some("turn") => message["delta"].as_i64().is_some(),
            Some("button_down" | "button_up") => {
                message.get("pressed").is_none_or(Value::is_boolean)
            }
            _ => false,
        },
        Some("mode") => matches!(message["state"].as_str(), Some("normal" | "secret")),
        Some("ack") => message["command"] == "display" && message["result"].is_object(),
        Some("error") => message["where"].is_string() && message["message"].is_string(),
        _ => false,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub device: Option<String>,
    pub protocol: Option<u64>,
    pub display_ready: Option<bool>,
    pub display_width: Option<u64>,
    pub display_height: Option<u64>,
    pub display_buffer_bytes: Option<u64>,
    pub display_error: Option<String>,
    pub matrix_rows: Option<u64>,
    pub matrix_cols: Option<u64>,
    pub row_pins: Vec<i64>,
    pub col_pins: Vec<i64>,
    pub encoder_a_pin: Option<i64>,
    pub encoder_b_pin: Option<i64>,
    pub encoder_button_pin: Option<i64>,
}

impl DeviceInfo {
    pub fn from_hello(message: &Value) -> Option<Self> {
        (message.get("type")?.as_str()? == "hello").then(|| {
            let display = &message["display"];
            let matrix = &message["matrix"];
            let encoder = &message["encoder"];
            Self {
                device: message
                    .get("device")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                protocol: message.get("protocol").and_then(Value::as_u64),
                display_ready: display.get("ready").and_then(Value::as_bool),
                display_width: display.get("width").and_then(Value::as_u64),
                display_height: display.get("height").and_then(Value::as_u64),
                display_buffer_bytes: display.get("buffer_bytes").and_then(Value::as_u64),
                display_error: display
                    .get("error")
                    .and_then(Value::as_str)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned),
                matrix_rows: matrix.get("rows").and_then(Value::as_u64),
                matrix_cols: matrix.get("cols").and_then(Value::as_u64),
                row_pins: parse_pins(matrix.get("row_pins")),
                col_pins: parse_pins(matrix.get("col_pins")),
                encoder_a_pin: encoder.get("a_pin").and_then(Value::as_i64),
                encoder_b_pin: encoder.get("b_pin").and_then(Value::as_i64),
                encoder_button_pin: encoder.get("button_pin").and_then(Value::as_i64),
            }
        })
    }

    pub fn has_supported_display(&self) -> bool {
        matches!(
            (self.display_width, self.display_height, self.display_buffer_bytes),
            (Some(width), Some(height), Some(bytes))
                if width == DISPLAY_WIDTH as u64
                    && height == DISPLAY_HEIGHT as u64
                    && bytes == DISPLAY_BUFFER_SIZE as u64
        )
    }

    pub fn has_display_geometry(&self) -> bool {
        self.display_width.is_some()
            || self.display_height.is_some()
            || self.display_buffer_bytes.is_some()
    }
}

fn parse_pins(value: Option<&Value>) -> Vec<i64> {
    value
        .and_then(Value::as_array)
        .map(|pins| pins.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default()
}

pub fn parse_serial_line(line: &[u8]) -> Value {
    let text = String::from_utf8_lossy(line).trim().to_owned();
    if text.is_empty() {
        return json!({"type": "empty"});
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(value @ Value::Object(_)) => value,
        Ok(value) => json!({"type": "log", "message": value.to_string()}),
        Err(_) => json!({"type": "log", "message": text}),
    }
}

pub fn encode_command(message: &Value) -> Vec<u8> {
    let mut encoded = serde_json::to_vec(message).unwrap_or_default();
    encoded.push(b'\n');
    encoded
}

pub fn build_ping() -> Value {
    json!({"type": "ping"})
}

pub fn build_display_text(lines: &[String], clear: bool) -> Value {
    json!({"type": "display", "mode": "text", "lines": normalize_display_text(lines), "clear": clear})
}

pub fn normalize_display_text(lines: &[String]) -> Vec<String> {
    let mut normalized = Vec::new();
    for line in lines {
        let ascii = line
            .chars()
            .take(DISPLAY_TEXT_MAX_CHARS * (4 - normalized.len()))
            .map(|character| {
                if (' '..='~').contains(&character) {
                    character
                } else {
                    '?'
                }
            })
            .collect::<String>();
        let chars = ascii.chars().collect::<Vec<_>>();
        if chars.is_empty() {
            normalized.push(String::new());
        } else {
            for chunk in chars.chunks(DISPLAY_TEXT_MAX_CHARS) {
                normalized.push(chunk.iter().collect());
                if normalized.len() == 4 {
                    return normalized;
                }
            }
        }
        if normalized.len() == 4 {
            break;
        }
    }
    if normalized.is_empty() {
        normalized.push(String::new());
    }
    normalized
}

pub fn build_display_image(buffer: &[u8]) -> Result<Value, String> {
    if buffer.len() != DISPLAY_BUFFER_SIZE {
        return Err(format!("image buffer must be {DISPLAY_BUFFER_SIZE} bytes"));
    }
    let data = base64::engine::general_purpose::STANDARD.encode(buffer);
    let mut message = Map::new();
    message.insert("type".into(), Value::String("display".into()));
    message.insert("mode".into(), Value::String("image".into()));
    message.insert("encoding".into(), Value::String("base64".into()));
    message.insert("data".into(), Value::String(data));
    Ok(Value::Object(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firmware_contract_survives_every_fragment_boundary() {
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/fixtures/firmware_protocol.json")).unwrap();
        for event in fixture["events"].as_array().unwrap() {
            assert!(valid_device_message(event), "{event}");
            let wire = encode_command(event);
            for split in 0..=wire.len() {
                let mut decoder = LineDecoder::default();
                let mut messages = decoder.feed(&wire[..split]);
                messages.extend(decoder.feed(&wire[split..]));
                assert_eq!(messages, vec![event.clone()]);
            }
        }
        assert_eq!(fixture["commands"][0], build_ping());
        assert_eq!(
            fixture["commands"][3],
            build_display_text(&["KEYCO".into(), "1234567890123456".into()], true)
        );
        assert_eq!(
            fixture["commands"][4],
            build_display_image(&vec![0; 512]).unwrap()
        );
    }

    #[test]
    fn overlong_line_cannot_smuggle_a_valid_suffix_and_decoder_recovers() {
        let mut decoder = LineDecoder::default();
        let messages = decoder.feed(&vec![b'x'; MAX_SERIAL_LINE + 100]);
        assert_eq!(messages.len(), 1);
        assert!(decoder.buffer.is_empty());
        assert!(decoder.feed(b"{\"type\":\"pong\"}\n").is_empty());
        assert_eq!(decoder.feed(b"{\"type\":\"pong\"}\r\n"), vec![build_pong()]);
        decoder.feed(b"{partial");
        decoder.clear();
        assert_eq!(decoder.feed(b"{\"type\":\"pong\"}\n"), vec![build_pong()]);
    }

    fn build_pong() -> Value {
        json!({"type":"pong"})
    }

    #[test]
    fn malformed_events_are_not_health_signals_or_actions() {
        for message in [
            Value::Null,
            json!([]),
            json!({"type":"key","key":13,"event":"down"}),
            json!({"type":"key","key":1,"event":"bad"}),
            json!({"type":"encoder","event":"turn","delta":"one"}),
            json!({"type":"mode","state":"other"}),
            json!({"type":"hello","device":"other","protocol":1}),
        ] {
            assert!(!valid_device_message(&message));
        }
        let mut decoder = LineDecoder::default();
        assert_eq!(decoder.feed(b"[]\nnull\nno json\n\xff\n").len(), 4);
    }

    #[test]
    fn parser_keeps_objects_and_wraps_other_lines() {
        assert_eq!(parse_serial_line(br#"{"type":"pong"}"#)["type"], "pong");
        assert_eq!(parse_serial_line(b"ready")["message"], "ready");
        assert_eq!(parse_serial_line(b" \r\n")["type"], "empty");
    }

    #[test]
    fn image_payload_is_base64_and_requires_exact_size() {
        let buffer = vec![0x55; DISPLAY_BUFFER_SIZE];
        let payload = build_display_image(&buffer).unwrap();
        assert_eq!(payload["encoding"], "base64");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(payload["data"].as_str().unwrap())
                .unwrap(),
            buffer
        );
        assert!(build_display_image(&[]).is_err());
    }

    #[test]
    fn command_encoding_uses_compact_json_lines() {
        assert_eq!(encode_command(&build_ping()), b"{\"type\":\"ping\"}\n");
    }

    #[test]
    fn parses_firmware_hello_metadata() {
        let info = DeviceInfo::from_hello(&serde_json::json!({
            "type": "hello",
            "device": "keyco",
            "protocol": 1,
            "display": {"ready": true, "width": 128, "height": 32, "buffer_bytes": 512},
            "matrix": {"rows": 3, "cols": 4, "row_pins": [18, 17, 16], "col_pins": [22, 21, 20, 19]},
            "encoder": {"a_pin": 26, "b_pin": 27, "button_pin": 28}
        })).unwrap();
        assert_eq!(info.device.as_deref(), Some("keyco"));
        assert_eq!(info.protocol, Some(1));
        assert_eq!(info.row_pins, vec![18, 17, 16]);
        assert_eq!(info.col_pins, vec![22, 21, 20, 19]);
        assert_eq!(info.encoder_button_pin, Some(28));
        assert!(info.has_supported_display());
    }

    #[test]
    fn display_text_normalization_matches_firmware_limits() {
        assert_eq!(
            normalize_display_text(&[
                "1234567890123456abcé".into(),
                "third".into(),
                "fourth".into(),
                "ignored".into()
            ]),
            vec!["1234567890123456", "abc?", "third", "fourth"]
        );
        assert_eq!(normalize_display_text(&[]), vec![""]);
    }
}
