import { resolve } from 'node:path'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

// Builds the desktop renderer. The Tauri adapter is installed from
// src/renderer/src/main.tsx before the app mounts.
export default defineConfig({
  root: resolve(__dirname, 'src/renderer'),
  plugins: [react()],
  define: {
    // The web-preview demo API is only for `pnpm web`.
    'import.meta.env.VITE_WORKSPACE_MANAGER_WEB_PREVIEW': 'undefined'
  },
  resolve: {
    alias: {
      '@renderer': resolve(__dirname, 'src/renderer/src'),
      '@shared': resolve(__dirname, 'src/shared')
    }
  },
  build: {
    outDir: resolve(__dirname, 'out/renderer'),
    emptyOutDir: true
  },
  server: {
    host: '127.0.0.1',
    port: 5173,
    strictPort: true,
    fs: {
      allow: [resolve(__dirname, 'src')]
    }
  }
})
