mod commands;
mod git;
mod ipc;
mod pty;
mod store;

use ipc::Backend;
use pty::PtyManager;
use serde_json::Value;
use std::sync::Arc;
use store::Store;
use tauri::{AppHandle, State};

#[tauri::command]
fn ipc(app: AppHandle, backend: State<'_, Backend>, channel: String, args: Option<Vec<Value>>) -> Result<Value, String> {
    ipc::dispatch(&app, &backend, &channel, &args.unwrap_or_default())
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

fn main() {
    let backend = Backend { store: Arc::new(Store::load().expect("load workspace store")), pty: PtyManager::default() };
    tauri::Builder::default()
        .manage(backend)
        .invoke_handler(tauri::generate_handler![ipc, pty_spawn, pty_write, pty_resize, pty_kill])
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
