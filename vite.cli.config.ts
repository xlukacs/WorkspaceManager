import { resolve } from 'node:path'
import { defineConfig } from 'vite'

export default defineConfig({
  resolve: {
    alias: {
      '@agent': resolve(__dirname, 'src/agent'),
      '@main': resolve(__dirname, 'src/main'),
      '@shared': resolve(__dirname, 'src/shared')
    }
  },
  build: {
    outDir: resolve(__dirname, 'out/cli'),
    emptyOutDir: true,
    sourcemap: false,
    minify: 'esbuild',
    target: 'node20',
    ssr: resolve(__dirname, 'src/agent/main.ts'),
    rollupOptions: {
      output: {
        entryFileNames: 'index.js',
        chunkFileNames: '[name]-[hash].js',
        banner: '#!/usr/bin/env node',
        // Keep modules the entry and the lazy command chunks share in their own
        // chunk. If Rollup parks them in the entry, a lazy chunk importing the
        // entry deadlocks on its top-level await.
        manualChunks(id) {
          if (id.includes('/src/shared/') || /\/(appClient|loadStore|parseCli)\.ts$/.test(id)) return 'shared'
          return undefined
        }
      },
      external: (id) => id.startsWith('node:') || id === 'electron' || id === 'electron-store' || id === 'node-pty'
    }
  }
})
