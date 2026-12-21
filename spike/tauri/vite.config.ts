import { resolve } from 'node:path'
import { defineConfig } from 'vite'

// Spike frontend: xterm.js talking to the Rust pty commands.
export default defineConfig({
  root: resolve(__dirname, 'src'),
  build: {
    outDir: resolve(__dirname, 'dist'),
    emptyOutDir: true
  }
})
