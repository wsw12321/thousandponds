// Only the disposable Windows smoke harness enables a loopback WebView2 endpoint.
// Use the installed application as-is. No injected IPC, page navigation or CLI launch.
import { setTimeout as delay } from 'node:timers/promises'
import { chromium, expect } from '@playwright/test'

const [, , port, action] = process.argv
if (process.platform !== 'win32' || !/^[1-9][0-9]{0,4}$/.test(port) || Number(port) > 65535 ||
    !['consent', 'enable', 'disable', 'restored'].includes(action)) {
  throw Error('Expected Windows smoke harness, loopback port and a known action')
}

const deadline = Date.now() + 30_000
const remaining = () => Math.max(1, deadline - Date.now())
const local = /^http:\/\/tauri\.localhost\/(?:index\.html)?$/
let browser
try {
  let page
  while (!page && Date.now() < deadline) {
    if (!browser?.isConnected()) {
      browser = await chromium.connectOverCDP('http://127.0.0.1:' + port, {
        noDefaults: true,
        timeout: remaining(),
      }).catch(() => undefined)
    }
    const targets = browser?.contexts().flatMap(c => c.pages()) ?? []
    const matches = targets.filter(p => local.test(p.url()))
    if (matches.length > 1) throw Error('Multiple installed main documents')
    page = matches[0]
    if (!page) await delay(250)
  }
  if (!page) throw Error(browser?.isConnected() ? 'No packaged main document' : 'WebView2 connection failed')

  const button = name => page.getByRole('button', { name, exact: true })
  const cli = button('交互式 CLI')
  await cli.waitFor({ state: 'visible', timeout: remaining() })
  if (action === 'consent') {
    await cli.click({ timeout: remaining() })
    const dialog = page.getByRole('dialog', { name: '交互式 CLI', exact: true })
    await expect(dialog.getByRole('checkbox')).not.toBeChecked({ timeout: remaining() })
    await expect(button('选择项目目录')).toBeDisabled({ timeout: remaining() })
    await button('取消').click({ timeout: remaining() })
  } else if (action === 'enable' || action === 'disable') {
    await button('运行设置').click({ timeout: remaining() })
    await expect(page.getByText('此版本尚未配置更新签名。', { exact: true })).toBeVisible({ timeout: remaining() })
    await expect(button('检查更新')).toBeDisabled({ timeout: remaining() })
    await expect(button('打开发布页')).toBeEnabled({ timeout: remaining() })
    console.log('PASS  Unconfigured build blocks online updates and offers the release page')
    await button(action === 'enable' ? '开启登录时启动' : '关闭登录时启动').click({ timeout: remaining() })
  }
  await page.getByRole('dialog').waitFor({ state: 'hidden', timeout: remaining() })
  await cli.waitFor({ state: 'visible', timeout: remaining() })
  if (!local.test(page.url())) throw Error('Expected the packaged main document throughout')
  console.log('PASS  Installed WebView2', action)
} finally {
  // For connectOverCDP this only disconnects the client. The host owns its window.
  await browser?.close()
}
