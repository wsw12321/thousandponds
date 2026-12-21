import { Clock3, MessageCircleQuestion, ShieldCheck } from 'lucide-react'
import { useState } from 'react'
import {
  agentEngine, codexModes, shortId, type ActiveGrant, type ID, type Project, type ProjectApproval, type ReviewHistory, type Task,
} from './ipc'
import { Select } from './select'
import { useApp, type Modal } from './state'

// Make invisible direction overrides in filenames and source visible before approval.
const escapeChar = (ch: string) => '\\u' + ch.codePointAt(0)!.toString(16).padStart(4, '0')
const visible = (text: string) => text.replace(
  /[\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/gu,
  escapeChar,
)
// A newline in a folder name must never look like another selected root.
const visiblePath = (path: string) => path.replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, escapeChar)
export const projectPaths = ({ paths }: Project) => paths.map((path, i) =>
  (paths.length > 1 ? `@${i + 1}  ` : '') + visiblePath(path)).join('\n')

export function ProjectTrust({ modal }: { modal: Extract<Modal, { name: 'trust' }> }) {
  const { busy, error, show, write } = useApp()
  const { project, select } = modal
  return (
    <>
      <h2 id="project-title">信任项目目录？</h2>
      <p>请核对实际路径。如果其他人也能修改这些目录，请确认你信任他们提供的内容。</p>
      <ul className="box trust-paths" aria-label="待信任的实际目录">
        {project.pendingTrust.map((path) => <li key={path}><bdi dir="ltr">{visiblePath(path)}</bdi></li>)}
      </ul>
      <p>千潭阁会把以上目录保存在本机当前用户的配置中，并自动信任所有子目录。你可以在「全局设置」中撤销信任。</p>
      <p>发送任务仍需单独授权。信任目录不会改变 Codex 沙箱、审批模式或系统权限。</p>
      <footer>
        <button className="outline" onClick={() => show(null)}>取消</button>
        <button
          className="primary" disabled={busy || !!error}
          onClick={(event) => {
            if (!event.isTrusted) return
            void write({ op: 'confirm_project_trust', projectId: project.id }, '已信任项目目录',
              () => select({ ...project, pendingTrust: [] }))
          }}
        >信任目录</button>
      </footer>
    </>
  )
}

export function TrustedProjects() {
  const { snapshot, busy, write } = useApp()
  return (
    <section className="trusted-projects" aria-labelledby="trusted-projects-title">
      <h3 id="trusted-projects-title">已信任的项目目录</h3>
      {snapshot.trustedProjects?.length ? (
        <>
          <small>子目录自动继承信任。撤销后，其他已信任的上级目录仍然有效。已提交的任务不受影响。</small>
          <ul className="trust-paths">
            {snapshot.trustedProjects.map(({ id, path }) => (
              <li key={id} className="row">
                <bdi className="grow" dir="ltr" id={'trust-' + id}>{visiblePath(path)}</bdi>
                <button
                  aria-describedby={'trust-' + id} className="text red" disabled={busy}
                  onClick={() => void write({ op: 'revoke_project_trust', id }, '已撤销目录信任')}
                >撤销信任</button>
              </li>
            ))}
          </ul>
        </>
      ) : <small>尚未信任任何项目目录。</small>}
    </section>
  )
}

// SQLite review events identify their host-generated request by its UUID prefix.
const reviewId = (id: ID) => '#' + id.slice(0, 8)
const expiry = (ms: number) => new Date(ms).toLocaleTimeString('zh-CN', { hour12: false })

// Display the exact allowlisted invocation. IPC accepts only the command's ID.
const commands: Record<string, string> = {
  node_build: 'node --check main.js',
  node_test: 'node --test',
  python_build: 'python3 -I -m compileall -q .',
  python_test: 'python3 -I -m unittest discover',
  npm_build: 'npm --offline --ignore-scripts run build',
  npm_test: 'npm --offline --ignore-scripts test',
  cargo_build: 'cargo build --offline',
  cargo_test: 'cargo test --offline',
}

