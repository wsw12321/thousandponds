import { test, expect } from '@playwright/test'
import type { Command, Snapshot } from '../src/ipc'
import { connect } from './fixture'
import { choose, combo, expectOptions } from './choices'

function sample(): Snapshot {
  return {
    codexSource: 'bundled', codexProcesses: [], trustedProjects: [],
    providers: [],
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
        providerId: null,
        protocol: 'openai',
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
    cliTextSupported: true,
  }
}

test('普通浏览器不伪造可用的本机后台', async ({ page }) => {
  await page.goto('/')
  await expect(page.getByRole('status')).toContainText('无法连接本机后台')
  await expect(page.locator('input')).toHaveCount(0)
})

test('选择框中方向键只浏览，Escape 逐层退出，Tab 继续表单，不提前切换执行来源', async ({ page }) => {
  const changes: Command[] = []
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot: sample() }
    if (request.op === 'update_status') return { ok: false, error: '未配置更新' }
    changes.push(request)
    return { ok: true, id: null }
  })
  const settings = page.getByRole('button', { name: '全局设置' })
  await settings.click()
  const dialog = page.getByRole('dialog')
  const shortcut = combo(dialog, '发送快捷键')
  const source = combo(dialog, '助手 Codex 来源')
  await expect(shortcut).toBeFocused()
  await shortcut.press('Enter')
  const list = page.getByRole('listbox')
  await expect(list.getByRole('option', { selected: true })).toBeFocused()
  await page.keyboard.press('Tab')
  await expect(list).toBeHidden()
  await expect(source).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(list.getByRole('option', { selected: true })).toContainText('内置 Codex')
  await expect(list.getByRole('option', { selected: true })).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await expect(list.getByRole('option', { name: /^本机 Codex/ })).toBeFocused()
  await page.keyboard.press('Escape')
  await expect(list).toBeHidden()
  await expect(source).toBeFocused()
  await expect(source).toContainText('内置 Codex')
  await page.keyboard.press('Escape')
  await expect(dialog).toBeHidden()
  await expect(settings).toBeFocused()
  expect(changes).toEqual([])
})

test('模型搜索支持子串和中文选词，清空或取消不改绑定，Enter 仅选择原始 ID', async ({ page }) => {
  const snapshot = sample()
  const id = 'fixture/千潭-Chat-V2'
  snapshot.providers.push({
    id: 'provider-1', name: '测试服务', isDefault: true, protocol: 'openai', url: 'https://example.invalid/v1',
    models: ['default', 'other'], customModels: [id], defaultModel: 'default',
  })
  const writes: Command[] = []
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot }
    writes.push(request)
    return { ok: true, id: null }
  })
  await page.getByRole('button', { name: '添加水系' }).click()
  const dialog = page.locator('dialog')
  await dialog.getByLabel('助手名称').fill('助手甲')
  const create = dialog.getByRole('button', { name: '创建助手' })
  await expect(create).toBeEnabled()
  const model = combo(dialog, '模型')
  const search = page.getByRole('searchbox', { name: '筛选模型' })
  const options = page.getByRole('option')
  await model.press('Enter')
  await expect(search).toBeFocused()
  await search.fill('hAT-v')
  await expect(options).toHaveText([id])
  await search.fill('不存在的型号')
  await expect(options).toHaveCount(0)
  await expect(page.getByText(/没有匹配的选项/)).toBeVisible()
  await search.press('Enter')
  await page.getByRole('button', { name: '清空筛选' }).click()
  await expect(search).toHaveValue('')
  await expect(options).toHaveText(['default', 'other', id])
  await search.fill('other')
  await search.press('Escape')
  await expect(model).toBeFocused()
  await expect(model).toHaveText('default')

  await model.press('Space')
  await expect(search).toHaveValue('')
  await search.dispatchEvent('compositionstart')
  await search.fill('千潭')
  await search.dispatchEvent('keydown', { key: 'Enter', isComposing: true, keyCode: 13 })
  await expect(search).toBeFocused()
  await search.dispatchEvent('compositionend', { data: '千潭' })
  await expect(options).toHaveText([id])
  await search.dispatchEvent('keydown', { key: 'Enter', keyCode: 229 })
  await expect(search).toBeFocused()
  await search.press('Enter')
  await expect(model).toBeFocused()
  await expect(model).toHaveText(id)
  expect(writes).toEqual([])
  await create.click()
  await expect(dialog).toBeHidden()
  expect(writes).toEqual([{
    op: 'create_assistant', parentId: null, name: '助手甲', deletable: false,
    providerId: 'provider-1', model: id, allowDelegation: true,
  }])
})

test('IPC 回执丢失时不回显秘密、不自动重试', async ({ page }) => {
  const snapshot = sample()
  let changes = 0
  const marker = 'redaction-test-only'
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    if (req.op === 'update_status') return { ok: false, error: '未配置更新' }
    changes++
    throw new Error(marker)
  })
  await page.getByRole('button', { name: '全局设置' }).click()
  await page.getByRole('button', { name: '供应商设置' }).click()
  await page.getByRole('button', { name: '添加供应商' }).click()
  const dialog = page.getByRole('dialog')
  await choose(combo(dialog, '协议'), 'OpenAI Chat Completions')
  await dialog.getByLabel('供应商名称').fill('测试')
  await dialog.getByLabel('服务 URL').fill('https://example.invalid/v1')
  await dialog.getByLabel('自定义模型').fill('example')
  await choose(combo(dialog, '默认模型'), 'example')
  const input = dialog.getByLabel('API Key')
  await input.fill(marker)
  await dialog.getByText('保存供应商').click()
  await expect(dialog.getByRole('alert')).toContainText('未收到操作回执')
  await expect(dialog).not.toContainText(marker)
  await expect(input).toHaveValue('')
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await expect.poll(() => changes).toBe(1)
})

test('获取模型时锁定目标，切换地址或协议后清空旧密钥和获取结果', async ({ page }) => {
  const requests: Command[] = []
  let complete!: () => void
  const pending = new Promise<void>((resolve) => { complete = resolve })
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot: sample() }
    if (request.op === 'update_status') return { ok: false, error: '未配置更新' }
    requests.push(request)
    await pending
    return { ok: true, models: ['one', 'two'] }
  })
  await page.getByRole('button', { name: '全局设置' }).click()
  await page.getByRole('button', { name: '供应商设置' }).click()
  await page.getByRole('button', { name: '添加供应商' }).click()
  const dialog = page.getByRole('dialog')
  const protocol = combo(dialog, '协议')
  const url = dialog.getByLabel('服务 URL')
  const key = dialog.getByLabel('API Key')
  const models = combo(dialog, '默认模型')
  const marker = 'fixture-key'
  await choose(protocol, 'Claude Messages')
  await url.fill('https://example.invalid/v1')
  await key.fill(marker)
  await dialog.getByRole('button', { name: '获取模型' }).click()
  await expect(key).toBeDisabled()
  await expect(protocol).toBeDisabled()
  await expect(url).toBeDisabled()
  await expect(dialog.getByRole('button', { name: '保存供应商' })).toBeDisabled()
  complete()
  await expectOptions(models, ['one', 'two'])
  await url.fill('https://another.invalid/v1')
  await expect(key).toHaveValue('')
  await expect(models).toBeDisabled()
  await key.fill(marker)
  await choose(protocol, 'OpenAI Responses')
  await expect(key).toHaveValue('')
  await expect(dialog.getByRole('button', { name: '获取模型' })).toBeDisabled()
  expect(requests).toEqual([{
    op: 'fetch_models', id: null, protocol: 'claude', url: 'https://example.invalid/v1', apiKey: marker,
  }])
})

test('组合输入期间不拦截 Enter，结束后第一个普通 Enter 立即发送', async ({ page }) => {
  const prompts: string[] = []
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot: sample() }
    if (request.op === 'submit') prompts.push(request.prompt)
    return { ok: true, id: 'submitted' }
  })
  await page.locator('.tree-link').click()
  const draft = page.getByLabel('任务文本')
  await draft.fill('输入')
  // Exercise the shortcut handler independently of a system input method.
  const handledByApp = await draft.evaluate((field) => {
    const enter = (keyCode: number, ctrlKey = false) => !field.dispatchEvent(
      new KeyboardEvent('keydown', { bubbles: true, cancelable: true, key: 'Enter', keyCode, ctrlKey }),
    )
    field.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }))
    const during = [enter(13), enter(13, true)]
    field.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }))
    // WebKitGTK can report an ordinary Enter keyup after committing preedit.
    field.dispatchEvent(new KeyboardEvent('keyup', { bubbles: true, key: 'Enter', keyCode: 13 }))
    return [...during, enter(229)]
  })
  expect(handledByApp).toEqual([false, false, false])
  await expect(draft).toHaveValue('输入')
  expect(prompts).toEqual([])
  await draft.press('Enter')
  await expect(draft).toHaveValue('')
  expect(prompts).toEqual(['输入'])
})

