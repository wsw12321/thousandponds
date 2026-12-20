import { browser, dispatch } from './transport'
import { ArrowLeft, Link2, LockKeyhole, Pencil, Plus, RefreshCw, Server, Star, Trash2 } from 'lucide-react'
import { useRef, useState, type FormEvent } from 'react'
import { codexNames, protocols, type Binding, type Command, type Protocol, type Provider, type Service } from './ipc'
import { Empty, PageTitle } from './shared'
import { Select } from './select'
import { useApp } from './state'

const noKeychain = '无法使用系统凭证库。Linux 用户请前往「全局设置」→「运行设置」检查凭证库。'

function LegacyConnectNotice({ provider }: { provider: Provider }) {
  // preview.9 did not distinguish Connect from manually configured providers.
  if (provider.protocol !== 'openai' || provider.url !== 'https://codex.water555.com/v1/responses') return null
  return (
    <p className="warning">
      若此项来自 preview.9 的「一键接入百川阁」，请在{browser && '原桌面版的'}供应商设置中重新授权，用新名称保存后手动切换助手和默认供应商。
      千潭阁不会自动将旧密钥转发到 ai.water555.com。
    </p>
  )
}

function ProviderCard({ provider }: { provider: Provider }) {
  const { active, serviceOf, busy, show, write, snapshot } = useApp()
  const { id, name, url, protocol, models, customModels, defaultModel, isDefault } = provider
  const owners = active.filter((a) => serviceOf(a)?.providerId === id)
  const names = owners.map((a) => a.name).join('、')
  const fallback = isDefault && snapshot.providers.some((p) => p.id !== id)
  return (
    <article className="panel provider-card" data-default={isDefault}>
      <div className="row">
        <span className="provider-icon"><Server size={20} /></span>
        <div className="grow">
          <div className="row">
            <h2 className="cut" title={name}>{name}</h2>
            {isDefault && <span className="badge retained">默认供应商</span>}
          </div>
          <small>{protocols[protocol]}</small>
        </div>
      </div>
      <dl>
        <dt>服务地址</dt>
        <dd>{url}</dd>
        <dt>默认模型</dt>
        <dd>{defaultModel}</dd>
        <dt>模型库</dt>
        <dd>已获取 {models.length} 个 · 自定义 {customModels.length} 个</dd>
        <dt>使用中</dt>
        <dd className="cut" title={names}>
          {owners.length} 位助手{owners.length > 0 && ' · ' + names}
        </dd>
      </dl>
      <LegacyConnectNotice provider={provider} />
      {(!browser || !isDefault) && (
        <div className="row actions">
          {!isDefault && (
            <button
              className="text"
              disabled={busy}
              onClick={() => void write({ op: 'set_default_provider', id }, '已更新默认供应商')}
            >
              <Star size={15} />设为默认供应商
            </button>
          )}
          {!browser && (
            <>
              <button className="text push" onClick={() => show({ name: 'provider', id })}>
                <Pencil size={15} />编辑
              </button>
              <button
                className="text red"
                disabled={busy || !!owners.length}
                title={owners.length ? '请先为使用此供应商的助手切换或解除绑定' : undefined}
                onClick={() => show({
                  name: 'confirm',
                  title: '删除供应商',
                  label: '确认删除',
                  detail: `将移除「${name}」的模型列表和 API Key。历史任务仍可查看。${fallback ? '其余供应商中最早添加的一位将成为默认供应商。' : ''}`,
                  command: { op: 'delete_provider', id },
                  danger: true,
                })}
              >
                <Trash2 size={15} />删除
              </button>
            </>
          )}
        </div>
      )}
    </article>
  )
}

