import { describe, expect, it, vi } from 'vitest'
import { killChildProcess, killProcessTree } from './processTree'

describe('processTree', () => {
  it('kills a child process tree when pid is available', () => {
    const child = {
      killed: false,
      pid: 5150,
      kill: vi.fn()
    }
    killChildProcess(child as never)
    expect(child.kill).not.toHaveBeenCalled()
  })

  it('ignores invalid pids', () => {
    expect(() => killProcessTree(undefined)).not.toThrow()
    expect(() => killProcessTree(0)).not.toThrow()
    expect(() => killProcessTree(-1)).not.toThrow()
  })
})
