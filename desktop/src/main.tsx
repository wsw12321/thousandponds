import mark from '../src-tauri/icons/logo.svg?no-inline'

import { useState } from 'react'
import { createRoot } from 'react-dom/client'
import {
  Activity,
  ArrowUpRight,
  BookOpen,
  Check,
  ChevronRight,
  CircleDot,
  Droplets,
  House,
  ListTree,
  LogOut,
  Plus,
  RefreshCw,
  Settings2,
  ShieldCheck,
  SquareTerminal,
  X,
} from 'lucide-react'
import { dateTime, describe, unfinished, type Assistant } from './ipc'
import { AppState, useApp, usePonds } from './state'
import { Avatar, Empty, Jump, Landscape, Status } from './shared'
import { browser, logout, startSession } from './transport'
import { ProviderPage } from './providers'
import { Workspace } from './workspace'
import { MemoryPage, ProcessPage, TaskPage } from './records'
import { assistantProcesses, ProcessLink, retention } from './processes'
import { Dialogs } from './dialogs'
import { ProjectRequests } from './project'
import './styles.css'

function Branch({ a, processes }: { a: Assistant; processes: ReturnType<typeof assistantProcesses> }) {
  const { view, go, active } = useApp()
  const [folded, fold] = useState(false)
  const children = active.filter((item) => item.parentId === a.id)
  const runs = processes.get(a.id)
  const expandable = children.length > 0 || !!runs
  const selected = view.name === 'assistant' && view.id === a.id
  return (
    <li>
      <div className={'tree-row' + (selected ? ' selected' : '')}>
        {expandable && (
          <button
            className="fold"
            onClick={() => fold(!folded)}
            aria-expanded={!folded}
            aria-label={(folded ? '展开' : '收起') + a.name}
          >
            <ChevronRight size={13} />
          </button>
        )}
        <button
          className="tree-link"
          aria-label={a.name}
          aria-current={selected ? 'page' : undefined}
          title={describe(a)}
          onClick={() => go({ name: 'assistant', id: a.id })}
        >
          {a.parentId ? <CircleDot size={15} /> : <Droplets size={17} />}
          <span className="cut">{a.name}</span>
          {!a.deletable && <ShieldCheck size={13} aria-label="受保护" />}
        </button>
      </div>
      {!folded && expandable && (
        <ul>
          {children.map((c) => (
            <Branch key={c.id} a={c} processes={processes} />
          ))}
          {runs?.map((p) => <ProcessLink key={p.id} p={p} />)}
        </ul>
      )}
    </li>
  )
}

function Brand() {
  return (
    <div className="brand">
      <img className="mark" src={mark} alt="" />
      <div>
        <strong>千潭阁</strong>
        <small>THOUSAND PONDS</small>
      </div>
    </div>
  )
}

function Sidebar() {
  const { view, go, show, snapshot, active, offline } = useApp()
  const roots = active.filter((a) => !a.parentId)
  const running = snapshot.codexProcesses.filter((p) => p.endedAt === null).length
  const processes = assistantProcesses(snapshot)
  const links = [
    ['home', '水域总览', House, 0],
    ['tasks', '任务记录', ListTree, snapshot.tasks.filter(unfinished).length],
    ['memories', '记忆库', BookOpen, snapshot.memories.filter((m) => m.state === 'pending').length],
  ] as const
  return (
    <aside className="sidebar" aria-label="应用导航">
      <Brand />
      <nav aria-label="工作区">
        {links.map(([name, label, Icon, count]) => (
          <button
            key={name}
            aria-current={view.name === name ? 'page' : undefined}
            onClick={() => go({ name })}
          >
            <Icon size={18} />
            {label}
            {count > 0 && <b>{count}</b>}
          </button>
        ))}
        <button aria-label="Codex 进程" aria-haspopup="dialog" title={retention} onClick={() => show({ name: 'processes' })}>
          <Activity size={18} />
          Codex 进程
          {running > 0 && <b>{running}</b>}
        </button>
        {!browser && (
          <button aria-haspopup="dialog" onClick={() => show({ name: 'interactive' })}>
            <SquareTerminal size={18} />
            交互式 CLI
            <ArrowUpRight size={15} className="push" />
          </button>
        )}
      </nav>
      <div className="tree-title">
        我的水系
        <button
          title="新建源泉"
          aria-label="添加水系"
          className="icon"
          onClick={() => show({ name: 'create', parent: null })}
        >
          <Plus size={18} />
        </button>
      </div>
      <div className="tree" role="region" aria-label="我的水系">
        {roots.length ? (
          <ul>
            {roots.map((r) => (
              <Branch key={r.id} a={r} processes={processes} />
            ))}
          </ul>
        ) : (
          <p>新建源泉后，可在这里切换助手。</p>
        )}
      </div>
      <button className="settings" aria-label="全局设置" aria-haspopup="dialog" onClick={() => show({ name: 'settings' })}>
        <Settings2 size={17} />
        全局设置
        <small className="push">
          <i className={!offline && snapshot.workerRunning ? 'online' : ''} />
          {offline ? '已断开' : snapshot.workerRunning ? '运行中' : '已停止'}
        </small>
      </button>
      {browser && <Logout />}
    </aside>
  )
}

function Logout() {
  return (
    <button className="settings sign-out" title="退出当前网页会话，本地执行端继续运行" onClick={() => void logout()}>
      <LogOut size={17} />退出网页会话
    </button>
  )
}

