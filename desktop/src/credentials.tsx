import { invoke } from '@tauri-apps/api/core'
import { Download, RefreshCw } from 'lucide-react'
import { useEffect, useRef, useState } from 'react'
import type { CredentialRequest, CredentialStatus, Reply } from './ipc'
import { useApp } from './state'

const serviceHints = {
  ready: 'Secret Service 已连接，默认密钥环已解锁。使用时仍需验证访问权限。',
  missing: '未检测到桌面 Secret Service。',
  inactive: 'Secret Service 尚未启动。若启动失败，请注销并重新登录桌面后再检查。',
  locked: '默认密钥环已锁定。请在桌面的密钥环管理器中解锁后重新检查。',
  denied: '系统策略限制访问 Secret Service。请联系管理员检查权限。',
  unavailable: '无法确认 Secret Service 状态。请检查桌面密钥环服务，或注销并重新登录。',
  unconfigured: '尚未设置默认密钥环。请在桌面密钥环管理器中创建，或在首次保存时按系统提示创建。',
  no_session: '无法连接到用户的 D-Bus 会话。请登录图形桌面后重新打开千潭阁。',
}

const installerHints = {
  apt: '',
  unsupported: '一键安装仅支持 Debian 和 Ubuntu。请通过本机软件管理器安装缺少的组件。',
  unavailable: 'APT 或系统授权工具不可用。请联系管理员安装缺少的组件。',
  restricted: '当前权限不允许一键安装。请使用普通桌面账户，或联系管理员。',
}

const progress = {
  linux_credential_status: '正在检查凭证库…',
  install_linux_credentials: '等待系统确认或安装完成…',
  activate_linux_credentials: '正在请求桌面启动 Secret Service…',
}

type Operation = CredentialRequest['op']
type Result = Extract<Reply, { ok: false } | { credentials: CredentialStatus }>
// Reopening Settings joins the same request. Never replay an installation on mount.
let active: { op: Operation; result: Promise<Result> } | null = null

async function request(op: Operation): Promise<Result> {
  try {
    const reply = await invoke<Reply>('dispatch', { request: { op } })
    if (!reply.ok || 'credentials' in reply) return reply
  } catch {
    // A failed transport can leave the native action running. Don't echo details.
  }
  return { ok: false, error: '未收到凭证库操作回执。请先重新检查状态。' }
}

export function CredentialSettings() {
  const { snapshot, busy, refresh } = useApp()
  const [pending, setPending] = useState(active)
  const [reply, setReply] = useState<Result | null>(null)
  const panel = useRef<HTMLElement>(null)

  useEffect(() => {
    if (!pending) return
    void pending.result.then((result) => {
      setReply(result)
      setPending(null)
    })
  }, [pending])

  useEffect(() => {
    if (reply) panel.current?.scrollIntoView({ block: 'nearest' })
  }, [reply])

  function run(op: Operation) {
    if (busy || pending || active) return
    const result = request(op).finally(() => {
      active = null
      void refresh()
    })
    active = { op, result }
    setPending(active)
    setReply(null)
  }

  if (!snapshot.linuxCredentials) {
    return snapshot.keychainSupported ? '平台支持，使用时验证访问权限' : '不支持'
  }

  const status = reply?.ok ? reply.credentials : null
  const missing = status && (status.tool === 'missing' || status.service === 'missing')
  const install = missing && status.installer === 'apt' && status.packages.length > 0
  return (
    <section className="credential-settings" aria-label="系统凭证库" ref={panel}>
      <div className="row">
        {!reply && !pending && (
          <span>{snapshot.keychainSupported ? '已检测到 secret-tool' : '未检测到可用的 secret-tool'}</span>
        )}
        <button className="text" disabled={busy || !!pending} onClick={() => run('linux_credential_status')}>
          <RefreshCw size={14} />{reply || pending ? '重新检查' : '检查凭证库'}
        </button>
      </div>
      {reply && !reply.ok && <div role="alert" className="warning">{reply.error}</div>}
      <div role="status">
        {pending && progress[pending.op]}
        {status && (
          <>
            {status.message && <p>{status.message}</p>}
            {status.tool === 'missing' && '缺少 secret-tool（libsecret-tools）。'}
            {status.tool === 'unsafe' && 'secret-tool 未通过安全检查。请联系管理员检查系统软件包和权限。'}
            {serviceHints[status.service]}
            {missing && installerHints[status.installer]}
          </>
        )}
      </div>
      {install && (
        <div className="box">
          <span>将通过 APT 安装 {status.packages.join('、')} 及必要依赖。</span>
          <small>仅支持 Debian 和 Ubuntu。只在系统授权窗口输入密码。</small>
          <button className="primary" disabled={busy} onClick={() => run('install_linux_credentials')}>
            <Download size={15} />一键安装
          </button>
        </div>
      )}
      {status?.service === 'inactive' && !install && (
        <div className="row">
          <button className="outline" disabled={busy} onClick={() => run('activate_linux_credentials')}>
            启动 Secret Service
          </button>
        </div>
      )}
    </section>
  )
}
