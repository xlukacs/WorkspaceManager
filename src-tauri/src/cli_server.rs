//! The app side of the `wsm` CLI: a loopback TCP endpoint plus the actions the
//! CLI can ask the running app to perform. This is the Rust counterpart of
//! appCliServer.ts / appCliActions.ts / workspaceLeases.ts.
//!
//! Protocol: one newline-terminated JSON request per connection
//! (`{ token, storePath, request }`), one JSON response back. The token and the
//! store path are checked before any action runs.
use crate::ipc;
use crate::store::Store;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};

pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
pub const TIMEOUT_MS: u64 = 60_000;
pub const MAX_LEASE_MS: u64 = 10 * 60_000;

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|elapsed| elapsed.as_millis() as u64).unwrap_or(0)
}

/// Canonicalize aliases even before a new store file has been created.
fn canonical_store_path(value: &Path) -> PathBuf {
    std::fs::canonicalize(value).unwrap_or_else(|_| {
        let parent = value.parent().and_then(|parent| std::fs::canonicalize(parent).ok());
        match (parent, value.file_name()) {
            (Some(parent), Some(name)) => parent.join(name),
            _ => value.to_path_buf(),
        }
    })
}

fn same_store_path(left: &Path, right: &Path) -> bool {
    let left = canonical_store_path(left).to_string_lossy().to_string();
    let right = canonical_store_path(right).to_string_lossy().to_string();
    if cfg!(target_os = "windows") {
        left.eq_ignore_ascii_case(&right)
    } else {
        left == right
    }
}

fn random_token() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..32).map(|_| format!("{:02x}", rng.gen::<u8>())).collect()
}

fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut difference = 0u8;
    for (a, b) in left.iter().zip(right) {
        difference |= a ^ b;
    }
    difference == 0
}

fn write_endpoint(path: &Path, port: u16, token: &str, store_path: &Path) -> Result<(), String> {
    if let Some(directory) = path.parent() {
        std::fs::create_dir_all(directory).map_err(|error| error.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700));
        }
    }
    let temporary = path.with_extension(format!("json.{token}.tmp"));
    let endpoint = json!({ "port": port, "token": token, "storePath": store_path.to_string_lossy() });
    std::fs::write(&temporary, endpoint.to_string()).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&temporary, path).map_err(|error| {
        let _ = std::fs::remove_file(&temporary);
        error.to_string()
    })
}

// ---------------------------------------------------------------------------
// Leases: one agent at a time owns an environment scope.

#[derive(Clone)]
struct Lease {
    id: String,
    scope: String,
    workspace_ids: Vec<String>,
    label: Option<String>,
    state: &'static str,
    lease_ms: u64,
    requested_at: u64,
    started_at: Option<u64>,
    expires_at: Option<u64>,
}

impl Lease {
    fn to_json(&self, position: usize) -> Value {
        json!({
            "leaseId": self.id,
            "scope": self.scope,
            "workspaceIds": self.workspace_ids,
            "label": self.label,
            "state": self.state,
            "position": position,
            "requestedAt": self.requested_at,
            "startedAt": self.started_at,
            "expiresAt": self.expires_at
        })
    }
}

pub struct LeaseManager {
    leases: Mutex<Vec<Lease>>,
    /// Scopes with a CLI operation in flight. A queued lease cannot start here.
    operations: Mutex<std::collections::HashSet<String>>,
    counter: AtomicU64,
}

impl LeaseManager {
    fn new() -> Self {
        LeaseManager {
            leases: Mutex::new(Vec::new()),
            operations: Mutex::new(std::collections::HashSet::new()),
            counter: AtomicU64::new(0),
        }
    }

    fn conflicts(left: &Lease, right: &Lease) -> bool {
        left.scope == right.scope || left.workspace_ids.iter().any(|id| right.workspace_ids.contains(id))
    }

    /// FIFO position within the lease's own scope (1-based), like workspaceLeases.ts.
    fn position(leases: &[Lease], target: &Lease) -> usize {
        if target.state != "queued" {
            return 0;
        }
        leases
            .iter()
            .filter(|lease| lease.state == "queued" && lease.scope == target.scope && lease.requested_at <= target.requested_at)
            .count()
    }