test('默认 Enter 直发，中文选词、长按、空白与重复提交不发送，失败保留草稿', async ({ page }) => {
  const requests: Command[] = []
  let finish!: () => void
  const pending = new Promise<void>((resolve) => { finish = resolve })
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot: sample() }
    requests.push(request)
    await pending
    return { ok: false, error: '服务暂时不可用' }
  })
  await page.locator('.tree-link').click()
  await expect(page.getByRole('checkbox', { name: '递归委派' })).toBeDisabled()
  const draft = page.getByLabel('任务文本')
  await draft.fill('   ')
  await draft.press('Enter')
  await draft.fill('任务')
  await draft.dispatchEvent('keydown', { key: 'Enter', isComposing: true })
  await draft.dispatchEvent('keydown', { key: 'Enter', keyCode: 229 })
  await draft.dispatchEvent('keydown', { key: 'Enter', repeat: true })
  await draft.press('ArrowLeft')
  await draft.press('Control+Enter')
  await draft.press('Shift+Enter')
  await expect(draft).toHaveValue('任\n\n务')
  expect(requests).toEqual([])
  // Focus can leave the editor before the IME dispatches compositionend.
  await draft.dispatchEvent('compositionstart')
  await draft.blur()
  await draft.press('Enter')
  await draft.press('Enter')
  await expect(page.getByRole('dialog')).toHaveCount(0)
  await expect(page.getByRole('button', { name: '发送' })).toBeDisabled()
  finish()
  await expect(page.getByRole('alert')).toContainText('服务暂时不可用')
  await expect(draft).toHaveValue('任\n\n务')
  expect(requests).toEqual([{
    op: 'submit', prompt: '任\n\n务', sessionId: null, assistantId: 'assistant', serviceId: 'v1', authorized: true,
    codexMode: 'auto_review', assistantInteraction: true,
  }])
})

test('递归委派需主动勾选，切换到单次 CLI 清除选择，提交失败保留草稿且不重发', async ({ page }) => {
  const snapshot = sample()
  snapshot.services[0].allowDelegation = true
  const requests: Command[] = []
  let finish!: () => void
  const pending = new Promise<void>((resolve) => { finish = resolve })
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot }
    requests.push(request)
    await pending
    return { ok: false, error: '未获分派授权' }
  })
  await page.locator('.tree-link').click()
  const recursive = page.getByRole('checkbox', { name: '递归委派' })
  const backend = combo(page, '执行方式')
  const draft = page.getByLabel('任务文本')
  await expect(recursive).not.toBeChecked()
  await recursive.check()
  await draft.fill('分别核对目录和正文')
  await choose(backend, '内置 Codex · 单次文本')
  await expect(recursive).toHaveCount(0)
  await choose(backend, '内置 Codex 0.178.0')
  await expect(recursive).not.toBeChecked()
  await recursive.check()
  await draft.press('Enter')
  await draft.press('Enter')
  await expect(page.getByRole('button', { name: '发送' })).toBeDisabled()
  finish()
  await expect(page.getByRole('alert')).toContainText('未获分派授权')
  await expect(draft).toHaveValue('分别核对目录和正文')
  expect(requests).toEqual([{
    op: 'submit', prompt: '分别核对目录和正文', sessionId: null, assistantId: 'assistant',
    serviceId: 'v1', authorized: true, recursive: true,
    codexMode: 'auto_review', assistantInteraction: true,
  }])
})

test('会话中展示增量输出及工具进展，任务完成后移除临时文本', async ({ page }) => {
  const snapshot = sample()
  snapshot.sessions.push({ id: 's', assistantId: 'assistant', serviceId: 'v1', createdAt: 0 })
  snapshot.tasks.push({
    id: 't', rootId: 'assistant', assistantId: 'assistant', initiatorId: null, parentId: null,
    sessionId: 's', serviceId: 'v1', backend: 'responses', prompt: '安排协作', status: 'running',
    result: null, createdAt: 0, updatedAt: 0,
  })
  snapshot.live = { t: '已有一份结果' }
  snapshot.events.push({ seq: 1, taskId: 't', assistantId: 'assistant', kind: 'tool', detail: '列出下级助手', createdAt: 0 })
  await connect(page, async () => ({ ok: true, snapshot }))
  await page.locator('.tree-link').click()
  await expect(page.locator('.session-mode')).toHaveCount(0) // Legacy tasks stay in ordinary mode.
  await expect(page.locator('.tool-progress summary')).toContainText('列出下级助手')
  await expect(page.locator('.answer .live')).toHaveText('已有一份结果')
  snapshot.live.t += '，正在汇总'
  await expect(page.locator('.answer .live')).toHaveText('已有一份结果，正在汇总')
  snapshot.tasks[0].status = 'succeeded'
  snapshot.tasks[0].result = '汇总报告'
  await expect(page.locator('.answer .copy')).toHaveText('汇总报告')
  await expect(page.locator('.answer .live')).toHaveCount(0)
})

test('编辑草稿期间更换服务会阻止发送', async ({ page }) => {
  const snapshot = sample()
  snapshot.services[0].allowDelegation = true
  let writes = 0
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    writes++
    return { ok: false, error: '禁止发出请求' }
  })
  await page.locator('.tree-link').click()
  const recursive = page.getByRole('checkbox', { name: '递归委派' })
  await recursive.check()
  await page.getByLabel('任务文本').fill('测试授权')
  const send = page.getByRole('button', { name: '发送' })
  await expect(send).toBeEnabled()
  snapshot.assistants[0].serviceId = 'v2'
  snapshot.services[0].id = 'v2'
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await expect(page.locator('.foot')).toContainText('模型服务已变更')
  await expect(recursive).not.toBeChecked()
  await expect(send).toBeDisabled()
  await page.getByLabel('任务文本').press('Enter')
  expect(writes).toBe(0)
})

test('切换工具和提交失败后清空单次密钥，保留草稿，不自动重试', async ({ page }) => {
  const snapshot = sample()
  let writes = 0
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    writes++
    return { ok: false, error: '未找到本机 CLI 原生程序' }
  })
  await page.locator('.tree-link').click()
  await choose(combo(page, '执行方式'), 'OpenCode · 单次文本')
  await page.getByLabel('任务文本').fill('整理读书笔记')
  const key = page.getByLabel('OpenAI 单次 API Key')
  const send = page.getByRole('button', { name: '发送' })
  await page.getByLabel('OpenAI 模型').fill('fixture-model')
  await key.fill('local-test-only')
  await expect(send).toBeEnabled()
  await choose(combo(page, '执行方式'), '内置 Codex · 单次文本')
  await expect(key).toHaveValue('')
  await expect(send).toBeDisabled()
  await page.getByLabel('OpenAI 模型').fill('fixture-model')
  await key.fill('another-local-test')
  await page.getByLabel('任务文本').press('Enter')
  await expect(page.getByRole('alert')).toContainText('未找到本机 CLI')
  await expect(page.getByRole('dialog')).toHaveCount(0)
  await expect(key).toHaveValue('')
  await expect(send).toBeDisabled()
  await expect(page.getByLabel('任务文本')).toHaveValue('整理读书笔记')
  expect(writes).toBe(1)
})

// This transport fixture does not run a native picker, terminal, CLI or model.
test('交互式 CLI 可独立打开，六种选择只传本次用户确认的工具和连接方式', async ({ page }) => {
  const snapshot = { ...sample(), assistants: [], services: [], keychainSupported: false }
  const calls: Command[] = []
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    calls.push(req)
    return { ok: true, id: null }
  })
  await page.setViewportSize({ width: 880, height: 620 })
  const dialog = page.getByRole('dialog', { name: '交互式 CLI' })
  const launch = dialog.getByRole('button', { name: '选择项目目录' })
  const confirm = dialog.getByRole('checkbox')
  for (const [backend, name, protocol] of [
    ['codex', 'Codex', 'Responses'],
    ['claude', 'Claude Code', 'Messages'],
    ['opencode', 'OpenCode', 'Chat Completions'],
  ] as const) {
    for (const mode of ['login', 'api'] as const) {
      await page.getByRole('button', { name: '交互式 CLI' }).click()
      await expect(dialog.getByRole('radio', { name: '保留登录' })).toBeChecked()
      await expect(dialog.getByRole('radio', { name: 'Codex', exact: true })).toBeFocused()
      await expect(launch).toBeDisabled()
      await expect(confirm).not.toBeChecked()
      await dialog.getByRole('radio', { name, exact: true }).check()
      if (mode === 'api') {
        await dialog.getByRole('radio', { name: '独立 API' }).check()
        await expect(dialog).toContainText(protocol)
        await expect(dialog).toContainText('不注销日常账号')
      } else {
        await expect(dialog).toContainText('不保证使用订阅额度')
      }
      await expect(
        dialog.locator('input:not([type=checkbox]):not([type=radio]),textarea,select,[role=combobox]'),
      ).toHaveCount(0)
      await expect(dialog).toContainText('多次发送项目内容')
      await expect(dialog).toContainText('不会创建任务或记忆')
      await confirm.check()
      await expect(launch).toBeInViewport({ ratio: 1 })
      const before = calls.length
      await launch.click()
      await expect(dialog).toHaveCount(0)
      await expect(page.getByRole('button', { name: '交互式 CLI' })).toBeFocused()
      await expect(page.getByRole('status')).toContainText('已提交终端启动请求')
      expect(calls.slice(before)).toEqual([{ op: 'open_interactive', backend, mode, authorized: true }])
    }
  }
  await page.getByRole('navigation').getByText('任务记录').click()
  await expect(page.getByText(/还没有任务/)).toBeVisible()
  await page.getByRole('navigation').getByText('记忆库').click()
  await expect(page.locator('.memory-list article')).toHaveCount(0)
})

