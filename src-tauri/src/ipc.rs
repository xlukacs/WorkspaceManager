// One `ipc` command mirrors Electron's ipcMain.handle channels 1:1, so the
// renderer-side adapter stays a thin mapping and ports channel by channel.
use crate::pty::PtyManager;
use crate::store::Store;
use serde::Serialize;
use serde_json::{json, Value};
use std::process::Command;
use std::sync::Arc;
use tauri::{AppHandle, Emitter};

#[derive(Clone)]
pub struct Backend {
    pub store: Arc<Store>,
    pub pty: PtyManager,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TerminalOutput {
    session_id: String,
    chunk: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TerminalExit {
    session_id: String,
    exit_code: i32,
}

fn platform() -> &'static str {
    match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        other => other,
    }
}

pub(crate) fn terminal_sessions(store: &Store) -> Vec<Value> {
    store.array("terminals")
}

fn workspace_sessions(store: &Store, workspace_id: &str) -> Vec<Value> {
    store
        .array("terminals")
        .into_iter()
        .filter(|session| session.get("workspaceId").and_then(Value::as_str) == Some(workspace_id))
        .collect()
}

pub(crate) fn group_workspace_ids(store: &Store, group_id: &str) -> Vec<String> {
    store
        .array("workspaces")
        .into_iter()
        .filter(|workspace| workspace.get("groupId").and_then(Value::as_str) == Some(group_id))
        .filter_map(|workspace| workspace.get("id").and_then(Value::as_str).map(str::to_string))
        .collect()
}

/// Stop a workspace's consoles and remember they were paused, not closed.
pub(crate) fn pause_workspace(backend: &Backend, workspace_id: &str) -> Vec<Value> {
    for session in workspace_sessions(&backend.store, workspace_id) {
        let id = session.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let _ = backend.pty.kill(&id);
        let _ = backend.store.update_entry("terminals", &id, |entry| {
            entry["workspacePaused"] = json!(true);
            entry["status"] = json!("stopped");
        });
    }
    workspace_sessions(&backend.store, workspace_id)
}

pub(crate) fn resume_workspace(app: &AppHandle, backend: &Backend, workspace_id: &str) -> Result<Value, String> {
    let mut sessions = Vec::new();
    let mut warnings = Vec::new();
    for session in workspace_sessions(&backend.store, workspace_id) {
        if !session.get("workspacePaused").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let id = session.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        match start_terminal(app, backend, &id) {
            Ok(restarted) => {
                let _ = backend.store.update_entry("terminals", &id, |entry| entry["workspacePaused"] = json!(false));
                sessions.push(restarted);
            }
            Err(error) => warnings.push(format!("{}: {error}", session.get("title").and_then(Value::as_str).unwrap_or(&id))),
        }
    }
    Ok(json!({ "sessions": sessions, "warnings": warnings }))
}

/// One cleanup at a time per workspace, like runningCleanups in ipc.ts.
fn running_cleanups() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static RUNNING: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
    RUNNING.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

struct CleanupGuard(String);

impl CleanupGuard {
    fn acquire(workspace_id: &str) -> Result<Self, String> {
        let mut running = running_cleanups().lock().unwrap();
        if !running.insert(workspace_id.to_string()) {
            return Err("A cleanup is already running for this workspace.".to_string());
        }
        Ok(CleanupGuard(workspace_id.to_string()))
    }
}

impl Drop for CleanupGuard {
    fn drop(&mut self) {
        running_cleanups().lock().unwrap().remove(&self.0);
    }
}

fn comparable_path(value: &str) -> String {
    let trimmed = value.trim_end_matches(['/', '\\']).replace('\\', "/");
    if cfg!(target_os = "windows") { trimmed.to_lowercase() } else { trimmed }
}

/// forgetRemovedWorktrees: when a checkout is deleted, drop its consoles and any
/// workspace rooted there (except the one that requested the cleanup).
pub(crate) fn forget_removed_worktrees(store: &Store, backend: &Backend, keep_workspace_id: &str, removed_paths: &[String]) {
    let removed: std::collections::HashSet<String> = removed_paths.iter().map(|path| comparable_path(path)).collect();
    if removed.is_empty() {
        return;
    }
    for session in store.array("terminals") {
        let uses_removed = ["worktreePath", "cwd"]
            .iter()
            .filter_map(|key| session.get(*key).and_then(Value::as_str))
            .any(|path| removed.contains(&comparable_path(path)));
        if uses_removed {
            let id = session.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
            let _ = backend.pty.kill(&id);
            store.remove_entry("terminals", &id);
        }
    }
    for workspace in store.array("workspaces") {
        let id = workspace.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        if id == keep_workspace_id {
            continue;
        }
        let root = workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default();
        if !removed.contains(&comparable_path(root)) {
            continue;
        }
        for session in store.array("terminals") {
            if session.get("workspaceId").and_then(Value::as_str) == Some(id.as_str()) {
                let session_id = session.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                let _ = backend.pty.kill(&session_id);
                store.remove_entry("terminals", &session_id);
            }
        }
        store.remove_entry("workspaces", &id);
    }
}

/// Stop a workspace's consoles without marking them paused (lease cleanup).
pub(crate) fn stop_workspace(backend: &Backend, workspace_id: &str) -> Vec<Value> {
    for session in workspace_sessions(&backend.store, workspace_id) {
        let id = session.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        let _ = backend.pty.kill(&id);
        let _ = backend.store.update_entry("terminals", &id, |entry| {
            entry["status"] = json!("stopped");
        });
    }
    workspace_sessions(&backend.store, workspace_id)
}

fn pause_group(backend: &Backend, group_id: &str) -> Vec<Value> {
    group_workspace_ids(&backend.store, group_id)
        .iter()
        .flat_map(|workspace| pause_workspace(backend, workspace))
        .collect()
}

