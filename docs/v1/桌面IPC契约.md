# 千潭阁桌面 IPC 契约

唯一入口 `invoke<Reply>('dispatch', { request })`。Rust 从一个 JSON 值严格反序列化为内部标签 `op` 的 Request 枚举，拒绝未知字段并将解析失败统一映射为通用提示，避免反射输入。仅打包的本地主窗口 main 有该能力，拒绝远端、新窗口、任意路径、原始 SQL、shell、启动参数、读取密钥和调用者身份。UI 渲染纯文本。测试进程 `cargo run --locked -p thousandponds-runtime --example desktop_fixture` 在临时目录创建 SQLite，覆盖助手业务请求。交互式终端由桌面外壳单独处理，测试夹具不具备启动能力。stdin 每行一个 request（不包 {request}），stdout 每行一个 Reply；退出时清理。仅限测试替身，禁用真实网络、CLI、登录启动和钥匙串。

```ts
type ID = string
type Protocol = 'openai' | 'openai_chat' | 'claude'
type Provider = {id: ID, protocol: Protocol, name: string, url: string, models: string[],
                 customModels: string[], defaultModel: string, isDefault: boolean}
type Binding = {providerId: ID, model: string, allowDelegation: boolean}
type Cli = 'codex' | 'claude' | 'opencode'
type UpdateChannel = 'stable' | 'preview'
type UpdateStatus = {
  currentVersion: string
  channel: UpdateChannel
  availability: 'ready' | 'unconfigured' | 'unsupported' | 'not_installed' | 'linux_manual' | 'appimage_unavailable'
  phase: 'idle' | 'checking' | 'available' | 'current' | 'ahead' | 'downloading' | 'installing' | 'failed'
  candidate: { version: string, notes: string, size: number } | null
  downloaded: number
  message: string | null
}
type Request =
  | { op: 'update_status' | 'check_update' | 'open_releases' }
  | { op: 'set_update_channel', channel: UpdateChannel }
  | { op: 'install_update', channel: UpdateChannel, version: string, authorized: true }
  | { op: 'snapshot' }
  | { op: 'open_interactive', backend: Cli, mode: 'login'|'api', authorized: true } // 仅原生主窗口
  | ({ op: 'create_assistant', parentId: ID|null, name: string, deletable: boolean } & Partial<Binding>)
  | { op: 'fetch_models', id: ID|null, protocol: Protocol, url: string, apiKey: string }
  | ({ op: 'save_provider', id: ID|null, apiKey: string } & Omit<Provider,'id'>)
  | { op: 'set_default_provider'|'delete_provider', id: ID }
  | ({ op: 'bind_provider', assistantId: ID } & Binding)
  | { op: 'set_deletable', id: ID, deletable: boolean }
  | { op: 'delete_assistant', id: ID }
  | { op: 'configure', assistantId: ID, url: string, model: string, apiKey: string, allowDelegation: boolean }
  | { op: 'bind_service', assistantId: ID, serviceId: ID|null }
  | { op: 'submit', assistantId: ID, sessionId: ID|null, prompt: string, serviceId: ID, authorized: true }
  | { op: 'submit_cli', assistantId: ID, backend: Cli, model: string, prompt: string, apiKey: string, authorized: true }
  | { op: 'cancel', taskId: ID }
  | { op: 'retry', taskId: ID }
  | { op: 'add_memory', assistantId: ID, body: string }
  | { op: 'review_memory', id: ID, state: 'retained'|'retired' }
  | { op: 'delete_memory', id: ID }
  | { op: 'set_autostart', enabled: boolean }

type Reply =
  | { ok: true, models: string[] } // 仅 fetch_models
  | { ok: true, update: UpdateStatus }
  | { ok: true, snapshot: Snapshot } // 仅 snapshot
  | { ok: true, id: ID|null }        // 写操作返回新建 ID，其他 null
  | { ok: false, error: string }     // 可读中文。IPC 连接中断也可能 reject，不自动补发写操作

type Snapshot = {
  providers: Provider[]
  assistants: {id: ID, rootId: ID, parentId: ID|null, creatorId: ID|null, name: string, deletable: boolean, serviceId: ID|null, createdAt: number, deletedAt: number|null}[]
  services: {id: ID, providerId: ID|null, protocol: Protocol, rootId: ID, url: string, model: string, allowDelegation: boolean, configured: boolean, createdAt: number}[]
  sessions: {id: ID, assistantId: ID, serviceId: ID, createdAt: number}[]
  tasks: {id: ID, rootId: ID, assistantId: ID, initiatorId: ID|null, parentId: ID|null, sessionId: ID|null, serviceId: ID|null, backend: 'responses'|Cli, prompt: string, status: 'queued'|'running'|'waiting'|'succeeded'|'failed'|'cancelled'|'interrupted', result: string|null, createdAt: number, updatedAt: number}[]
  memories: {id: ID, assistantId: ID, taskId: ID|null, body: string, state: 'pending'|'retained'|'retired', createdAt: number, confirmedAt: number|null}[]
  events: {seq: number, taskId: ID, assistantId: ID, kind: string, detail: string, createdAt: number}[]
  workerRunning: boolean
  autostart: boolean|null    // null 表示不可查询
  cliTextSupported: boolean // 当前平台能否接受单次 CLI 文本任务，不表示已安装原版程序
  keychainSupported: boolean // 平台支持，锁定或授权失败在实际配置/执行时报错
}
```

