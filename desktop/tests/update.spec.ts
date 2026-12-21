import { test, expect, type Page } from '@playwright/test'
import type { Reply, Snapshot, UpdateRequest, UpdateStatus } from '../src/ipc'
import { connect } from './fixture'

const snapshot: Snapshot = {
  codexSource: 'bundled', codexProcesses: [], trustedProjects: [],
  providers: [], assistants: [], services: [], tasks: [], sessions: [], memories: [], events: [],
  workerRunning: true, autostart: false, keychainSupported: true, cliTextSupported: false,
}
const initial: UpdateStatus = {
  currentVersion: '1.0.0', channel: 'stable', availability: 'ready',
  phase: 'idle', candidate: null, downloaded: 0, message: null,
}
const candidate = {
  version: '1.1.0',
  notes: '修复了窗口还原问题。\n<img src="https://example.invalid/a">\n[查看](https://example.invalid/)',
  size: 2 * 1024 * 1024,
}

function gate() {
  let finish!: () => void
  const wait = new Promise<void>((resolve) => { finish = resolve })
  return { finish, wait }
}

// This fixture never opens a real browser link, downloads an installer or calls a release service.
async function settings(page: Page, reply: (request: UpdateRequest) => Promise<Reply>) {
  const calls: UpdateRequest[] = []
  await connect(page, async (request) => {
    switch (request.op) {
      case 'snapshot':
        return { ok: true, snapshot }
      case 'update_status':
      case 'set_update_channel':
      case 'check_update':
      case 'install_update':
      case 'open_releases':
        calls.push(request)
        return reply(request)
      default:
        throw Error('Unexpected operation')
    }
  })
  const open = page.getByRole('button', { name: '全局设置' })
  const dialog = page.getByRole('dialog', { name: '全局设置' })
  await open.click()
  await expect(dialog).toContainText('当前版本 1.0.0')
  return {
    calls, open, dialog,
    check: dialog.getByRole('button', { name: '检查更新' }),
    release: dialog.getByRole('button', { name: '打开发布页' }),
    install: dialog.getByRole('button', { name: '下载并安装' }),
    confirm: dialog.getByRole('checkbox', { name: '确认退出千潭阁并安装此版本' }),
    stable: dialog.getByRole('radio', { name: '正式版' }),
    preview: dialog.getByRole('radio', { name: '预览版' }),
  }
}

for (const [availability, hint] of [
  ['unconfigured', '此版本尚未配置更新签名。'],
  ['unsupported', '当前系统暂不支持应用内更新'],
  ['not_installed', '请先从发布页安装 Windows x64 版'],
  ['linux_manual', '请通过原包管理器（如 APT、DNF 或 Flatpak）更新'],
  ['appimage_unavailable', '请在自己的非共享可写目录直接运行官方 x86_64 版，保留原文件名或改为 ThousandPonds.AppImage'],
] as const) {
  test(availability + ' 只提供手动发布页入口', async ({ page }) => {
    const update = { ...initial, availability }
    const s = await settings(page, async () => ({ ok: true, update }))
    await expect(s.dialog).toContainText(hint)
    await expect(s.dialog).not.toContainText('已是当前渠道的最新版本')
    await expect(s.check).toBeDisabled()
    await expect(s.install).toHaveCount(0)
    await expect(s.dialog.getByRole('button', { name: '开启登录时启动' })).toBeEnabled()
    expect(s.calls).toEqual([{ op: 'update_status' }])
    await s.release.click()
    await expect.poll(() => s.calls).toEqual([{ op: 'update_status' }, { op: 'open_releases' }])
  })
}

test('手动检查、纯文本说明、切换渠道使旧授权失效，拒绝降级', async ({ page }) => {
  await page.setViewportSize({ width: 880, height: 620 })
  let update = initial
  const s = await settings(page, async (request) => {
    if (request.op === 'set_update_channel') update = { ...initial, channel: request.channel }
    if (request.op === 'check_update') {
      update = update.channel === 'stable'
        ? { ...update, phase: 'available', candidate }
        : { ...update, phase: 'ahead', candidate: { ...candidate, version: '0.9.0' } }
    }
    return { ok: true, update }
  })
  await expect(s.stable).toBeChecked()
  await s.check.click()
  await expect(s.dialog).toContainText('可用版本 1.1.0')
  await expect(s.dialog).toContainText('2.0 MiB')
  await expect(s.dialog).toContainText(candidate.notes)
  await expect(s.dialog).toContainText('安装后千潭阁将自动重启')
  await expect(s.dialog.locator('img,a')).toHaveCount(0)
  await expect(s.install).toBeDisabled()
  await s.confirm.check()
  await expect(s.install).toBeEnabled()
  await s.preview.click()
  await expect(s.preview).toBeChecked()
  await expect(s.dialog).toContainText('预览版可能不稳定')
  await expect(s.install).toHaveCount(0)
  expect(s.calls).toEqual([
    { op: 'update_status' },
    { op: 'check_update' },
    { op: 'set_update_channel', channel: 'preview' },
  ])
  await s.check.click()
  await expect(s.dialog).toContainText('不会降级')
  await expect(s.install).toHaveCount(0)
  await s.stable.click()
  await expect(s.stable).toBeChecked()
  await s.check.click()
  await expect(s.confirm).not.toBeChecked()
  await expect(s.install).toBeDisabled()
  expect(s.calls.some((request) => request.op === 'install_update')).toBe(false)
})

