import { useEffect, useState } from 'react'
import { useAppStore } from '@renderer/store/useAppStore'

export function ImportDrawer() {
  const importDrawerOpen = useAppStore((state) => state.importDrawerOpen)
  const importCandidates = useAppStore((state) => state.importCandidates)
  const groups = useAppStore((state) => state.groups)
  const selectedGroupId = useAppStore((state) => state.selectedGroupId)
  const dismissImportDrawer = useAppStore((state) => state.dismissImportDrawer)
  const applyImportSelection = useAppStore((state) => state.applyImportSelection)
  const importError = useAppStore((state) => state.importError)
  const [adding, setAdding] = useState(false)
  const [selectedIds, setSelectedIds] = useState<string[]>(importCandidates.map((candidate) => candidate.rootPath))
  // '' is "No group": new workspaces go to the ungrouped section.
  const defaultGroupId = selectedGroupId !== 'all' && groups.some((group) => group.id === selectedGroupId) ? selectedGroupId : ''
  const [groupId, setGroupId] = useState(defaultGroupId)

  useEffect(() => {
    setSelectedIds(importCandidates.map((candidate) => candidate.rootPath))
    setGroupId(defaultGroupId)
    setAdding(false)
  }, [defaultGroupId, importCandidates])

  if (!importDrawerOpen) return null

  return (
    <div className="drawer-backdrop">
      <div className="drawer">
        <div className="section-head">
          <h2>Add workspaces</h2>
          <span>{importCandidates.length} found</span>
        </div>

        <label className="search">
          <span>Add to group</span>
          <select value={groupId} onChange={(event) => setGroupId(event.target.value)}>
            <option value="">No group</option>
            {groups.map((group) => (
              <option key={group.id} value={group.id}>
                {group.name}
              </option>
            ))}
          </select>
        </label>

        <div className="candidate-list">
          {importCandidates.map((candidate) => (
            <label key={candidate.rootPath} className="candidate-row">
              <input
                type="checkbox"
                checked={selectedIds.includes(candidate.rootPath)}
                onChange={(event) => {
                  setSelectedIds((current) => event.target.checked
                    ? [...current, candidate.rootPath]
                    : current.filter((id) => id !== candidate.rootPath))
                }}
              />
              <div>
                <strong>{candidate.name}</strong>
                <p>{candidate.rootPath}</p>
              </div>
              <span className="candidate-tags">
                {candidate.isGitWorktree && <span className="workspace-meta-badge subtle">worktree</span>}
                {candidate.hasPackageJson && <span className="workspace-meta-badge subtle">package.json</span>}
                <span className="workspace-meta-badge subtle">{candidate.hasGit ? 'git' : 'no git'}</span>
              </span>
            </label>
          ))}
        </div>

        {importError && <p className="drawer-error" role="alert">{importError}</p>}

        <div className="drawer-actions">
          <button type="button" onClick={dismissImportDrawer}>
            Cancel
          </button>
          <button
            type="button"
            className="solid"
            disabled={adding || selectedIds.length === 0}
            onClick={() => {
              setAdding(true)
              // An add failure lands in importError (shown above) and leaves the drawer open for a retry.
              void applyImportSelection(selectedIds, groupId || null).finally(() => setAdding(false))
            }}
          >
            Add {selectedIds.length} {selectedIds.length === 1 ? 'workspace' : 'workspaces'}
          </button>
        </div>
      </div>
    </div>
  )
}
