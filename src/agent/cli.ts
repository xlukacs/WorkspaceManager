import { callRunningApp } from './appClient'
import { resolve } from 'node:path'
import type { AppCliRequest, WorkspaceLease } from '@shared/appCli'
import { CLI_HELP, flagBoolean, flagString, parseCliArgs, rewriteLeaseAlias } from '@agent/parseCli'
import type { AgentCatalog, WorkspaceSummary } from '@agent/catalog'

// Command modules load on demand: `--help`, lease, and app-handoff commands
// should not pay to parse the catalog, runner or MCP server code.
const catalogModule = () => import('@agent/catalog')
const leaseModule = () => import('@agent/leaseClient')
const runModule = () => import('@agent/runCommand')

export interface CliIo {
  stdout: (text: string) => void
  stderr: (text: string) => void
}

const defaultIo: CliIo = {
  stdout: (text) => process.stdout.write(text),
  stderr: (text) => process.stderr.write(text)
}

function printJson(io: CliIo, value: unknown) {
  io.stdout(`${JSON.stringify(value, null, 2)}\n`)
}

function pad(value: string, width: number) {
  return value.length >= width ? `${value} ` : value.padEnd(width)
}

function formatWorkspaceRows(workspaces: WorkspaceSummary[]) {
  if (workspaces.length === 0) return 'No workspaces found.\n'
  const headers = ['NAME', 'BRANCH', 'PM', 'PATH']
  const rows = workspaces.map((workspace) => [
    workspace.name,
    workspace.branch ? `${workspace.branch}${workspace.isDirty ? '*' : ''}` : '-',
    workspace.packageManager,
    workspace.rootPath
  ])
  const widths = headers.map((header, index) =>
    Math.max(header.length, ...rows.map((row) => row[index].length))
  )
  const line = (cells: string[]) => `${cells.map((cell, index) => pad(cell, widths[index] + 2)).join('').trimEnd()}\n`
  return `${line(headers)}${rows.map((row) => line(row)).join('')}`
}

async function parseTimeout(value: string | undefined) {
  if (value === undefined) return (await runModule()).DEFAULT_RUN_TIMEOUT_MS
  const parsed = Number(value)
  if (!Number.isSafeInteger(parsed) || parsed < 0) throw new Error('Timeout must be a non-negative integer (milliseconds).')
  return parsed
}

async function loadCatalogFromFlags(flags: Record<string, string | boolean>) {
  const { loadCatalog } = await catalogModule()
  return loadCatalog({ storePath: flagString(flags, 'store') })
}

function resolveRunInput(parsed: ReturnType<typeof parseCliArgs>) {
  const workspaceFlag = flagString(parsed.flags, 'project')
  const commandFlag = flagString(parsed.flags, 'command')
  if (commandFlag && workspaceFlag) {
    return { project: workspaceFlag, command: commandFlag }
  }
  if (commandFlag) return { project: workspaceFlag ?? parsed.positionals[0], command: commandFlag }
  if (parsed.positionals.length >= 2) {
    return { project: parsed.positionals[0], command: parsed.positionals.slice(1).join(' ') }
  }
  if (parsed.positionals.length === 1) {
    const only = parsed.positionals[0]
    if (only.includes('::')) return { project: workspaceFlag, command: only }
    if (workspaceFlag) return { project: workspaceFlag, command: only }
    throw new Error(`Usage: workspace-manager run ${only} <command>`)
  }
  throw new Error('Usage: workspace-manager run <command-id> | workspace-manager run <workspace> <command>')
}