export function ProjectGrant({ modal }: { modal: Extract<Modal, { name: 'project' }> }) {
  const { snapshot, byId, who, busy, show, write } = useApp()
  const { project, command, then } = modal
  const [confirmed, confirm] = useState(false)
  const [fullAccessConfirmed, confirmFullAccess] = useState(false)
  const [delegated, delegate] = useState(false)
  const [paths, setPaths] = useState('')
  const [allowed, setAllowed] = useState<string[]>([])
  const [duration, setDuration] = useState('10')
  const service = snapshot.services.find((s) => s.id === command.serviceId)
  const assistant = byId.get(command.assistantId)
  const full = command.codexMode === 'full_access'
  const manual = command.codexMode === 'manual'
  const canDelegate = command.codexMode === 'auto_review' && project.paths.length === 1 &&
    command.assistantInteraction && service?.allowDelegation
  if (!service?.configured || !assistant || assistant.deletedAt !== null || assistant.serviceId !== service.id) {
    return <p className="warning">助手或模型服务已变更，请关闭窗口后重新核对。</p>
  }
  // Never normalize a path to a broader scope. The backend checks the actual project and file types.
  const writePaths = paths.split('\n').filter(Boolean)
  const minutes = Number(duration)
  const invalid = !Number.isInteger(minutes) || minutes < 1 || minutes > 60 ? '请填写 1 到 60 分钟的整数。'
    : !writePaths.length && !allowed.length ? '请至少指定一条写入路径或一项离线命令。'
    : writePaths.length > 32 || new Set(writePaths).size !== writePaths.length ? '最多 32 条路径，不能重复。'
    : writePaths.some((path) => path.trim() !== path || visible(path) !== path ||
      (path !== '.' && path.split('/').some((part) => !part || part.startsWith('.') || /[\\:*?]/u.test(part))))
      ? '请检查相对路径。不能含有隐藏项、通配符、首尾空格或末尾斜杠。'
      : ''
  const preapproval = { writePaths, commands: allowed, minutes }
  const blocked = busy || (delegated && (!canDelegate || !!invalid))
  function fillScope(all: boolean) {
    confirm(false)
    setPaths(all ? '.' : '')
    setAllowed(all ? Object.keys(commands) : [])
  }
  return (
    <>
      <h2 id="project-title">授权本次项目任务</h2>
      <dl>
        <dt>项目目录 · {project.paths.length}</dt>
        <dd><bdi dir="ltr">{projectPaths(project)}</bdi></dd>
        <dt>执行助手</dt>
        <dd>{visible(who(assistant.id))} · {command.recursive ? '递归委派' : '普通任务'}</dd>
        <dt>当前来源</dt>
        <dd>{agentEngine(snapshot.codexSource)}（启动时按全局设置选择）</dd>
        <dt>模型服务</dt>
        <dd>{service.model}<br /><bdi>{service.url}</bdi></dd>
        <dt>Codex 审批</dt>
        <dd>{codexModes[command.codexMode]}{!full && ' · 工作区写入沙箱'}</dd>
        <dt>技术询问</dt>
        <dd>{!command.assistantInteraction ? '直接交给我' : command.autonomous
          ? '完全自主模式 · 无法判断时交给我' : '允许助手进行交互，无法判断时交给我'}
          {command.assistantInteraction && '。Codex 原生询问可能涉及授权，始终由我答复。'}
        </dd>
      </dl>
      <p className="copy box project-prompt" tabIndex={0}>{visible(command.prompt)}</p>
      <p>
        {command.recursive ? '仅叶子助手执行，上级拆分并汇总。' : ''}
        本次任务{service.allowDelegation && '及其分派的子任务'}可读取所选目录，并将目录名、文件名和读取的内容发送给上述服务。
        请仅选择可信且不含密钥或其他敏感信息的项目。
      </p>
      {canDelegate && (
        <label>
          写入与离线执行
          <Select
            label="写入与离线执行" value={delegated ? 'delegated' : 'standard'} disabled={busy}
            onChange={(value) => { confirm(false); delegate(value === 'delegated') }}
            options={[
              { value: 'standard', label: '允许项目内写入，离线命令逐项审批' },
              { value: 'delegated', label: '限时预授权上级审阅' },
            ]}
          />
        </label>
      )}
      {!delegated && (manual ? (
        <p>每次写入和离线命令都由你审批。助手不能代批。</p>
      ) : (
        <p className="warning">授权后，助手可直接新建或覆盖上述所有目录中受支持的源文件。取消任务不会回滚写入。离线命令仍需你逐项批准。</p>
      ))}
      {delegated && (
        <div className="box grant-scope" onChange={() => confirm(false)}>
          <p>仅本次任务树中的上级能按授权放行下级操作。根助手自己执行或没有上级审阅时，仍由你逐项批准。</p>
          <div className="row">
            <button className="outline" disabled={busy} onClick={() => fillScope(true)}>填入项目内全部受支持操作</button>
            <button className="text" disabled={busy} onClick={() => fillScope(false)}>清空范围</button>
          </div>
          <label>
            允许写入的路径
            <textarea
              placeholder="每行一个相对路径，如 src 或 main.js" rows={2} spellCheck={false} disabled={busy}
              value={paths} onChange={(e) => setPaths(e.target.value)}
            />
          </label>
          <small>目录包括所有子目录。用 / 分隔，最多 32 行。单独填写 . 允许写入项目内全部受支持的文件。</small>
          {writePaths.includes('.') && <p className="warning">上级可放行整个项目内符合条件的写入，可能覆盖现有代码。</p>}
          <fieldset disabled={busy}>
            <legend>允许的离线命令</legend>
            {Object.entries(commands).map(([id, cmd]) => (
              <label key={id} className="check">
                <input type="checkbox" checked={allowed.includes(id)} onChange={(e) =>
                  setAllowed(e.target.checked ? [...allowed, id] : allowed.filter((other) => id !== other))
                } />
                <code>{cmd}</code>
              </label>
            ))}
          </fieldset>
          <small className="caution">命令在沙箱内的隔离副本中运行，可能执行项目脚本。仅勾选已核对的命令。无法联网、安装依赖或发布。</small>
          <label className="grant-minutes">
            有效分钟数
            <input type="number" min={1} max={60} disabled={busy} value={duration} onChange={(e) => setDuration(e.target.value)} />
            <small>1 至 60 分钟，自提交时起</small>
          </label>
          {invalid && <small className="caution">{invalid}</small>}
        </div>
      )}
      <small>
        {delegated && '仅所列操作可由上级按授权放行。其他操作、到期或撤销后的操作均由你逐项审批。'}
        追问需重新选择项目，停止本机后台后授权失效。
      </small>
      {navigator.userAgent.includes('Windows') && (
        <small className="caution">Windows 上的构建和测试仅支持具备 MXC 的 Windows 11。缺少该沙箱时不会执行命令。</small>
      )}
      {full && (
        <label className="check warning">
          <input type="checkbox" checked={fullAccessConfirmed} disabled={busy} onChange={(e) => confirmFullAccess(e.target.checked)} />
          我明确启用 Full Access，取消本次任务树的 Codex 文件和网络沙箱。千潭阁仍限制项目工具和操作授权，不允许越界、联网、安装或发布。
        </label>
      )}
      <label className="check project-consent">
        <input type="checkbox" checked={confirmed} disabled={blocked} onChange={(e) => confirm(e.target.checked)} />
        我有权共享项目代码，同意本次授权{delegated && '及上述限时预授权'}
      </label>
      <footer>
        <button className="outline" onClick={() => show(null)}>取消</button>
        <button
          className="primary" disabled={blocked || !confirmed || (full && !fullAccessConfirmed)}
          onClick={() => {
            confirm(false)
            confirmFullAccess(false)
            void write({
              ...command, projectId: project.id, projectAuthorized: true, ...(delegated && { preapproval }),
              ...(full && fullAccessConfirmed && { fullAccessConfirmed: true as const }),
            }, '项目任务已提交', then)
          }}
        >
          授权并发送
        </button>
      </footer>
    </>
  )
}

