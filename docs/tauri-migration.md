# Tauri migration

The desktop shell is now Tauri 2 with a Rust backend. The Electron main and
preload processes and their build tooling are gone; the React renderer, the
shared model and the `wsm` CLI stay TypeScript.

## Layout

- `src-tauri/` - Rust backend: `main.rs` (window, store, CLI endpoint),
  `ipc.rs` (the channel surface the renderer calls), `pty.rs` (consoles),
  `store.rs` (workspace-manager.json), `git.rs`, `commands.rs`, `scan.rs`,
  `shell.rs`, `buffer.rs`, `workspaces.rs`, `cli_server.rs`.
- `src/renderer/` - the same React UI and components; `src/renderer/src/tauri/workspaceApi.ts`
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

## Performance notes

Workspace switches on a real profile (14 workspaces, 48 consoles, 3 MB store):

| Change | Typical switch | Worst workspace (WebPanel: 41 projects, 459 commands, 24 worktrees) |
| --- | --- | --- |
| Before | ~834 ms | ~625 ms |
| Debounced store writes | ~92 ms saved per click | |
| Cached consoles (LRU, fed while hidden) | 273 ms | |
| Consoles stay mounted (display toggle) | 119 ms | |
| WebGL terminal renderer | | ~233 ms |
| `content-visibility` for command groups | | ~165 ms |
| Lazy console prewarm, deferred chip measuring | 119 ms | ~164 ms |

An ignored Rust benchmark records the backend numbers:
`WSM_BENCH_STORE=<store copy> cargo test --manifest-path src-tauri/Cargo.toml -- --ignored --nocapture bench_switch_channels`.

## Known parity gaps (follow-ups)

- **Windows** - ConPTY and process-tree kill are compile-checked in CI and use
  `taskkill /T /F`, but have not been exercised on a Windows machine; the NSIS
  installer has no signed `wsm` wrapper yet.
- **Terminal manager** - chain step bookkeeping is not persisted per step
  (only the final exit), and restored interactive sessions use a simple shell
  invocation rather than replaying the last run plan.
- **Workspace scan** - discovery is not concurrency-limited like the
  TypeScript version, so very wide repositories scan more slowly.
- **Windows shell quoting** - the `cmd.exe` path passes argv through portable-pty,
  which quotes for MSVC rather than for `cmd /S`. PowerShell is the default and
  is unaffected; `cmd` and docker commands containing quotes need a Windows
  machine to verify.
- **Event subscription race** - Tauri's `listen` is async, so events emitted in
  the few milliseconds before registration completes can be missed (Electron's
  `ipcRenderer.on` was synchronous). A failed registration is logged now.
  Console output is not affected: the UI listens before it reads the stored
  scrollback, and positions in the output line the two up. Other missed events
  are only recovered by the next store read.
- **Webviews** - WebGL/xterm fidelity was only exercised on WebKitGTK.
- **Signing, notarization and auto-update** are not implemented.

Closed in follow-up work: console buffer trimming and xterm leak filtering, the
full v11 store migration (group membership, migration notes, package projects,
pinned ports), project discovery parity (declared workspace globs, monorepo
packages, Compose services, Python environments, worktree exclusion), worktree
cleanup forgetting removed consoles/workspaces, lease FIFO position, the
ten-minute renewal cap, chain validation before saving, lease guarding for
custom starts and kill-all, and declared packages below the scan depth.
