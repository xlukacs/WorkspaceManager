const DOM_RENDERER_LEAK_PATTERN = /\.xterm-dom-renderer-owner-\d+/i
export const TERMINAL_BUFFER_LIMIT = 160_000

export function containsDomRendererLeak(text: string) {
  return DOM_RENDERER_LEAK_PATTERN.test(text)
}

export function sanitizeTerminalBuffer(buffer: string) {
  if (!containsDomRendererLeak(buffer)) return buffer
  return buffer
    .split('\n')
    .filter((line) => !containsDomRendererLeak(line) && !line.includes('.xterm-rows span'))
    .join('\n')
    .trim()
}
