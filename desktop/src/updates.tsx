import { invoke } from '@tauri-apps/api/core'
import { ArrowUpRight, Download, RefreshCw } from 'lucide-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import type { Reply, UpdateRequest, UpdateStatus } from './ipc'

type Action = Exclude<UpdateRequest, { op: 'update_status' }>

async function dispatch(request: UpdateRequest) {
  const reply = await invoke<Reply>('dispatch', { request })
  if (reply.ok && !('update' in reply)) throw Error()
  return reply
}

// Keep the action lock outside the modal. Reopening Settings observes the native
// operation without resubmitting it. Only update_status may run automatically.
export function useUpdates(open: boolean) {
  const [status, setStatus] = useState<UpdateStatus | null>(null)
  const [pending, setPending] = useState<Action['op'] | null>(null)
  const [error, setError] = useState('')
  const locked = useRef(false)
  const revision = useRef(0)
  const reading = useRef<number | null>(null)
  const working = !!pending || ['checking', 'downloading', 'installing'].includes(status?.phase ?? '')

  const refresh = useCallback(async () => {
    const id = revision.current
    if (reading.current === id) return
    reading.current = id
    try {
      const reply = await dispatch({ op: 'update_status' })
      // Never replace a new channel or a completed command with an older poll.
      if (id !== revision.current) return
      setStatus(reply.ok ? reply.update : null)
      setError(reply.ok ? '' : reply.error)
    } catch {
      if (id !== revision.current) return
      setStatus(null)
      setError('无法读取更新状态，请稍后重试。')
    } finally {
      if (reading.current === id) reading.current = null
    }
  }, [])

  useEffect(() => {
    if (!open) {
      setStatus(null)
      setError('')
      return
    }
    const sync = () => {
      if (document.hidden) {
        revision.current++
        setStatus(null)
      } else {
        void refresh()
      }
    }
    // Opening settings is an explicit user action. A restored WebView2 can
    // still report hidden before it delivers the visibility change event.
    void refresh()
    document.addEventListener('visibilitychange', sync)
    return () => {
      revision.current++
      document.removeEventListener('visibilitychange', sync)
    }
  }, [open, refresh])

  useEffect(() => {
    if (!open || !working) return
    const timer = window.setInterval(() => {
      // The action can finish before React commits the new state and
      // disposes this timer. Don't issue a new poll with the next revision.
      if (!document.hidden && (!pending || locked.current)) void refresh()
    }, 450)
    return () => window.clearInterval(timer)
  }, [open, working, pending, refresh])

  async function run(request: Action) {
    if (locked.current || working) return
    locked.current = true
    revision.current++
    setPending(request.op)
    setError('')
    try {
      const reply = await dispatch(request)
      setError(reply.ok ? '' : reply.error)
      if (reply.ok) setStatus(reply.update)
      else setStatus((last) => last && { ...last, phase: 'failed', candidate: null })
    } catch {
      setStatus(null)
      setError('未收到更新回执，请重新读取状态。')
    } finally {
      revision.current++
      locked.current = false
      setPending(null)
    }
  }

  return { status, error, working, pending, refresh, run }
}

function size(bytes: number) {
  if (bytes < 1024) return bytes + ' B'
  if (bytes < 1024 * 1024) return (bytes / 1024).toFixed(1) + ' KiB'
  return (bytes / (1024 * 1024)).toFixed(1) + ' MiB'
}

function message(status: UpdateStatus, pending: Action['op'] | null) {
  if (pending === 'check_update') return '正在检查更新…'
  if (pending === 'set_update_channel') return '正在切换渠道…'
  if (pending === 'install_update' && status.phase === 'available') return '正在准备下载…'
  switch (status.availability) {
    case 'unconfigured':
      return '此版本尚未配置更新签名。'
    case 'unsupported':
      return '当前系统暂不支持应用内更新，请前往发布页查看。'
    case 'not_installed':
      return '请先从发布页安装 Windows x64 版，再使用应用内更新。'
    case 'linux_manual':
      return '此安装方式或架构不支持应用内更新。请通过原包管理器（如 APT、DNF 或 Flatpak）更新，或从发布页手动升级。'
    case 'appimage_unavailable':
      return '无法安全更新此 AppImage。请在自己的非共享可写目录直接运行官方 x86_64 版，保留原文件名或改为 ThousandPonds.AppImage。也可从发布页手动升级。'
  }
  switch (status.phase) {
    case 'checking':
      return '正在检查更新…'
    case 'current':
      return '已是当前渠道的最新版本。'
    case 'ahead':
      return '当前版本高于该渠道的最新版本。不会降级，请等待更高版本或切换渠道。'
    case 'installing':
      return '正在安装，千潭阁即将退出。'
    case 'idle':
      return '检查更新会连接 GitHub，下载前需由你确认。'
    default:
      return status.message
  }
}

