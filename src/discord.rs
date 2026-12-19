use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::{Read, Write},
    path::PathBuf,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct VoiceUpdate {
    pub settings: Value,
}

fn decode_frames(buffer: &mut Vec<u8>) -> Result<Vec<(u32, Vec<u8>)>, String> {
    let mut frames = Vec::new();
    while buffer.len() >= 8 {
        let opcode = u32::from_le_bytes(buffer[..4].try_into().map_err(|_| "Invalid IPC header")?);
        let length =
            u32::from_le_bytes(buffer[4..8].try_into().map_err(|_| "Invalid IPC header")?) as usize;
        if length > 1_048_576 {
            return Err("Discord IPC frame exceeded 1 MiB".into());
        }
        if buffer.len() < length + 8 {
            break;
        }
        frames.push((opcode, buffer[8..8 + length].to_vec()));
        buffer.drain(..8 + length);
    }
    Ok(frames)
}

#[cfg(windows)]
pub struct DiscordIpc {
    pipe: std::fs::File,
    receive_buffer: Vec<u8>,
}

#[cfg(windows)]
impl DiscordIpc {
    pub fn connect(client_id: &str) -> Result<Self, String> {
        let mut last_error = String::from("Discord IPC pipe not found");
        for pipe_index in 0..10 {
            let path = PathBuf::from(format!(r"\\?\pipe\discord-ipc-{pipe_index}"));
            // GENERIC_READ | GENERIC_WRITE. The pipe stays in blocking mode: switching a
            // client handle to PIPE_NOWAIT needs FILE_WRITE_ATTRIBUTES and fails with
            // "Access denied" otherwise, so reads are polled with PeekNamedPipe instead.
            match OpenOptions::new().read(true).write(true).open(path) {
                Ok(pipe) => {
                    let mut client = Self {
                        pipe,
                        receive_buffer: Vec::new(),
                    };
                    client.send_frame(0, &json!({"v": 1, "client_id": client_id}))?;
                    return Ok(client);
                }
                Err(error) => last_error = error.to_string(),
            }
        }
        Err(last_error)
    }

    pub fn send_command(&mut self, payload: &Value) -> Result<(), String> {
        self.send_frame(1, payload)
    }

    fn bytes_available(&self) -> Result<u32, String> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{Foundation::HANDLE, System::Pipes::PeekNamedPipe};

        let handle = HANDLE(self.pipe.as_raw_handle());
        let mut available = 0u32;
        unsafe { PeekNamedPipe(handle, None, 0, None, Some(&mut available), None) }
            .map_err(|error| format!("Discord IPC closed: {error}"))?;
        Ok(available)
    }

    fn send_frame(&mut self, opcode: u32, payload: &Value) -> Result<(), String> {
        let body = serde_json::to_vec(payload).map_err(|error| error.to_string())?;
        self.send_bytes(opcode, &body)
    }

    fn send_bytes(&mut self, opcode: u32, body: &[u8]) -> Result<(), String> {
        let mut bytes = opcode.to_le_bytes().to_vec();
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(body);
        self.pipe
            .write_all(&bytes)
            .map_err(|error| error.to_string())
    }

    pub fn read_available(&mut self) -> Result<Vec<Value>, String> {
        let available = self.bytes_available()?;
        if available > 0 {
            let mut chunk = [0u8; 4096];
            let wanted = (available as usize).min(chunk.len());
            match self.pipe.read(&mut chunk[..wanted]) {
                Ok(0) => return Err("Discord IPC closed".into()),
                Ok(count) => self.receive_buffer.extend_from_slice(&chunk[..count]),
                Err(error) => return Err(error.to_string()),
            }
        }
        let mut frames = Vec::new();
        for (opcode, body) in decode_frames(&mut self.receive_buffer)? {
            match opcode {
                1 => frames.push(
                    serde_json::from_slice(&body)
                        .map_err(|error| format!("Malformed Discord IPC JSON: {error}"))?,
                ),
                2 => return Err("Discord closed the IPC session".into()),
                3 => self.send_bytes(4, &body)?,
                4 => {}
                _ => return Err(format!("Unknown Discord IPC opcode: {opcode}")),
            }
        }
        Ok(frames)
    }
}