function Home() {
  const { active, snapshot, who, go, show } = useApp()
  const roots = active.filter((a) => !a.parentId)
  const pending = snapshot.memories.filter((m) => m.state === 'pending').length
  const tasks = snapshot.tasks.slice(-6).reverse()
  return (
    <div className={roots.length ? 'page home populated' : 'page home'}>
      <div className="hero">
        <Landscape />
        <div className="intro">
          {!roots.length && <div className="eyebrow">THOUSAND PONDS · PERSONAL AI</div>}
          <h1>{roots.length ? '我的水域' : '建立第一条水系'}</h1>
          <p>
            {roots.length
              ? `${roots.length} 个源泉 · ${active.length - roots.length} 个支流助手 · ${snapshot.tasks.filter(unfinished).length} 项未结束任务`
              : '源泉是水系的第一位助手。创建后，可与它对话，添加记忆或安排支流协作。'}
          </p>
          <button className="primary" onClick={() => show({ name: 'create', parent: null })}>
            <Plus size={17} />
            新建源泉
          </button>
        </div>
      </div>
      {roots.length > 0 ? (
        <>
          <div className="section-title">
            <h2>水系</h2>
            {pending > 0 && (
              <Jump onClick={() => go({ name: 'memories', pending: true })}>{pending} 条记忆待确认</Jump>
            )}
          </div>
          <div className="sources">
            {roots.map((root) => {
              const team = active.filter((a) => a.rootId === root.id)
              const count = snapshot.tasks.filter((t) => t.rootId === root.id && unfinished(t)).length
              return (
                <button
                  className="source panel"
                  key={root.id}
                  onClick={() => go({ name: 'assistant', id: root.id })}
                >
                  <Avatar a={root} />
                  <div className="grow">
                    <strong className="cut" title={root.name}>{root.name}</strong>
                    <small>
                      {team.length - 1} 个支流 · {count} 项未结束
                    </small>
                  </div>
                  <ChevronRight size={17} />
                </button>
              )
            })}
          </div>
          <div className="section-title">
            <h2>最近任务</h2>
            <Jump onClick={() => go({ name: 'tasks' })}>全部任务</Jump>
          </div>
          <div className="panel recent">
            {tasks.length ? (
              tasks.map((t) => (
                <button key={t.id} onClick={() => go({ name: 'tasks', id: t.id })}>
                  <Status task={t} />
                  <span className="cut" title={t.prompt}>{t.prompt}</span>
                  <small className="cut">{who(t.assistantId)}</small>
                  <small>{dateTime(t.createdAt)}</small>
                  <ChevronRight size={16} />
                </button>
              ))
            ) : (
              <Empty text="打开助手，提交第一项任务。" />
            )}
          </div>
        </>
      ) : (
        <div className="start">
          <div>
            <Droplets />
            <h2>组织助手</h2>
            <p>按项目创建独立水系。每位支流助手有自己的任务和记忆。</p>
          </div>
          <div>
            <ListTree />
            <h2>追踪任务</h2>
            <p>在助手中跟进任务。{browser
              ? '网页关闭后执行端仍会运行。请及时回来处理审批和询问。'
              : '想亲自操作本地项目，可从侧栏打开交互式 CLI。'}</p>
          </div>
          <div>
            <BookOpen />
            <h2>选择保留的记忆</h2>
            <p>手动记录偏好，或确认助手的建议。只有保留项才会用于后续对话。</p>
          </div>
        </div>
      )}
    </div>
  )
}

function App() {
  const state = usePonds()
  const { snapshot, view, byId, offline, refresh, notice, error, setError, modal } = state
  if (!snapshot)
    return (
      <main className="loading">
        <Brand />
        <p role="status">{offline || '正在读取本机水域…'}</p>
        {offline && (
          <button className="outline" onClick={() => void refresh()}>
            <RefreshCw size={16} />
            重新连接
          </button>
        )}
        {browser && <Logout />}
      </main>
    )
  const current = view.name === 'assistant' && byId.get(view.id)
  return (
    <AppState.Provider value={{ ...state, snapshot }}>
      <Sidebar />
      <main className="content">
        <ProjectRequests />
        {offline && (
          <div role="alert" className="warning">
            {offline} 当前显示上次读取的记录。
          </div>
        )}
        {!modal && error && (
          <div role="alert" className="warning">
            {error}
            <button className="icon" aria-label="关闭提示" onClick={() => setError('')}>
              <X size={15} />
            </button>
          </div>
        )}
        {current && view.name === 'assistant' ? (
          <Workspace key={current.id} assistant={current} selected={view.session} />
        ) : view.name === 'providers' ? (
          <ProviderPage />
        ) : view.name === 'tasks' ? (
          <TaskPage key={view.id ?? view.owner ?? '*'} view={view} />
        ) : view.name === 'process' ? (
          <ProcessPage key={view.id} view={view} />
        ) : view.name === 'memories' ? (
          <MemoryPage key={(view.owner ?? '*') + !!view.pending} view={view} />
        ) : (
          <Home />
        )}
      </main>
      {notice && !modal && (
        <div role="status" className="toast">
          <Check size={16} />
          {notice}
        </div>
      )}
      {modal && <Dialogs key={modal.name} modal={modal} />}
    </AppState.Provider>
  )
}

const root = createRoot(document.getElementById('root')!)
function showStatus(message: string) {
  root.render(
    <main className="loading">
      <Brand />
      <p role="status">{message}</p>
    </main>,
  )
}

if (browser) {
  void startSession(showStatus).then((ready) => {
    if (ready) root.render(<App />)
  })
} else root.render(<App />)
