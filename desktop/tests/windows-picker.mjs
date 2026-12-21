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
const child = join(plain, 'Nested project')
let app, browser, page

async function launch() {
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
  page = undefined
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
}
async function stop() {
  await browser?.close().catch(() => {})
  // Closing the window just hides the app. Stop only this test's process.
  if (app?.pid && app.exitCode === null && app.kill()) await once(app, 'exit')
}

try {
  // Reproduce the inherited Users Modify rule that blocked the .13 picker.
  await run('icacls.exe', [root, '/grant', '*S-1-5-32-545:(OI)(CI)(M)'])
  await mkdir(child, { recursive: true })
  await run('git', ['init', '--quiet', repo])
  await launch()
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

  async function pick(action, folder, decision, expected = folder) {
    await button(action).click()
    await run('powershell.exe', ['-NoProfile', '-NonInteractive', '-File', picker,
      String(app.pid), '为本次助手任务选择项目目录（可多选）', folder], { timeout: 25_000 })
    const trust = page.getByRole('dialog', { name: '信任项目目录？', exact: true })
    if (decision) {
      await expect(trust.locator('bdi')).toHaveText([folder], { timeout: 10_000 })
      await trust.getByRole('button', { name: decision, exact: true }).click()
      await trust.waitFor({ state: 'hidden' })
    }
    if (decision === '取消') {
      await expect(button('选择项目')).toBeEnabled()
      await expect(page.locator('.project-path')).toHaveCount(0)
    } else {
      await expect(page.locator('.project-path bdi')).toHaveText(expected, { timeout: 10_000 })
      await expect(trust).toHaveCount(0)
    }
    console.log('PASS  Native Windows picker', action, decision ?? 'already trusted')
  }
  await pick('选择项目', plain, '取消')
  await pick('选择项目', plain, '信任目录')
  await pick('更换项目', repo, '信任目录')
  await pick('添加目录', plain, null, `@1  ${repo}\n@2  ${plain}`)
  await button('移除项目').click()
  await expect(button('选择项目')).toBeEnabled()

  await stop()
  await launch()
  await page.getByRole('region', { name: '我的水系' }).getByRole('button', { name: '选择验收' }).click()
  await pick('选择项目', child)
  await button('移除项目').click()
  await button('全局设置').click()
  const trusted = page.getByRole('region', { name: '已信任的项目目录' })
  await expect(trusted.locator('bdi')).toHaveCount(2)
  const row = trusted.getByRole('listitem').filter({ has: page.getByText(plain, { exact: true }) })
  await row.getByRole('button', { name: '撤销信任', exact: true }).click()
  await page.getByRole('dialog').waitFor({ state: 'hidden' })
  await pick('选择项目', child, '取消')
  console.log('PASS  WebView2 startup, inherited trust and revocation')
} finally {
  await stop()
  await rm(root, { recursive: true, force: true, maxRetries: 5 })
}
