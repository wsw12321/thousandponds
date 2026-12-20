// Run only on a disposable GitHub Windows VM. No injected IPC, provider request or task.
import { execFile, spawn } from 'node:child_process'
import { once } from 'node:events'
import { existsSync } from 'node:fs'
import { mkdir, mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:net'
import { join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { promisify } from 'node:util'
import { chromium, expect } from '@playwright/test'

if (process.platform !== 'win32' || process.env.GITHUB_ACTIONS !== 'true' ||
    process.env.RUNNER_ENVIRONMENT !== 'github-hosted' ||
    existsSync(join(process.env.LOCALAPPDATA, 'com.water555.thousandponds', 'local-v1'))) {
  throw Error('Expected a disposable Windows runner with an empty application profile')
}

const run = promisify(execFile)
const exe = join(import.meta.dirname, '../../target/debug/thousandponds.exe')
const picker = join(import.meta.dirname, '../../scripts/windows_picker.ps1')
const docs = join(process.env.USERPROFILE, 'Documents')
await mkdir(docs, { recursive: true })
const root = await mkdtemp(join(docs, 'ponds-picker-'))
const plain = join(root, 'Plain folder')
const repo = join(root, 'Git project')
let app, browser
try {
  await mkdir(plain)
  await run('git', ['init', '--quiet', repo])
  const socket = createServer()
  socket.listen(0, '127.0.0.1')
  await once(socket, 'listening')
  const port = socket.address().port
  await new Promise(resolve => socket.close(resolve))
  app = spawn(exe, [], {
    env: {
      ...process.env,
      WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-address=127.0.0.1 --remote-debugging-port=${port}`,
    },
    stdio: 'inherit',
  })
  await once(app, 'spawn')
  let page
  const deadline = Date.now() + 30_000
  while (!page && Date.now() < deadline && app.exitCode === null) {
    if (!browser?.isConnected()) {
      browser = await chromium.connectOverCDP('http://127.0.0.1:' + port, {
        noDefaults: true, timeout: 3000,
      }).catch(() => undefined)
    }
    const pages = browser?.contexts().flatMap(c => c.pages())
      .filter(p => /^http:\/\/tauri\.localhost\/(?:index\.html)?$/.test(p.url())) ?? []
    if (pages.length > 1) throw Error('Multiple main documents')
    page = pages[0]
    if (!page) await delay(250)
  }
  if (!page) throw Error('Debug desktop WebView2 did not start')
  page.setDefaultTimeout(15_000)
  const button = name => page.getByRole('button', { name, exact: true })
  const dialog = page.getByRole('dialog')
  await button('全局设置').click()
  await button('供应商设置').click()
  await button('添加供应商').click()
  await dialog.getByLabel('供应商名称').fill('本机验收')
  await dialog.getByLabel('服务 URL').fill('https://example.invalid/v1')
  await dialog.getByLabel('API Key').fill('only-a-test-credential-42')
  await dialog.getByLabel('自定义模型').fill('test-model')
  await button('保存供应商').click()
  await dialog.waitFor({ state: 'hidden' })
  await button('添加水系').click()
  await dialog.getByLabel('助手名称').fill('选择验收')
  await button('创建助手').click()
  await dialog.waitFor({ state: 'hidden' })

  async function pick(action, folder, expected) {
    await button(action).click()
    await run('powershell.exe', ['-NoProfile', '-NonInteractive', '-File', picker,
      String(app.pid), '为本次助手任务选择本机项目目录（可多选）', folder], { timeout: 25_000 })
    await expect(page.locator('.project-path bdi')).toHaveText(expected, { timeout: 10_000 })
    console.log('PASS  Native Windows folder picker', action, folder === plain ? 'plain' : 'Git')
  }
  await pick('选择项目', plain, plain)
  await pick('更换项目', repo, repo)
  await pick('添加目录', plain, `@1  ${repo}\n@2  ${plain}`)
  await button('移除项目').click()
  await expect(button('选择项目')).toBeEnabled()
} finally {
  await browser?.close().catch(() => {})
  // Closing the window just hides the app. Stop only this test's process.
  if (app?.pid && app.exitCode === null && app.kill()) await once(app, 'exit')
  await rm(root, { recursive: true, force: true, maxRetries: 5 })
}