function Scope({ grant }: { grant: ActiveGrant }) {
  return (
    <dl className="box">
      <dt>预授权写入</dt>
      <dd>{grant.writePaths.map((p) => p === '.' ? '项目内全部受支持的文件' : visible(p)).join('\n') || '无'}</dd>
      <dt>离线命令</dt>
      <dd>{grant.commands.map((id) => commands[id]).join('\n') || '无'}</dd>
      <dt>授权到期</dt>
      <dd>{expiry(grant.expiresAt)}</dd>
    </dl>
  )
}

export function GrantDetails({ treeId }: { treeId: ID }) {
  const { snapshot, who, busy, write, show } = useApp()
  const task = snapshot.tasks.find((t) => t.id === treeId)
  const grant = snapshot.preapprovals?.find((g) => g.treeId === treeId)
  if (!task || !grant || grant.expiresAt <= Date.now()) return <p className="warning">预授权已失效。</p>
  return (
    <>
      <h2 id="project-title">本次项目预授权</h2>
      <dl>
        <dt>所属源泉</dt><dd>{visible(who(task.rootId))}</dd>
        <dt>项目目录</dt><dd><bdi dir="ltr">{visiblePath(grant.path)}</bdi></dd>
        <dt>任务</dt><dd className="project-prompt" tabIndex={0}>#{shortId(treeId)} · {visible(task.prompt)}</dd>
      </dl>
      <Scope grant={grant} />
      <p>撤销后，本次任务和下级的后续写入与离线命令恢复逐项审批。已写入的文件不会回滚。如需停止读取项目，请取消任务。</p>
      <footer>
        <button className="outline" onClick={() => show(null)}>关闭窗口</button>
        <button className="outline red" disabled={busy} onClick={() =>
          void write({ op: 'revoke_preapproval', treeId }, '已撤销预授权，恢复逐项审批')
        }>撤销预授权</button>
      </footer>
    </>
  )
}