- [软件更新](桌面更新.md)由主进程单独处理。自动读取 `update_status` 只获取进程内状态。检查、切换、下载并安装、打开固定发布页都需用户操作。通道切换清除旧候选。安装须匹配已经验签的候选。网络或校验失败会返回 `phase: 'failed'`，非法请求返回 `ok: false`。成功交给 Windows NSIS 或重启 Linux AppImage 后，原进程不再应答。界面不得依赖成功回执或自动补发。主窗口没有 updater 或 opener 插件权限。
- 仅 `availability: 'ready'` 允许检查和安装。Linux 的 `linux_manual` 表示安装方式或架构不支持，提示使用原包管理器或手动升级。`appimage_unavailable` 表示无法确认 AppImage 的运行方式、路径或权限安全。两种情况都保留发布页入口，禁止显示“已是最新版本”。WebView 不接收或指定安装路径、更新地址、公钥或启动参数。
- Windows 主窗口仅允许 WebView2 内置文档 `http://tauri.localhost/` 或其 `index.html`。Windows 原生后端返回 `cliTextSupported: false` 并拒绝 `submit_cli`，不会因此查找程序或创建任务。
- [交互式 CLI](交互式CLI使用与验收.md)仅由本人点击启动。本次选择或更改工具、模式后均需确认。主进程仅接收上列四个字段。选目录由 Rust 调用原生对话框，WebView 不获得文件系统、终端或对话框插件权限。返回 `{ok:true,id:null}` 只表示启动请求已提交。取消或失败返回非敏感提示，不自动重试。目录、服务、密钥、模型、开发内容和结果不经此 IPC，也不产生数据库事件。
- 初始化、写后及窗口恢复刷新 snapshot。可见时串行轮询，防止旧结果覆盖新状态。时间戳 Unix 毫秒。数组顺序、字段意义见[核心接口契约](核心接口契约.md)。已删除助手保留历史身份。历史会话不可跨助手或版本继续。
- `fetch_models` 仅在用户点击时发起 GET 请求，成功返回去重后的模型 ID。新建时 `id: null`，编辑时传已有供应商 ID。仅当协议和标准化后的端点都不变时，才可传空密钥复用该供应商的凭证。保存前由后端检查默认模型在列表中、所有在用模型仍可选。快照不含密钥和凭证引用。
- `save_provider` 返回供应商 ID。创建助手省略供应商或模型时使用相应默认值，下级管理权限默认关闭。修改全局默认值不影响已有绑定。`bind_provider` 在同水系内按供应商、模型和授权复用活动版本。更换地址、协议或密钥时轮换所有受影响的服务版本。
- 创建助手返回助手 ID，兼容旧版的 configure 返回服务 ID，submit / submit_cli 返回任务 ID，add_memory 返回记忆 ID。通过返回的任务 ID 查 sessionId。供应商请求确认时一并提交用户审阅过的 serviceId，入队事务内再次核验绑定；若此时已切换服务则要求重新确认。服务切换显式选择同水系的活动绑定版本。旧配置中无人使用的版本会回收凭证。全局供应商凭证则在删除或轮换后回收。
- 登录启动默认不主动注册，需用户切换。关窗隐藏，托盘/再次启动恢复，明确退出终止进程。UI 只显示 worker 实际状态，不声称连续在线时长。
- fetch_models、save_provider、旧版 configure 和 submit_cli 接收 apiKey，输入使用 password，不记录日志或浏览器持久化。获取模型后密钥暂留在同一密码框，保存时清空。submit_cli 的用户输入仅限逐次同意的文本。调用前说明工具还可能附带内置指令、临时目录等运行信息，固定工具及参数和新建空临时目录，禁止自动调用、重试和复用供应商凭证/记忆/历史。提交后任务含此次 prompt，须在确认前提示可能计费和本地留存。取消/领取均消耗一次性授权，重启不重发。
