// One `ipc` command mirrors Electron's ipcMain.handle channels 1:1, so the
// renderer-side adapter stays a thin mapping and ports channel by channel.
use crate::pty::PtyManager;
use crate::store::{default_settings, default_ui, Store};
use serde::Serialize;
use serde_json::{json, Value};
use std::process::Command;
use std::sync::Arc;
use tauri::{AppHandle, Emitter};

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

fn open_with(program: &str, target: &str) -> Result<Value, String> {
    Command::new(program)
        .arg(target)
        .spawn()
        .map(|_| Value::Null)
        .map_err(|error| format!("Could not open {target}: {error}"))
}

fn merge(base: &mut Value, patch: Value) {
    if let (Some(base), Some(patch)) = (base.as_object_mut(), patch.as_object()) {
        for (key, value) in patch {
            base.insert(key.clone(), value.clone());
        }
    }
}

fn terminal_sessions(store: &Store) -> Vec<Value> {
    store
        .array("terminals")
        .into_iter()
        .map(|mut session| {
            // A pty does not survive a restart; the Electron app restores them stopped too.
            if session.get("status").and_then(Value::as_str) == Some("running") {
                session["status"] = json!("stopped");
            }
            session
        })
        .collect()
}

fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or_default()
}

/// Spawn a command line in a session's pty and keep the stored session in sync:
/// output is appended to its buffer, and the exit code and status are recorded.
fn spawn_session(
    app: &AppHandle,
    backend: &Backend,
    session_id: &str,
    shell_line: &str,
    cwd: &str,
    python: Option<&Value>,
) -> Result<(), String> {
    let mut env: Vec<(String, String)> = vec![("TERM".into(), "xterm-256color".into())];
    if let Some(python) = python {
        let scripts = python.get("scriptsPath").and_then(Value::as_str).unwrap_or_default();
        let current = std::env::var("PATH").unwrap_or_default();
        env.push(("PATH".into(), format!("{scripts}:{current}")));
        if let Some(root) = python.get("rootPath").and_then(Value::as_str) {
            env.push(("VIRTUAL_ENV".into(), root.to_string()));
        }
    }

    let output_app = app.clone();
    let output_store = Arc::clone(&backend.store);
    let output_id = session_id.to_string();
    let exit_app = app.clone();
    let exit_store = Arc::clone(&backend.store);
    let exit_id = session_id.to_string();

    backend.pty.spawn(
        crate::pty::SpawnOptions {
            id: session_id,
            shell: "bash",
            args: vec!["-lc".into(), shell_line.to_string()],
            cwd,
            cols: 120,
            rows: 30,
            env: &env,
        },
        Arc::new(move |_id: &str, chunk: &str| {
            let _ = output_store.update_entry("terminals", &output_id, |entry| {
                entry["buffer"] = json!(format!(
                    "{}{}",
                    entry.get("buffer").and_then(Value::as_str).unwrap_or_default(),
                    chunk
                ));
                entry["updatedAt"] = json!(now_ms() as u64);
            });
            let _ = output_app.emit(
                "terminals:output",
                TerminalOutput { session_id: output_id.clone(), chunk: chunk.to_string() },
            );
        }),
        Arc::new(move |_id: &str, code: i32| {
            let _ = exit_store.update_entry("terminals", &exit_id, |entry| {
                entry["status"] = json!(if code == 0 { "exited" } else { "failed" });
                entry["exitCode"] = json!(code);
                entry["updatedAt"] = json!(now_ms() as u64);
            });
            let _ = exit_app.emit("terminals:exit", TerminalExit { session_id: exit_id.clone(), exit_code: code });
        }),
    )?;

    let _ = backend.store.update_entry("terminals", session_id, |entry| {
        entry["status"] = json!("running");
        entry["exitCode"] = Value::Null;
    });
    Ok(())
}

fn start_terminal(app: &AppHandle, backend: &Backend, session_id: &str) -> Result<Value, String> {
    let session = backend
        .store
        .array("terminals")
        .into_iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(session_id))
        .ok_or_else(|| format!("Unknown terminal: {session_id}"))?;
    let shell_line = session.get("shellLine").and_then(Value::as_str).unwrap_or_default().to_string();
    let cwd = session.get("cwd").and_then(Value::as_str).unwrap_or("/").to_string();
    let python = session.get("pythonEnvironment").filter(|value| !value.is_null()).cloned();
    spawn_session(app, backend, session_id, &shell_line, &cwd, python.as_ref())?;
    Ok(backend
        .store
        .array("terminals")
        .into_iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(session_id))
        .unwrap_or(session))
}

