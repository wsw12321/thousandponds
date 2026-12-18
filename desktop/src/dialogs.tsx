import { useEffect, useLayoutEffect, useRef, useState, type FormEvent } from 'react'
import { AlertCircle, KeyRound, LockKeyhole, Trash2, X } from 'lucide-react'
import { dateTime, describe, shortId, tools, unfinished, type Assistant, type Service } from './ipc'
import { useApp, type Modal } from './state'
import { Interactive } from './interactive'
import { UpdateSettings } from './updates'

function Submit({ label, disabled, danger }: { label: string; disabled?: boolean; danger?: boolean }) {
  const { busy, show } = useApp()
  return (
    <footer>
      <button type="button" className="outline" onClick={() => show(null)}>
        取消
      </button>
      <button type="submit" className={danger ? 'danger' : 'primary'} disabled={busy || disabled}>
        {label}
      </button>
    </footer>
  )
}

function Create({ parent }: { parent: string | null }) {
  const { write, go, active } = useApp()
  const [selected, select] = useState(parent || '')
  const [name, setName] = useState('')
  const [deletable, permit] = useState(false)
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault()
        void write(
          { op: 'create_assistant', parentId: selected || null, name: name.trim(), deletable },
          '助手已创建',
          (id) => {
            if (id) go({ name: 'assistant', id })
          },
        )
      }}
    >
      <h2>{selected ? '新建支流' : '新建源泉'}</h2>
      <label>
        助手名称
        <input required value={name} onChange={(e) => setName(e.target.value)} placeholder="例如，阅读助手" />
      </label>
      <label>
        上级助手
        <select value={selected} onChange={(e) => select(e.target.value)}>
          <option value="">无上级，作为独立源泉</option>
          {active.map((a) => (
            <option value={a.id} key={a.id}>
              {describe(a)}
            </option>
          ))}
        </select>
      </label>
      <small>创建后无法移动助手。模型服务需单独配置或选择共用。</small>
      <label className="check">
        <input type="checkbox" checked={deletable} onChange={(e) => permit(e.target.checked)} />
        允许管理链中的上级助手删除
      </label>
      <small>默认受保护。删除前须先处理下级助手和未结束的任务。</small>
      <Submit
        label="创建助手"
        disabled={!name.trim() || (!!selected && !active.some((a) => a.id === selected))}
      />
    </form>
  )
}

function Profile({ a }: { a: Assistant }) {
  const { snapshot, active, who, show, write, go, busy } = useApp()
  const children = active.filter((c) => c.parentId === a.id)
  const locked = snapshot.tasks.some((t) => t.assistantId === a.id && unfinished(t))
  return (
    <>
      <h2>助手设置</h2>
      <dl>
        <dt>名称</dt>
        <dd>{a.name}</dd>
        <dt>编号</dt>
        <dd>{a.id}</dd>
        <dt>所属源泉</dt>
        <dd>{who(a.rootId)}</dd>
        <dt>上级</dt>
        <dd>{a.parentId ? who(a.parentId) : '无'}</dd>
        <dt>创建者</dt>
        <dd>{who(a.creatorId)}</dd>
        <dt>创建时间</dt>
        <dd>{dateTime(a.createdAt)}</dd>
        <dt>上级删除权限</dt>
        <dd>{a.deletable ? '可删除' : '不可删除'}</dd>
      </dl>
      {a.creatorId ? (
        <small>助手创建的支流始终可删除。</small>
      ) : (
        <button
          className="outline"
          disabled={busy}
          onClick={() =>
            void write({ op: 'set_deletable', id: a.id, deletable: !a.deletable }, '已更新删除权限')
          }
        >
          {a.deletable ? '禁止上级删除' : '允许上级删除'}
        </button>
      )}
      <hr />
      <p>
        {children.length
          ? '请先处理所有下级助手。'
          : locked
            ? '请先完成或取消所有未结束的任务，包括已中断任务。'
            : '作为所有者，你可以删除受保护的助手。任务历史将保留，旧记忆可在记忆库中清除。'}
      </p>
      <button
        className="text red"
        disabled={busy || locked || children.length > 0}
        onClick={() =>
          show({
            name: 'confirm',
            title: '删除助手',
            label: '确认删除',
            danger: true,
            detail: `删除「${describe(a)}」后无法恢复。任务历史和既有记忆仍可查看。`,
            command: { op: 'delete_assistant', id: a.id },
            then: () => go({ name: 'home' }),
          })
        }
      >
        <Trash2 size={15} />
        删除助手
      </button>
    </>
  )
}