export function ProviderPage() {
  const { snapshot: { providers, keychainSupported }, show, busy } = useApp()
  return (
    <div className="page providers">
      <button className="text back-settings" onClick={() => show({ name: 'settings' })}>
        <ArrowLeft size={15} />返回全局设置
      </button>
      <PageTitle title="供应商设置" subtitle="新助手预选默认供应商的默认模型。修改默认项不会改变已有助手的选择。">
        {!browser && (
          <>
            <button className="outline" disabled={busy || !keychainSupported} onClick={() => show({ name: 'connect' })}>
              <Link2 size={16} />一键接入百川阁
            </button>
            <button className="primary" onClick={() => show({ name: 'provider' })}>
              <Plus size={16} />添加供应商
            </button>
          </>
        )}
      </PageTitle>
      {browser ? (
        <p className="box">
          网页可选择已有供应商、绑定模型和更改默认项。新增供应商请先停止本地执行端，再运行
          <code>thousandponds-executor --add-provider</code>，按终端提示输入密钥。
          编辑、删除或一键接入百川阁请在停止执行端后使用原桌面版。
        </p>
      ) : !keychainSupported && <p className="warning">{noKeychain}</p>}
      {providers.length ? (
        <div className="provider-list">
          {providers.map((provider) => <ProviderCard key={provider.id} provider={provider} />)}
        </div>
      ) : (
        <div className="panel">
          <Empty text="还没有供应商。添加首个供应商后，即可在各个水系中为助手选择模型。">
            {browser
              ? <p>需可用的系统凭证库。Linux 还需安装 libsecret-tools 并解锁当前会话的 Secret Service。</p>
              : <p>可通过百川阁接入，也可手动填写服务地址与模型。</p>}
          </Empty>
        </div>
      )}
    </div>
  )
}

function modelOptions({ models, customModels }: Pick<Provider, 'models' | 'customModels'>) {
  return [
    ...models.map((value) => ({ value, label: value, group: '供应商返回' })),
    ...customModels.map((value) => ({ value, label: value, group: '自定义模型' })),
  ]
}