test('旧轮询结果不得覆盖已完成的检查，检查中无法重复操作', async ({ page }) => {
  const check = gate()
  const poll = gate()
  let reads = 0
  const s = await settings(page, async (request) => {
    if (request.op === 'check_update') {
      await check.wait
      return { ok: true, update: { ...initial, phase: 'current' } }
    }
    if (++reads === 1) return { ok: true, update: initial }
    await poll.wait
    return { ok: true, update: { ...initial, phase: 'available', candidate } }
  })
  await s.check.evaluate((button: HTMLButtonElement) => { button.click(); button.click() })
  await expect(s.check).toBeDisabled()
  await expect(s.preview).toBeDisabled()
  await expect(s.dialog).toContainText('正在检查更新')
  await expect.poll(() => reads).toBe(2)
  check.finish()
  await expect(s.dialog).toContainText('已是当前渠道的最新版本。')
  poll.finish()
  // Let the outstanding IPC callback complete before checking for stale changes.
  await page.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))))
  await expect(s.dialog).toContainText('已是当前渠道的最新版本。')
  await expect(s.install).toHaveCount(0)
  expect(s.calls.filter((request) => request.op === 'check_update')).toHaveLength(1)
})

test('下载期间重开设置只读取进度，安装失败需再次授权', async ({ page }) => {
  const download = gate()
  let update: UpdateStatus = { ...initial, channel: 'preview', phase: 'available', candidate }
  const s = await settings(page, async (request) => {
    if (request.op === 'install_update') {
      update = { ...update, phase: 'downloading', downloaded: 524288 }
      await download.wait
      update = { ...update, phase: 'failed', message: '安装包签名无效。' }
    }
    if (request.op === 'check_update') update = { ...update, phase: 'available', message: null }
    return { ok: true, update }
  })
  await s.confirm.check()
  await s.install.evaluate((button: HTMLButtonElement) => { button.click(); button.click() })
  const progress = s.dialog.getByRole('progressbar', { name: '下载进度' })
  await expect(progress).toHaveAttribute('value', '524288')
  await expect(s.stable).toBeDisabled()
  await page.keyboard.press('Escape')
  await expect(s.dialog).toHaveCount(0)
  update = { ...update, downloaded: 1048576 }
  await s.open.click()
  await expect(progress).toHaveAttribute('value', '1048576')
  await expect(s.dialog).toContainText('1.0 MiB / 2.0 MiB')
  await expect(s.check).toBeDisabled()
  await expect(s.install).toHaveCount(0)
  expect(s.calls.filter((request) => request.op !== 'update_status')).toEqual([
    { op: 'install_update', version: '1.1.0', channel: 'preview', authorized: true },
  ])
  download.finish()
  await expect(s.dialog.getByRole('alert')).toContainText('安装包签名无效。')
  await expect(s.install).toHaveCount(0)
  await s.check.click()
  await expect(s.confirm).not.toBeChecked()
  await expect(s.install).toBeDisabled()
})

test('失败和 IPC 中断不回显底层异常，不自动重发安装请求', async ({ page }) => {
  let attempts = 0
  const s = await settings(page, async (request) => {
    if (request.op === 'install_update') {
      if (++attempts === 1) return { ok: false, error: '仍有任务正在运行。' }
      throw Error('private-fixture-marker')
    }
    return { ok: true, update: { ...initial, phase: 'available', candidate } }
  })
  await s.confirm.check()
  await s.install.click()
  await expect(s.dialog.getByRole('alert')).toContainText('仍有任务正在运行。')
  await expect(s.install).toHaveCount(0)
  await s.check.click()
  await expect(s.confirm).not.toBeChecked()
  await s.confirm.check()
  await s.install.click()
  await expect(s.dialog.getByRole('alert')).toContainText('未收到更新回执')
  await expect(s.dialog).not.toContainText('private-fixture-marker')
  await s.dialog.getByRole('button', { name: '重新读取状态' }).click()
  await expect(s.install).toBeDisabled()
  expect(attempts).toBe(2)
})

test('显式打开设置时即使 WebView 尚未报告可见也能读取本地版本', async ({ page }) => {
  await page.addInitScript(() => {
    document.addEventListener('click', () => {
      Object.defineProperty(document, 'hidden', { value: true, configurable: true })
    }, { capture: true, once: true })
  })
  const update: UpdateStatus = { ...initial, availability: 'unconfigured' }
  const s = await settings(page, async () => ({ ok: true, update }))
  await expect(s.dialog).toContainText('此版本尚未配置更新签名。')
  await expect(s.check).toBeDisabled()
  expect(s.calls).toEqual([{ op: 'update_status' }])
})
