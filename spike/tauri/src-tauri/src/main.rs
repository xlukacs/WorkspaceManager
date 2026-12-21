mod pty;

use pty::PtyManager;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};

#[derive(Clone, Serialize)]
struct PtyOutput {
    id: String,
    chunk: String,
}

#[derive(Clone, Serialize)]
struct PtyExit {
    id: String,
    code: i32,
}

#[tauri::command]
fn pty_spawn(
    app: AppHandle,
    manager: State<'_, PtyManager>,
    shell: String,
    cwd: String,
    cols: u16,
    rows: u16,
    env: Option<HashMap<String, String>>,
) -> Result<String, String> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let id = format!("pty-{}", COUNTER.fetch_add(1, Ordering::Relaxed));
    let env: Vec<(String, String)> = env.unwrap_or_default().into_iter().collect();

    let output_app = app.clone();
    let on_output = Arc::new(move |id: &str, chunk: &str| {
        let _ = output_app.emit("pty://output", PtyOutput { id: id.to_string(), chunk: chunk.to_string() });
    });
    let exit_app = app.clone();
    let on_exit = Arc::new(move |id: &str, code: i32| {
        let _ = exit_app.emit("pty://exit", PtyExit { id: id.to_string(), code });
    });

    manager.spawn(
        pty::SpawnOptions { id: &id, shell: &shell, args: &["--norc", "-i"], cwd: &cwd, cols, rows, env: &env },
        on_output,
        on_exit,
    )?;
    Ok(id)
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
    tauri::Builder::default()
        .manage(PtyManager::default())
        .invoke_handler(tauri::generate_handler![pty_spawn, pty_write, pty_resize, pty_kill])
        .run(tauri::generate_context!())
        .expect("error while running the spike app");
}
