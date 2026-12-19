import { ShieldCheck } from 'lucide-react'
import { useState } from 'react'
import { agentEngine, shortId, type ProjectApproval } from './ipc'
import { useApp, type Modal } from './state'

// Make invisible direction overrides in filenames and source visible before approval.
const visible = (text: string) => text.replace(
  /[\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/gu,
  (ch) => '\\u' + ch.charCodeAt(0).toString(16).padStart(4, '0'),
)

export function ProjectGrant({ modal }: { modal: Extract<Modal, { name: 'project' }> }) {
  const { snapshot, byId, who, busy, show, write } = useApp()
  const { project, command, then } = modal
  const [confirmed, confirm] = useState(false)
  const service = snapshot.services.find((s) => s.id === command.serviceId)
  const assistant = byId.get(command.assistantId)
  if (!service?.configured || !assistant || assistant.deletedAt !== null || assistant.serviceId !== service.id) {
    return <p className="warning">助手或模型服务已变更，请关闭窗口后重新核对。</p>
  }
  return (
    <>
      <h2 id="project-title">授权本次项目任务</h2>
      <dl>
        <dt>项目目录</dt>
        <dd><bdi>{visible(project.path)}</bdi></dd>
        <dt>执行助手</dt>
        <dd>{who(assistant.id)} · {command.recursive ? '递归委派' : '普通任务'}</dd>
        <dt>当前来源</dt>
        <dd>{agentEngine(snapshot.codexSource)}（启动时按全局设置选择）</dd>
        <dt>模型服务</dt>
        <dd>{service.model}<br /><bdi>{service.url}</bdi></dd>
      </dl>
      <p className="copy box project-prompt">{command.prompt}</p>
      <p>
        {command.recursive ? '仅叶子助手执行，上级拆分并汇总。' : ''}
        本次任务{service.allowDelegation && '及其分派的子任务'}可读取此项目的代码，并将读取的内容发送给上述服务。
        请仅选择可信且不含密钥或其他敏感信息的项目。
      </p>
      <p>每次写入、离线构建或测试都需你单独批准。追问需重新选择项目，退出应用后授权失效。</p>
      {navigator.userAgent.includes('Windows') && (
        <small className="caution">Windows 上的构建和测试仅支持具备 MXC 的 Windows 11。缺少该沙箱时不会执行命令。</small>
      )}
      <label className="check">
        <input type="checkbox" checked={confirmed} disabled={busy} onChange={(e) => confirm(e.target.checked)} />
        我有权共享项目代码，同意本次授权
      </label>
      <footer>
        <button className="outline" onClick={() => show(null)}>取消</button>
        <button
          className="primary" disabled={busy || !confirmed}
          onClick={() => {
            confirm(false)
            void write({ ...command, projectId: project.id, projectAuthorized: true }, '项目任务已提交', then)
          }}
        >
          授权并发送
        </button>
      </footer>
    </>
  )
}

// A request never takes keyboard focus on arrival. The owner opens a particular
// request before acting, so polling cannot silently swap a second operation in.
export function ProjectRequests() {
  const { snapshot, who, show } = useApp()
  const pending = snapshot.projectApprovals
  if (!pending?.length) return null
  return (
    <section className="project-requests" aria-label="待审批的项目操作" aria-live="polite">
      <ShieldCheck size={16} />
      <strong>项目待审批 · {pending.length}</strong>
      <div className="grow">
        {pending.map((approval) => {
          const task = snapshot.tasks.find((t) => t.id === approval.taskId)
          return (
            <button
              key={approval.id} className="outline" aria-haspopup="dialog"
              onClick={() => show({ name: 'review', approval })}
            >
              <span className="cut">{task ? who(task.assistantId) : shortId(approval.taskId)} · {visible(approval.action)}</span>
              查看
            </button>
          )
        })}
      </div>
    </section>
  )
}

export function ReviewProject({ approval }: { approval: ProjectApproval }) {
  const { snapshot, who, busy, write, show } = useApp()
  const { id, taskId, path, action, detail, before, after } = approval
  const task = snapshot.tasks.find((t) => t.id === taskId)
  const request = snapshot.projectApprovals?.find((a) => a.id === id)
  const process = snapshot.codexProcesses.find((p) => p.taskId === taskId && p.endedAt === null)
  if (!request || !task?.project || task.status !== 'running' || request.taskId !== taskId ||
    request.action !== action || request.path !== path || request.detail !== detail ||
    request.before !== before || request.after !== after) {
    return <p className="warning">该操作已失效，请关闭窗口查看最新任务记录。</p>
  }
  function review(approved: boolean) {
    void write({ op: 'review_project', id, approved }, approved ? '已批准本次操作' : '已拒绝本次操作')
  }
  return (
    <>
      <h2 id="project-title">审批项目操作</h2>
      <dl>
        <dt>项目目录</dt>
        <dd><bdi>{visible(path)}</bdi></dd>
        <dt>申请助手</dt>
        <dd>{who(task.assistantId)}{process && ' · ' + agentEngine(process.source)}</dd>
        <dt>任务</dt>
        <dd className="project-prompt">#{shortId(taskId)} · {task.prompt}</dd>
        <dt>本次操作</dt>
        <dd><strong>{visible(action)}</strong></dd>
      </dl>
      <pre className="box copy project-detail" tabIndex={0}>{visible(detail)}</pre>
      {after !== undefined && (
        <>
          {before != null && (
            <>
              <h3>原文件</h3>
              <pre className="box copy project-detail" tabIndex={0}>{visible(before)}</pre>
            </>
          )}
          <h3>{before == null ? '新文件内容' : '写入后'}</h3>
          <pre className="box copy project-detail" tabIndex={0}>{visible(after)}</pre>
        </>
      )}
      <p>请核对代码变更和命令。构建与测试可能执行项目中的脚本，仅批准你信任的操作。</p>
      <footer>
        <button className="outline" onClick={() => show(null)}>稍后处理</button>
        <button className="outline red" disabled={busy} onClick={() => review(false)}>拒绝</button>
        <button className="primary" disabled={busy} onClick={() => review(true)}>仅批准这一次</button>
      </footer>
    </>
  )
}
