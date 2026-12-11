import { resolve } from 'node:path'
import react from '@vitejs/plugin-react'
import { defineConfig } from 'electron-vite'

export default defineConfig({
  main: {
    define: {
      __BRAZIER_BUILD_COMMIT__: JSON.stringify(
        process.env.BRAZIER_BUILD_COMMIT ?? process.env.GITHUB_SHA ?? ''
      )
    },
    build: {
      rollupOptions: {
        input: resolve(__dirname, 'src/main/index.ts')
      }
    }
  },
  preload: {
    build: {
      rollupOptions: {
        input: resolve(__dirname, 'src/preload/index.ts')
      }
    }
  },
  renderer: {
    define: {
      __BRAZIER_VOICE_ENABLED__: process.env.BRAZIER_ENABLE_VOICE === '1'
    },
    root: resolve(__dirname, 'src/renderer'),
    plugins: [react()],
    build: {
      // AudioWorklet modules have to stay real files served from the app
      // origin: the renderer's CSP allows `script-src 'self'` only, so an
      // inlined `data:` URL would be refused by the worklet loader.
      assetsInlineLimit: (filePath) =>
        filePath.endsWith('Worklet.js') ? false : undefined
    },
    server: {
      port: 5173,
      strictPort: true,
      // `localhost` binds [::1] only on this stack. Chromium then hits
      // 127.0.0.1:5173 and loadURL fails with ERR_FAILED.
      host: '127.0.0.1'
    }
  }
})
