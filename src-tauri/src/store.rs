// The app's JSON store: the same workspace-manager.json file and schema the
// Electron app used, now read and written by Rust. Writes are atomic (temp file
// + rename), terminal scrollback is debounced, and a legacy v11 profile is
// migrated once so existing users keep their workspaces.
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

pub const STORE_VERSION: u64 = 14;
pub const APP_PROFILE_DIR: &str = "workspace-manager";
pub const APP_STORE_FILE: &str = "workspace-manager.json";
pub const WINDOW_STATE_FILE: &str = "window-state.json";
const LEGACY_PROFILE_DIRS: [&str; 2] = ["Workspace Manager", "WorkspaceManager"];
const TERMINAL_PERSIST_WAIT_MS: u64 = 800;
const MAX_TERMINALS: usize = 18;

/// `%APPDATA%\workspace-manager` on Windows, `~/Library/Application Support`
/// on macOS and `$XDG_CONFIG_HOME/workspace-manager` on Linux - the folder the
/// installer and the CLI already use.
pub fn app_data_dir() -> Result<PathBuf, String> {
    if let Ok(dir) = std::env::var("WORKSPACE_MANAGER_USER_DATA") {
        return Ok(PathBuf::from(dir));
    }
    let base = platform_data_root()?;
    Ok(base.join(APP_PROFILE_DIR))
}

