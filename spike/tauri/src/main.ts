import '@xterm/xterm/css/xterm.css'
import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'

// withGlobalTauri exposes the Tauri API; the real app would use @tauri-apps/api.
const { invoke } = (window as unknown as { __TAURI__: { core: { invoke: (command: string, args?: Record<string, unknown>) => Promise<unknown> } } }).__TAURI__.core
const { listen } = (window as unknown as { __TAURI__: { event: { listen: (event: string, handler: (event: { payload: unknown }) => void) => Promise<() => void> } } }).__TAURI__.event

interface PtyOutput { id: string; chunk: string }
interface PtyExit { id: string; code: number }

async function main() {
  const terminal = new Terminal({
    cursorBlink: true,
    fontFamily: 'monospace',
    fontSize: 13,
    theme: { background: '#121416', foreground: '#dfe2e6' }
  })
  const fitAddon = new FitAddon()
  terminal.loadAddon(fitAddon)
  terminal.open(document.getElementById('terminal')!)
  fitAddon.fit()

  const id = await invoke('pty_spawn', {
    shell: 'bash',
    cwd: '/tmp',
    cols: terminal.cols,
    rows: terminal.rows,
    env: { TERM: 'xterm-256color' }
  }) as string

  await listen('pty://output', (event) => {
    const payload = event.payload as PtyOutput
    if (payload.id === id) terminal.write(payload.chunk)
  })
  await listen('pty://exit', (event) => {
    const payload = event.payload as PtyExit
    if (payload.id === id) terminal.write(`\r\n[exited ${payload.code}]\r\n`)
  })

  terminal.onData((data) => { void invoke('pty_write', { id, data }) })
  terminal.onResize(({ cols, rows }) => { void invoke('pty_resize', { id, cols, rows }) })
  window.addEventListener('resize', () => fitAddon.fit())
}

void main()
