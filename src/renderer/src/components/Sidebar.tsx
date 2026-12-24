import React, { Fragment, memo, useMemo, type MouseEvent, type ReactNode } from 'react'
import { Download, FolderPlus, PanelLeftClose, PanelLeftOpen, Pause, Play, RefreshCw, Settings } from 'lucide-react'
import { AppLogo } from '@renderer/components/AppLogo'
import { SidebarTree } from '@renderer/components/SidebarTree'
import { useAppStore, useVisibleWorkspaces } from '@renderer/store/useAppStore'
import type { UpdateState } from '@shared/types'

interface UpdateButtonModel {
  label: string
  title: string
  icon: ReactNode
  className: string
  disabled?: boolean
  onClick?: () => void
}

/** Compact view of the updater state for the sidebar footer. */
function updateButtonModel(
  state: UpdateState | null,
  actions: { download: () => void; install: () => void; openRelease: (url: string) => void }
): UpdateButtonModel | null {
  const info = state?.info
  if (!state || !info) return null

  switch (state.status) {
    case 'available':
      return info.assetName
        ? {
            label: 'Update',
            title: `Download update ${info.version}`,
            icon: <Download size={16} strokeWidth={1.75} aria-hidden="true" />,
            className: 'is-available',
            onClick: actions.download
          }
        : {
            label: 'Release',
            title: `No installer for this platform was attached to ${info.version}; open the release notes`,
            icon: <Download size={16} strokeWidth={1.75} aria-hidden="true" />,
            className: 'is-available',
            onClick: () => actions.openRelease(info.releaseUrl)
          }
    case 'downloading':
      return {
        label: `${Math.round((state.progress ?? 0) * 100)}%`,
        title: `Downloading update ${info.version}…`,
        icon: <Download size={16} strokeWidth={1.75} aria-hidden="true" />,
        className: 'is-downloading',
        disabled: true
      }
    case 'downloaded':
      return {
        label: 'Install',
        title: `Install update ${info.version}`,
        icon: <RefreshCw size={16} strokeWidth={1.75} aria-hidden="true" />,
        className: 'is-ready',
        onClick: actions.install
      }
    case 'installing':
      return {
        label: 'Installing',
        title: `Installing ${info.version}…`,
        icon: <RefreshCw size={16} strokeWidth={1.75} className="update-spin" aria-hidden="true" />,
        className: 'is-installing',
        disabled: true
      }
    default:
      return null
  }
}

function workspaceMonogram(name: string) {
  const parts = name.split(/[\s_-]+/).filter(Boolean)
  if (parts.length === 0) return 'P'
  if (parts.length === 1) return parts[0].slice(0, 1).toUpperCase()
  return `${parts[0][0] ?? ''}${parts[1][0] ?? ''}`.toUpperCase()
}

function beginSidebarAction(event: MouseEvent<HTMLButtonElement>) {
  event.preventDefault()
  event.stopPropagation()
}

