import { resolve } from 'node:path'
import react from '@vitejs/plugin-react'
import { defineConfig, externalizeDepsPlugin } from 'electron-vite'

export default defineConfig({
  main: {
    plugins: [externalizeDepsPlugin()],
    build: { minify: 'esbuild' },
    resolve: {
      alias: {
        '@agent': resolve(__dirname, 'src/agent'),
        '@main': resolve(__dirname, 'src/main'),
        '@shared': resolve(__dirname, 'src/shared')
      }
    }
  },
  preload: {
    plugins: [externalizeDepsPlugin()],
    build: { minify: 'esbuild' },
    resolve: {
      alias: {
        '@preload': resolve(__dirname, 'src/preload'),
        '@shared': resolve(__dirname, 'src/shared')
      }
    }
  },
  renderer: {
    plugins: [react()],
    define: {
      // Electron never installs the web-preview demo API, so the browser mock
      // and its dynamic import are dropped from this bundle.
      'import.meta.env.VITE_WORKSPACE_MANAGER_WEB_PREVIEW': 'undefined'
    },
    resolve: {
      alias: {
        '@renderer': resolve(__dirname, 'src/renderer/src'),
        '@shared': resolve(__dirname, 'src/shared')
      }
    },
    server: {
      fs: {
        allow: [resolve(__dirname, 'src')]
      }
    }
  }
})
