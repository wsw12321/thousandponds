import { invoke } from '@tauri-apps/api/core'
import type { Command, Reply } from './ipc'

// Transport selection only. The executor authorizes each operation independently.
export const browser = !('__TAURI_INTERNALS__' in window)
const sessionKey = 'thousandponds.web.session.v1'
const openLink = '请在网页服务的终端输入 open 并按回车，用浏览器打开新的一次性链接。'
let token = ''
let showStatus: (message: string) => void

function remember(value: string) {
  token = value
  try {
    if (value) sessionStorage.setItem(sessionKey, value)
    else sessionStorage.removeItem(sessionKey)
  } catch {
    // With storage disabled the session only lasts until the next reload.
  }
}

type Responses = { session: { token: string }; commands: Reply; logout: { ok: boolean } }
async function post<T extends keyof Responses>(path: T, body: object, bearer?: string) {
  const controller = new AbortController()
  // A write may wait for the native keyring. Let the web server's 90 s
  // deadline elapse first. A lost receipt must never trigger a retry.
  const write = path === 'commands' && 'op' in body && body.op !== 'snapshot'
  const timer = window.setTimeout(() => controller.abort(), write ? 95_000 : 15_000)
  try {
    const response = await fetch('/api/v1/' + path, {
      method: 'POST',
      mode: 'same-origin',
      credentials: 'omit',
      redirect: 'error',
      cache: 'no-store',
      referrerPolicy: 'no-referrer',
      headers: {
        'Content-Type': 'application/json',
        ...(bearer && { Authorization: 'Bearer ' + bearer }),
      },
      body: JSON.stringify(body),
      signal: controller.signal,
    })
    if (response.status === 401) return { status: 401, data: null }
    if (!response.ok && response.status !== 403 && response.status !== 503) throw Error()
    return { status: response.status, data: await response.json() as Responses[T] }
  } finally {
    window.clearTimeout(timer)
  }
}

// Exchange the fragment once, before rendering any private data. A second
// ticket opened in this same tab starts a new session with a fresh snapshot.
export async function startSession(status: (message: string) => void) {
  showStatus = status
  window.addEventListener('hashchange', () => {
    if (location.hash.startsWith('#ticket=')) location.reload()
  })
  window.addEventListener('pageshow', (event) => {
    if (event.persisted) location.reload()
  })
  if (location.hash) {
    const ticket = new URLSearchParams(location.hash.slice(1)).get('ticket')
    remember('')
    status('正在验证网页会话…')
    try {
      history.replaceState(null, '', location.pathname)
      const { status: code, data } = await post('session', { ticket })
      if (code === 200 && typeof data?.token === 'string' && data.token) remember(data.token)
    } catch {
      status('无法连接本机网页服务。' + openLink)
      return false
    }
    if (!token) status('网页链接已失效。' + openLink)
  } else {
    try {
      token = sessionStorage.getItem(sessionKey) ?? ''
    } catch {
      // An authenticated reload requires access to this tab's session storage.
    }
    if (!token) status('无法连接本机后台。' + openLink)
  }
  return !!token
}

export async function logout() {
  const bearer = token
  if (!bearer) return
  remember('')
  showStatus('正在退出网页会话…')
  try {
    const { status, data } = await post('logout', {}, bearer)
    if (status !== 401 && !data?.ok) throw Error()
    showStatus('已退出网页会话。本地执行端继续运行。' + openLink)
  } catch {
    showStatus('已清除此标签页的登录信息。未收到退出回执，请停止本机网页服务以注销全部会话。')
  }
}

export async function dispatch(request: Command): Promise<Reply> {
  if (!browser) return invoke<Reply>('dispatch', { request })
  // Web only uses providers already configured by the owner on this machine.
  if (!token || 'apiKey' in request) throw Error()
  const { status, data } = await post('commands', request, token)
  if (!token) throw Error() // A response arrived after logout.
  if (status === 401) {
    remember('')
    showStatus('网页会话已失效。' + openLink)
    throw Error()
  }
  if (typeof data?.ok !== 'boolean' || (status !== 200 && data.ok)) throw Error()
  return data
}
