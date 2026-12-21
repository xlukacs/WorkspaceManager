// Loads the real renderer from src/renderer on top of the Tauri adapter.
import { installTauriWorkspaceApi } from './workspaceApi'

installTauriWorkspaceApi()
// Dynamic on purpose: the adapter must be installed before the app renders.
void import('@renderer/main')
