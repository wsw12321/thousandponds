import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { Check, GitBranch, Plus, RotateCcw, Trash2 } from 'lucide-react'
import {
  type Task,
  type ID,
  type Snapshot,
  codexNames,
  describe,
  phases,
  states,
  memoryStates,
  dateTime,
  shortId,
  tools,
  protocols,
  unfinished,
} from './ipc'
import { Select } from './select'
import { browser } from './transport'
import { useApp, type View } from './state'
import { CodexProcesses, matchesProcess, ProcessBadge, ProcessFacts, retention, TaskExecution, taskScope } from './processes'
import { ReviewRecords, TaskQuestion } from './project'
import { Empty, Jump, PageTitle, SearchBox, Status } from './shared'

function OwnerSelect({ owner, change }: { owner: string; change: (value: string) => void }) {
  const { snapshot } = useApp()
  return (
    <Select
      label="按助手筛选" searchLabel="筛选助手" value={owner} onChange={change}
      options={[
        { value: '', label: '全部助手' },
        ...snapshot.assistants.map((a) => ({ value: a.id, label: describe(a) })),
      ]}
    />
  )
}

function ResetFilters({ active, reset }: { active: boolean; reset: () => void }) {
  return (
    <button className="text reset-filters" disabled={!active} onClick={reset}>
      <RotateCcw size={14} />重置筛选
    </button>
  )
}

export function MemoryPage({ view }: { view: Extract<View, { name: 'memories' }> }) {
  const { snapshot, active, go, show, who, write, busy } = useApp()
  const [query, search] = useState('')
  const [owner, select] = useState(view.owner ?? '')
  const [state, filter] = useState(view.pending ? 'pending' : '')
  const rows = snapshot.memories
    .filter(
      (m) =>
        (!owner || m.assistantId === owner) &&
        m.body.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()),
    )
    .reverse()
  const visible = rows.filter((m) => !state || m.state === state)
  return (
    <div className="page memories">
      <PageTitle title="记忆库" subtitle="助手只能使用自己的保留项。弃用后可随时恢复。">
        <button
          className="primary"
          disabled={!active.length}
          onClick={() => show({ name: 'record', owner: active.find((a) => a.id === owner)?.id })}
        >
          <Plus size={16} />
          新增记忆
        </button>
      </PageTitle>
      <div className="filters">
        <OwnerSelect owner={owner} change={select} />
        <ResetFilters active={!!(owner || state || query)} reset={() => { select(''); filter(''); search('') }} />
        <SearchBox placeholder="搜索记忆内容" value={query} change={search} />
      </div>
      <div className="tabs" role="group" aria-label="记忆状态">
        {Object.entries({ '': '全部', ...memoryStates }).map(([key, label]) => (
          <button key={key} aria-pressed={state === key} onClick={() => filter(key)}>
            {label}
            <small>{key ? rows.filter((m) => m.state === key).length : rows.length}</small>
          </button>
        ))}
      </div>
      <div className="memory-list" role="region" aria-label="记忆条目" tabIndex={0}>
        {visible.length === 0 ? (
          <Empty
            text={
              snapshot.memories.length ? '没有符合条件的记忆。' : active.length
                ? '还没有记忆。可以新增一条偏好，或在此确认助手的建议。'
                : '先创建一位助手，再记录它需要记住的事。'
            }
          >
            {!active.length && !snapshot.memories.length && (
              <Jump onClick={() => show({ name: 'create', parent: null })}>新建源泉</Jump>
            )}
          </Empty>
        ) : (
          visible.map((m) => {
            const archived = !active.some((a) => a.id === m.assistantId)
            return (
              <article key={m.id}>
                <div className="row">
                  <span className={'badge ' + m.state}>{memoryStates[m.state]}</span>
                  <strong className="cut" title={who(m.assistantId)}>{who(m.assistantId)}</strong>
                  <small className="push">{dateTime(m.createdAt)}</small>
                </div>
                <p className="copy">{m.body}</p>
                <div className="row actions">
                  {m.taskId ? (
                    <Jump onClick={() => go({ name: 'tasks', id: m.taskId! })}>
                      来源任务 · {shortId(m.taskId)}
                    </Jump>
                  ) : (
                    <small>我录入的记忆</small>
                  )}
                  <div className="push" />
                  {!archived && m.state !== 'retained' && (
                    <button
                      className="text"
                      disabled={busy}
                      onClick={() =>
                        show({
                          name: 'confirm',
                          title: '保留这条记忆',
                          detail: `${who(m.assistantId)} 将可在后续模型请求中使用这条记忆。\n\n${m.body}`,
                          command: { op: 'review_memory', id: m.id, state: 'retained' },
                          label: '确认保留',
                        })
                      }
                    >
                      <Check size={15} />
                      {m.state === 'pending' ? '保留' : '重新保留'}
                    </button>
                  )}
                  {!archived && m.state !== 'retired' && (
                    <button
                      className="text"
                      disabled={busy}
                      onClick={() =>
                        void write({ op: 'review_memory', id: m.id, state: 'retired' }, '已弃用，可重新保留')
                      }
                    >
                      弃用
                    </button>
                  )}
                  <button
                    className="icon red"
                    aria-label="删除记忆"
                    disabled={busy}
                    onClick={() =>
                      show({
                        name: 'confirm',
                        title: '删除记忆',
                        danger: true,
                        detail:
                          '将从记忆库移除该条内容，已有对话、已发请求及备份中的副本不受影响。此操作无法撤销。',
                        command: { op: 'delete_memory', id: m.id },
                        label: '确认删除',
                      })
                    }
                  >
                    <Trash2 size={15} />
                  </button>
                </div>
              </article>
            )
          })
        )}
      </div>
    </div>
  )
}

