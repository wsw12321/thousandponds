import { invoke } from '@tauri-apps/api/core'
import { useUpdates } from './updates'
import { createContext, useCallback, useContext, useEffect, useRef, useState } from 'react'
import {
  describe,
  type ID,
  type Assistant,
  type Cli,
  type Reply,
  type Snapshot,
  type Write,
} from './ipc'

export type View =
  | { name: 'home' }
  | { name: 'providers' }
  | { name: 'assistant'; id: ID; session?: ID | null }
  | { name: 'tasks'; id?: ID; owner?: ID }
  | { name: 'memories'; owner?: ID; pending?: boolean }

export type Modal =
  | { name: 'provider'; id?: ID }
  | { name: 'create'; parent: ID | null }
  | { name: 'profile' | 'service'; id: ID }
  | { name: 'record'; owner?: ID }
  | { name: 'settings' }
  | { name: 'processes' }
  | { name: 'interactive'; backend?: Cli }
  | {
      name: 'confirm'
      title: string
      detail: string
      label: string
      command: Write
      danger?: boolean
      then?: () => void
    }

// Only these two UI preferences are persisted in the WebView.
type Preferences = { ctrlToSend: boolean; defaultDelegation: boolean }
const preferenceKey = 'thousandponds.preferences.v1'
function loadPreferences(): Preferences {
  try {
    const stored = JSON.parse(localStorage.getItem(preferenceKey) ?? '{}')
    return { ctrlToSend: stored.ctrlToSend === true, defaultDelegation: stored.defaultDelegation !== false }
  } catch {
    return { ctrlToSend: false, defaultDelegation: true }
  }
}

function usePonds(data: Snapshot | null) {
  const [view, navigate] = useState<View>({ name: 'home' })
  const [modal, setModal] = useState<Modal | null>(null)
  const updater = useUpdates(modal?.name === 'settings')
  const [error, setError] = useState('')
  const [notice, setNotice] = useState('')
  const [busy, setBusy] = useState(false)
  const [offline, setOffline] = useState('')
  const [snapshot, setSnapshot] = useState(data)
  const [preferences, setPreferences] = useState(loadPreferences)
  const pollingMs = snapshot?.codexProcesses.some((p) => p.endedAt === null) || snapshot?.tasks.some((task) =>
    task.status === 'queued' || task.status === 'running' || task.status === 'waiting',
  ) ? 300 : 2500
  const lock = useRef(false)
  const polling = useRef<Promise<void> | null>(null)

  function changePreferences(change: Partial<Preferences>) {
    const next = { ...preferences, ...change }
    setPreferences(next)
    try {
      localStorage.setItem(preferenceKey, JSON.stringify(next))
      setError('')
    } catch {
      setError('无法保存偏好设置，本次修改仅在当前窗口有效。')
    }
  }

  const refresh = useCallback(() => {
    if (polling.current) return polling.current
    polling.current = invoke<Reply>('dispatch', { request: { op: 'snapshot' } })
      .then((reply) => {
        if (!reply.ok) setOffline(reply.error)
        else if ('snapshot' in reply) {
          setSnapshot(reply.snapshot)
          setOffline('')
        } else setOffline('后台没有返回水域数据。')
      })
      .catch(() => setOffline('无法连接本机后台，请从千潭阁桌面应用打开。'))
      .finally(() => {
        polling.current = null
      })
    return polling.current
  }, [])

  useEffect(() => {
    const sync = () => {
      if (!lock.current && !document.hidden) void refresh()
    }
    sync()
    const timer = window.setInterval(sync, pollingMs)
    document.addEventListener('visibilitychange', sync)
    window.addEventListener('focus', sync)
    return () => {
      window.clearInterval(timer)
      document.removeEventListener('visibilitychange', sync)
      window.removeEventListener('focus', sync)
    }
  }, [refresh, pollingMs])

  useEffect(() => {
    if (!notice) return
    const timer = window.setTimeout(() => setNotice(''), 3200)
    return () => window.clearTimeout(timer)
  }, [notice])

  function show(next: Modal | null) {
    if (lock.current) return
    setError('')
    setModal(next)
  }
  function go(next: View) {
    if (lock.current) return
    setError('')
    setModal(null)
    navigate(next)
  }
  async function write(request: Write, message: string, done?: (id: ID | null) => void) {
    if (lock.current || offline) return
    lock.current = true
    setBusy(true)
    setNotice('')
    setError('')
    let id: ID | null
    try {
      // Drain the previous read before the mutation, and never retry a write on transport failure.
      if (polling.current) await polling.current
      const reply = await invoke<Reply>('dispatch', { request })
      if (!reply.ok) {
        setError(reply.error)
        return
      }
      if (!('id' in reply) || (request.op === 'open_interactive' && reply.id !== null)) throw Error()
      id = reply.id
      await refresh()
    } catch {
      setError(
        request.op === 'open_interactive'
          ? '未收到启动回执。请先检查是否已有终端窗口，避免重复打开。'
          : '未收到操作回执。请先查看最新记录，确认结果后再操作。',
      )
      await refresh()
      return
    } finally {
      lock.current = false
      setBusy(false)
    }
    setModal(null)
    setNotice(message)
    done?.(id)
  }

  const active = snapshot?.assistants.filter((a) => a.deletedAt === null) ?? []
  const byId = new Map(snapshot?.assistants.map((a) => [a.id, a]))
  function who(id: ID | null) {
    if (!id) return '我'
    const a = byId.get(id)
    return a ? describe(a) : id
  }
  function serviceOf(assistant: Assistant) {
    return snapshot?.services.find((s) => s.id === assistant.serviceId)
  }
  return {
    view,
    modal,
    updater,
    preferences,
    changePreferences,
    show,
    go,
    snapshot,
    offline,
    refresh,
    notice,
    error,
    setError,
    busy: busy || !!offline,
    write,
    active,
    byId,
    who,
    serviceOf,
  }
}

type Context = ReturnType<typeof usePonds> & { snapshot: Snapshot }
export const AppState = createContext<Context | null>(null)
export const useApp = () => useContext(AppState)!
export function useDesktop() {
  return usePonds(null)
}
