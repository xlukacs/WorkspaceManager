# Tauri migration

The desktop shell is now Tauri 2 with a Rust backend. The Electron main and
preload processes and their build tooling are gone; the React renderer, the
shared model and the `wsm` CLI stay TypeScript.

## Layout

- `src-tauri/` - Rust backend: `main.rs` (window, store, CLI endpoint),
  `ipc.rs` (the channel surface the renderer calls), `pty.rs` (consoles),
  `store.rs` (workspace-manager.json), `git.rs`, `commands.rs`, `scan.rs`,
  `shell.rs`, `cli_server.rs`.
- `src/renderer/` - unchanged React UI. `src/renderer/src/tauri/workspaceApi.ts`
  implements the `WorkspaceApi` contract over Tauri `invoke`/`listen` and is
  installed before the app mounts.
- `src/shared/`, `src/agent/` - shared model and the `wsm` CLI/MCP. The CLI
  still runs on Node and talks to the app over the loopback endpoint.

The app store is the same `workspace-manager.json` (v14) in the same folder as
before (`~/.config/workspace-manager` on Linux, `%APPDATA%\workspace-manager`
on Windows, `~/Library/Application Support/workspace-manager` on macOS).
`WORKSPACE_MANAGER_STORE` and `WORKSPACE_MANAGER_USER_DATA` still override it.
A v11 profile is copied into place and backed up before migration.

## Commands

```bash
pnpm install
pnpm dev                 # Tauri + renderer in development
pnpm renderer:build      # renderer into out/renderer
pnpm test                # TypeScript tests
pnpm typecheck
cargo test --manifest-path src-tauri/Cargo.toml
pnpm build:linux         # desktop .deb + CLI .deb
```

## Done in this migration

- Tauri app promoted from the PR #14 spike to the repo root; Electron main,
  preload, electron-builder config, patch and packaging files removed.
- Renderer runs unchanged in the Tauri webview; verified by evaluating the
  rendered text in the window.
- Store reads/writes the real profile with atomic writes, terminal-buffer
  debounce, corrupt-file backup and v11 migration.
- All renderer channels have a Rust implementation: settings/UI, groups,
  workspaces (including import, add, rescan, startup rescan), command and
  Docker discovery and runs, terminals, git/worktrees/cleanup, links and
  system actions.
- Consoles run through `portable-pty`; the process tree is killed on stop,
  and shells follow the platform/preferred-shell setting with the Python venv,
  Node CA certificate and user tool paths in the environment.
- The `wsm` endpoint (`cli.json`, token and store identity checks) is served
  from Rust, with the session, add, start, run, stop/pause/resume/kill-all,
  focus and lease actions.
- Window bounds are restored and saved, a second instance focuses the first,
  and the store is flushed on exit.

## Known parity gaps (follow-ups)

- **Workspace scan** - the Rust scan is simplified: no monorepo workspace glob
  expansion, declared package list, Docker Compose service parsing or
  worktree-aware checkout handling. Import and rescan can therefore find fewer
  projects than the Electron scan did.
- **Store migration** - the v11 decoder rebuilds root projects but is simpler
  than `decodeWorkspaceState` (which fully rebuilds packages, environments and
  migration notes). Existing v14 stores are read as-is.
- **Terminal manager** - console buffer trimming (`terminalBuffer.ts`), the full
  chain/exit bookkeeping and restored-session shell behavior are simpler.
- **Leases** - the Rust queue starts the next lease and stops the environment,
  but does not reproduce every per-target `control` detail of
  `workspaceLeases.ts`; renewals are capped at ten minutes from admission.
- **Windows** - ConPTY and process-tree kill are compile-checked in CI and use
  `taskkill /T /F`, but have not been exercised on a Windows machine; the NSIS
  installer has no signed `wsm` wrapper yet.
- **Webviews** - WebGL/xterm fidelity was only exercised on WebKitGTK.
- **Signing, notarization and auto-update** are not implemented.