test('切换工具或模式会撤销本次确认，取消目录和缺程序时不启动单次任务', async ({ page }) => {
  const snapshot = sample()
  const calls: Command[] = []
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    calls.push(req)
    return { ok: false, error: calls.length === 1 ? '已取消选择工作目录，未打开终端。' : '找不到指定终端。' }
  })
  await page.locator('.tree-link').click()
  await choose(combo(page, '执行方式'), 'Claude Code · 单次文本')
  const draft = page.getByLabel('任务文本')
  await draft.fill('仅用于单次文本任务的草稿')
  await page.getByRole('button', { name: '在终端打开' }).click()
  const dialog = page.getByRole('dialog')
  const confirm = dialog.getByRole('checkbox')
  const launch = dialog.getByRole('button', { name: '选择项目目录' })
  const selected = dialog.getByRole('radio', { name: 'Claude Code' })
  await expect(selected).toBeChecked()
  await expect(selected).toBeFocused()
  await expect(dialog).not.toContainText('草稿')
  await confirm.check()
  await selected.press('ArrowLeft')
  await expect(dialog.getByRole('radio', { name: 'Codex', exact: true })).toBeChecked()
  await expect(confirm).not.toBeChecked()
  await confirm.check()
  await dialog.getByRole('radio', { name: '独立 API' }).check()
  await expect(launch).toBeDisabled()
  await page.keyboard.press('Escape')
  await expect(page.getByRole('button', { name: '在终端打开' })).toBeFocused()
  expect(calls).toEqual([])
  await page.getByRole('button', { name: '在终端打开' }).click()
  for (const why of ['已取消选择工作目录', '找不到指定终端']) {
    await confirm.check()
    await launch.click()
    await expect(dialog.getByRole('alert')).toContainText(why)
    await expect(confirm).not.toBeChecked()
    await expect(launch).toBeDisabled()
  }
  await dialog.getByText('取消', { exact: true }).click()
  await expect(draft).toHaveValue('仅用于单次文本任务的草稿')
  expect(calls).toEqual(
    Array(2).fill({ op: 'open_interactive', backend: 'claude', mode: 'login', authorized: true }),
  )
})

test('打开终端期间重复提交只选择一次目录，IPC 中断不回显或重试', async ({ page }) => {
  const snapshot = sample()
  const calls: Command[] = []
  let finish!: () => void
  const pending = new Promise<void>((resolve) => {
    finish = resolve
  })
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    calls.push(req)
    await pending
    throw new Error('synthetic-private-marker')
  })
  await page.getByRole('button', { name: '交互式 CLI' }).click()
  const dialog = page.getByRole('dialog')
  await dialog.getByRole('checkbox').check()
  await dialog.locator('form').evaluate((node: HTMLFormElement) => {
    node.requestSubmit()
    node.requestSubmit()
  })
  await expect.poll(() => calls.length).toBe(1)
  await expect(dialog.getByRole('radio').first()).toBeDisabled()
  finish()
  await expect(dialog.getByRole('alert')).toContainText('请先检查是否已有终端窗口')
  await expect(dialog).not.toContainText('synthetic-private-marker')
  await expect(dialog.getByRole('checkbox')).not.toBeChecked()
  expect(calls).toHaveLength(1)
})

test('Windows 不提供单次文本任务，交互式 CLI 由用户从侧栏打开', async ({ page }) => {
  const snapshot = { ...sample(), cliTextSupported: false }
  const requests: Command[] = []
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    requests.push(req)
    return { ok: true, id: null }
  })
  await page.locator('.tree-link').click()
  await expectOptions(combo(page, '执行方式'), ['内置 Codex 0.178.0'])
  await page.getByRole('button', { name: '交互式 CLI' }).click()
  const dialog = page.getByRole('dialog')
  await dialog.getByText('终端要求').click()
  await expect(dialog).toContainText('Windows x64 使用系统控制台')
  await expect(dialog.getByRole('radio')).toHaveCount(5)
  await expect(dialog.getByRole('button', { name: '选择项目目录' })).toBeDisabled()
  expect(requests).toEqual([])
})