    /// Expire finished leases, stop their environment, then admit the next
    /// queued lease for every free scope.
    fn refresh(&self, backend: &ipc::Backend) {
        let expired: Vec<Vec<String>> = {
            let mut leases = self.leases.lock().unwrap();
            let now = now_ms();
            let mut expired = Vec::new();
            for lease in leases.iter_mut() {
                if lease.state == "started" && lease.expires_at.map(|expires| expires <= now).unwrap_or(false) {
                    lease.state = "expired";
                    expired.push(lease.workspace_ids.clone());
                }
            }
            expired
        };
        for workspace_ids in expired {
            for workspace in workspace_ids {
                ipc::stop_workspace(backend, &workspace);
            }
        }

        let operations = self.operations.lock().unwrap().clone();
        let admitted: Vec<Vec<String>> = {
            let mut leases = self.leases.lock().unwrap();
            let now = now_ms();
            let queued: Vec<Lease> = leases.iter().filter(|lease| lease.state == "queued").cloned().collect();
            let mut admitted = Vec::new();
            for candidate in queued {
                if operations.contains(&candidate.scope) {
                    continue;
                }
                if leases.iter().any(|lease| lease.state == "started" && Self::conflicts(lease, &candidate)) {
                    continue;
                }
                if let Some(entry) = leases.iter_mut().find(|entry| entry.id == candidate.id) {
                    entry.state = "started";
                    entry.started_at = Some(now);
                    entry.expires_at = Some(now + entry.lease_ms);
                    admitted.push(entry.workspace_ids.clone());
                }
            }
            admitted
        };
        // Stop consoles outside the lock: a pty write can block.
        for workspace_ids in admitted {
            for workspace in workspace_ids {
                ipc::stop_workspace(backend, &workspace);
            }
        }
    }

    fn acquire(&self, backend: &ipc::Backend, scope: String, workspace_ids: Vec<String>, lease_ms: u64, label: Option<String>) -> Result<Value, String> {
        if !(1..=MAX_LEASE_MS).contains(&lease_ms) {
            return Err(format!("leaseMs must be an integer between 1 and {MAX_LEASE_MS}."));
        }
        self.refresh(backend);
        let mut leases = self.leases.lock().unwrap();
        let id = format!("lease-{}-{}", now_ms(), self.counter.fetch_add(1, Ordering::Relaxed));
        let mut lease = Lease {
            id, scope, workspace_ids, label, state: "queued", lease_ms: lease_ms.clamp(1, MAX_LEASE_MS),
            requested_at: now_ms(), started_at: None, expires_at: None,
        };
        let blocked = leases.iter().any(|entry| entry.state == "started" && Self::conflicts(entry, &lease))
            || self.operations.lock().unwrap().contains(&lease.scope);
        if !blocked {
            lease.state = "started";
            lease.started_at = Some(now_ms());
            lease.expires_at = Some(now_ms() + lease.lease_ms);
        }
        let position = {
            leases.push(lease);
            let entry = leases.last().unwrap();
            Self::position(&leases, entry)
        };
        // Bound completed-token history without evicting live reservations.
        if leases.len() > 1000 {
            let excess = leases.len() - 1000;
            let finished: Vec<String> = leases.iter().filter(|lease| lease.state == "released" || lease.state == "expired").take(excess).map(|lease| lease.id.clone()).collect();
            leases.retain(|lease| !finished.contains(&lease.id));
        }
        let entry = leases.last().unwrap();
        Ok(entry.to_json(position))
    }

    fn status(&self, backend: &ipc::Backend, id: &str) -> Result<Value, String> {
        self.refresh(backend);
        let leases = self.leases.lock().unwrap();
        let lease = leases.iter().find(|lease| lease.id == id).ok_or("Unknown lease. Acquire a new lease after an app restart.")?;
        Ok(lease.to_json(Self::position(&leases, lease)))
    }

    fn renew(&self, backend: &ipc::Backend, id: &str, lease_ms: Option<u64>) -> Result<Value, String> {
        self.refresh(backend);
        let mut leases = self.leases.lock().unwrap();
        let now = now_ms();
        {
            let lease = leases.iter_mut().find(|lease| lease.id == id).ok_or("Unknown lease. Acquire a new lease after an app restart.")?;
            if lease.state != "started" {
                return Err(format!("Cannot renew a {} lease.", lease.state));
            }
            if let Some(lease_ms) = lease_ms {
                lease.lease_ms = lease_ms.clamp(1, MAX_LEASE_MS);
            }
            // Renewal never moves the hard deadline beyond ten minutes from admission.
            lease.expires_at = Some((now + lease.lease_ms).min(lease.started_at.unwrap_or(now) + MAX_LEASE_MS));
        }
        let lease = leases.iter().find(|lease| lease.id == id).ok_or("Unknown lease.")?;
        Ok(lease.to_json(Self::position(&leases, lease)))
    }

    fn release(&self, backend: &ipc::Backend, id: &str) -> Result<Value, String> {
        {
            let mut leases = self.leases.lock().unwrap();
            let lease = leases.iter_mut().find(|lease| lease.id == id).ok_or("Unknown lease. Acquire a new lease after an app restart.")?;
            if lease.state == "queued" || lease.state == "started" {
                lease.state = "released";
            }
        }
        self.refresh(backend);
        let leases = self.leases.lock().unwrap();
        let lease = leases.iter().find(|lease| lease.id == id).ok_or("Unknown lease.")?;
        Ok(lease.to_json(0))
    }