async function runCommandAction(catalog: AgentCatalog, parsed: ReturnType<typeof parseCliArgs>, io: CliIo) {
  const { resolveRunnable } = await catalogModule()
  const input = resolveRunInput(parsed)
  const { workspace, command, plan } = resolveRunnable(catalog, {
    project: input.project,
    command: input.command,
    worktree: flagString(parsed.flags, 'worktree')
  })
  const json = flagBoolean(parsed.flags, 'json')
  const dryRun = flagBoolean(parsed.flags, 'dry-run')
  const options = { storePath: flagString(parsed.flags, 'store') }
  const timeoutMs = await parseTimeout(flagString(parsed.flags, 'timeout'))
  const suppliedLease = flagString(parsed.flags, 'lease') ?? process.env.WORKSPACE_MANAGER_LEASE
  let reservation: WorkspaceLease | undefined
  if (!dryRun && flagBoolean(parsed.flags, 'wait')) {
    if (suppliedLease) throw new Error('Choose --wait or an existing --lease, not both.')
    const { acquireLeaseFromCli } = await leaseModule()
    reservation = await acquireLeaseFromCli({ ...parsed, positionals: [], flags: { ...parsed.flags, workspace: workspace.id } }, io)
  }
  let result: Awaited<ReturnType<typeof import('@agent/runCommand').executeRunPlan>>
  try {
    result = dryRun ? await (await runModule()).executeRunPlan(plan, {
      preferredShell: catalog.preferredShell,
      nodeCaCertificate: catalog.nodeCaCertificate,
      timeoutMs,
      dryRun
    }) : await callRunningApp({
      action: 'run', workspace: workspace.id, command: command.id,
      worktree: flagString(parsed.flags, 'worktree'), leaseId: reservation?.leaseId ?? suppliedLease,
      timeoutMs
    }, { ...options, timeoutMs: 0 }) as Awaited<ReturnType<typeof import('@agent/runCommand').executeRunPlan>>
  } finally {
    if (reservation) await callRunningApp({ action: 'release', leaseId: reservation.leaseId }, options)
  }
  if (!json && !dryRun) for (const step of result.steps) io.stdout(step.output)

  const payload = {
    project: { id: workspace.id, name: workspace.name, rootPath: workspace.rootPath },
    command: { id: command.id, title: command.title, kind: command.kind },
    dryRun,
    ...result
  }
  if (json) printJson(io, payload)
  else if (dryRun) {
    io.stdout(`${result.title}  ${result.commandId}  (dry run)\n`)
    for (const step of result.steps) io.stdout(`$ ${step.shellLine}\n  cwd ${step.cwd}\n`)
  } else if (result.timedOut) {
    io.stderr(`Command timed out after the configured limit. Use --timeout 0 to wait indefinitely.\n`)
  }
  return result.exitCode
}

