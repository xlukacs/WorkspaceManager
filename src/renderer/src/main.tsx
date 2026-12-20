import '@fontsource/ibm-plex-sans/latin-400.css'
import '@fontsource/ibm-plex-sans/latin-500.css'
import '@fontsource/ibm-plex-sans/latin-600.css'
import '@fontsource/ibm-plex-mono/latin-400.css'
import '@fontsource/ibm-plex-mono/latin-500.css'
import '@xterm/xterm/css/xterm.css'
import ReactDOM from 'react-dom/client'
import { App } from '@renderer/App'
import { prepareWorkspaceApi } from '@renderer/browser/webPreview'
import '@renderer/styles.css'
import appLogo from '../../assets/logo.png'

const favicon = document.querySelector<HTMLLinkElement>('link[rel="icon"]') ?? document.createElement('link')
favicon.rel = 'icon'
favicon.type = 'image/png'
favicon.href = appLogo
if (!favicon.parentNode) {
  document.head.appendChild(favicon)
}

const root = ReactDOM.createRoot(document.getElementById('root')!)
// The web preview installs its demo API before rendering. In Electron the
// condition is compiled away, so the demo module never enters the bundle.
if (import.meta.env.VITE_WORKSPACE_MANAGER_WEB_PREVIEW === 'true') {
  void prepareWorkspaceApi(true).then(() => root.render(<App />))
} else {
  root.render(<App />)
}
