import { test, expect } from '@playwright/test'
import type { Snapshot } from '../src/ipc'
import { connect } from './fixture'

function sample(): Snapshot {
  return {
    assistants: [
      {
        id: 'assistant',
        rootId: 'assistant',
        parentId: null,
        creatorId: null,
        name: '测试对象',
        deletable: false,
        serviceId: 'v1',
        createdAt: 0,
        deletedAt: null,
      },
    ],
    services: [
      {
        id: 'v1',
        rootId: 'assistant',
        url: 'https://example.invalid/v1/responses',
        model: 'sample',
        allowDelegation: false,
        configured: true,
        createdAt: 0,
      },
    ],
    sessions: [],
    tasks: [],
    memories: [],
    events: [],
    workerRunning: true,
    autostart: null,
    keychainSupported: true,
  }
}

test('普通浏览器不伪造可用的本机后台', async ({ page }) => {
  await page.goto('/')
  await expect(page.getByRole('status')).toContainText('无法连接本机后台')
  await expect(page.locator('input')).toHaveCount(0)
})

test('IPC 回执丢失时不回显秘密、不自动重试', async ({ page }) => {
  const snapshot = sample()
  let changes = 0
  const marker = 'redaction-test-only'
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    changes++
    throw new Error(marker)
  })
  await page.locator('.tree-link').click()
  await page.getByLabel('模型服务', { exact: true }).click()
  const dialog = page.getByRole('dialog')
  await dialog.getByLabel('服务操作').selectOption('new')
  const input = dialog.getByLabel('新 API Key')
  await input.fill(marker)
  await dialog.getByText('保存并绑定').click()
  await expect(dialog.getByRole('alert')).toContainText('未收到操作回执')
  await expect(dialog).not.toContainText(marker)
  await expect(input).toHaveValue('')
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await expect.poll(() => changes).toBe(1)
})

test('用户确认期间更换服务会阻止发送', async ({ page }) => {
  const snapshot = sample()
  let writes = 0
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    writes++
    return { ok: false, error: '禁止发出请求' }
  })
  await page.locator('.tree-link').click()
  await page.getByLabel('任务文本').fill('测试授权')
  await page.getByText('核对并发送').click()
  const dialog = page.getByRole('dialog')
  await dialog.getByRole('checkbox').check()
  await expect(dialog.getByText('确认发送')).toBeEnabled()
  snapshot.assistants[0].serviceId = 'v2'
  snapshot.services[0].id = 'v2'
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await expect(dialog).toContainText('当前服务已变更')
  await expect(dialog.getByText('确认发送')).toBeDisabled()
  expect(writes).toBe(0)
})

test('单次授权随密钥更换和提交失败失效', async ({ page }) => {
  const snapshot = sample()
  let writes = 0
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    writes++
    return { ok: false, error: '未找到本机 CLI 原生程序' }
  })
  await page.locator('.tree-link').click()
  await page.getByLabel('执行方式').selectOption('opencode')
  await page.getByLabel('任务文本').fill('整理读书笔记')
  await page.getByText('核对并发送').click()
  const dialog = page.getByRole('dialog')
  const confirmation = dialog.getByRole('checkbox')
  const key = dialog.getByLabel('OpenAI 单次 API Key')
  const send = dialog.getByText('授权并发送')
  await dialog.getByLabel('OpenAI 模型').fill('fixture-model')
  await key.fill('local-test-only')
  await confirmation.check()
  await key.fill('another-local-test')
  await expect(confirmation).not.toBeChecked()
  await expect(send).toBeDisabled()
  await confirmation.check()
  await send.click()
  await expect(dialog.getByRole('alert')).toContainText('未找到本机 CLI')
  await expect(key).toHaveValue('')
  await expect(confirmation).not.toBeChecked()
  await expect(send).toBeDisabled()
  expect(writes).toBe(1)
})
