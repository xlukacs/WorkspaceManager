import { describe, expect, it, vi } from 'vitest'
import type { Terminal } from '@xterm/xterm'
import { syncConsoleBuffer } from './xtermSync'

function fakeTerminal() {
  const written: string[] = []
  const terminal = {
    writes: written,
    reset: vi.fn(() => written.splice(0)),
    scrollToBottom: vi.fn(),
    buffer: { active: { viewportY: 0, baseY: 0 } },
    write: vi.fn((data: string, callback?: () => void) => {
      written.push(data)
      callback?.()
    })
  }
  return terminal as unknown as Terminal & typeof terminal
}

describe('syncConsoleBuffer', () => {
  it('clears the terminal when the stored buffer was cleared', () => {
    const terminal = fakeTerminal()
    terminal.write('old output')
    expect(syncConsoleBuffer(terminal, 'old output', '')).toBe('')
    expect(terminal.reset).toHaveBeenCalledOnce()
  })

  it('appends only the new output', () => {
    const terminal = fakeTerminal()
    expect(syncConsoleBuffer(terminal, 'first\n', 'first\nsecond\n')).toBe('first\nsecond\n')
    expect(terminal.writes).toEqual(['second\n'])
    expect(terminal.reset).not.toHaveBeenCalled()
  })

  it('rewrites the terminal when the buffer was truncated', () => {
    const terminal = fakeTerminal()
    const truncated = 'tail only'
    syncConsoleBuffer(terminal, 'a much longer previous buffer', truncated)
    expect(terminal.reset).toHaveBeenCalledOnce()
    expect(terminal.writes.at(-1)).toBe(truncated)
  })

  it('ignores a stale shorter buffer that is a prefix of the terminal content', () => {
    const terminal = fakeTerminal()
    expect(syncConsoleBuffer(terminal, 'complete output', 'complete')).toBe('complete output')
    expect(terminal.write).not.toHaveBeenCalled()
    expect(terminal.reset).not.toHaveBeenCalled()
  })
})
