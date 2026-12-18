import { useEffect, useRef, useState } from 'react'
import {
  ArrowUp,
  BookOpen,
  ChevronRight,
  CirclePlus,
  GitBranch,
  MessagesSquare,
  Plus,
  Settings2,
  SlidersHorizontal,
  SquareTerminal,
  Waves,
} from 'lucide-react'
import { type Assistant, type ID, type Task, clients, dateTime, protocols, shortId, unfinished } from './ipc'
import { useApp } from './state'
import { Avatar, Jump, Status } from './shared'

export function Workspace({ assistant: a, selected }: { assistant: Assistant; selected?: ID | null }) {
  const { snapshot, active, go, show, who, serviceOf, busy } = useApp()
  const service = serviceOf(a)
  const sessions = snapshot.sessions.filter((s) => s.assistantId === a.id).reverse()
  const [session, setSession] = useState<ID | null | undefined>(() =>
    selected === undefined ? (sessions.find((s) => s.serviceId === a.serviceId)?.id ?? null) : selected,
  )
  const [submitted, track] = useState<ID | null>(null)
  const [prompt, edit] = useState('')
  const [backend, choose] = useState<Task['backend']>('responses')
  const history = useRef<HTMLDivElement>(null)
  const draft = useRef<HTMLTextAreaElement>(null)
  const cli = backend !== 'responses'
  const tasks = session ? snapshot.tasks.filter((t) => t.sessionId === session && !t.parentId) : []
  const last = tasks.at(-1)
  const old = !!session && sessions.find((s) => s.id === session)?.serviceId !== a.serviceId
  const waiting = tasks.some(unfinished)
  const children = active.filter((c) => c.parentId === a.id)
  const memories = snapshot.memories.filter((m) => m.assistantId === a.id)
  const openService = () => show({ name: 'service', id: a.id })
  function openSession(id: ID | null) {
    edit('')
    choose('responses')
    setSession(id)
    draft.current?.focus()
  }

  useEffect(() => {
    if (!submitted) return
    const found = snapshot.tasks.find((t) => t.id === submitted)
    if (found) {
      setSession(found.sessionId)
      track(null)
    }
  }, [submitted, snapshot.tasks])

  useEffect(() => {
    if (history.current) history.current.scrollTop = history.current.scrollHeight
  }, [last?.id, last?.status, session])

  return (
    <div className="page workspace">
      <header className="page-header">
        <Avatar a={a} />
        <div className="grow">
          <h1 className="cut">{a.name}</h1>
          <p className="cut">
            {a.parentId ? '支流 · 上级 ' + who(a.parentId) : '源泉'} · {shortId(a.id)}
          </p>
        </div>
        <button className="outline" onClick={() => show({ name: 'profile', id: a.id })}>
          <Settings2 size={16} />
          助手设置
        </button>
        <button className="primary" onClick={() => show({ name: 'create', parent: a.id })}>
          <GitBranch size={16} />
          新建支流
        </button>
      </header>
      <div className="desk">
        <div className="panel chat">
          <div className="chat-controls row">
            <MessagesSquare size={17} />
            <select
              className="plain grow"
              aria-label="选择会话"
              value={session || ''}
              onChange={(e) => openSession(e.target.value || null)}
            >
              <option value="">新会话</option>
              {sessions.map((s) => {
                const first = snapshot.tasks.find((t) => t.sessionId === s.id)
                return (
                  <option key={s.id} value={s.id}>
                    {s.serviceId !== a.serviceId && '历史 · '}
                    {first?.prompt.slice(0, 32)} · {shortId(s.id)}
                  </option>
                )
              })}
            </select>
            <button className="text" onClick={() => openSession(null)}>
              <Plus size={15} />
              新会话
            </button>
          </div>
          <div className="history" ref={history} aria-label="对话记录">
            {tasks.length === 0 && (
              <div className="welcome">
                <div className="ripples">
                  <Waves size={27} />
                </div>
                <h2>{cli ? '单次文本任务' : '交给' + a.name + '一项任务'}</h2>
                <p>
                  {cli
                    ? '只处理本次文本。需要操作自己的项目时，请在终端打开原版 CLI。'
                    : service
                      ? '同一会话可继续追问。已保留的相关记忆可跨会话使用。'
                      : snapshot.cliTextSupported
                        ? '配置模型服务，或在下方选择单次文本任务。'
                        : '配置模型服务即可发送任务。要操作项目，请从侧栏打开交互式 CLI。'}
                </p>
                {!cli && !service && (
                  <button className="outline" onClick={openService}>
                    配置模型服务
                  </button>
                )}
              </div>
            )}
            {tasks.map((t) => (
              <article key={t.id}>
                <div className="bubble">{t.prompt}</div>
                <div className="answer">
                  <div className="row">
                    <strong className="cut">{a.name}</strong>
                    <small>{dateTime(t.createdAt)}</small>
                    <Status task={t} />
                  </div>
                  {t.result && <p className="copy">{t.result}</p>}
                  <Jump onClick={() => go({ name: 'tasks', id: t.id })}>查看任务记录</Jump>
                </div>
              </article>
            ))}
          </div>
          <div className="compose">
            {!cli && (old || waiting) ? (
              <div className="row">
                <p className="grow">{old ? '服务已变更，旧会话仅供查看。' : '本会话还有未结束的任务。'}</p>
                <button className="text" onClick={() => openSession(null)}>
                  另开会话
                </button>
              </div>
            ) : (
              <textarea
                rows={3}
                aria-label="任务文本"
                placeholder={cli ? '填写本次要发送给 CLI 的文本…' : '输入任务，或继续提问…'}
                value={prompt}
                onChange={(e) => edit(e.target.value)}
                ref={draft}
              />
            )}
            <div className="row">
              <select
                aria-label="执行方式"
                value={backend}
                onChange={(e) => choose(e.target.value as Task['backend'])}
              >
                <option value="responses">
                  {service ? (service.providerId ? protocols[service.protocol] : 'Responses') : '模型服务'}
                </option>
                {snapshot.cliTextSupported && Object.entries(clients).map(([key, client]) => (
                  <option key={key} value={key}>
                    {client.name} · 单次文本
                  </option>
                ))}
              </select>
              {backend !== 'responses' ? (
                <button
                  className="text open-terminal"
                  aria-haspopup="dialog"
                  onClick={() => show({ name: 'interactive', backend })}
                >
                  <SquareTerminal size={15} />
                  在终端打开
                </button>
              ) : (
                <button className="text shrink" aria-label="模型服务" onClick={openService}>
                  <SlidersHorizontal size={15} />
                  <span className="cut">{service?.model ?? '配置服务'}</span>
                </button>
              )}
              <button
                className="primary push"
                disabled={
                  busy ||
                  !snapshot.workerRunning ||
                  !prompt.trim() ||
                  (!cli && (waiting || old || !service?.configured))
                }
                onClick={() =>
                  show({
                    name: 'send',
                    id: a.id,
                    session: session ?? null,
                    service: a.serviceId,
                    backend,
                    prompt: prompt.trim(),
                    sent: (id) => {
                      edit('')
                      if (cli) go({ name: 'tasks', id })
                      else track(id)
                    },
                  })
                }
              >
                核对并发送
                <ArrowUp size={16} />
              </button>
            </div>
          </div>
          <small className="foot">
            {!snapshot.workerRunning
              ? '后台已停止，恢复运行后再提交。'
              : cli
                ? '单次文本在空目录运行。打开交互式终端不会传入本页文本。'
                : '发送前可核对内容、授权范围与计费提示。'}
          </small>
        </div>
        <aside className="details">
          <section className="panel">
            <div className="row">
              <h3>助手资料</h3>
              <Jump onClick={() => go({ name: 'tasks', owner: a.id })}>任务记录</Jump>
            </div>
            <dl>
              <dt>创建者</dt>
              <dd>{who(a.creatorId)}</dd>
              <dt>上级</dt>
              <dd>{a.parentId ? who(a.parentId) : '无'}</dd>
              <dt>管理链</dt>
              <dd>{a.deletable ? '可删除' : '不可删除'}</dd>
            </dl>
            <button className="rail-action" onClick={openService}>
              <SlidersHorizontal size={16} />
              <span className="cut">{service?.model ?? '配置模型服务'}</span>
              <ChevronRight size={15} />
            </button>
          </section>
          <section className="panel">
            <div className="row">
              <h3>记忆库</h3>
              <button
                className="icon"
                aria-label="新增记忆"
                onClick={() => show({ name: 'record', owner: a.id })}
              >
                <CirclePlus size={17} />
              </button>
            </div>
            <p>
              {memories.filter((m) => m.state === 'retained').length} 条保留 ·{' '}
              {memories.filter((m) => m.state === 'pending').length} 条待确认
            </p>
            <button className="rail-action" onClick={() => go({ name: 'memories', owner: a.id })}>
              <BookOpen size={16} />
              管理记忆
              <ChevronRight size={15} />
            </button>
          </section>
          <section className="panel">
            <h3>直属支流 · {children.length}</h3>
            {children.length === 0 && <p>可创建支流，分工处理任务。</p>}
            {children.map((c) => (
              <button key={c.id} className="rail-action" onClick={() => go({ name: 'assistant', id: c.id })}>
                <GitBranch size={15} />
                <span className="cut">{c.name}</span>
                <ChevronRight size={15} />
              </button>
            ))}
          </section>
        </aside>
      </div>
    </div>
  )
}
