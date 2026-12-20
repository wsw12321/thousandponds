import { Activity, ChevronRight } from 'lucide-react'
import { codexModes, codexNames, shortId, states, tools, type CodexProcess, type ID, type Snapshot, type Task } from './ipc'
import { Empty, Jump } from './shared'
import { useApp, type View } from './state'

const status = { ...states, starting: '启动中', waiting: '已分派' }
const clock = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'short', timeStyle: 'medium' })
const preciseTime = (ms: number) => clock.format(ms) + '.' + String(ms % 1000).padStart(3, '0')
export const retention = '保留运行中的进程和最近 64 条结束记录，停止本机后台后清空。'

// The log starts before spawn. Keep unconfirmed attempts in the global and task lists only.
function started(p: CodexProcess) {
  return p.pid !== null || p.status === 'running' || p.exitCode !== null
}

export function assistantProcesses(snapshot: Snapshot) {
  const rows = new Map<ID, CodexProcess[]>()
  if (!snapshot.codexProcesses.length) return rows
  const tasks = new Map(snapshot.tasks.map((t) => [t.id, t]))
  // The runtime already orders active first, then most recently finished.
  for (const p of snapshot.codexProcesses) {
    const task = tasks.get(p.taskId)
    if (!task || !started(p) || task.phase === 'planning' || task.phase === 'summarizing' ||
      (task.backend !== 'responses' && task.backend !== 'codex')) continue
    const group = rows.get(task.assistantId)
    if (group) group.push(p)
    else rows.set(task.assistantId, [p])
  }
  return rows
}

// Record IDs are unique within one desktop process. Guard a reloaded view
// against a new runtime starting its counter over, even on a retry of this task.
export function matchesProcess(p: CodexProcess, view: View) {
  return view.name === 'process' && view.id === p.id && view.taskId === p.taskId && view.startedAt === p.startedAt
}

export function ProcessBadge({ p }: { p: CodexProcess }) {
  return <span className={'badge ' + p.status}>{status[p.status]}</span>
}

export function ProcessLink({ p }: { p: CodexProcess }) {
  const { view, go } = useApp()
  const selected = matchesProcess(p, view)
  const label = `Codex 进程 #${p.id} · ${codexNames[p.source]} · ${status[p.status]}`
  return (
    <li>
      <button
        className={'tree-row process-link' + (selected ? ' selected' : '')}
        aria-current={selected ? 'page' : undefined}
        aria-label={label}
        title={label + (p.pid === null ? '' : ' · PID ' + p.pid) + '\n' + retention}
        onClick={() => go({ name: 'process', id: p.id, taskId: p.taskId, startedAt: p.startedAt })}
      >
        <Activity size={15} />
        <span className="grow">
          <span className="cut">Codex 进程 #{p.id}</span>
          <small>{p.source === 'bundled' ? '内置' : '本机'} <ProcessBadge p={p} /></small>
        </span>
      </button>
    </li>
  )
}

// The source selector describes future launches. Only an attempt for this task
// can identify its source. Finished attempts expire on exit or after 64 entries.
function runner(task: Task, processes: CodexProcess[]) {
  if (task.phase === 'planning' || task.phase === 'summarizing') return '后台协调，不启动 Codex'
  if (task.backend !== 'responses' && task.backend !== 'codex') return tools[task.backend]
  // Active first, then most recently finished. A resumed task can change source.
  const run = processes.find((p) => p.taskId === task.id)
  if (!run) return task.status === 'queued' ? '等待启动 Codex' : '暂无 Codex 进程记录'
  const source = (run.endedAt === null ? '' : '最近记录 · ') + codexNames[run.source]
  if (run.status === 'starting') return source + ' 启动中'
  const outcome = run.status === 'succeeded' ? '已回复' : status[run.status]
  const evidence = run.pid !== null ? 'PID ' + run.pid : started(run) ? '已启动' : '未确认启动'
  return source + ' ' + outcome + ' · ' + evidence
}