type Updater = ReturnType<typeof useUpdates>

export function UpdateSettings({ updater, blocked }: { updater: Updater; blocked: boolean }) {
  const { status, error, working, pending, refresh, run } = updater
  const disabled = blocked || working
  const candidate = status?.candidate
  const ready = status?.availability === 'ready'
  const failure =
    error || (!pending && status?.phase === 'failed' && (status.message || '更新失败，请重新检查。'))
  const hint = status && message(status, pending)
  return (
    <section className="updates" aria-labelledby="updates-title">
      <div className="row">
        <h3 id="updates-title">软件更新</h3>
        {status && <small className="push">当前版本 {status.currentVersion}</small>}
      </div>
      {status && (
        <>
          <div className="choices" role="radiogroup" aria-label="更新渠道">
            {(['stable', 'preview'] as const).map((channel) => (
              <label key={channel}>
                <input
                  type="radio"
                  name="update-channel"
                  value={channel}
                  disabled={disabled}
                  checked={channel === status.channel}
                  onChange={() => void run({ op: 'set_update_channel', channel })}
                />
                {channel === 'stable' ? '正式版' : '预览版'}
              </label>
            ))}
          </div>
          {status.channel === 'preview' && (
            <small>预览版可能不稳定。切回正式版后，需等到正式版的版本号更高才能更新。</small>
          )}
          <div className="row">
            <button
              className="outline"
              disabled={!ready || disabled}
              onClick={() => void run({ op: 'check_update' })}
            >
              <RefreshCw size={15} />
              检查更新
            </button>
            <button className="text" disabled={disabled} onClick={() => void run({ op: 'open_releases' })}>
              打开发布页
              <ArrowUpRight size={15} />
            </button>
          </div>
          {!failure && (status.phase === 'downloading' || hint) && (
            <div role="status">
              {status.phase === 'downloading' ? (
                <>
                  <p>
                    正在下载 {size(status.downloaded)}
                    {candidate && ' / ' + size(candidate.size)}
                  </p>
                  <progress
                    aria-label="下载进度"
                    value={candidate ? status.downloaded : undefined}
                    max={candidate?.size}
                  />
                </>
              ) : (
                <p>{hint}</p>
              )}
            </div>
          )}
          {!failure && !working && ready && status.phase === 'available' && candidate && (
            <Install
              key={JSON.stringify([status.channel, candidate])}
              candidate={candidate}
              disabled={blocked}
              install={() =>
                void run({
                  op: 'install_update',
                  version: candidate.version,
                  channel: status.channel,
                  authorized: true,
                })
              }
            />
          )}
        </>
      )}
      {failure && (
        <div role="alert" className="warning">
          {failure}
        </div>
      )}
      {!status &&
        (error ? (
          <button className="outline" disabled={disabled} onClick={() => void refresh()}>
            重新读取状态
          </button>
        ) : (
          <p role="status">正在读取更新状态…</p>
        ))}
    </section>
  )
}

function Install({
  candidate,
  disabled,
  install,
}: {
  candidate: NonNullable<UpdateStatus['candidate']>
  disabled: boolean
  install: () => void
}) {
  const [approved, approve] = useState(false)
  return (
    <div className="update-candidate">
      <div className="box">
        <div className="row">
          <strong role="status">可用版本 {candidate.version}</strong>
          <small className="push">{size(candidate.size)}</small>
        </div>
        <div className="copy" role="note" aria-label="更新说明" tabIndex={0} dir="auto">
          {candidate.notes}
        </div>
      </div>
      <small>请保存工作，等后台任务结束并关闭从千潭阁打开的终端。安装后千潭阁将自动重启。</small>
      <label className="check">
        <input
          type="checkbox"
          disabled={disabled}
          checked={approved}
          onChange={(e) => approve(e.target.checked)}
        />
        确认退出千潭阁并安装此版本
      </label>
      <button
        className="primary"
        disabled={!approved || disabled}
        onClick={() => {
          approve(false)
          install()
        }}
      >
        <Download size={16} />
        下载并安装
      </button>
    </div>
  )
}