export function ProviderForm({ provider }: { provider?: Provider }) {
  const { snapshot, active, serviceOf, show, write, busy } = useApp()
  const [protocol, selectProtocol] = useState<Protocol>(provider?.protocol ?? 'openai')
  const [name, setName] = useState(provider?.name ?? '')
  const [url, setUrl] = useState(provider?.url ?? '')
  const [models, setModels] = useState(provider?.models ?? [])
  const [custom, setCustom] = useState(provider?.customModels.join('\n') ?? '')
  const [selected, select] = useState(provider?.defaultModel ?? '')
  const [isDefault, setDefault] = useState(provider?.isDefault ?? !snapshot.providers.length)
  const [loading, setLoading] = useState(false)
  const [failure, setFailure] = useState('')
  const [newKey, setNewKey] = useState(false)
  const [retryKey, setRetryKey] = useState(false)
  // Keep the key in the password control until save. Never put it in React state or storage.
  const secret = useRef<HTMLInputElement>(null)
  const id = provider?.id ?? null
  const changed = url.trim() !== provider?.url || protocol !== provider?.protocol
  const needsKey = changed || retryKey
  const discovered = new Set(models)
  const customModels = [...new Set(custom.split(/[\n,，]/).map((s) => s.trim()).filter(Boolean))]
    .filter((model) => !discovered.has(model))
  const invalid = customModels.length > 2048 || customModels.some((model) =>
    Array.from(model).length > 128 || /[\s\p{Cc}]/u.test(model))
  const available = new Set([...models, ...customModels])
  const defaultModel = available.has(selected) ? selected : models[0] ?? customModels[0] ?? ''
  const bound = provider ? active.map(serviceOf).filter((s) => s?.providerId === id) : []
  const missing = [...new Set(bound.flatMap((s) => s && !available.has(s.model) ? [s.model] : []))]
  const canFetch = !busy && !loading && !!url.trim() && (!needsKey || newKey)
  const canSave = canFetch && !!name.trim() && !invalid && !!defaultModel && !missing.length && snapshot.keychainSupported

  function resetConnection() {
    secret.current!.value = ''
    setNewKey(false)
    setRetryKey(false)
    setModels([])
    setFailure('')
  }

  async function fetchModels() {
    const key = secret.current!
    if (!canFetch || !key.reportValidity()) return
    const request: Command = { op: 'fetch_models', id, protocol, url: url.trim(), apiKey: key.value }
    setLoading(true)
    setFailure('')
    try {
      const reply = await dispatch(request)
      if (!reply.ok) setFailure(reply.error)
      else if ('models' in reply) {
        setModels(reply.models)
        if (!reply.models.length) setFailure('供应商未返回模型，可以手动添加。')
      } else throw Error()
    } catch {
      setFailure('未收到模型列表，请检查连接后重试，或手动添加。')
    } finally {
      setLoading(false)
    }
  }

  function save(e: FormEvent<HTMLFormElement>) {
    e.preventDefault()
    if (!canSave) return
    const key = secret.current!
    const apiKey = key.value
    key.value = ''
    setNewKey(false)
    // Never resubmit a replacement key's catalog using the old key after a failed save.
    setRetryKey(!!apiKey)
    setFailure('')
    void write({
      op: 'save_provider', id, name: name.trim(), protocol, url: url.trim(), apiKey,
      models, customModels, defaultModel, isDefault,
    }, '供应商已保存')
  }

  return (
    <form onSubmit={save} className="provider-form" autoComplete="off">
      <h2 id="provider-title">{provider ? '编辑供应商' : '添加供应商'}</h2>
      <div className="provider-fields">
        <label>
          协议
          <Select
            label="协议" disabled={busy || loading} value={protocol}
            options={Object.entries(protocols).map(([value, label]) => ({ value, label }))}
            onChange={(value) => {
              selectProtocol(value as Protocol)
              setUrl('')
              resetConnection()
            }}
          />
        </label>
        <label>
          供应商名称
          <input required maxLength={80} value={name} onChange={(e) => setName(e.target.value)} placeholder="填写便于识别的名称" />
        </label>
      </div>
      <label>
        服务 URL
        <input
          type="url"
          required
          disabled={busy || loading}
          spellCheck={false}
          placeholder={protocol === 'claude' ? 'https://api.anthropic.com/v1' : 'https://api.openai.com/v1'}
          value={url}
          onChange={(e) => {
            setUrl(e.target.value)
            resetConnection()
          }}
        />
      </label>
      <small>
        {protocol === 'openai'
          ? codexNames[snapshot.codexSource] + ' 直连 HTTPS 服务，地址可填到 /v1 或 /v1/responses。'
          : '填写 HTTPS 基础地址或完整端点。'}
        获取模型时会向该供应商发送密钥。
      </small>
      <div className="row provider-key">
        <label className="grow">
          API Key
          <input
            ref={secret}
            type="password"
            autoComplete="new-password"
            spellCheck={false}
            autoCapitalize="none"
            placeholder={retryKey ? '请重新输入 API Key' : changed ? '输入 API Key' : '留空沿用已保存的密钥'}
            required={needsKey}
            disabled={busy || loading}
            onInput={(e) => {
              setNewKey(!!e.currentTarget.value)
              setRetryKey(false)
              setFailure('')
              setModels(!e.currentTarget.value && !changed ? provider!.models : [])
            }}
          />
        </label>
        <button
          type="button"
          className="outline"
          disabled={!canFetch}
          onClick={() => void fetchModels()}
        >
          <RefreshCw size={15} />{loading ? '获取中…' : '获取模型'}
        </button>
      </div>
      {failure && <p className="warning" role="alert">{failure}</p>}
      <small role="status">
        {models.length ? `已获取 ${models.length} 个模型，可在默认模型列表中查看。` : '可获取模型列表，或直接填写自定义模型。'}
      </small>
      <label>
        自定义模型
        <textarea
          rows={2}
          value={custom}
          onChange={(e) => setCustom(e.target.value)}
          placeholder="输入模型 ID，每行一个或用逗号分隔"
          spellCheck={false}
        />
      </label>
      <small className="caution">自定义模型不一定可用，请确认供应商支持该模型且当前密钥有权访问。</small>
      {invalid && (
        <p className="warning">最多添加 2048 个自定义模型。每个模型 ID 不能超过 128 个字符，不能含空格或控制符。</p>
      )}
      {missing.length > 0 && (
        <p className="warning">已有助手正在使用以下模型，请重新获取、手动补充或先为助手切换模型。{missing.join('、')}</p>
      )}
      <div className="row provider-default">
        <label className="grow">
          默认模型
          <Select
            label="默认模型" searchable required disabled={!available.size || busy || loading}
            value={defaultModel} onChange={select}
            options={available.size ? modelOptions({ models, customModels }) : [{ value: '', label: '请先获取或输入模型' }]}
          />
        </label>
        <label className="check">
          <input
            type="checkbox"
            checked={isDefault}
            disabled={!snapshot.providers.length || provider?.isDefault}
            onChange={(e) => setDefault(e.target.checked)}
          />
          设为默认供应商
        </label>
      </div>
      {bound.length > 0 && (changed || newKey) && (
        <p className="warning">修改协议、地址或密钥将影响 {bound.length} 位助手。请先结束相关任务，保存后需开启新会话。</p>
      )}
      {!snapshot.keychainSupported && <p className="warning">{noKeychain}</p>}
      <footer>
        <small className="grow"><LockKeyhole size={13} />密钥由系统凭证库存储。</small>
        <button type="button" className="outline" onClick={() => show(null)}>取消</button>
        <button type="submit" className="primary" disabled={!canSave}>
          保存供应商
        </button>
      </footer>
    </form>
  )
}

