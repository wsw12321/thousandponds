import { defineConfig } from '@playwright/test'

export default defineConfig({
  testDir: 'tests',
  testMatch: '*.spec.ts',
  timeout: 60_000,
  expect: { timeout: 9_000 },
  use: {
    baseURL: 'http://127.0.0.1:4198',
    launchOptions: { executablePath: process.env.CHROMIUM_PATH },
    viewport: { width: 1280, height: 820 },
    locale: 'zh-CN',
    actionTimeout: 10_000,
    trace: 'off',
  },
  webServer: {
    command: 'npm exec -- vite preview --host 127.0.0.1 --port 4198 --strictPort',
    url: 'http://127.0.0.1:4198',
    reuseExistingServer: false,
  },
})
