(async () => {
  const tauri = window.__TAURI__
  const call = (channel, ...args) => tauri.core.invoke('ipc', { channel, args })
  try {
    const workspaces = await call('workspaces.list')
    const workspace = workspaces[0]
    const list = await call('commands.list', workspace.id)
    const flat = [...list.favorites, ...list.groups.flatMap((group) => group.commands)]
    const target = flat.find((command) => command.name === 'two')
    await call('debug.log', `chain target hasChain=${target.hasChain} prerequisites=${target.prerequisiteTitles}`)
    const session = await call('commands.run', { commandId: target.id })
    setTimeout(async () => {
      const terminals = await call('terminals.list')
      const stored = terminals.find((entry) => entry.id === session.id)
      const text = (stored?.buffer ?? '').replace(/\s+/g, ' ')
      await call('debug.log', `chain done: status=${stored?.status} exit=${stored?.exitCode} one=${text.includes('step-one')} two=${text.includes('step-two')} tail=${text.slice(-100)}`)
    }, 6000)
  } catch (error) {
    await call('debug.log', `automation failed: ${error}`)
  }
})()