export function useBinding(current?: Service) {
  const { snapshot: { providers }, preferences } = useApp()
  const initial = providers.find((p) => p.id === current?.providerId) ?? providers.find((p) => p.isDefault)
  const [binding, setBinding] = useState<Binding | null>(() => initial ? {
    providerId: initial.id,
    model: current?.providerId ? current.model : initial.defaultModel,
    allowDelegation: current?.allowDelegation ?? preferences.defaultDelegation,
  } : null)
  const provider = providers.find((p) => p.id === binding?.providerId)
  const valid = !!provider && !!binding && [...provider.models, ...provider.customModels].includes(binding.model)
  return { binding, setBinding, valid, provider }
}

export function ProviderChoice({ binding, setBinding, provider, valid }: ReturnType<typeof useBinding>) {
  const { snapshot, go } = useApp()
  if (!provider || !binding) {
    return (
      <div className="box">
        <p>请{browser ? '在本机执行端' : '在全局'}添加供应商，之后即可为助手选择模型。</p>
        <button type="button" className="text" onClick={() => go({ name: 'providers' })}>前往供应商设置</button>
      </div>
    )
  }
  return (
    <>
      <div className="provider-fields">
        <label>
          供应商
          <Select
            label="供应商" value={binding.providerId}
            onChange={(value) => {
              const next = snapshot.providers.find((p) => p.id === value)
              if (next) setBinding({ ...binding, providerId: next.id, model: next.defaultModel })
            }}
            options={snapshot.providers.map((p) => ({ value: p.id, label: p.name + (p.isDefault ? '（默认）' : '') }))}
          />
        </label>
        <label>
          模型
          <Select
            label="模型" searchable value={binding.model} onChange={(model) => setBinding({ ...binding, model })}
            options={[
              ...(valid ? [] : [{ value: binding.model, label: '模型已移除，请重新选择', disabled: true }]),
              ...modelOptions(provider),
            ]}
          />
        </label>
      </div>
      <small>{protocols[provider.protocol]} · {provider.url}</small>
      <LegacyConnectNotice provider={provider} />
      {provider.customModels.includes(binding.model) && (
        <small className="caution">自定义模型不一定可用，请确认供应商支持该模型。</small>
      )}
      <label className="check">
        <input
          type="checkbox"
          checked={binding.allowDelegation}
          onChange={(e) => setBinding({ ...binding, allowDelegation: e.target.checked })}
        />
        授权助手管理下级并分派任务
      </label>
      {binding.allowDelegation && (
        <small>
          同水系内选择相同供应商、模型和授权的助手会共用服务版本。助手可创建支流、向同版本下级分派任务及删除未受保护的下级。协作可能产生多次计费。
        </small>
      )}
    </>
  )
}
