# Tauri 2 spike

A minimal, runnable proof that the WorkspaceManager UI can live in a Tauri 2
shell backed by Rust instead of Electron. It is a spike, not a migration: the
full app still lives in `src/`.

## What it does

- `src-tauri/src/pty.rs`: Rust PTY core mirroring
  `src/main/services/terminalManager.ts` - spawn a shell in a pty, stream
  output, write input, resize, kill. It has no Tauri types, so it is tested
  headless.
- `src-tauri/src/store.rs`: reads the same `workspace-manager.json` the
  Electron app uses. It never writes to disk; edits live in memory, so the
  spike cannot corrupt real app data.
- `src-tauri/src/commands.rs`: Rust port of `commandIndex`,
  `listWorkspaceCommands` and `resolveRunPlan` (`workspaceCommands.ts`),
  powering the Scripts and Docker panels and running their commands.
- `src-tauri/src/git.rs`: Rust port of the git summary, the worktree
  operations (list, create, remove, convert to a `.worktrees` layout) and the
  cleanup classification from `git.ts` / `worktreeCleanup.ts`.
- `src-tauri/src/scan.rs`: simplified Rust port of the workspace scan used by
  import (root + nested `package.json` projects, docker/python detection, git
  summary and worktrees). Ids use the same hash as `createId`.
- `src-tauri/src/ipc.rs`: one `ipc` command that mirrors Electron's
  `ipcMain.handle` channel names 1:1 (`settings.get`, `workspaces.list`,
  `terminals.restore`, ...). Channels are ported one at a time; unported ones
  return a clear error.
- `src-tauri/src/main.rs`: registers `ipc` plus the pty commands and emits
  `terminals:output` / `terminals:exit` events, replacing
  `webContents.send`.
- `renderer/workspaceApi.ts`: TypeScript adapter implementing the
  `WorkspaceApi` contract from `src/shared/types.ts` on top of `invoke` and
  `listen`. `renderer/main.ts` installs it and then loads the real renderer
  (`@renderer/main`), so the React app is unchanged.
- `src/` + `vite.config.ts`: the small xterm page used for the first PTY
  round-trip.

## Results measured on this machine (Linux x64)

| Metric | Electron app | Tauri spike |
| --- | --- | --- |
| Installed size | 241 MB unpacked (234 MB runtime) | **8.1 MB** release binary, stripped (12.3 MB unstripped) + system webview |
| App payload | 7.2 MB (`app.asar` + node-pty) | ~1 MB frontend embedded in the binary |
| Cold start to first page load | 465-484 ms (Electron `did-finish-load`) | **~250 ms** (WebKitGTK `page finished`) |
| PTY | node-pty | `portable-pty`, 3 tests pass (output + exit code, resize, kill) |

The runtime saving comes from using the OS webview (`WebKitGTK` here,
`WebView2` on Windows, `WKWebView` on macOS) and from Rust having no bundled
JS engine.

Cold start needed one Linux fix: WebKitGTK spends ~700 ms initializing its
DMABUF renderer (945 ms vs 250 ms with it disabled). `main.rs` disables it on
Linux unless the variable is already set - the app already falls back to the DOM
renderer there. With that, the spike loads its page in ~250 ms, about twice as
fast as Electron. The Windows result (WebView2) was not measured.

## Installer and updates

`bundle.targets` is `all`, so the Tauri CLI produces the platform installers
(NSIS on Windows, deb/AppImage on Linux, dmg on macOS). There is deliberately no
updater plugin: the Electron app has no auto-updater either, and updating keeps
working by downloading and running the new installer from GitHub releases.

Verified here: `pnpm dlx @tauri-apps/cli@2 build --bundles deb` produced a
4.7 MiB `.deb`, and extracting it into a throwaway directory and running the
installed binary started the app in ~250 ms. The throwaway install was then
deleted.

