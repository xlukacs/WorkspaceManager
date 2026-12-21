// Minimal JSON store for the Tauri spike. It reads the same file as the
// Electron app (src/agent/loadStore.ts resolves it) but never writes to disk:
// the spike must not corrupt real app data, so changes live in memory only.
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;

pub fn resolve_store_path() -> Result<PathBuf, String> {
    if let Ok(path) = std::env::var("WORKSPACE_MANAGER_STORE") {
        return Ok(PathBuf::from(path));
    }
    let home = std::env::var("HOME").map_err(|_| "HOME is not set".to_string())?;
    let config_root = std::env::var("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(home).join(".config"));
    Ok(config_root.join("workspace-manager").join("workspace-manager.json"))
}

pub fn default_settings() -> Value {
    json!({
        "preferredShell": "bash",
        "nodeCaCertificate": null,
        "preferredExternalTerminal": "auto",
        "defaultOpenTarget": "cursor"
    })
}

pub fn default_ui() -> Value {
    json!({
        "selectedGroupId": "all",
        "selectedWorkspaceId": null,
        "selectedWorktreeByWorkspace": {},
        "sidebarCollapsed": true,
        "collapsedGroupIds": [],
        "consoleTabFilter": "all"
    })
}

pub struct Store {
    path: PathBuf,
    state: Mutex<Value>,
}

impl Store {
    pub fn load() -> Result<Self, String> {
        let path = resolve_store_path()?;
        let state = match fs::read_to_string(&path) {
            Ok(raw) => serde_json::from_str(&raw).map_err(|error| format!("Invalid store {}: {error}", path.display()))?,
            Err(_) => json!({}),
        };
        Ok(Store { path, state: Mutex::new(state) })
    }

    /// A store that serves defaults when the file is unreadable or invalid.
    pub fn empty() -> Self {
        Store {
            path: resolve_store_path().unwrap_or_else(|_| PathBuf::from("workspace-manager.json")),
            state: Mutex::new(json!({})),
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    pub fn get(&self, key: &str) -> Value {
        self.state.lock().unwrap().get(key).cloned().unwrap_or(Value::Null)
    }

    pub fn array(&self, key: &str) -> Vec<Value> {
        self.get(key).as_array().cloned().unwrap_or_default()
    }

    pub fn set(&self, key: &str, value: Value) {
        if let Some(object) = self.state.lock().unwrap().as_object_mut() {
            object.insert(key.to_string(), value);
        }
        self.save();
    }

    /// Opt-in disk persistence for the spike (WSM_SPIKE_WRITE=1). Off by default
    /// so experimenting never touches the real workspace manager store. Terminal
    /// buffers are excluded: they change on every output chunk.
    pub fn save(&self) {
        if std::env::var("WSM_SPIKE_WRITE").as_deref() != Ok("1") {
            return;
        }
        let state = self.state.lock().unwrap();
        let temporary = self.path.with_extension("json.spike-tmp");
        let written = serde_json::to_string_pretty(&*state)
            .map_err(|error| error.to_string())
            .and_then(|raw| fs::write(&temporary, raw).map_err(|error| error.to_string()))
            .and_then(|_| fs::rename(&temporary, &self.path).map_err(|error| error.to_string()));
        if let Err(error) = written {
            eprintln!("[spike] could not persist store: {error}");
        }
    }

    /// Mutate one array entry that has `"id": id`, returning the new entry.
    pub fn update_entry(&self, key: &str, id: &str, update: impl FnOnce(&mut Value)) -> Option<Value> {
        let mut state = self.state.lock().unwrap();
        let entries = state.get_mut(key)?.as_array_mut()?;
        let entry = entries.iter_mut().find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))?;
        update(entry);
        Some(entry.clone())
    }

    pub fn remove_entry(&self, key: &str, id: &str) {
        if let Some(entries) = self.state.lock().unwrap().get_mut(key).and_then(Value::as_array_mut) {
            entries.retain(|entry| entry.get("id").and_then(Value::as_str) != Some(id));
        }
    }

    pub fn push_entry(&self, key: &str, value: Value) {
        let mut state = self.state.lock().unwrap();
        let Some(object) = state.as_object_mut() else { return };
        let entries = object.entry(key.to_string()).or_insert_with(|| json!([]));
        if let Some(entries) = entries.as_array_mut() {
            entries.insert(0, value);
        }
    }
}
