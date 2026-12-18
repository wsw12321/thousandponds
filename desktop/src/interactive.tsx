import { useState, type FormEvent } from 'react'
import { FolderOpen, SquareTerminal } from 'lucide-react'
import { clients, type Cli, type ConnectionMode } from './ipc'
import { useApp } from './state'

export function Interactive({ initial }: { initial?: Cli }) {
  const { busy, show, write, setError } = useApp()
  const [backend, choose] = useState<Cli>(initial ?? 'codex')
  const [mode, select] = useState<ConnectionMode>('login')
  const [approved, approve] = useState(false)
  const client = clients[backend]

  function revise() {
    approve(false)
    setError('')
  }

  function launch(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    if (!approved || busy) return
    // Neither the directory nor any terminal input crosses the WebView bridge.
    approve(false)
    void write(
      { op: 'open_interactive', backend, mode, authorized: true },
      '已提交终端启动请求，请在终端继续确认。',
    )
  }

  return (
    <form className="terminal" onSubmit={launch}>
      <header>
        <h2 id="terminal-title">
          <SquareTerminal size={21} />
          交互式 CLI
        </h2>
        <p>千潭阁不传入助手内容，不记录终端输出，也不会创建任务或记忆。</p>
        <details>
          <summary>终端要求</summary>
          <p>
            Windows x64 使用系统控制台。支持原版 Codex 0.178.0、Claude Code 2.1.351 和 OpenCode
            2.6.1 的本机 .exe，不运行 WSL 或脚本。Debian 使用 xterm 398-1，macOS 使用 WezTerm
            20240203-110809-5046fc22。启动失败时不会切换账号或提交单次文本任务。
          </p>
        </details>
      </header>
      <fieldset disabled={busy}>
        <legend>原版工具</legend>
        <div className="choices">
          {(Object.keys(clients) as Cli[]).map((key) => (
            <label key={key}>
              <input
                type="radio"
                name="backend"
                value={key}
                checked={backend === key}
                onChange={() => {
                  revise()
                  choose(key)
                }}
              />
              {clients[key].name}
            </label>
          ))}
        </div>
      </fieldset>
      <fieldset disabled={busy}>
        <legend>连接方式</legend>
        <div className="choices">
          <label>
            <input
              type="radio"
              name="mode"
              value="login"
              checked={mode === 'login'}
              onChange={() => {
                revise()
                select('login')
              }}
            />
            保留登录
          </label>
          <label>
            <input
              type="radio"
              name="mode"
              value="api"
              checked={mode === 'api'}
              onChange={() => {
                revise()
                select('api')
              }}
            />
            独立 API
          </label>
        </div>
        <p className="mode-info" aria-live="polite">
          {mode === 'login' ? (
            '沿用本机账号和配置。请在终端核对服务商和计费方式，不保证使用订阅额度。'
          ) : (
            <>
              使用独立临时配置，正常退出后清理，不注销日常账号。请在终端填写 {client.protocol} 的完整 HTTPS
              地址、模型和密钥。输入密钥时不会回显。
            </>
          )}
        </p>
      </fieldset>
      <section className="warning">
        项目配置、插件和工具权限可能生效。工作目录不限制文件访问范围。工具可能多次发送项目内容并产生费用，请在终端逐次核对操作。
      </section>
      <label className="check">
        <input
          type="checkbox"
          required
          disabled={busy}
          checked={approved}
          onChange={(e) => approve(e.target.checked)}
        />
        我仅选择可信、有权使用的非受管个人项目，同意本次打开 {client.name}。
      </label>
      <footer>
        <small>选好目录后，请在终端再次确认。</small>
        <button type="button" className="outline" disabled={busy} onClick={() => show(null)}>
          取消
        </button>
        <button type="submit" className="primary" disabled={busy || !approved}>
          <FolderOpen size={16} />
          选择项目目录
        </button>
      </footer>
    </form>
  )
}
