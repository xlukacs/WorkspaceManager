import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { TERMINAL_BUFFER_LIMIT } from '@shared/terminalBuffer'
import {
  appendConsoleOutput,
  attachConsoleView,
  clearConsoleOutput,
  createPacedWriter,
  dropConsoleOutput,
  OUTPUT_PACE_MS,
  readConsoleOutput,
  seedConsoleOutput
} from './consoleOutput'

const id = 'session'

function view() {
  return { append: vi.fn(), replace: vi.fn(), dispose: vi.fn() }
}

afterEach(() => dropConsoleOutput(id))

describe('console output log', () => {
  it('feeds the attached view and keeps the text for later ones', () => {
    const first = view()
    const detach = attachConsoleView(id, first)
    appendConsoleOutput(id, 'one\n')
    detach()
    appendConsoleOutput(id, 'two\n')
    expect(first.append.mock.calls).toEqual([['one\n']])
    expect(readConsoleOutput(id)).toBe('one\ntwo\n')
  })

  it('keeps the newest output when a console prints more than the limit', () => {
    for (let index = 0; index < 50; index += 1) appendConsoleOutput(id, String(index % 10).repeat(10_000))
    const text = readConsoleOutput(id)
    expect(text).toHaveLength(TERMINAL_BUFFER_LIMIT)
    expect(text.endsWith('8'.repeat(10_000) + '9'.repeat(10_000))).toBe(true)
  })

  it('adds stored history once, before output that arrived earlier', () => {
    appendConsoleOutput(id, 'live\n', 13)
    seedConsoleOutput(id, 'history\n', 8)
    seedConsoleOutput(id, 'a later snapshot is ignored', 99)
    expect(readConsoleOutput(id)).toBe('history\nlive\n')
  })

  it('does not repeat output the snapshot already contains', () => {
    appendConsoleOutput(id, 'tick\n', 17)
    appendConsoleOutput(id, 'tick 2\n', 24)
    seedConsoleOutput(id, 'boot\ntick 0\ntick\n', 17)
    expect(readConsoleOutput(id)).toBe('boot\ntick 0\ntick\ntick 2\n')
  })

  it('skips events for output a newer snapshot already contained', () => {
    const attached = view()
    attachConsoleView(id, attached)
    appendConsoleOutput(id, 'A\n', 2)
    seedConsoleOutput(id, 'A\nB\n', 4)
    appendConsoleOutput(id, 'B\n', 4)
    appendConsoleOutput(id, 'C\n', 6)
    expect(readConsoleOutput(id)).toBe('A\nB\nC\n')
    expect(attached.append.mock.calls).toEqual([['A\n'], ['C\n']])
  })

  it('keeps output printed after the console was cleared', () => {
    appendConsoleOutput(id, 'old\n', 4)
    appendConsoleOutput(id, 'new\n', 8)
    clearConsoleOutput(id, 4)
    expect(readConsoleOutput(id)).toBe('new\n')
  })

  it('keeps only a few logs for consoles the app does not list', () => {
    seedConsoleOutput(id, 'listed\n', 7)
    for (let run = 0; run < 100; run += 1) appendConsoleOutput(`run-${run}`, 'output')
    expect(readConsoleOutput('run-0')).toBe('')
    expect(readConsoleOutput('run-99')).toBe('output')
    expect(Array.from({ length: 100 }, (_, run) => readConsoleOutput(`run-${run}`)).filter(Boolean)).toHaveLength(8)
    expect(readConsoleOutput(id)).toBe('listed\n')
    for (let run = 0; run < 100; run += 1) dropConsoleOutput(`run-${run}`)
  })

  it('ignores leaked renderer styles', () => {
    appendConsoleOutput(id, '.xterm-dom-renderer-owner-4 .xterm-rows span {')
    expect(readConsoleOutput(id)).toBe('')
  })

  it('clears the view with the text and disposes it when the session is removed', () => {
    const attached = view()
    attachConsoleView(id, attached)
    appendConsoleOutput(id, 'old')
    clearConsoleOutput(id)
    expect(attached.replace).toHaveBeenCalledWith('')
    expect(readConsoleOutput(id)).toBe('')
    dropConsoleOutput(id)
    expect(attached.dispose).toHaveBeenCalledOnce()
  })
})

describe('paced console writes', () => {
  beforeEach(() => vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] }))
  afterEach(() => vi.useRealTimers())

  it('writes the first chunk at once and gathers the rest of a stream in order', () => {
    const write = vi.fn()
    const output = createPacedWriter(write)
    output.write('a')
    expect(write.mock.calls).toEqual([['a']])
    output.write('b')
    vi.advanceTimersByTime(8)
    output.write('c')
    expect(write).toHaveBeenCalledTimes(1)
    vi.advanceTimersByTime(OUTPUT_PACE_MS)
    expect(write.mock.calls).toEqual([['a'], ['bc']])
    vi.advanceTimersByTime(OUTPUT_PACE_MS)
    output.write('d')
    expect(write.mock.calls).toEqual([['a'], ['bc'], ['d']])
  })

  it('does not delay the echo of a keypress', () => {
    const write = vi.fn()
    const output = createPacedWriter(write)
    output.write('a')
    output.write('b')
    output.noteInput()
    output.write('x')
    expect(write.mock.calls).toEqual([['a'], ['bx']])
    vi.advanceTimersByTime(OUTPUT_PACE_MS)
    expect(write).toHaveBeenCalledTimes(2)
  })

  it('drops waiting output when the console is cleared', () => {
    const write = vi.fn()
    const output = createPacedWriter(write)
    output.write('a')
    output.write('old')
    output.discard()
    vi.advanceTimersByTime(OUTPUT_PACE_MS)
    expect(write.mock.calls).toEqual([['a']])
  })
})
