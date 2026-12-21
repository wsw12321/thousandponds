import { expect, test, type Page } from '@playwright/test'
import type { CredentialRequest, CredentialStatus, Reply, Snapshot } from '../src/ipc'
import { connect } from './fixture'

const ready: CredentialStatus = { tool: 'ready', service: 'ready', installer: 'apt', packages: [], message: null }
const missing: CredentialStatus = {
  ...ready, tool: 'missing', service: 'missing', packages: ['libsecret-tools', 'gnome-keyring'],
}
const check = { op: 'linux_credential_status' } as const
const install = { op: 'install_linux_credentials' } as const

// Simulate native results only. These tests must never prompt for authorization or install packages.
async function settings(page: Page, reply: (request: CredentialRequest) => Promise<Reply>, linux = true) {
  const snapshot: Snapshot = {
    codexSource: 'bundled', codexProcesses: [], trustedProjects: [],
    providers: [], assistants: [], services: [], tasks: [], sessions: [], memories: [], events: [],
    workerRunning: true, autostart: false, keychainSupported: !linux, cliTextSupported: false,
    linuxCredentials: linux,
  }
  const calls: CredentialRequest[] = []
  await connect(page, async (request) => {
    switch (request.op) {
      case 'snapshot':
        return { ok: true, snapshot }
      case 'update_status':
        return { ok: true, update: {
          currentVersion: '1.0.0', channel: 'stable', availability: 'unconfigured',
          phase: 'idle', candidate: null, downloaded: 0, message: null,
        } }
      case 'linux_credential_status':
      case 'install_linux_credentials':
      case 'activate_linux_credentials':
        calls.push(request)
        return reply(request)
      default:
        throw Error('Unexpected operation')
    }
  })
  const open = page.getByRole('button', { name: '全局设置' })
  const dialog = page.getByRole('dialog', { name: '全局设置' })
  const region = dialog.getByRole('region', { name: '系统凭证库' })
  await open.click()
  await expect(dialog).toContainText('当前版本 1.0.0')
  return {
    calls, open, dialog, region, snapshot,
    check: region.getByRole('button', { name: /检查凭证库|重新检查/ }),
    install: region.getByRole('button', { name: '一键安装' }),
    activate: region.getByRole('button', { name: '启动 Secret Service' }),
  }
}

test('从全局设置显式检查后才展示固定安装项，重复点击、重开设置不重发', async ({ page }) => {
  await page.setViewportSize({ width: 880, height: 620 })
  let finish!: () => void
  const wait = new Promise<void>((resolve) => { finish = resolve })
  const s = await settings(page, async (request) => {
    if (request.op === check.op) return { ok: true, credentials: missing }
    await wait
    return { ok: true, credentials: ready }
  })
  await expect(s.dialog).toContainText('未检测到可用的 secret-tool')
  await expect(s.install).toHaveCount(0)
  expect(s.calls).toEqual([])
  await s.check.click()
  await expect(s.region).toContainText('未检测到桌面 Secret Service')
  await expect(s.region).toContainText('仅支持 Debian 和 Ubuntu')
  await expect(s.region).toContainText('libsecret-tools、gnome-keyring')
  await expect(s.region).toContainText('只在系统授权窗口输入密码')
  await expect(s.region.locator('input, textarea')).toHaveCount(0)
  await expect(s.install).toBeInViewport({ ratio: 1 })
  expect(s.calls).toEqual([check])
  await s.install.evaluate((b: HTMLButtonElement) => { b.click(); b.click() })
  await expect(s.check).toBeDisabled()
  await page.keyboard.press('Escape')
  await s.open.click()
  await expect(s.region).toContainText('等待系统确认或安装完成')
  await expect(s.check).toBeDisabled()
  await expect(s.install).toHaveCount(0)
  s.snapshot.keychainSupported = true
  finish()
  await expect(s.region).toContainText('默认密钥环已解锁')
  await expect(s.install).toHaveCount(0)
  await expect(s.activate).toHaveCount(0)
  expect(s.calls).toEqual([check, install])
  await s.dialog.getByRole('button', { name: '供应商设置' }).click()
  await expect(page.locator('.providers .warning')).toHaveCount(0)
  await page.getByRole('button', { name: '一键接入百川阁' }).click()
  await expect(page.getByRole('button', { name: '打开系统浏览器' })).toBeEnabled()
  await page.getByRole('button', { name: '取消' }).click()
  expect(s.calls).toEqual([check, install])
  expect(await page.evaluate(() => localStorage.length + sessionStorage.length)).toBe(0)
})