#[cfg(not(windows))]
pub struct DiscordIpc;

#[cfg(not(windows))]
impl DiscordIpc {
    pub fn connect(_: &str) -> Result<Self, String> {
        Err("Discord voice settings require Windows".into())
    }
    pub fn send_command(&mut self, _: &Value) -> Result<(), String> {
        Err("Discord IPC is unavailable".into())
    }
    pub fn read_available(&mut self) -> Result<Vec<Value>, String> {
        Ok(Vec::new())
    }
}

pub struct DiscordSession {
    pub client_id: String,
    pub connected: bool,
    pub voice_settings: Value,
    pipe: Option<DiscordIpc>,
    next_retry: Instant,
    last_activity_sent: Instant,
    activity_dirty: bool,
    activity: Option<Value>,
    pending: HashMap<String, (String, u64, Instant)>,
    event_sequence: u64,
    voice_event_sequence: u64,
    handshake_deadline: Option<Instant>,
    last_error: Option<String>,
}

impl DiscordSession {
    pub fn new(client_id: String) -> Self {
        Self {
            client_id,
            connected: false,
            voice_settings: json!({}),
            pipe: None,
            next_retry: Instant::now(),
            last_activity_sent: Instant::now() - std::time::Duration::from_secs(3),
            activity_dirty: true,
            activity: None,
            pending: HashMap::new(),
            event_sequence: 0,
            voice_event_sequence: 0,
            handshake_deadline: None,
            last_error: None,
        }
    }

    pub fn set_activity(&mut self, activity: Option<Value>) {
        self.activity = activity;
        self.activity_dirty = true;
    }

    pub fn tick(&mut self) -> (Vec<VoiceUpdate>, Option<String>) {
        let mut updates = Vec::new();
        let mut error = None;
        if self
            .handshake_deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
            || self
                .pending
                .values()
                .any(|(_, _, sent)| sent.elapsed() >= Duration::from_secs(5))
        {
            self.reset();
            error = Some("Discord request timed out".into());
        }
        if self.pipe.is_none() && Instant::now() >= self.next_retry {
            match DiscordIpc::connect(&self.client_id) {
                Ok(pipe) => {
                    self.pipe = Some(pipe);
                    self.connected = false;
                    self.handshake_deadline = Some(Instant::now() + Duration::from_secs(5));
                    self.activity_dirty = true;
                }
                Err(message) => {
                    error = Some(message);
                    self.next_retry = Instant::now() + std::time::Duration::from_secs(5);
                }
            }
        }
        let Some(pipe) = self.pipe.as_mut() else {
            return (updates, error);
        };
        match pipe.read_available() {
            Ok(frames) => {
                for frame in frames {
                    self.handle_frame(frame, &mut updates);
                }
            }
            Err(message) => {
                self.reset();
                error = Some(message);
            }
        }
        if self.connected
            && self.activity_dirty
            && self.last_activity_sent.elapsed() >= Duration::from_secs(2)
        {
            let payload = json!({"pid":std::process::id(), "activity":self.activity});
            if let Err(message) = self.request("SET_ACTIVITY", payload) {
                error = Some(message);
            } else {
                self.activity_dirty = false;
                self.last_activity_sent = Instant::now();
            }
        }
        (updates, error.or_else(|| self.last_error.take()))
    }

    pub fn set_voice_settings(&mut self, fields: Value) -> Result<(), String> {
        if !self.connected {
            return Err("Discord is not ready".into());
        }
        if self.voice_pending() {
            return Err("Discord voice request is still pending".into());
        }
        if self
            .voice_settings
            .as_object()
            .is_none_or(|settings| settings.is_empty())
        {
            return Err("Discord voice settings unavailable; check RPC authorization".into());
        }
        self.request("SET_VOICE_SETTINGS", fields)
    }

