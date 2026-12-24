import { describe, expect, it } from 'vitest'
import {
  containsDomRendererLeak,
  sanitizeTerminalBuffer
} from '@shared/terminalBuffer'

describe('terminalBuffer', () => {
  it('detects dom renderer css leaks', () => {
    expect(containsDomRendererLeak('.xterm-dom-renderer-owner-4 .xterm-rows span {')).toBe(true)
    expect(containsDomRendererLeak('service-1  | listening on :8080')).toBe(false)
  })

  it('strips leaked css lines from buffers', () => {
    const buffer = [
      'service-1  | ready',
      '.xterm-dom-renderer-owner-4 .xterm-rows span { display: inline-block; }',
      'service-1  | http://localhost:8080'
    ].join('\n')

    expect(sanitizeTerminalBuffer(buffer)).toBe([
      'service-1  | ready',
      'service-1  | http://localhost:8080'
    ].join('\n'))
  })
})
