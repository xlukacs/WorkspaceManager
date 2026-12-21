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
    pub store: Store,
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

fn start_terminal(app: &AppHandle, backend: &Backend, session_id: &str) -> Result<Value, String> {
    let session = backend
        .store
        .array("terminals")
        .into_iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(session_id))
        .ok_or_else(|| format!("Unknown terminal: {session_id}"))?;
    let shell_line = session.get("shellLine").and_then(Value::as_str).unwrap_or_default().to_string();
    let cwd = session.get("cwd").and_then(Value::as_str).unwrap_or("/").to_string();
    let env: Vec<(String, String)> = vec![("TERM".into(), "xterm-256color".into())];

    let output_app = app.clone();
    let exit_app = app.clone();
    let exit_id = session_id.to_string();
    backend.pty.spawn(
        crate::pty::SpawnOptions {
            id: session_id,
            shell: "bash",
            args: vec!["-lc".into(), shell_line],
            cwd: &cwd,
            cols: 120,
            rows: 30,
            env: &env,
        },
        Arc::new(move |id: &str, chunk: &str| {
            let _ = output_app.emit(
                "terminals:output",
                TerminalOutput { session_id: id.to_string(), chunk: chunk.to_string() },
            );
        }),
        Arc::new(move |_id: &str, code: i32| {
            let _ = exit_app.emit("terminals:exit", TerminalExit { session_id: exit_id.clone(), exit_code: code });
        }),
    )?;

    Ok(backend
        .store
        .update_entry("terminals", session_id, |entry| {
            entry["status"] = json!("running");
            entry["exitCode"] = Value::Null;
        })
        .unwrap_or(session))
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
        "git.getSummary" => Ok(Value::Null),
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
