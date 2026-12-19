use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::actions::{
    ACTION_DISABLED, ACTION_MACRO, ACTION_MEDIA, ACTION_TOGGLE, ACTION_VOLUME, Action,
    DISPLAY_IMAGE, DISPLAY_MEDIA, DISPLAY_NONE, DISPLAY_TEXT, DISPLAY_VOLUME, MEDIA_VALUES,
    VOLUME_VALUES,
};

pub fn app_data_dir() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    data_dir_for(std::env::current_exe().ok().as_deref(), &manifest)
}

fn data_dir_for(executable: Option<&Path>, manifest: &Path) -> PathBuf {
    if let Some(executable) = executable
        && !executable.starts_with(manifest.join("target"))
        && let Some(directory) = executable.parent()
    {
        return directory.to_owned();
    }
    manifest.to_owned()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct PresenceSettings {
    pub enabled: bool,
    pub client_id: String,
    /// The application's OAuth2 client secret, needed to sign in for mute and deafen control.
    pub client_secret: String,
    pub show_volume: bool,
    pub show_media: bool,
    pub show_toggles: bool,
}

impl Default for PresenceSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            client_id: String::new(),
            client_secret: String::new(),
            show_volume: true,
            show_media: true,
            show_toggles: true,
        }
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
    /// Keypad screen language: "system" (follow Windows), "english" or "polish".
    pub screen_language: String,
    /// Keypad screen date format: "system" (follow Windows) or a pattern such as dd.MM.yyyy.
    pub date_format: String,
}

fn default_connect_on_start() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            start_minimized: false,
            port: None,
            connect_on_start: true,
            presence: PresenceSettings::default(),
            screen_language: "system".into(),
            date_format: "system".into(),
        }
    }
}

impl AppSettings {
    pub fn load(path: &Path) -> Self {
        Self::try_load(path).unwrap_or_default()
    }

    pub fn try_load(path: &Path) -> Result<Self, String> {
        Ok(crate::storage::read_json(path)?.unwrap_or_default())
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        Self::try_load(path)?;
        let bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        crate::storage::write_json(path, &bytes)
    }
}

pub struct ActionStore {
    pub path: PathBuf,
    pub actions: BTreeMap<String, Action>,
    pub load_error: Option<String>,
}

impl ActionStore {
    pub fn load(path: PathBuf) -> Self {
        let mut store = Self {
            path,
            actions: BTreeMap::new(),
            load_error: None,
        };
        let result: Result<BTreeMap<String, Action>, String> = (|| {
            if let Some(data) = crate::storage::read_json::<Value>(&store.path)? {
                let raw = data
                    .get("actions")
                    .unwrap_or(&data)
                    .as_object()
                    .ok_or("Actions must be a JSON object")?;
                if raw.len() > 128 || raw.keys().any(|event_id| event_id.len() > 128) {
                    return Err(
                        "Actions file exceeds supported mapping limits; file preserved".into(),
                    );
                }
                if data.get("version").is_some_and(|version| version != 1) {
                    return Err("Unsupported actions file version; file preserved".into());
                }
                let mut actions = BTreeMap::new();
                for (event_id, action) in raw {
                    let parsed = serde_json::from_value::<Action>(action.clone())
                        .map_err(|error| format!("Invalid action {event_id}: {error}"))?;
                    actions.insert(event_id.clone(), parsed);
                }
                Ok(actions)
            } else {
                for (name, member) in [
                    ("bindings.json", "bindings"),
                    ("display_rules.json", "rules"),
                ] {
                    if let Some(data) =
                        crate::storage::read_json::<Value>(&store.path.with_file_name(name))?
                        && !data.get(member).unwrap_or(&data).is_object()
                    {
                        return Err(format!("Invalid {name}: {member} must be an object"));
                    }
                }
                Ok(store.migrate_legacy())
            }
        })();
        match result {
            Ok(actions) => store.actions = actions,
            Err(error) => {
                store.load_error = Some(format!("Cannot load {}: {error}", store.path.display()))
            }
        }
        store
    }