function TaskBranch({ task, selected, change }: { task: Task; selected: ID; change: (id: ID) => void }) {
  const { snapshot, who } = useApp()
  const children = snapshot.tasks.filter((t) => t.parentId === task.id)
  return (
    <li>
      <button aria-pressed={task.id === selected} onClick={() => change(task.id)}>
        <GitBranch size={14} />
        <span className="grow">
          <span className="cut">{who(task.assistantId)} · {task.prompt}</span>
          <TaskExecution task={task} compact />
        </span>
        <Status task={task} />
      </button>
      {children.length > 0 && (
        <ul>
          {children.map((t) => (
            <TaskBranch key={t.id} task={t} selected={selected} change={change} />
          ))}
        </ul>
      )}
    </li>
  )
}

// The process view uses only known event types and timing, never arbitrary
// detail strings, model output or command data.
const eventNames: Record<string, string> = {
  ...states, model: '请求模型服务', cli: '调用本机工具', cli_end: '本机工具结束',
  resumed: '恢复任务', project: '项目操作', review: '审阅记录', tool: '调用工具',
}

function TaskEvents({ events, summary = false }: { events: Snapshot['events']; summary?: boolean }) {
  const rows = summary ? events.filter((e) => Object.hasOwn(eventNames, e.kind)) : events
  if (!rows.length) return <p>暂无事件</p>
  return (
    <ol>
      {rows.map((e) => (
        <li key={e.seq}>
          <small>
            #{e.seq} · {dateTime(e.createdAt)} · {summary || e.kind === 'project' || e.kind === 'review' ? eventNames[e.kind] : e.kind}
          </small>
          {!summary && <p>{e.detail}</p>}
        </li>
      ))}
    </ol>
  )
}

export function ProcessPage({ view }: { view: Extract<View, { name: 'process' }> }) {
  const { snapshot, who, go, show } = useApp()
  const p = snapshot.codexProcesses.find((row) => matchesProcess(row, view))
  const task = snapshot.tasks.find((t) => t.id === view.taskId)
  return (
    <div className="page process-page">
      <PageTitle title={'Codex 进程 #' + view.id} subtitle={retention}>
        <Jump onClick={() => show({ name: 'processes' })}>全部进程</Jump>
      </PageTitle>
      {!p ? (
        <Empty text="进程记录已过期">
          {task && <Jump onClick={() => go({ name: 'tasks', id: task.id })}>查看任务</Jump>}
        </Empty>
      ) : (
        <div className="panel task-info">
          <div className="row run-header">
            <ProcessBadge p={p} />
            <strong>{codexNames[p.source]}</strong>
            {task && <span>{who(task.assistantId)}</span>}
            {p.endedAt !== null && <small className="push">本次记录已结束</small>}
          </div>
          <ProcessFacts p={p} task={task} showTask />
          {task && (
            <>
              <h2>关联任务记录</h2>
              <p>以下记录涵盖整个任务，包括恢复和重试。</p>
              <h3>执行范围</h3>
              <p>{taskScope(task)}</p>
              <ReviewRecords taskId={task.id} summary />
              <h3>执行记录</h3>
              <TaskEvents events={snapshot.events.filter((e) => e.taskId === task.id)} summary />
            </>
          )}
        </div>
      )}
    </div>
  )
}

