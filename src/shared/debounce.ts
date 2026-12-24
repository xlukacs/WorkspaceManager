export function createDebounced(fn: () => void, waitMs: number) {
  let timer: ReturnType<typeof setTimeout> | undefined

  const run = () => {
    timer = undefined
    fn()
  }

  const debounced = () => {
    if (timer !== undefined) clearTimeout(timer)
    timer = setTimeout(run, waitMs)
  }

  debounced.flush = () => {
    if (timer === undefined) return
    clearTimeout(timer)
    run()
  }

  debounced.cancel = () => {
    if (timer === undefined) return
    clearTimeout(timer)
    timer = undefined
  }

  return debounced
}