function ServiceInfo({ service }: { service: Service }) {
  return (
    <dl className="box">
      <dt>端点</dt>
      <dd>{service.url}</dd>
      <dt>模型</dt>
      <dd>{service.model}</dd>
      <dt>版本</dt>
      <dd>{shortId(service.id)}</dd>
      <dt>凭证</dt>
      <dd>{service.configured ? '已设置' : '未设置'}</dd>
      <dt>下级管理</dt>
      <dd>{service.allowDelegation ? '已授权' : '未授权'}</dd>
    </dl>
  )
}

function Secret({ label, onEdit }: { label: string; onEdit?: () => void }) {
  return (
    <label>
      {label}
      <input
        type="password"
        name="secret"
        onInput={onEdit}
        autoComplete="new-password"
        placeholder="输入 API Key"
        spellCheck={false}
        autoCapitalize="none"
        required
      />
    </label>
  )
}

// The password never enters component state or an HTML form submission.
function takeKey(form: HTMLFormElement) {
  const input = form.elements.namedItem('secret') as HTMLInputElement
  const value = input.value
  input.value = ''
  return value
}

function ServiceForm({ a }: { a: Assistant }) {
  const { snapshot, write, active, serviceOf } = useApp()
  const current = serviceOf(a)
  const options = snapshot.services.filter(
    (s) => s.rootId === a.rootId && s.id !== a.serviceId && active.some((owner) => owner.serviceId === s.id),
  )
  const [mode, setMode] = useState(current ? 'current' : 'new')
  const [id, setId] = useState(options[0]?.id ?? '')
  const [url, setUrl] = useState(current?.url ?? '')
  const [model, setModel] = useState(current?.model ?? '')
  const [allow, setAllow] = useState(false)
  const next = options.find((s) => s.id === id)
  const locked = snapshot.tasks.some((t) => t.assistantId === a.id && unfinished(t))

  function save(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    if (locked) return
    if (mode === 'new') {
      void write(
        {
          op: 'configure',
          assistantId: a.id,
          url: url.trim(),
          model: model.trim(),
          apiKey: takeKey(e.currentTarget),
          allowDelegation: allow,
        },
        '服务已配置，请开始新会话',
      )
    } else if ((mode === 'share' && next) || mode === 'unbind') {
      void write(
        { op: 'bind_service', assistantId: a.id, serviceId: mode === 'share' ? id : null },
        mode === 'share' ? '已切换服务，请开始新会话' : '已解除绑定',
      )
    }
  }
  return (
    <form onSubmit={save}>
      <h2>模型服务</h2>
      <p>{describe(a)} · Responses</p>
      <label>
        服务操作
        <select value={mode} onChange={(e) => setMode(e.target.value)}>
          {current && <option value="current">查看当前配置</option>}
          <option value="new">{current ? '更新服务或凭证' : '配置新服务'}</option>
          {options.length > 0 && <option value="share">共用同水系服务</option>}
          {current && <option value="unbind">解除当前绑定</option>}
        </select>
      </label>
      {mode === 'current' && current && <ServiceInfo service={current} />}
      {mode === 'new' &&
        (snapshot.keychainSupported ? (
          <>
            <label>
              完整 HTTPS 端点
              <input
                type="url"
                required
                value={url}
                onChange={(e) => setUrl(e.target.value)}
                placeholder="https://api.openai.com/v1/responses"
                autoComplete="off"
                spellCheck={false}
              />
            </label>
            <label>
              模型名称
              <input
                required
                value={model}
                onChange={(e) => setModel(e.target.value)}
                placeholder="填写服务支持的模型 ID"
                spellCheck={false}
              />
            </label>
            <Secret label="新 API Key" />
            <small>
              <LockKeyhole size={13} />
              密钥交由系统凭证库存储。保存会为当前助手创建新版本，其他助手的配置不变。
            </small>
            <label className="check">
              <input type="checkbox" checked={allow} onChange={(e) => setAllow(e.target.checked)} />
              授权助手管理下级并分派任务
            </label>
            {allow && (
              <small>可创建继承本版本的支流，查看、管理和调度同版本下级。协作可能产生多次计费。</small>
            )}
          </>
        ) : (
          <p className="warning">当前系统不支持凭证库，无法保存 API Key。</p>
        ))}
      {mode === 'share' && (
        <>
          <label>
            选择服务版本
            <select value={id} onChange={(e) => setId(e.target.value)}>
              {options.map((s) => (
                <option key={s.id} value={s.id}>
                  {active
                    .filter((b) => b.serviceId === s.id)
                    .map((b) => b.name)
                    .join('、')}{' '}
                  · {s.model} · {shortId(s.id)}
                </option>
              ))}
            </select>
          </label>
          {next && <ServiceInfo service={next} />}
          <small>将共用此版本的凭证、计费和管理授权。只有同一版本的上下级才能协作。</small>
        </>
      )}
      {mode !== 'current' && <small>切换服务后，旧会话仅供查看。无人使用的旧版本将被清理。</small>}
      {locked && <p className="warning">请先处理此助手未结束的任务，再切换服务。</p>}
      {mode !== 'current' && (
        <Submit
          disabled={locked || (mode === 'new' && !snapshot.keychainSupported) || (mode === 'share' && !next)}
          label={mode === 'share' ? '确认共用' : mode === 'new' ? '保存并绑定' : '确认解绑'}
          danger={mode === 'unbind'}
        />
      )}
    </form>
  )
}

