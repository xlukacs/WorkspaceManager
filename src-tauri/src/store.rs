// The app's JSON store: the same workspace-manager.json file and schema the
// Electron app used, now read and written by Rust. Writes are atomic (temp file
// + rename), terminal scrollback is debounced, and a legacy v11 profile is
// migrated once so existing users keep their workspaces.
use serde_json::{json, Map, Value};
use std::collections::HashSet;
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
const METADATA_PERSIST_WAIT_MS: u64 = 200;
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
        object.entry("lastActivityAt".to_string()).or_insert(Value::Null);
        object.entry("lastActivityRelative".to_string()).or_insert(Value::Null);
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
    use crate::buffer::sanitize_terminal_buffer;
    if let Some(object) = terminal.as_object_mut() {
        object.entry("projectId".to_string()).or_insert(Value::Null);
        object.entry("pinned".to_string()).or_insert(json!(false));
        object.entry("workspacePaused".to_string()).or_insert(json!(false));
        object.entry("pythonEnvironment".to_string()).or_insert(Value::Null);
        object.entry("worktreePath".to_string()).or_insert(Value::Null);
        object.entry("buffer".to_string()).or_insert(json!(""));
    }
    if let Some(buffer) = terminal.get("buffer").and_then(Value::as_str).map(str::to_string) {
        terminal["buffer"] = json!(sanitize_terminal_buffer(buffer));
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
    if !state.is_object() {
        return Err("the store is not a JSON object".to_string());
    }
    let version = state.get("version").and_then(Value::as_u64).unwrap_or(0);
    if version > STORE_VERSION {
        return Err(format!("Unsupported workspace store version: {version}"));
    }
    if version < 12 {
        if let Some(object) = state.as_object_mut() {
            rename_key(object, "collections", "groups");
            rename_key(object, "projects", "workspaces");
        }
        let mut groups = state.get("groups").and_then(Value::as_array).cloned().unwrap_or_default();
        groups.sort_by_key(|group| group.get("order").and_then(Value::as_i64).unwrap_or(0));
        let groups: Vec<Value> = groups.into_iter().map(|mut group| {
            group["color"] = Value::Null;
            group
        }).collect();
        let workspaces = state.get("workspaces").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut notes: Vec<String> = Vec::new();
        let migrated: Vec<Value> = workspaces.into_iter().map(|workspace| {
            let member_ids: Vec<String> = workspace.get("groupIds").or_else(|| workspace.get("collectionIds")).and_then(Value::as_array).map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
            let memberships: Vec<&Value> = groups.iter().filter(|group| group.get("id").and_then(Value::as_str).map(|id| member_ids.iter().any(|member| member == id)).unwrap_or(false)).collect();
            let kept = memberships.first().copied();
            let name = workspace.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
            if let Some(kept) = kept {
                for dropped in memberships.iter().skip(1) {
                    notes.push(format!(
                        "{name} was also in '{}'; kept '{}'",
                        dropped.get("name").and_then(Value::as_str).unwrap_or_default(),
                        kept.get("name").and_then(Value::as_str).unwrap_or_default()
                    ));
                }
            }
            workspace_from_legacy(workspace, kept.and_then(|group| group.get("id")).cloned())
        }).collect();
        state["groups"] = json!(groups);
        state["workspaces"] = json!(migrated);
        state["migrationNotes"] = json!(notes);
        state["ui"] = default_ui();
        let mut terminals = state.get("terminals").and_then(Value::as_array).cloned().unwrap_or_default();
    terminals.truncate(MAX_TERMINALS);
        state["terminals"] = json!(terminals.into_iter().map(|mut terminal| {
            if let Some(object) = terminal.as_object_mut() {
                rename_key(object, "projectId", "workspaceId");
            }
            terminal
        }).collect::<Vec<_>>());
    }
    let objects = |key: &str| -> Vec<Value> {
        state.get(key).and_then(Value::as_array).cloned().unwrap_or_default().into_iter().filter(Value::is_object).collect()
    };
    let groups = objects("groups");
    let workspaces = objects("workspaces");
    let mut terminals = objects("terminals");
    terminals.truncate(MAX_TERMINALS);
    // The Electron store always handed out workspaces sorted by order/name.
    let mut workspaces: Vec<Value> = workspaces.into_iter().map(normalize_workspace).collect();
    workspaces.sort_by(|left, right| {
        let order = |workspace: &Value| workspace.get("order").and_then(Value::as_i64).unwrap_or(0);
        let name = |workspace: &Value| workspace.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
        order(left).cmp(&order(right)).then_with(|| name(left).cmp(&name(right)))
    });
    Ok(json!({
        "version": STORE_VERSION,
        "groups": groups.into_iter().map(normalize_group).collect::<Vec<_>>(),
        "workspaces": workspaces,
        "terminals": terminals.into_iter().map(normalize_terminal).collect::<Vec<_>>(),
        "migrationNotes": state.get("migrationNotes").cloned().unwrap_or(json!([])),
        "ui": normalize_ui(state.get("ui")),
        "settings": normalize_settings(state.get("settings"))
    }))
}

