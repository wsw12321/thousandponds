import { defineConfig } from '@playwright/test'

// The application serves its own UI. No Vite server or mocked Tauri IPC.
export default defineConfig({
  testDir: 'tests',
  testMatch: 'web.e2e.ts',
  outputDir: '../target/web-tests',
  timeout: 60_000,
  expect: { timeout: 10_000 },
  use: {
    launchOptions: { executablePath: process.env.CHROMIUM_PATH },
    viewport: { width: 1280, height: 820 },
    locale: 'zh-CN',
    actionTimeout: 10_000,
    trace: 'off',
  },
})