    /// Run `action` while owning every target scope: no other lease or CLI
    /// operation may touch them meanwhile (workspaceLeases.control).
    fn control<T>(&self, backend: &ipc::Backend, scopes: &[String], id: Option<&str>, action: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        self.refresh(backend);
        let scopes: Vec<String> = scopes.iter().cloned().collect::<std::collections::HashSet<_>>().into_iter().collect();
        {
            let leases = self.leases.lock().unwrap();
            if let Some(id) = id {
                let lease = leases.iter().find(|lease| lease.id == id).ok_or("Unknown lease. Acquire a new lease after an app restart.")?;
                if lease.state != "started" || scopes.is_empty() || scopes.iter().any(|scope| scope != &lease.scope) {
                    return Err("Lease is inactive or does not own every target. Use a workspace/group-scoped command.".into());
                }
            }
            let mut operations = self.operations.lock().unwrap();
            for scope in &scopes {
                let head = leases.iter().filter(|lease| &lease.scope == scope && (lease.state == "started" || lease.state == "queued")).min_by_key(|lease| lease.requested_at);
                if let Some(head) = head {
                    if head.state != "started" || Some(head.id.as_str()) != id {
                        return Err("Environment is locked or queued. Use acquire --wait, then pass --lease <id>.".into());
                    }
                }
                if operations.contains(scope) {
                    return Err("Another CLI operation controls this environment. Retry when it completes.".into());
                }
            }
            for scope in &scopes {
                operations.insert(scope.clone());
            }
        }
        let result = action();
        {
            let mut operations = self.operations.lock().unwrap();
            for scope in &scopes {
                operations.remove(scope);
            }
        }
        self.refresh(backend);
        result
    }
}

// ---------------------------------------------------------------------------
// Request dispatch

fn workspace_query_matches(workspace: &Value, query: &str) -> bool {
    let field = |key: &str| workspace.get(key).and_then(Value::as_str).unwrap_or_default();
    field("id") == query || field("name").eq_ignore_ascii_case(query)
}

fn find_workspace(store: &Store, query: &str) -> Result<Value, String> {
    let matches: Vec<Value> = store.array("workspaces").into_iter().filter(|workspace| workspace_query_matches(workspace, query)).collect();
    match matches.len() {
        0 => Err(format!("Unknown workspace: {query}")),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => Err(format!("Ambiguous workspace: {query}")),
    }
}

fn group(store: &Store, query: &str) -> Result<Value, String> {
    let matches: Vec<Value> = store.array("groups").into_iter().filter(|entry| {
        entry.get("id").and_then(Value::as_str) == Some(query)
            || entry.get("name").and_then(Value::as_str).map(|name| name.eq_ignore_ascii_case(query)).unwrap_or(false)
    }).collect();
    match matches.len() {
        0 => Err(format!("Unknown group: {query}")),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => Err(format!("Ambiguous group: {query}")),
    }
}

/// `wsm add --group new-name` creates the group, but an ambiguous name is an error.
fn group_or_create(store: &Store, query: &str) -> Result<Value, String> {
    match group(store, query) {
        Ok(found) => Ok(found),
        Err(error) if error.starts_with("Unknown group") => {
            let mut groups = store.array("groups");
            let created = json!({
                "id": ipc::new_id("group"),
                "name": query.trim(),
                "color": null,
                "order": groups.len()
            });
            groups.push(created.clone());
            store.set("groups", json!(groups));
            Ok(created)
        }
        Err(error) => Err(error),
    }
}

/// Paths compare the way the app compares them: separators normalized, and
/// case-insensitive only where the filesystem is.
fn comparable_path(value: &str) -> String {
    let trimmed = value.trim_end_matches(['/', '\\']).replace('\\', "/");
    if cfg!(target_os = "windows") { trimmed.to_lowercase() } else { trimmed }
}

/// The registered workspace (or one of its worktrees) that contains `path`,
/// deepest checkout first.
fn owning_workspace(store: &Store, path: &str) -> Option<Value> {
    let target = comparable_path(path);
    store
        .array("workspaces")
        .into_iter()
        .flat_map(|workspace| {
            let mut checkouts: Vec<String> = vec![workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default().to_string()];
            checkouts.extend(workspace.get("gitWorktrees").and_then(Value::as_array).cloned().unwrap_or_default().into_iter().filter_map(|tree| tree.get("path").and_then(Value::as_str).map(str::to_string)));
            checkouts.into_iter().map(move |checkout| (workspace.clone(), checkout))
        })
        .filter(|(_, checkout)| {
            let checkout = comparable_path(checkout);
            !checkout.is_empty() && (target == checkout || target.starts_with(&format!("{checkout}/")))
        })
        .max_by_key(|(_, checkout)| comparable_path(checkout).len())
        .map(|(workspace, _)| workspace)
}

