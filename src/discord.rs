use std::{collections::HashMap, fs::OpenOptions, io::{Read, Write}, path::PathBuf, time::Instant};

use serde_json::{Value, json};

#[derive(Clone, Debug)]
pub struct VoiceUpdate {
    pub settings: Value,
}

#[cfg(windows)]
pub struct DiscordIpc {
    pipe: std::fs::File,
    receive_buffer: Vec<u8>,
}

#[cfg(windows)]
impl DiscordIpc {
    pub fn connect(client_id: &str) -> Result<Self, String> {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows::Win32::System::Pipes::{SetNamedPipeHandleState, PIPE_NOWAIT};

        let mut last_error = String::from("Discord IPC pipe not found");
        for pipe_index in 0..10 {
            let path = PathBuf::from(format!(r"\\?\pipe\discord-ipc-{pipe_index}"));
            match OpenOptions::new().access_mode(0x3).open(path) {
                Ok(pipe) => {
                    let mode = PIPE_NOWAIT;
                    let handle = windows::Win32::Foundation::HANDLE(pipe.as_raw_handle() as *mut std::ffi::c_void);
                    let _ = unsafe { SetNamedPipeHandleState(handle, Some(&mode), None, None) };
                    let mut client = Self { pipe, receive_buffer: Vec::new() };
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

    fn send_frame(&mut self, opcode: u32, payload: &Value) -> Result<(), String> {
        let body = serde_json::to_vec(payload).map_err(|error| error.to_string())?;
        self.pipe.write_all(&opcode.to_le_bytes()).map_err(|error| error.to_string())?;
        self.pipe.write_all(&(body.len() as u32).to_le_bytes()).map_err(|error| error.to_string())?;
        self.pipe.write_all(&body).map_err(|error| error.to_string())?;
        self.pipe.flush().map_err(|error| error.to_string())
    }

    pub fn read_available(&mut self) -> Result<Vec<Value>, String> {
        let mut chunk = [0u8; 4096];
        match self.pipe.read(&mut chunk) {
            Ok(count) => self.receive_buffer.extend_from_slice(&chunk[..count]),
            Err(error) if matches!(error.raw_os_error(), Some(232 | 109 | 536)) => {}
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error.to_string()),
        }
        let mut frames = Vec::new();
        loop {
            if self.receive_buffer.len() < 8 { break; }
            let body_length = u32::from_le_bytes(self.receive_buffer[4..8].try_into().unwrap()) as usize;
            if body_length > 1_048_576 { return Err("Discord IPC frame exceeded 1 MiB".into()); }
            if self.receive_buffer.len() < body_length + 8 { break; }
            let body = self.receive_buffer[8..8 + body_length].to_vec();
            self.receive_buffer.drain(..8 + body_length);
            if let Ok(value) = serde_json::from_slice(&body) { frames.push(value); }
        }
        Ok(frames)
    }
}

#[cfg(not(windows))]
pub struct DiscordIpc;

#[cfg(not(windows))]
impl DiscordIpc {
    pub fn connect(_: &str) -> Result<Self, String> { Err("Discord voice settings require Windows".into()) }
    pub fn send_command(&mut self, _: &Value) -> Result<(), String> { Err("Discord IPC is unavailable".into()) }
    pub fn read_available(&mut self) -> Result<Vec<Value>, String> { Ok(Vec::new()) }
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
    pending: HashMap<String, (String, u64)>,
    event_sequence: u64,
    voice_event_sequence: u64,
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
        }
    }

    pub fn set_activity(&mut self, activity: Option<Value>) {
        self.activity = activity;
        self.activity_dirty = true;
    }

    pub fn tick(&mut self) -> (Vec<VoiceUpdate>, Option<String>) {
        let mut updates = Vec::new();
        let mut error = None;
        if self.pipe.is_none() && Instant::now() >= self.next_retry {
            match DiscordIpc::connect(&self.client_id) {
                Ok(pipe) => {
                    self.pipe = Some(pipe);
                    self.connected = true;
                    let nonce = self.nonce();
                    self.pending.insert(nonce.clone(), ("GET_VOICE_SETTINGS".into(), self.voice_event_sequence));
                    if let Some(pipe) = self.pipe.as_mut() {
                        let _ = pipe.send_command(&json!({"cmd":"GET_VOICE_SETTINGS","nonce":nonce}));
                    }
                }
                Err(message) => {
                    error = Some(message);
                    self.next_retry = Instant::now() + std::time::Duration::from_secs(5);
                }
            }
        }
        let Some(pipe) = self.pipe.as_mut() else { return (updates, error); };
        match pipe.read_available() {
            Ok(frames) => {
                for frame in frames { self.handle_frame(frame, &mut updates); }
            }
            Err(message) => {
                self.pipe = None;
                self.connected = false;
                self.next_retry = Instant::now() + std::time::Duration::from_secs(5);
                error = Some(message);
            }
        }
        if self.activity_dirty && self.last_activity_sent.elapsed() >= std::time::Duration::from_secs(2) {
            let payload = json!({"cmd":"SET_ACTIVITY", "args":{"pid":std::process::id(), "activity":self.activity}});
            if let Some(pipe) = self.pipe.as_mut() {
                if let Err(message) = pipe.send_command(&payload) {
                    self.pipe = None;
                    self.connected = false;
                    self.next_retry = Instant::now() + std::time::Duration::from_secs(5);
                    error = Some(message);
                } else {
                    self.activity_dirty = false;
                    self.last_activity_sent = Instant::now();
                }
            }
        }
        (updates, error)
    }

    pub fn set_voice_settings(&mut self, fields: Value) -> Result<(), String> {
        if self.pipe.is_none() { return Err("Discord is not connected".into()); }
        let nonce = self.nonce();
        self.pending.insert(nonce.clone(), ("SET_VOICE_SETTINGS".into(), self.voice_event_sequence));
        let pipe = self.pipe.as_mut().ok_or_else(|| "Discord is not connected".to_owned())?;
        if let Err(error) = pipe.send_command(&json!({"cmd":"SET_VOICE_SETTINGS", "args":fields, "nonce":nonce})) {
            self.pending.remove(&nonce);
            return Err(error);
        }
        Ok(())
    }

    fn nonce(&mut self) -> String {
        self.event_sequence += 1;
        format!("keycorusted-{}-{}", std::process::id(), self.event_sequence)
    }

    fn handle_frame(&mut self, frame: Value, updates: &mut Vec<VoiceUpdate>) {
        let nonce = frame.get("nonce").and_then(Value::as_str).unwrap_or("");
        if !nonce.is_empty() {
            let data = frame.get("data").cloned().unwrap_or_else(|| json!({}));
            let pending = self.pending.remove(nonce);
            if pending.is_some_and(|(command, sequence)| {
                matches!(command.as_str(), "GET_VOICE_SETTINGS" | "SET_VOICE_SETTINGS")
                    && sequence >= self.voice_event_sequence
            }) && (data.get("mute").is_some() || data.get("input").is_some()) {
                self.voice_settings = data.clone();
                updates.push(VoiceUpdate { settings: data });
            }
            return;
        }
        if frame.get("evt").and_then(Value::as_str) == Some("VOICE_SETTINGS_UPDATE") {
            if let Some(data) = frame.get("data").filter(|data| data.get("mute").is_some() || data.get("input").is_some()) {
                self.voice_event_sequence += 1;
                self.voice_settings = data.clone();
                updates.push(VoiceUpdate { settings: data.clone() });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsolicited_voice_updates_take_precedence_over_stale_responses() {
        let mut session = DiscordSession::new("test-client".into());
        let nonce = session.nonce();
        session.pending.insert(nonce.clone(), ("GET_VOICE_SETTINGS".into(), 0));
        let mut updates = Vec::new();

        session.handle_frame(json!({"evt":"VOICE_SETTINGS_UPDATE","data":{"mute":true}}), &mut updates);
        session.handle_frame(json!({"nonce":nonce,"data":{"mute":false}}), &mut updates);

        assert_eq!(session.voice_settings["mute"], true);
        assert_eq!(updates.len(), 1);
    }
}