fn relative_environment_path(root_path: &str, target_path: &str) -> Value {
    let root = root_path.replace('\\', "/");
    let root = root.trim_end_matches('/');
    let target = target_path.replace('\\', "/");
    // Compare char by char, tracking the target's own byte offsets: lowering a
    // character can change its byte length (ẞ -> ß).
    let prefix = format!("{root}/");
    let mut offset = 0;
    let mut matched = true;
    for prefix_char in prefix.chars() {
        let Some(target_char) = target.get(offset..).and_then(|rest| rest.chars().next()) else {
            matched = false;
            break;
        };
        if !target_char.to_lowercase().eq(prefix_char.to_lowercase()) {
            matched = false;
            break;
        }
        offset += target_char.len_utf8();
    }
    if matched {
        return json!(&target[offset..]);
    }
    // An environment outside the workspace cannot be reused in other checkouts.
    Value::Null
}

/// workspaceFromLegacy + normalizeLegacyWorkspaceRecord: the v11 workspace
/// becomes a v14 record with a root project and one project per package.
fn workspace_from_legacy(mut workspace: Value, group_id: Option<Value>) -> Value {
    if let Some(object) = workspace.as_object_mut() {
        object.entry("nameOverride".to_string()).or_insert(Value::Null);
        object.entry("order".to_string()).or_insert(json!(0));
        object.entry("docker".to_string()).or_insert(Value::Null);
        object.entry("pythonEnvironment".to_string()).or_insert(Value::Null);
        object.entry("commandChains".to_string()).or_insert(json!({}));
        object.entry("runActions".to_string()).or_insert(json!([]));
        object.entry("defaultRunActionId".to_string()).or_insert(Value::Null);
        object.entry("gitWorktreesRoot".to_string()).or_insert(Value::Null);
        if !object.contains_key("pinnedEndpoints") {
            let ports = object.get("pinnedPorts").and_then(Value::as_array).cloned().unwrap_or_default();
            let mut seen = std::collections::HashSet::new();
            let endpoints: Vec<Value> = ports
                .into_iter()
                .filter_map(|port| port.as_u64())
                .filter(|port| *port > 0 && *port <= 65_535)
                .filter(|port| seen.insert(*port))
                .map(|port| json!({ "url": format!("http://localhost:{port}"), "label": format!("localhost:{port}") }))
                .collect();
            object.insert("pinnedEndpoints".to_string(), json!(endpoints));
        }
        let worktrees = object.get("gitWorktrees").and_then(Value::as_array).cloned().unwrap_or_default();
        object.insert("gitWorktrees".to_string(), json!(worktrees.into_iter().map(normalize_worktree).collect::<Vec<_>>()));
        object.remove("pinnedPorts");
    }

    let root_path = workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default().to_string();
    let name = workspace.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
    let package_manager = workspace.get("packageManager").and_then(Value::as_str).unwrap_or("unknown").to_string();
    let scripts = workspace.get("rootScripts").cloned().unwrap_or(json!({}));
    let packages = workspace.get("workspacePackages").and_then(Value::as_array).cloned().unwrap_or_default();
    let docker = workspace.get("docker").cloned().unwrap_or(Value::Null);
    let python = workspace.get("pythonEnvironment").cloned().unwrap_or(Value::Null);
    let node = package_manager != "unknown" || scripts.as_object().map(|object| !object.is_empty()).unwrap_or(false) || !packages.is_empty();
    let effective_manager = if package_manager == "unknown" { "npm" } else { package_manager.as_str() };
    let mut capabilities: Vec<&str> = Vec::new();
    if node { capabilities.push("node"); }
    if !python.is_null() { capabilities.push("python"); }
    if !docker.is_null() { capabilities.push("docker"); }
    let python_project = if python.is_null() {
        Value::Null
    } else {
        json!({ "venvRelativePath": relative_environment_path(&root_path, python.get("rootPath").and_then(Value::as_str).unwrap_or_default()), "installSource": Value::Null })
    };
    let mut projects = vec![json!({
        "id": "root",
        "name": name,
        "relativePath": "",
        "source": "root",
        "capabilities": capabilities,
        "packageManager": if node { json!(effective_manager) } else { Value::Null },
        "scripts": scripts,
        "docker": docker,
        "python": python_project
    })];
    for package in packages {
        let relative = package.get("relativePath").and_then(Value::as_str).unwrap_or_default().replace('\\', "/");
        projects.push(json!({
            "id": package.get("id").cloned().unwrap_or(Value::Null),
            "name": package.get("name").cloned().unwrap_or(Value::Null),
            "relativePath": if relative == "." { String::new() } else { relative },
            "source": "declared",
            "capabilities": ["node"],
            "packageManager": effective_manager,
            "scripts": package.get("scripts").cloned().unwrap_or(json!({})),
            "docker": Value::Null,
            "python": Value::Null
        }));
    }

    if let Some(object) = workspace.as_object_mut() {
        for key in ["groupIds", "collectionIds", "packageManager", "isMonorepo", "rootScripts", "workspacePackages", "docker", "pythonEnvironment"] {
            object.remove(key);
        }
        object.insert("groupId".to_string(), group_id.unwrap_or(Value::Null));
        object.insert("openTarget".to_string(), Value::Null);
        object.insert("projects".to_string(), json!(projects));
    }
    workspace
}

