mod commands;
mod git;
mod ipc;
mod pty;
mod scan;
mod store;

use ipc::Backend;
use pty::PtyManager;
use serde_json::Value;
use std::sync::Arc;
use store::Store;
use tauri::{AppHandle, State};

/// Folder picking needs the UI thread, so this command is async and the
/// dialog resolves the import arguments before dispatch.
async fn pick_folders(app: &AppHandle, multiple: bool) -> Vec<String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    if multiple {
        app.dialog().file().pick_folders(move |paths| {
            let _ = tx.send(paths);
        });
    } else {
        app.dialog().file().pick_folder(move |path| {
            let _ = tx.send(path.map(|path| vec![path]));
        });
    }
    rx.await
        .ok()
        .flatten()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|path| path.into_path().ok())
        .map(|path| path.to_string_lossy().to_string())
        .collect()
}

#[tauri::command]
async fn ipc(app: AppHandle, backend: State<'_, Backend>, channel: String, args: Option<Vec<Value>>) -> Result<Value, String> {
    let mut args = args.unwrap_or_default();
    if channel == "workspaces.importCandidates" {
        let mode = args.first().and_then(|input| input.get("mode")).and_then(Value::as_str).unwrap_or("paths").to_string();
        if mode != "paths" {
            let picked = pick_folders(&app, mode == "folders").await;
            // Parent mode lists the chosen folder's children, like findCandidatesInParent.
            let paths = if mode == "parent" {
                picked
                    .first()
                    .map(|parent| {
                        std::fs::read_dir(parent)
                            .map(|entries| entries.flatten().filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false)).map(|entry| entry.path().to_string_lossy().to_string()).collect::<Vec<_>>())
                            .unwrap_or_default()
                    })
                    .unwrap_or_default()
            } else {
                picked
            };
            args = vec![serde_json::json!({ "mode": "paths", "paths": paths })];
        }
    }
    ipc::dispatch(&app, &backend, &channel, &args)
}

#[tauri::command]
fn pty_spawn(app: AppHandle, manager: State<'_, PtyManager>, id: String, shell: String, cwd: String, cols: u16, rows: u16) -> Result<(), String> {
    use tauri::Emitter;
    let env: Vec<(String, String)> = vec![("TERM".into(), "xterm-256color".into())];
    let output_app = app.clone();
    let exit_app = app.clone();
    manager.spawn(
        pty::SpawnOptions { id: &id, shell: &shell, args: vec!["--norc".into(), "-i".into()], cwd: &cwd, cols, rows, env: &env },
        Arc::new(move |id: &str, chunk: &str| {
            let _ = output_app.emit("pty://output", serde_json::json!({ "id": id, "chunk": chunk }));
        }),
        Arc::new(move |id: &str, code: i32| {
            let _ = exit_app.emit("pty://exit", serde_json::json!({ "id": id, "code": code }));
        }),
    )
    .map(|_| ())
}

#[tauri::command]
fn pty_write(manager: State<'_, PtyManager>, id: String, data: String) -> Result<(), String> {
    manager.write(&id, &data)
}

#[tauri::command]
fn pty_resize(manager: State<'_, PtyManager>, id: String, cols: u16, rows: u16) -> Result<(), String> {
    manager.resize(&id, cols, rows)
}

#[tauri::command]
fn pty_kill(manager: State<'_, PtyManager>, id: String) -> Result<(), String> {
    manager.kill(&id)
}

static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn main() {
    START.get_or_init(std::time::Instant::now);
    // WebKitGTK spends ~700 ms initializing its DMABUF renderer here (measured:
    // 945 ms -> 256 ms to page finished). Hardware compositing is a poor trade
    // for that on Linux, where the app already falls back to the DOM renderer.
    // Set the variable yourself to opt out.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    let store = Store::load().unwrap_or_else(|error| {
        eprintln!("[spike] {error}; starting with an empty store");
        Store::empty()
    });
    let backend = Backend { store: Arc::new(store), pty: PtyManager::default() };
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(backend)
        .invoke_handler(tauri::generate_handler![ipc, pty_spawn, pty_write, pty_resize, pty_kill])
        .on_page_load(|_webview, payload| {
            // Env-gated so normal runs stay quiet.
            let event = match payload.event() {
                tauri::webview::PageLoadEvent::Started => "started",
                tauri::webview::PageLoadEvent::Finished => "finished",
            };
            if std::env::var("WSM_SPIKE_TIMING").is_ok() {
                let elapsed = START.get().map(|start| start.elapsed().as_millis()).unwrap_or(0);
                println!("[timing] page {event} at {elapsed} ms");
            }
        })
        .setup(|app| {
            // Automation hook: run JS in the window after it loads.
            if let Ok(script) = std::env::var("WSM_SPIKE_EVAL") {
                use tauri::Manager;
                let handle = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(4));
                    if let Some(window) = handle.get_webview_window("main") {
                        let _ = window.eval(&script);
                    }
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running the spike app");
}