test('递归会话中仅叶子任务展示关联的 Codex 进程和实际运行来源', async ({ page }) => {
  const snapshot = sample()
  snapshot.services[0].allowDelegation = true
  const root = snapshot.assistants[0]
  snapshot.sessions.push({ id: 'main', assistantId: root.id, serviceId: 'v1', createdAt: 0 })
  snapshot.tasks.push({
    id: 'plan', rootId: root.id, assistantId: root.id, initiatorId: null, parentId: null,
    sessionId: 'main', serviceId: 'v1', backend: 'responses', prompt: '编校书稿', phase: 'summarizing',
    status: 'waiting', result: null, createdAt: 0, updatedAt: 0,
  })
  for (const [index, name] of ['校对员', '排版员'].entries()) {
    const assistantId = `leaf-${index}`, sessionId = `session-${index}`, taskId = `task-${index}`
    snapshot.assistants.push({ ...root, id: assistantId, name, parentId: root.id, creatorId: root.id, deletable: true })
    snapshot.sessions.push({ id: sessionId, assistantId, serviceId: 'v1', createdAt: 0 })
    snapshot.tasks.push({
      ...snapshot.tasks[0], id: taskId, assistantId, sessionId, initiatorId: root.id, parentId: 'plan',
      prompt: index ? '排版正文' : '校对目录', phase: 'leaf', status: 'running',
    })
    snapshot.codexProcesses.push({
      id: index + 1, taskId, source: index ? 'bundled' : 'local', pid: 417 + index,
      startedAt: 1000, endedAt: null, exitCode: null, status: 'running', reason: null,
    })
  }
  await connect(page, async () => ({ ok: true, snapshot }))
  const tree = page.locator('.tree')
  const leaves = tree.locator(':scope > ul > li > ul > li')
  await expect(tree.locator('.process-link')).toHaveCount(2)
  for (const [name, id, source] of [['校对员', 1, '本机'], ['排版员', 2, '内置']] as const) {
    const leaf = leaves.filter({ has: page.getByRole('button', { name, exact: true }) })
    const link = leaf.locator(':scope > ul > li > .process-link')
    await expect(link).toHaveAccessibleName(new RegExp(`Codex 进程 #${id} .*${source} Codex`))
    await link.click()
    await expect(page.getByRole('heading', { name: 'Codex 进程 #' + id })).toBeVisible()
    await expect(page.locator('.process-page')).toContainText(name)
    await expect(page.locator('.process-page').getByText(String(416 + id), { exact: true })).toBeVisible()
  }
  snapshot.tasks[2].status = 'succeeded'
  snapshot.codexProcesses[1] = {
    ...snapshot.codexProcesses[1], status: 'succeeded', endedAt: 3000, exitCode: 0, reason: '已收到完整回复，执行结束',
  }
  await expect(tree.getByRole('button', { name: /^Codex 进程 #2 / })).toContainText('已完成')
  await expect(page.locator('.process-page')).toContainText('已收到完整回复，执行结束')
  await page.getByRole('button', { name: root.name, exact: true }).click()
  await expect(page.locator('.answer > .task-execution')).toContainText('后台协调，不启动 Codex')
  await expect(page.locator('.subtask').filter({ hasText: '校对员' })).toContainText('本机 Codex 执行中 · PID 417')
  await page.locator('.subtask').filter({ hasText: '校对员' }).click()
  await expect(page.locator('.assignment')).toContainText('来自助手 · 测试对象')
  await expect(page.locator('.answer > .task-execution')).toContainText('本机 Codex 执行中 · PID 417')
  await expect(combo(page, '执行方式')).toContainText('内置 Codex')
  await page.getByRole('button', { name: '查看任务记录' }).click()
  const task = page.locator('.task-info')
  await expect(task).toContainText('叶子执行')
  const run = task.locator('.process-list details')
  await expect(run.locator('summary')).toContainText('本机 Codex · 模型服务')
  await run.locator('summary').click()
  await expect(run.getByText('417', { exact: true })).toBeVisible()
  await task.locator('.task-tree').getByText(/编校书稿/).click()
  await expect(task).toContainText('协调汇总')
  await expect(run).toHaveCount(0)
})

test('分派聊天保留真实来源和未授权提示，选项目仅影响下一次提交', async ({ page }) => {
  const snapshot = sample()
  const root = snapshot.assistants[0]
  snapshot.services[0].allowDelegation = true
  snapshot.assistants.push({ ...root, id: 'child', name: '助理', parentId: root.id, creatorId: root.id })
  snapshot.sessions.push({ id: 'chat', assistantId: 'child', serviceId: 'v1', createdAt: 0 })
  snapshot.tasks.push({
    id: 'reply', rootId: root.id, assistantId: 'child', initiatorId: root.id, parentId: 'dispatch',
    sessionId: 'chat', serviceId: 'v1', backend: 'responses', phase: 'standard', project: false,
    prompt: '查看目录文件名', status: 'succeeded', result: '没有文件系统访问工具', createdAt: 0, updatedAt: 1,
  })
  const run = {
    id: 2, taskId: 'reply', source: 'local' as const, pid: 415, startedAt: 0, endedAt: 1,
    exitCode: 0, status: 'succeeded' as const, reason: null,
  }
  snapshot.codexProcesses.push(run, { ...run, id: 1, source: 'bundled', status: 'interrupted' })
  const changes: Command[] = []
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    changes.push(req)
    return { ok: true, project: { id: 'new', path: '/test/repo', paths: ['/test/repo'], pendingTrust: [] } }
  })
  await page.getByRole('button', { name: '助理', exact: true }).click()
  const answer = page.locator('.answer')
  await expect(answer.locator('.badge')).toHaveText('回复已完成')
  await expect(answer).toContainText('本机 Codex 已回复 · PID 415')
  await expect(answer).toContainText('未授权项目，未读取本地文件')
  await expect(page.locator('.foot')).toContainText('授权新任务')
  await page.getByRole('button', { name: '选择项目', exact: true }).click()
  await expect(page.locator('.project-path')).toContainText('/test/repo')
  await expect(answer).toContainText('未授权项目，未读取本地文件')
  await expect(page.getByLabel('任务文本')).toHaveValue('')
  snapshot.codexProcesses = []
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await expect(answer).toContainText('暂无 Codex 进程记录')
  await expect(answer).not.toContainText('内置 Codex')
  await answer.getByText('查看任务记录').click()
  const details = page.locator('.task-info')
  await expect(details).toContainText('未授权项目，未读取本地文件')
  await expect(details).toContainText('旧任务不会重跑')
  expect(changes).toEqual([{ op: 'pick_project' }])
})

test('评估拆分失败与执行器未确认启动分开显示，技术询问可在该轮查看', async ({ page }) => {
  const snapshot = sample()
  snapshot.services[0].allowDelegation = true
  snapshot.sessions.push({ id: 's', assistantId: 'assistant', serviceId: 'v1', createdAt: 0 })
  const task = {
    rootId: 'assistant', assistantId: 'assistant', initiatorId: null, parentId: null, sessionId: 's',
    serviceId: 'v1', backend: 'responses' as const, status: 'failed' as const, project: true,
    result: '请求失败', createdAt: 0, updatedAt: 0,
  }
  snapshot.tasks.push(
    { ...task, id: 'plan', phase: 'planning', prompt: '拆分' },
    { ...task, id: 'fail', phase: 'leaf', prompt: '尝试启动' },
    { ...task, id: 'ask', phase: 'leaf', prompt: '询问', status: 'running', result: null },
  )
  snapshot.codexProcesses.push({
    id: 1, taskId: 'fail', source: 'local', pid: null, startedAt: 0, endedAt: 1,
    exitCode: null, status: 'failed', reason: null,
  })
  snapshot.projectApprovals = [{
    id: 'q', taskId: 'ask', treeId: 'ask', rootId: 'assistant', sessionId: 's', kind: 'question',
    path: '', action: '技术询问', detail: '需要哪个版本？', expiresAt: Date.now() + 60_000,
  }]
  await connect(page, async () => ({ ok: true, snapshot }))
  await page.locator('.tree-link').click()
  const rows = page.locator('.answer')
  await expect(rows.nth(0)).toContainText('后台协调，不启动 Codex')
  await expect(rows.nth(0)).toContainText('提交时已授权项目')
  await expect(rows.nth(0)).toContainText('本级暂无项目操作记录')
  await expect(rows.nth(1)).toContainText('本机 Codex 失败 · 未确认启动')
  await expect(rows.nth(1)).not.toContainText('PID')
  await expect(page.locator('.tree .process-link')).toHaveCount(0)
  await expect(rows.nth(0).getByText(/查看问题/)).toHaveCount(0)
  await rows.nth(2).getByText(/查看问题/).click()
  const dialog = page.getByRole('dialog')
  await expect(dialog).toContainText('需要哪个版本？')
  await expect(dialog.getByRole('button', { name: '发送答复' })).toBeDisabled()
  await expect(dialog.getByRole('button', { name: '仅批准这一次' })).toHaveCount(0)
})

test('Codex 进程详情实时显示退出码和失败原因，不带入任务正文或当前草稿', async ({ page }) => {
  const snapshot = sample()
  snapshot.tasks.push({
    id: 'text-task', rootId: 'assistant', assistantId: 'assistant', initiatorId: null, parentId: null,
    sessionId: null, serviceId: null, backend: 'codex', prompt: '单次任务正文', status: 'running',
    result: null, createdAt: 1000, updatedAt: 1000,
  })
  snapshot.codexProcesses.push({
    id: 1, taskId: 'text-task', source: 'local', pid: 417, startedAt: 2000, endedAt: null,
    exitCode: null, status: 'running', reason: null,
  })
  await connect(page, async () => ({ ok: true, snapshot }))
  await page.locator('.tree-link').click()
  await page.getByLabel('任务文本').fill('未发送的草稿')
  const entry = page.getByRole('button', { name: 'Codex 进程', exact: true })
  await expect(entry.locator('b')).toHaveText('1')
  await entry.click()
  const dialog = page.getByRole('dialog', { name: 'Codex 进程' })
  const row = dialog.locator('details')
  await expect(row.locator('summary')).toContainText('本机 Codex · 单次文本')
  await expect(row.locator('summary')).toContainText('执行中')
  await row.locator('summary').click()
  await expect(row.getByText('417')).toBeVisible()
  await expect(row).toContainText('尚未结束')
  snapshot.tasks[0].status = 'failed'
  snapshot.codexProcesses[0] = {
    ...snapshot.codexProcesses[0], endedAt: 3000, status: 'failed', exitCode: 11, reason: '程序异常退出',
  }
  await expect(row.locator('summary')).toContainText('失败')
  await expect(row.getByText('11', { exact: true })).toBeVisible()
  await expect(row.getByText('程序异常退出')).toBeVisible()
  await expect(dialog).not.toContainText('单次任务正文')
  await expect(dialog).not.toContainText('未发送的草稿')
  await page.keyboard.press('Escape')
  await expect(entry.locator('b')).toHaveCount(0)
  await expect(page.getByLabel('任务文本')).toHaveValue('未发送的草稿')
  expect(await page.evaluate(() => localStorage.length + sessionStorage.length)).toBe(0)
  const run = page.locator('.tree .process-link')
  await expect(run).toContainText('失败')
  await run.click()
  await expect(page.locator('.process-page')).toContainText('程序异常退出')
  await expect(page.locator('.process-page')).not.toContainText(/单次任务正文|未发送的草稿/)
})

test('源泉的 Codex 进程与支流并列，重试复用 PID 时详情和实时状态仍按进程编号区分', async ({ page }) => {
  const snapshot = sample()
  const root = snapshot.assistants[0]
  snapshot.assistants.push({ ...root, id: 'child', name: '支流', parentId: root.id, creatorId: root.id })
  const task: Snapshot['tasks'][number] = {
    id: 'task-one', rootId: root.id, assistantId: root.id, initiatorId: null, parentId: null,
    sessionId: 'chat', serviceId: 'v1', backend: 'responses', phase: 'standard', project: true,
    prompt: 'private-prompt', status: 'interrupted', result: 'private-result', createdAt: 0, updatedAt: 2000,
  }
  snapshot.tasks.push(task, { ...task, id: 'other', assistantId: 'child', prompt: '另一项任务' })
  snapshot.live = { [task.id]: 'private-stream' }
  const event = { taskId: task.id, assistantId: root.id, createdAt: 1500 }
  snapshot.events.push(
    { ...event, seq: 1, kind: 'project', detail: '读取 main.js · 42 字节' },
    { ...event, seq: 2, kind: 'private-debug', detail: 'Authorization: Bearer private-token' },
  )
  snapshot.reviewHistory = [
    { id: 'review-a', kind: 'project', taskId: task.id, action: '写入 main.js', outcome: '用户仅批准本次项目操作',
      reviews: [{ assistantId: root.id, source: 'assistant', advice: 'PONDS_TOKEN=private-advice' }] },
    { id: 'review-b', kind: 'project', taskId: 'other', action: '写入 b.js', outcome: '用户拒绝本次项目操作' },
    { id: 'review-c', kind: 'question', taskId: task.id, action: 'Codex 询问', outcome: '用户已答复' },
  ]
  snapshot.codexProcesses.push({
    id: 1, taskId: task.id, source: 'bundled', pid: 417, startedAt: 1000, endedAt: 2000,
    exitCode: 11, status: 'interrupted', reason: '首次执行中断',
  })
  const writes: Command[] = []
  await connect(page, async (req) => {
    if (req.op === 'snapshot') return { ok: true, snapshot }
    writes.push(req)
    return { ok: true, id: null }
  })
  const siblings = page.locator('.tree > ul > li > ul > li')
  const runs = siblings.locator(':scope > .process-link')
  const first = runs.and(page.getByRole('button', { name: /^Codex 进程 #1 / }))
  const retry = runs.and(page.getByRole('button', { name: /^Codex 进程 #2 / }))
  const count = page.getByRole('button', { name: 'Codex 进程', exact: true }).locator('b')
  const details = page.locator('.process-page')
  await expect(siblings.getByRole('button', { name: '支流', exact: true })).toBeVisible()
  await expect(first).toBeVisible()
  await page.getByRole('button', { name: '收起测试对象' }).click()
  await expect(first).toBeHidden()
  await page.getByRole('button', { name: '展开测试对象' }).click()
  await first.click()
  await expect(first).toHaveAttribute('aria-current', 'page')
  await expect(details).toContainText('首次执行中断')
  await expect(details.locator('ol li')).toContainText(['项目操作'])
  await expect(details).toContainText('用户仅批准本次项目操作')
  await expect(details).toContainText('Codex 询问 · 用户已答复')
  await expect(details).not.toContainText(/private-|Authorization|PONDS_TOKEN|main\.js|用户拒绝本次项目操作/)
  await expect(page.getByLabel('任务文本')).toHaveCount(0)

  task.status = 'running'
  snapshot.codexProcesses.unshift({
    id: 2, taskId: task.id, source: 'local', pid: 417, startedAt: 3000, endedAt: null,
    exitCode: null, status: 'running', reason: null,
  })
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await expect(retry).toContainText('执行中')
  await expect(count).toHaveText('1')
  await expect(first).toHaveAttribute('aria-current', 'page')
  await expect(details).toContainText('内置 Codex')
  await expect(details.getByText('11', { exact: true })).toBeVisible()
  await retry.click()
  await expect(details.getByRole('heading', { name: 'Codex 进程 #2' })).toBeVisible()
  await expect(details).toContainText('本机 Codex')
  await expect(details).toContainText('尚未结束')
  await expect(details).not.toContainText(/首次执行中断|private-/)
  task.status = 'waiting'
  snapshot.codexProcesses[0] = {
    ...snapshot.codexProcesses[0], status: 'waiting', endedAt: 4000, exitCode: 0, reason: '已分派任务，释放进程等待下级',
  }
  await expect(retry).toContainText('已分派')
  await expect(count).toHaveCount(0)
  await expect(details).toContainText('释放进程等待下级')
  await expect(details).toContainText('本次记录已结束')
  await expect(details).not.toContainText('尚未结束')
  await page.reload()
  await expect(retry).toHaveAttribute('aria-current', 'page')
  await expect(details.getByRole('heading', { name: 'Codex 进程 #2' })).toBeVisible()
  await expect(details).toContainText('释放进程等待下级')
  expect(await page.evaluate(() => JSON.stringify(history.state))).not.toMatch(/private-|PONDS_TOKEN|释放进程等待下级/)
  await details.getByRole('button', { name: '查看任务', exact: true }).click()
  await expect(page.locator('.task-info')).toContainText('private-prompt')
  await page.reload()
  await expect(first).toBeVisible()
  await expect(details).toHaveCount(0)
  expect(writes).toEqual([])
})

test('Codex 进程被最近 64 条结束记录淘汰后不跳到别的尝试，重启只保留任务', async ({ page }) => {
  const snapshot = sample()
  snapshot.tasks.push({
    id: 'old-task', rootId: 'assistant', assistantId: 'assistant', initiatorId: null, parentId: null,
    sessionId: 'old-chat', serviceId: 'v1', backend: 'responses', prompt: '保留的历史任务', status: 'succeeded',
    result: '已完成', createdAt: 0, updatedAt: 10,
  })
  const run = {
    id: 1, taskId: 'old-task', source: 'bundled' as const, pid: 417, startedAt: 1, endedAt: 2,
    exitCode: 0, status: 'succeeded' as const, reason: '原进程已结束',
  }
  snapshot.codexProcesses.push(run)
  await connect(page, async () => ({ ok: true, snapshot }))
  const links = page.locator('.tree .process-link')
  await links.click()
  await expect(page.locator('.process-page')).toContainText('原进程已结束')
  await expect(page.locator('.process-page')).toContainText('最近 64 条结束记录')
  snapshot.codexProcesses = Array.from({ length: 64 }, (_, i) => ({
    ...run, id: 65 - i, startedAt: 200 - i * 2, endedAt: 201 - i * 2, reason: '其他进程已结束',
  }))
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await expect(links).toHaveCount(64)
  await expect(page.locator('main')).toContainText('进程记录已过期')
  await expect(page.locator('main')).not.toContainText(/原进程已结束|其他进程已结束/)
  // A new runtime can reuse both the record number and PID even for the same task.
  snapshot.codexProcesses = [{ ...run, startedAt: 301, endedAt: 302, reason: '重启后的新进程' }]
  await page.reload()
  await expect(links).toHaveCount(1)
  await expect(page.locator('main')).toContainText('进程记录已过期')
  await expect(page.locator('main')).not.toContainText('重启后的新进程')
  await links.click()
  await expect(page.locator('.process-page')).toContainText('重启后的新进程')
  snapshot.codexProcesses = []
  await page.reload()
  await expect(page.locator('main')).toContainText('进程记录已过期')
  await page.getByRole('button', { name: '查看任务', exact: true }).click()
  await expect(page.locator('.task-info')).toContainText('保留的历史任务')
  await expect(page.locator('.task-info')).toContainText('暂无 Codex 进程记录')
  await expect(links).toHaveCount(0)
})

test('未选项目时无法用键盘启用 Full Access，不提交草稿，未授权分派时不提供预授权', async ({ page }) => {
  const writes: Command[] = []
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot: sample() }
    if (request.op === 'pick_project') return { ok: true, project: { id: 'repo', path: '/demo', paths: ['/demo'], pendingTrust: [] } }
    writes.push(request)
    return { ok: true, id: null }
  })
  await page.locator('.tree-link').click()
  const mode = combo(page, 'Codex 审批模式')
  const draft = page.getByLabel('任务文本')
  const send = page.getByRole('button', { name: '发送', exact: true })
  await draft.fill('检查目录')
  await expect(send).toBeEnabled()
  await expectOptions(mode, ['自动审核', '手动审批', 'Full Access'])
  await mode.press('Enter')
  await expect(page.getByRole('option', { name: 'Full Access' })).toBeDisabled()
  await expect(page.getByRole('option', { selected: true })).toBeFocused()
  // Base UI lets keyboard users discover disabled options, but never activate them.
  await page.keyboard.press('End')
  const blocked = page.getByRole('option', { name: 'Full Access' })
  await expect(blocked).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(blocked).toBeFocused()
  await expect(mode).toHaveText('自动审核')
  await page.keyboard.press('ArrowUp')
  await expect(page.getByRole('option', { name: '手动审批' })).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(mode).toBeFocused()
  await expect(mode).toHaveText('手动审批')
  await choose(mode, '自动审核')
  await expect(draft).toHaveValue('检查目录')
  expect(writes).toEqual([])
  await page.getByRole('button', { name: '选择项目', exact: true }).click()
  await send.click()
  const dialog = page.getByRole('dialog')
  await expect(dialog).toContainText('自动审核')
  await expect(combo(dialog, '写入与离线执行')).toHaveCount(0)
  await expect(dialog.getByLabel('允许写入的路径')).toHaveCount(0)
  await expect(dialog.getByRole('checkbox')).not.toBeChecked()
  await expect(dialog.getByRole('button', { name: '授权并发送' })).toBeDisabled()
  expect(writes).toEqual([])
})

test('项目仅信任本人确认的选择，路径原样隔离，过期或错配的回执不能激活项目', async ({ page }) => {
  const path = '/共享项目/\u202e\n文件夹'
  const second = '/other/' + 'long-path'.repeat(28)
  const calls: Command[] = []
  let pick = 0
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot: sample() }
    calls.push(request)
    if (request.op === 'pick_project') {
      return { ok: true, project: { id: String(++pick), path, paths: [path, second], pendingTrust: [path, second] } }
    }
    if (request.op === 'confirm_project_trust') return { ok: true, id: 'stale' }
    return { ok: true, id: null }
  })
  await page.setViewportSize({ width: 880, height: 620 })
  await page.locator('.tree-link').click()
  const dialog = page.getByRole('dialog', { name: '信任项目目录？' })
  const trust = dialog.getByRole('button', { name: '信任目录', exact: true })
  const choose = page.getByRole('button', { name: '选择项目', exact: true })
  await choose.click()
  await expect(dialog.locator('bdi')).toHaveText(['/共享项目/\\u202e\\u000a文件夹', second])
  expect(await dialog.evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1)
  await trust.evaluate((button: HTMLButtonElement) => button.click())
  await dialog.getByRole('button', { name: '关闭' }).click()
  await choose.click()
  await trust.click()
  await expect(dialog.getByRole('alert')).toContainText('未收到操作回执')
  await expect(trust).toBeDisabled()
  await expect(page.locator('.project-path')).toHaveCount(0)
  await page.keyboard.press('Escape')
  await expect(choose).toBeEnabled()
  expect(calls).toEqual([
    { op: 'pick_project' }, { op: 'cancel_project_trust', projectId: '1' },
    { op: 'pick_project' }, { op: 'confirm_project_trust', projectId: '2' },
    { op: 'cancel_project_trust', projectId: '2' },
  ])
})

test('每次项目发送须单独确认，身份变化或回执丢失时不代发也不降级', async ({ page }) => {
  await page.addInitScript(() => Object.defineProperty(navigator, 'userAgent', { value: 'Windows NT 10.0' }))
  const snapshot = sample()
  snapshot.services[0].allowDelegation = true
  const requests: Command[] = []
  const project = { id: 'selection-id', path: 'C:\\work\\合成项目', paths: ['C:\\work\\合成项目'], pendingTrust: [] }
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot }
    requests.push(request)
    if (request.op === 'pick_project') return { ok: true, project: requests.length === 1 ? null : project }
    throw Error('private-marker')
  })
  await page.setViewportSize({ width: 880, height: 620 })
  await page.locator('.tree-link').click()
  const select = page.getByRole('button', { name: '选择项目', exact: true })
  const draft = page.getByLabel('任务文本')
  const dialog = page.getByRole('dialog')
  const grant = dialog.getByRole('button', { name: '授权并发送' })
  const confirm = dialog.getByRole('checkbox')
  await select.click()
  await expect(page.locator('.project-path')).toHaveCount(0)
  await select.click()
  await expect(page.locator('.project-path')).toContainText(project.path)
  await page.getByLabel('递归委派').check()
  await draft.fill('修改项目')
  await draft.press('Enter')
  await expect(dialog).toContainText(project.path)
  await expect(dialog).toContainText('仅叶子助手执行')
  await expect(dialog).toContainText('不含密钥或其他敏感信息')
  await expect(dialog).toContainText('MXC')
  await expect(dialog).toContainText(snapshot.services[0].url)
  await expect(grant).toBeDisabled()
  await confirm.check()
  await expect(grant).toBeEnabled()
  await page.keyboard.press('Escape')
  await expect(draft).toHaveValue('修改项目')
  await draft.press('Enter')
  await expect(confirm).not.toBeChecked()
  await confirm.check()
  snapshot.services[0].id = 'v2'
  snapshot.assistants[0].serviceId = 'v2'
  await page.evaluate(() => window.dispatchEvent(new Event('focus')))
  await expect(dialog).toContainText('助手或模型服务已变更')
  await expect(grant).toHaveCount(0)
  await page.keyboard.press('Escape')
  await expect(page.getByRole('button', { name: '发送', exact: true })).toBeDisabled()
  await draft.fill('改动项目')
  await draft.press('Enter')
  await expect(confirm).not.toBeChecked()
  expect(requests).toEqual([{ op: 'pick_project' }, { op: 'pick_project' }])
  await confirm.check()
  await grant.click()
  await expect(dialog.getByRole('alert')).toContainText('未收到操作回执')
  await expect(dialog).not.toContainText('private-marker')
  await expect(grant).toBeDisabled()
  await page.keyboard.press('Escape')
  await expect(draft).toHaveValue('改动项目')
  await draft.press('Enter')
  await expect(confirm).not.toBeChecked()
  await page.keyboard.press('Escape')
  await choose(combo(page, '执行方式'), '内置 Codex · 单次文本')
  await choose(combo(page, '执行方式'), '内置 Codex 0.178.0')
  await expect(page.locator('.project-path')).toHaveCount(0)
  expect(requests.slice(2)).toEqual([{
    op: 'submit', assistantId: 'assistant', prompt: '改动项目', sessionId: null,
    serviceId: 'v2', authorized: true, projectId: project.id, projectAuthorized: true,
    codexMode: 'auto_review', assistantInteraction: true,
  }])
  expect(await page.evaluate(() => localStorage.length + sessionStorage.length)).toBe(0)
})