function Send({ item }: { item: Extract<Modal, { name: 'send' }> }) {
  const { snapshot, who, byId, write, busy } = useApp()
  const cli = item.backend !== 'responses'
  const provider = item.backend === 'claude' ? 'Anthropic' : 'OpenAI'
  const service = snapshot.services.find((s) => s.id === item.service)
  const [model, setModel] = useState('')
  const [approved, approve] = useState(false)
  const stale = !cli && (!service || byId.get(item.id)?.serviceId !== item.service)
  function send(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    if (stale || !approved || busy) return
    // One attempt consumes the confirmation, even if the response is lost.
    approve(false)
    const base = { assistantId: item.id, prompt: item.prompt }
    const done = (id: string | null) => {
      if (id) item.sent(id)
    }
    if (item.backend === 'responses') {
      void write(
        { op: 'submit', ...base, sessionId: item.session, serviceId: service!.id, authorized: true },
        '任务已提交',
        done,
      )
    } else {
      void write(
        {
          op: 'submit_cli',
          ...base,
          backend: item.backend,
          model: model.trim(),
          apiKey: takeKey(e.currentTarget),
          authorized: true,
        },
        '本次任务已授权',
        done,
      )
    }
  }
  return (
    <form onSubmit={send}>
      <h2>{cli ? '单次文本授权' : '核对任务'}</h2>
      <p>
        {who(item.id)} · {tools[item.backend]}
      </p>
      <section>
        <h3>发送文本</h3>
        <div className="copy preview">{item.prompt}</div>
      </section>
      {cli ? (
        <>
          <label>
            {provider} 模型
            <input
              required
              spellCheck={false}
              placeholder="模型 ID，无需服务商前缀"
              value={model}
              onChange={(e) => {
                setModel(e.target.value)
                approve(false)
              }}
            />
          </label>
          <Secret label={provider + ' 单次 API Key'} onEdit={() => approve(false)} />
          <small>
            <KeyRound size={14} />
            密钥仅供本次使用。工具在空临时目录运行，会附带工具自带说明、临时目录等信息，不附带本机既有历史、项目文件、记忆或旧授权。
          </small>
          <p className="warning">{provider} API 可能收费，不使用订阅额度。任务文本及结果将保留在本机。</p>
        </>
      ) : (
        <>
          {service && <ServiceInfo service={service} />}
          <small>
            将附带本会话相关历史与该助手保留的记忆，允许检索及提出记忆建议。任务文本和结果会在本机保留。
          </small>
          <p className="warning">
            {stale
              ? '当前服务已变更，请退出后重新核对。'
              : (service?.allowDelegation
                  ? '已授权管理同版本下级，包括创建、删除和分派。任务树最多 32 项。'
                  : '未授权管理下级。') + '每项最多 12 次工具动作，可能产生多次 API 费用。'}
          </p>
        </>
      )}
      <label className="check">
        <input
          type="checkbox"
          disabled={busy}
          checked={approved}
          onChange={(e) => approve(e.target.checked)}
        />
        {cli ? '同意仅为本次任务授权此工具和模型' : '同意本次请求的授权范围和可能产生的费用'}
      </label>
      <Submit
        disabled={!approved || stale || !snapshot.workerRunning || (cli && !model.trim())}
        label={cli ? '授权并发送' : '确认发送'}
      />
    </form>
  )
}

