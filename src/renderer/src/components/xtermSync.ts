import type { Terminal } from '@xterm/xterm'
import { diffTerminalBuffer, sanitizeTerminalBuffer } from '@shared/terminalBuffer'

/** Write to the terminal, keeping the view pinned to the bottom when it was. */
export function writeTerminal(terminal: Terminal, data: string, follow: boolean) {
  if (!data) {
    if (follow) terminal.scrollToBottom()
    return
  }

  const buffer = terminal.buffer.active
  const atBottom = follow || buffer.viewportY >= buffer.baseY
  terminal.write(data, () => {
    if (atBottom) terminal.scrollToBottom()
  })
}

/**
 * Bring a terminal in line with the persisted buffer: append what is new,
 * replace it when it was truncated or rewritten, and clear it when the console
 * was cleared. Returns the buffer the terminal now shows.
 */
export function syncConsoleBuffer(terminal: Terminal, previous: string, next: string): string {
  const buffer = sanitizeTerminalBuffer(next)
  // A cleared console writes an empty buffer on purpose; do not treat it as stale.
  if (buffer === '' && previous !== '') {
    terminal.reset()
    return buffer
  }
  if (buffer === previous) return previous
  if (previous.startsWith(buffer)) return previous

  if (buffer.startsWith(previous)) {
    writeTerminal(terminal, buffer.slice(previous.length), false)
    return buffer
  }

  const sync = diffTerminalBuffer(previous, buffer)
  if (sync.mode === 'noop') return buffer
  if (sync.mode === 'append') {
    writeTerminal(terminal, sync.chunk, false)
    return buffer
  }

  terminal.reset()
  writeTerminal(terminal, sync.chunk, true)
  return buffer
}
