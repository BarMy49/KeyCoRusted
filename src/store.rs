use std::{collections::BTreeMap, fs, path::{Path, PathBuf}};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::actions::{
    Action, ACTION_DISABLED, ACTION_MACRO, ACTION_MEDIA, ACTION_TOGGLE, ACTION_VOLUME,
    DISPLAY_IMAGE, DISPLAY_MEDIA, DISPLAY_NONE, DISPLAY_TEXT, DISPLAY_VOLUME, VOLUME_VALUES,
    MEDIA_VALUES,
};

pub fn app_data_dir() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    data_dir_for(std::env::current_exe().ok().as_deref(), &manifest)
}

fn data_dir_for(executable: Option<&Path>, manifest: &Path) -> PathBuf {
    if let Some(executable) = executable {
        if !executable.starts_with(manifest.join("target")) {
            if let Some(directory) = executable.parent() {
                return directory.to_owned();
            }
        }
    }
    manifest.to_owned()
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let temporary = path.with_extension(format!("{}.tmp", path.extension().and_then(|value| value.to_str()).unwrap_or("data")));
    fs::write(&temporary, bytes).map_err(|error| error.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows::{core::PCWSTR, Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH}};
        let temporary_wide = temporary.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
        let target_wide = path.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
        unsafe { MoveFileExW(PCWSTR(temporary_wide.as_ptr()), PCWSTR(target_wide.as_ptr()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) }
            .map_err(|error| error.to_string())
    }
    #[cfg(not(windows))]
    { fs::rename(&temporary, path).map_err(|error| error.to_string()) }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct PresenceSettings {
    pub enabled: bool,
    pub client_id: String,
    pub show_volume: bool,
    pub show_media: bool,
    pub show_toggles: bool,
}

impl Default for PresenceSettings {
    fn default() -> Self {
        Self { enabled: false, client_id: String::new(), show_volume: true, show_media: true, show_toggles: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppSettings {
    pub start_minimized: bool,
    pub port: Option<String>,
    #[serde(default = "default_connect_on_start")]
    pub connect_on_start: bool,
    pub presence: PresenceSettings,
}

fn default_connect_on_start() -> bool { true }

impl Default for AppSettings {
    fn default() -> Self {
        Self { start_minimized: false, port: None, connect_on_start: true, presence: PresenceSettings::default() }
    }
}

impl AppSettings {
    pub fn load(path: &Path) -> Self {
        fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        write_atomic(path, &bytes)
    }
}

pub struct ActionStore {
    pub path: PathBuf,
    pub actions: BTreeMap<String, Action>,
}

impl ActionStore {
    pub fn load(path: PathBuf) -> Self {
        let mut store = Self { path, actions: BTreeMap::new() };
        if let Ok(bytes) = fs::read(&store.path) {
            if let Ok(data) = serde_json::from_slice::<Value>(&bytes) {
                let raw = data.get("actions").unwrap_or(&data);
                if let Some(actions) = raw.as_object() {
                    for (event_id, action) in actions {
                        if let Ok(action) = serde_json::from_value::<Action>(action.clone()) {
                            store.actions.insert(event_id.clone(), action.normalized());
                        }
                    }
                }
            }
        }
        if store.actions.is_empty() {
            store.actions = store.migrate_legacy();
            if !store.actions.is_empty() {
                let _ = store.save();
            }
        }
        store
    }

    fn migrate_legacy(&self) -> BTreeMap<String, Action> {
        let mut migrated = BTreeMap::new();
        let bindings_path = self.path.with_file_name("bindings.json");
        if let Ok(bytes) = fs::read(bindings_path) {
            if let Ok(data) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(bindings) = data.get("bindings").unwrap_or(&data).as_object() {
                    for (event_id, raw) in bindings {
                        if let Some(action) = migrate_action(raw) {
                            migrated.insert(event_id.clone(), action);
                        }
                    }
                }
            }
        }
        let rules_path = self.path.with_file_name("display_rules.json");
        if let Ok(bytes) = fs::read(rules_path) {
            if let Ok(data) = serde_json::from_slice::<Value>(&bytes) {
                if let Some(rules) = data.get("rules").unwrap_or(&data).as_object() {
                    for (event_id, raw) in rules {
                        let action = migrated.entry(event_id.clone()).or_default();
                        let (display, display_value) = migrate_display(raw);
                        action.display = display;
                        action.display_value = display_value;
                    }
                }
            }
        }
        migrated
    }

    pub fn get(&self, event_id: &str) -> Action {
        self.actions.get(event_id).cloned().unwrap_or_default()
    }

    pub fn set(&mut self, event_id: String, action: Action) -> Result<(), String> {
        if action.enabled() {
            self.actions.insert(event_id, action);
        } else {
            self.actions.remove(&event_id);
        }
        self.save()
    }

    pub fn clear(&mut self, event_id: &str) -> Result<(), String> {
        self.actions.remove(event_id);
        self.save()
    }

    pub fn toggle_state(&mut self, event_id: &str) -> Result<bool, String> {
        let Some(action) = self.actions.get_mut(event_id).filter(|action| action.kind == ACTION_TOGGLE) else {
            return Ok(false);
        };
        action.state = !action.state;
        let state = action.state;
        self.save()?;
        Ok(state)
    }

    pub fn save(&self) -> Result<(), String> {
        let mut actions = Map::new();
        for (event_id, action) in &self.actions {
            if action.enabled() {
                actions.insert(event_id.clone(), action_value(action));
            }
        }
        let bytes = serde_json::to_vec_pretty(&json!({"version": 1, "actions": actions}))
            .map_err(|error| error.to_string())?;
        write_atomic(&self.path, &bytes)
    }
}

fn action_value(action: &Action) -> Value {
    let mut value = json!({
        "kind": action.kind,
        "value": action.value,
        "display": action.display,
        "display_value": action.display_value,
    });
    if matches!(action.kind.as_str(), ACTION_TOGGLE | "discord") {
        value["state"] = json!(action.state);
        value["action_on"] = json!(action.action_on);
        value["action_off"] = json!(action.action_off);
        value["image_on"] = json!(action.image_on);
        value["image_off"] = json!(action.image_off);
    }
    value
}

fn migrate_action(raw: &Value) -> Option<Action> {
    let object = raw.as_object()?;
    let kind = object.get("kind").and_then(Value::as_str).unwrap_or(ACTION_DISABLED);
    let value = object.get("value").and_then(Value::as_str).unwrap_or("").trim().to_owned();
    if kind == "function" {
        let normalized = value.to_ascii_lowercase();
        if VOLUME_VALUES.contains(&normalized.as_str()) {
            return Some(Action { kind: ACTION_VOLUME.into(), value: normalized, ..Action::default() });
        }
        if MEDIA_VALUES.contains(&normalized.as_str()) || normalized.starts_with("media_") {
            return Some(Action { kind: ACTION_MEDIA.into(), value: normalized, ..Action::default() });
        }
        return None;
    }
    if kind == "text" {
        return (!value.is_empty()).then(|| Action { kind: ACTION_MACRO.into(), value: format!("text: {value}"), ..Action::default() });
    }
    let action = serde_json::from_value::<Action>(raw.clone()).ok()?.normalized();
    (action.kind == ACTION_TOGGLE || action.enabled()).then_some(action)
}

fn migrate_display(raw: &Value) -> (String, String) {
    let Some(object) = raw.as_object() else { return (DISPLAY_NONE.into(), String::new()); };
    let display = match object.get("kind").and_then(Value::as_str).unwrap_or(DISPLAY_NONE) {
        "text" => DISPLAY_TEXT,
        "image" => DISPLAY_IMAGE,
        "volume_status" => DISPLAY_VOLUME,
        "media_status" => DISPLAY_MEDIA,
        _ => DISPLAY_NONE,
    };
    (display.into(), object.get("value").and_then(Value::as_str).unwrap_or("").to_owned())
}

pub const EVENTS: [(&str, &str); 28] = [
    ("key:1:down", "Key 1 press"), ("key:2:down", "Key 2 press"),
    ("key:3:down", "Key 3 press"), ("key:4:down", "Key 4 press"),
    ("key:5:down", "Key 5 press"), ("key:6:down", "Key 6 press"),
    ("key:7:down", "Key 7 press"), ("key:8:down", "Key 8 press"),
    ("key:9:down", "Key 9 press"), ("key:10:down", "Key 10 press"),
    ("key:11:down", "Key 11 press"), ("key:12:down", "Key 12 press"),
    ("key:1:up", "Key 1 release"), ("key:2:up", "Key 2 release"),
    ("key:3:up", "Key 3 release"), ("key:4:up", "Key 4 release"),
    ("key:5:up", "Key 5 release"), ("key:6:up", "Key 6 release"),
    ("key:7:up", "Key 7 release"), ("key:8:up", "Key 8 release"),
    ("key:9:up", "Key 9 release"), ("key:10:up", "Key 10 release"),
    ("key:11:up", "Key 11 release"), ("key:12:up", "Key 12 release"),
    ("encoder:cw", "Encoder clockwise"), ("encoder:ccw", "Encoder counter-clockwise"),
    ("encoder:button_down", "Encoder button press"), ("encoder:button_up", "Encoder button release"),
];

pub fn event_label(event_id: &str) -> &str {
    EVENTS.iter().find_map(|(id, label)| (*id == event_id).then_some(*label)).unwrap_or(event_id)
}

pub fn event_id(label: &str) -> &str {
    EVENTS.iter().find_map(|(id, name)| (*name == label).then_some(*id)).unwrap_or(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{ACTION_TOGGLE, DISPLAY_NONE};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_path() -> PathBuf {
        let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        std::env::temp_dir().join(format!("keycorusted-actions-{id}.json"))
    }

    #[test]
    fn roundtrip_keeps_legacy_wire_shape() {
        let path = temp_path();
        let mut store = ActionStore { path: path.clone(), actions: BTreeMap::new() };
        store.set("key:1:down".into(), Action { kind: "hotkey".into(), value: "ctrl+c".into(), ..Action::default() }).unwrap();
        let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["version"], 1);
        assert_eq!(saved["actions"]["key:1:down"]["value"], "ctrl+c");
        assert!(saved["actions"]["key:1:down"].get("state").is_none());
        let loaded = ActionStore::load(path.clone());
        assert_eq!(loaded.get("key:1:down").value, "ctrl+c");
        let _ = fs::remove_file(path);
    }

    #[test]
    fn toggle_and_migration_preserve_old_settings() {
        let path = temp_path();
        fs::write(&path, br#"{"actions":{"key:4:down":{"kind":"toggle","state":false,"action_on":"f13","display":"none"}}}"#).unwrap();
        let mut store = ActionStore::load(path.clone());
        assert_eq!(store.get("key:4:down").display, DISPLAY_NONE);
        assert!(store.toggle_state("key:4:down").unwrap());
        assert_eq!(store.get("key:4:down").kind, ACTION_TOGGLE);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn development_data_dir_uses_rust_project_root() {
        let manifest = PathBuf::from("workspace/keycorusted");
        let executable = manifest.join("target/debug/keycorusted");
        assert_eq!(data_dir_for(Some(&executable), &manifest), manifest);
    }

    #[test]
    fn packaged_data_dir_stays_next_to_executable() {
        let manifest = PathBuf::from("workspace/keycorusted");
        let executable = PathBuf::from("apps/keycorusted/keycorusted");
        assert_eq!(data_dir_for(Some(&executable), &manifest), PathBuf::from("apps/keycorusted"));
    }
}