// Never take focus on arrival. Associate each owner action with the snapshot
// the user opened, even if another request arrives while reading it.
export function ProjectRequests() {
  const { snapshot, who, show } = useApp()
  const pending = snapshot.projectApprovals ?? []
  const grants = snapshot.preapprovals ?? []
  if (!pending.length && !grants.length) return null
  const tasks = new Map(snapshot.tasks.map((t) => [t.id, t]))
  const root = (approval: ProjectApproval) => approval.rootId ?? tasks.get(approval.taskId)?.rootId
  const roots = new Set([...pending.map(root), ...grants.map((grant) => tasks.get(grant.treeId)?.rootId)])
  return (
    <section className="project-requests" aria-label="根助手待办" aria-live="polite">
      <strong>{pending.length ? '根助手待办 · ' + pending.length : '项目预授权'}</strong>
      <div className="grow">
        {Array.from(roots).map((id) => (
          <div className="review-group" key={id ?? 'unknown'}>
            <span className="cut" title={id && who(id)}>{id ? visible(who(id)) : '核对中'}</span>
            {pending.filter((item) => root(item) === id).map((approval) => {
              const task = tasks.get(approval.taskId)
              const action = visible(approval.action)
              return (
                <button
                  key={approval.id} className="outline" aria-haspopup="dialog"
                  onClick={() => show({ name: 'review', approval })}
                >
                  {approval.kind === 'question' ? <MessageCircleQuestion size={15} /> : <ShieldCheck size={15} />}
                  <span className="cut" title={action}>{task ? visible(who(task.assistantId)) : shortId(approval.taskId)} · {action}</span>
                  查看
                </button>
              )
            })}
            {grants.filter((grant) => tasks.get(grant.treeId)?.rootId === id).map(({ treeId, expiresAt }) => (
              <button key={treeId} className="outline" aria-haspopup="dialog"
                onClick={() => show({ name: 'preapproval', treeId })}
              >
                <Clock3 size={14} /> 预授权 #{shortId(treeId)} · {expiry(expiresAt)} 到期
              </button>
            ))}
          </div>
        ))}
      </div>
    </section>
  )
}

