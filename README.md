# Workspace Manager

Tauri 2 desktop app for managing local development workspaces, with a Rust backend and a React renderer.

## Development

See [the Tauri migration notes](docs/tauri-migration.md) for the architecture and remaining parity gaps.

Use `pnpm install` to install dependencies.

Use `pnpm dev` to run the desktop app in development mode (Tauri + WebKitGTK/WKWebView/WebView2). On Linux install `libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libayatana-appindicator3-dev libxdo-dev libssl-dev build-essential pkg-config` first.

Use `pnpm test` to run the test suite.

## Agent CLI and MCP

The same workspace catalog the app uses is available as a CLI and as an MCP server. Both read the Workspace Manager store (created when you open the app, or set `WORKSPACE_MANAGER_STORE`). Executing commands requires the running desktop app, which coordinates exclusive environment ownership. Catalog inspection and dry runs also work offline.

```bash
workspace-manager list
workspace-manager show demo
workspace-manager commands demo
workspace-manager run demo build
workspace-manager mcp --http
```

Commands can be a full id (`project::root::dev`), a unique script name, a docker title such as `Compose Up`, or a Run action description. Pass `--worktree <path|branch>` to run in one of the workspace's git worktrees; an unknown worktree is an error rather than a silent fallback to the main checkout. Long-running commands (`dev`, `watch`, compose up) are stopped after 120s unless you set `--timeout 0`.

Detected Node projects include an install helper using their own package manager
and folder in the selected checkout. An explicit `install` script takes its place.

### Install the CLI (.deb)

This is a separate package from the desktop app, named `workspace-manager-cli`, so you can install and upgrade it with dpkg:

```bash
pnpm build:cli-deb
sudo dpkg -i release/<version>/workspace-manager-cli_<version>_all.deb
```

`pnpm build:linux` also builds this deb next to the desktop app installer (the desktop `.deb` lands in `src-tauri/target/release/bundle/deb/`). Upgrade by installing a newer (or the same) `workspace-manager-cli_*.deb` the same way. The package depends on `nodejs` (>= 18) and puts `workspace-manager` and `wsm` on your PATH.

Start a local HTTP MCP server that uses your user store and host toolchain:

```bash
systemctl --user enable --now workspace-manager-mcp
```

That listens on `http://127.0.0.1:3847/mcp`. Keep the desktop app running with the same store; it executes `run_command` on the host and enforces environment leases.

### MCP over HTTP (agents connect by URL)

```json
{
  "mcpServers": {
    "workspace-manager": {
      "url": "http://127.0.0.1:3847/mcp"
    }
  }
}
```

Optional bearer token (`workspace-manager mcp --http --token <secret>` or `MCP_TOKEN`):

```json
{
  "mcpServers": {
    "workspace-manager": {
      "url": "http://127.0.0.1:3847/mcp",
      "headers": {
        "Authorization": "Bearer <secret>"
      }
    }
  }
}
```

stdio still works: `"command": "workspace-manager", "args": ["mcp"]`.

The HTTP server is stateless Streamable HTTP (POST `/mcp` only). It refuses any request that carries a browser `Origin` header, so a web page you visit cannot reach it and run commands. If you need a browser-based client, allow its origin with `--allowed-origins http://localhost:6274` or `MCP_ALLOWED_ORIGINS`.

Tools: `list_workspaces`, `get_workspace`, `list_commands`, `run_command`.

### MCP in Docker

Use this when you want a containerized HTTP endpoint. The compose file mounts the app's config directory (read-only, so the container sees every save the app makes) and the directory that contains your repos *at the same host path*, so project paths in the store still resolve.

```bash
cp .env.example .env
# edit WORKSPACE_MANAGER_CONFIG_DIR, WORKSPACES_HOST_PATH, and optionally MCP_TOKEN
pnpm mcp:docker
```

Agents still connect to `http://127.0.0.1:3847/mcp`. The port is published on `127.0.0.1` only; set `MCP_BIND=0.0.0.0` together with `MCP_TOKEN` if other machines need it. With Docker Desktop, both directories must be under a path listed in Settings → Resources → File sharing.

