import { describe, expect, it } from 'vitest'
import { describeUpdateStatus } from '@shared/update'
import type { UpdateState } from '@shared/types'

const base: UpdateState = {
  status: 'idle',
  currentVersion: '1.0.0',
  info: {
    version: '1.2.0',
    tagName: 'v1.2.0',
    name: 'Workspace Manager 1.2.0',
    notes: '',
    releaseUrl: 'https://github.com/xlukacs/WorkspaceManager/releases/tag/v1.2.0',
    publishedAt: null,
    assetName: 'workspace-manager.deb',
    assetSize: 100
  },
  progress: null,
  error: null,
  lastCheckedAt: null
}

describe('describeUpdateStatus', () => {
  it('reports download progress', () => {
    expect(describeUpdateStatus({ ...base, status: 'downloading', progress: 0.42 })).toContain('42%')
    expect(describeUpdateStatus({ ...base, status: 'downloaded' })).toContain('1.2.0')
    expect(describeUpdateStatus({ ...base, status: 'up-to-date' })).toContain('latest version')
    expect(describeUpdateStatus({ ...base, status: 'available' })).toContain('1.2.0')
    expect(describeUpdateStatus({ ...base, status: 'error' })).toContain('Could not check')
  })
})