export function taskScope(task: Task, compact = true) {
  return task.backend !== 'responses' ? '单次文本'
    : task.project === undefined ? '暂无项目授权记录'
    : task.project ? '提交时已授权项目'
    : !compact && task.status === 'succeeded' ? '未授权项目，未读取本地文件' : '未授权项目'
}

function codexPolicy(task: Task) {
  if (task.backend !== 'responses' || !task.codexMode) return null
  if (task.codexMode === 'legacy') return '沿用旧版授权'
  return `${codexModes[task.codexMode]} · ${task.assistantInteraction ? '允许助手进行交互' : '交互直接交给我'}`
}

export function TaskExecution({ task, compact = false }: { task: Task; compact?: boolean }) {
  const { snapshot } = useApp()
  const execution = runner(task, snapshot.codexProcesses)
  const policy = !compact && codexPolicy(task)
  return <small className="task-execution">{execution} · {taskScope(task, compact)}{policy && ' · ' + policy}</small>
}

export function ProcessFacts({ p, task, showTask }: { p: CodexProcess; task?: Task; showTask: boolean }) {
  const { go } = useApp()
  return (
    <dl>
      <dt>进程号 PID</dt>
      <dd>{p.pid ?? '未取得'}</dd>
      {task && codexPolicy(task) && <><dt>提交设置</dt><dd>{codexPolicy(task)}</dd></>}
      <dt>开始时间</dt>
      <dd>{preciseTime(p.startedAt)}</dd>
      <dt>结束时间</dt>
      <dd>{p.endedAt === null ? '尚未结束' : preciseTime(p.endedAt)}</dd>
      {p.exitCode !== null && <><dt>退出码</dt><dd>{p.exitCode}</dd></>}
      {p.reason && <><dt>结束原因</dt><dd>{p.reason}</dd></>}
      {showTask && (
        <>
          <dt>关联任务</dt>
          <dd>
            {shortId(p.taskId)}{' '}
            {task && <Jump onClick={() => go({ name: 'tasks', id: task.id })}>查看任务</Jump>}
          </dd>
        </>
      )}
    </dl>
  )
}

export function CodexProcesses({ taskId }: { taskId?: ID }) {
  const { snapshot, who, go } = useApp()
  const rows = snapshot.codexProcesses.filter((p) => !taskId || p.taskId === taskId)
  if (taskId && !rows.length) return null
  const tasks = new Map(snapshot.tasks.map((t) => [t.id, t]))
  // Keep active runs in sight, preserving newest-first order within each group.
  rows.sort((a, b) => Number(a.endedAt !== null) - Number(b.endedAt !== null))
  return (
    <>
      {taskId ? <h3>Codex 进程 · {rows.length}</h3> : (
        <>
          <h2 id="processes-title">Codex 进程</h2>
          <p>仅显示助手的 Codex 进程。{retention}</p>
        </>
      )}
      {!rows.length ? (
        <Empty text="暂无进程。发送助手任务后，可在这里查看进度。">
          <Jump onClick={() => go({ name: 'tasks' })}>查看任务记录</Jump>
        </Empty>
      ) : (
        <div className="process-list">
          {rows.map((p) => {
            const task = tasks.get(p.taskId)
            return (
              <details key={p.id}>
                <summary>
                  <ChevronRight size={15} />
                  <ProcessBadge p={p} />
                  <span className="grow">
                    <strong className="cut">
                      {codexNames[p.source]}{task && (task.backend === 'codex' ? ' · 单次文本' : ' · 模型服务')}
                    </strong>
                    <small className="cut">
                      {!taskId && task && who(task.assistantId) + ' · '}{clock.format(p.startedAt)}
                    </small>
                  </span>
                  <small>#{p.id}</small>
                </summary>
                <ProcessFacts p={p} task={task} showTask={!taskId} />
              </details>
            )
          })}
        </div>
      )}
    </>
  )
}