The default Docker network supports catalog inspection and dry runs. Command execution and lease management require access to the desktop app’s loopback endpoint and are unavailable through the default container network. Use the systemd user service on the host for execution and queues.

## Build Outputs

The desktop app is Tauri 2 in `src-tauri/` (Rust), with the React UI in `src/renderer/`.

Use `pnpm renderer:build` to build the renderer into `out/renderer/`, and `pnpm build` to build the renderer, the agent CLI (`out/cli/`) and the desktop bundles.

Use `pnpm build:win` on Windows to build the NSIS installer, and `pnpm build:linux` on Linux to build the desktop `.deb` plus the CLI `.deb`. Tauri writes its bundles under `src-tauri/target/release/bundle/`; the CLI `.deb` goes to `release/<version>/`.

The **Verify desktop app** GitHub Actions workflow builds Linux, Windows and macOS from the same revision. Linux runs the TypeScript and Rust tests, then builds the desktop and CLI `.deb` packages. Windows runs the tests and builds the NSIS installer. macOS compile-checks the WKWebView code path. Successful jobs retain their packages as workflow artifacts, named with the source revision.

Download the artifacts from one successful run when preparing a release. Upgrade the Linux desktop and CLI together, then restart the desktop. The workflow builds unsigned packages and does not publish a release. See [the integration plan](docs/integration-plan.md) for acceptance status.

### In-app updates

Packaged builds check the latest GitHub release every 15 minutes and show a
notice when a newer version exists. Downloading is a click, and installing is a
second step with its own confirmation: on Windows the NSIS installer starts and
the app restarts; on Linux the downloaded `.deb` is opened in the system
installer. Checks are silent on failure and never interrupt running consoles.
The updater lives in `src-tauri/src/updater.rs`; the renderer-facing version
status text and the update notice are in `src/shared/update.ts` and
`src/renderer/src/components/UpdateNotice.tsx`.

## Windows Build Prerequisites

Install Rust (stable, MSVC toolchain) and the WebView2 runtime (included in Windows 11), then run `pnpm install`. Tauri uses the icons in `src-tauri/icons/`; regenerate them from `src/assets/logo.png` with `pnpm tauri icon src/assets/logo.png` if the branding changes.

Build from Windows for the most reliable packaging result.

### Commands for the running app

`wsm run <workspace> <command>` runs without a GUI console through the running app, waits and returns an exit code. Output is captured and returned when the command finishes.
`wsm start <workspace> <command>` hands off to the running desktop app and prints
its console session id. Use `wsm sessions --json`, `wsm stop <id>`,
`wsm pause --group <name>`, `wsm resume --workspace <name>`, `wsm kill-all`, and
`wsm focus --session <id>` to manage GUI consoles. `wsm add <path> --group <name>`
registers a folder, creating the group if needed. `wsm worktrees <workspace>`
also works with the app closed.

Stop commands and `wsm kill-all` keep console history and pins. The sidebar's
**Kill group consoles** action stops and removes all consoles in that group,
including finished consoles, history, pins and paused entries.

For arbitrary commands, use `wsm start --cwd <dir> -- <command...>`; the app
infers the owning workspace, registering the directory when needed. A single
argument after `--` is treated as shell text; multiple arguments are quoted for
the selected shell. Put CLI options such as `--store` before `--`.

MCP advertises `list_sessions`, `start_command`, `stop_session`, and
`get_session_output` when the desktop endpoint is reachable. Existing headless
tools stay available. The endpoint is loopback-only and authenticated by the
private `cli.json` beside the app store; it is removed on app exit. Discovery and
each request verify the canonical store filename, so `--store` cannot control
another catalog just because its file is in the same directory. Update the CLI
and restart the desktop app together when upgrading to this store-bound protocol;
old endpoint files without a store identity are rejected.

