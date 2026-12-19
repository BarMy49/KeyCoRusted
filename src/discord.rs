use std::{
    collections::HashMap,
    fs::OpenOptions,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, TryRecvError, channel},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Scopes needed to read and change mute, deafen and the other voice settings over RPC.
/// Discord grants them to the application's owner and its team members or app testers.
const VOICE_SCOPES: &[&str] = &["rpc", "rpc.voice.read", "rpc.voice.write"];
const TOKEN_URL: &str = "https://discord.com/api/oauth2/token";
/// RPC's AUTHORIZE refuses a redirect_uri argument but fails when the application has no
/// redirect registered, so the README asks for this one and the code exchange repeats it.
pub const REDIRECT_URI: &str = "http://localhost";
/// AUTHORIZE waits for the person to click Authorize in Discord, so it gets far longer than
/// the 5 seconds other requests get.
const AUTHORIZE_TIMEOUT: Duration = Duration::from_secs(120);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug)]
pub struct VoiceUpdate {
    pub settings: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoredToken {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: i64,
}

impl StoredToken {
    fn usable_for(&self, client_id: &str, now: i64) -> bool {
        self.client_id == client_id && !self.access_token.is_empty() && self.expires_at > now + 60
    }
}

pub fn load_token(path: &Path) -> Option<StoredToken> {
    crate::storage::read_json::<StoredToken>(path)
        .ok()
        .flatten()
}

fn save_token(path: &Path, token: &StoredToken) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(token).map_err(|error| error.to_string())?;
    // A damaged token file only costs a new sign-in, so it is replaced rather than kept.
    crate::storage::write_atomic(path, &bytes)
}

#[derive(Clone, Debug)]
enum Grant {
    Code(String),
    Refresh(String),
}

fn token_form(client_id: &str, client_secret: &str, grant: &Grant) -> Vec<(&'static str, String)> {
    let mut form = vec![
        ("client_id", client_id.to_owned()),
        ("client_secret", client_secret.to_owned()),
    ];
    match grant {
        Grant::Code(code) => {
            form.push(("grant_type", "authorization_code".into()));
            form.push(("code", code.clone()));
            form.push(("redirect_uri", REDIRECT_URI.into()));
        }
        Grant::Refresh(refresh) => {
            form.push(("grant_type", "refresh_token".into()));
            form.push(("refresh_token", refresh.clone()));
        }
    }
    form
}

fn parse_token_response(
    client_id: &str,
    status: u16,
    body: &str,
    now: i64,
) -> Result<StoredToken, String> {
    let value: Value = serde_json::from_str(body)
        .map_err(|_| format!("Discord token exchange failed (HTTP {status})"))?;
    if !(200..300).contains(&status) {
        let reason = value
            .get("error_description")
            .or_else(|| value.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        return Err(format!(
            "Discord token exchange failed (HTTP {status}): {reason}"
        ));
    }
    let access_token = value
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .ok_or("Discord token response had no access token")?;
    Ok(StoredToken {
        client_id: client_id.to_owned(),
        access_token: access_token.to_owned(),
        refresh_token: value
            .get("refresh_token")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        expires_at: now
            + value
                .get("expires_in")
                .and_then(Value::as_i64)
                .unwrap_or(3600),
    })
}

fn exchange_token(
    client_id: &str,
    client_secret: &str,
    grant: &Grant,
) -> Result<StoredToken, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into();
    let mut response = agent
        .post(TOKEN_URL)
        .send_form(token_form(client_id, client_secret, grant))
        .map_err(|error| format!("Discord token exchange failed: {error}"))?;
    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|error| format!("Discord token exchange failed: {error}"))?;
    parse_token_response(client_id, status, &body, chrono::Utc::now().timestamp())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthState {
    /// Not signed in yet: waiting for Discord to say READY.
    Idle,
    /// Discord is showing the Authorize prompt.
    Authorizing,
    /// Swapping a code or refresh token for an access token over HTTPS.
    Exchanging,
    /// AUTHENTICATE sent, waiting for Discord's answer.
    Authenticating,
    Authenticated,
    /// Sign-in is off (no client secret) or failed; Rich Presence still works.
    Unavailable,
}