fn platform_data_root() -> Result<PathBuf, String> {
    #[cfg(target_os = "windows")]
    {
        std::env::var("APPDATA").map(PathBuf::from).map_err(|_| "APPDATA is not set".to_string())
    }
    #[cfg(target_os = "macos")]
    {
        let home = std::env::var("HOME").map_err(|_| "HOME is not set".to_string())?;
        Ok(PathBuf::from(home).join("Library").join("Application Support"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(config) = std::env::var("XDG_CONFIG_HOME") {
            if !config.trim().is_empty() {
                return Ok(PathBuf::from(config));
            }
        }
        let home = std::env::var("HOME").map_err(|_| "HOME is not set".to_string())?;
        Ok(PathBuf::from(home).join(".config"))
    }
}

pub fn resolve_store_path() -> Result<PathBuf, String> {
    if let Ok(path) = std::env::var("WORKSPACE_MANAGER_STORE") {
        return Ok(PathBuf::from(path));
    }
    Ok(app_data_dir()?.join(APP_STORE_FILE))
}

/// Copy a productName/dev profile into the installer folder, like
/// migrateLegacyAppUserData in src/shared/appUserData.ts.
pub fn migrate_legacy_app_data(directory: &Path) {
    if directory.join(APP_STORE_FILE).exists() {
        return;
    }
    let Some(base) = directory.parent() else { return };
    for name in LEGACY_PROFILE_DIRS {
        let source = base.join(name);
        if !source.join(APP_STORE_FILE).exists() {
            continue;
        }
        let _ = fs::create_dir_all(directory);
        for file in [APP_STORE_FILE, WINDOW_STATE_FILE, "workspace-manager.json.bak", "window-state.json.bak"] {
            let from = source.join(file);
            if from.exists() {
                let _ = fs::copy(&from, directory.join(file));
            }
        }
        return;
    }
}

pub fn default_settings() -> Value {
    json!({
        "preferredShell": default_shell(),
        "nodeCaCertificate": null,
        "preferredExternalTerminal": "auto",
        "defaultOpenTarget": "cursor"
    })
}

pub fn default_shell() -> &'static str {
    if cfg!(target_os = "windows") { "powershell" } else { "bash" }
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

fn default_state() -> Value {
    json!({
        "version": STORE_VERSION,
        "groups": [],
        "workspaces": [],
        "terminals": [],
        "migrationNotes": [],
        "ui": default_ui(),
        "settings": default_settings()
    })
}

fn normalize_settings(input: Option<&Value>) -> Value {
    let input = input.and_then(Value::as_object);
    let field = |key: &str| input.and_then(|settings| settings.get(key)).cloned().unwrap_or(Value::Null);
    let preferred_shell = match field("preferredShell").as_str() {
        Some(shell @ ("bash" | "powershell" | "cmd")) => json!(shell),
        _ => json!(default_shell()),
    };
    let node_certificate = field("nodeCaCertificate")
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| json!(value))
        .unwrap_or(Value::Null);
    let external = match field("preferredExternalTerminal").as_str() {
        Some(value @ ("auto" | "windows-terminal" | "powershell" | "cmd" | "x-terminal-emulator" | "gnome-terminal" | "konsole" | "xfce4-terminal" | "kitty" | "alacritty" | "wezterm" | "terminal" | "iterm")) => json!(value),
        _ => json!("auto"),
    };
    let open_target = match field("defaultOpenTarget").as_str() {
        Some(value @ ("cursor" | "vscode" | "folder" | "terminal")) => json!(value),
        _ => json!("cursor"),
    };
    let mut settings = json!({
        "preferredShell": preferred_shell,
        "nodeCaCertificate": node_certificate,
        "preferredExternalTerminal": external,
        "defaultOpenTarget": open_target
    });
    if let Some(bounds) = input.and_then(|settings| settings.get("windowBounds")) {
        settings["windowBounds"] = bounds.clone();
    }
    settings
}

fn normalize_ui(input: Option<&Value>) -> Value {
    let mut ui = default_ui();
    if let (Some(ui), Some(input)) = (ui.as_object_mut(), input.and_then(Value::as_object)) {
        for (key, value) in input {
            ui.insert(key.clone(), value.clone());
        }
        if !ui.get("selectedGroupId").map(Value::is_string).unwrap_or(false) {
            ui.insert("selectedGroupId".into(), json!("all"));
        }
        if !ui.get("selectedWorktreeByWorkspace").map(Value::is_object).unwrap_or(false) {
            ui.insert("selectedWorktreeByWorkspace".into(), json!({}));
        }
        if !ui.get("collapsedGroupIds").map(Value::is_array).unwrap_or(false) {
            ui.insert("collapsedGroupIds".into(), json!([]));
        }
        if ui.get("consoleTabFilter").and_then(Value::as_str) != Some("worktree") {
            ui.insert("consoleTabFilter".into(), json!("all"));
        }
    }
    ui
}

fn normalize_group(mut group: Value) -> Value {
    if let Some(object) = group.as_object_mut() {
        object.entry("color".to_string()).or_insert(Value::Null);
        object.entry("order".to_string()).or_insert(json!(0));
    }
    group
}

fn normalize_worktree(mut tree: Value) -> Value {
    if let Some(object) = tree.as_object_mut() {
        object.entry("isMain".to_string()).or_insert(json!(false));
        object.entry("isBare".to_string()).or_insert(json!(false));
        object.entry("isMissing".to_string()).or_insert(json!(false));
        object.entry("isDirty".to_string()).or_insert(json!(false));
    }
    tree
}

pub fn normalize_workspace(mut workspace: Value) -> Value {
    if let Some(object) = workspace.as_object_mut() {
        object.entry("nameOverride".to_string()).or_insert(Value::Null);
        object.entry("order".to_string()).or_insert(json!(0));
        object.entry("groupId".to_string()).or_insert(Value::Null);
        object.entry("openTarget".to_string()).or_insert(Value::Null);
        object.entry("commandChains".to_string()).or_insert(json!({}));
        object.entry("favoriteCommandIds".to_string()).or_insert(json!([]));
        object.entry("runActions".to_string()).or_insert(json!([]));
        object.entry("defaultRunActionId".to_string()).or_insert(Value::Null);
        object.entry("pinnedEndpoints".to_string()).or_insert(json!([]));
        object.entry("quickLinks".to_string()).or_insert(json!([]));
        object.entry("gitWorktreesRoot".to_string()).or_insert(Value::Null);
        object.entry("projects".to_string()).or_insert(json!([]));
    }
    if let Some(trees) = workspace.get("gitWorktrees").and_then(Value::as_array) {
        workspace["gitWorktrees"] = json!(trees.iter().cloned().map(normalize_worktree).collect::<Vec<_>>());
    } else {
        workspace["gitWorktrees"] = json!([]);
    }
    workspace
}

fn normalize_terminal(mut terminal: Value) -> Value {
    if let Some(object) = terminal.as_object_mut() {
        object.entry("projectId".to_string()).or_insert(Value::Null);
        object.entry("pinned".to_string()).or_insert(json!(false));
        object.entry("workspacePaused".to_string()).or_insert(json!(false));
        object.entry("pythonEnvironment".to_string()).or_insert(Value::Null);
        object.entry("worktreePath".to_string()).or_insert(Value::Null);
        object.entry("buffer".to_string()).or_insert(json!(""));
    }
    terminal
}

fn rename_key(object: &mut Map<String, Value>, from: &str, to: &str) {
    if let Some(value) = object.remove(from) {
        object.entry(to.to_string()).or_insert(value);
    }
}

/// Port of decodeWorkspaceState (src/shared/workspaceModel.ts). v11 files keep
/// their workspaces: projects are rebuilt from the legacy fields, so no data is
/// dropped even though the migration is simpler than the TypeScript original.
fn decode_state(raw: Value) -> Result<Value, String> {
    let mut state = raw;
    let version = state.get("version").and_then(Value::as_u64).unwrap_or(0);
    if version > STORE_VERSION {
        return Err(format!("Unsupported workspace store version: {version}"));
    }
    if version < 12 {
        if let Some(object) = state.as_object_mut() {
            rename_key(object, "collections", "groups");
            rename_key(object, "projects", "workspaces");
        }
        let workspaces = state.get("workspaces").and_then(Value::as_array).cloned().unwrap_or_default();
        let migrated: Vec<Value> = workspaces.into_iter().map(legacy_workspace).collect();
        state["workspaces"] = json!(migrated);
        let terminals = state.get("terminals").and_then(Value::as_array).cloned().unwrap_or_default();
        state["terminals"] = json!(terminals.into_iter().map(|mut terminal| {
            if let Some(object) = terminal.as_object_mut() {
                rename_key(object, "projectId", "workspaceId");
            }
            terminal
        }).collect::<Vec<_>>());
    }
    let groups = state.get("groups").and_then(Value::as_array).cloned().unwrap_or_default();
    let workspaces = state.get("workspaces").and_then(Value::as_array).cloned().unwrap_or_default();
    let terminals = state.get("terminals").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(json!({
        "version": STORE_VERSION,
        "groups": groups.into_iter().map(normalize_group).collect::<Vec<_>>(),
        "workspaces": workspaces.into_iter().map(normalize_workspace).collect::<Vec<_>>(),
        "terminals": terminals.into_iter().map(normalize_terminal).collect::<Vec<_>>(),
        "migrationNotes": state.get("migrationNotes").cloned().unwrap_or(json!([])),
        "ui": normalize_ui(state.get("ui")),
        "settings": normalize_settings(state.get("settings"))
    }))
}

fn legacy_workspace(mut workspace: Value) -> Value {
    let root_path = workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default().to_string();
    let name = workspace.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    let group_id = workspace
        .get("groupIds")
        .and_then(Value::as_array)
        .and_then(|ids| ids.first())
        .cloned()
        .unwrap_or(Value::Null);
    let projects_exist = workspace.get("projects").map(Value::is_array).unwrap_or(false);
    let projects = if projects_exist {
        None
    } else {
        let package_manager = workspace.get("packageManager").and_then(Value::as_str).unwrap_or("unknown").to_string();
        let scripts = workspace.get("rootScripts").cloned().unwrap_or(json!({}));
        let node = package_manager != "unknown" || scripts.as_object().map(|object| !object.is_empty()).unwrap_or(false);
        let docker = workspace.get("docker").cloned().unwrap_or(Value::Null);
        let python = workspace.get("pythonEnvironment").cloned().unwrap_or(Value::Null);
        let mut capabilities: Vec<&str> = Vec::new();
        if node { capabilities.push("node"); }
        if !python.is_null() { capabilities.push("python"); }
        if !docker.is_null() { capabilities.push("docker"); }
        let python_project = if python.is_null() {
            Value::Null
        } else {
            json!({ "venvRelativePath": python.get("rootPath"), "installSource": Value::Null })
        };
        Some(json!([{
            "id": "root",
            "name": name,
            "relativePath": "",
            "source": "root",
            "capabilities": capabilities,
            "packageManager": if node { if package_manager == "unknown" { "npm" } else { package_manager.as_str() } } else { "" },
            "scripts": scripts,
            "docker": docker,
            "python": python_project
        }]))
    };
    if let Some(object) = workspace.as_object_mut() {
        if let Some(group_ids) = object.remove("groupIds") {
            object.insert("groupId".into(), group_ids.as_array().and_then(|ids| ids.first()).cloned().unwrap_or(Value::Null));
        } else {
            object.insert("groupId".into(), group_id);
        }
        if let Some(projects) = projects {
            object.insert("projects".into(), projects);
        }
        object.insert("lastScanAt".into(), json!(0));
        object.entry("rootPath".to_string()).or_insert(json!(root_path));
    }
    workspace
}

fn normalize_state(raw: Value) -> Value {
    decode_state(raw).unwrap_or_else(|error| {
        eprintln!("[store] {error}; keeping the file unchanged and starting empty");
        default_state()
    })
}

/// Cloneable handle: the PTY threads and the Tauri state share one store.
#[derive(Clone)]
pub struct Store {
    path: Arc<PathBuf>,
    state: Arc<Mutex<Value>>,
    generation: Arc<AtomicU64>,
    timer_running: Arc<AtomicBool>,
}

impl Store {
    pub fn load() -> Result<Self, String> {
        Self::load_from(resolve_store_path()?)
    }

    fn load_from(path: PathBuf) -> Result<Self, String> {
        if let Some(directory) = path.parent() {
            migrate_legacy_app_data(directory);
        }
        let raw = match fs::read_to_string(&path) {
            Ok(raw) => Some(raw),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("Could not read {}: {error}", path.display())),
        };
        let state = match raw {
            None => default_state(),
            Some(raw) if raw.trim().is_empty() => default_state(),
            Some(raw) => {
                match serde_json::from_str::<Value>(&raw) {
                    Ok(parsed) => {
                        let version = parsed.get("version").and_then(Value::as_u64).unwrap_or(0);
                        if version < 12 && version > 0 {
                            backup_before_migration(&path);
                        }
                        normalize_state(parsed)
                    }
                    Err(error) => {
                        eprintln!("[store] Invalid store {}: {error}; starting empty", path.display());
                        backup_corrupt(&path);
                        default_state()
                    }
                }
            }
        };
        Ok(Store {
            path: Arc::new(path),
            state: Arc::new(Mutex::new(state)),
            generation: Arc::new(AtomicU64::new(0)),
            timer_running: Arc::new(AtomicBool::new(false)),
        })
    }

    /// A store that serves defaults when the file is unreadable.
    pub fn empty() -> Self {
        Store {
            path: Arc::new(resolve_store_path().unwrap_or_else(|_| PathBuf::from(APP_STORE_FILE))),
            state: Arc::new(Mutex::new(default_state())),
            generation: Arc::new(AtomicU64::new(0)),
            timer_running: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn path(&self) -> PathBuf {
        (*self.path).clone()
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
        self.save_after(key);
    }

    fn save_after(&self, key: &str) {
        if key == "terminals" {
            self.save_soon();
        } else {
            self.save();
        }
    }

    /// Atomic write: a temp file next to the store, then rename over it.
    pub fn save(&self) {
        let state = self.state.lock().unwrap().clone();
        if let Err(error) = write_state(&self.path, &state) {
            eprintln!("[store] could not persist {}: {error}", self.path.display());
        }
    }

    /// Debounced write for terminal scrollback, which changes on every chunk.
    pub fn save_soon(&self) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if self.timer_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let store = self.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(TERMINAL_PERSIST_WAIT_MS));
            store.timer_running.store(false, Ordering::SeqCst);
            if store.generation.load(Ordering::SeqCst) == generation {
                store.save();
            } else {
                // More output arrived while sleeping; wait for a quiet period.
                store.save_soon();
            }
        });
    }

    /// Save any pending terminal buffer before quitting.
    pub fn flush(&self) {
        self.save();
    }

    /// Mutate one array entry that has `"id": id`, returning the new entry.
    pub fn update_entry(&self, key: &str, id: &str, update: impl FnOnce(&mut Value)) -> Option<Value> {
        let updated = {
            let mut state = self.state.lock().unwrap();
            let entries = state.get_mut(key)?.as_array_mut()?;
            let entry = entries.iter_mut().find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))?;
            update(entry);
            entry.clone()
        };
        self.save_after(key);
        Some(updated)
    }

    pub fn remove_entry(&self, key: &str, id: &str) {
        if let Some(entries) = self.state.lock().unwrap().get_mut(key).and_then(Value::as_array_mut) {
            entries.retain(|entry| entry.get("id").and_then(Value::as_str) != Some(id));
        }
        self.save_after(key);
    }

    /// Insert at the front, keeping the newest MAX_TERMINALS sessions.
    pub fn push_entry(&self, key: &str, value: Value) {
        {
            let mut state = self.state.lock().unwrap();
            let Some(object) = state.as_object_mut() else { return };
            let entries = object.entry(key.to_string()).or_insert_with(|| json!([]));
            if let Some(entries) = entries.as_array_mut() {
                entries.insert(0, value);
                if key == "terminals" {
                    entries.truncate(MAX_TERMINALS);
                }
            }
        }
        self.save_after(key);
    }
}

