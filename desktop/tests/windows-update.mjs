// Installed updater-fixture build on a disposable runner. No fake IPC, browser
// navigation, credential input, CLI calls or use of the public releases button.
import { readFile } from 'node:fs/promises'
import { setTimeout as delay } from 'node:timers/promises'
import { chromium, expect } from '@playwright/test'

const [, , port, action] = process.argv
if (process.platform !== 'win32' || process.env.RUNNER_ENVIRONMENT !== 'github-hosted' ||
    !/^[1-9][0-9]{0,4}$/.test(port) || Number(port) > 65535 ||
    !['cross', 'manifest', 'signature', 'installer', 'busy', 'upgrade', 'reopened'].includes(action)) {
  throw Error('Expected a disposable Windows runner, local WebView2 port and known action')
}

const previous = '0.1.0'
const next = '0.1.1-preview.1'
const assistant = '升级验收 Windows'
const local = /^http:\/\/tauri\.localhost\/(?:index\.html)?$/
const deadline = Date.now() + 30_000
let browser
async function connect() {
  while (Date.now() < deadline) {
    if (!browser?.isConnected()) {
      browser = await chromium.connectOverCDP('http://127.0.0.1:' + port, {
        noDefaults: true,
        timeout: Math.max(1, deadline - Date.now()),
      }).catch(() => undefined)
    }
    const pages = browser?.contexts().flatMap(c => c.pages()).filter(p => local.test(p.url())) ?? []
    if (pages.length > 1) throw Error('Multiple packaged main documents')
    if (pages.length === 1) return pages[0]
    await delay(250)
  }
  throw Error('Installed WebView2 document not ready')
}

async function exercise(page) {
  page.setDefaultTimeout(15_000)
  const button = name => page.getByRole('button', { name, exact: true })
  if (action === 'cross') {
    await button('添加水系').click()
    await page.getByLabel('助手名称', { exact: true }).fill(assistant)
    await button('创建助手').click()
    await page.getByRole('heading', { name: assistant, exact: true }).waitFor()
    await button('助手设置').click()
    const row = page.getByRole('dialog').locator('dt').filter({ hasText: /^编号$/ })
    const id = await row.locator('+ dd').textContent()
    if (!/^[a-f0-9-]{36}$/.test(id)) throw Error('Expected synthetic assistant ID')
    console.log('TEST-ID=' + id)
    await button('关闭').click()
  }
  if (action === 'reopened') await button(assistant).waitFor()
  const updates = page.getByRole('region', { name: '软件更新' })
  if (!(await updates.isVisible())) await button('运行设置').click()
  await updates.getByText('当前版本 ' + (action === 'reopened' ? next : previous), { exact: true }).waitFor()
  const installed = button('下载并安装')
  const preview = updates.getByRole('radio', { name: '预览版' })
  const error = updates.getByRole('alert')
  if (action === 'cross') {
    await expect(updates.getByRole('radio', { name: '正式版' })).toBeChecked()
  } else if (action === 'manifest') {
    // The controlled input changes only after Rust has persisted the channel.
    await preview.click()
    await expect(preview).toBeChecked()
  } else {
    await expect(preview).toBeChecked()
  }
  await button('检查更新').click()
  if (action === 'cross' || action === 'manifest') {
    await expect(error).toContainText(action === 'cross' ? /通道|签名/ : /签名/)
    await expect(installed).toHaveCount(0)
    return
  }
  if (action === 'reopened') {
    await updates.getByText('已是当前渠道的最新版本。', { exact: true }).waitFor()
    await expect(installed).toHaveCount(0)
    return
  }
  await updates.getByText('可用版本 ' + next, { exact: true }).waitFor()
  const note = updates.getByRole('note', { name: '更新说明' })
  const source = await readFile(new URL('../../release-notes/' + next + '.md', import.meta.url), 'utf8')
  if ((await note.textContent()) !== source.replaceAll('\r\n', '\n')) {
    throw Error('Installed UI did not display the exact signed release text')
  }
  const approve = updates.getByRole('checkbox', { name: '确认退出千潭阁并安装此版本' })
  await expect(approve).not.toBeChecked()
  await expect(installed).toBeDisabled()
  await approve.check()
  await expect(installed).toBeEnabled()
  try {
    await installed.click()
  } catch (e) {
    // A successful native handoff may terminate WebView2 before click returns.
    // PowerShell independently requires process exit and the new binary and UI.
    if (action !== 'upgrade' || (!page.isClosed() && browser.isConnected())) throw e
  }
  if (action !== 'upgrade') {
    const rejection = { busy: /终端/, installer: /校验/, signature: /签名/ }
    await expect(error).toContainText(rejection[action], { timeout: 15_000 })
    await expect(installed).toHaveCount(0)
  }
}

let installedPage
try {
  installedPage = await connect()
  await exercise(installedPage)
  console.log('Installed updater UI step completed', action)
} catch (error) {
  // Only the dedicated, locally generated fixture contains synthetic content.
  const settings = installedPage?.getByRole('region', { name: '软件更新' })
  const state = await settings?.textContent({ timeout: 1000 }).catch(() => '')
  console.error('Installed update step', action, state?.slice(0, 240) ?? 'No settings panel')
  throw error
} finally {
  // For connectOverCDP this releases only the client-side connection.
  if (browser?.isConnected()) await browser.close()
}
