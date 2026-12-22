import { describeUpdateStatus } from '@shared/update'
import { useAppStore } from '@renderer/store/useAppStore'

/**
 * The in-app update notice. Downloading and installing are separate clicks,
 * and the main process asks for confirmation again before it restarts.
 */
export function UpdateNotice() {
  const updateState = useAppStore((state) => state.updateState)
  const dismissedVersion = useAppStore((state) => state.dismissedUpdateVersion)
  const downloadUpdate = useAppStore((state) => state.downloadUpdate)
  const installUpdate = useAppStore((state) => state.installUpdate)
  const dismissUpdateNotice = useAppStore((state) => state.dismissUpdateNotice)

  if (!updateState?.info) return null
  const { status, info, progress, error } = updateState
  if (status !== 'available' && status !== 'downloading' && status !== 'downloaded' && status !== 'installing') return null
  if (dismissedVersion === info.version && status !== 'downloading' && status !== 'installing') return null

  const percent = Math.round((progress ?? 0) * 100)
  const title = status === 'downloaded'
    ? `Update ${info.version} ready`
    : status === 'downloading'
      ? `Downloading update ${info.version}`
      : status === 'installing'
        ? `Installing update ${info.version}`
        : `Update ${info.version} available`
  const openReleaseNotes = () => { void window.workspaceApi.system.openExternal(info.releaseUrl) }

  return (
    <aside className="update-notice" aria-label="Application update">
      <div className="update-notice-head">
        <div className="update-notice-copy" role="status">
          <strong>{title}</strong>
          <p className="muted">{describeUpdateStatus(updateState)}</p>
        </div>
        {(status === 'available' || status === 'downloaded') && (
          <button
            type="button"
            className="update-notice-dismiss"
            aria-label="Hide update notice"
            onClick={dismissUpdateNotice}
          >
            ×
          </button>
        )}
      </div>

      {status === 'downloading' && (
        <div
          className="update-progress"
          role="progressbar"
          aria-label="Update download progress"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={percent}
        >
          <span style={{ width: `${percent}%` }} />
        </div>
      )}

      {error && <p className="update-notice-error" role="alert">{error}</p>}

      <div className="update-notice-actions">
        {status === 'available' && info.assetName && (
          <button type="button" className="solid" onClick={() => void downloadUpdate()}>
            Download update
          </button>
        )}
        {status === 'downloaded' && (
          <button type="button" className="solid" onClick={() => void installUpdate()}>
            Install update…
          </button>
        )}
        {status !== 'installing' && status !== 'downloading' && (
          <button type="button" onClick={openReleaseNotes}>Release notes</button>
        )}
        {status === 'available' && (
          <button type="button" onClick={dismissUpdateNotice}>Later</button>
        )}
      </div>
    </aside>
  )
}
