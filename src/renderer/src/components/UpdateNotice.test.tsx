// @vitest-environment jsdom
import React from 'react'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { UpdateNotice } from './UpdateNotice'
import { useAppStore } from '@renderer/store/useAppStore'
import type { UpdateState } from '@shared/types'

const initial = useAppStore.getState()
afterEach(() => {
  cleanup()
  useAppStore.setState(initial, true)
  delete (window as { workspaceApi?: unknown }).workspaceApi
})

const available: UpdateState = {
  status: 'available',
  currentVersion: '1.0.0',
  info: {
    version: '1.1.0',
    tagName: 'v1.1.0',
    name: 'Workspace Manager 1.1.0',
    notes: '',
    releaseUrl: 'https://github.com/xlukacs/WorkspaceManager/releases/tag/v1.1.0',
    publishedAt: null,
    assetName: 'setup.exe',
    assetSize: 10
  },
  progress: null,
  error: null,
  lastCheckedAt: null
}

it('downloads first, and installs only from the restart action', async () => {
  const download = vi.fn(async () => available)
  const install = vi.fn(async () => ({ action: 'cancelled' as const, message: '' }))
  Object.defineProperty(window, 'workspaceApi', {
    configurable: true,
    value: { updates: { download, install }, system: { openExternal: vi.fn() } }
  })
  useAppStore.setState({ updateState: available })

  render(<UpdateNotice />)
  fireEvent.click(screen.getByRole('button', { name: 'Download update' }))
  await waitFor(() => expect(download).toHaveBeenCalledOnce())
  expect(install).not.toHaveBeenCalled()

  act(() => { useAppStore.getState().handleUpdateState({ ...available, status: 'downloaded', progress: 1 }) })
  fireEvent.click(screen.getByRole('button', { name: 'Install update…' }))
  await waitFor(() => expect(install).toHaveBeenCalledOnce())
})

it('shows download progress and keeps a dismissed version hidden', () => {
  useAppStore.setState({
    updateState: { ...available, status: 'downloading', progress: 0.4 },
    dismissedUpdateVersion: '1.1.0'
  })
  render(<UpdateNotice />)
  expect(screen.getByRole('progressbar').getAttribute('aria-valuenow')).toBe('40')
  expect(screen.queryByRole('button', { name: 'Download update' })).toBeNull()
})