test('窄窗开合资料栏保留多目录，Full Access 绑定本次目录和独立确认，提交不携带原始路径', async ({ page }) => {
  await page.setViewportSize({ width: 880, height: 620 })
  const snapshot = sample()
  snapshot.services[0].allowDelegation = true
  const requests: Command[] = []
  const path = '/工作区/第一目录/' + '项目源代码'.repeat(10)
  const other = '/资料库/第二目录/' + '技术文档'.repeat(14)
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot }
    requests.push(request)
    if (request.op === 'pick_project') {
      return { ok: true, project: request.previousProjectId
        ? { id: 'both', path, paths: [path, other], pendingTrust: [] }
        : { id: 'first', path, paths: [path], pendingTrust: [] } }
    }
    return { ok: true, id: null }
  })
  await page.locator('.tree-link').click()
  const mode = combo(page, 'Codex 审批模式')
  const interact = page.getByLabel('允许助手进行交互')
  const draft = page.getByLabel('任务文本')
  const panel = page.getByRole('complementary', { name: '助手资料' })
  const paths = page.locator('.project-path')
  const send = page.getByRole('button', { name: '发送', exact: true })
  const dialog = page.getByRole('dialog')
  const full = dialog.getByLabel(/我明确启用 Full Access/)
  const confirm = dialog.getByLabel(/我有权共享项目代码/)
  const grant = dialog.getByRole('button', { name: '授权并发送' })
  await expect(mode).toHaveText('自动审核')
  await expect(interact).toBeChecked()
  await expect(interact).toHaveAccessibleDescription(/Codex 原生询问和授权由你处理/)
  await expect(panel).toBeHidden()
  await draft.fill('整理项目')
  await page.getByRole('button', { name: '选择项目' }).click()
  await choose(mode, 'Full Access')
  await expect(mode).toHaveText('Full Access')
  await expect(dialog).toHaveCount(0)
  await page.getByRole('button', { name: '添加目录' }).click()
  await expect(mode).toHaveText('自动审核')
  await page.getByRole('button', { name: '展开助手资料' }).click()
  await expect(panel).toBeVisible()
  await expect(paths.getByText('2 个目录')).toBeInViewport()
  await expect(paths).toContainText('@1 ' + path + ' @2 ' + other)
  await expect(paths).toBeInViewport({ ratio: 0.99 })
  await expect(send).toBeInViewport({ ratio: 1 })
  expect(await page.locator('.compose').evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1)
  await mode.press('Enter')
  const access = page.getByRole('option', { name: 'Full Access' })
  await expect(access).toBeEnabled()
  await expect(page.getByRole('option', { selected: true })).toBeFocused()
  await page.keyboard.press('End')
  await expect(access).toBeFocused()
  await expect(access).toBeInViewport({ ratio: 0.99 })
  await page.keyboard.press('Enter')
  await expect(mode).toBeFocused()
  await expect(dialog).toHaveCount(0)
  await interact.uncheck()
  await page.getByRole('button', { name: '收起助手资料' }).click()
  await expect(panel).toBeHidden()
  await expect(mode).toHaveText('Full Access')
  await expect(draft).toHaveValue('整理项目')
  expect(requests).toEqual([{ op: 'pick_project' }, { op: 'pick_project', previousProjectId: 'first' }])
  await send.click()
  await expect(dialog).toContainText('@1 ' + path + ' @2 ' + other)
  expect(await dialog.evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1)
  await expect(dialog).toContainText('Codex 文件和网络沙箱')
  await expect(dialog).toContainText('目录名、文件名和读取的内容')
  await expect(dialog).toContainText('直接交给我')
  await expect(combo(dialog, '写入与离线执行')).toHaveCount(0)
  await full.check()
  await expect(grant).toBeDisabled()
  await confirm.check()
  await expect(grant).toBeEnabled()
  await page.keyboard.press('Escape')
  await send.click()
  await expect(full).not.toBeChecked()
  await expect(confirm).not.toBeChecked()
  await confirm.check()
  await expect(grant).toBeDisabled()
  await full.check()
  await grant.click()
  await expect(dialog).toHaveCount(0)
  await expect(mode).toHaveText('自动审核')
  await expect(interact).not.toBeChecked()
  await expect(paths).toHaveCount(0)
  expect(requests).toEqual([
    { op: 'pick_project' },
    { op: 'pick_project', previousProjectId: 'first' },
    { op: 'submit', assistantId: 'assistant', serviceId: 'v1', sessionId: null, prompt: '整理项目',
      authorized: true, projectId: 'both', projectAuthorized: true, codexMode: 'full_access',
      assistantInteraction: false, fullAccessConfirmed: true },
  ])
  expect(await page.evaluate(() => localStorage.length + sessionStorage.length)).toBe(0)
})

