use base64::Engine as _;
use serde_json::{Map, Value, json};

pub const DISPLAY_WIDTH: usize = 128;
pub const DISPLAY_HEIGHT: usize = 32;
pub const DISPLAY_BUFFER_SIZE: usize = DISPLAY_WIDTH * DISPLAY_HEIGHT / 8;
pub const DISPLAY_TEXT_MAX_CHARS: usize = 16;

pub fn parse_serial_line(line: &[u8]) -> Value {
    let text = String::from_utf8_lossy(line).trim().to_owned();
    if text.is_empty() {
        return json!({"type": "empty"});
    }
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(_)) => serde_json::from_str(&text).unwrap_or(Value::Null),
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
    json!({"type": "display", "mode": "text", "lines": lines, "clear": clear})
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
}