function TaskDetails({ t, change }: { t: Task; change: (id: ID) => void }) {
  const { snapshot, who, go, show, busy } = useApp()
  const service = snapshot.services.find((s) => s.id === t.serviceId)
  const events = snapshot.events.filter((e) => e.taskId === t.id)
  let root = t
  const byId = new Map(snapshot.tasks.map((task) => [task.id, task]))
  while (root.parentId && byId.has(root.parentId)) root = byId.get(root.parentId)!
  const related = snapshot.tasks.some((task) => task.parentId === root.id)
  return (
    <div className="task-info" tabIndex={0} role="region" aria-label="任务详情">
      <div className="row task-actions">
        <Status task={t} />
        <strong>{service ? protocols[service.protocol] : tools[t.backend]}</strong>
        <div className="push" />
        {t.status === 'interrupted' && t.backend === 'responses' && (
          <button
            className="text"
            disabled={busy}
            onClick={() =>
              show({
                name: 'confirm',
                title: '重试中断的任务',
                detail: t.project
                  ? '请先核对已写入的文件和运行记录。重试可能重复执行并产生费用。停止本机后台后授权失效，需要重新选择项目并发送任务。'
                  : '外部请求可能已经完成，重试可能产生重复费用。已保存的工具结果会继续使用。',
                label: '确认重试',
                command: { op: 'retry', taskId: t.id },
              })
            }
          >
            <RotateCcw size={14} />
            重试
          </button>
        )}
        {unfinished(t) && (
          <button
            className="text red"
            disabled={busy}
            onClick={() =>
              show({
                name: 'confirm',
                title: '取消任务',
                danger: true,
                detail: '这会同时取消尚未结束的下级任务。已经发出的请求仍可能计费。',
                label: '确认取消',
                command: { op: 'cancel', taskId: t.id },
              })
            }
          >
            取消任务
          </button>
        )}
        {t.sessionId && (
          <Jump onClick={() => go({ name: 'assistant', id: t.assistantId, session: t.sessionId })}>
            打开会话
          </Jump>
        )}
      </div>
      <TaskExecution task={t} />
      <TaskQuestion task={t} />
      <h3>任务文本</h3>
      <p className="copy">{t.prompt}</p>
      <h3>执行结果</h3>
      <p className="copy">{t.result || (unfinished(t) && snapshot.live?.[t.id]) || states[t.status]}</p>
      {t.status === 'interrupted' && t.backend !== 'responses' && (
        <p className="warning">单次授权已失效。请取消旧任务后重新授权。</p>
      )}
      <h3>执行信息</h3>
      <dl>
        <dt>执行助手</dt>
        <dd>{who(t.assistantId)}</dd>
        <dt>发起者</dt>
        <dd>{t.initiatorId && '助手 · '}{who(t.initiatorId)}</dd>
        {t.backend === 'responses' && (
          <><dt>技术询问</dt><dd>{t.assistantInteraction === false && t.codexMode !== 'legacy'
            ? '直接交给我' : t.autonomous ? '完全自主模式' : '必要时由源泉向我提问'}</dd></>
        )}
        {t.backend === 'responses' && (
          <>
            <dt>执行范围</dt>
            <dd>{t.project === undefined ? '暂无项目授权记录' : t.project
              ? '项目任务 · 仅本次任务树 · ' + (events.some((e) => e.kind === 'project')
                ? '本级操作见执行记录' : '本级暂无项目操作记录')
              : browser
                ? '本次未授权项目。新任务需先在执行端预选目录，再点「选择项目」并确认授权。'
                : '本次未授权项目。若需访问本机目录，请为新任务点「选择项目」，选择一个或多个文件夹并确认授权。旧任务不会重跑。'}</dd>
          </>
        )}
        {t.phase && t.phase !== 'standard' && (
          <>
            <dt>递归委派</dt>
            <dd>{phases[t.phase]}</dd>
          </>
        )}
        <dt>任务编号</dt>
        <dd>{t.id}</dd>
        {t.parentId && (
          <>
            <dt>父级任务</dt>
            <dd>
              <button className="text" onClick={() => change(t.parentId!)}>
                {t.parentId}
              </button>
            </dd>
          </>
        )}
        {t.serviceId && (
          <>
            <dt>服务版本</dt>
            <dd>{shortId(t.serviceId)} · {service ? <bdi>{service.model}</bdi> : '原绑定已不可用'}</dd>
          </>
        )}
        <dt>提交时间</dt>
        <dd>{dateTime(t.createdAt)}</dd>
      </dl>
      <CodexProcesses taskId={t.id} />
      {related && (
        <>
          <h3>协作关系</h3>
          <ul className="task-tree">
            <TaskBranch task={root} selected={t.id} change={change} />
          </ul>
        </>
      )}
      <ReviewRecords taskId={t.id} />
      <h3>执行记录</h3>
      <TaskEvents events={events} />
    </div>
  )
}

