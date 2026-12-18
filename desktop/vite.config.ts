import tauri from './src-tauri/tauri.conf.json'
import { defineConfig } from 'vite'
import react from '@vitejs/plugin-react'

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  preview: { headers: { 'Content-Security-Policy': tauri.app.security.csp } },
  server: { host: '127.0.0.1', port: 1420, strictPort: true },
  build: { target: 'safari15.4' },
})