test('审批只绑定打开的单项请求，轮询、并发和失效都不会切换批准对象', async ({ page }) => {
  const snapshot = sample()
  const requests: Command[] = []
  const approvals = ['a', 'b'].map((id) => ({
    id, path: '/tmp/example', taskId: 'task-' + id, action: '写入 ' + id + '.js', detail: '<input> 文件归属 ' + id,
    before: 'old', after: 'new\u202econtent',
  }))
  snapshot.projectApprovals = approvals
  for (const { taskId } of approvals) {
    snapshot.tasks.push({
      id: taskId, rootId: 'assistant', assistantId: 'assistant', initiatorId: null, parentId: null,
      sessionId: null, serviceId: 'v1', backend: 'responses', prompt: '修改项目', project: true, status: 'running',
      result: null, createdAt: 0, updatedAt: 0,
    })
  }
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot }
    requests.push(request)
    snapshot.projectApprovals = []
    return { ok: true, id: null }
  })
  const dialog = page.getByRole('dialog')
  const approve = dialog.getByRole('button', { name: '仅批准这一次' })
  await expect(dialog).toHaveCount(0)
  await page.getByRole('button', { name: /写入 a.js/ }).click()
  await expect(dialog).toContainText('<input> 文件归属 a')
  await expect(dialog).toContainText('new\\u202econtent')
  await expect(dialog.locator('input')).toHaveCount(0)
  await expect(dialog.getByLabel('我的答复')).toHaveCount(0)
  await expect(dialog.getByRole('button', { name: '发送答复' })).toHaveCount(0)
  snapshot.projectApprovals = [approvals[1]]
  await expect(dialog).toContainText('操作已失效')
  await expect(approve).toHaveCount(0)
  await page.keyboard.press('Escape')
  await page.getByRole('button', { name: /写入 b.js/ }).click()
  await expect(dialog).toContainText('文件归属 b')
  await approve.click()
  await expect(dialog).toHaveCount(0)
  await expect(page.locator('.project-requests')).toHaveCount(0)
  expect(requests).toEqual([{ op: 'review_project', id: 'b', approved: true }])
})