test('已有 Secret Service 时仅提示安装工具，取消和中断均不重试或泄露信息', async ({ page }) => {
  let attempts = 0
  const credentials: CredentialStatus = { ...ready, tool: 'missing', packages: ['libsecret-tools'] }
  const s = await settings(page, async (request) => {
    if (request.op === check.op) return { ok: true, credentials }
    if (++attempts === 1) return { ok: true, credentials: { ...credentials, message: '已取消安装。' } }
    throw Error('private-fixture-marker')
  })
  await s.dialog.getByRole('button', { name: '供应商设置' }).click()
  await expect(page.getByRole('button', { name: '一键接入百川阁' })).toBeDisabled()
  await expect(page.locator('.providers .warning')).toContainText('「全局设置」→「运行设置」检查凭证库')
  await page.getByRole('button', { name: '返回全局设置' }).click()
  await s.check.click()
  await expect(s.region).toContainText('通过 APT 安装 libsecret-tools')
  await expect(s.region).not.toContainText('gnome-keyring')
  await s.install.click()
  await expect(s.region.getByRole('status')).toContainText('已取消安装')
  expect(s.calls).toEqual([check, install])
  await s.install.click()
  await expect(s.region.getByRole('alert')).toContainText('未收到凭证库操作回执')
  await expect(s.install).toHaveCount(0)
  await expect(s.dialog).not.toContainText('private-fixture-marker')
  await page.reload()
  await s.open.click()
  await expect(s.check).toBeEnabled()
  await expect(s.install).toHaveCount(0)
  expect(s.calls).toEqual([check, install, install])
})

test('服务未启动只请求桌面激活，失败后提示重新登录', async ({ page }) => {
  const s = await settings(page, async (request) => ({
    ok: true, credentials: request.op === check.op
      ? { ...ready, service: 'inactive' }
      : { ...ready, service: 'unavailable', message: '桌面未能启动 Secret Service。' },
  }))
  await s.check.click()
  await expect(s.region).toContainText('尚未启动')
  await expect(s.install).toHaveCount(0)
  expect(s.calls).toEqual([check])
  await s.activate.click()
  await expect(s.region).toContainText('未能启动 Secret Service')
  await expect(s.region).toContainText('注销并重新登录')
  await expect(s.activate).toHaveCount(0)
  expect(s.calls).toEqual([check, { op: 'activate_linux_credentials' }])
})

test('仅缺服务时只安装 gnome-keyring，安装后仍需桌面设置密钥环', async ({ page }) => {
  const s = await settings(page, async (request) => ({
    ok: true, credentials: request.op === check.op
      ? { ...ready, service: 'missing', packages: ['gnome-keyring'] }
      : { ...ready, service: 'unconfigured', message: '软件包安装完成。' },
  }))
  await s.check.click()
  await expect(s.region).toContainText('通过 APT 安装 gnome-keyring')
  await expect(s.region).not.toContainText('libsecret-tools')
  await s.install.click()
  await expect(s.region).toContainText('软件包安装完成')
  await expect(s.region).toContainText('尚未设置默认密钥环')
  await expect(s.install).toHaveCount(0)
  expect(s.calls).toEqual([check, install])
})

test('凭证库已就绪、锁定、受限、无会话、发行版未知或缺少授权工具时不建议安装', async ({ page }) => {
  let credentials = ready
  const s = await settings(page, async () => ({ ok: true, credentials }))
  for (const [changes, hint] of [
    [{}, '默认密钥环已解锁'],
    [{ service: 'locked' }, '默认密钥环已锁定'],
    [{ service: 'unconfigured' }, '首次保存'],
    [{ service: 'denied' }, '系统策略限制'],
    [{ tool: 'missing', service: 'no_session' }, '用户的 D-Bus 会话'],
    [{ service: 'unavailable' }, '无法确认 Secret Service 状态'],
    [{ tool: 'unsafe' }, '未通过安全检查'],
    [{ tool: 'missing', installer: 'unsupported' }, '仅支持 Debian 和 Ubuntu'],
    [{ service: 'missing', installer: 'unavailable' }, 'APT 或系统授权工具不可用'],
    [{ service: 'missing', installer: 'restricted' }, '当前权限不允许一键安装'],
  ] as const) {
    credentials = { ...ready, ...changes }
    await s.check.click()
    await expect(s.region).toContainText(hint)
    await expect(s.install).toHaveCount(0)
    await expect(s.activate).toHaveCount(0)
  }
  expect(s.calls.every((r) => r.op === check.op)).toBe(true)
})

test('未声明 Linux 诊断能力时保留原系统凭证库状态，无安装或激活入口', async ({ page }) => {
  const s = await settings(page, async () => { throw Error() }, false)
  await expect(s.dialog).toContainText('平台支持，使用时验证访问权限')
  await expect(s.region).toHaveCount(0)
  expect(s.calls).toEqual([])
})
