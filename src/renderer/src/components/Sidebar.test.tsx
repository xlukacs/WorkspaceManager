// @vitest-environment jsdom

import React from 'react'
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, describe, expect, it, vi } from 'vitest'
import type { TerminalSession, UpdateState } from '@shared/types'
import { workspaceFromLegacy } from '@shared/workspaceModel'
import { Sidebar } from '@renderer/components/Sidebar'
import { useAppStore } from '@renderer/store/useAppStore'

const initialState = useAppStore.getState()

// v11-shaped fixture, converted the same way the store migration does.
const workspace = workspaceFromLegacy({
  id: 'project',
  name: 'demo',
  nameOverride: null,
  order: 0,
  rootPath: '/tmp/demo',
  groupIds: [],
  packageManager: 'pnpm',
  isMonorepo: false,
  rootScripts: {},
  workspacePackages: [],
  docker: null,
  pythonEnvironment: null,
  commandChains: {},
  favoriteCommandIds: [],
  lastScanAt: 1,
  quickLinks: [],
  gitSummary: null,
  gitWorktrees: [],
  gitWorktreesRoot: null
}, null)

function terminal(id: string, status: TerminalSession['status'], workspacePaused: boolean): TerminalSession {
  return {
    id,
    projectId: null,
    workspaceId: workspace.id,
    commandId: `project::root::${id}`,
    title: id,
    pinned: false,
    workspacePaused,
    worktreePath: null,
    cwd: workspace.rootPath,
    shellLine: `pnpm run ${id}`,
    pythonEnvironment: null,
    status,
    createdAt: 1,
    updatedAt: 1,
    exitCode: null,
    buffer: '',
    restorable: true
  }
}

afterEach(() => {
  cleanup()
  useAppStore.setState(initialState, true)
})

describe('Sidebar project pause control', () => {
  it('keeps the pause action when a project has both running and paused consoles', () => {
    const pauseWorkspaceTerminals = vi.fn(async () => undefined)
    const resumeWorkspaceTerminals = vi.fn(async () => undefined)
    useAppStore.setState({
      ...initialState,
      workspaces: [workspace],
      sidebarCollapsed: true,
      terminals: [
        terminal('dev', 'running', false),
        terminal('previous-dev', 'stopped', true)
      ],
      pauseWorkspaceTerminals,
      resumeWorkspaceTerminals
    }, true)

    render(<Sidebar />)

    fireEvent.click(screen.getByRole('button', { name: 'Pause workspace consoles: demo' }))

    expect(pauseWorkspaceTerminals).toHaveBeenCalledWith(workspace.id)
    expect(resumeWorkspaceTerminals).not.toHaveBeenCalled()
  })
})

describe('Sidebar update control', () => {
  const updateInfo = {
    version: '1.1.0',
    tagName: 'v1.1.0',
    name: 'Workspace Manager 1.1.0',
    notes: '',
    releaseUrl: 'https://github.com/xlukacs/WorkspaceManager/releases/tag/v1.1.0',
    publishedAt: null,
    assetName: 'Workspace Manager-1.1.0-x64.deb',
    assetSize: 10
  }
  const updateState = (patch: Partial<UpdateState>): UpdateState => ({
    status: 'available',
    currentVersion: '1.0.0',
    info: updateInfo,
    progress: null,
    error: null,
    lastCheckedAt: null,
    ...patch
  })

  it('offers download, shows progress, then offers the restart', async () => {
    const downloadUpdate = vi.fn(async () => undefined)
    const installUpdate = vi.fn(async () => undefined)
    useAppStore.setState({ updateState: updateState({}), sidebarCollapsed: false, downloadUpdate, installUpdate })

    render(<Sidebar />)
    fireEvent.click(screen.getByRole('button', { name: 'Download update 1.1.0' }))
    expect(downloadUpdate).toHaveBeenCalledOnce()
    expect(installUpdate).not.toHaveBeenCalled()

    act(() => { useAppStore.setState({ updateState: updateState({ status: 'downloading', progress: 0.42 }) }) })
    const downloading = screen.getByRole('button', { name: 'Downloading update 1.1.0…' })
    expect(downloading.textContent).toContain('42%')
    expect((downloading as HTMLButtonElement).disabled).toBe(true)

    act(() => { useAppStore.setState({ updateState: updateState({ status: 'downloaded', progress: 1 }) }) })
    fireEvent.click(screen.getByRole('button', { name: 'Install update 1.1.0' }))
    expect(installUpdate).toHaveBeenCalledOnce()
  })

  it('hides the update action when there is no update', () => {
    useAppStore.setState({ updateState: updateState({ status: 'up-to-date', info: null }), sidebarCollapsed: false })
    render(<Sidebar />)
    expect(screen.queryByRole('button', { name: /Download update|Restart and install/ })).toBeNull()
  })
})