    fn migrate_legacy(&self) -> BTreeMap<String, Action> {
        let mut migrated = BTreeMap::new();
        let bindings_path = self.path.with_file_name("bindings.json");
        if let Ok(bytes) = fs::read(bindings_path)
            && let Ok(data) = serde_json::from_slice::<Value>(&bytes)
            && let Some(bindings) = data.get("bindings").unwrap_or(&data).as_object()
        {
            for (event_id, raw) in bindings {
                if let Some(action) = migrate_action(raw) {
                    migrated.insert(event_id.clone(), action);
                }
            }
        }
        let rules_path = self.path.with_file_name("display_rules.json");
        if let Ok(bytes) = fs::read(rules_path)
            && let Ok(data) = serde_json::from_slice::<Value>(&bytes)
            && let Some(rules) = data.get("rules").unwrap_or(&data).as_object()
        {
            for (event_id, raw) in rules {
                let action = migrated.entry(event_id.clone()).or_default();
                let (display, display_value) = migrate_display(raw);
                action.display = display;
                action.display_value = display_value;
            }
        }
        migrated
    }

    pub fn get(&self, event_id: &str) -> Action {
        self.actions.get(event_id).cloned().unwrap_or_default()
    }

    pub fn set(&mut self, event_id: String, action: Action) -> Result<(), String> {
        let previous = self.actions.clone();
        if action.enabled() {
            self.actions.insert(event_id, action);
        } else {
            self.actions.remove(&event_id);
        }
        if let Err(error) = self.save() {
            self.actions = previous;
            return Err(error);
        }
        Ok(())
    }

    pub fn clear(&mut self, event_id: &str) -> Result<(), String> {
        let previous = self.actions.clone();
        self.actions.remove(event_id);
        if let Err(error) = self.save() {
            self.actions = previous;
            return Err(error);
        }
        Ok(())
    }