fn normalize_state(raw: Value) -> Value {
    decode_state(raw).unwrap_or_else(|error| {
        eprintln!("[store] {error}; starting empty");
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
    /// Serializes file writes so an older snapshot cannot land after a newer one.
    save_lock: Arc<Mutex<()>>,
    /// Runs in progress, from before their pty exists until their last step ended.
    active_runs: Arc<Mutex<HashSet<String>>>,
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
                        if !parsed.is_object() {
                            eprintln!("[store] Invalid store {}: not a JSON object; starting empty", path.display());
                            backup_corrupt(&path);
                            return Ok(Store {
                                path: Arc::new(path),
                                state: Arc::new(Mutex::new(default_state())),
                                generation: Arc::new(AtomicU64::new(0)),
                                timer_running: Arc::new(AtomicBool::new(false)),
                                save_lock: Arc::new(Mutex::new(())),
                                active_runs: Arc::default(),
                            });
                        }
                        let version = parsed.get("version").and_then(Value::as_u64).unwrap_or(0);
                        if version < 12 && version > 0 {
                            backup_before_migration(&path);
                        }
                        if version > STORE_VERSION {
                            // Never let a newer app's store be overwritten silently.
                            let backup = path.with_file_name("workspace-manager.unsupported.json");
                            if !backup.exists() {
                                let _ = fs::copy(&path, backup);
                            }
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
            save_lock: Arc::new(Mutex::new(())),
            active_runs: Arc::default(),
        })
    }

    /// A store that serves defaults when the file is unreadable.
    pub fn empty() -> Self {
        Store {
            path: Arc::new(resolve_store_path().unwrap_or_else(|_| PathBuf::from(APP_STORE_FILE))),
            state: Arc::new(Mutex::new(default_state())),
            generation: Arc::new(AtomicU64::new(0)),
            timer_running: Arc::new(AtomicBool::new(false)),
            save_lock: Arc::new(Mutex::new(())),
            active_runs: Arc::default(),
        }
    }

    pub fn path(&self) -> PathBuf {
        (*self.path).clone()
    }

    pub fn get(&self, key: &str) -> Value {
        self.state.lock().unwrap().get(key).cloned().unwrap_or(Value::Null)
    }

    pub fn array(&self, key: &str) -> Vec<Value> {
        self.read(key, <[Value]>::to_vec)
    }

    /// Look at a list in place. `view` runs under the store lock, so it must be
    /// quick and must not call the store again.
    pub fn read<T>(&self, key: &str, view: impl FnOnce(&[Value]) -> T) -> T {
        let state = self.state.lock().unwrap();
        view(state.get(key).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default())
    }

    /// One array entry by id, without copying its neighbours.
    pub fn entry(&self, key: &str, id: &str) -> Option<Value> {
        self.read(key, |entries| entries.iter().find(|entry| entry.get("id").and_then(Value::as_str) == Some(id)).cloned())
    }

    /// Console sessions without their scrollback, which is up to 160 KB each.
    pub fn sessions(&self, include: impl Fn(&Value) -> bool) -> Vec<Value> {
        self.read("terminals", |sessions| sessions.iter().filter(|session| include(session)).map(without_buffer).collect())
    }

    /// Settings with the preferred shell checked against what this machine has.
    pub fn get_settings(&self) -> Value {
        let mut settings = normalize_settings(Some(&self.get("settings")));
        if !cfg!(target_os = "windows") && settings.get("preferredShell").and_then(Value::as_str) == Some("powershell") {
            let has_pwsh = std::env::var_os("PATH").map(|path| std::env::split_paths(&path).any(|entry| entry.join("pwsh").exists())).unwrap_or(false);
            if !has_pwsh {
                settings["preferredShell"] = json!("bash");
            }
        }
        settings
    }

    pub fn update_settings(&self, patch: &Value) -> Result<Value, String> {
        let mut merged = self.get_settings();
        if let (Some(merged), Some(patch)) = (merged.as_object_mut(), patch.as_object()) {
            for (key, value) in patch {
                merged.insert(key.clone(), value.clone());
            }
        }
        if let Some(certificate) = patch.get("nodeCaCertificate").and_then(Value::as_str).filter(|value| !value.trim().is_empty()) {
            let path = Path::new(certificate);
            if !path.exists() || !path.is_file() {
                return Err("Choose an existing CA certificate file.".to_string());
            }
        }
        let normalized = normalize_settings(Some(&merged));
        self.set("settings", normalized);
        Ok(self.get_settings())
    }

    /// UiState restored against the current groups and workspaces, like
    /// normalizeUiState in src/shared/navigation.ts.
    pub fn get_ui_state(&self) -> Value {
        self.normalize_ui_state(self.get("ui"))
    }

    fn normalize_ui_state(&self, ui: Value) -> Value {
        let group_ids: Vec<String> = self.read("groups", |groups| groups.iter().filter_map(|group| group.get("id").and_then(Value::as_str).map(str::to_string)).collect());
        // Runs on every navigation click: copy only the fields it needs.
        let workspaces: Vec<Value> = self.read("workspaces", |workspaces| workspaces.iter().map(|workspace| {
            let trees: Vec<Value> = workspace.get("gitWorktrees").and_then(Value::as_array).map(|trees| trees.iter()
                .map(|tree| json!({ "path": tree.get("path"), "isMain": tree.get("isMain"), "isMissing": tree.get("isMissing") })).collect()).unwrap_or_default();
            json!({ "id": workspace.get("id"), "groupId": workspace.get("groupId"), "rootPath": workspace.get("rootPath"), "gitWorktrees": trees })
        }).collect());
        let mut ui = normalize_ui(Some(&ui));
        let selected = ui.get("selectedWorkspaceId").and_then(Value::as_str)
            .filter(|id| workspaces.iter().any(|workspace| workspace.get("id").and_then(Value::as_str) == Some(id)))
            .map(str::to_string)
            .or_else(|| workspaces.first().and_then(|workspace| workspace.get("id")).and_then(Value::as_str).map(str::to_string));
        ui["selectedWorkspaceId"] = selected.clone().map(Value::String).unwrap_or(Value::Null);
        let selected_group = selected.as_ref().and_then(|id| workspaces.iter().find(|workspace| workspace.get("id").and_then(Value::as_str) == Some(id))).and_then(|workspace| workspace.get("groupId")).cloned().unwrap_or(Value::Null);
        let current_group = ui.get("selectedGroupId").cloned().unwrap_or(json!("all"));
        if current_group != json!("all") && !current_group.as_str().map(|id| group_ids.contains(&id.to_string())).unwrap_or(false) {
            ui["selectedGroupId"] = if selected_group.is_null() { json!("all") } else { selected_group };
        }
        let mut worktrees = serde_json::Map::new();
        for workspace in &workspaces {
            let id = workspace.get("id").and_then(Value::as_str).unwrap_or_default();
            let root = workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default();
            let trees = workspace.get("gitWorktrees").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
            let flag = |tree: &Value, key: &str| tree.get(key).and_then(Value::as_bool).unwrap_or(false);
            let path_of = |tree: &Value| tree.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
            // Asks the disk about one candidate at a time instead of every checkout.
            let on_disk = |tree: &&Value| !flag(tree, "isMissing") && Path::new(&path_of(tree)).exists();
            let available = |path: &String| path == root || trees.iter().find(|tree| path_of(tree) == *path).is_some_and(|tree| on_disk(&tree));
            let saved = ui.get("selectedWorktreeByWorkspace").and_then(|map| map.get(id)).and_then(Value::as_str).map(str::to_string);
            let main = trees.iter().find(|tree| flag(tree, "isMain")).map(path_of);
            let chosen = saved.filter(available)
                .or_else(|| main.filter(available))
                .or_else(|| trees.iter().find(on_disk).map(path_of))
                .unwrap_or_else(|| root.to_string());
            worktrees.insert(id.to_string(), Value::String(chosen));
        }
        ui["selectedWorktreeByWorkspace"] = Value::Object(worktrees);
        let mut seen = std::collections::HashSet::new();
        let collapsed: Vec<Value> = ui.get("collapsedGroupIds").and_then(Value::as_array).cloned().unwrap_or_default()
            .into_iter()
            .filter(|id| id.as_str() == Some("__ungrouped__") || id.as_str().map(|id| group_ids.contains(&id.to_string())).unwrap_or(false))
            .filter(|id| seen.insert(id.to_string()))
            .collect();
        ui["collapsedGroupIds"] = json!(collapsed);
        ui
    }

    pub fn set_ui_state(&self, ui: &Value) {
        self.set("ui", self.normalize_ui_state(ui.clone()));
    }

    pub fn set(&self, key: &str, value: Value) {
        if let Some(object) = self.state.lock().unwrap().as_object_mut() {
            object.insert(key.to_string(), value);
        }
        self.save_after(key);
    }

    /// Persist soon: navigation, group and workspace edits are cheap to
    /// repeat, so the click returns before the file is rewritten.
    fn save_after(&self, key: &str) {
        let delay = if key == "terminals" { TERMINAL_PERSIST_WAIT_MS } else { METADATA_PERSIST_WAIT_MS };
        self.schedule_save(delay);
    }

    /// Atomic write: a temp file next to the store, then rename over it.
    pub fn save(&self) {
        let _guard = self.save_lock.lock().unwrap();
        // Serialize in place: a copy first would double the scrollback in memory.
        let raw = serde_json::to_vec_pretty(&*self.state.lock().unwrap()).map_err(|error| error.to_string());
        if let Err(error) = raw.and_then(|raw| write_state(&self.path, &raw)) {
            eprintln!("[store] could not persist {}: {error}", self.path.display());
        }
    }

    /// Debounced write: many rapid edits become one file write.
    fn schedule_save(&self, delay_ms: u64) {
        let generation = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        if self.timer_running.swap(true, Ordering::SeqCst) {
            return;
        }
        let store = self.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(delay_ms));
            store.timer_running.store(false, Ordering::SeqCst);
            if store.generation.load(Ordering::SeqCst) == generation {
                store.save();
            } else {
                // More changes arrived while sleeping; wait for a quiet period.
                store.schedule_save(delay_ms);
            }
        });
    }

    pub fn begin_run(&self, token: &str) {
        self.active_runs.lock().unwrap().insert(token.to_string());
    }

    pub fn end_run(&self, token: &str) {
        self.active_runs.lock().unwrap().remove(token);
    }

    /// Mark consoles stopped whose run did not survive, e.g. after a restart of
    /// the app. The UI also reloads while consoles run: those keep their status.
    pub fn stop_orphaned_sessions(&self) {
        let is_orphan = |entry: &Value| {
            entry.get("status").and_then(Value::as_str) == Some("running")
                && !entry.get("runToken").and_then(Value::as_str).is_some_and(|token| self.active_runs.lock().unwrap().contains(token))
        };
        for session in self.sessions(is_orphan) {
            let id = session.get("id").and_then(Value::as_str).unwrap_or_default();
            // Checked again: the console may have ended or restarted since.
            self.update_session(id, |entry| {
                if is_orphan(entry) {
                    entry["status"] = json!("stopped");
                }
            });
        }
    }

    /// Append console output in place, without cloning the whole buffer. Returns
    /// the position in the console's whole output, in UTF-16 units like the UI's
    /// strings, so the UI can line chunks up with a copy of the buffer.
    pub fn append_output(&self, id: &str, chunk: &str) -> Option<u64> {
        let updated_at = crate::ipc::now_ms() as u64;
        let mut state = self.state.lock().unwrap();
        let entry = state.get_mut("terminals").and_then(Value::as_array_mut).and_then(|entries| entries.iter_mut().find(|entry| entry.get("id").and_then(Value::as_str) == Some(id)))?;
        if !entry.get("buffer").is_some_and(Value::is_string) {
            entry["buffer"] = json!("");
        }
        let mut end = entry.get("outputEnd").and_then(Value::as_u64).unwrap_or(0);
        if let Some(Value::String(buffer)) = entry.get_mut("buffer") {
            if crate::buffer::append_terminal_buffer(buffer, chunk) {
                end += chunk.encode_utf16().count() as u64;
            }
        }
        entry["outputEnd"] = json!(end);
        entry["updatedAt"] = json!(updated_at);
        drop(state);
        self.schedule_save(TERMINAL_PERSIST_WAIT_MS);
        Some(end)
    }

    /// Save any pending terminal buffer before quitting.
    pub fn flush(&self) {
        self.save();
    }

    /// Mutate one array entry that has `"id": id`, returning the new entry.
    pub fn update_entry(&self, key: &str, id: &str, update: impl FnOnce(&mut Value)) -> Option<Value> {
        self.update_with(key, id, update, Value::clone)
    }

    /// Mutate one console session, returning it without its scrollback.
    pub fn update_session(&self, id: &str, update: impl FnOnce(&mut Value)) -> Option<Value> {
        self.update_with("terminals", id, update, without_buffer)
    }

    fn update_with(&self, key: &str, id: &str, update: impl FnOnce(&mut Value), copy: impl FnOnce(&Value) -> Value) -> Option<Value> {
        let updated = {
            let mut state = self.state.lock().unwrap();
            let entries = state.get_mut(key)?.as_array_mut()?;
            let entry = entries.iter_mut().find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))?;
            update(entry);
            copy(entry)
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