function ReviewChain({ item }: { item: ProjectApproval | ReviewHistory }) {
  const { who } = useApp()
  return (
    <div className="review-chain">
      {!!item.reviews?.length && (
        <ol aria-label="逐级审阅">
          {item.reviews.map((step, i) => (
            <li key={i}>
              <strong>{step.source === 'assistant' ? '助手建议' : '系统策略'}</strong>
              {step.assistantId && <small>{visible(who(step.assistantId))}</small>}
              <p>{visible(step.advice)}</p>
            </li>
          ))}
        </ol>
      )}
      {item.policy && <p><strong>授权规则</strong> {visible(item.policy)}</p>}
      {item.risk && <p className="review-risk"><strong>风险</strong> {visible(item.risk)}</p>}
    </div>
  )
}

const questionLabel = (action: string) => action === 'Codex 询问' ? 'Codex 询问' : '技术询问'
const answerLabel = (action: string) => action === 'Codex 询问' ? '答复 Codex 询问' : '答复技术询问'

export function ReviewRecords({ taskId, summary = false }: { taskId: ID; summary?: boolean }) {
  const { snapshot, who } = useApp()
  const items = snapshot.reviewHistory?.filter((item) => item.taskId === taskId)
  if (!items?.length) return null
  return (
    <section className="review-records">
      <h3>近期审阅</h3>
      {items.map((item) => summary ? (
        <p key={item.id}>{reviewId(item.id)} · {item.kind === 'question' ? questionLabel(item.action) : '项目授权'} · {visible(item.outcome)}</p>
      ) : (
        <details key={item.id} className="box">
          <summary>{visible(item.action)} · {visible(item.outcome)}</summary>
          {item.rootId && <small>源泉 · {visible(who(item.rootId))} · {reviewId(item.id)}</small>}
          <ReviewChain item={item} />
        </details>
      ))}
    </section>
  )
}

// Do not let a partial poll attach a request to another submission or session.
function currentReview(approval: ProjectApproval, task: Task, tasks: Task[]) {
  if (approval.kind === undefined) return task.project
  if (approval.rootId !== task.rootId || approval.sessionId !== task.sessionId ||
    !approval.expiresAt || approval.expiresAt <= Date.now()) return false
  let head = task
  const seen = new Set<ID>()
  while (head.parentId) {
    if (seen.has(head.id)) return false
    seen.add(head.id)
    const parent = tasks.find((t) => t.id === head.parentId)
    if (!parent || parent.rootId !== task.rootId) return false
    head = parent
  }
  return head.id === approval.treeId
}

const acceptsQuestions = (task: Task) => !task.autonomous || (!!task.codexMode && task.codexMode !== 'legacy')

export function TaskQuestion({ task }: { task: Task }) {
  const { snapshot, show } = useApp()
  if (task.status !== 'running' || !acceptsQuestions(task)) return null
  const approval = snapshot.projectApprovals?.find((a) =>
    a.kind === 'question' && a.taskId === task.id && currentReview(a, task, snapshot.tasks))
  if (!approval) return null
  return (
    <button className="text" aria-haspopup="dialog" onClick={() => show({ name: 'review', approval })}>
      等待{answerLabel(approval.action)} · 查看问题
    </button>
  )
}