fn command_matches(command: &Value, query: &str) -> bool {
    let id = command.get("id").and_then(Value::as_str).unwrap_or_default();
    let title = command.get("title").and_then(Value::as_str).unwrap_or_default();
    let name = command.get("name").and_then(Value::as_str).unwrap_or_default();
    id == query || title.eq_ignore_ascii_case(query) || name.eq_ignore_ascii_case(query)
}

/// `wsm run <command-id>` may omit the workspace: find the one that owns it.
fn workspace_for_command(store: &Store, query: &str) -> Result<Value, String> {
    let matches: Vec<Value> = store
        .array("workspaces")
        .into_iter()
        .filter(|workspace| {
            crate::commands::list_commands(workspace)
                .get("groups")
                .and_then(Value::as_array)
                .map(|groups| groups.iter().any(|group| {
                    group.get("commands").and_then(Value::as_array).map(|commands| commands.iter().any(|command| command_matches(command, query))).unwrap_or(false)
                }))
                .unwrap_or(false)
        })
        .collect();
    match matches.len() {
        0 => Err(format!("Unknown command: {query}")),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => Err(format!("Ambiguous command: {query}")),
    }
}

fn workspace_for_request(store: &Store, request: &Value, query: &str) -> Result<Value, String> {
    match request.get("workspace").and_then(Value::as_str) {
        Some(workspace) => find_workspace(store, workspace),
        None => workspace_for_command(store, query),
    }
}

fn scope_of(workspace: &Value) -> String {
    match workspace.get("groupId").and_then(Value::as_str) {
        Some(group) => format!("group:{group}"),
        None => format!("workspace:{}", workspace.get("id").and_then(Value::as_str).unwrap_or_default()),
    }
}

fn scopes_for(store: &Store, workspace_ids: &[String]) -> Vec<String> {
    workspace_ids
        .iter()
        .filter_map(|id| store.array("workspaces").into_iter().find(|workspace| workspace.get("id").and_then(Value::as_str) == Some(id.as_str())))
        .map(|workspace| scope_of(&workspace))
        .collect()
}

fn selected_workspace_ids(store: &Store, request: &Value) -> Result<Vec<String>, String> {
    let workspace = request.get("workspace").and_then(Value::as_str);
    let group_query = request.get("group").and_then(Value::as_str);
    if workspace.is_some() && group_query.is_some() {
        return Err("Choose either --workspace or --group.".into());
    }
    if let Some(query) = workspace {
        return Ok(vec![find_workspace(store, query)?.get("id").and_then(Value::as_str).unwrap_or_default().to_string()]);
    }
    if let Some(query) = group_query {
        let id = group(store, query)?.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        return Ok(store.array("workspaces").into_iter().filter(|workspace| workspace.get("groupId").and_then(Value::as_str) == Some(id.as_str())).filter_map(|workspace| workspace.get("id").and_then(Value::as_str).map(str::to_string)).collect());
    }
    Err("Select --workspace or --group.".into())
}

fn select_workspace(store: &Store, workspace: &Value) {
    let mut ui = store.get("ui");
    if !ui.is_object() {
        ui = crate::store::default_ui();
    }
    ui["selectedWorkspaceId"] = workspace.get("id").cloned().unwrap_or(Value::Null);
    ui["selectedGroupId"] = workspace.get("groupId").cloned().unwrap_or(json!("all"));
    store.set("ui", ui);
}

fn focus_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Find a stored command by id, title or name and run it through the shared
/// command pipeline.
fn run_stored(app: &AppHandle, backend: &ipc::Backend, workspace: &Value, query: &str, worktree: Option<&str>) -> Result<Value, String> {
    let list = crate::commands::list_commands(workspace);
    let mut matches: Vec<Value> = Vec::new();
    for group in list.get("groups").and_then(Value::as_array).cloned().unwrap_or_default() {
        for command in group.get("commands").and_then(Value::as_array).cloned().unwrap_or_default() {
            let id = command.get("id").and_then(Value::as_str).unwrap_or_default();
            let title = command.get("title").and_then(Value::as_str).unwrap_or_default();
            let name = command.get("name").and_then(Value::as_str).unwrap_or_default();
            if id == query || title.eq_ignore_ascii_case(query) || name.eq_ignore_ascii_case(query) {
                matches.push(command);
            }
        }
    }
    let command = match matches.len() {
        0 => return Err(format!("Unknown command: {query}")),
        1 => matches.remove(0),
        _ => return Err(format!("Ambiguous command: {query}")),
    };
    let id = command.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    ipc::run_command(app, backend, &id, worktree)
}