export const Sidebar = memo(function Sidebar() {
  const setSettingsOpen = useAppStore((state) => state.setSettingsOpen)
  const groups = useAppStore((state) => state.groups)
  const selectedWorkspaceId = useAppStore((state) => state.selectedWorkspaceId)
  const sidebarCollapsed = useAppStore((state) => state.sidebarCollapsed)
  const toggleSidebar = useAppStore((state) => state.toggleSidebar)
  const setSelectedWorkspace = useAppStore((state) => state.setSelectedWorkspace)
  const importWorkspaces = useAppStore((state) => state.importWorkspaces)
  const toggleWorkspacePause = useAppStore((state) => state.toggleWorkspacePause)
  const updateState = useAppStore((state) => state.updateState)
  const downloadUpdate = useAppStore((state) => state.downloadUpdate)
  const installUpdate = useAppStore((state) => state.installUpdate)
  const runningConsoleKey = useAppStore((state) =>
    state.terminals
      .filter((session) => session.status === 'running')
      .map((session) => session.workspaceId)
      .sort()
      .join(',')
  )
  const pausedConsoleKey = useAppStore((state) =>
    state.terminals
      .filter((session) => session.workspacePaused)
      .map((session) => session.workspaceId)
      .sort()
      .join(',')
  )
  const workspaces = useVisibleWorkspaces()
  const groupColors = useMemo(() => new Map(groups.map((group) => [group.id, group.color])), [groups])
  const runningConsoleWorkspaceIds = useMemo(
    () => new Set(runningConsoleKey.split(',').filter(Boolean)),
    [runningConsoleKey]
  )
  const pausedConsoleWorkspaceIds = useMemo(
    () => new Set(pausedConsoleKey.split(',').filter(Boolean)),
    [pausedConsoleKey]
  )

  const isWorkspacePaused = (workspaceId: string) =>
    pausedConsoleWorkspaceIds.has(workspaceId) && !runningConsoleWorkspaceIds.has(workspaceId)

  const updateButton = updateButtonModel(updateState, {
    download: () => void downloadUpdate(),
    install: () => void installUpdate(),
    openRelease: (url) => void window.workspaceApi.system.openExternal(url)
  })
  const updateBadge = sidebarCollapsed && updateState?.status === 'downloading'
    ? `${Math.round((updateState.progress ?? 0) * 100)}%`
    : null
  const updateDot = sidebarCollapsed && (updateState?.status === 'available' || updateState?.status === 'downloaded')

  function renderWorkspacePauseButton(workspaceId: string, workspaceName: string) {
    const hasRunning = runningConsoleWorkspaceIds.has(workspaceId)
    const isPaused = isWorkspacePaused(workspaceId)
    if (!isPaused && !hasRunning) return null
    const label = isPaused ? 'Resume workspace consoles' : 'Pause workspace consoles'

    return (
      <button
        type="button"
        className={`project-pause-button compact${isPaused ? ' is-paused' : ''}`}
        title={`${label}: ${workspaceName}`}
        aria-label={`${label}: ${workspaceName}`}
        onClick={(event) => {
          beginSidebarAction(event)
          void toggleWorkspacePause(workspaceId)
        }}
      >
        {isPaused
          ? <Play size={12} strokeWidth={2} aria-hidden="true" />
          : <Pause size={12} strokeWidth={2} aria-hidden="true" />}
      </button>
    )
  }

  const footer = (
    <div className="sidebar-footer">
      <button
        type="button"
        className="sidebar-footer-button"
        onClick={() => importWorkspaces('folders')}
        title="Add folders"
        aria-label="Add folders"
      >
        <FolderPlus size={16} strokeWidth={1.75} aria-hidden="true" />
        {!sidebarCollapsed && <span>Add folders</span>}
      </button>
      <div className="sidebar-footer-row">
        <button
          type="button"
          className="sidebar-footer-button"
          title="Settings"
          aria-label="Settings"
          onClick={() => setSettingsOpen(true)}
        >
          <Settings size={16} strokeWidth={1.75} aria-hidden="true" />
          {!sidebarCollapsed && <span>Settings</span>}
        </button>
        {updateButton && (
          <button
            type="button"
            className={`sidebar-footer-button sidebar-update-button ${updateButton.className}`}
            title={updateButton.title}
            aria-label={updateButton.title}
            disabled={updateButton.disabled}
            onClick={updateButton.onClick}
          >
            {updateButton.icon}
            {!sidebarCollapsed && <span>{updateButton.label}</span>}
            {updateBadge && <span className="sidebar-update-badge" aria-hidden="true">{updateBadge}</span>}
            {updateDot && <span className="sidebar-update-dot" aria-hidden="true" />}
          </button>
        )}
      </div>
    </div>
  )

  return (
    <aside className={`sidebar ${sidebarCollapsed ? 'collapsed' : ''}`}>
      {sidebarCollapsed ? (
        <div className="sidebar-collapsed-stack">
          <div className="sidebar-collapsed-top">
            <div className="sidebar-wordmark-rail">
              <AppLogo className="sidebar-collapsed-logo" />
            </div>
            <button
              type="button"
              className="sidebar-toggle-button"
              title="Expand sidebar"
              aria-label="Expand sidebar"
              onClick={toggleSidebar}
            >
              <PanelLeftOpen size={18} strokeWidth={1.75} aria-hidden="true" />
            </button>
          </div>
          <div className="collapsed-projects">
            {workspaces.map((workspace) => (
              <div key={workspace.id} className="collapsed-project-shell">
                <button
                  type="button"
                  className={`project-avatar ${selectedWorkspaceId === workspace.id ? 'active' : ''}${runningConsoleWorkspaceIds.has(workspace.id) ? ' has-running-console' : ''}${isWorkspacePaused(workspace.id) ? ' is-paused' : ''}`}
                  onClick={() => setSelectedWorkspace(workspace.id)}
                  title={
                    isWorkspacePaused(workspace.id)
                      ? `${workspace.name} — consoles paused`
                      : runningConsoleWorkspaceIds.has(workspace.id)
                        ? `${workspace.name} — console running`
                        : workspace.name
                  }
                  aria-label={workspace.name}
                  style={workspace.groupId && groupColors.get(workspace.groupId)
                    ? { boxShadow: `inset 3px 0 0 ${groupColors.get(workspace.groupId)}` }
                    : undefined}
                >
                  {workspaceMonogram(workspace.name)}
                </button>
                {renderWorkspacePauseButton(workspace.id, workspace.name)}
              </div>
            ))}
          </div>
          {footer}
        </div>
      ) : (
        <Fragment>
          <div className="sidebar-header compact">
            <p className="sidebar-wordmark">
              <AppLogo decorative className="sidebar-wordmark-logo" />
              <span>Workspace Manager</span>
            </p>
            <button
              type="button"
              className="sidebar-toggle-button"
              title="Collapse sidebar"
              aria-label="Collapse sidebar"
              onClick={toggleSidebar}
            >
              <PanelLeftClose size={18} strokeWidth={1.75} aria-hidden="true" />
            </button>
          </div>

          <div className="sidebar-sections">
            <SidebarTree />
          </div>

          {footer}
        </Fragment>
      )}
    </aside>
  )
})