export async function runCli(argv: string[], io: CliIo = defaultIo): Promise<number> {
  try {
    const parsed = rewriteLeaseAlias(parseCliArgs(argv))
    if (parsed.command === 'help' || flagBoolean(parsed.flags, 'help')) {
      io.stdout(CLI_HELP)
      return 0
    }

    if (flagBoolean(parsed.flags, 'wait') && !['acquire', 'start', 'run'].includes(parsed.command)) throw new Error('--wait is supported by acquire, start, and run.')

    if (parsed.command === 'mcp') {
      const storePath = flagString(parsed.flags, 'store')
      const http = flagBoolean(parsed.flags, 'http')
        || Boolean(flagString(parsed.flags, 'listen'))
        || Boolean(flagString(parsed.flags, 'host'))
        || Boolean(flagString(parsed.flags, 'port'))
        || process.env.MCP_HTTP === '1'
      if (http) {
        const { resolveMcpHttpBind, startMcpHttpServer } = await import('@agent/mcpHttp')
        const bind = resolveMcpHttpBind({ flags: parsed.flags })
        if (!bind.token) {
          io.stderr('Warning: no --token set; any process that can reach this server can call run_command.\n')
        }
        const server = await startMcpHttpServer({
          ...bind,
          storePath,
          onListening: (listening) => {
            io.stderr(`MCP HTTP listening at ${listening.url}\n`)
          }
        })
        const stop = () => {
          void server.close()
        }
        process.once('SIGINT', stop)
        process.once('SIGTERM', stop)
        await server.closed
        return 0
      }
      await (await import('@agent/mcp')).startMcpServer({ storePath })
      return 0
    }

    if (parsed.command === 'acquire') {
      const { acquireLeaseFromCli } = await leaseModule()
      const lease = await acquireLeaseFromCli(parsed, io)
      if (flagBoolean(parsed.flags, 'json')) printJson(io, lease)
      else io.stdout(`${lease.leaseId}\n`)
      return 0
    }
    if (['lease-status', 'renew', 'release'].includes(parsed.command)) {
      const leaseId = parsed.positionals[0] ?? flagString(parsed.flags, 'lease') ?? process.env.WORKSPACE_MANAGER_LEASE
      if (!leaseId) throw new Error('A lease ID is required.')
      const duration = flagString(parsed.flags, 'lease-ms')
      const lease = await callRunningApp({ action: parsed.command as AppCliRequest['action'], leaseId,
        leaseMs: duration === undefined ? undefined : Number(duration) }, { storePath: flagString(parsed.flags, 'store') }) as WorkspaceLease
      printJson(io, lease)
      return 0
    }

    if (['add', 'start', 'sessions', 'stop', 'pause', 'resume', 'kill-all', 'focus'].includes(parsed.command)) {
      const request: AppCliRequest = {
        action: parsed.command as AppCliRequest['action'],
        leaseId: flagString(parsed.flags, 'lease') ?? process.env.WORKSPACE_MANAGER_LEASE,
        workspace: flagString(parsed.flags, 'workspace'), group: flagString(parsed.flags, 'group'),
        name: flagString(parsed.flags, 'name'), label: flagString(parsed.flags, 'label'),
        worktree: flagString(parsed.flags, 'worktree'), sessionId: flagString(parsed.flags, 'session'),
        running: flagBoolean(parsed.flags, 'running')
      }
      if (parsed.command === 'add') {
        if (!parsed.positionals[0]) throw new Error('Usage: wsm add <path> [--group <name>] [--name <name>]')
        request.cwd = resolve(parsed.positionals[0])
      }
      if (parsed.command === 'start') {
        const cwd = flagString(parsed.flags, 'cwd')
        if (cwd) {
          if (!parsed.trailing.length) throw new Error('Usage: wsm start --cwd <dir> -- <command...>')
          request.cwd = resolve(cwd)
          request.argv = parsed.trailing
        } else {
          request.workspace = request.workspace ?? parsed.positionals[0]
          request.command = flagString(parsed.flags, 'command') ?? parsed.positionals.slice(1).join(' ')
          if (!request.workspace || !request.command) throw new Error('Usage: wsm start <workspace> <command>')
        }
      }
      if (parsed.command === 'stop') request.sessionId = request.sessionId ?? parsed.positionals[0]
      if (parsed.command === 'focus') request.workspace = request.workspace ?? parsed.positionals[0]
      const options = { storePath: flagString(parsed.flags, 'store') }
      let reservation: WorkspaceLease | undefined
      if (parsed.command === 'start' && flagBoolean(parsed.flags, 'wait')) {
        if (request.leaseId) throw new Error('Choose --wait or an existing --lease, not both.')
        if (request.cwd && !request.group) throw new Error('start --cwd --wait requires --group. Register the workspace first.')
        const { acquireLeaseFromCli } = await leaseModule()
        reservation = await acquireLeaseFromCli({ ...parsed, positionals: [], flags: {
          ...parsed.flags, ...(request.workspace ? { workspace: request.workspace } : {})
        } }, io)
        request.leaseId = reservation.leaseId
      }
      let result: unknown
      try { result = await callRunningApp(request, options) }
      catch (error) {
        if (reservation) await callRunningApp({ action: 'release', leaseId: reservation.leaseId }, options)
        throw error
      }
      const warnings = (result as { warnings?: unknown } | null)?.warnings
      if (Array.isArray(warnings)) for (const warning of warnings) io.stderr(`warning: ${String(warning)}\n`)
      if (flagBoolean(parsed.flags, 'json')) printJson(io, reservation ? { ...(result as object), lease: reservation } : result)
      else if (parsed.command === 'start') io.stdout(`${(result as { sessionId: string }).sessionId}\n`)
      else if (parsed.command === 'sessions') {
        for (const session of result as Array<{ id: string; title: string; status: string; workspaceId: string; worktreePath: string | null }>) {
          io.stdout(`${session.id}  ${session.status.padEnd(8)} ${session.title}  ${session.workspaceId}  ${session.worktreePath ?? '-'}\n`)
        }
      } else printJson(io, result)
      return 0
    }
    if (parsed.command === 'worktrees') {
      if (!parsed.positionals[0]) throw new Error('Usage: wsm worktrees <workspace> [--json]')
      const { findWorkspace, getWorkspaceDetails } = await catalogModule()
      const catalog = await loadCatalogFromFlags(parsed.flags)
      const worktrees = getWorkspaceDetails(catalog, findWorkspace(catalog, parsed.positionals[0])).worktrees
      if (flagBoolean(parsed.flags, 'json')) printJson(io, worktrees)
      else for (const tree of worktrees) io.stdout(`${tree.branch ?? '(detached)'}  ${tree.path}${tree.isMissing ? '  missing' : ''}\n`)
      return 0
    }

    if (parsed.command === 'store-path') {
      const catalog = await loadCatalogFromFlags(parsed.flags)
      io.stdout(`${catalog.storePath}\n`)
      return 0
    }

    if (parsed.command === 'list') {
      const { listWorkspaces } = await catalogModule()
      const catalog = await loadCatalogFromFlags(parsed.flags)
      const workspaces = listWorkspaces(catalog, flagString(parsed.flags, 'collection'))
      if (flagBoolean(parsed.flags, 'json')) printJson(io, workspaces)
      else io.stdout(formatWorkspaceRows(workspaces))
      return 0
    }

    if (parsed.command === 'show') {
      const query = parsed.positionals[0] ?? flagString(parsed.flags, 'project')
      if (!query) throw new Error('Usage: workspace-manager show <workspace>')
      const { findWorkspace, getWorkspaceDetails } = await catalogModule()
      const catalog = await loadCatalogFromFlags(parsed.flags)
      const details = getWorkspaceDetails(catalog, findWorkspace(catalog, query))
      if (flagBoolean(parsed.flags, 'json')) printJson(io, details)
      else {
        io.stdout(`${details.name}  ${details.id}\n${details.rootPath}\n`)
        io.stdout(`branch  ${details.branch ?? '-'}${details.isDirty ? ' *' : ''}\n`)
        io.stdout(`groups  ${details.collections.join(', ') || '-'}\n`)
        io.stdout(`package  ${details.packageManager}${details.isMonorepo ? '  monorepo' : ''}\n`)
        if (details.worktrees.length > 0) {
          io.stdout('worktrees\n')
          for (const worktree of details.worktrees) {
            io.stdout(`  ${worktree.branch ?? '(detached)'}  ${worktree.path}${worktree.isMain ? '  main' : ''}\n`)
          }
        }
        if (details.runActions.length > 0) {
          io.stdout('run actions\n')
          for (const action of details.runActions) {
            io.stdout(`  ${action.description}${action.default ? '  (default)' : ''}  ${action.command}\n`)
          }
        }
      }
      return 0
    }

    if (parsed.command === 'commands') {
      const query = parsed.positionals[0] ?? flagString(parsed.flags, 'project')
      if (!query) throw new Error('Usage: workspace-manager commands <workspace>')
      const { findWorkspace, listWorkspaceCommandsIn } = await catalogModule()
      const catalog = await loadCatalogFromFlags(parsed.flags)
      const workspace = findWorkspace(catalog, query)
      const commands = listWorkspaceCommandsIn(workspace, flagString(parsed.flags, 'worktree'))
      if (flagBoolean(parsed.flags, 'json')) printJson(io, commands)
      else {
        if (commands.length === 0) io.stdout('No commands found.\n')
        for (const command of commands) {
          const mark = command.favorite ? '*' : ' '
          io.stdout(`${mark} ${command.kind.padEnd(11)} ${command.title.padEnd(24)} ${command.id}\n`)
        }
      }
      return 0
    }

    if (parsed.command === 'run') {
      resolveRunInput(parsed)
      const catalog = await loadCatalogFromFlags(parsed.flags)
      return await runCommandAction(catalog, parsed, io)
    }

    throw new Error(`Unknown command: ${parsed.command}\n${CLI_HELP}`)
  } catch (error) {
    io.stderr(`${error instanceof Error ? error.message : String(error)}\n`)
    return 1
  }
}