export function ReviewProject({ approval }: { approval: ProjectApproval }) {
  const { snapshot, who, busy, write, show } = useApp()
  const [answer, setAnswer] = useState('')
  const { id, taskId, path, action, detail, before, after, expiresAt, treeId, sessionId } = approval
  const question = approval.kind === 'question'
  const nativeQuestion = question && action === 'Codex 询问'
  const task = snapshot.tasks.find((t) => t.id === taskId)
  const request = snapshot.projectApprovals?.find((a) => a.id === id)
  const process = snapshot.codexProcesses.find((p) => p.taskId === taskId && p.endedAt === null)
  const grant = snapshot.preapprovals?.find((g) => g.treeId === treeId)
  const service = snapshot.services.find((s) => s.id === task?.serviceId)
  if (!request || !task || task.status !== 'running' || (question ? !acceptsQuestions(task) : !task.project) ||
    !currentReview(approval, task, snapshot.tasks) || JSON.stringify(request) !== JSON.stringify(approval)) {
    return <p className="warning">该操作已失效，请关闭窗口查看最新任务记录。</p>
  }
  function review(approved: boolean) {
    if (question) {
      void write({ op: 'answer_question', id, answer: approved ? answer.trim() : '' },
        approved ? `已${answerLabel(action)}` : '已拒绝回答')
    } else {
      void write({ op: 'review_project', id, approved }, approved ? '已批准本次操作' : '已拒绝本次操作')
    }
  }
  return (
    <>
      <h2 id="project-title">
        {question ? <MessageCircleQuestion size={20} /> : <ShieldCheck size={20} />}
        {question ? answerLabel(action) : '审批项目操作'}
      </h2>
      <dl>
        <dt>汇总源泉</dt>
        <dd>{visible(who(task.rootId))}</dd>
        {path && <><dt>项目目录</dt><dd><bdi dir="ltr">{visiblePath(path)}</bdi></dd></>}
        <dt>申请助手</dt>
        <dd>{visible(who(task.assistantId))}{process && ' · ' + agentEngine(process.source)}</dd>
        <dt>任务</dt>
        <dd className="project-prompt" tabIndex={0}>#{shortId(taskId)} · {visible(task.prompt)}</dd>
        {sessionId && <><dt>会话</dt><dd>#{shortId(sessionId)}</dd></>}
        {expiresAt !== undefined && <><dt>答复期限</dt><dd>{expiry(expiresAt)} · 申请 {reviewId(id)}</dd></>}
        {!question && <><dt>本次操作</dt><dd><strong>{visible(action)}</strong></dd></>}
      </dl>
      <pre className="box copy project-detail" tabIndex={0}>{visible(detail)}</pre>
      {!question && after !== undefined && (
        <>
          {before != null && (
            <>
              <h3>原文件</h3>
              <pre className="box copy project-detail original" tabIndex={0}>{visible(before)}</pre>
            </>
          )}
          <h3>{before == null ? '新文件内容' : '写入后'}</h3>
          <pre className="box copy project-detail proposed" tabIndex={0}>{visible(after)}</pre>
        </>
      )}
      <ReviewChain item={approval} />
      {grant ? <Scope grant={grant} /> : !question && <small>当前无有效预授权，批准只对本次操作生效。</small>}
      {question ? (
        <>
          {nativeQuestion && (
            <p className="caution" id="codex-answer-note">
              请先核对问题和选项。Codex 可能将你的答复视为对相关操作的授权。答复不会扩大千潭阁的操作权限。
            </p>
          )}
          <label>
            我的答复
            <textarea rows={3} maxLength={2000} value={answer} onChange={(e) => setAnswer(e.target.value)}
              aria-describedby={nativeQuestion ? 'codex-answer-note' : undefined}
              disabled={busy} placeholder={nativeQuestion ? '请本人答复，不填写凭据或私人信息' : '只提供技术指导，不填写凭据或私人信息'} />
          </label>
          <p>答复将发给当前模型{service && <bdi> {visible(service.model)}（{visible(service.url)}）</bdi>}
            {nativeQuestion ? '。' : '，仅作技术指导，不会授予任何操作权限。'}</p>
        </>
      ) : (
        <p className="warning">请核对代码变更和命令。构建与测试可能执行项目中的脚本，仅批准你信任的操作。</p>
      )}
      <footer>
        <button className="outline" onClick={() => show(null)}>稍后处理</button>
        <button className="outline red" disabled={busy} onClick={() => review(false)}>{question ? '拒绝回答' : '拒绝'}</button>
        <button className="primary" disabled={busy || (question && !answer.trim())} onClick={() => review(true)}>
          {question ? '发送答复' : '仅批准这一次'}
        </button>
      </footer>
    </>
  )
}