/// commands.run / commands.runCustom / docker.run: resolve the plan, create a
/// console session and start its first step.
fn run_command(app: &AppHandle, backend: &Backend, command_id: &str, worktree: Option<&str>) -> Result<Value, String> {
    let workspace_id = command_id.split("::").next().unwrap_or_default();
    let workspace = backend
        .store
        .array("workspaces")
        .into_iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(workspace_id))
        .ok_or_else(|| format!("Unknown command: {command_id}"))?;
    let plan = crate::commands::resolve_run_plan(&workspace, command_id, worktree)?
        .ok_or_else(|| format!("Unable to resolve command: {command_id}"))?;
    if plan.get("kind").and_then(Value::as_str) == Some("chain") {
        return Err("Command chains are not ported to the Tauri spike yet.".to_string());
    }
    let step = plan.get("steps").and_then(Value::as_array).and_then(|steps| steps.first()).cloned().unwrap_or(Value::Null);
    let created = now_ms() as u64;
    let session_id = format!("tauri-session-{created}-{}", created % 10_000);
    let session = json!({
        "id": session_id,
        "projectId": null,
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
    let python = session.get("pythonEnvironment").filter(|value| !value.is_null()).cloned();
    spawn_session(
        app,
        backend,
        &session_id,
        session.get("shellLine").and_then(Value::as_str).unwrap_or_default(),
        session.get("cwd").and_then(Value::as_str).unwrap_or("/"),
        python.as_ref(),
    )?;
    Ok(session)
}

pub fn dispatch(app: &AppHandle, backend: &Backend, channel: &str, args: &[Value]) -> Result<Value, String> {
    let arg = |index: usize| args.get(index).cloned().unwrap_or(Value::Null);
    let arg_str = |index: usize| arg(index).as_str().map(str::to_string).unwrap_or_default();
    let store = &backend.store;

    match channel {
        "settings.get" => {
            let settings = store.get("settings");
            Ok(if settings.is_null() { default_settings() } else { settings })
        }
        "settings.update" => {
            let mut settings = store.get("settings");
            if settings.is_null() {
                settings = default_settings();
            }
            merge(&mut settings, arg(0));
            store.set("settings", settings.clone());
            Ok(settings)
        }
        "settings.platform" => Ok(json!(platform())),
        "ui.get" => {
            let ui = store.get("ui");
            Ok(if ui.is_null() { default_ui() } else { ui })
        }
        "ui.set" => {
            store.set("ui", arg(0));
            Ok(Value::Null)
        }
        "groups.list" => {
            let mut groups = store.array("groups");
            groups.sort_by_key(|group| group.get("order").and_then(Value::as_i64).unwrap_or(0));
            Ok(json!(groups))
        }
        "workspaces.list" => Ok(json!(store.array("workspaces"))),
        "workspaces.getDetails" => Ok(store
            .array("workspaces")
            .into_iter()
            .find(|entry| entry.get("id").and_then(Value::as_str) == Some(arg_str(0).as_str()))
            .unwrap_or(Value::Null)),
        "workspaces.setOpenTarget" => Ok(store
            .update_entry("workspaces", &arg_str(0), |entry| entry["openTarget"] = arg(1))
            .unwrap_or(Value::Null)),
        "workspaces.startupRescan" => Ok(Value::Null),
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

        "terminals.restore" | "terminals.list" => Ok(json!(terminal_sessions(store))),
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
        "terminals.restart" => start_terminal(app, backend, &arg_str(0)),
        "commands.run" => run_command(app, backend, &arg(0).get("commandId").and_then(Value::as_str).unwrap_or_default().to_string(), arg(0).get("worktreePath").and_then(Value::as_str)),
        "docker.run" => run_command(app, backend, &arg(0).get("commandId").and_then(Value::as_str).unwrap_or_default().to_string(), arg(0).get("worktreePath").and_then(Value::as_str)),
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

        "system.openPath" => open_with("xdg-open", &arg_str(0)),
        "system.openExternal" => open_with("xdg-open", &arg_str(0)),
        "system.openInEditor" => open_with("code", &arg_str(0)),
        "system.openInTerminal" => open_with("x-terminal-emulator", &arg_str(0)),
        "system.openWorkspace" => open_with("xdg-open", &arg_str(1)),

        // Headless check: the UI reports what it rendered. Off unless asked.
        "debug.log" => {
            if std::env::var("WSM_SPIKE_REPORT").as_deref() == Ok("1") {
                println!("[renderer] {}", arg_str(0));
            }
            Ok(Value::Null)
        }

        other => Err(format!("Not ported in the Tauri spike: {other}")),
    }
}