On Windows the `wsm` CLI wrapper is not part of the NSIS installer yet (a
follow-up in the Tauri migration). On Linux, install both the desktop `.deb`
and the existing CLI `.deb` to use `wsm start` with the desktop app.

### Exclusive environment queues

A workspace group is one environment queue; all its workspaces and git worktrees
share ownership. Ungrouped workspaces each have their own queue. Different groups
can hold leases independently. A reservation starts immediately when free, or
waits in FIFO order. The agent must supply `--lease-ms` when acquiring a lease,
with a duration from 1 to 600000 milliseconds (10 minutes). There is no default.
The countdown starts when admitted, so time in the queue does not consume it.
Ten minutes from admission is a hard deadline, including any renewals.

`wsm lease` and `wsm queue` print the CLI help for this system. Subcommands
`acquire`, `status`, `renew`, and `release` are aliases for the same commands
below.

Queue a GUI command and automatically launch it when its environment is available:

```bash
wsm start api dev --wait --lease-ms 600000 --json
```

Progress (`Environment queued`, queue position, then `Environment started`) goes
to stderr. JSON stdout contains `sessionId` and `lease`, including the private
`leaseId`. The lease stays active after `start` returns so the agent can continue
working. Release it when done; command exit alone does not release this lease.

For several commands under one reservation:

```bash
export WORKSPACE_MANAGER_LEASE=$(wsm acquire api --wait --lease-ms 600000)
wsm start api dev
wsm run api build
wsm lease-status "$WORKSPACE_MANAGER_LEASE"
wsm renew "$WORKSPACE_MANAGER_LEASE" --lease-ms 600000
wsm release "$WORKSPACE_MANAGER_LEASE"
unset WORKSPACE_MANAGER_LEASE
```

`--lease <id>` is an alternative to the environment variable. Use
`wsm acquire --group Services --lease-ms 600000 --wait` to reserve an existing group directly.
Without `--wait`, `acquire --lease-ms 600000 --json` returns immediately with `state: queued` or
`state: started`; poll `lease-status` until it starts. Only the started lease can
control the reserved group. `release` also cancels a queued request. Interrupting
an `acquire/start/run --wait` waiter cancels its queued reservation.

For a single headless task, `wsm run api build --wait --lease-ms 600000` queues, runs, and releases
a temporary lease automatically, including on failure. Its command timeout starts
after admission. `start --cwd ... --wait` requires an existing `--group`; register
the folder in that group first.

While reserved, starts, runs, stops, pause/resume, registration changes, and focus
requests must carry the active lease. Broad controls such as `kill-all` cannot
cross another group's reservation; use scoped stop commands. Controls without a
lease continue to work in unreserved environments. Read-only discovery, session
listing, and output inspection stay available. These rules apply to CLI and MCP;
the desktop user's controls remain available.

Release or expiry aborts the owner's headless command and stops group consoles
before admitting the next waiter, preserving console history and pins. A cleanup
failure blocks admission until cleanup succeeds. Renew an active lease with an
explicit duration to extend it within the original 10-minute hard limit; renewal never resets that limit. Queued, expired, and
released tokens cannot control anything. Manual release is optional: expiry
automatically cleans up and hands off even if the agent forgets to release.
Leases and queues are local to the running app and reset on app restart; stale tokens fail
and agents must acquire again.

MCP exposes `acquire_environment`, `get_environment_lease`,
`renew_environment_lease`, and `release_environment` while the app is reachable.
Pass the returned `leaseId` to `start_command`, `run_command`, or `stop_session`.
A queued MCP reservation returns immediately so the agent can poll its status.

### Settings

Open Settings from the sidebar to choose a Node CA certificate, console shell,
external terminal, and default Open target. A workspace can override the Open
target; Open always uses its selected checkout. Console preferences apply to
new starts and restarts, and the CA setting also applies to headless CLI/MCP
runs. Settings and navigation are saved in the app store. The dialog includes
the keyboard shortcuts reference. Unexpected renderer and asynchronous errors
show Retry and Reload controls.
