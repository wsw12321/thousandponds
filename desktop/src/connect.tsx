import { invoke } from '@tauri-apps/api/core'
import { ExternalLink, LockKeyhole } from 'lucide-react'
import { useEffect, useRef, useState, type FormEvent } from 'react'
import { codexNames, protocols, type ConnectRequest, type Reply } from './ipc'
import { Select } from './select'
import { useApp } from './state'

const origin = 'https://ai.water555.com'

function dispatch(request: ConnectRequest) {
  return invoke<Reply>('dispatch', { request })
}

function cancel(connectionId: string) {
  // On transport loss the native deadline still releases the listener and any pending key.
  void dispatch({ op: 'cancel_connect', connectionId }).catch(() => {})
}

type Attempt = { connectionId?: string; timer?: number }
type Step = 'idle' | 'starting' | { redirectOrigin: string; models: string[] | null }

export function Connect() {
  const { show, write, busy, snapshot, setError } = useApp()
  const active = useRef<Attempt | null>(null)
  const [step, setStep] = useState<Step>('idle')
  const [name, setName] = useState(() =>
    snapshot.providers.some((p) => p.name === '百川阁') ? '百川阁（ai.water555.com）' : '百川阁')
  const [model, select] = useState('')
  const session = typeof step === 'object' ? step : null
  const models = session?.models
  const blocked = busy || !snapshot.keychainSupported

  function stop() {
    const id = active.current?.connectionId
    window.clearTimeout(active.current?.timer)
    active.current = null
    if (id) cancel(id)
  }

  useEffect(() => {
    function leave() {
      stop()
      setStep('idle')
    }
    window.addEventListener('pagehide', leave)
    return () => {
      window.removeEventListener('pagehide', leave)
      stop()
    }
  }, [])

  // A native window close hides the window and discards the pending grant.
  // Once model polling has stopped, recheck it when the owner returns.
  useEffect(() => {
    if (!models) return
    async function check() {
      const attempt = active.current
      if (!attempt?.connectionId || document.hidden) return
      const reply = await dispatch({ op: 'connect_status', connectionId: attempt.connectionId }).catch(() => null)
      if (active.current !== attempt || reply?.ok) return
      stop()
      setStep('idle')
      setError(reply?.error ?? '无法确认接入状态，请重新接入。')
    }
    window.addEventListener('focus', check)
    document.addEventListener('visibilitychange', check)
    return () => {
      window.removeEventListener('focus', check)
      document.removeEventListener('visibilitychange', check)
    }
  }, [models, setError])

  async function start() {
    if (blocked || active.current) return
    const attempt: Attempt = {}
    active.current = attempt
    setError('')
    setStep('starting')

    function fail(message: string) {
      if (active.current !== attempt) return
      stop()
      setStep('idle')
      setError(message)
    }

    // Also expire an unsaved model choice after status polling stops.
    attempt.timer = window.setTimeout(() => fail('接入已超时，请关闭原授权页后重新接入。'), 10 * 60_000)
    try {
      const reply = await dispatch({ op: 'start_connect' })
      if (!reply.ok) return fail(reply.error)
      if (!('connectionId' in reply) || !reply.connectionId) throw Error()
      const { connectionId, redirectOrigin } = reply
      // The dialog may already be closed by the time the system browser opens.
      if (active.current !== attempt) return cancel(connectionId)
      attempt.connectionId = connectionId
      if (!redirectOrigin) throw Error()
      setStep({ redirectOrigin, models: null })

      while (active.current === attempt) {
        await new Promise((resolve) => window.setTimeout(resolve, 500))
        if (active.current !== attempt) return
        const status = await dispatch({ op: 'connect_status', connectionId })
        if (active.current !== attempt) return
        if (!status.ok) return fail(status.error)
        if (!('connectModels' in status)) throw Error()
        if (status.connectModels === null) continue
        if (!status.connectModels.length) return fail('百川阁未返回可用模型，请检查账户权限。')
        select(status.connectModels[0])
        setStep({ redirectOrigin, models: status.connectModels })
        return
      }
    } catch {
      fail('未收到接入结果。请关闭原授权页，检查本机后台后重新接入。')
    }
  }

  async function save(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    const connectionId = active.current?.connectionId
    if (blocked || !connectionId || !models || !model || !name.trim()) return
    // A failed or unacknowledged save must not replay this authorization.
    window.clearTimeout(active.current?.timer)
    active.current = null
    let saved = false
    await write({ op: 'save_connect', connectionId, name: name.trim(), defaultModel: model }, '供应商已保存', () => {
      saved = true
    })
    if (!saved) {
      cancel(connectionId)
      setStep('idle')
    }
  }

  return (
    <form className="provider-form" autoComplete="off" onSubmit={save}>
      <h2 id="provider-title">一键接入百川阁</h2>
      {models ? (
        <>
          <p role="status">已获取 {models.length} 个模型 · {protocols.openai} · {origin}/v1</p>
          <div className="provider-fields">
            <label>
              供应商名称
              <input required maxLength={80} value={name} disabled={busy} onChange={(e) => setName(e.target.value)} />
            </label>
            <label>
              默认模型
              <Select
                label="默认模型" searchable required value={model} disabled={busy} onChange={select}
                options={models.map((value) => ({ value, label: value }))}
              />
            </label>
          </div>
          <p>
            {snapshot.providers.length
              ? '将新增供应商，保留现有配置及默认供应商。'
              : '这是首个供应商，保存后将成为默认供应商。'}
            不会自动绑定助手。使用此供应商时，{codexNames[snapshot.codexSource]} 将直连百川阁。
          </p>
        </>
      ) : (
        <>
          <p role="status">
            {session ? '等待浏览器确认。请核对应用、返回地址和端口，在 10 分钟内完成接入。'
              : '请仅从千潭阁官方发行版发起接入，在系统浏览器中核对授权信息。'}
          </p>
          <dl className="box">
            <dt>授权页</dt>
            <dd>{origin}/connect/authorize</dd>
            <dt>应用</dt>
            <dd>千潭阁 · thousandponds</dd>
            {session && <><dt>返回地址</dt><dd>{session.redirectOrigin}</dd></>}
          </dl>
          <p className="warning">
            只在上述授权页确认。若网址不符、未显示「官方应用 ID · 千潭阁」或提示未加入官方白名单，请取消接入并联系百川阁运营者。白名单只标记 ID，无法验证客户端身份。
          </p>
          <p>接入时只获取模型列表。授权后，应用可使用账户的模型权限，调用可能产生费用。</p>
        </>
      )}
      <small>
        同一账户的千潭阁授权在各设备共享密钥。取消接入不会撤销已确认的授权。
        如需撤销，请到百川阁「API Keys」管理，撤销将影响所有设备。
      </small>
      <footer>
        <small className="grow"><LockKeyhole size={13} />密钥由系统凭证库存储。</small>
        <button type="button" className="outline" onClick={() => show(null)}>取消</button>
        {models ? (
          <button type="submit" className="primary" disabled={blocked || !name.trim() || !model}>保存供应商</button>
        ) : !session && (
          <button type="button" className="primary" disabled={blocked || step === 'starting'} onClick={() => void start()}>
            <ExternalLink size={15} />{step === 'starting' ? '正在打开…' : '打开系统浏览器'}
          </button>
        )}
      </footer>
    </form>
  )
}