test('命令审批标明实际参数，失败的沙箱退出码显示在对话和任务记录', async ({ page }) => {
  const snapshot = sample()
  const requests: Command[] = []
  snapshot.sessions.push({ id: 's', assistantId: 'assistant', serviceId: 'v1', createdAt: 0 })
  snapshot.tasks.push({
    id: 't', rootId: 'assistant', assistantId: 'assistant', initiatorId: null, parentId: null,
    sessionId: 's', serviceId: 'v1', backend: 'responses', prompt: '运行测试', status: 'running',
    project: true, result: null, createdAt: 0, updatedAt: 0,
  })
  snapshot.projectApprovals = [{
    id: 'one', path: '/demo', taskId: 't', action: 'node --test', detail: '离线执行 node --test，请检查项目脚本。',
  }]
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot }
    requests.push(request)
    snapshot.projectApprovals = []
    snapshot.events = ['Codex 沙箱 · node --test · PID 42', 'node --test · 退出码 1 · 120 ms'].map((detail, seq) =>
      ({ seq, detail, kind: 'project', taskId: 't', assistantId: 'assistant', createdAt: 0 }))
    snapshot.tasks[0].status = 'failed'
    snapshot.tasks[0].result = 'Codex 沙箱或命令失败'
    return { ok: true, id: null }
  })
  await page.locator('.tree-link').click()
  await page.getByRole('button', { name: /node --test/ }).click()
  await expect(page.getByRole('dialog')).toContainText('离线执行 node --test')
  await page.getByRole('button', { name: '仅批准这一次' }).click()
  await expect(page.locator('.tool-progress')).toContainText('node --test · 退出码 1')
  await expect(page.locator('.answer')).toContainText('失败')
  await page.getByRole('button', { name: '查看任务记录' }).click()
  await expect(page.locator('.task-info')).toContainText('PID 42')
  await expect(page.locator('.task-info')).toContainText('node --test · 退出码 1')
  expect(requests).toEqual([{ op: 'review_project', id: 'one', approved: true }])
})

test('技术询问绑定任务树、会话、期限与审阅内容，答复仅提交一次且不能作为审批', async ({ page }) => {
  const snapshot = sample()
  const requests: Command[] = []
  const questions = ['old', 'other', 'current'].map((id) => {
    snapshot.tasks.push({
      id, rootId: 'assistant', assistantId: 'assistant', initiatorId: null, parentId: null,
      sessionId: id, serviceId: 'v1', backend: 'responses', prompt: '处理 ' + id, status: 'running',
      result: null, createdAt: 0, updatedAt: 0,
      codexMode: 'auto_review', assistantInteraction: true, autonomous: id === 'current',
    })
    return {
      id, taskId: id, treeId: id, rootId: 'assistant', sessionId: id,
      expiresAt: Date.now() + 60_000, kind: 'question' as const, path: '', action: '技术询问',
      detail: '<button>审批</button>如何选择？',
      reviews: [{ assistantId: 'assistant', source: 'policy' as const, advice: '逐项审阅' }],
    }
  })
  snapshot.projectApprovals = questions
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot }
    requests.push(request)
    snapshot.projectApprovals = []
    return { ok: true, id: null }
  })
  const dialog = page.getByRole('dialog')
  const open = page.getByRole('button', { name: /技术询问/ }).first()
  const send = dialog.getByRole('button', { name: '发送答复' })
  await open.click()
  await expect(dialog).toContainText('<button>审批</button>如何选择？')
  await expect(dialog.getByRole('button', { name: '审批' })).toHaveCount(0)
  await expect(dialog).toContainText('系统策略')
  await expect(dialog).toContainText('仅作技术指导，不会授予任何操作权限')
  await expect(dialog.locator('#codex-answer-note')).toHaveCount(0)
  await dialog.getByLabel('我的答复').fill('不要代发')
  questions[0].reviews[0].advice = '建议已变更'
  await expect(dialog).toContainText('操作已失效')
  await expect(send).toHaveCount(0)
  await page.keyboard.press('Escape')
  for (const change of [{ expiresAt: 1 }, { sessionId: 'old' }, { treeId: 'old' }, { rootId: 'old' }]) {
    snapshot.projectApprovals = [{ ...questions[1], ...change }]
    await page.evaluate(() => window.dispatchEvent(new Event('focus')))
    await expect(page.getByRole('button', { name: /技术询问/ })).toHaveCount(1)
    await open.click()
    await expect(dialog).toContainText('操作已失效')
    await expect(send).toHaveCount(0)
    await page.keyboard.press('Escape')
  }
  snapshot.projectApprovals = [{ ...questions[2], action: 'Codex 询问' }, questions[1]]
  await page.getByRole('button', { name: /Codex 询问/ }).click()
  await expect(dialog).toContainText('答复 Codex 询问')
  await expect(dialog.getByLabel('我的答复')).toHaveAccessibleDescription(
    /Codex 可能将你的答复视为对相关操作的授权。答复不会扩大千潭阁的操作权限/,
  )
  await expect(dialog).not.toContainText('不会授予任何操作权限')
  await expect(dialog.getByRole('button', { name: '仅批准这一次' })).toHaveCount(0)
  await expect(dialog.getByLabel('我的答复')).toHaveValue('')
  await dialog.getByLabel('我的答复').fill('只回答命名')
  await send.evaluate((button: HTMLButtonElement) => { button.click(); button.click() })
  await expect(dialog).toHaveCount(0)
  expect(requests).toEqual([{ op: 'answer_question', id: 'current', answer: '只回答命名' }])
})

