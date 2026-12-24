import { afterEach, describe, expect, it, vi } from 'vitest'
import { createDebounced } from '@shared/debounce'

describe('createDebounced', () => {
  afterEach(() => {
    vi.useRealTimers()
  })

  it('runs once after the wait, not on every call', () => {
    vi.useFakeTimers()
    const fn = vi.fn()
    const debounced = createDebounced(fn, 250)

    debounced()
    debounced()
    debounced()
    expect(fn).not.toHaveBeenCalled()

    vi.advanceTimersByTime(249)
    expect(fn).not.toHaveBeenCalled()

    vi.advanceTimersByTime(1)
    expect(fn).toHaveBeenCalledOnce()
  })

  it('flush runs a pending callback immediately', () => {
    vi.useFakeTimers()
    const fn = vi.fn()
    const debounced = createDebounced(fn, 250)

    debounced()
    debounced.flush()
    expect(fn).toHaveBeenCalledOnce()

    vi.advanceTimersByTime(250)
    expect(fn).toHaveBeenCalledOnce()
  })

  it('cancel drops a pending callback', () => {
    vi.useFakeTimers()
    const fn = vi.fn()
    const debounced = createDebounced(fn, 250)

    debounced()
    debounced.cancel()
    vi.advanceTimersByTime(250)
    expect(fn).not.toHaveBeenCalled()
  })
})
