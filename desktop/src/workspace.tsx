import { useEffect, useRef, useState, type KeyboardEvent } from 'react'
import {
  ArrowUp,
  BookOpen,
  ChevronRight,
  CirclePlus,
  FolderOpen,
  GitBranch,
  MessagesSquare,
  PanelRightClose,
  PanelRightOpen,
  Plus,
  Settings2,
  SlidersHorizontal,
  SquareTerminal,
  Waves,
  X,
} from 'lucide-react'
import {
  type Assistant, type CodexMode, type ID, type Project, type Task,
  agentEngine, clients, codexModes, codexNames, shortId, unfinished,
} from './ipc'
import { Select } from './select'
import { useApp } from './state'
import { Avatar, Jump, PageTitle } from './shared'
import { Conversation } from './conversation'
import { browser } from './transport'
import { projectPaths } from './project'

export function Workspace({ assistant: a, selected }: { assistant: Assistant; selected?: ID | null }) {
  const { snapshot, active, go, show, who, serviceOf, busy, write, preferences, pickProject } = useApp()
  const service = serviceOf(a)
  const sessions = snapshot.sessions.filter((s) => s.assistantId === a.id).reverse()
  const [session, setSession] = useState<ID | null>(() =>
    selected === undefined ? (sessions.find((s) => s.serviceId === a.serviceId)?.id ?? null) : selected,
  )
  const [submitted, track] = useState<ID | null>(null)
  // Keep the workspace mounted while resizing or toggling the inspector.
  const [details, setDetails] = useState(() => matchMedia('(min-width: 1081px)').matches)
  useEffect(() => {
    const wide = matchMedia('(min-width: 1081px)')
    const resize = () => setDetails(wide.matches)
    wide.addEventListener('change', resize)
    return () => wide.removeEventListener('change', resize)
  }, [])
  const [prompt, edit] = useState('')
  const [draftService, setDraftService] = useState(a.serviceId)
  const [recursiveService, setRecursiveService] = useState<ID | null>(null)
  const [autonomousService, setAutonomousService] = useState<ID | null>(null)
  const [assistantInteraction, setInteraction] = useState(true)
  const [codexMode, setMode] = useState<CodexMode>('auto_review')
  const autonomous = assistantInteraction && !!service && service.id === autonomousService
  const [project, setProject] = useState<Project | null>(null)
  const [backend, choose] = useState<Task['backend']>('responses')
  const [model, setModel] = useState('')
  const [hasKey, setHasKey] = useState(false)
  const secret = useRef<HTMLInputElement>(null)
  const draft = useRef<HTMLTextAreaElement>(null)
  const composing = useRef(false)
  const cliText = !browser && snapshot.cliTextSupported
  const cli = backend !== 'responses'
  const provider = backend === 'claude' ? 'Anthropic' : 'OpenAI'
  const tasks = session ? snapshot.tasks.filter((t) => t.assistantId === a.id && t.sessionId === session) : []
  const first = tasks[0]
  const recursive = session
    ? (first?.phase ?? 'standard') !== 'standard'
    : !!service?.allowDelegation && service.id === recursiveService
  const old = !!session && sessions.find((s) => s.id === session)?.serviceId !== a.serviceId
  const waiting = tasks.some(unfinished)
  const stale = !cli && !!prompt && draftService !== a.serviceId
  const canSend = !busy && !submitted && snapshot.workerRunning && !!prompt.trim() &&
    (cli ? hasKey && !!model.trim() : !old && !stale && service?.configured)
  const children = active.filter((c) => c.parentId === a.id)
  const memories = snapshot.memories.filter((m) => m.assistantId === a.id)
  const openService = () => show({ name: 'service', id: a.id })

  function selectProject(next: Project | null) {
    // Never carry Full Access to a different selection or the next task.
    if (codexMode === 'full_access') setMode('auto_review')
    setProject(next)
  }

  function switchBackend(next: Task['backend']) {
    setHasKey(false)
    setModel('')
    setRecursiveService(null)
    setAutonomousService(null)
    setProject(null)
    setMode('auto_review')
    setInteraction(true)
    choose(next)
  }
  function openSession(id: ID | null) {
    edit('')
    switchBackend('responses')
    setSession(id)
    track(null)
    draft.current?.focus()
  }

  function updateDraft(text: string) {
    setDraftService(a.serviceId)
    edit(text)
  }

  function send() {
    if (!canSend) return
    const base = { assistantId: a.id, prompt: prompt.trim(), authorized: true } as const
    if (backend === 'responses') {
      if (!service || (!project && codexMode === 'full_access')) return
      const command = {
        op: 'submit', ...base, sessionId: session, serviceId: service.id,
        codexMode, assistantInteraction,
        ...(recursive && { recursive }), ...(autonomous && { autonomous }),
      } as const
      const then = (id: ID | null) => {
        selectProject(null)
        setAutonomousService(null)
        if (!id) return
        edit('')
        track(id)
        draft.current?.focus()
      }
      if (project) show({ name: 'project', project, command, then })
      else void write(command, waiting ? '已加入会话队列' : '任务已提交', then)
    } else {
      // Keep one-use secrets out of React state. Consume even if the IPC response is lost.
      const input = secret.current
      if (!input?.value.trim()) return
      const apiKey = input.value
      input.value = ''
      setHasKey(false)
      void write(
        { op: 'submit_cli', ...base, backend, model: model.trim(), apiKey },
        '单次文本任务已提交',
        (id) => { if (id) go({ name: 'tasks', id }) },
      )
    }
  }

  function onKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    if (e.key !== 'Enter' || e.altKey) return
    // IME key events can straddle compositionstart/end. Leave them to the WebView.
    if (composing.current || e.nativeEvent.isComposing || e.nativeEvent.keyCode === 229) return
    const modified = e.ctrlKey || e.metaKey
    if (!e.shiftKey && modified === preferences.ctrlToSend) {
      e.preventDefault()
      if (!e.repeat) send()
    } else if (modified && !busy) {
      // Some WebViews suppress the native newline on Ctrl + Enter.
      e.preventDefault()
      const field = e.currentTarget
      field.setRangeText('\n', field.selectionStart, field.selectionEnd, 'end')
      updateDraft(field.value)
    }
  }

  useEffect(() => {
    if (!submitted) return
    const found = snapshot.tasks.find((t) => t.id === submitted)
    if (found) {
      setSession(found.sessionId)
      track(null)
    }
  }, [submitted, snapshot.tasks])

  if (a.deletedAt !== null) {
    return (
      <div className="page workspace">
        <PageTitle title={a.name} subtitle="助手已删除，历史会话仅供查看。">
          <Jump onClick={() => go({ name: 'tasks', owner: a.id })}>任务记录</Jump>
        </PageTitle>
        <div className="panel chat grow">
          <Conversation key={session} assistant={a} tasks={tasks} />
        </div>
      </div>
    )
  }

  return (
    <div className="page workspace">
      <header className="page-header">
        <Avatar a={a} />
        <div className="grow">
          <h1 className="cut" title={a.name}>{a.name}</h1>
          <p className="cut">
            {a.parentId ? '支流 · 上级 ' + who(a.parentId) : '源泉'} · {shortId(a.id)}
          </p>
        </div>
        <button className="text" onClick={() => show({ name: 'profile', id: a.id })}>
          <Settings2 size={16} />
          助手设置
        </button>
        <button className="outline" onClick={() => show({ name: 'create', parent: a.id })}>
          <GitBranch size={16} />
          新建支流
        </button>
        <button
          className="icon details-toggle" aria-controls="assistant-details" aria-expanded={details}
          aria-label={details ? '收起助手资料' : '展开助手资料'}
          title={details ? '收起助手资料' : '展开助手资料'}
          onClick={() => setDetails(!details)}
        >
          {details ? <PanelRightClose size={18} /> : <PanelRightOpen size={18} />}
        </button>
      </header>
      <div className={details ? 'desk with-details' : 'desk'}>
        <div className="chat">
          <div className="chat-controls row">
            <MessagesSquare size={17} />
            <Select
              className="plain grow" label="选择会话" searchLabel="筛选会话" disabled={busy}
              value={session || ''} onChange={(id) => openSession(id || null)}
              options={[
                { value: '', label: '新会话' },
                ...sessions.map((s) => {
                  const first = snapshot.tasks.find((t) => t.sessionId === s.id)
                  const source = first?.initiatorId ? '来自助手 · ' + who(first.initiatorId) + ' · ' : ''
                  const prefix = s.serviceId !== a.serviceId ? '历史 · ' : ''
                  return { value: s.id, label: prefix + source + (first?.prompt.slice(0, 64) ?? '') + ' · ' + shortId(s.id) }
                }),
              ]}
            />
            <button className="text" disabled={busy} onClick={() => openSession(null)}>
              <Plus size={15} />
              新会话
            </button>
          </div>
          {tasks.length ? (
            <Conversation key={session} assistant={a} tasks={tasks} />
          ) : (
            <div className="history" aria-label="对话记录">
              <div className="welcome">
                <div className="ripples">
                  <Waves size={27} />
                </div>
                <h2>{cli ? '单次文本任务' : '交给' + a.name + '一项任务'}</h2>
                <p>
                  {cli
                    ? '只处理本次文本。需要操作自己的项目时，请在终端打开原版 CLI。'
                    : service
                      ? project
                        ? '发送前请核对全部目录、写入权限和模型服务。'
                        : browser
                          ? '请在执行端的终端输入 project 和目录绝对路径，再点「选择项目」核对目录。发送前需单独授权。'
                          : '点「选择项目」可选择一个或多个目录，无需 Git 仓库。首次使用时请确认信任，发送前再授权本次任务。'
                      : cliText
                        ? '配置模型服务，或在下方选择单次文本任务。'
                        : '配置模型服务后可发送任务，也可为本次任务选择项目。'}
                </p>
                {!cli && !service && (
                  <button className="outline" onClick={openService}>
                    配置模型服务
                  </button>
                )}
              </div>
            </div>
          )}
          <div className="compose">
            {!cli && !session && service && (
              <div className="session-mode">
                <label className="check">
                  <input
                    type="checkbox"
                    checked={recursive}
                    disabled={busy || !service.allowDelegation}
                    aria-describedby="recursive-note"
                    onChange={(e) => setRecursiveService(e.target.checked ? service.id : null)}
                  />
                  递归委派
                </label>
                <small id="recursive-note">
                  {service.allowDelegation
                    ? '逐层拆分任务并创建支流。只有末级助手调用 CLI 执行，上级汇总结果。'
                    : '需先在模型服务中授权管理下级。'}
                </small>
              </div>
            )}
            {!cli && session && (recursive || (!old && first?.initiatorId)) && (
              <div className="session-mode">
                {recursive && <span><GitBranch size={14} />递归委派</span>}
                {!old && first?.initiatorId && (
                  <small>追问按顺序处理，不打断当前任务，回复不会自动发给上级。</small>
                )}
              </div>
            )}
            {!cli && !old && service?.configured && (
              <div className="autonomous-mode">
                <Select
                  label="Codex 审批模式"
                  title={browser ? '网页仅提供自动审核和手动审批，均使用工作区写入沙箱。'
                    : '自动审核和手动审批使用工作区写入沙箱。Full Access 需先选择项目并单独确认。'}
                  disabled={busy} value={codexMode}
                  onChange={(value) => setMode(value as CodexMode)}
                  options={Object.entries(codexModes)
                    .filter(([value]) => !browser || value !== 'full_access')
                    .map(([value, label]) => ({ value, label, disabled: value === 'full_access' && !project }))}
                />
                <label className="check">
                  <input
                    type="checkbox" checked={assistantInteraction} disabled={busy}
                    aria-describedby="interaction-note"
                    onChange={(e) => {
                      setInteraction(e.target.checked)
                      setAutonomousService(null)
                    }}
                  />
                  允许助手进行交互
                </label>
                <small id="interaction-note">
                  {codexMode === 'full_access'
                    ? '将取消 Codex 文件和网络沙箱。'
                    : assistantInteraction ? '助手可答技术问题。Codex 原生询问和授权由你处理。' : '问题直接交给你，不改变审批模式。'}
                </small>
              </div>
            )}
            {!cli && !old && service?.configured && assistantInteraction && (
              <div className="autonomous-mode">
                <label className="check">
                  <input
                    type="checkbox"
                    checked={autonomous}
                    disabled={busy}
                    aria-describedby="autonomous-note"
                    onChange={(e) => setAutonomousService(e.target.checked ? service.id : null)}
                  />
                  完全自主模式
                </label>
                <small id="autonomous-note">
                  仅本次任务可让下级额外核对一次现有资料，仍有疑问时交给你。
                </small>
              </div>
            )}
            {cli && (
              <div key={backend} className="provider-fields cli-key">
                <label>
                  {provider} 模型
                  <input
                    value={model}
                    disabled={busy}
                    placeholder="模型 ID"
                    spellCheck={false}
                    onChange={(e) => setModel(e.currentTarget.value)}
                  />
                </label>
                <label>
                  {provider} 单次 API Key
                  <input
                    ref={secret}
                    type="password"
                    disabled={busy}
                    placeholder="仅供本次使用"
                    autoComplete="new-password"
                    spellCheck={false}
                    autoCapitalize="none"
                    onInput={(e) => setHasKey(!!e.currentTarget.value.trim())}
                  />
                </label>
              </div>
            )}
            {!cli && !old && project && (
              <div className="project-path">
                <FolderOpen size={15} />
                {project.paths.length > 1 && <strong>{project.paths.length} 个目录</strong>}
                <bdi className="grow" dir="ltr" tabIndex={0}>{projectPaths(project)}</bdi>
                {!browser && (
                  <button
                    className="text project-pick" disabled={busy || project.paths.length >= 16}
                    title="向本次项目添加其他目录，最多 16 个，不能重复或相互包含"
                    onClick={() => void pickProject(selectProject, project.id)}
                  >
                    <Plus size={15} />添加目录
                  </button>
                )}
                <button
                  className="icon" aria-label="移除项目" title="清空全部目录，改为无项目聊天"
                  disabled={busy} onClick={() => selectProject(null)}
                >
                  <X size={15} />
                </button>
              </div>
            )}
            {!cli && old ? (
              <div className="row">
                <p className="grow">服务已变更，旧会话仅供查看。</p>
                <button className="text" disabled={busy} onClick={() => openSession(null)}>
                  另开会话
                </button>
              </div>
            ) : (
              <textarea
                rows={3}
                aria-label="任务文本"
                placeholder={cli ? '填写本次要发送给 CLI 的文本…' : waiting ? '继续发送，消息将在当前任务结束后处理…' : '输入任务，或继续提问…'}
                value={prompt}
                readOnly={busy}
                onChange={(e) => updateDraft(e.currentTarget.value)}
                onCompositionStart={() => { composing.current = true }}
                onCompositionEnd={() => { composing.current = false }}
                onBlur={() => { composing.current = false }}
                onKeyDown={onKeyDown}
                ref={draft}
              />
            )}
            <div className="row compose-actions">
              <Select
                label="执行方式" title="下次发送的执行方式。历史任务以各自的进程记录为准。"
                value={backend} disabled={busy} onChange={(value) => switchBackend(value as Task['backend'])}
                options={[
                  { value: 'responses', label: agentEngine(snapshot.codexSource) },
                  ...(cliText ? Object.entries(clients).map(([value, client]) => ({
                    value, group: '单次文本工具',
                    label: (value === 'codex' ? codexNames[snapshot.codexSource] : client.name) + ' · 单次文本',
                  })) : []),
                ]}
              />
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
                <button className="text shrink" aria-label="模型服务" title={service?.model ?? '配置模型服务'} onClick={openService}>
                  <SlidersHorizontal size={15} />
                  <span className="cut">{service?.model ?? '配置服务'}</span>
                </button>
              )}
              {!cli && !old && service?.configured && !(browser && project) && (
                <button
                  className="text project-pick" disabled={busy}
                  title={browser ? '领取本机执行端预选的目录，首次使用需确认信任。未选择时只聊天。'
                    : project ? '重新选择全部目录' : '选择一个或多个文件夹，首次使用需确认信任。未选择时只聊天。'}
                  onClick={() => void pickProject(selectProject)}
                >
                  <FolderOpen size={15} />
                  {project ? '更换项目' : '选择项目'}
                </button>
              )}
              <button className="primary push" disabled={!canSend} aria-haspopup={project ? 'dialog' : undefined} onClick={send}>
                发送
                <ArrowUp size={16} />
              </button>
            </div>
          </div>
          <small className="foot">
            {!snapshot.workerRunning ? '后台已停止，恢复运行后再提交。'
              : stale && !old ? '模型服务已变更，请核对并重新编辑草稿。'
              : cli ? '在空目录运行，不附带历史或记忆。API 可能收费，文本和结果将保留在本机。'
              : old ? '历史会话仅供查看，当前设置只影响后续任务。'
              : <>
                {service?.configured && (
                  <span>{project ? '仅新任务使用此项目，发送前需授权' : browser
                    ? '未授权项目。请在执行端输入 project 加目录绝对路径。'
                    : '未授权项目。查看目录前请点「选择项目」并授权新任务。'}</span>
                )}
                {service && <span>{recursive
                  ? '递归委派可能多次计费'
                  : (service.allowDelegation ? '已授权管理下级' : '未授权管理下级') + '，可能多次计费'}</span>}
                {!project && <span className="shortcut">{preferences.ctrlToSend
                  ? 'Ctrl + Enter 发送，Enter 或 Shift + Enter 换行'
                  : 'Enter 发送，Ctrl + Enter 或 Shift + Enter 换行'}</span>}
              </>}
          </small>
        </div>
        <aside className="details" id="assistant-details" aria-label="助手资料" hidden={!details}>
          <section>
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
          <section>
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
          <section>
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
