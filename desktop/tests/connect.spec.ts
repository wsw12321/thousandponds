import { createHash, randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { createServer } from 'node:http'
import { join } from 'node:path'
import { test, expect } from '@playwright/test'
import { connect, start } from './fixture'
import { choose, combo, expectOptions } from './choices'

const origin = 'https://ai.water555.com'
const legacyOrigin = 'https://codex.water555.com'
const identity = { id: 'thousandponds', name: '千潭阁' }
const token = (n = 32) => randomBytes(n).toString('base64url')

// Set AI_HUB_ASSETS to ai-hub/internal/server/assets at 5fc8789 for the actual
// authorization UI. Both modes use synthetic accounts and only loopback HTTP.
const assets = process.env.AI_HUB_ASSETS
const authorizePage = `<!doctype html><meta charset="utf-8">
  <button id="connect-confirm">确认授权</button><button id="connect-cancel">取消</button>
  <script>
    const params = Object.fromEntries(new URLSearchParams(location.search))
    function finish(result) {
      const target = new URL(params.redirect_uri)
      target.hash = new URLSearchParams({...result, state: params.state})
      location.replace(target.href)
    }
    document.querySelector('#connect-cancel').onclick = () => finish({error: 'access_denied'})
    document.querySelector('#connect-confirm').onclick = async () => {
      const {id, name, code_challenge} = params
      const res = await fetch('/api/connect/confirm', {method: 'POST',
        headers: {'Content-Type': 'application/json'}, body: JSON.stringify({id, name, code_challenge})})
      finish({code: (await res.json()).code})
    }
  </script>`

test('百川阁官方接入经浏览器确认、一次性兑换和模型发现，明确保存后才新增供应商', async ({ browser, page, baseURL }) => {
  const key = 'cgk_v1_' + token(12) + '_' + token()
  const oldKey = 'old-' + token()
  const customKey = 'custom-' + token()
  const secrets = new Set([key, oldKey, customKey])
  const calls: string[] = []
  const errors: string[] = []
  const launches: URL[] = []
  let code = ''
  let challenge = ''
  let baseUrl = origin + '/v1'
  let registered = true
  let connectionId = ''
  const gateway = createServer(async (req, res) => {
    res.setHeader('Content-Type', 'application/json')
    const operation = req.method + ' ' + req.url
    calls.push(operation)
    if (operation === 'POST /api/connect/exchange') {
      let body = ''
      for await (const chunk of req) body += chunk
      let grant
      try {
        grant = JSON.parse(body)
      } catch {
        errors.push('领取参数格式错误')
        return res.writeHead(400).end()
      }
      const verifier = grant.code_verifier
      if (verifier) secrets.add(verifier)
      if (!code || grant.code !== code || !/^[\w-]{43}$/.test(verifier) ||
          createHash('sha256').update(verifier).digest('base64url') !== challenge ||
          Object.keys(grant).sort().join() !== 'code,code_verifier' || req.headers.authorization ||
          req.headers.cookie || req.headers['content-type'] !== 'application/json') {
        errors.push('无效的领取请求或 PKCE 验证失败')
        return res.writeHead(410).end()
      }
      code = ''
      return res.end(JSON.stringify({
        app_id: identity.id, app_name: identity.name, api_key: key, expires_at: null,
        base_url: baseUrl,
      }))
    }
    if (operation === 'GET /v1/models' && req.headers.authorization === 'Bearer ' + key && !req.headers.cookie) {
      return res.end(JSON.stringify({ data: [{ id: 'codex-auto-review' }, { id: 'model-a' }, { id: 'model-b' }] }))
    }
    errors.push('不允许的网关请求')
    res.writeHead(403).end()
  })
  gateway.listen(0, '127.0.0.1')
  await once(gateway, 'listening')
  const addr = gateway.address()
  if (!addr || typeof addr === 'string') throw Error()
  const runtime = start({ port: addr.port, open: (url) => launches.push(new URL(url)) })
  const system = await browser.newPage({ serviceWorkers: 'block' })
  const dialog = page.getByRole('dialog', { name: '一键接入百川阁' })
  const entry = page.getByRole('button', { name: '一键接入百川阁' })
  const launch = dialog.getByRole('button', { name: '打开系统浏览器' })
  let redirect = ''
  let submitted = 0
  const safe = (value: unknown) => {
    const text = JSON.stringify(value)
    if ([...secrets].some((secret) => text.includes(secret))) {
      errors.push('接入凭据泄漏')
      throw Error('接入凭据泄漏')
    }
  }

  async function settings() {
    const reply = await runtime.dispatch({ op: 'snapshot' })
    if (!reply.ok || !('snapshot' in reply)) throw Error()
    safe(reply)
    const { providers, assistants, services, tasks } = reply.snapshot
    return { providers, assistants, services, tasks }
  }

  async function open() {
    const count = launches.length
    await expect(dialog).toContainText(origin + '/connect/authorize')
    await expect(dialog).not.toContainText(legacyOrigin)
    await launch.click()
    await expect(dialog).toContainText('等待浏览器确认')
    expect(launches).toHaveLength(count + 1)
    const url = launches[count]
    const params = url.searchParams
    expect(url.origin + url.pathname).toBe(origin + '/connect/authorize')
    expect(url.username + url.password + url.hash).toBe('')
    expect([...params.keys()].sort()).toEqual(['code_challenge', 'id', 'name', 'redirect_uri', 'state'])
    expect(params.get('id')).toBe(identity.id)
    expect(params.get('name')).toBe(identity.name)
    for (const field of ['state', 'code_challenge', 'redirect_uri']) {
      expect(launches.slice(0, count).some((u) => u.searchParams.get(field) === params.get(field))).toBe(false)
    }
    expect(params.get('state')).toMatch(/^[\w-]{43}$/)
    expect(params.get('code_challenge')).toMatch(/^[\w-]{43}$/)
    redirect = params.get('redirect_uri')!
    expect(redirect).toMatch(/^http:\/\/127\.0\.0\.1:\d+\/[\w/-]{24,}$/)
    await expect(dialog).toContainText(new URL(redirect).origin)
    await expect(dialog).not.toContainText(new URL(redirect).pathname)
    await system.goto(url.href)
    if (!registered) {
      await expect(system.getByText('无法授权此应用', { exact: true })).toBeVisible()
      await expect(dialog).toContainText('未加入官方白名单')
      return
    }
    await expect(system.locator('#connect-confirm')).toBeVisible()
    if (assets) await expect(system.locator('#connect-identity')).toHaveText('官方应用 ID · 千潭阁')
  }

  async function finish(action: 'confirm' | 'cancel') {
    const before = submitted
    await system.locator('#connect-' + action).click()
    await expect(system.locator('body')).toContainText('授权结果已送达')
    expect(submitted).toBe(before + 1)
    expect(system.url() === redirect).toBe(true)
    safe(await system.content())
  }

  try {
    // Only the exact loopback callback reaches a socket in the simulated OS browser.
    await system.route('**/*', async (route) => {
      const req = route.request()
      const url = new URL(req.url())
      if (url.href === redirect) {
        if (req.method() === 'POST') {
          submitted++
          if (!await system.evaluate(() => location.hash === '')) errors.push('提交前未清理片段')
        }
        return route.continue()
      }
      safe([req.url(), req.headers(), req.postData()])
      if (url.origin === origin) {
        if (url.pathname === '/connect/authorize') {
          if (assets) return route.fulfill({ path: join(assets, 'index.html') })
          return route.fulfill({ contentType: 'text/html; charset=utf-8', body: registered ? authorizePage : '无法授权此应用' })
        }
        if (assets && /^\/static\/(theme\.js|app\.js|style\.css|favicon\.svg)$/.test(url.pathname)) {
          return route.fulfill({ path: join(assets, url.pathname.slice(8)) })
        }
        if (url.pathname === '/api/connect/info') {
          if (!registered) return route.fulfill({ status: 403, json: { error: { code: 'connect_app_not_allowed' } } })
          return route.fulfill({ json: { ...identity, user_id: 'user', official: true, official_name: identity.name, key: null } })
        }
        if (url.pathname === '/admin/state') {
          return route.fulfill({ json: { user: { id: 'user', username: 'tester', role: 'member' }, recently_verified: true } })
        }
        if (url.pathname === '/api/connect/confirm' && req.method() === 'POST') {
          const data = req.postDataJSON()
          if (data.id !== identity.id || data.name !== identity.name ||
              data.code_challenge !== launches.at(-1)!.searchParams.get('code_challenge')) errors.push('授权参数不一致')
          challenge = data.code_challenge
          code = 'cgc_v1_' + token()
          secrets.add(code)
          return route.fulfill({ json: { code, expires_in: 3600 } })
        }
        if (assets && ['/public/gateway-status', '/site/community', '/auth/oidc/config'].includes(url.pathname)) {
          return route.fulfill({ json: {} })
        }
      }
      errors.push('授权页请求了意外地址')
      await route.abort()
    })
    await page.route('**/*', (route) => {
      if (new URL(route.request().url()).origin === baseURL) return route.continue()
      errors.push('桌面页面发出了外部请求')
      return route.abort()
    })
    // Reproduce preview.9's stored endpoint and an existing assistant bound to it.
    const legacy = await runtime.dispatch({
      op: 'save_provider', id: null, protocol: 'openai', name: '百川阁', isDefault: true,
      url: legacyOrigin + '/v1', apiKey: oldKey, models: ['old'], customModels: [], defaultModel: 'old',
    })
    if (!legacy.ok || !('id' in legacy) || !legacy.id) throw Error()
    expect((await runtime.dispatch({
      op: 'create_assistant', parentId: null, name: '旧助手', deletable: false,
      providerId: legacy.id, model: 'old', allowDelegation: false,
    })).ok).toBe(true)
    expect((await runtime.dispatch({
      op: 'save_provider', id: null, protocol: 'openai', name: '自建供应商', isDefault: false,
      url: legacyOrigin + '.example.invalid/v1', apiKey: customKey, models: ['own'], customModels: [], defaultModel: 'own',
    })).ok).toBe(true)
    const before = await settings()
    expect(before.services).toMatchObject([{ providerId: legacy.id, url: legacyOrigin + '/v1/responses' }])
    expect(before.assistants[0].serviceId).toBe(before.services[0].id)
    await connect(page, async (request) => {
      const reply = await runtime.dispatch(request)
      safe([request, reply])
      if (reply.ok && 'connectionId' in reply) connectionId = reply.connectionId
      return reply
    })
    await page.getByRole('button', { name: '全局设置' }).click()
    await page.getByRole('button', { name: '供应商设置' }).click()
    const oldCard = page.getByRole('article').filter({ hasText: '旧助手' })
    await expect(oldCard).toContainText('重新授权')
    await expect(oldCard).toContainText('不会自动将旧密钥转发')
    await expect(page.getByRole('article').filter({ hasText: '自建供应商' })).not.toContainText('重新授权')
    await oldCard.getByRole('button', { name: '编辑' }).click()
    const edit = page.getByRole('dialog', { name: '编辑供应商' })
    await edit.getByLabel('服务 URL').fill(origin + '/v1')
    await expect(edit.getByLabel('API Key')).toBeEmpty()
    await expect(edit.getByRole('button', { name: '获取模型' })).toBeDisabled()
    await expect(edit.getByRole('button', { name: '保存供应商' })).toBeDisabled()
    await edit.getByRole('button', { name: '取消' }).click()
    await entry.click()
    await expect(dialog).toContainText('未加入官方白名单')
    await expect(dialog).toContainText('thousandponds')
    expect(launches).toHaveLength(0)

    await open()
    await finish('cancel')
    await expect(dialog.getByRole('alert')).toContainText('取消')
    expect(calls).toEqual([])
    registered = false
    await open()
    await dialog.getByRole('button', { name: '关闭' }).click()
    await expect(dialog).toHaveCount(0)
    await expect.poll(() => fetch(redirect, { redirect: 'error' }).then(() => false, () => true)).toBe(true)
    expect(calls).toEqual([])

    registered = true
    await entry.click()
    const rejected = [legacyOrigin + '/v1', origin + '.example.invalid/v1', origin + '/other']
    for (const unexpected of rejected) {
      baseUrl = unexpected
      const from = calls.length
      await open()
      await finish('confirm')
      await expect(dialog.getByRole('alert')).toContainText('不匹配')
      await expect(dialog.getByRole('button', { name: '保存供应商' })).toHaveCount(0)
      expect(calls.slice(from)).toEqual(['POST /api/connect/exchange'])
      expect(errors).toEqual([])
      expect(await settings()).toEqual(before)
    }
    baseUrl = origin + '/v1'
    await open()
    await finish('confirm')
    await expectOptions(combo(dialog, '默认模型'), ['model-a', 'model-b'])
    // Hiding the native window invalidates the grant even after discovery.
    await runtime.dispatch({ op: 'cancel_connect', connectionId })
    await page.evaluate(() => window.dispatchEvent(new Event('focus')))
    await expect(dialog.getByRole('alert')).toContainText('取消')
    await expect(dialog.getByRole('button', { name: '保存供应商' })).toHaveCount(0)
    await open()
    await finish('confirm')
    await choose(combo(dialog, '默认模型'), 'model-b')
    await expect(dialog).toContainText(origin + '/v1')
    const newName = '百川阁（ai.water555.com）'
    await expect(dialog.getByLabel('供应商名称')).toHaveValue(newName)
    expect(await settings()).toEqual(before)
    await dialog.getByRole('button', { name: '保存供应商' }).click()
    await expect(dialog).toHaveCount(0)
    const newCard = page.getByRole('article').filter({ hasText: newName })
    await expect(newCard).toContainText('model-b')
    await expect(newCard).not.toContainText('重新授权')
    await expect(oldCard.getByText('默认供应商', { exact: true })).toBeVisible()
    const after = await settings()
    expect(after.providers).toHaveLength(before.providers.length + 1)
    expect(after.providers).toEqual(expect.arrayContaining(before.providers))
    expect(after.providers).toContainEqual(expect.objectContaining({
      name: newName, defaultModel: 'model-b', isDefault: false, protocol: 'openai', url: origin + '/v1/responses',
    }))
    expect(after.tasks).toEqual([])
    expect(after.services).toEqual(before.services)
    expect(after.assistants).toEqual(before.assistants)
    expect(launches).toHaveLength(4 + rejected.length)
    expect(calls).toEqual([
      ...rejected.map(() => 'POST /api/connect/exchange'),
      'POST /api/connect/exchange', 'GET /v1/models',
      'POST /api/connect/exchange', 'GET /v1/models',
    ])
    expect(errors).toEqual([])
  } finally {
    await system.close()
    await page.close()
    await runtime.close()
    gateway.close()
    gateway.closeAllConnections()
  }
})