test('项目范围快捷填入限于选择目录与离线命令，编辑后需重新确认且不跨提交保留', async ({ page }) => {
  const snapshot = sample()
  snapshot.services[0].allowDelegation = true
  const requests: Command[] = []
  await connect(page, async (request) => {
    if (request.op === 'snapshot') return { ok: true, snapshot }
    if (request.op === 'pick_project') return { ok: true, project: { id: 'repo', path: '/demo', paths: ['/demo'], pendingTrust: [] } }
    requests.push(request)
    return { ok: true, id: null }
  })
  await page.locator('.tree-link').click()
  await page.getByLabel('任务文本').fill('检查目录')
  await page.getByLabel('完全自主模式').check()
  const open = async () => {
    await page.getByRole('button', { name: '选择项目', exact: true }).click()
    await page.getByRole('button', { name: '发送', exact: true }).click()
  }
  await open()
  const dialog = page.getByRole('dialog')
  const select = combo(dialog, '写入与离线执行')
  const confirm = dialog.getByLabel(/我有权共享项目代码/)
  const grant = dialog.getByRole('button', { name: '授权并发送' })
  const fill = dialog.getByRole('button', { name: '填入项目内全部受支持操作' })
  const standard = '允许项目内写入，离线命令逐项审批'
  await expect(select).toHaveText(standard)
  await expectOptions(select, [standard, '限时预授权上级审阅'])
  await confirm.check()
  await expect(grant).toBeEnabled()
  await select.press('Enter')
  await expect(page.getByRole('option', { selected: true })).toHaveText(standard)
  await expect(page.getByRole('option', { selected: true })).toBeFocused()
  await page.keyboard.press('ArrowDown')
  await expect(page.getByRole('option', { name: '限时预授权上级审阅' })).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(select).toHaveText('限时预授权上级审阅')
  await expect(confirm).not.toBeChecked()
  await expect(confirm).toBeDisabled()
  expect(requests).toEqual([])
  await fill.click()
  await expect(grant).toBeDisabled()
  await expect(dialog.getByLabel('允许写入的路径')).toHaveValue('.')
  await expect(dialog.locator('fieldset input:checked')).toHaveCount(8)
  await expect(dialog).toContainText('可能覆盖现有代码')
  await expect(dialog).toContainText('根助手自己执行')
  await expect(dialog).toContainText('无法联网、安装依赖或发布')
  await confirm.check()
  await dialog.getByRole('button', { name: '清空范围' }).click()
  await expect(confirm).not.toBeChecked()
  await expect(confirm).toBeDisabled()
  await expect(dialog.locator('fieldset input:checked')).toHaveCount(0)
  await dialog.getByLabel('允许写入的路径').fill('main.js')
  await confirm.check()
  await fill.click()
  await expect(confirm).not.toBeChecked()
  await expect(grant).toBeDisabled()
  expect(requests).toEqual([])
  await confirm.check()
  await grant.click()
  await expect(dialog).toHaveCount(0)
  expect(requests).toEqual([{
    op: 'submit', assistantId: 'assistant', serviceId: 'v1', sessionId: null,
    authorized: true, projectId: 'repo', projectAuthorized: true, autonomous: true, prompt: '检查目录',
    codexMode: 'auto_review', assistantInteraction: true,
    preapproval: {
      writePaths: ['.'], minutes: 10,
      commands: ['node_build', 'node_test', 'python_build', 'python_test', 'npm_build', 'npm_test', 'cargo_build', 'cargo_test'],
    },
  }])
  await expect(page.getByLabel('完全自主模式')).not.toBeChecked()
  await open()
  await expect(select).toHaveText(standard)
  await expect(confirm).not.toBeChecked()
})

test('长助手列表可搜索，点到列表外不改筛选，清空选项恢复全部助手', async ({ page }) => {
  await page.setViewportSize({ width: 880, height: 620 })
  const snapshot = sample()
  const root = snapshot.assistants[0]
  for (let i = 0; i < 12; i++) {
    snapshot.assistants.push({ ...root, id: 'fixture-agent-' + i, name: '写作组第' + i + '位', parentId: root.id })
  }
  await connect(page, async () => ({ ok: true, snapshot }))
  await page.getByRole('navigation').getByText('任务记录').click()
  const heading = page.getByRole('heading', { name: '任务记录' })
  const point = (await heading.boundingBox())!
  const owner = combo(page, '按助手筛选')
  const search = page.getByRole('searchbox', { name: /助手/ })
  await owner.click()
  await expect(search).toBeFocused()
  await expect(page.getByRole('listbox')).toBeInViewport({ ratio: 0.99 })
  expect((await search.boundingBox())!.y).toBeGreaterThan((await owner.boundingBox())!.y)
  await search.fill('第11位')
  await expect(page.getByRole('option')).toHaveText(['写作组第11位 · agent-11'])
  await page.mouse.click(point.x + 2, point.y + 2)
  await expect(search).toBeHidden()
  await expect(owner).toHaveText('全部助手')
  await owner.click()
  await expect(search).toHaveValue('')
  await search.fill('TURE-AGENT-11')
  await expect(page.getByRole('option')).toHaveText(['写作组第11位 · agent-11'])
  await search.press('Enter')
  await expect(owner).toContainText('写作组第11位')
  await choose(owner, '全部助手')
  await expect(owner).toHaveText('全部助手')
})

test('助手资料在窄窗仍可展开，滚动回最新和调整宽度不会丢失草稿', async ({ page }) => {
  const snapshot = sample()
  const root = snapshot.assistants[0]
  root.name = '春水'.repeat(30)
  snapshot.sessions.push({ id: 's', assistantId: root.id, serviceId: 'v1', createdAt: 0 })
  snapshot.tasks.push({
    id: 't', rootId: root.id, assistantId: root.id, initiatorId: null, parentId: null,
    sessionId: 's', serviceId: 'v1', backend: 'responses', prompt: '阅读长文', status: 'succeeded',
    project: false, result: '长段落与细节\n'.repeat(60), createdAt: 0, updatedAt: 1,
  })
  await connect(page, async () => ({ ok: true, snapshot }))
  await page.locator('.tree-link').click()
  const draft = page.getByLabel('任务文本')
  const panel = page.getByRole('complementary', { name: '助手资料' })
  const history = page.getByRole('region', { name: '对话记录' })
  await expect(panel).toBeVisible()
  await draft.fill('继续阅读')
  await page.setViewportSize({ width: 880, height: 620 })
  await expect(panel).toBeHidden()
  const toggle = page.getByRole('button', { name: '展开助手资料' })
  await toggle.press('Space')
  await expect(panel.getByRole('button', { name: '管理记忆' })).toBeVisible()
  await expect(page.getByRole('button', { name: '发送', exact: true })).toBeInViewport({ ratio: 1 })
  expect(await page.locator('.compose').evaluate((el) => el.scrollWidth - el.clientWidth)).toBeLessThanOrEqual(1)
  await page.getByRole('button', { name: '收起助手资料' }).press('Enter')
  await expect(panel).toBeHidden()
  await history.press('Home')
  await expect.poll(() => history.evaluate((el) => el.scrollTop)).toBe(0)
  await page.getByRole('button', { name: '回到最新' }).click()
  await expect(history).toBeFocused()
  await expect(history.getByText('查看任务记录')).toBeInViewport({ ratio: 1 })
  await expect(draft).toHaveValue('继续阅读')
})

test('任务和记忆可重置筛选，切换到关联任务时自动定位列表的当前行', async ({ page }) => {
  await page.setViewportSize({ width: 880, height: 620 })
  const snapshot = sample()
  for (let i = 0; i < 25; i++) {
    snapshot.tasks.push({
      id: 'task-' + i, rootId: 'assistant', assistantId: 'assistant', initiatorId: null, parentId: null,
      sessionId: null, serviceId: 'v1', backend: 'responses', prompt: '简报 ' + i, status: 'succeeded',
      result: '整理完毕', createdAt: i, updatedAt: i,
    })
  }
  snapshot.memories.push({
    id: 'memory', assistantId: 'assistant', taskId: 'task-0', body: '保留简报', state: 'retained',
    createdAt: 0, confirmedAt: 0,
  })
  await connect(page, async () => ({ ok: true, snapshot }))
  const reset = page.getByRole('button', { name: '重置筛选' })
  await page.getByRole('navigation').getByText('记忆库').click()
  await page.getByLabel('搜索记忆内容').fill('不匹配')
  await expect(page.getByText('没有符合条件的记忆。')).toBeVisible()
  await reset.click()
  await page.getByRole('button', { name: /来源任务/ }).click()
  const current = page.locator('.task-list [aria-pressed=true]')
  await expect(current).toContainText('简报 0')
  await expect(current).toBeInViewport({ ratio: 0.99 })
  await choose(combo(page, '按状态筛选'), '失败')
  await expect(page.getByText('没有符合条件的任务。')).toBeVisible()
  await reset.click()
  await expect(current).toBeInViewport({ ratio: 0.99 })
  await expect(page.locator('.task-info').getByText('整理完毕')).toBeInViewport({ ratio: 1 })
})