pub(crate) fn resume_group(app: &AppHandle, backend: &Backend, group_id: &str) -> Result<Value, String> {
    let mut sessions = Vec::new();
    let mut warnings = Vec::new();
    for workspace in group_workspace_ids(&backend.store, group_id) {
        let result = resume_workspace(app, backend, &workspace)?;
        sessions.extend(result.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default());
        warnings.extend(string_paths(result.get("warnings")));
    }
    Ok(json!({ "sessions": sessions, "warnings": warnings }))
}

pub(crate) fn kill_group(backend: &Backend, group_id: &str) -> Vec<Value> {
    let mut killed = Vec::new();
    for workspace in group_workspace_ids(&backend.store, group_id) {
        for session in workspace_sessions(&backend.store, &workspace) {
            let id = session.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
            let _ = backend.pty.kill(&id);
            backend.store.remove_entry("terminals", &id);
            killed.push(session);
        }
    }
    killed
}

pub(crate) fn new_id(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!("{prefix}-{}-{}", now_ms(), COUNTER.fetch_add(1, Ordering::Relaxed))
}

fn string_paths(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

fn find_workspace(store: &Store, id: &str) -> Result<Value, String> {
    store
        .array("workspaces")
        .into_iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
        .ok_or_else(|| format!("Workspace not found: {id}"))
}

/// A rescan refreshes detected data but must keep the user's own fields.
pub(crate) fn merge_scanned(existing: Value, scanned: Value) -> Value {
    let mut merged = scanned;
    if let (Some(merged), Some(existing)) = (merged.as_object_mut(), existing.as_object()) {
        for key in [
            "groupId", "order", "nameOverride", "openTarget", "commandChains", "favoriteCommandIds",
            "runActions", "defaultRunActionId", "pinnedEndpoints", "quickLinks", "gitWorktreesRoot",
        ] {
            if let Some(value) = existing.get(key) {
                merged.insert(key.to_string(), value.clone());
            }
        }
    }
    merged
}

pub(crate) fn upsert_workspace(store: &Store, workspace: Value) -> Value {
    let id = workspace.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    if store.update_entry("workspaces", &id, |entry| *entry = workspace.clone()).is_none() {
        let mut workspaces = store.array("workspaces");
        workspaces.push(workspace.clone());
        store.set("workspaces", json!(workspaces));
    }
    workspace
}

/// Rescan one workspace from disk and keep its user fields.
pub(crate) fn rescan_workspace(store: &Store, id: &str) -> Result<Value, String> {
    let existing = find_workspace(store, id)?;
    let root = existing.get("rootPath").and_then(Value::as_str).ok_or("Workspace has no root path.")?;
    let group = existing.get("groupId").and_then(Value::as_str);
    let scanned = crate::scan::scan_workspace(root, group);
    let mut merged = merge_scanned(existing.clone(), scanned);
    if let Some(name) = existing.get("nameOverride").and_then(Value::as_str) {
        merged["name"] = json!(name);
    }
    Ok(upsert_workspace(store, merged))
}

/// findCandidatesFromPaths: detect each path (or its children when the path
/// itself is not a project) and include the git worktrees of git candidates.
fn candidates_from_paths(paths: &[String]) -> Vec<Value> {
    let direct: Vec<Value> = paths
        .iter()
        .flat_map(|path| {
            if let Some(candidate) = crate::scan::detect_candidate(path) {
                return vec![candidate];
            }
            std::fs::read_dir(path)
                .map(|entries| {
                    entries
                        .flatten()
                        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
                        .filter_map(|entry| crate::scan::detect_candidate(&entry.path().to_string_lossy()))
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect();
    let mut seen: std::collections::HashSet<String> = direct.iter().filter_map(|candidate| candidate.get("rootPath").and_then(Value::as_str).map(str::to_string)).collect();
    let mut expanded = direct.clone();
    for candidate in &direct {
        if !candidate.get("hasGit").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let root = candidate.get("rootPath").and_then(Value::as_str).unwrap_or_default();
        for worktree in crate::git::list_worktrees(root) {
            if worktree.get("isBare").and_then(Value::as_bool).unwrap_or(false) {
                continue;
            }
            let path = worktree.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
            if !seen.insert(path.clone()) {
                continue;
            }
            if let Some(mut found) = crate::scan::detect_candidate(&path) {
                found["isGitWorktree"] = json!(!worktree.get("isMain").and_then(Value::as_bool).unwrap_or(false));
                found["sourceWorkspacePath"] = json!(root);
                expanded.push(found);
            }
        }
    }
    expanded.sort_by_key(|candidate| candidate.get("rootPath").and_then(Value::as_str).unwrap_or_default().to_string());
    expanded
}

/// A branch name or checkout path from the UI resolves to a real checkout path.
fn resolve_checkout(workspace: &Value, requested: &str) -> String {
    let root = workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default().to_string();
    if requested.is_empty() {
        return root;
    }
    workspace
        .get("gitWorktrees")
        .and_then(Value::as_array)
        .and_then(|trees| trees.iter().find(|tree| {
            tree.get("path").and_then(Value::as_str) == Some(requested) || tree.get("branch").and_then(Value::as_str) == Some(requested)
        }))
        .and_then(|tree| tree.get("path"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| requested.to_string())
}

fn open_path(target: &str) -> Result<Value, String> {
    let result = {
        #[cfg(target_os = "windows")]
        {
            Command::new("cmd").args(["/C", "start", "", target]).spawn()
        }
        #[cfg(target_os = "macos")]
        {
            Command::new("open").arg(target).spawn()
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            Command::new("xdg-open").arg(target).spawn()
        }
    };
    result.map(|_| Value::Null).map_err(|error| format!("Could not open {target}: {error}"))
}

fn open_editor(target: &str, editor: Option<&str>) -> Result<Value, String> {
    let programs: &[&str] = match editor {
        Some("vscode") => &["code", "cursor"],
        Some("cursor") => &["cursor", "code"],
        _ => &["cursor", "code"],
    };
    for program in programs {
        if Command::new(program).arg(target).spawn().is_ok() {
            return Ok(Value::Null);
        }
    }
    open_path(target)
}

fn open_terminal(target: &str, preference: &str) -> Result<Value, String> {
    #[cfg(target_os = "windows")]
    {
        let program = if preference == "windows-terminal" || preference == "auto" { "wt" } else { "powershell" };
        let mut command = Command::new(program);
        if program == "wt" { command.arg("-d").arg(target); } else { command.current_dir(target); }
        return command.spawn().map(|_| Value::Null).map_err(|error| error.to_string());
    }
    #[cfg(target_os = "macos")]
    {
        let _ = preference;
        return Command::new("open").args(["-a", "Terminal", target]).spawn().map(|_| Value::Null).map_err(|error| error.to_string());
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let program = if preference == "auto" { "x-terminal-emulator" } else { preference };
        Command::new(program).current_dir(target).spawn().map(|_| Value::Null).map_err(|error| error.to_string())
    }
}

pub fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default()
}

/// Spawn one plan step in a session's pty. Output is appended to the stored
/// session; the exit code is sent back so a chain runner can start the next step.
pub(crate) fn spawn_step(
    app: &AppHandle,
    pty: &PtyManager,
    store: &Arc<Store>,
    session_id: &str,
    step: &Value,
    exits: Option<std::sync::mpsc::Sender<i32>>,
) -> Result<(), String> {
    let shell_line = step.get("shellLine").and_then(Value::as_str).unwrap_or_default();
    let cwd = step.get("cwd").and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_string)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default().to_string_lossy().to_string());
    let python = step.get("pythonEnvironment").filter(|value| !value.is_null());
    let settings = store.get("settings");
    let preferred_shell = settings.get("preferredShell").and_then(Value::as_str).unwrap_or(crate::store::default_shell());
    let node_ca = settings.get("nodeCaCertificate").and_then(Value::as_str);
    let invocation = crate::shell::invocation(preferred_shell, shell_line);
    let env = crate::shell::build_env(python, node_ca, true);
    let env_remove = crate::shell::env_removals(python);

    let output_app = app.clone();
    let output_store = Arc::clone(store);
    let output_id = session_id.to_string();
    let exit_store = Arc::clone(store);
    let exit_id = session_id.to_string();

    let _ = exit_store.update_entry("terminals", session_id, |entry| {
        entry["status"] = json!("running");
        entry["exitCode"] = Value::Null;
    });

    pty.spawn(
        crate::pty::SpawnOptions {
            id: session_id,
            shell: &invocation.shell,
            args: invocation.args,
            cwd: &cwd,
            cols: 120,
            rows: 30,
            env: &env,
            env_remove: &env_remove,
        },
        Arc::new(move |_id: &str, chunk: &str| {
            let _ = output_store.update_entry("terminals", &output_id, |entry| {
                let previous = entry.get("buffer").and_then(Value::as_str).unwrap_or_default().to_string();
                entry["buffer"] = json!(crate::buffer::append_terminal_buffer(previous, chunk));
                entry["updatedAt"] = json!(now_ms() as u64);
            });
            let _ = output_app.emit(
                "terminals:output",
                TerminalOutput { session_id: output_id.clone(), chunk: chunk.to_string() },
            );
        }),
        Arc::new(move |_id: &str, code: i32| {
            let _ = exit_store.update_entry("terminals", &exit_id, |entry| {
                entry["exitCode"] = json!(code);
                entry["updatedAt"] = json!(now_ms() as u64);
            });
            if let Some(exits) = &exits {
                let _ = exits.send(code);
            }
        }),
    )?;
    Ok(())
}

/// Run the steps of a plan in order, stopping at the first non-zero exit, and
/// emit the session exit event when the run is over (like the Electron manager).
pub(crate) fn run_steps(app: AppHandle, pty: PtyManager, store: Arc<Store>, session_id: String, steps: Vec<Value>) {
    let total = steps.len();
    for (index, step) in steps.into_iter().enumerate() {
        let (exit_tx, exit_rx) = std::sync::mpsc::channel();
        if spawn_step(&app, &pty, &store, &session_id, &step, Some(exit_tx)).is_err() {
            let _ = store.update_entry("terminals", &session_id, |entry| entry["status"] = json!("failed"));
            let _ = app.emit("terminals:exit", TerminalExit { session_id: session_id.clone(), exit_code: -1 });
            return;
        }
        let code = exit_rx.recv().unwrap_or(-1);
        let last = index + 1 == total;
        if code == 0 && !last {
            continue;
        }
        let _ = store.update_entry("terminals", &session_id, |entry| {
            entry["status"] = json!(if code == 0 { "exited" } else { "failed" });
        });
        let _ = app.emit("terminals:exit", TerminalExit { session_id: session_id.clone(), exit_code: code });
        return;
    }
}

pub(crate) fn start_terminal(app: &AppHandle, backend: &Backend, session_id: &str) -> Result<Value, String> {
    let session = backend
        .store
        .array("terminals")
        .into_iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(session_id))
        .ok_or_else(|| format!("Unknown terminal: {session_id}"))?;
    let step = json!({
        "shellLine": session.get("shellLine").cloned().unwrap_or(Value::Null),
        "cwd": session.get("cwd").cloned().unwrap_or(Value::Null),
        "pythonEnvironment": session.get("pythonEnvironment").cloned().unwrap_or(Value::Null)
    });
    let pty = backend.pty.clone();
    let store = Arc::clone(&backend.store);
    let app = app.clone();
    let id = session_id.to_string();
    // A dev server runs until stopped: start it in the background and answer now.
    std::thread::spawn(move || run_steps(app, pty, store, id, vec![step]));
    Ok(session)
}

/// commands.run / commands.runCustom / docker.run: resolve the plan, create a
/// console session and start its first step.
pub(crate) fn run_command(app: &AppHandle, backend: &Backend, command_id: &str, worktree: Option<&str>) -> Result<Value, String> {
    let workspace_id = command_id.split("::").next().unwrap_or_default();
    let workspace = backend
        .store
        .array("workspaces")
        .into_iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(workspace_id))
        .ok_or_else(|| format!("Unknown command: {command_id}"))?;
    let plan = crate::commands::resolve_run_plan(&workspace, command_id, worktree)?
        .ok_or_else(|| format!("Unable to resolve command: {command_id}"))?;
    let project_id = crate::commands::list_commands(&workspace)
        .get("groups")
        .and_then(Value::as_array)
        .and_then(|groups| groups.iter().find_map(|group| {
            group.get("commands").and_then(Value::as_array).and_then(|commands| commands.iter()
                .find(|command| command.get("id").and_then(Value::as_str) == Some(command_id))
                .and_then(|command| command.get("projectId"))
                .cloned())
        }))
        .unwrap_or(Value::Null);
    let steps = plan.get("steps").and_then(Value::as_array).cloned().unwrap_or_default();
    let step = steps.first().cloned().unwrap_or(Value::Null);
    let created = now_ms() as u64;
    let session_id = new_id("session");
    let session = json!({
        "id": session_id,
        "projectId": project_id,
        "workspaceId": workspace_id,
        "commandId": command_id,
        "title": plan.get("title").cloned().unwrap_or(Value::Null),
        "pinned": false,
        "workspacePaused": false,
        "worktreePath": worktree,
        "cwd": step.get("cwd").cloned().unwrap_or(Value::Null),
        "shellLine": step.get("shellLine").cloned().unwrap_or(Value::Null),
        "pythonEnvironment": step.get("pythonEnvironment").cloned().unwrap_or(Value::Null),
        "status": "running",
        "createdAt": created,
        "updatedAt": created,
        "exitCode": null,
        "buffer": "",
        "restorable": true
    });
    backend.store.push_entry("terminals", session.clone());
    let app = app.clone();
    let pty = backend.pty.clone();
    let store = Arc::clone(&backend.store);
    let id = session_id.clone();
    // Long-running commands must not hold the IPC call open.
    std::thread::spawn(move || run_steps(app, pty, store, id, steps));
    Ok(session)
}

/// Channels whose result is worth writing to disk when WSM_SPIKE_WRITE is on.
fn persists(channel: &str) -> bool {
    channel.starts_with("groups.")
        || channel.starts_with("links.")
        || matches!(
            channel,
            "workspaces.rename"
                | "workspaces.move"
                | "workspaces.remove"
                | "workspaces.setOpenTarget"
                | "workspaces.toggleFavoriteCommand"
                | "workspaces.setCommandChain"
                | "workspaces.setRunConfiguration"
                | "workspaces.setPinnedEndpoints"
                | "workspaces.add"
                | "settings.update"
                | "system.clearMigrationNotes"
        )
}

pub fn dispatch(app: &AppHandle, backend: &Backend, channel: &str, args: &[Value]) -> Result<Value, String> {
    let arg = |index: usize| args.get(index).cloned().unwrap_or(Value::Null);
    let arg_str = |index: usize| arg(index).as_str().map(str::to_string).unwrap_or_default();
    let store = &backend.store;

    let result = match channel {
        "settings.get" => Ok(store.get_settings()),
        "settings.update" => store.update_settings(&arg(0)),
        "settings.platform" => Ok(json!(platform())),
        "ui.get" => Ok(store.get_ui_state()),
        "ui.set" => {
            store.set_ui_state(&arg(0));
            Ok(Value::Null)
        }
        "groups.list" => Ok(json!(crate::workspaces::sort_by_order(store.array("groups")))),
        "groups.create" => {
            let input = arg(0);
            let name = input.get("name").and_then(Value::as_str).unwrap_or_default().trim().to_string();
            if name.is_empty() {
                return Err("Group name cannot be empty.".to_string());
            }
            let mut groups = store.array("groups");
            let group = json!({
                "id": new_id("group"),
                "name": name,
                "order": groups.len(),
                "color": crate::workspaces::normalize_group_color(input.get("color"))?
            });
            groups.push(group.clone());
            store.set("groups", json!(groups));
            Ok(group)
        }
        "groups.update" => {
            let input = arg(0);
            let id = input.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
            let color = if input.get("color").is_some() {
                Some(crate::workspaces::normalize_group_color(input.get("color"))?)
            } else {
                None
            };
            let Some(current) = store.array("groups").into_iter().find(|group| group.get("id").and_then(Value::as_str) == Some(id.as_str())) else {
                return Ok(Value::Null);
            };
            let name = match input.get("name").and_then(Value::as_str) {
                Some(name) if name.trim().is_empty() => return Err("Group name cannot be empty.".to_string()),
                Some(name) => name.trim().to_string(),
                None => current.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            };
            let next = json!({
                "id": current.get("id").cloned().unwrap_or(Value::Null),
                "name": name,
                "order": current.get("order").cloned().unwrap_or(json!(0)),
                "color": color.unwrap_or_else(|| current.get("color").cloned().unwrap_or(Value::Null))
            });
            let groups: Vec<Value> = store.array("groups").into_iter().map(|group| if group.get("id") == next.get("id") { next.clone() } else { group }).collect();
            store.set("groups", json!(groups));
            Ok(next)
        }
        "groups.delete" => {
            let id = arg_str(0);
            let groups: Vec<Value> = store.array("groups").into_iter().filter(|group| group.get("id").and_then(Value::as_str) != Some(id.as_str())).collect();
            store.set("groups", json!(crate::workspaces::reorder_groups(groups, &[])));
            let workspaces = crate::workspaces::ungroup_workspaces(store.array("workspaces"), &id);
            store.set("workspaces", json!(workspaces.clone()));
            Ok(json!(workspaces))
        }
        "groups.reorder" => {
            let ids = string_paths(arg(0).get("ids"));
            let groups = crate::workspaces::reorder_groups(store.array("groups"), &ids);
            store.set("groups", json!(groups.clone()));
            Ok(json!(groups))
        }
        "workspaces.rename" => {
            let input = arg(0);
            let id = input.get("workspaceId").and_then(Value::as_str).unwrap_or_default().to_string();
            let name = input.get("name").and_then(Value::as_str).unwrap_or_default().trim().to_string();
            if name.is_empty() {
                return Err("Workspace name cannot be empty.".to_string());
            }
            Ok(store
                .update_entry("workspaces", &id, |entry| {
                    entry["name"] = json!(name);
                    entry["nameOverride"] = json!(name);
                })
                .unwrap_or(Value::Null))
        }
        "workspaces.move" => {
            let input = arg(0);
            let id = input.get("workspaceId").and_then(Value::as_str).unwrap_or_default().to_string();
            let group = input.get("groupId").and_then(Value::as_str);
            if let Some(group) = group {
                if !store.array("groups").iter().any(|entry| entry.get("id").and_then(Value::as_str) == Some(group)) {
                    return Err(format!("Unknown group: {group}"));
                }
            }
            let index = input.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
            if !store.array("workspaces").iter().any(|entry| entry.get("id").and_then(Value::as_str) == Some(id.as_str())) {
                return Err(format!("Workspace not found: {id}"));
            }
            let moved = crate::workspaces::move_workspace(store.array("workspaces"), &id, group, index);
            store.set("workspaces", json!(moved));
            Ok(json!(store.array("workspaces")))
        }
        "workspaces.remove" => {
            let id = arg_str(0);
            for session in store.array("terminals").iter().filter(|session| session.get("workspaceId").and_then(Value::as_str) == Some(id.as_str())) {
                if let Some(session_id) = session.get("id").and_then(Value::as_str) {
                    let _ = backend.pty.kill(session_id);
                }
            }
            store.remove_entry("workspaces", &id);
            let terminals: Vec<Value> = store.array("terminals").into_iter().filter(|terminal| terminal.get("workspaceId").and_then(Value::as_str) != Some(id.as_str())).collect();
            store.set("terminals", json!(terminals));
            Ok(Value::Null)
        }
        "workspaces.toggleFavoriteCommand" => {
            let input = arg(0);
            let workspace = input.get("workspaceId").and_then(Value::as_str).unwrap_or_default().to_string();
            let command = input.get("commandId").and_then(Value::as_str).unwrap_or_default().to_string();
            Ok(store
                .update_entry("workspaces", &workspace, |entry| {
                    let mut favorites = string_paths(entry.get("favoriteCommandIds"));
                    if favorites.contains(&command) {
                        favorites.retain(|id| id != &command);
                    } else {
                        favorites.push(command.clone());
                    }
                    entry["favoriteCommandIds"] = json!(favorites);
                })
                .unwrap_or(Value::Null))
        }
        "workspaces.setCommandChain" => {
            let input = arg(0);
            let workspace_id = input.get("workspaceId").and_then(Value::as_str).unwrap_or_default().to_string();
            let command = input.get("commandId").and_then(Value::as_str).unwrap_or_default().to_string();
            let workspace = find_workspace(store, &workspace_id)?;
            let prerequisites = crate::commands::validate_chain(&workspace, &command, &string_paths(input.get("prerequisiteIds")))?;
            Ok(store
                .update_entry("workspaces", &workspace_id, |entry| {
                    if !entry.get("commandChains").map(Value::is_object).unwrap_or(false) {
                        entry["commandChains"] = json!({});
                    }
                    if prerequisites.is_empty() {
                        if let Some(chains) = entry.get_mut("commandChains").and_then(Value::as_object_mut) {
                            chains.remove(&command);
                        }
                    } else {
                        entry["commandChains"][&command] = json!(prerequisites);
                    }
                })
                .unwrap_or(Value::Null))
        }
        "workspaces.setRunConfiguration" => {
            let input = arg(0);
            let workspace = input.get("workspaceId").and_then(Value::as_str).unwrap_or_default().to_string();
            let mut actions: Vec<Value> = Vec::new();
            for action in input.get("actions").and_then(Value::as_array).cloned().unwrap_or_default() {
                let id = action.get("id").and_then(Value::as_str).unwrap_or_default().trim().to_string();
                let command = action.get("command").and_then(Value::as_str).unwrap_or_default().trim().to_string();
                let description = action.get("description").and_then(Value::as_str).unwrap_or_default().trim().to_string();
                if command.is_empty() || description.is_empty() {
                    continue;
                }
                let id = if id.is_empty() { new_id("action") } else { id };
                let next = json!({ "id": id, "command": command, "description": description });
                if let Some(existing) = actions.iter_mut().find(|entry| entry.get("id") == next.get("id")) {
                    *existing = next;
                } else {
                    actions.push(next);
                }
            }
            let requested = input.get("defaultActionId").and_then(Value::as_str);
            let default = requested
                .filter(|id| actions.iter().any(|action| action.get("id").and_then(Value::as_str) == Some(*id)))
                .map(|id| json!(id))
                .or_else(|| actions.first().and_then(|action| action.get("id")).cloned())
                .unwrap_or(Value::Null);
            Ok(store
                .update_entry("workspaces", &workspace, |entry| {
                    entry["runActions"] = json!(actions);
                    entry["defaultRunActionId"] = default;
                })
                .unwrap_or(Value::Null))
        }
        "workspaces.setPinnedEndpoints" => {
            let input = arg(0);
            let workspace = input.get("workspaceId").and_then(Value::as_str).unwrap_or_default().to_string();
            let mut endpoints: Vec<Value> = Vec::new();
            for endpoint in input.get("endpoints").and_then(Value::as_array).cloned().unwrap_or_default() {
                let url = endpoint.get("url").and_then(Value::as_str).unwrap_or_default().trim().to_string();
                let label = endpoint.get("label").and_then(Value::as_str).unwrap_or_default().trim().to_string();
                let valid = url.starts_with("http://") || url.starts_with("https://");
                if !valid {
                    continue;
                }
                let next = json!({ "url": url, "label": label });
                if let Some(existing) = endpoints.iter_mut().find(|entry| entry.get("url") == next.get("url")) {
                    *existing = next;
                } else {
                    endpoints.push(next);
                }
            }
            Ok(store
                .update_entry("workspaces", &workspace, |entry| entry["pinnedEndpoints"] = json!(endpoints))
                .unwrap_or(Value::Null))
        }
        "links.upsert" => {
            let input = arg(0);
            let workspace = input.get("workspaceId").and_then(Value::as_str).unwrap_or_default().to_string();
            let link = input.get("link").cloned().unwrap_or(Value::Null);
            let id = link.get("id").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| new_id("link"));
            let next = json!({
                "id": id,
                "label": link.get("label").and_then(Value::as_str).unwrap_or_default().trim(),
                "url": link.get("url").and_then(Value::as_str).unwrap_or_default().trim()
            });
            let mut links: Vec<Value> = Vec::new();
            store.update_entry("workspaces", &workspace, |entry| {
                let mut existing = entry.get("quickLinks").and_then(Value::as_array).cloned().unwrap_or_default();
                existing.retain(|item| item.get("id") != next.get("id"));
                existing.push(next.clone());
                entry["quickLinks"] = json!(existing);
                links = existing;
            });
            Ok(json!(links))
        }
        "links.delete" => {
            let workspace = arg_str(0);
            let link = arg_str(1);
            let mut links: Vec<Value> = Vec::new();
            store.update_entry("workspaces", &workspace, |entry| {
                let existing: Vec<Value> = entry.get("quickLinks").and_then(Value::as_array).cloned().unwrap_or_default()
                    .into_iter().filter(|item| item.get("id").and_then(Value::as_str) != Some(link.as_str())).collect();
                entry["quickLinks"] = json!(existing);
                links = existing;
            });
            Ok(json!(links))
        }

        "workspaces.list" => Ok(json!(store.array("workspaces"))),
        "workspaces.add" => {
            let input = arg(0);
            let requested_group = input.get("groupId").and_then(Value::as_str).map(str::to_string);
            let group_id = requested_group.filter(|id| store.array("groups").iter().any(|group| group.get("id").and_then(Value::as_str) == Some(id.as_str())));
            let mut added = Vec::new();
            for candidate in input.get("candidates").and_then(Value::as_array).cloned().unwrap_or_default() {
                let Some(root) = candidate.get("rootPath").and_then(Value::as_str) else { continue };
                let existing = store.array("workspaces").into_iter().find(|workspace| workspace.get("rootPath").and_then(Value::as_str) == Some(root));
                let target_group = existing.as_ref().and_then(|workspace| workspace.get("groupId").cloned()).or_else(|| group_id.clone().map(Value::String)).unwrap_or(Value::Null);
                let order = existing.as_ref().and_then(|workspace| workspace.get("order").cloned())
                    .unwrap_or_else(|| json!(crate::workspaces::next_order_in_group(&store.array("workspaces"), target_group.as_str())));
                let scanned = crate::scan::scan_workspace(root, target_group.as_str());
                let mut workspace = scanned;
                workspace["groupId"] = target_group;
                workspace["order"] = order;
                let workspace = match existing {
                    Some(existing) => merge_scanned(existing, workspace),
                    None => workspace,
                };
                added.push(upsert_workspace(store, workspace));
            }
            Ok(json!(added))
        }
        "workspaces.rescan" => rescan_workspace(store, &arg_str(0)),
        "workspaces.importCandidates" => {
            let input = arg(0);
            Ok(json!(candidates_from_paths(&string_paths(input.get("paths")))))
        }
        "workspaces.getDetails" => Ok(store
            .array("workspaces")
            .into_iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(arg_str(0).as_str()))
            .unwrap_or(Value::Null)),
        "workspaces.setOpenTarget" => {
            let target = arg(1);
            let valid = target.is_null() || target.as_str().map(|value| ["cursor", "vscode", "folder", "terminal"].contains(&value)).unwrap_or(false);
            if !valid {
                return Err("Invalid Open target.".to_string());
            }
            Ok(store
                .update_entry("workspaces", &arg_str(0), |entry| entry["openTarget"] = target)
                .unwrap_or(Value::Null))
        }
        "workspaces.startupRescan" => {
            static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if STARTED.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return Ok(Value::Null);
            }
            let store = Arc::clone(store);
            let app = app.clone();
            std::thread::spawn(move || {
                for workspace in store.array("workspaces") {
                    let Some(id) = workspace.get("id").and_then(Value::as_str).map(str::to_string) else { continue };
                    match rescan_workspace(&store, &id) {
                        Ok(updated) => {
                            let _ = app.emit("workspaces:updated", updated);
                        }
                        Err(error) => {
                            let _ = app.emit("workspaces:scan-error", format!("Could not rescan {id}: {error}"));
                        }
                    }
                }
            });
            Ok(Value::Null)
        }
        "system.migrationNotes" => Ok(json!(store.array("migrationNotes"))),
        "system.clearMigrationNotes" => {
            store.set("migrationNotes", json!([]));
            Ok(Value::Null)
        }
        "commands.list" => {
            let workspace = store
                .array("workspaces")
                .into_iter()
                .find(|entry| entry.get("id").and_then(Value::as_str) == Some(arg_str(0).as_str()))
                .unwrap_or(Value::Null);
            Ok(crate::commands::list_commands(&workspace))
        }
        "docker.list" => {
            let workspace = store
                .array("workspaces")
                .into_iter()
                .find(|entry| entry.get("id").and_then(Value::as_str) == Some(arg_str(0).as_str()))
                .unwrap_or(Value::Null);
            Ok(crate::commands::list_docker(&workspace))
        }
        "git.getSummary" => {
            let id = arg_str(0);
            let Some(workspace) = store
                .array("workspaces")
                .into_iter()
                .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id.as_str()))
            else {
                return Ok(Value::Null);
            };
            let root = workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default().to_string();
            match crate::git::summary(&root) {
                Some(summary) => {
                    let _ = store.update_entry("workspaces", &id, |entry| entry["gitSummary"] = summary.clone());
                    Ok(summary)
                }
                None => Ok(Value::Null),
            }
        }
        "links.list" => Ok(store
            .array("workspaces")
            .into_iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(arg_str(0).as_str()))
            .and_then(|entry| entry.get("quickLinks").cloned())
            .unwrap_or(json!([]))),

        "terminals.restore" => {
            // A pty does not survive a restart; mark them stopped once so the
            // stored status matches what the UI shows.
            for session in store.array("terminals") {
                if session.get("status").and_then(Value::as_str) == Some("running") {
                    let id = session.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                    let _ = store.update_entry("terminals", &id, |entry| entry["status"] = json!("stopped"));
                }
            }
            Ok(json!(terminal_sessions(store)))
        }
        "terminals.list" => Ok(json!(terminal_sessions(store))),
        // Restored sessions have no live pty until they are restarted; like the
        // Electron terminal manager, input and resize for them are ignored.
        "terminals.write" => {
            let _ = backend.pty.write(&arg_str(0), &arg_str(1));
            Ok(Value::Null)
        }
        "terminals.resize" => {
            let _ = backend.pty.resize(&arg_str(0), arg(1).as_u64().unwrap_or(80) as u16, arg(2).as_u64().unwrap_or(24) as u16);
            Ok(Value::Null)
        }
        "terminals.restart" => {
            let id = arg_str(0);
            let _ = backend.pty.kill(&id);
            start_terminal(app, backend, &id)
        }
        "terminals.pauseWorkspace" => Ok(json!(pause_workspace(backend, &arg_str(0)))),
        "terminals.resumeWorkspace" => resume_workspace(app, backend, &arg_str(0)),
        "terminals.pauseGroup" => Ok(json!(pause_group(backend, &arg_str(0)))),
        "terminals.resumeGroup" => resume_group(app, backend, &arg_str(0)),
        "terminals.killGroup" => Ok(json!(kill_group(backend, &arg_str(0)))),
        "commands.run" => run_command(app, backend, arg(0).get("commandId").and_then(Value::as_str).unwrap_or_default(), arg(0).get("worktreePath").and_then(Value::as_str)),
        "docker.run" => run_command(app, backend, arg(0).get("commandId").and_then(Value::as_str).unwrap_or_default(), arg(0).get("worktreePath").and_then(Value::as_str)),
        "commands.runCustom" => {
            let input = arg(0);
            let id = format!(
                "{}::run-action::{}",
                input.get("workspaceId").and_then(Value::as_str).unwrap_or_default(),
                input.get("actionId").and_then(Value::as_str).unwrap_or_default()
            );
            run_command(app, backend, &id, input.get("worktreePath").and_then(Value::as_str))
        }
        "terminals.stop" => {
            let id = arg_str(0);
            let _ = backend.pty.kill(&id);
            Ok(store
                .update_entry("terminals", &id, |entry| entry["status"] = json!("stopped"))
                .unwrap_or(Value::Null))
        }
        "terminals.stopAll" => {
            for session in store.array("terminals") {
                if let Some(id) = session.get("id").and_then(Value::as_str) {
                    let _ = backend.pty.kill(id);
                    let _ = store.update_entry("terminals", id, |entry| entry["status"] = json!("stopped"));
                }
            }
            Ok(json!(terminal_sessions(store)))
        }
        "terminals.remove" => {
            let id = arg_str(0);
            let _ = backend.pty.kill(&id);
            store.remove_entry("terminals", &id);
            Ok(Value::Null)
        }
        "terminals.clear" => Ok(store
            .update_entry("terminals", &arg_str(0), |entry| entry["buffer"] = json!(""))
            .unwrap_or(Value::Null)),
        "terminals.rename" => {
            let id = arg(0).get("sessionId").and_then(Value::as_str).unwrap_or_default().to_string();
            let title = arg(0).get("title").and_then(Value::as_str).unwrap_or_default().to_string();
            Ok(store
                .update_entry("terminals", &id, |entry| entry["title"] = json!(title))
                .unwrap_or(Value::Null))
        }
        "terminals.togglePin" => Ok(store
            .update_entry("terminals", &arg_str(0), |entry| {
                let pinned = entry.get("pinned").and_then(Value::as_bool).unwrap_or(false);
                entry["pinned"] = json!(!pinned);
            })
            .unwrap_or(Value::Null)),

        "system.openPath" => open_path(&arg_str(0)),
        "system.openExternal" => open_path(&arg_str(0)),
        "system.openInEditor" => open_editor(&arg_str(0), arg(1).as_str()),
        "system.openInTerminal" => open_terminal(&arg_str(0), store.get("settings").get("preferredExternalTerminal").and_then(Value::as_str).unwrap_or("auto")),
        "system.openWorkspace" => {
            let workspace = store.array("workspaces").into_iter().find(|workspace| workspace.get("id").and_then(Value::as_str) == Some(arg_str(0).as_str()));
            let settings = store.get_settings();
            let requested = arg_str(1);
            let path = workspace.as_ref().map(|workspace| resolve_checkout(workspace, &requested)).unwrap_or(requested);
            let target = workspace
                .as_ref()
                .and_then(|workspace| workspace.get("openTarget"))
                .and_then(Value::as_str)
                .or_else(|| settings.get("defaultOpenTarget").and_then(Value::as_str))
                .unwrap_or("cursor")
                .to_string();
            let terminal = settings.get("preferredExternalTerminal").and_then(Value::as_str).unwrap_or("auto");
            match target.as_str() {
                "terminal" => open_terminal(&path, terminal),
                "folder" => open_path(&path),
                editor => open_editor(&path, Some(editor)),
            }
        }
        // The renderer copies with the web clipboard; keep the channel callable.
        "system.copyText" => Ok(Value::Null),

        "git.convertRepoToWorktrees" => {
            let id = arg_str(0);
            let workspace = find_workspace(store, &id)?;
            let root = workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default().to_string();
            let worktrees_root = crate::git::convert_repo_to_worktrees(&root, None)?;
            let _ = store.update_entry("workspaces", &id, |entry| entry["gitWorktreesRoot"] = json!(worktrees_root));
            let updated = rescan_workspace(store, &id)?;
            Ok(json!({ "workspace": updated, "worktreesRoot": worktrees_root }))
        }
        "git.createWorktree" => {
            let input = arg(0);
            let id = input.get("workspaceId").and_then(Value::as_str).unwrap_or_default().to_string();
            let workspace = find_workspace(store, &id)?;
            let root = workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default();
            let worktrees_root = workspace
                .get("gitWorktreesRoot")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or("Set up worktrees for this repository before adding a branch checkout.")?;
            let branch = input.get("branch").and_then(Value::as_str).unwrap_or_default();
            let create_branch = input.get("createBranch").and_then(Value::as_bool).unwrap_or(false);
            let worktree_path = crate::git::create_worktree(root, &worktrees_root, branch, create_branch)?;
            let updated = rescan_workspace(store, &id)?;
            Ok(json!({ "workspace": updated, "worktreePath": worktree_path }))
        }
        "git.removeWorktree" => {
            let input = arg(0);
            let id = input.get("workspaceId").and_then(Value::as_str).unwrap_or_default().to_string();
            let worktree = input.get("worktreePath").and_then(Value::as_str).unwrap_or_default().to_string();
            let workspace = find_workspace(store, &id)?;
            if running_cleanups().lock().unwrap().contains(&id) {
                return Err("Wait for the running cleanup to finish.".to_string());
            }
            let root = workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default();
            crate::git::remove_worktree(root, &worktree, false)?;
            forget_removed_worktrees(store, backend, &id, std::slice::from_ref(&worktree));
            let updated = rescan_workspace(store, &id)?;
            Ok(json!({ "workspace": updated, "worktreePath": worktree }))
        }

        "git.cleanupWorktrees" => {
            let input = arg(0);
            let id = input.get("workspaceId").and_then(Value::as_str).unwrap_or_default().to_string();
            let workspace = find_workspace(store, &id)?;
            let _cleanup = CleanupGuard::acquire(&id)?;
            let root = workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default().to_string();
            let mut protect = vec![root.clone()];
            protect.extend(string_paths(input.get("protectPaths")));
            let options = crate::git::CleanupOptions {
                max_age_days: input.get("maxAgeDays").and_then(Value::as_f64).unwrap_or(7.0),
                now: (now_ms() / 1000) as i64,
                protect_paths: protect,
                include_dirty: input.get("includeDirty").and_then(Value::as_bool).unwrap_or(false),
            };
            let requested = input.get("worktreePaths").and_then(Value::as_array).map(|paths| string_paths(Some(&Value::Array(paths.clone()))));
            let progress_app = app.clone();
            let progress_id = id.clone();
            let result = crate::git::cleanup_worktrees(&root, options, requested, move |completed, total, removed, errors, active| {
                let _ = progress_app.emit(
                    "git:cleanupProgress",
                    json!({
                        "workspaceId": progress_id,
                        "total": total,
                        "completed": completed,
                        "removedPaths": removed,
                        "errors": errors,
                        "activePaths": active.map(|path| vec![path]).unwrap_or_default()
                    }),
                );
            });
            let _ = app.emit(
                "git:cleanupProgress",
                json!({
                    "workspaceId": id,
                    "total": result.removed_paths.len() + result.errors.len(),
                    "completed": result.removed_paths.len() + result.errors.len(),
                    "removedPaths": result.removed_paths,
                    "errors": result.errors,
                    "activePaths": [],
                    "finished": true,
                    "failed": !result.errors.is_empty()
                }),
            );
            forget_removed_worktrees(store, backend, &id, &result.removed_paths);
            let updated = rescan_workspace(store, &id).unwrap_or(workspace);
            Ok(json!({
                "workspace": updated,
                "removedPaths": result.removed_paths,
                "skipped": result.skipped.into_iter().map(|(path, reason)| json!({ "path": path, "reason": reason })).collect::<Vec<_>>(),
                "errors": result.errors
            }))
        }

        // Headless check: the UI reports what it rendered. Off unless asked.
        "debug.log" => {
            if std::env::var("WSM_REPORT").as_deref() == Ok("1") {
                println!("[renderer] {}", arg_str(0));
            }
            Ok(Value::Null)
        }

        other => Err(format!("Not ported in the Tauri spike: {other}")),
    };
    if result.is_ok() && persists(channel) {
        store.save();
    }
    result
}