`.github/workflows/tauri-spike.yml` builds the spike on Linux (tests and the
deb), Windows (WebView2/ConPTY code path) and macOS (WKWebView code path) so it
keeps compiling on platforms that cannot be exercised locally.

The real renderer was verified to mount by having the page report its rendered
text (`WSM_SPIKE_REPORT=1`). It showed the sidebar, workspace, worktrees and
console list from the local store. Screenshots are not possible in this
Wayland session, so there is no image.

## Build and run

```bash
# 1. Frontend (needed before any cargo command: tauri-build embeds dist/)
pnpm exec vite build --config spike/tauri/vite.renderer.config.ts   # real UI
# or: pnpm exec vite build --config spike/tauri/vite.config.ts       # xterm page

# 2. Rust tests (PTY core, headless)
cd spike/tauri/src-tauri && cargo test

# 3. Run the app (needs a display)
WSM_SPIKE_REPORT=1 cargo run --release
```

Diagnostics for headless checks: `WSM_SPIKE_REPORT=1` prints what the UI
rendered, and `WSM_SPIKE_EVAL=<js>` runs a snippet in the window after it
loads (used to click/run commands automatically).

Linux prerequisites (Ubuntu/Debian):
`libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libayatana-appindicator3-dev libxdo-dev libssl-dev build-essential pkg-config`.
Windows uses WebView2 (preinstalled on Windows 11) and the MSVC toolchain.

## What is proven

- `portable-pty` covers the terminal manager's needs on Linux: spawn, stream,
  resize, write, kill, exit codes (3 passing tests).
- Tauri 2 builds on this machine and runs.
- The existing React renderer boots in the Tauri webview against a Tauri-backed
  `workspaceApi` adapter, showing real data from the store, with the Scripts
  and Docker panels populated by the Rust command index.
- The Rust command index matches the TypeScript original on a shared fixture:
  same favorites, group order, command ids, and deep-equal command objects.
- Running a script end to end: `commands.run` resolves the plan, spawns the
  pty, streams output into the session buffer, and records the exit code
  (checked with the `WSM_SPIKE_EVAL` automation hook: `pnpm install` ran,
  status exited, exit 0, 782 chars captured).
- Command chains run every step in order and stop on the first failure
  (fixture: `two` depends on `one` -> both echoed, exit 0; a failing first
  step ended the run with its exit code).
- Worktree create/remove round-trips against a real repository: a linked
  checkout appeared in `git worktree list` and was removed again.
- Writes (groups, workspace rename/move/remove/favorites/chains/run config/
  endpoints, links) update the in-memory store; `WSM_SPIKE_WRITE=1` also
  persists them to disk (off by default so real data is never touched).
- Import scans a folder into a workspace record (`workspaces.add`), and the
  folder picker uses the Tauri dialog plugin.
- The binary is ~8 MB stripped vs 241 MB for Electron.

## What is not proven

- **Windows first**: ConPTY behaviour, process-tree kill (Job Objects) and
  Windows console quirks are not exercised here. `processTree.ts` has
  Windows-specific workarounds that a Rust port must re-earn.
- **xterm fidelity across webviews**: WebGL was not tested in WebKitGTK (the
  current Electron app already falls back to the DOM renderer on Linux), and
  nothing ran on WKWebView.
- **Ported surface**: reads, writes, command/docker discovery, runs
  (including chains), git summary, worktree create/remove/convert/cleanup and
  import are ported.
- **Slower startup on Linux** than Electron (see the table).
- Signing and notarization, the macOS/Windows installers end to end (CI only
  compiles them).

## Next steps if this is pursued

1. Port command discovery (`workspaceCommands.ts`) and the remaining write
   channels to Rust.
2. Measure cold start and terminal throughput (heavy output, many tabs) on
   WebView2, WKWebView and WebKitGTK.
3. Keep the Electron build shippable until parity; the `wsm` CLI talks to the
   app over the existing TCP protocol, so it can survive the migration.