export function TaskPage({ view }: { view: Extract<View, { name: 'tasks' }> }) {
  const { snapshot, who, active, show, go } = useApp()
  const [query, search] = useState('')
  const [owner, select] = useState(view.owner ?? '')
  const [status, filter] = useState('')
  const [selected, choose] = useState(view.id)
  // Reopening the same process can reuse this page after a different task was selected.
  useEffect(() => {
    if (!view.id) return
    select('')
    filter('')
    search('')
    choose(view.id)
  }, [view])
  const services = new Map(snapshot.services.map((s) => [s.id, protocols[s.protocol]]))
  const tasks = snapshot.tasks
    .filter(
      (t) =>
        (!owner || t.assistantId === owner) &&
        (!status || t.status === status) &&
        t.prompt.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()),
    )
    .reverse()
  const current = tasks.find((t) => t.id === selected) ?? tasks[0]
  const currentRow = useRef<HTMLButtonElement>(null)
  useLayoutEffect(() => {
    // Reveal an entry opened through its process, conversation or related task without taking focus.
    currentRow.current?.scrollIntoView({ block: 'nearest' })
  }, [current?.id, view])
  function reveal(id: ID) {
    choose(id)
    if (!tasks.some((t) => t.id === id)) {
      select('')
      search('')
      filter('')
    }
  }
  return (
    <div className="page tasks">
      <PageTitle title="任务记录" subtitle="选择任务，查看上下级协作、调用结果和处理进度。">
        <small role="status">显示 {tasks.length} / {snapshot.tasks.length} 项</small>
      </PageTitle>
      <div className="filters">
        <OwnerSelect owner={owner} change={select} />
        <Select
          label="按状态筛选" value={status} onChange={filter}
          options={[
            { value: '', label: '全部状态' },
            ...Object.entries(states).map(([value, label]) => ({ value, label })),
          ]}
        />
        <ResetFilters active={!!(owner || status || query)} reset={() => { select(''); filter(''); search('') }} />
        <SearchBox value={query} change={search} placeholder="搜索任务文本" />
      </div>
      {current ? (
        <div className="split">
          <div className="task-list" role="group" aria-label="任务列表">
            {tasks.map((t) => (
              <button
                key={t.id} ref={current.id === t.id ? currentRow : null}
                aria-pressed={current.id === t.id} onClick={() => choose(t.id)}
              >
                <div className="row">
                  <Status task={t} />
                  <small className="cut">{who(t.assistantId)}</small>
                </div>
                <strong className="cut" title={t.prompt}>{t.prompt}</strong>
                <small>
                  {(t.serviceId && services.get(t.serviceId)) || tools[t.backend]} · {dateTime(t.createdAt)}
                </small>
                <TaskExecution task={t} compact />
              </button>
            ))}
          </div>
          <TaskDetails key={current.id} t={current} change={reveal} />
        </div>
      ) : (
        <Empty text={snapshot.tasks.length ? '没有符合条件的任务。' : '还没有任务。打开一位助手，提交第一项任务。'}>
          {!snapshot.tasks.length && (active.length
            ? <Jump onClick={() => go({ name: 'home' })}>选择助手</Jump>
            : <Jump onClick={() => show({ name: 'create', parent: null })}>新建源泉</Jump>
          )}
        </Empty>
      )}
    </div>
  )
}
