import { ArrowDown, ChevronRight, GitBranch, Square } from 'lucide-react'
import { useLayoutEffect, useMemo, useRef, useState } from 'react'
import { dateTime, phases, unfinished, type Assistant, type ID, type Snapshot, type Task } from './ipc'
import { Jump, Status } from './shared'
import { useApp } from './state'
import { TaskExecution } from './processes'
import { TaskQuestion } from './project'

function indexProgress(snapshot: Snapshot) {
  const tools = new Map<ID, Snapshot['events']>()
  const projects = new Map<ID, Snapshot['events']>()
  const reviews = new Map<ID, Snapshot['events']>()
  const children = new Map<ID, Task[]>()
  for (const event of snapshot.events) {
    if (!['tool', 'project', 'review'].includes(event.kind)) continue
    const index = event.kind === 'review' ? reviews : event.kind === 'project' ? projects : tools
    const group = index.get(event.taskId)
    if (group) group.push(event)
    else index.set(event.taskId, [event])
  }
  for (const task of snapshot.tasks) {
    if (!task.parentId) continue
    const group = children.get(task.parentId)
    if (group) group.push(task)
    else children.set(task.parentId, [task])
  }
  return { tools, projects, children, reviews }
}

export function Conversation({ assistant, tasks }: { assistant: Assistant; tasks: Task[] }) {
  const { snapshot, who, go, write, busy } = useApp()
  const history = useRef<HTMLDivElement>(null)
  const following = useRef(true)
  const [showLatest, setShowLatest] = useState(false)
  const { tools, projects, children, reviews } = useMemo(() => indexProgress(snapshot), [snapshot])
  const lastId = tasks.at(-1)?.id

  function open(task: Task) {
    if (task.sessionId) {
      go({ name: 'assistant', id: task.assistantId, session: task.sessionId })
    } else {
      go({ name: 'tasks', id: task.id })
    }
  }

  // Follow live text only while the reader is at the bottom of the conversation.
  useLayoutEffect(() => { following.current = true }, [lastId])
  useLayoutEffect(() => {
    const list = history.current
    if (list && following.current) list.scrollTop = list.scrollHeight
  }, [snapshot, lastId])

  return (
    <div className="conversation">
      <div
        className="history"
        tabIndex={0}
        role="region"
        ref={history}
        aria-label="对话记录"
        onScroll={(e) => {
          const list = e.currentTarget
          following.current = list.scrollHeight - list.scrollTop - list.clientHeight < 40
          setShowLatest(!following.current)
        }}
      >
        {tasks.map((task) => {
          const calls = tools.get(task.id)
          const activity = projects.get(task.id)
          const audit = reviews.get(task.id)
          const live = unfinished(task) && snapshot.live?.[task.id]
          const output = task.result || live
          const parent = task.parentId && snapshot.tasks.find((t) => t.id === task.parentId)
          return (
            <article key={task.id}>
              {task.initiatorId ? (
                <div className="assignment">
                  <div className="row">
                    <GitBranch size={14} />
                    <span className="cut grow" title={who(task.initiatorId)}>
                      来自助手 · {who(task.initiatorId)}
                    </span>
                    {parent && <Jump onClick={() => open(parent)}>查看上级会话</Jump>}
                  </div>
                  <p className="copy">{task.prompt}</p>
                </div>
              ) : (
                <>
                  <small className="sender">我</small>
                  <div className="bubble">{task.prompt}</div>
                </>
              )}
              <div className="answer">
                <div className="row">
                  <strong className="cut" title={who(assistant.id)}>助手 · {assistant.name}</strong>
                  <small>{dateTime(task.createdAt)}</small>
                  {task.phase && task.phase !== 'standard' && <small>{phases[task.phase]}</small>}
                  <Status task={task} />
                  {unfinished(task) && (
                    <button
                      className="text red push"
                      disabled={busy}
                      title="同时取消尚未结束的下级任务，已发出的请求仍可能计费"
                      onClick={() => void write({ op: 'cancel', taskId: task.id }, '任务已取消')}
                    >
                      <Square size={12} />
                      {task.status === 'queued' ? '取消排队' : '取消任务'}
                    </button>
                  )}
                </div>
                <TaskExecution task={task} />
                <TaskQuestion task={task} />
                {task.autonomous && <small className="autonomous-label">完全自主模式 · 仅技术判断</small>}
                {audit && (
                  <details className="review-progress">
                    <summary>审阅记录 · {audit.at(-1)?.detail}</summary>
                    <ol>
                      {audit.map((event) => <li key={event.seq}>{event.detail}</li>)}
                    </ol>
                  </details>
                )}
                {task.project && (
                  <div className="tool-progress">
                    <strong>项目任务</strong>{!activity && ' · 本级暂无项目操作记录'}
                    {activity && (
                      <ol>
                        {activity.map((event) => <li key={event.seq}>{event.detail}</li>)}
                      </ol>
                    )}
                  </div>
                )}
                {calls && (
                  <details className="tool-progress">
                    <summary>工具调用 {calls.length} 次 · {calls.at(-1)?.detail}</summary>
                    <ol>
                      {calls.map((call) => <li key={call.seq}>{call.detail}</li>)}
                    </ol>
                  </details>
                )}
                {children.get(task.id)?.map((child) => (
                  <button
                    key={child.id}
                    className="subtask"
                    title={child.prompt}
                    onClick={() => open(child)}
                  >
                    <GitBranch size={14} />
                    <span className="grow">
                      <span className="cut">{who(child.assistantId)} · {child.prompt}</span>
                      <TaskExecution task={child} compact />
                    </span>
                    <Status task={child} />
                    <ChevronRight size={14} />
                  </button>
                ))}
                {output && <p className={live ? 'copy live' : 'copy'}>{output}</p>}
                {task.status === 'interrupted' && <p>请在任务记录中重试，或取消此任务以继续处理后续消息。</p>}
                <Jump onClick={() => go({ name: 'tasks', id: task.id })}>查看任务记录</Jump>
              </div>
            </article>
          )
        })}
      </div>
      {showLatest && (
        <div className="jump-latest">
          <button className="outline" onClick={() => {
            const list = history.current!
            list.scrollTop = list.scrollHeight
            list.focus({ preventScroll: true })
          }}>
            <ArrowDown size={14} />
            回到最新
          </button>
        </div>
      )}
    </div>
  )
}
