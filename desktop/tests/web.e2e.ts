import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import {
  chmodSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { test as base, expect, type Locator, type Page } from '@playwright/test'
import { choose, combo, expectOptions } from './choices'

const metadata = execFileSync('cargo', ['metadata', '--locked', '--no-deps', '--format-version=1', '--manifest-path', '../Cargo.toml'])
const debug = join(JSON.parse(metadata.toString()).target_directory, 'debug')
const windows = process.platform === 'win32'
const ext = windows ? '.exe' : ''
const executor = process.env.PONDS_EXECUTOR_BIN ?? join(debug, 'thousandponds-executor' + ext)
const web = process.env.PONDS_WEB_BIN ?? join(debug, 'thousandponds-web' + ext)
const fixture = join(debug, 'examples', 'web_fixture' + ext)

function start(root: string, bin: string, ...args: string[]) {
  const env: NodeJS.ProcessEnv = { ...process.env, XDG_DATA_HOME: root, TMPDIR: root }
  for (const key of ['DISPLAY', 'WAYLAND_DISPLAY', 'DBUS_SESSION_BUS_ADDRESS', 'XDG_RUNTIME_DIR']) delete env[key]
  const child = spawn(bin, args, { env, windowsHide: true })
  const stderr = createInterface({ input: child.stderr })
  stderr.on('line', line => console.error(line))
  const closed = new Promise<number | null>((resolve, reject) => {
    child.once('error', reject)
    child.once('close', resolve)
  })
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]()
  return {
    closed,
    input: child.stdin,
    lines,
    async project(path: string) {
      // Wait until the console has accepted the selection before picking it.
      const reply = once(stderr, 'line')
      child.stdin.write('project ' + path + '\n')
      expect((await reply)[0]).toContain('已选择目录')
    },
    async link(renew = false) {
      if (renew) child.stdin.write('open\n')
      for (;;) {
        const line = await lines.next()
        if (line.done) throw Error('网页服务未输出本机入口')
        const url = line.value.match(/http:\/\/127\.0\.0\.1:\d+\/#ticket=[a-f0-9]+/)?.[0]
        if (url) return new URL(url)
      }
    },
    async stop(signal = false) {
      if (child.exitCode === null && child.signalCode === null) {
        if (signal) child.kill('SIGTERM')
        else child.stdin.write('quit\n')
      }
      expect(await closed).toBe(0)
    },
    async cleanup() {
      if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL')
      await closed
    },
  }
}

type Services = {
  root: string
  profile: string
  run: (bin: string, ...args: string[]) => ReturnType<typeof start>
}
const test = base.extend<{ services: Services }>({
  services: async ({ page }, use) => {
    const root = mkdtempSync(join(tmpdir(), 'ponds-web-'))
    const processes: ReturnType<typeof start>[] = []
    const errors: string[] = []
    page.on('pageerror', e => errors.push(e.message))
    let origin: string | undefined
    page.on('request', req => {
      origin ??= new URL(req.url()).origin
      if (new URL(req.url()).origin !== origin) errors.push('存在非同源请求')
    })
    try {
      await use({
        root, profile: join(root, 'profile'),
        run(bin, ...args) {
          const proc = start(root, bin, ...args)
          processes.push(proc)
          return proc
        },
      })
      expect(errors).toEqual([])
    } finally {
      await Promise.allSettled(processes.map(p => p.cleanup()))
      rmSync(root, { recursive: true, force: true, maxRetries: 3 })
    }
  }
})

const button = (page: Page, name: string) => page.getByRole('button', { name, exact: true })

async function clickCommand(target: Locator, op: string) {
  // Closing a trust dialog can hide it before the executor acknowledges cancellation.
  const response = target.page().waitForResponse(r =>
    r.url().endsWith('/api/v1/commands') && r.request().postDataJSON().op === op)
  await target.click()
  const reply = await (await response).json()
  expect(reply.ok).toBe(true)
  return reply
}

async function login(page: Page, url: URL) {
  const session = page.waitForResponse(url.origin + '/api/v1/session')
  const document = await page.goto(url.href)
  // Reopening a ticket in the same document can be a fragment navigation.
  if (document) expect(document.headers()['content-security-policy']).toContain("connect-src 'self'")
  const { token } = await (await session).json()
  expect(!!token).toBe(true)
  expect(page.url()).toBe(url.origin + '/')
  expect(await page.evaluate(() => '__TAURI_INTERNALS__' in window)).toBe(false)
  return (data: object, headers: Record<string, string> = {}) =>
    page.request.post(url.origin + '/api/v1/commands', {
      data, headers: { Origin: url.origin, Authorization: 'Bearer ' + token, ...headers },
    })
}

async function create(page: Page) {
  await button(page, '添加水系').click()
  await page.getByLabel('助手名称').fill('网页助手')
  await button(page, '创建助手').click()
  await expect(page.getByRole('heading', { name: '网页助手', exact: true })).toBeVisible()
}

function sharedProject(root: string) {
  const parent = join(root, 'shared')
  mkdirSync(parent)
  if (windows) execFileSync('icacls.exe', [parent, '/grant', '*S-1-5-32-545:(OI)(CI)(M)'])
  const plain = join(parent, 'web-project')
  const git = join(plain, 'git-project')
  mkdirSync(git, { recursive: true })
  execFileSync('git', ['init', '--quiet', git])
  for (const dir of [plain, git]) {
    if (!windows) chmodSync(dir, 0o777)
    else {
      // Assert a real, inherited write grant to BUILTIN\Users regardless of OS language.
      execFileSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', `
        $ErrorActionPreference = 'Stop'
        $acl = [IO.Directory]::GetAccessControl([Environment]::CurrentDirectory)
        $rules = $acl.GetAccessRules($false,$true,[Security.Principal.SecurityIdentifier])
        if (!($rules | Where-Object {
          $_.IdentityReference.Value -eq 'S-1-5-32-545' -and $_.AccessControlType -eq 'Allow' -and
          ($_.FileSystemRights -band [Security.AccessControl.FileSystemRights]::WriteData)
        })) { throw 'Expected inherited write access for Users' }
      `], { cwd: dir })
    }
  }
  const file = join(plain, 'main.js')
  writeFileSync(file, 'export default 17;\n', { flag: 'wx' })
  return { plain: realpathSync.native(plain), git: realpathSync.native(git), file }
}

const snapshot = { op: 'snapshot' }
test('无桌面启动、会话边界、单写者、断开重连与退出', async ({ page, services: { run, profile, root } }) => {
  const server = run(web, '--data-dir', profile)
  const url = await server.link()
  const command = await login(page, url)
  expect((await command(snapshot)).status()).toBe(503)
  const worker = run(executor, '--data-dir', profile)
  if (!windows) worker.input.end() // No interactive terminal. Stop via SIGTERM below.
  await create(page)
  await expect(button(page, '交互式 CLI')).toHaveCount(0)
  await expect(page.getByLabel('API Key')).toHaveCount(0)
  expect(await run(executor, '--data-dir', profile).closed).toBe(1)
  const replay = await page.request.post(url.origin + '/api/v1/session', {
    headers: { Origin: url.origin }, data: { ticket: url.hash.slice('#ticket='.length) },
  })
  expect(replay.status()).toBe(401)
  expect((await command(snapshot, { Authorization: 'Bearer invalid' })).status()).toBe(401)
  expect((await command(snapshot, { Origin: 'https://example.invalid' })).status()).toBe(403)
  expect((await command(snapshot, { Host: 'example.invalid' })).status()).toBe(403)
  for (const body of [
    { op: 'open_interactive', backend: 'codex', mode: 'api', authorized: true },
    { op: 'pick_project', path: profile },
    { op: 'snapshot', extra: true },
    { op: 'submit_cli', authorized: true },
    { op: 'fetch_models', apiKey: 'never-echo', url: 'https://example.invalid', protocol: 'openai' },
    { op: 'set_autostart', enabled: true },
    { op: 'install_update' },
    { op: 'quit' },
  ]) {
    const refused = await command(body)
    expect(refused.status()).toBe(403)
    expect(await refused.text()).not.toContain('never-echo')
  }

  // The executor committed the write, but the browser lost its reply.
  let writes = 0
  await page.route('**/api/v1/commands', async route => {
    if (route.request().postDataJSON().op !== 'create_assistant') return route.continue()
    ++writes
    await route.fetch()
    await route.abort()
  })
  await button(page, '添加水系').click()
  await page.getByLabel('助手名称').fill('只创建一次')
  await button(page, '创建助手').click()
  await expect(page.getByRole('alert')).toContainText('未收到操作回执')
  await page.reload()
  await expect(button(page, '只创建一次')).toHaveCount(1)
  expect(writes).toBe(1)
  await page.unroute('**/api/v1/commands')
  await worker.stop(!windows)
  await expect(page.getByRole('alert')).toContainText('当前显示上次读取的记录')
  mkdirSync(join(root, 'native-project'))
  const folder = realpathSync.native(join(root, 'native-project'))
  const restarted = run(executor, '--data-dir', profile, '--project', folder)
  await expect(page.getByRole('alert')).toHaveCount(0)
  const pick = { op: 'pick_project' }
  expect((await (await command(pick)).json()).project.paths).toEqual([folder])
  expect((await (await command(pick)).json()).ok).toBe(false)
  await expect(button(page, '网页助手')).toBeVisible()
  await button(page, '退出网页会话').click()
  await expect(page.getByRole('status')).toContainText('已退出网页会话')
  await expect(button(page, '网页助手')).toHaveCount(0)
  expect((await command(snapshot)).status()).toBe(401)
  await login(page, await server.link(true))
  await expect(button(page, '网页助手')).toBeVisible()
  await server.stop()
  const next = run(web, '--data-dir', profile, '--port', url.port)
  await next.link()
  // The existing page must discard the stale session on its next poll.
  await expect(page.getByRole('status')).toContainText('网页会话已失效')
  await restarted.stop()
  await next.stop()
})

test('共享目录取消与信任、离线逐项审批、正式执行端重启后 Git 子目录继承和撤销', async ({ page, services: { run, profile, root } }) => {
  const data = join(profile, 'local-v1')
  const { plain, git, file } = sharedProject(root)
  const offline = run(fixture, profile)
  const server = run(web, '--data-dir', data)
  const command = await login(page, await server.link())
  await button(page, '全局设置').click()
  await button(page, '供应商设置').click()
  await expect(page.getByText(/--add-provider/)).toBeVisible()
  await expect(button(page, '添加供应商')).toHaveCount(0)
  await expect(page.locator('input[type=password]')).toHaveCount(0)
  await create(page)
  const { snapshot: view } = await (await command(snapshot)).json()
  expect(view.trustedProjects).toEqual([])
  const owner = view.assistants[0]
  const submit = {
    op: 'submit', assistantId: owner.id, serviceId: owner.serviceId, authorized: true,
    prompt: '禁止提交', sessionId: null, codexMode: 'manual', assistantInteraction: true,
  }
  expect((await command({ ...submit, authorized: false })).status()).toBe(403)
  expect((await command({ ...submit, codexMode: 'full_access', fullAccessConfirmed: true,
    projectId: 'unknown', projectAuthorized: true })).status()).toBe(403)
  expect((await (await command({ ...submit, projectId: 'unknown', projectAuthorized: true })).json()).ok).toBe(false)
  expect((await (await command({ op: 'review_project', id: 'unknown', approved: true })).json()).ok).toBe(false)

  const draft = page.getByLabel('任务文本')
  const last = page.locator('.history article').last()
  await draft.fill('整理计划')
  await button(page, '发送').click()
  await expect(last).toContainText('离线应答：整理计划')
  const mode = combo(page, 'Codex 审批模式')
  await expectOptions(mode, ['自动审核', '手动审批'])
  await choose(mode, '手动审批')
  await draft.fill('修改项目')
  await offline.project(plain)
  const { project } = await clickCommand(button(page, '选择项目'), 'pick_project')
  const trust = page.getByRole('dialog', { name: '信任项目目录？' })
  await expect(trust.locator('bdi')).toHaveText(plain)
  expect(project.pendingTrust).toEqual([plain])
  const confirm = { op: 'confirm_project_trust', projectId: project.id }
  expect((await command(confirm, { Authorization: 'Bearer invalid' })).status()).toBe(401)
  expect((await command(confirm, { Origin: 'https://example.invalid' })).status()).toBe(403)
  expect((await command({ ...confirm, path: root })).status()).toBe(403)
  expect((await (await command({ ...submit, projectId: project.id, projectAuthorized: true })).json()).ok).toBe(false)
  await clickCommand(trust.getByRole('button', { name: '取消' }), 'cancel_project_trust')
  await expect(trust).toHaveCount(0)
  await expect(page.locator('.project-path')).toHaveCount(0)
  expect((await (await command(confirm)).json()).ok).toBe(false)
  const cancelled = (await (await command(snapshot)).json()).snapshot
  expect(cancelled.trustedProjects).toEqual([])
  expect(cancelled.tasks).toHaveLength(1)
  expect(readFileSync(file, 'utf8')).toBe('export default 17;\n')

  await offline.project(plain)
  await button(page, '选择项目').click()
  await expect(trust.locator('bdi')).toHaveText(plain)
  await button(page, '信任目录').click()
  await expect(page.locator('.project-path bdi')).toHaveText(plain)
  await button(page, '发送').click()
  const grant = button(page, '授权并发送')
  await expect(grant).toBeDisabled()
  await page.getByRole('dialog').getByRole('checkbox').check()
  await grant.click()
  await page.locator('.project-requests').getByRole('button', { name: /写入 main.js/ }).click()
  expect(readFileSync(file, 'utf8')).toBe('export default 17;\n')
  await button(page, '仅批准这一次').click()
  await expect(last).toContainText('离线应答：修改项目')
  expect(readFileSync(file, 'utf8')).toBe('export default 42;\n')
  expect((await (await command({ op: 'pick_project' })).json()).ok).toBe(false)

  const report = await (await command(snapshot)).text()
  expect(report).not.toMatch(/web-fixture-only-credential|457afde6-796b-48b9-b225-2940af2fbccb|credentialRef/)
  const before = JSON.parse(report).snapshot
  expect(before.tasks).toHaveLength(2)
  expect(before.trustedProjects).toEqual([{ id: expect.any(String), path: plain }])
  await offline.stop()
  const worker = run(executor, '--data-dir', data, '--project', git)
  await page.reload()
  await button(page, '网页助手').click()
  await expect(last).toContainText('离线应答：修改项目')
  const { snapshot: after } = await (await command(snapshot)).json()
  for (const field of ['providers', 'assistants', 'services', 'sessions', 'tasks', 'events']) {
    expect(after[field]).toEqual(before[field])
  }
  const inherited = await clickCommand(button(page, '选择项目'), 'pick_project')
  expect(inherited.project).toMatchObject({ paths: [git], pendingTrust: [] })
  await expect(page.locator('.project-path bdi')).toHaveText(git)
  await expect(trust).toHaveCount(0)
  await button(page, '移除项目').click()

  // An in-tree link to a same-prefix sibling is a different trust decision.
  const sibling = plain + '-other'
  const alias = join(plain, 'outside')
  mkdirSync(sibling)
  symlinkSync(sibling, alias, windows ? 'junction' : 'dir')
  await worker.project(alias)
  await button(page, '选择项目').click()
  await expect(trust.locator('bdi')).toHaveText(sibling)
  await clickCommand(trust.getByRole('button', { name: '取消' }), 'cancel_project_trust')

  // Preselect while inherited trust is active, then revoke it before pickup.
  await worker.project(git)
  await button(page, '全局设置').click()
  const trusted = page.getByRole('region', { name: '已信任的项目目录' })
  await expect(trusted.locator('bdi')).toHaveText([plain])
  await clickCommand(trusted.getByRole('button', { name: '撤销信任' }), 'revoke_project_trust')
  expect((await (await command(snapshot)).json()).snapshot.trustedProjects).toEqual([])
  await page.reload()
  await button(page, '网页助手').click()
  await button(page, '选择项目').click()
  await expect(trust.locator('bdi')).toHaveText(git)
  await clickCommand(trust.getByRole('button', { name: '取消' }), 'cancel_project_trust')
  await expect(trust).toHaveCount(0)
  await worker.stop()
  await server.stop()
})

// Optional Linux check against the actual preview.12 executable, built separately.
// The old example deletes its own temporary profile on EOF. Snapshot its WAL via
// a read-only connection, then use the real default XDG path for both programs.
const previous = process.env.PONDS_12_FIXTURE
if (process.platform === 'linux' && previous) {
  test('.12 原有数据与凭证引用在默认目录原地保留', async ({ page, services: { root, run } }) => {
    const { DatabaseSync, backup } = await import('node:sqlite')
    const old = run(previous)
    async function send(request: object) {
      old.input.write(JSON.stringify(request) + '\n')
      const line = await old.lines.next()
      if (line.done) throw Error('.12 测试进程提前退出')
      const reply = JSON.parse(line.value)
      expect(reply.ok).toBe(true)
      return reply
    }
    await send({
      op: 'save_provider', id: null, name: '预览版供应商', protocol: 'openai',
      url: 'https://baseline.example.invalid/v1', apiKey: 'fixture-only',
      models: ['model12'], customModels: [], defaultModel: 'model12', isDefault: true,
    })
    const { id } = await send({ op: 'create_assistant', parentId: null, name: '预览版助手', deletable: false })
    await send({ op: 'add_memory', assistantId: id, body: '预览版记忆' })
    const serviceId = (await send(snapshot)).snapshot.assistants[0].serviceId
    const { project } = await send({ op: 'pick_project' })
    for (const task of [
      { prompt: '预览版记录' },
      { prompt: '修改项目', projectId: project.id, projectAuthorized: true },
    ]) {
      await send({
        op: 'submit', assistantId: id, serviceId, authorized: true, sessionId: null,
        codexMode: 'auto_review', assistantInteraction: true, ...task,
      })
      await expect.poll(async () => (await send(snapshot)).snapshot.tasks.at(-1).status).toBe('succeeded')
    }
    const before = (await send(snapshot)).snapshot
    const [temporary] = readdirSync(root)
    const name = 'thousandponds.sqlite3'
    const dir = join(root, 'com.water555.thousandponds', 'local-v1')
    mkdirSync(dir, { recursive: true, mode: 0o700 })
    const file = join(dir, name)
    const source = new DatabaseSync(join(root, temporary, 'data', name), { readOnly: true })
    const lookup = 'SELECT credential_ref FROM providers'
    const reference = source.prepare(lookup).get()!.credential_ref as string
    try {
      await backup(source, file)
      chmodSync(file, 0o600)
    } finally {
      source.close()
      old.input.end()
    }
    expect(await old.closed).toBe(0)

    const worker = run(executor)
    const server = run(web)
    const command = await login(page, await server.link())
    await button(page, '预览版助手').click()
    await expect(page.locator('.history')).toContainText('项目修改完成')
    await button(page, '记忆库').click()
    await expect(page.locator('body')).toContainText('预览版记忆')
    const report = await (await command(snapshot)).text()
    expect(report).not.toContain(reference)
    expect(report).not.toContain('fixture-only')
    const after = JSON.parse(report).snapshot
    expect(after.trustedProjects).toEqual([])
    for (const field of ['providers', 'assistants', 'services', 'sessions', 'tasks', 'events', 'memories']) {
      expect(after[field]).toEqual(before[field])
    }
    await worker.stop()
    await server.stop()
    const db = new DatabaseSync(file, { readOnly: true })
    try {
      expect(db.prepare('PRAGMA user_version').get()?.user_version).toBe(5)
      expect(db.prepare(lookup).get()?.credential_ref).toBe(reference)
      expect(db.prepare('PRAGMA integrity_check').get()?.integrity_check).toBe('ok')
    } finally {
      db.close()
    }
  })
}
