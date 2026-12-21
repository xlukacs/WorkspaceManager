(async () => {
  const tauri = window.__TAURI__
  const call = (channel, ...args) => tauri.core.invoke('ipc', { channel, args })
  try {
    const workspaces = await call('workspaces.list')
    const workspace = workspaces[0]
    const created = await call('git.createWorktree', { workspaceId: workspace.id, branch: 'spike-branch', createBranch: true })
    await call('debug.log', `created ${created.worktreePath} -> ${created.workspace.gitWorktrees.map((entry) => entry.branch || entry.path).join(', ')}`)
    const removed = await call('git.removeWorktree', { workspaceId: workspace.id, worktreePath: created.worktreePath })
    await call('debug.log', `removed -> remaining ${removed.workspace.gitWorktrees.map((entry) => entry.branch || entry.path).join(', ')}`)
  } catch (error) {
    await call('debug.log', `automation failed: ${error}`)
  }
})()