    pub fn voice_pending(&self) -> bool {
        self.pending.values().any(|(command, _, _)| {
            matches!(
                command.as_str(),
                "GET_VOICE_SETTINGS" | "SET_VOICE_SETTINGS"
            )
        })
    }

    pub fn voice_action_pending(&self) -> bool {
        self.pending
            .values()
            .any(|(command, _, _)| command == "SET_VOICE_SETTINGS")
    }

    fn request(&mut self, command: &str, args: Value) -> Result<(), String> {
        if self.pipe.is_none() {
            return Err("Discord is not connected".into());
        }
        if self.pending.len() >= 64 {
            return Err("Too many pending Discord requests".into());
        }
        let nonce = self.nonce();
        self.pending.insert(
            nonce.clone(),
            (command.into(), self.voice_event_sequence, Instant::now()),
        );
        let pipe = self
            .pipe
            .as_mut()
            .ok_or_else(|| "Discord is not connected".to_owned())?;
        if let Err(error) = pipe.send_command(&json!({"cmd":command, "args":args, "nonce":nonce})) {
            self.reset();
            return Err(error);
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.pipe = None;
        self.connected = false;
        self.handshake_deadline = None;
        self.pending.clear();
        self.voice_settings = json!({});
        self.activity_dirty = true;
        self.next_retry = Instant::now() + Duration::from_secs(5);
    }

    fn nonce(&mut self) -> String {
        self.event_sequence = self.event_sequence.wrapping_add(1);
        format!("keycorusted-{}-{}", std::process::id(), self.event_sequence)
    }

    fn handle_frame(&mut self, frame: Value, updates: &mut Vec<VoiceUpdate>) {
        if frame["evt"] == "READY" {
            self.connected = true;
            self.handshake_deadline = None;
            if let Err(error) = self.request("GET_VOICE_SETTINGS", json!({})) {
                self.last_error = Some(error);
            }
            let nonce = self.nonce();
            if let Some(pipe) = &mut self.pipe {
                let result = pipe.send_command(
                    &json!({"cmd":"SUBSCRIBE", "evt":"VOICE_SETTINGS_UPDATE", "nonce":nonce}),
                );
                if let Err(error) = result {
                    self.reset();
                    self.last_error = Some(error);
                }
            }
            return;
        }
        let nonce = frame.get("nonce").and_then(Value::as_str).unwrap_or("");
        if frame["evt"] == "ERROR" {
            self.pending.remove(nonce);
            self.last_error = Some(format!("Discord rejected RPC request: {}", frame["data"]));
            return;
        }
        if !nonce.is_empty() {
            let data = frame.get("data").cloned().unwrap_or_else(|| json!({}));
            let pending = self.pending.remove(nonce);
            if pending.is_some_and(|(command, sequence, _)| {
                matches!(
                    command.as_str(),
                    "GET_VOICE_SETTINGS" | "SET_VOICE_SETTINGS"
                ) && sequence >= self.voice_event_sequence
            }) && (data.get("mute").is_some() || data.get("input").is_some())
            {
                merge_settings(&mut self.voice_settings, &data);
                updates.push(VoiceUpdate {
                    settings: self.voice_settings.clone(),
                });
            }
            return;
        }
        if frame.get("evt").and_then(Value::as_str) == Some("VOICE_SETTINGS_UPDATE")
            && let Some(data) = frame
                .get("data")
                .filter(|data| data.get("mute").is_some() || data.get("input").is_some())
        {
            self.voice_event_sequence = self.voice_event_sequence.wrapping_add(1);
            merge_settings(&mut self.voice_settings, data);
            updates.push(VoiceUpdate {
                settings: self.voice_settings.clone(),
            });
        }
    }
}

fn merge_settings(target: &mut Value, update: &Value) {
    if let (Some(target), Some(update)) = (target.as_object_mut(), update.as_object()) {
        for (key, value) in update {
            if value.is_object() {
                merge_settings(
                    target.entry(key.clone()).or_insert_with(|| json!({})),
                    value,
                );
            } else {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_decoder_preserves_opcode_fragmentation_and_coalesced_frames() {
        let mut bytes = 3u32.to_le_bytes().to_vec();
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(b"{}");
        for split in 0..bytes.len() {
            let mut buffer = bytes[..split].to_vec();
            assert!(decode_frames(&mut buffer).unwrap().is_empty());
            buffer.extend_from_slice(&bytes[split..]);
            assert_eq!(
                decode_frames(&mut buffer).unwrap(),
                vec![(3, b"{}".to_vec())]
            );
        }
        let mut coalesced = bytes.repeat(2);
        assert_eq!(decode_frames(&mut coalesced).unwrap().len(), 2);
        let mut oversized = 1u32.to_le_bytes().to_vec();
        oversized.extend_from_slice(&1_048_577u32.to_le_bytes());
        assert!(decode_frames(&mut oversized).is_err());
    }

    #[test]
    fn failed_requests_and_rpc_errors_do_not_change_confirmed_voice_settings() {
        let mut session = DiscordSession::new("test-client".into());
        assert!(session.request("GET_VOICE_SETTINGS", json!({})).is_err());
        assert!(session.pending.is_empty());
        session.voice_settings = json!({"mute":false, "input":{"volume":20}});
        session.pending.insert(
            "request".into(),
            ("SET_VOICE_SETTINGS".into(), 0, Instant::now()),
        );
        session.handle_frame(json!({"evt":"ERROR", "nonce":"request", "data":{"code":4006,"message":"Not authenticated"}}), &mut Vec::new());
        assert_eq!(session.voice_settings["mute"], false);
        assert!(!session.voice_pending());
        assert!(session.last_error.take().unwrap().contains("4006"));
        session.handle_frame(
            json!({"evt":"VOICE_SETTINGS_UPDATE", "data":{"mute":true}}),
            &mut Vec::new(),
        );
        assert_eq!(session.voice_settings["input"]["volume"], 20);
    }

    #[test]
    fn reconnect_cleanup_releases_pending_requests_and_resends_presence() {
        let mut session = DiscordSession::new("test-client".into());
        session.activity_dirty = false;
        session.pending.insert(
            "request".into(),
            ("SET_VOICE_SETTINGS".into(), 0, Instant::now()),
        );
        session.reset();
        assert!(!session.connected);
        assert!(session.pending.is_empty());
        assert!(session.activity_dirty);
        assert!(session.next_retry > Instant::now());
    }

    #[test]
    fn background_voice_query_is_distinct_from_an_action_in_progress() {
        let mut session = DiscordSession::new("test-client".into());
        session.pending.insert(
            "query".into(),
            ("GET_VOICE_SETTINGS".into(), 0, Instant::now()),
        );
        assert!(session.voice_pending());
        assert!(!session.voice_action_pending());
        session.pending.insert(
            "action".into(),
            ("SET_VOICE_SETTINGS".into(), 0, Instant::now()),
        );
        assert!(session.voice_action_pending());
    }

    #[test]
    fn unsolicited_voice_updates_take_precedence_over_stale_responses() {
        let mut session = DiscordSession::new("test-client".into());
        let nonce = session.nonce();
        session.pending.insert(
            nonce.clone(),
            ("GET_VOICE_SETTINGS".into(), 0, Instant::now()),
        );
        let mut updates = Vec::new();

        session.handle_frame(
            json!({"evt":"VOICE_SETTINGS_UPDATE","data":{"mute":true}}),
            &mut updates,
        );
        session.handle_frame(json!({"nonce":nonce,"data":{"mute":false}}), &mut updates);

        assert_eq!(session.voice_settings["mute"], true);
        assert_eq!(updates.len(), 1);
    }
}
