import type { UpdateState } from './types'

/** One-line status for the update notice and the settings dialog. */
export function describeUpdateStatus(state: UpdateState): string {
  switch (state.status) {
    case 'checking':
      return 'Checking for updates…'
    case 'available':
      return state.info ? `Version ${state.info.version} is available.` : 'An update is available.'
    case 'downloading':
      return `Downloading${state.info?.version ? ` ${state.info.version}` : ' update'}… ${Math.round((state.progress ?? 0) * 100)}%`
    case 'downloaded':
      return state.info?.version
        ? `Version ${state.info.version} is downloaded and ready to install.`
        : 'The update is downloaded and ready to install.'
    case 'installing':
      return 'Installing update…'
    case 'up-to-date':
      return 'You are running the latest version.'
    case 'error':
      return 'Could not check for updates.'
    default:
      return 'Updates are checked automatically every 15 minutes.'
  }
}