struct PendingExchange {
    receiver: Receiver<Result<StoredToken, String>>,
    refresh: bool,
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
    pub client_secret: String,
    token_path: Option<PathBuf>,
    pub auth: AuthState,
    exchange: Option<PendingExchange>,
    /// Set once Discord has been asked to authorize in this session, so a sign-in that keeps
    /// failing doesn't show the prompt again and again.
    authorize_attempted: bool,
    notices: Vec<String>,
}

impl DiscordSession {
    #[cfg(test)]
    pub fn new(client_id: String) -> Self {
        Self::with_auth(client_id, String::new(), None)
    }

    pub fn with_auth(
        client_id: String,
        client_secret: String,
        token_path: Option<PathBuf>,
    ) -> Self {
        Self {
            client_secret,
            token_path,
            auth: AuthState::Idle,
            exchange: None,
            authorize_attempted: false,
            notices: Vec::new(),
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
                .any(|(command, _, sent)| sent.elapsed() >= request_timeout(command))
        {
            if self.auth == AuthState::Authorizing {
                self.auth = AuthState::Unavailable;
                error =
                    Some("Discord sign-in timed out: nobody clicked Authorize in Discord".into());
            } else {
                error = Some("Discord request timed out".into());
            }
            self.reset();
        }
        self.poll_exchange();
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

    /// Informational lines for the activity log (sign-in progress), drained by the engine.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    /// Why voice actions can't run right now, worded for the activity log.
    pub fn voice_unavailable_reason(&self) -> String {
        match self.auth {
            _ if !self.connected => "Discord is not connected".into(),
            AuthState::Unavailable if self.client_secret.trim().is_empty() => {
                "Discord voice control needs the client secret in Settings".into()
            }
            AuthState::Unavailable => {
                "Discord sign-in failed; press Apply settings to try again".into()
            }
            AuthState::Authenticated => "Discord voice settings have not arrived yet".into(),
            _ => "Discord sign-in is still in progress".into(),
        }
    }

    fn start_auth(&mut self) {
        if self.client_secret.trim().is_empty() {
            if self.auth != AuthState::Unavailable {
                self.notices.push(
                    "Discord presence is on. Add the client secret in Settings to control mute and deafen".into(),
                );
            }
            self.auth = AuthState::Unavailable;
            return;
        }
        let now = chrono::Utc::now().timestamp();
        let token = self.token_path.as_deref().and_then(load_token);
        match token {
            Some(token) if token.usable_for(&self.client_id, now) => {
                self.authenticate(&token.access_token)
            }
            Some(token) if token.client_id == self.client_id && !token.refresh_token.is_empty() => {
                self.start_exchange(Grant::Refresh(token.refresh_token))
            }
            _ => self.authorize(),
        }
    }

    fn authorize(&mut self) {
        if self.authorize_attempted {
            self.auth = AuthState::Unavailable;
            return;
        }
        self.authorize_attempted = true;
        self.forget_token();
        let args = json!({"client_id": self.client_id, "scopes": VOICE_SCOPES});
        match self.request("AUTHORIZE", args) {
            Ok(()) => {
                self.auth = AuthState::Authorizing;
                self.notices
                    .push("Discord sign-in: click Authorize in the Discord window".into());
            }
            Err(error) => {
                self.auth = AuthState::Unavailable;
                self.last_error = Some(error);
            }
        }
    }

    fn authenticate(&mut self, access_token: &str) {
        match self.request("AUTHENTICATE", json!({"access_token": access_token})) {
            Ok(()) => self.auth = AuthState::Authenticating,
            Err(error) => self.last_error = Some(error),
        }
    }

    fn start_exchange(&mut self, grant: Grant) {
        let (sender, receiver) = channel();
        let refresh = matches!(grant, Grant::Refresh(_));
        let client_id = self.client_id.clone();
        let client_secret = self.client_secret.clone();
        let spawned = std::thread::Builder::new()
            .name("keycorusted-discord-auth".into())
            .spawn(move || {
                let _ = sender.send(exchange_token(&client_id, &client_secret, &grant));
            });
        match spawned {
            Ok(_) => {
                self.exchange = Some(PendingExchange { receiver, refresh });
                self.auth = AuthState::Exchanging;
            }
            Err(error) => {
                self.auth = AuthState::Unavailable;
                self.last_error = Some(format!("Cannot start Discord sign-in: {error}"));
            }
        }
    }

    fn poll_exchange(&mut self) {
        let Some(exchange) = &self.exchange else {
            return;
        };
        let result = match exchange.receiver.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("Discord sign-in stopped unexpectedly".into()),
        };
        let refresh = exchange.refresh;
        self.exchange = None;
        match result {
            Ok(token) => {
                if let Some(path) = &self.token_path
                    && let Err(error) = save_token(path, &token)
                {
                    self.last_error = Some(format!("Cannot save Discord sign-in: {error}"));
                }
                if self.pipe.is_some() && self.connected {
                    self.authenticate(&token.access_token);
                } else {
                    // READY after the reconnect picks the saved token up.
                    self.auth = AuthState::Idle;
                }
            }
            Err(_) if refresh => {
                // An expired or revoked refresh token: sign in from scratch.
                self.forget_token();
                if self.pipe.is_some() && self.connected {
                    self.authorize();
                } else {
                    self.auth = AuthState::Idle;
                }
            }
            Err(error) => {
                self.auth = AuthState::Unavailable;
                self.last_error = Some(error);
            }
        }
    }

    fn forget_token(&self) {
        if let Some(path) = &self.token_path {
            let _ = std::fs::remove_file(path);
        }
    }

    fn on_authenticated(&mut self) {
        self.auth = AuthState::Authenticated;
        self.authorize_attempted = false;
        self.notices
            .push("Discord sign-in complete: mute and deafen can be controlled".into());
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
    }

    pub fn set_voice_settings(&mut self, fields: Value) -> Result<(), String> {
        if !self.connected {
            return Err("Discord is not ready".into());
        }
        if self.auth != AuthState::Authenticated {
            return Err(self.voice_unavailable_reason());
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
        if !matches!(self.auth, AuthState::Unavailable | AuthState::Exchanging) {
            self.auth = AuthState::Idle;
        }
    }

    fn nonce(&mut self) -> String {
        self.event_sequence = self.event_sequence.wrapping_add(1);
        format!("keycorusted-{}-{}", std::process::id(), self.event_sequence)
    }

    fn handle_frame(&mut self, frame: Value, updates: &mut Vec<VoiceUpdate>) {
        if frame["evt"] == "READY" {
            self.connected = true;
            self.handshake_deadline = None;
            // Rich Presence works without signing in; voice settings need AUTHENTICATE first.
            if self.auth != AuthState::Exchanging {
                self.start_auth();
            }
            return;
        }
        let nonce = frame.get("nonce").and_then(Value::as_str).unwrap_or("");
        if frame["evt"] == "ERROR" {
            let command = self.pending.remove(nonce).map(|(command, _, _)| command);
            match command.as_deref() {
                Some("AUTHENTICATE") => {
                    // A stored token Discord no longer accepts: ask for a fresh sign-in.
                    self.authorize();
                }
                Some("AUTHORIZE") => {
                    self.auth = AuthState::Unavailable;
                    self.last_error = Some(authorize_error(&frame["data"]));
                }
                _ => {
                    self.last_error =
                        Some(format!("Discord rejected RPC request: {}", frame["data"]))
                }
            }
            return;
        }
        if !nonce.is_empty() {
            let data = frame.get("data").cloned().unwrap_or_else(|| json!({}));
            let pending = self.pending.remove(nonce);
            match pending.as_ref().map(|(command, _, _)| command.as_str()) {
                Some("AUTHORIZE") => {
                    match data.get("code").and_then(Value::as_str) {
                        Some(code) if !code.is_empty() => {
                            self.start_exchange(Grant::Code(code.to_owned()))
                        }
                        _ => {
                            self.auth = AuthState::Unavailable;
                            self.last_error =
                                Some("Discord sign-in returned no authorization code".into());
                        }
                    }
                    return;
                }
                Some("AUTHENTICATE") => {
                    self.on_authenticated();
                    return;
                }
                _ => {}
            }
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

fn authorize_error(data: &Value) -> String {
    let message = data
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if message.contains("redirect_uri") {
        format!(
            "Discord sign-in needs a redirect: in the Developer Portal open OAuth2, add {REDIRECT_URI} under Redirects, save, then press Apply settings ({message})"
        )
    } else {
        format!("Discord sign-in was declined or refused: {data}")
    }
}

fn request_timeout(command: &str) -> Duration {
    if command == "AUTHORIZE" {
        AUTHORIZE_TIMEOUT
    } else {
        REQUEST_TIMEOUT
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
    fn token_exchange_form_and_response_parsing() {
        let form = token_form("app", "secret", &Grant::Code("abc".into()));
        assert!(form.contains(&("grant_type", "authorization_code".into())));
        assert!(form.contains(&("code", "abc".into())));
        assert!(form.contains(&("redirect_uri", REDIRECT_URI.into())));
        let form = token_form("app", "secret", &Grant::Refresh("r1".into()));
        assert!(form.contains(&("grant_type", "refresh_token".into())));
        assert!(form.contains(&("refresh_token", "r1".into())));

        let token = parse_token_response(
            "app",
            200,
            r#"{"access_token":"a1","refresh_token":"r2","expires_in":604800}"#,
            1_000,
        )
        .unwrap();
        assert_eq!(token.expires_at, 605_800);
        assert!(token.usable_for("app", 1_000));
        assert!(!token.usable_for("other-app", 1_000));
        assert!(!token.usable_for("app", 605_790));

        let error =
            parse_token_response("app", 401, r#"{"error":"invalid_client"}"#, 0).unwrap_err();
        assert!(error.contains("401") && error.contains("invalid_client"));
        assert!(parse_token_response("app", 200, "{}", 0).is_err());
    }

    #[test]
    fn voice_changes_wait_for_sign_in_and_missing_secret_is_reported() {
        let mut session = DiscordSession::new("test-client".into());
        session.connected = true;
        session.voice_settings = json!({"mute":false, "deaf":false});
        session.start_auth();
        assert_eq!(session.auth, AuthState::Unavailable);
        assert!(session.take_notices()[0].contains("client secret"));
        assert!(
            session
                .set_voice_settings(json!({"mute":true}))
                .unwrap_err()
                .contains("client secret")
        );
    }

    #[test]
    fn declined_authorization_stops_the_sign_in() {
        let mut session = DiscordSession::with_auth("app".into(), "secret".into(), None);
        session.auth = AuthState::Authorizing;
        session
            .pending
            .insert("auth".into(), ("AUTHORIZE".into(), 0, Instant::now()));
        session.handle_frame(
            json!({"evt":"ERROR","nonce":"auth","data":{"code":5000,"message":"OAuth2 Error"}}),
            &mut Vec::new(),
        );
        assert_eq!(session.auth, AuthState::Unavailable);
        assert!(session.last_error.take().unwrap().contains("declined"));
        let missing = json!({"code":5000,"message":"OAuth2 Error: invalid_request: Missing \"redirect_uri\" in request."});
        assert!(authorize_error(&missing).contains("add http://localhost under Redirects"));
        assert_eq!(request_timeout("AUTHORIZE"), AUTHORIZE_TIMEOUT);
        assert_eq!(request_timeout("SET_VOICE_SETTINGS"), REQUEST_TIMEOUT);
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
