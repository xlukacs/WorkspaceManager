(async () => {
  const tauri = window.__TAURI__
  const call = (channel, ...args) => tauri.core.invoke('ipc', { channel, args })
  try {
    const workspaces = await call('workspaces.list')
    const workspace = workspaces[0]
    const list = await call('commands.list', workspace.id)
    const flat = [...list.favorites, ...list.groups.flatMap((group) => group.commands)]
    const target = flat.find((command) => command.kind === 'script' && command.name === 'install')
      ?? flat.find((command) => command.kind === 'script')
    const session = await call('commands.run', { commandId: target.id })
    await call('debug.log', `spawned ${target.id} as ${session.id} (${session.shellLine})`)
    setTimeout(async () => {
      const terminals = await call('terminals.list')
      const stored = terminals.find((entry) => entry.id === session.id)
      const tail = (stored?.buffer ?? '').replace(/\s+/g, ' ').slice(-160)
      await call('debug.log', `after run: status=${stored?.status} exit=${stored?.exitCode} buffer=${(stored?.buffer ?? '').length} tail=${tail}`)
    }, 8000)
  } catch (error) {
    await call('debug.log', `automation failed: ${error}`)
  }
})()