/// The renderer keeps the scrollback itself once it has it, so replies that only
/// report a status change leave the text out.
fn without_buffer(session: &Value) -> Value {
    let Some(fields) = session.as_object() else { return session.clone() };
    Value::Object(fields.iter().map(|(key, value)| (key.clone(), if key == "buffer" { json!("") } else { value.clone() })).collect())
}

fn write_state(path: &Path, raw: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let temporary = path.with_extension(format!("json.tmp-{}-{}", std::process::id(), temporary_counter()));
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

fn temporary_counter() -> u64 {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed)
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
    let temporary = path.with_extension(format!("json.tmp-{}-{}", std::process::id(), temporary_counter()));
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
        store.flush();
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
        assert_eq!(store.get("migrationNotes"), json!(["demo was also in 'Backend'; kept 'Active'"]));
        let workspaces = store.array("workspaces");
        let demo = &workspaces[0];
        assert_eq!(demo["groupId"], json!("active"));
        assert_eq!(demo["openTarget"], Value::Null);
        assert_eq!(demo["pinnedEndpoints"], json!([{ "url": "http://localhost:3000", "label": "App" }]));
        let ids: Vec<&str> = demo["projects"].as_array().unwrap().iter().map(|project| project["id"].as_str().unwrap_or_default()).collect();
        assert_eq!(ids, vec!["root", "pkg-web"]);
        assert_eq!(demo["projects"][0]["capabilities"], json!(["node", "python", "docker"]));
        assert_eq!(demo["projects"][1]["source"], json!("declared"));
        for workspace in workspaces {
            assert!(workspace.get("projects").map(Value::is_array).unwrap_or(false));
            assert!(workspace.get("quickLinks").map(Value::is_array).unwrap_or(false));
        }
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_non_object_store_starts_empty_with_a_backup() {
        let (store, path) = temp_store(Some("[]"));
        assert!(path.with_file_name("workspace-manager.corrupt.json").exists());
        assert_eq!(store.get("version"), json!(STORE_VERSION));
        assert_eq!(store.array("workspaces"), Vec::<Value>::new());
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn environment_paths_handle_unicode_case_folding() {
        // Lowercasing ẞ -> ß changes the byte length; slicing must stay safe.
        assert_eq!(relative_environment_path("/tmp/ẞ", "/tmp/ß/.venv"), json!(".venv"));
        assert_eq!(relative_environment_path("/repo", "/repo/.venv"), json!(".venv"));
        assert_eq!(relative_environment_path("/repo", "/elsewhere/.venv"), Value::Null);
        assert_eq!(relative_environment_path("/repo", "/repo"), Value::Null);
    }

    #[test]
    fn a_corrupt_file_is_backed_up_instead_of_overwritten() {
        let (store, path) = temp_store(Some("{not json"));
        assert!(path.with_file_name("workspace-manager.corrupt.json").exists());
        store.set("groups", json!([]));
        store.flush();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["version"], json!(STORE_VERSION));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn ui_selection_falls_back_to_existing_records() {
        let (store, path) = temp_store(None);
        store.set("groups", json!([{ "id": "g1", "name": "G", "order": 0 }]));
        store.set("workspaces", json!([{ "id": "w1", "groupId": "g1", "rootPath": "/tmp", "gitWorktrees": [] }]));
        store.set("ui", json!({
            "selectedWorkspaceId": "gone",
            "selectedGroupId": "gone",
            "collapsedGroupIds": ["g1", "gone", "g1"],
            "selectedWorktreeByWorkspace": { "gone": "/x" }
        }));
        let ui = store.get_ui_state();
        assert_eq!(ui["selectedWorkspaceId"], json!("w1"));
        assert_eq!(ui["selectedGroupId"], json!("g1"));
        assert_eq!(ui["collapsedGroupIds"], json!(["g1"]));
        assert_eq!(ui["selectedWorktreeByWorkspace"]["w1"], json!("/tmp"));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn settings_reject_a_missing_ca_certificate() {
        let (store, path) = temp_store(None);
        assert!(store.update_settings(&json!({ "nodeCaCertificate": "/does/not/exist.pem" })).is_err());
        let certificate = path.parent().unwrap().join("ca.pem");
        fs::write(&certificate, "certificate").unwrap();
        let updated = store.update_settings(&json!({ "nodeCaCertificate": certificate.to_string_lossy() })).unwrap();
        assert_eq!(updated["nodeCaCertificate"], json!(certificate.to_string_lossy()));
        assert_eq!(store.get_settings()["nodeCaCertificate"], json!(certificate.to_string_lossy()));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    /// Timings against a real store: WSM_BENCH_STORE=<copy of the app store> cargo test -- --ignored --nocapture
    #[test]
    #[ignore]
    fn bench_switch_channels() {
        let Ok(path) = std::env::var("WSM_BENCH_STORE") else { return };
        let path = PathBuf::from(path);
        let timing = |label: &str, mut action: Box<dyn FnMut()>| {
            let start = std::time::Instant::now();
            for _ in 0..10 {
                action();
            }
            println!("{label}: {:.2} ms/op", start.elapsed().as_secs_f64() * 100.0);
        };
        let store = Store::load_from(path.clone()).unwrap();
        let ui = store.get("ui");
        let workspaces = store.array("workspaces");
        timing("save", Box::new(|| store.save()));
        timing("ui.set (normalize + save)", Box::new(|| store.set_ui_state(&ui)));
        timing("ui.get (normalize)", Box::new(|| { store.get_ui_state(); }));
        timing("commands.list", Box::new({
            let workspace = workspaces[0].clone();
            move || { crate::commands::list_commands(&workspace); }
        }));
        // A dev server's line landing in the console with the most scrollback.
        let fullest = store
            .array("terminals")
            .iter()
            .max_by_key(|entry| entry["buffer"].as_str().map_or(0, str::len))
            .and_then(|entry| entry["id"].as_str().map(str::to_string));
        if let Some(id) = fullest {
            let line = "[vite] hmr update /src/App.tsx, /src/components/Panel.tsx (x12)\r\n";
            let store = store.clone();
            timing("append_output", Box::new(move || { store.append_output(&id, line); }));
        }
        timing("commands.list (all)", Box::new(move || {
            for workspace in &workspaces {
                crate::commands::list_commands(workspace);
            }
        }));
    }

    #[test]
    fn concurrent_writes_leave_a_valid_file() {
        let (store, path) = temp_store(None);
        let handles: Vec<_> = (0..8)
            .map(|worker| {
                let store = store.clone();
                std::thread::spawn(move || {
                    for entry in 0..25 {
                        store.set("groups", json!([{ "id": format!("g{worker}-{entry}") }]));
                    }
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        store.flush();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert!(saved["groups"].is_array());
        assert_eq!(saved["version"], json!(STORE_VERSION));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn output_reports_its_position_in_utf16_units() {
        let (store, _path) = temp_store(None);
        store.set("terminals", json!([{ "id": "t1", "buffer": "" }]));
        assert_eq!(store.append_output("t1", "é😀"), Some(3));
        assert_eq!(store.append_output("t1", ".xterm-dom-renderer-owner-1"), Some(3));
        assert_eq!(store.append_output("t1", "ab"), Some(5));
        let saved = store.entry("terminals", "t1").unwrap();
        assert_eq!((&saved["buffer"], &saved["outputEnd"]), (&json!("é😀ab"), &json!(5)));
        assert_eq!(store.append_output("gone", "x"), None);
    }

    #[test]
    fn only_consoles_without_a_run_are_stopped() {
        let (store, _path) = temp_store(None);
        store.set("terminals", json!([
            { "id": "live", "status": "running", "runToken": "run-1" },
            { "id": "lost", "status": "running", "runToken": "run-0" },
            { "id": "done", "status": "exited", "runToken": "run-2" }
        ]));
        store.begin_run("run-1");
        store.stop_orphaned_sessions();
        let status = |id: &str| store.entry("terminals", id).unwrap()["status"].clone();
        assert_eq!([status("live"), status("lost"), status("done")], [json!("running"), json!("stopped"), json!("exited")]);
        store.end_run("run-1");
        store.stop_orphaned_sessions();
        assert_eq!(status("live"), json!("stopped"));
    }

    #[test]
    fn terminal_writes_are_debounced_but_eventually_land() {
        let (store, path) = temp_store(None);
        store.set("terminals", json!([{ "id": "t1", "buffer": "hello" }]));
        // Debounced: not necessarily on disk yet.
        std::thread::sleep(Duration::from_millis(50));
        assert!(!path.exists() || fs::read_to_string(&path).unwrap().is_empty() || !fs::read_to_string(&path).unwrap().contains("hello"));
        store.flush();
        let saved: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["terminals"][0]["buffer"], json!("hello"));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
}