fn quote_argv(argv: &[String]) -> String {
    if argv.len() == 1 {
        return argv[0].clone();
    }
    if cfg!(target_os = "windows") {
        argv.iter().map(|arg| if arg.contains(' ') { format!("\"{}\"", arg.replace('"', "\"\"")) } else { arg.clone() }).collect::<Vec<_>>().join(" ")
    } else {
        argv.iter().map(|arg| format!("'{}'", arg.replace('\'', "'\\''"))).collect::<Vec<_>>().join(" ")
    }
}

fn start_custom(app: &AppHandle, backend: &ipc::Backend, leases: &LeaseManager, request: &Value) -> Result<Value, String> {
    let cwd = request.get("cwd").and_then(Value::as_str).ok_or("A workspace path is required.")?;
    let cwd = std::fs::canonicalize(cwd).map_err(|error| format!("cwd must be a directory: {error}"))?;
    if !cwd.is_dir() {
        return Err("cwd must be a directory.".into());
    }
    let cwd_text = cwd.to_string_lossy().to_string();
    let argv: Vec<String> = request.get("argv").and_then(Value::as_array).map(|argv| argv.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    if argv.is_empty() {
        return Err("Pass a command after --.".into());
    }
    let workspace = owning_workspace(&backend.store, &cwd_text).unwrap_or_else(|| {
        let scanned = crate::scan::scan_workspace(&cwd_text, None);
        ipc::upsert_workspace(&backend.store, scanned)
    });
    let workspace_id = workspace.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    let scopes = vec![scope_of(&workspace)];
    leases.control(backend, &scopes, request.get("leaseId").and_then(Value::as_str), || {
        let shell_line = quote_argv(&argv);
        let title = request.get("label").and_then(Value::as_str).unwrap_or(&shell_line).to_string();
        let session_id = ipc::new_id("session");
        let created = ipc::now_ms() as u64;
        let session = json!({
            "id": session_id,
            "projectId": null,
            "workspaceId": workspace_id,
            "commandId": format!("{workspace_id}::custom::{session_id}"),
            "title": title,
            "pinned": false,
            "workspacePaused": false,
            "worktreePath": cwd_text,
            "cwd": cwd_text,
            "shellLine": shell_line,
            "pythonEnvironment": null,
            "status": "running",
            "createdAt": created,
            "updatedAt": created,
            "exitCode": null,
            "buffer": "",
            "restorable": true
        });
        backend.store.push_entry("terminals", session.clone());
        let run_token = ipc::begin_run(&backend.store, &session_id);
        let step = json!({ "shellLine": session["shellLine"], "cwd": session["cwd"], "pythonEnvironment": Value::Null });
        ipc::spawn_step(app, &backend.pty, &backend.store, &session_id, &step, None, &run_token)?;
        select_workspace(&backend.store, &workspace);
        Ok(json!({ "sessionId": session_id }))
    })
}

/// The CLI's RunCommandResult shape, built from the stored console session.
fn run_result(session: &Value, timed_out: bool) -> Value {
    let exit_code = session.get("exitCode").and_then(Value::as_i64).unwrap_or(if timed_out { 124 } else { 1 });
    json!({
        "commandId": session.get("commandId").cloned().unwrap_or(Value::Null),
        "title": session.get("title").cloned().unwrap_or(Value::Null),
        "longRunning": false,
        "timedOut": timed_out,
        "exitCode": if timed_out { 124 } else { exit_code },
        "steps": [{
            "title": session.get("title").cloned().unwrap_or(Value::Null),
            "cwd": session.get("cwd").cloned().unwrap_or(Value::Null),
            "shellLine": session.get("shellLine").cloned().unwrap_or(Value::Null),
            "exitCode": if timed_out { 124 } else { exit_code },
            "output": session.get("buffer").cloned().unwrap_or(json!("")),
            "timedOut": timed_out
        }]
    })
}

/// Wait for a console started by `wsm run` to finish (the CLI expects the
/// exit code and output, unlike `wsm start`).
fn wait_for_session(store: &Store, pty: &crate::pty::PtyManager, session_id: &str, timeout_ms: u64) -> Result<Value, String> {
    let deadline = now_ms() + timeout_ms;
    loop {
        let session = store
            .array("terminals")
            .into_iter()
            .find(|session| session.get("id").and_then(Value::as_str) == Some(session_id))
            .ok_or("The console disappeared before it finished.")?;
        if session.get("status").and_then(Value::as_str) != Some("running") {
            return Ok(run_result(&session, false));
        }
        if now_ms() >= deadline {
            let _ = pty.kill(session_id);
            let _ = store.update_entry("terminals", session_id, |entry| {
                entry["status"] = json!("stopped");
                entry["exitCode"] = json!(124);
            });
            let session = store.array("terminals").into_iter().find(|session| session.get("id").and_then(Value::as_str) == Some(session_id)).unwrap_or(session);
            return Ok(run_result(&session, true));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn dispatch(app: &AppHandle, backend: &ipc::Backend, leases: &LeaseManager, request: &Value) -> Result<Value, String> {
    let action = request.get("action").and_then(Value::as_str).unwrap_or_default();
    let changed = |session: Option<&str>| {
        let _ = app.emit("app:changed", json!({ "sessionId": session }));
    };
    match action {
        "ping" => Ok(json!({ "running": true })),
        "sessions" => {
            let ids: Option<Vec<String>> = if request.get("workspace").is_some() || request.get("group").is_some() {
                Some(selected_workspace_ids(&backend.store, request)?)
            } else { None };
            let running = request.get("running").and_then(Value::as_bool).unwrap_or(false);
            Ok(json!(ipc::terminal_sessions(&backend.store).into_iter().filter(|session| {
                let workspace = session.get("workspaceId").and_then(Value::as_str).unwrap_or_default();
                (ids.as_ref().map(|ids| ids.iter().any(|id| id == workspace)).unwrap_or(true))
                    && (!running || session.get("status").and_then(Value::as_str) == Some("running"))
            }).map(|mut session| {
                if let Some(object) = session.as_object_mut() { object.remove("buffer"); }
                session
            }).collect::<Vec<_>>()))
        }
        "output" => {
            let id = request.get("sessionId").and_then(Value::as_str).ok_or("Unknown session.")?;
            let session = backend.store.array("terminals").into_iter().find(|session| session.get("id").and_then(Value::as_str) == Some(id)).ok_or("Unknown session.")?;
            let limit = request.get("limitKb").and_then(Value::as_u64).unwrap_or(16).clamp(1, 256) as usize;
            let buffer = session.get("buffer").and_then(Value::as_str).unwrap_or_default();
            let mut bytes = buffer.as_bytes();
            if bytes.len() > limit * 1024 { bytes = &bytes[bytes.len() - limit * 1024..]; }
            Ok(json!({ "sessionId": id, "output": String::from_utf8_lossy(bytes) }))
        }
        "focus" => {
            let workspace = if let Some(query) = request.get("workspace").and_then(Value::as_str) {
                Some(find_workspace(&backend.store, query)?)
            } else if let Some(session_id) = request.get("sessionId").and_then(Value::as_str) {
                let session = backend.store.array("terminals").into_iter().find(|session| session.get("id").and_then(Value::as_str) == Some(session_id)).ok_or("Unknown session.")?;
                let workspace = session.get("workspaceId").and_then(Value::as_str).unwrap_or_default();
                Some(find_workspace(&backend.store, workspace)?)
            } else { None };
            if let Some(workspace) = workspace { select_workspace(&backend.store, &workspace); }
            focus_window(app);
            changed(request.get("sessionId").and_then(Value::as_str));
            Ok(json!({ "focused": true }))
        }
        "add" => {
            let cwd = request.get("cwd").and_then(Value::as_str).ok_or("A workspace path is required.")?;
            let root = std::fs::canonicalize(cwd).map_err(|error| error.to_string())?;
            if !root.is_dir() {
                return Err("Workspace path must be a directory.".into());
            }
            let root = root.to_string_lossy().to_string();
            let existing = backend.store.array("workspaces").into_iter().find(|workspace| comparable_path(workspace.get("rootPath").and_then(Value::as_str).unwrap_or_default()) == comparable_path(&root));
            let group_id = request.get("group").and_then(Value::as_str).map(|query| {
                group_or_create(&backend.store, query).map(|entry| entry.get("id").cloned().unwrap_or(Value::Null))
            }).transpose()?.or_else(|| existing.as_ref().and_then(|workspace| workspace.get("groupId").cloned()));
            let scanned = crate::scan::scan_workspace(&root, group_id.as_ref().and_then(Value::as_str));
            let mut workspace = scanned;
            workspace["groupId"] = group_id.unwrap_or(Value::Null);
            if let Some(name) = request.get("name").and_then(Value::as_str) {
                workspace["name"] = json!(name);
                workspace["nameOverride"] = json!(name);
            }
            let workspace = match existing {
                Some(existing) => ipc::merge_scanned(existing, workspace),
                None => workspace,
            };
            let workspace = ipc::upsert_workspace(&backend.store, workspace);
            select_workspace(&backend.store, &workspace);
            changed(None);
            Ok(workspace)
        }
        "start" => {
            let result = if request.get("cwd").and_then(Value::as_str).is_some() {
                start_custom(app, backend, leases, request)?
            } else {
                let query = request.get("command").and_then(Value::as_str).ok_or("A stored command is required.")?;
                let workspace = workspace_for_request(&backend.store, request, query)?;
                let scopes = vec![scope_of(&workspace)];
                let session = leases.control(backend, &scopes, request.get("leaseId").and_then(Value::as_str),
                    || run_stored(app, backend, &workspace, query, request.get("worktree").and_then(Value::as_str)))?;
                select_workspace(&backend.store, &workspace);
                json!({ "sessionId": session.get("id") })
            };
            changed(result.get("sessionId").and_then(Value::as_str));
            Ok(result)
        }
        "run" => {
            let query = request.get("command").and_then(Value::as_str).ok_or("A stored command is required.")?;
            let workspace = workspace_for_request(&backend.store, request, query)?;
            let scopes = vec![scope_of(&workspace)];
            let timeout_ms = request.get("timeoutMs").and_then(Value::as_u64).unwrap_or(120_000);
            leases.control(backend, &scopes, request.get("leaseId").and_then(Value::as_str), || {
                let session = run_stored(app, backend, &workspace, query, request.get("worktree").and_then(Value::as_str))?;
                let id = session.get("id").and_then(Value::as_str).unwrap_or_default();
                wait_for_session(&backend.store, &backend.pty, id, timeout_ms)
            })
        }
        "stop" => {
            if let Some(session_id) = request.get("sessionId").and_then(Value::as_str) {
                if request.get("workspace").is_some() || request.get("group").is_some() {
                    return Err("Choose a session or a workspace/group.".into());
                }
                let session = backend.store.array("terminals").into_iter().find(|session| session.get("id").and_then(Value::as_str) == Some(session_id)).ok_or("Unknown session.")?;
                let workspace_id = session.get("workspaceId").and_then(Value::as_str).ok_or("Unknown workspace for session.")?;
                let workspace = find_workspace(&backend.store, workspace_id)?;
                let scopes = vec![scope_of(&workspace)];
                leases.control(backend, &scopes, request.get("leaseId").and_then(Value::as_str), || {
                    if backend.pty.is_live(session_id) {
                        let _ = backend.pty.kill(session_id);
                    }
                    backend.store.update_entry("terminals", session_id, |entry| entry["status"] = json!("stopped"));
                    Ok(())
                })?;
                changed(Some(session_id));
                return Ok(json!({ "stopped": true }));
            }
            let ids = selected_workspace_ids(&backend.store, request)?;
            let scopes = scopes_for(&backend.store, &ids);
            leases.control(backend, &scopes, request.get("leaseId").and_then(Value::as_str), || {
                for id in &ids {
                    ipc::stop_workspace(backend, id);
                }
                Ok(json!({ "stopped": true }))
            })?;
            changed(None);
            Ok(json!({ "stopped": true }))
        }
        "pause" | "resume" => {
            let ids = selected_workspace_ids(&backend.store, request)?;
            let scopes = scopes_for(&backend.store, &ids);
            let sessions = leases.control(backend, &scopes, request.get("leaseId").and_then(Value::as_str), || {
                let mut sessions = Vec::new();
                for id in &ids {
                    if action == "pause" {
                        sessions.extend(ipc::pause_workspace(backend, id));
                    } else {
                        let result = ipc::resume_workspace(app, backend, id)?;
                        sessions.extend(result.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default());
                    }
                }
                Ok(sessions)
            })?;
            changed(None);
            Ok(json!(sessions))
        }
        "kill-all" => {
            let mut scopes: Vec<String> = backend.store.array("workspaces").iter().map(scope_of).collect();
            scopes.extend(backend.store.array("groups").iter().filter_map(|group| group.get("id").and_then(Value::as_str).map(|id| format!("group:{id}"))));
            leases.control(backend, &scopes, request.get("leaseId").and_then(Value::as_str), || {
                for session in backend.store.array("terminals") {
                    if let Some(id) = session.get("id").and_then(Value::as_str) {
                        let _ = backend.pty.kill(id);
                    }
                }
                Ok(json!({ "stopped": true }))
            })?;
            changed(None);
            Ok(json!({ "stopped": true }))
        }
        "acquire" => {
            let scope = if let Some(query) = request.get("group").and_then(Value::as_str) {
                let id = group(&backend.store, query)?.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
                format!("group:{id}")
            } else {
                let ids = selected_workspace_ids(&backend.store, request)?;
                let first = ids.first().ok_or("Select --workspace or --group.")?;
                scope_of(&find_workspace(&backend.store, first)?)
            };
            let workspace_ids: Vec<String> = backend.store.array("workspaces").into_iter().filter(|workspace| scope_of(workspace) == scope).filter_map(|workspace| workspace.get("id").and_then(Value::as_str).map(str::to_string)).collect();
            let lease_ms = request.get("leaseMs").and_then(Value::as_u64).ok_or("leaseMs is required.")?;
            leases.acquire(backend, scope, workspace_ids, lease_ms, request.get("label").and_then(Value::as_str).map(str::to_string))
        }
        "lease-status" => leases.status(backend, request.get("leaseId").and_then(Value::as_str).ok_or("A lease ID is required.")?),
        "renew" => leases.renew(backend, request.get("leaseId").and_then(Value::as_str).ok_or("A lease ID is required.")?, request.get("leaseMs").and_then(Value::as_u64)),
        "release" => leases.release(backend, request.get("leaseId").and_then(Value::as_str).ok_or("A lease ID is required.")?),
        other => Err(format!("Unknown app action: {other}")),
    }
}

fn handle_connection(
    stream: TcpStream,
    app: &AppHandle,
    backend: &ipc::Backend,
    leases: &LeaseManager,
    queue: &Mutex<()>,
    token: &str,
    store_path: &Path,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(TIMEOUT_MS)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(TIMEOUT_MS)));
    let mut reader = std::io::BufReader::new(stream.try_clone().expect("clone stream"));
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let newline = loop {
        match reader.read(&mut chunk) {
            Ok(0) => break None,
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.len() > MAX_REQUEST_BYTES {
                    respond(stream, Err("Request exceeds 64 KiB.".to_string()));
                    return;
                }
                if let Some(index) = buffer.iter().position(|byte| *byte == b'\n') {
                    break Some(index);
                }
            }
            Err(_) => return,
        }
    };
    let Some(newline) = newline else { return };
    if !buffer[newline + 1..].iter().all(|byte| byte.is_ascii_whitespace()) {
        respond(stream, Err("One request per connection is allowed.".to_string()));
        return;
    }
    let payload: Value = match serde_json::from_slice(&buffer[..newline]) {
        Ok(payload) => payload,
        Err(_) => {
            respond(stream, Err("Invalid request.".to_string()));
            return;
        }
    };
    let sent_token = payload.get("token").and_then(Value::as_str).unwrap_or_default();
    if !constant_time_equal(sent_token.as_bytes(), token.as_bytes()) {
        respond(stream, Err("Invalid token.".to_string()));
        return;
    }
    let sent_store = payload.get("storePath").and_then(Value::as_str).unwrap_or_default();
    if sent_store.is_empty() || !same_store_path(Path::new(sent_store), store_path) {
        respond(stream, Err("Running Workspace Manager uses a different store.".to_string()));
        return;
    }
    let Some(request) = payload.get("request").cloned() else {
        respond(stream, Err("Invalid request.".to_string()));
        return;
    };
    if request.get("action").and_then(Value::as_str).is_none() {
        respond(stream, Err("Invalid request.".to_string()));
        return;
    }
    let concurrent = matches!(request.get("action").and_then(Value::as_str), Some("run" | "lease-status" | "renew" | "release" | "ping"));
    let result = if concurrent {
        dispatch(app, backend, leases, &request)
    } else {
        let _guard = queue.lock().unwrap();
        dispatch(app, backend, leases, &request)
    };
    respond(stream, result);
}

fn respond(mut stream: TcpStream, result: Result<Value, String>) {
    let response = match result {
        Ok(value) => json!({ "ok": true, "result": value }),
        Err(error) => json!({ "ok": false, "error": error }),
    };
    let _ = stream.write_all(format!("{response}\n").as_bytes());
    let _ = stream.flush();
}

pub struct CliServer {
    endpoint_path: PathBuf,
    token: String,
}

impl CliServer {
    pub fn close(&self) {
        if let Ok(raw) = std::fs::read_to_string(&self.endpoint_path) {
            if let Ok(current) = serde_json::from_str::<Value>(&raw) {
                if current.get("token").and_then(Value::as_str) == Some(self.token.as_str()) {
                    let _ = std::fs::remove_file(&self.endpoint_path);
                }
            }
        }
    }
}

/// Bind 127.0.0.1:0, write cli.json next to the store and serve requests.
pub fn start(app: AppHandle, backend: ipc::Backend) -> Result<CliServer, String> {
    let store_path = canonical_store_path(&backend.store.path());
    let endpoint_path = store_path.parent().ok_or("The store has no folder.")?.join("cli.json");
    let token = random_token();
    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|error| format!("Unable to bind the app CLI endpoint: {error}"))?;
    let port = listener.local_addr().map_err(|error| error.to_string())?.port();
    write_endpoint(&endpoint_path, port, &token, &store_path)?;

    let leases = Arc::new(LeaseManager::new());
    let timer_leases = Arc::clone(&leases);
    let timer_backend = backend.clone();
    thread::spawn(move || loop {
        thread::sleep(Duration::from_millis(1000));
        timer_leases.refresh(&timer_backend);
    });

    let server_token = token.clone();
    let queue = Arc::new(Mutex::new(()));
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let app = app.clone();
            let backend = backend.clone();
            let leases = Arc::clone(&leases);
            let queue = Arc::clone(&queue);
            let token = server_token.clone();
            let store_path = store_path.clone();
            thread::spawn(move || handle_connection(stream, &app, &backend, &leases, &queue, &token, &store_path));
        }
    });
    Ok(CliServer { endpoint_path, token })
}
