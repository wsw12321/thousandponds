import { execFileSync, spawn } from 'node:child_process'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test as base, expect, type Page } from '@playwright/test'
import type { Command, Reply } from '../src/ipc'

// Keep the browser bridge test-only. The Rust example uses the desktop dispatcher
// with a temporary file database and offline model, CLI, login and vault fixtures.
export function start(gateway?: { port: number; open: (authorization: string) => void }) {
  const meta = execFileSync(
    'cargo',
    [
      'metadata',
      '--no-deps',
      '--format-version=1',
      '--locked',
      '--manifest-path',
      '../crates/runtime/Cargo.toml',
    ],
    { encoding: 'utf8' },
  )
  const bin = join(
    JSON.parse(meta).target_directory,
    'debug',
    'examples',
    process.platform === 'win32' ? 'desktop_fixture.exe' : 'desktop_fixture',
  )
  const proc = spawn(bin, [], {
    stdio: ['pipe', 'pipe', 'inherit'],
    env: { ...process.env, THOUSANDPONDS_CONNECT_FIXTURE_PORT: gateway?.port.toString() },
  })
  const exited = new Promise((resolve) => proc.once('exit', resolve))
  const lines = createInterface({ input: proc.stdout })[Symbol.asyncIterator]()
  let chain = Promise.resolve()
  function dispatch(request: Command) {
    const result = chain.then(async () => {
      proc.stdin.write(JSON.stringify(request) + '\n')
      const line = await lines.next()
      if (line.done) throw new Error('桌面测试进程提前退出')
      // Only the test's simulated OS browser receives the authorization URL.
      const { fixtureAuthorization, ...reply } = JSON.parse(line.value) as Reply & { fixtureAuthorization?: string }
      if (fixtureAuthorization) gateway?.open(fixtureAuthorization)
      return reply
    })
    chain = result.then(
      () => {},
      () => {},
    )
    return result
  }
  return {
    dispatch,
    async close() {
      await chain
      proc.stdin.end()
      expect(await exited).toBe(0)
    },
  }
}

export async function connect(page: Page, send: (request: Command) => Promise<Reply>) {
  await page.exposeFunction('fixture', send)
  await page.addInitScript(() => {
    const host = window as unknown as { fixture: (request: Command) => Promise<Reply> }
    Object.assign(window, {
      __TAURI_INTERNALS__: {
        invoke: (name: string, body: { request: Command }) => {
          if (name !== 'dispatch') throw Error()
          return host.fixture(body.request)
        },
      },
    })
  })
  await page.goto('/')
}

export const test = base.extend<{ app: Page }>({
  app: async ({ page, baseURL }, use) => {
    const runtime = start()
    const errors: string[] = []
    page.on('pageerror', (e) => errors.push(e.message))
    page.on('request', (r) => {
      if (new URL(r.url()).origin !== baseURL) errors.push('检测到外发请求')
    })
    try {
      await connect(page, runtime.dispatch)
      await use(page)
      expect(errors).toEqual([])
    } finally {
      await page.close()
      await runtime.close()
    }
  },
})
export { expect }