function RecordMemory({ owner }: { owner?: string }) {
  const { active, write, go } = useApp()
  const [id, setId] = useState(owner ?? active[0]?.id ?? '')
  const [body, setBody] = useState('')
  return (
    <form
      onSubmit={(e) => {
        e.preventDefault()
        void write({ op: 'add_memory', assistantId: id, body: body.trim() }, '已保留记忆', () =>
          go({ name: 'memories', owner: id }),
        )
      }}
    >
      <h2>新增记忆</h2>
      <label>
        所属助手
        <select value={id} onChange={(e) => setId(e.target.value)}>
          {active.map((a) => (
            <option key={a.id} value={a.id}>
              {describe(a)}
            </option>
          ))}
        </select>
      </label>
      <label>
        记忆内容
        <textarea
          required
          rows={5}
          placeholder="例如，整理笔记时优先使用简体中文。"
          value={body}
          onChange={(e) => setBody(e.target.value)}
        />
      </label>
      <small>确认后，该助手可在后续 Responses 请求中使用这条记忆。请勿填写密钥等敏感信息。</small>
      <Submit label="确认保留" disabled={!body.trim() || !active.some((a) => a.id === id)} />
    </form>
  )
}

function Settings() {
  const { snapshot, write, busy, offline, updater } = useApp()
  return (
    <>
      <h2 id="settings-title">运行设置</h2>
      <dl>
        <dt>本机后台</dt>
        <dd>{offline ? '连接已断开' : snapshot.workerRunning ? '运行中' : '已停止'}</dd>
        <dt>系统凭证库</dt>
        <dd>{snapshot.keychainSupported ? '平台支持，使用时验证访问权限' : '不支持'}</dd>
        <dt>登录时启动</dt>
        <dd>{snapshot.autostart === null ? '状态不可用' : snapshot.autostart ? '已开启' : '已关闭'}</dd>
      </dl>
      <p>关闭窗口后，后台会继续运行。可从托盘或再次打开应用恢复窗口。退出应用、关机或休眠会暂停待命。</p>
      {snapshot.autostart !== null && (
        <button
          className="outline"
          disabled={busy}
          onClick={() => void write({ op: 'set_autostart', enabled: !snapshot.autostart }, '启动设置已更新')}
        >
          {snapshot.autostart ? '关闭' : '开启'}登录时启动
        </button>
      )}
      <UpdateSettings updater={updater} blocked={busy} />
    </>
  )
}

function Body({ modal }: { modal: Modal }) {
  const { write, byId } = useApp()
  switch (modal.name) {
    case 'create':
      return <Create parent={modal.parent} />
    case 'send':
      return <Send item={modal} />
    case 'interactive':
      return <Interactive initial={modal.backend} />
    case 'settings':
      return <Settings />
    case 'record':
      return <RecordMemory owner={modal.owner} />
    case 'profile':
    case 'service': {
      const a = byId.get(modal.id)
      if (!a || a.deletedAt !== null) return <p>此助手已删除。</p>
      return modal.name === 'profile' ? <Profile a={a} /> : <ServiceForm a={a} />
    }
    case 'confirm':
      return (
        <form
          onSubmit={(e) => {
            e.preventDefault()
            void write(modal.command, '操作已完成', modal.then)
          }}
        >
          <h2>{modal.title}</h2>
          <p className="copy">{modal.detail}</p>
          <Submit label={modal.label} danger={modal.danger} />
        </form>
      )
  }
}

export function Dialogs({ modal }: { modal: Modal }) {
  const { show, error, offline } = useApp()
  const dialog = useRef<HTMLDialogElement>(null)
  // Close before unmount so the browser can return focus to the trigger.
  useLayoutEffect(() => {
    const node = dialog.current!
    node.showModal()
    node
      .querySelector<HTMLElement>(
        'input[type=radio]:checked,input:not([type=checkbox]):not([type=radio]),textarea,select',
      )
      ?.focus()
    return () => node.close()
  }, [])
  useEffect(() => {
    if (error) dialog.current?.querySelector('[role=alert]')?.scrollIntoView({ block: 'nearest' })
  }, [error])
  return (
    <dialog
      className={modal.name === 'interactive' ? 'terminal-dialog' : undefined}
      aria-labelledby={
        modal.name === 'interactive' ? 'terminal-title' : modal.name === 'settings' ? 'settings-title' : undefined
      }
      ref={dialog}
      onCancel={(e) => {
        e.preventDefault()
        show(null)
      }}
    >
      <button className="icon close" aria-label="关闭" onClick={() => show(null)}>
        <X size={20} />
      </button>
      <Body modal={modal} />
      {(error || offline) && (
        <div role="alert" className="warning">
          <AlertCircle size={16} />
          {error || offline}
        </div>
      )}
    </dialog>
  )
}