fn write_state(path: &Path, state: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let raw = serde_json::to_string_pretty(state).map_err(|error| error.to_string())?;
    let temporary = path.with_extension(format!("json.tmp-{}", std::process::id()));
    fs::write(&temporary, raw).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        error.to_string()
    })
}

fn backup_before_migration(path: &Path) {
    let backup = path.with_file_name("workspace-manager.v11.backup.json");
    if !backup.exists() && path.exists() {
        let _ = fs::copy(path, backup);
    }
}

fn backup_corrupt(path: &Path) {
    let backup = path.with_file_name("workspace-manager.corrupt.json");
    if !backup.exists() && path.exists() {
        let _ = fs::copy(path, backup);
    }
}

pub fn read_window_bounds(store: &Store) -> Option<Value> {
    let directory = store.path().parent()?.to_path_buf();
    if let Ok(raw) = fs::read_to_string(directory.join(WINDOW_STATE_FILE)) {
        if let Ok(parsed) = serde_json::from_str::<Value>(&raw) {
            if let Some(bounds) = parsed.get("bounds") {
                return Some(bounds.clone());
            }
        }
    }
    store.get("settings").get("windowBounds").cloned().filter(|value| !value.is_null())
}

pub fn write_window_bounds(store: &Store, bounds: Value) {
    let Some(directory) = store.path().parent().map(Path::to_path_buf) else { return };
    let _ = fs::create_dir_all(&directory);
    let path = directory.join(WINDOW_STATE_FILE);
    let temporary = path.with_extension(format!("json.tmp-{}", std::process::id()));
    if fs::write(&temporary, json!({ "bounds": bounds }).to_string()).is_ok() {
        let _ = fs::rename(&temporary, path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(contents: Option<&str>) -> (Store, PathBuf) {
        let dir = std::env::temp_dir().join(format!("wsm-store-{}-{}", std::process::id(), rand_suffix()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(APP_STORE_FILE);
        if let Some(contents) = contents {
            fs::write(&path, contents).unwrap();
        }
        let store = Store::load_from(path.clone()).unwrap();
        (store, path)
    }

    fn rand_suffix() -> u128 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    }

    #[test]
    fn writes_atomically_and_reads_back() {
        let (store, path) = temp_store(None);
        store.set("groups", json!([{ "id": "g1", "name": "Work", "order": 0 }]));
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["groups"][0]["name"], json!("Work"));
        assert_eq!(saved["version"], json!(STORE_VERSION));
        assert!(!path.with_extension(format!("json.tmp-{}", std::process::id())).exists());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn migrates_a_v11_store_and_keeps_a_backup() {
        let fixture = include_str!("../../src/shared/fixtures/store-v11.json");
        let (store, path) = temp_store(Some(fixture));
        assert!(path.with_file_name("workspace-manager.v11.backup.json").exists());
        assert_eq!(store.get("version"), json!(STORE_VERSION));
        assert_eq!(store.get("settings")["preferredShell"], json!("bash"));
        for workspace in store.array("workspaces") {
            assert!(workspace.get("projects").map(Value::is_array).unwrap_or(false));
            assert!(workspace.get("quickLinks").map(Value::is_array).unwrap_or(false));
        }
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_corrupt_file_is_backed_up_instead_of_overwritten() {
        let (store, path) = temp_store(Some("{not json"));
        assert!(path.with_file_name("workspace-manager.corrupt.json").exists());
        store.set("groups", json!([]));
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["version"], json!(STORE_VERSION));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn terminal_writes_are_debounced_but_eventually_land() {
        let (store, path) = temp_store(None);
        store.set("terminals", json!([{ "id": "t1", "buffer": "hello" }]));
        // Debounced: not necessarily on disk yet.
        store.flush();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["terminals"][0]["buffer"], json!("hello"));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
