mod buffer;
mod cli_server;
mod commands;
mod git;
mod ipc;
mod pty;
mod scan;
mod shell;
mod store;
mod updater;
mod workspaces;

use ipc::Backend;
use pty::PtyManager;
use serde_json::Value;
use std::sync::Arc;
use store::Store;
use tauri::{AppHandle, Manager, State};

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

async fn pick_certificate(app: &AppHandle) -> Option<String> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("Certificates", &["pem", "crt", "cer"])
        .pick_file(move |path| {
            let _ = tx.send(path);
        });
    rx.await.ok().flatten().and_then(|path| path.into_path().ok()).map(|path| path.to_string_lossy().to_string())
}

#[tauri::command]
async fn ipc(app: AppHandle, backend: State<'_, Backend>, updater: State<'_, Arc<updater::Updater>>, channel: String, args: Option<Vec<Value>>) -> Result<Value, String> {
    let mut args = args.unwrap_or_default();
    if channel.starts_with("updates.") {
        return updater.dispatch(&channel, &args).await;
    }
    match channel.as_str() {
        "workspaces.importCandidates" => {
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
        "settings.pickNodeCaCertificate" => {
            return Ok(pick_certificate(&app).await.map(Value::String).unwrap_or(Value::Null));
        }
        _ => {}
    }
    ipc::dispatch(&app, &backend, &channel, &args)
}

#[tauri::command]
fn pty_spawn(app: AppHandle, manager: State<'_, PtyManager>, id: String, shell: String, cwd: String, cols: u16, rows: u16) -> Result<(), String> {
    use tauri::Emitter;
    let backend = app.state::<Backend>();
    let settings = backend.store.get("settings");
    let preferred = settings.get("preferredShell").and_then(Value::as_str).unwrap_or(crate::store::default_shell());
    let invocation = crate::shell::interactive_invocation(preferred);
    let env = crate::shell::build_env(None, settings.get("nodeCaCertificate").and_then(Value::as_str), true);
    let _ = shell;
    let output_app = app.clone();
    let exit_app = app.clone();
    manager.spawn(
        pty::SpawnOptions { id: &id, shell: &invocation.shell, args: invocation.args, cwd: &cwd, cols, rows, env: &env, env_remove: &[] },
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

/// Put the window back where it was, unless that monitor is gone.
fn restore_window_state(window: &tauri::WebviewWindow, store: &Store) {
    let Some(bounds) = store::read_window_bounds(store) else { return };
    let number = |key: &str| bounds.get(key).and_then(Value::as_f64);
    let width = number("width").unwrap_or(1560.0);
    let height = number("height").unwrap_or(980.0);
    let scale = window.scale_factor().unwrap_or(1.0);
    if let (Some(x), Some(y)) = (number("x"), number("y")) {
        let visible = window.available_monitors().map(|monitors| {
            monitors.iter().any(|monitor| {
                let position = monitor.position();
                let size = monitor.size();
                let left = position.x as f64 / scale;
                let top = position.y as f64 / scale;
                let right = left + size.width as f64 / scale;
                let bottom = top + size.height as f64 / scale;
                x < right && x + width > left && y < bottom && y + height > top
            })
        }).unwrap_or(true);
        if visible {
            let _ = window.set_position(tauri::LogicalPosition::new(x, y));
        }
    }
    let _ = window.set_size(tauri::LogicalSize::new(width.max(1200.0), height.max(760.0)));
    if bounds.get("isMaximized").and_then(Value::as_bool).unwrap_or(false) {
        let _ = window.maximize();
    }
}

fn persist_window_state(window: &tauri::WebviewWindow, store: &Store) {
    let is_maximized = window.is_maximized().unwrap_or(false);
    if is_maximized {
        // Keep the normal bounds so unmaximizing after a restart is sane.
        if let Some(mut bounds) = store::read_window_bounds(store) {
            bounds["isMaximized"] = serde_json::json!(true);
            store::write_window_bounds(store, bounds);
            return;
        }
    }
    let size = window.inner_size().unwrap_or_default();
    let position = window.outer_position().unwrap_or_default();
    let scale = window.scale_factor().unwrap_or(1.0);
    store::write_window_bounds(store, serde_json::json!({
        "x": position.x as f64 / scale,
        "y": position.y as f64 / scale,
        "width": size.width as f64 / scale,
        "height": size.height as f64 / scale,
        "isMaximized": is_maximized
    }));
}

fn main() {
    // WebKitGTK spends ~700 ms initializing its DMABUF renderer here (measured:
    // 945 ms -> 256 ms to page finished). Hardware compositing is a poor trade
    // for that on Linux, where the app already falls back to the DOM renderer.
    // Set the variable yourself to opt out.
    #[cfg(target_os = "linux")]
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    let store = std::sync::Arc::new(Store::load().unwrap_or_else(|error| {
        eprintln!("[app] {error}; starting with an empty store");
        Store::empty()
    }));
    let backend = Backend { store: store.clone(), pty: PtyManager::default() };
    let pty_state = backend.pty.clone();
    let shutdown_backend = backend.clone();
    let setup_backend = backend.clone();
    let window_store = store.clone();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .manage(pty_state)
        .manage(backend)
        .invoke_handler(tauri::generate_handler![ipc, pty_spawn, pty_write, pty_resize, pty_kill])
        .setup(move |app| {
            // GitHub release checks every 15 minutes; downloads and installs
            // stay user-initiated, with a second confirmation before restart.
            let updater = Arc::new(updater::Updater::new(app.handle()));
            // Packaged builds check in the background; dev builds keep the
            // manual "Check for updates" so testing never installs over a dev run.
            if !cfg!(debug_assertions) {
                updater.start();
            }
            app.manage(updater);
            let server = cli_server::start(app.handle().clone(), setup_backend.clone())
                .map_err(|error| -> Box<dyn std::error::Error> { error.into() })?;
            app.manage(server);
            if let Some(window) = app.get_webview_window("main") {
                restore_window_state(&window, &window_store);
                // Headless UI check: run JS after load and print the resulting
                // window title, e.g. WSM_EVAL="document.title = document.body.innerText.slice(0, 200)".
                if std::env::var_os("WSM_EVAL").is_some() || std::env::var_os("WSM_REPORT").is_some() {
                    let eval_window = window.clone();
                    std::thread::spawn(move || {
                        let delay = std::env::var("WSM_EVAL_DELAY_MS").ok().and_then(|value| value.parse::<u64>().ok()).unwrap_or(3000);
                        std::thread::sleep(std::time::Duration::from_millis(delay));
                        if let Ok(script) = std::env::var("WSM_EVAL") {
                            if let Err(error) = eval_window.eval(&script) {
                                eprintln!("[eval] {error}");
                            }
                        }
                        std::thread::sleep(std::time::Duration::from_secs(2));
                        if std::env::var_os("WSM_REPORT").is_some() {
                            let url = eval_window.url().map(|url| url.to_string()).unwrap_or_default();
                            println!("[report] title={} url={url}", eval_window.title().unwrap_or_default());
                        }
                    });
                }
                let save_store = window_store.clone();
                let save_window = window.clone();
                window.on_window_event(move |event| {
                    if matches!(event, tauri::WindowEvent::CloseRequested { .. }) {
                        persist_window_state(&save_window, &save_store);
                        save_store.flush();
                    }
                });
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while running the app")
        .run(move |handle, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                if let Some(window) = handle.get_webview_window("main") {
                    persist_window_state(&window, &shutdown_backend.store);
                }
                if let Some(server) = handle.try_state::<cli_server::CliServer>() {
                    server.close();
                }
                shutdown_backend.pty.shutdown();
                shutdown_backend.store.flush();
            }
        });
}
