# Tauri 2 spike

A minimal, runnable proof that the WorkspaceManager UI could live in a Tauri 2
shell backed by Rust instead of Electron. It is a spike, not a migration: the
full app still lives in `src/`.

## What it does

- `src-tauri/src/pty.rs`: Rust PTY core mirroring
  `src/main/services/terminalManager.ts` - spawn a shell in a pty, stream
  output, write input, resize, kill. It has no Tauri types, so it is tested
  headless.
- `src-tauri/src/main.rs`: Tauri commands (`pty_spawn`, `pty_write`,
  `pty_resize`, `pty_kill`) that expose the core and emit `pty://output` /
  `pty://exit` events, replacing Electron's `ipcMain.handle` + `webContents.send`.
- `src/main.ts`: xterm.js in the webview, wired to those commands and events.
  In a real migration this is the existing React renderer with a thin
  `workspaceApi` adapter, not new UI code.

## Results measured on this machine (Linux x64)

| Metric | Electron app | Tauri spike |
| --- | --- | --- |
| Installed size | 241 MB unpacked (234 MB runtime) | **8.1 MB** release binary, stripped (12.3 MB unstripped) + system webview |
| App payload | 7.2 MB (`app.asar` + node-pty) | 340 KB frontend embedded in the binary |
| Launch | not measured here | launches and stays running on the live display; no cold-start numbers yet |
| PTY | node-pty | `portable-pty`, 3 tests pass (output + exit code, resize, kill) |

The runtime saving comes from using the OS webview (`WebKitGTK` here,
`WebView2` on Windows, `WKWebView` on macOS) and from Rust having no bundled
JS engine.

## Build and run

```bash
# 1. Frontend (needed before any cargo command: tauri-build embeds dist/)
pnpm exec vite build --config spike/tauri/vite.config.ts

# 2. Rust tests (PTY core, headless)
cd spike/tauri/src-tauri && cargo test

# 3. Run the app (needs a display)
cargo run --release
```

Linux prerequisites (Ubuntu/Debian):
`libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libayatana-appindicator3-dev libxdo-dev libssl-dev build-essential pkg-config`.
Windows uses WebView2 (preinstalled on Windows 11) and the MSVC toolchain.

## What is proven

- `portable-pty` covers the terminal manager's needs on Linux: spawn, stream,
  resize, write, kill, exit codes (3 passing tests).
- Tauri 2 builds on this machine and the app launches with the xterm frontend.
- The binary is ~8 MB stripped vs 241 MB for Electron.

## What is not proven

- **Windows first**: ConPTY behaviour, process-tree kill (Job Objects) and
  Windows console quirks are not exercised here. `processTree.ts` has
  Windows-specific workarounds that a Rust port must re-earn.
- **xterm fidelity across webviews**: WebGL was not tested in WebKitGTK
  (the current Electron app already falls back to the DOM renderer on Linux),
  and nothing ran on WKWebView.
- **Cold start**: no numbers yet.
- **The real UI**: this spike uses a fresh 40-line terminal page, not the
  React app with the full `workspaceApi` surface (62 IPC handlers).
- Fullscreen/macOS polish, packaging, signing, updater.

## Next steps if this is pursued

1. Port the `workspaceApi` preload surface to a Tauri adapter and load the
   existing renderer.
2. Move `src/main` services to Rust behind the same adapter, starting with the
   store, git and scanning (pure logic), then the terminal manager.
3. Measure cold start and terminal throughput (heavy output, many tabs) on
   WebView2, WKWebView and WebKitGTK.
4. Keep the Electron build shippable until parity; the `wsm` CLI talks to the
   app over the existing TCP protocol, so it can survive the migration.
