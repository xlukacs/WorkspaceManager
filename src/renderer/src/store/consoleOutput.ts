import { TERMINAL_BUFFER_LIMIT, containsDomRendererLeak, sanitizeTerminalBuffer } from '@shared/terminalBuffer'

/**
 * Console scrollback, kept outside the app store on purpose. A dev server
 * prints all day: as store state every chunk rebuilt a 160k string and
 * re-rendered the UI. Here a chunk is one array push plus a write to the
 * terminal that shows it.
 */
interface OutputLog {
  text: string
  pending: string[]
  pendingLength: number
  updatedAt: number
  /**
   * Where the text ends in everything the console printed. The backend sends it
   * with every chunk and snapshot, so text that arrives twice is added once.
   */
  end?: number
  /** The history from before this window started listening has been added. */
  seeded: boolean
  /** The app lists this console, and drops the log when the console goes away. */
  claimed: boolean
}

export interface ConsoleView {
  append: (chunk: string) => void
  /** Show exactly this text, e.g. after the console was cleared. */
  replace: (text: string) => void
  /** The session is gone. */
  dispose: () => void
}

const logs = new Map<string, OutputLog>()
const views = new Map<string, ConsoleView>()
/**
 * Output can arrive before its console is listed, or for one that never is
 * (`wsm run`) or was just closed. Only this many such logs are kept.
 */
const MAX_UNCLAIMED_LOGS = 8

function logFor(sessionId: string) {
  let log = logs.get(sessionId)
  if (!log) {
    log = { text: '', pending: [], pendingLength: 0, updatedAt: 0, seeded: false, claimed: false }
    logs.set(sessionId, log)
    const unclaimed = [...logs].filter(([, entry]) => !entry.claimed)
    if (unclaimed.length > MAX_UNCLAIMED_LOGS) logs.delete(unclaimed[0]![0])
  }
  return log
}

function compact(log: OutputLog) {
  if (log.pending.length > 0) {
    log.text += log.pending.join('')
    log.pending = []
    log.pendingLength = 0
  }
  if (log.text.length > TERMINAL_BUFFER_LIMIT) log.text = log.text.slice(-TERMINAL_BUFFER_LIMIT)
  return log.text
}

export function appendConsoleOutput(sessionId: string, output: string, end?: number | null) {
  if (!output || containsDomRendererLeak(output)) return
  const log = logFor(sessionId)
  let chunk = output
  if (end != null) {
    // A snapshot can be ahead of the events: skip what it already contained.
    if (log.end !== undefined) chunk = output.slice(Math.max(0, log.end - (end - output.length)))
    log.end = Math.max(end, log.end ?? end)
    if (!chunk) return
  }
  log.pending.push(chunk)
  log.pendingLength += chunk.length
  log.updatedAt = Date.now()
  // Trim once per full buffer, so the cost per chunk stays constant.
  if (log.pendingLength > TERMINAL_BUFFER_LIMIT) compact(log)
  views.get(sessionId)?.append(chunk)
}

export function readConsoleOutput(sessionId: string) {
  const log = logs.get(sessionId)
  return log ? compact(log) : ''
}

export function lastConsoleOutputAt(sessionId: string) {
  return logs.get(sessionId)?.updatedAt ?? 0
}

/**
 * Take over a listed console. The first reply that carries its stored history
 * fills in what was printed before this window listened; later ones add nothing.
 */
export function seedConsoleOutput(sessionId: string, snapshot: string, end?: number) {
  const log = logFor(sessionId)
  log.claimed = true
  if (log.seeded || !snapshot) return
  log.seeded = true
  const live = compact(log)
  // Without positions the snapshot is taken as complete.
  const newer = end !== undefined && log.end !== undefined ? Math.max(0, log.end - end) : 0
  log.text = sanitizeTerminalBuffer(snapshot) + (newer > 0 ? live.slice(-newer) : '')
  if (end !== undefined) log.end = Math.max(end, log.end ?? end)
  compact(log)
  if (live !== log.text) views.get(sessionId)?.replace(log.text)
}

/** Clear the text up to `end`; anything printed after that stays. */
export function clearConsoleOutput(sessionId: string, end?: number) {
  const log = logFor(sessionId)
  const newer = end !== undefined && log.end !== undefined ? Math.max(0, log.end - end) : 0
  log.text = newer > 0 ? compact(log).slice(-newer) : ''
  log.pending = []
  log.pendingLength = 0
  if (end !== undefined) log.end = Math.max(end, log.end ?? end)
  log.seeded = true
  views.get(sessionId)?.replace(log.text)
}

/** Forget a removed console: its history here and its terminal. */
export function dropConsoleOutput(sessionId: string) {
  logs.delete(sessionId)
  const view = views.get(sessionId)
  views.delete(sessionId)
  view?.dispose()
}

export function attachConsoleView(sessionId: string, view: ConsoleView) {
  views.set(sessionId, view)
  return () => {
    if (views.get(sessionId) === view) views.delete(sessionId)
  }
}

/** While output streams, a console redraws at most this often (about 30 times a second). */
export const OUTPUT_PACE_MS = 32
/** Output this soon after a keypress is most likely its echo, so it skips the wait. */
const ECHO_WINDOW_MS = 150

export interface PacedWriter {
  write: (chunk: string) => void
  /** Call when the user types, so the reply is drawn without waiting. */
  noteInput: () => void
  /** Drop what is still waiting. */
  discard: () => void
}

/**
 * Spaces out terminal writes while output streams. Every redraw copies the
 * whole window to the screen in WebKitGTK, so drawing each small chunk on its
 * own kept a core busy for a chatty dev server. The first chunk after a pause
 * is written at once.
 */
export function createPacedWriter(write: (text: string) => void): PacedWriter {
  let waiting = ''
  let timer: ReturnType<typeof setTimeout> | undefined
  let lastWriteAt = -Infinity
  let lastInputAt = -Infinity

  const flush = () => {
    clearTimeout(timer)
    timer = undefined
    const text = waiting
    waiting = ''
    if (!text) return
    lastWriteAt = performance.now()
    write(text)
  }

  return {
    write(chunk) {
      waiting += chunk
      const now = performance.now()
      if (now - lastWriteAt >= OUTPUT_PACE_MS || now - lastInputAt < ECHO_WINDOW_MS) {
        flush()
      } else {
        timer ??= setTimeout(flush, OUTPUT_PACE_MS - (now - lastWriteAt))
      }
    },
    noteInput() {
      lastInputAt = performance.now()
    },
    discard() {
      clearTimeout(timer)
      timer = undefined
      waiting = ''
    }
  }
}