    pub fn toggle_state(&mut self, event_id: &str) -> Result<bool, String> {
        let Some(action) = self
            .actions
            .get_mut(event_id)
            .filter(|action| action.kind == ACTION_TOGGLE)
        else {
            return Ok(false);
        };
        action.state = !action.state;
        let state = action.state;
        if let Err(error) = self.save() {
            if let Some(action) = self.actions.get_mut(event_id) {
                action.state = !state;
            }
            return Err(error);
        }
        Ok(state)
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(error) = &self.load_error {
            return Err(error.clone());
        }
        if let Some(error) = Self::load(self.path.clone()).load_error {
            return Err(error);
        }
        let mut actions = Map::new();
        for (event_id, action) in &self.actions {
            if action.enabled() {
                actions.insert(event_id.clone(), action_value(action));
            }
        }
        let bytes = serde_json::to_vec_pretty(&json!({"version": 1, "actions": actions}))
            .map_err(|error| error.to_string())?;
        crate::storage::write_json(&self.path, &bytes)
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
    if action.kind == ACTION_TOGGLE {
        value["display_on"] = json!(action.display_on);
        value["display_on_value"] = json!(action.display_on_value);
        value["display_off"] = json!(action.display_off);
        value["display_off_value"] = json!(action.display_off_value);
    }
    value
}

fn migrate_action(raw: &Value) -> Option<Action> {
    let object = raw.as_object()?;
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or(ACTION_DISABLED);
    let value = object
        .get("value")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    if kind == "function" {
        let normalized = value.to_ascii_lowercase();
        if VOLUME_VALUES.contains(&normalized.as_str()) {
            return Some(Action {
                kind: ACTION_VOLUME.into(),
                value: normalized,
                ..Action::default()
            });
        }
        if MEDIA_VALUES.contains(&normalized.as_str()) || normalized.starts_with("media_") {
            return Some(Action {
                kind: ACTION_MEDIA.into(),
                value: normalized,
                ..Action::default()
            });
        }
        return None;
    }
    if kind == "text" {
        return (!value.is_empty()).then(|| Action {
            kind: ACTION_MACRO.into(),
            value: format!("text: {value}"),
            ..Action::default()
        });
    }
    let action = serde_json::from_value::<Action>(raw.clone())
        .ok()?
        .normalized();
    (action.kind == ACTION_TOGGLE || action.enabled()).then_some(action)
}

fn migrate_display(raw: &Value) -> (String, String) {
    let Some(object) = raw.as_object() else {
        return (DISPLAY_NONE.into(), String::new());
    };
    let display = match object
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or(DISPLAY_NONE)
    {
        "text" => DISPLAY_TEXT,
        "image" => DISPLAY_IMAGE,
        "volume_status" => DISPLAY_VOLUME,
        "media_status" => DISPLAY_MEDIA,
        _ => DISPLAY_NONE,
    };
    (
        display.into(),
        object
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
    )
}

pub const EVENTS: [(&str, &str); 28] = [
    ("key:1:down", "Key 1 press"),
    ("key:2:down", "Key 2 press"),
    ("key:3:down", "Key 3 press"),
    ("key:4:down", "Key 4 press"),
    ("key:5:down", "Key 5 press"),
    ("key:6:down", "Key 6 press"),
    ("key:7:down", "Key 7 press"),
    ("key:8:down", "Key 8 press"),
    ("key:9:down", "Key 9 press"),
    ("key:10:down", "Key 10 press"),
    ("key:11:down", "Key 11 press"),
    ("key:12:down", "Key 12 press"),
    ("key:1:up", "Key 1 release"),
    ("key:2:up", "Key 2 release"),
    ("key:3:up", "Key 3 release"),
    ("key:4:up", "Key 4 release"),
    ("key:5:up", "Key 5 release"),
    ("key:6:up", "Key 6 release"),
    ("key:7:up", "Key 7 release"),
    ("key:8:up", "Key 8 release"),
    ("key:9:up", "Key 9 release"),
    ("key:10:up", "Key 10 release"),
    ("key:11:up", "Key 11 release"),
    ("key:12:up", "Key 12 release"),
    ("encoder:cw", "Encoder clockwise"),
    ("encoder:ccw", "Encoder counter-clockwise"),
    ("encoder:button_down", "Encoder button press"),
    ("encoder:button_up", "Encoder button release"),
];

pub fn event_label(event_id: &str) -> &str {
    EVENTS
        .iter()
        .find_map(|(id, label)| (*id == event_id).then_some(*label))
        .unwrap_or(event_id)
}

pub fn event_id(label: &str) -> &str {
    EVENTS
        .iter()
        .find_map(|(id, name)| (*name == label).then_some(*id))
        .unwrap_or(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::{ACTION_TOGGLE, DISPLAY_NONE};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn legacy_migration_preserves_sources_and_explicit_empty_actions_stay_empty() {
        let directory = crate::storage::test_directory("migration");
        let bindings = br#"{"bindings":{"key:2:down":{"kind":"function","value":"volume_up"},"key:3:down":{"kind":"text","value":"hello"}}}"#;
        fs::write(directory.join("bindings.json"), bindings).unwrap();
        fs::write(
            directory.join("display_rules.json"),
            br#"{"rules":{"key:2:down":{"kind":"volume_status"}}}"#,
        )
        .unwrap();
        let path = directory.join("actions.json");
        let store = ActionStore::load(path.clone());
        assert!(store.load_error.is_none());
        assert_eq!(store.get("key:2:down").kind, ACTION_VOLUME);
        assert_eq!(store.get("key:2:down").display, DISPLAY_VOLUME);
        assert_eq!(store.get("key:3:down").value, "text: hello");
        store.save().unwrap();
        assert_eq!(fs::read(directory.join("bindings.json")).unwrap(), bindings);
        fs::write(&path, br#"{"version":1,"actions":{}}"#).unwrap();
        assert!(ActionStore::load(path).actions.is_empty());
        fs::write(directory.join("bindings.json"), br#"{"bindings":[]}"#).unwrap();
        let invalid = ActionStore::load(directory.join("new-actions.json"));
        assert!(invalid.load_error.is_some());
        assert!(invalid.save().is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    fn temp_path() -> PathBuf {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("keycorusted-actions-{id}.json"))
    }

    #[test]
    fn roundtrip_keeps_legacy_wire_shape() {
        let path = temp_path();
        let mut store = ActionStore {
            path: path.clone(),
            actions: BTreeMap::new(),
            load_error: None,
        };
        store
            .set(
                "key:1:down".into(),
                Action {
                    kind: "hotkey".into(),
                    value: "ctrl+c".into(),
                    ..Action::default()
                },
            )
            .unwrap();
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
        assert_eq!(
            data_dir_for(Some(&executable), &manifest),
            PathBuf::from("apps/keycorusted")
        );
    }
}
