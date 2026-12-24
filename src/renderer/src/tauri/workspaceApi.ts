// Tauri implementation of the WorkspaceApi contract from src/shared/types.ts.
// Every method maps to a channel name handled by one Rust `ipc` command, so
// the renderer stays unchanged between backends.
import type { WorkspaceApi } from '@shared/types'

interface TauriGlobal {
  core: { invoke: (command: string, args?: Record<string, unknown>) => Promise<unknown> }
  event: { listen: (event: string, handler: (event: { payload: unknown }) => void) => Promise<() => void> }
}

function tauri(): TauriGlobal {
  const global = (window as unknown as { __TAURI__?: TauriGlobal }).__TAURI__
  if (!global) throw new Error('The Tauri API is unavailable.')
  return global
}

function call<T>(channel: string, ...args: unknown[]): Promise<T> {
  return tauri().core.invoke('ipc', { channel, args }) as Promise<T>
}

/** Subscriptions on their way to the backend, which only then sends their events. */
const registering = new Set<Promise<void>>()

/** Subscribe to a Tauri event, cancelling cleanly even if it is unsubscribed before listen resolves. */
function subscribe<T>(event: string, callback: (payload: T) => void) {
  let unlisten: (() => void) | undefined
  let disposed = false
  const registration = tauri().event.listen(event, (received) => callback(received.payload as T)).then((stop) => {
    if (disposed) stop()
    else unlisten = stop
  }).catch((error) => {
    // A failed registration would leave the UI without updates.
    console.error(`Could not subscribe to ${event}:`, error)
  }).finally(() => registering.delete(registration))
  registering.add(registration)
  return () => {
    disposed = true
    unlisten?.()
  }
}

async function copyText(value: string) {
  try {
    await navigator.clipboard.writeText(value)
  } catch {
    const textarea = document.createElement('textarea')
    textarea.value = value
    document.body.append(textarea)
    textarea.select()
    const copied = document.execCommand('copy')
    textarea.remove()
    if (!copied) throw new Error('Could not copy to the clipboard.')
  }
}

const api: WorkspaceApi = {
  settings: {
    get: () => call('settings.get'),
    update: (patch) => call('settings.update', patch),
    platform: () => call('settings.platform'),
    pickNodeCaCertificate: () => call('settings.pickNodeCaCertificate')
  },
  ui: {
    get: () => call('ui.get'),
    set: (state) => call('ui.set', state)
  },
  groups: {
    list: () => call('groups.list'),
    create: (input) => call('groups.create', input),
    update: (input) => call('groups.update', input),
    delete: (id) => call('groups.delete', id),
    reorder: (input) => call('groups.reorder', input)
  },
  workspaces: {
    setOpenTarget: (workspaceId, target) => call('workspaces.setOpenTarget', workspaceId, target),
    startupRescan: () => call('workspaces.startupRescan'),
    subscribeUpdated: (callback) => subscribe('workspaces:updated', callback),
    subscribeScanError: (callback) => subscribe('workspaces:scan-error', callback),
    importCandidates: (input) => call('workspaces.importCandidates', input),
    add: (input) => call('workspaces.add', input),
    remove: (workspaceId) => call('workspaces.remove', workspaceId),
    rescan: (workspaceId) => call('workspaces.rescan', workspaceId),
    getDetails: (workspaceId) => call('workspaces.getDetails', workspaceId),
    list: () => call('workspaces.list'),
    move: (input) => call('workspaces.move', input),
    rename: (input) => call('workspaces.rename', input),
    toggleFavoriteCommand: (input) => call('workspaces.toggleFavoriteCommand', input),
    setCommandChain: (input) => call('workspaces.setCommandChain', input),
    setRunConfiguration: (input) => call('workspaces.setRunConfiguration', input),
    setPinnedEndpoints: (input) => call('workspaces.setPinnedEndpoints', input)
  },
  commands: {
    list: (workspaceId) => call('commands.list', workspaceId),
    run: (input) => call('commands.run', input),
    runCustom: (input) => call('commands.runCustom', input)
  },
  docker: {
    list: (workspaceId) => call('docker.list', workspaceId),
    run: (input) => call('docker.run', input)
  },
  terminals: {
    list: () => call('terminals.list'),
    // Listen first: output printed between the snapshot and the first event
    // would otherwise be missing from the console.
    restore: async () => {
      await Promise.all(registering)
      return call('terminals.restore')
    },
    write: (sessionId, data) => call('terminals.write', sessionId, data),
    resize: (sessionId, cols, rows) => call('terminals.resize', sessionId, cols, rows),
    stop: (sessionId) => call('terminals.stop', sessionId),
    stopAll: () => call('terminals.stopAll'),
    pauseWorkspace: (workspaceId) => call('terminals.pauseWorkspace', workspaceId),
    resumeWorkspace: (workspaceId) => call('terminals.resumeWorkspace', workspaceId),
    pauseGroup: (groupId) => call('terminals.pauseGroup', groupId),
    resumeGroup: (groupId) => call('terminals.resumeGroup', groupId),
    killGroup: (groupId) => call('terminals.killGroup', groupId),
    restart: (sessionId) => call('terminals.restart', sessionId),
    clear: (sessionId) => call('terminals.clear', sessionId),
    remove: (sessionId) => call('terminals.remove', sessionId),
    rename: (input) => call('terminals.rename', input),
    togglePin: (sessionId) => call('terminals.togglePin', sessionId),
    subscribeOutput: (callback) => subscribe('terminals:output', callback),
    subscribeExit: (callback) => subscribe('terminals:exit', callback)
  },
  git: {
    getSummary: (workspaceId) => call('git.getSummary', workspaceId),
    convertRepoToWorktrees: (workspaceId) => call('git.convertRepoToWorktrees', workspaceId),
    createWorktree: (input) => call('git.createWorktree', input),
    cleanupWorktrees: (input) => call('git.cleanupWorktrees', input),
    removeWorktree: (input) => call('git.removeWorktree', input),
    subscribeCleanupProgress: (callback) => subscribe('git:cleanupProgress', callback)
  },
  links: {
    list: (workspaceId) => call('links.list', workspaceId),
    upsert: (input) => call('links.upsert', input),
    delete: (workspaceId, linkId) => call('links.delete', workspaceId, linkId)
  },
  updates: {
    getState: () => call('updates.getState'),
    check: () => call('updates.check'),
    download: () => call('updates.download'),
    install: () => call('updates.install'),
    subscribe: (callback) => subscribe('updates:state', callback)
  },
  system: {
    openWorkspace: (workspaceId, path) => call('system.openWorkspace', workspaceId, path),
    subscribeAppChanged: (callback) => subscribe('app:changed', callback),
    migrationNotes: () => call('system.migrationNotes'),
    clearMigrationNotes: () => call('system.clearMigrationNotes'),
    openInEditor: (targetPath, editor) => call('system.openInEditor', targetPath, editor),
    openInTerminal: (targetPath) => call('system.openInTerminal', targetPath),
    openPath: (targetPath) => call('system.openPath', targetPath),
    openExternal: (url) => call('system.openExternal', url),
    copyText
  }
}

export function installTauriWorkspaceApi() {
  ;(window as unknown as { workspaceApi: WorkspaceApi }).workspaceApi = api
}

export function hasTauriApi() {
  return typeof window !== 'undefined' && '__TAURI__' in window
}
