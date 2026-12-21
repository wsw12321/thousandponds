# 千潭阁桌面 IPC 契约

唯一入口 `invoke<Reply>('dispatch', { request })`。Rust 从一个 JSON 值严格反序列化为内部标签 `op` 的 Request 枚举，拒绝未知字段并将解析失败统一映射为通用提示，避免反射输入。仅打包的本地主窗口 main 有该能力，拒绝远端、新窗口、任意路径、原始 SQL、shell、启动参数、读取密钥和调用者身份。UI 渲染纯文本。测试进程 `cargo run --locked -p thousandponds-runtime --example desktop_fixture` 在临时目录创建 SQLite，覆盖助手业务请求。交互式终端由桌面外壳单独处理，测试夹具不具备启动能力。stdin 每行一个 request（不包 {request}），stdout 每行一个 Reply。退出时清理。仅限测试替身，禁用真实网络、CLI、登录启动和钥匙串。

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
type Preapproval = {writePaths: string[], commands: string[], minutes: number}
type Review = {
  id: ID, kind: 'project'|'question', taskId: ID, treeId: ID, rootId: ID,
  action: string, risk: string, policy: string,
  reviews: {assistantId: ID, advice: string, source: 'assistant'|'policy'}[]
}
type Request =
  | { op: 'update_status' | 'check_update' | 'open_releases' }
  | { op: 'set_update_channel', channel: UpdateChannel }
  | { op: 'install_update', channel: UpdateChannel, version: string, authorized: true }
  | { op: 'snapshot' }
  | { op: 'pick_project', previousProjectId?: ID }
  | { op: 'confirm_project_trust' | 'cancel_project_trust', projectId: ID }
  | { op: 'revoke_project_trust', id: ID }
  | { op: 'review_project', id: ID, approved: boolean }
  | { op: 'answer_question', id: ID, answer: string }
  | { op: 'revoke_preapproval', treeId: ID }
  | { op: 'open_interactive', backend: Cli, mode: 'login'|'api', authorized: true } // 仅原生主窗口
  | ({ op: 'create_assistant', parentId: ID|null, name: string, deletable: boolean } & Partial<Binding>)
  | { op: 'start_connect' }
  | { op: 'connect_status' | 'cancel_connect', connectionId: ID }
  | { op: 'save_connect', connectionId: ID, name: string, defaultModel: string }
  | { op: 'fetch_models', id: ID|null, protocol: Protocol, url: string, apiKey: string }
  | ({ op: 'save_provider', id: ID|null, apiKey: string } & Omit<Provider,'id'>)
  | { op: 'set_default_provider'|'delete_provider', id: ID }
  | ({ op: 'bind_provider', assistantId: ID } & Binding)
  | { op: 'set_deletable', id: ID, deletable: boolean }
  | { op: 'delete_assistant', id: ID }
  | { op: 'configure', assistantId: ID, url: string, model: string, apiKey: string, allowDelegation: boolean }
  | { op: 'bind_service', assistantId: ID, serviceId: ID|null }
  | { op: 'submit', assistantId: ID, sessionId: ID|null, prompt: string, serviceId: ID, recursive?: boolean, autonomous?: boolean, codexMode: 'auto_review'|'manual'|'full_access', assistantInteraction: boolean, fullAccessConfirmed?: true, authorized: true, projectId?: ID, projectAuthorized?: true, preapproval?: Preapproval }
  | { op: 'submit_cli', assistantId: ID, backend: Cli, model: string, prompt: string, apiKey: string, authorized: true }
  | { op: 'cancel', taskId: ID }
  | { op: 'retry', taskId: ID }
  | { op: 'add_memory', assistantId: ID, body: string }
  | { op: 'review_memory', id: ID, state: 'retained'|'retired' }
  | { op: 'delete_memory', id: ID }
  | { op: 'set_autostart', enabled: boolean }

type Reply =
  | { ok: true, project: {id: ID, path: string, paths: string[], pendingTrust: string[]} | null }
  | { ok: true, connectionId: ID, redirectOrigin: string } // start_connect
  | { ok: true, connectModels: string[] | null } // connect_status，null 表示等待中
  | { ok: true, models: string[] } // 仅 fetch_models
  | { ok: true, update: UpdateStatus }
  | { ok: true, snapshot: Snapshot } // 仅 snapshot
  | { ok: true, id: ID|null }        // 新建 ID、确认信任的项目选择 ID 或 null
  | { ok: false, error: string }     // 可读中文。IPC 连接中断也可能 reject，不自动补发写操作

type Snapshot = {
  codexSource: 'bundled' | 'local'
  trustedProjects: {id: ID, path: string}[]
  codexProcesses: {
    id: number, taskId: ID, source: 'bundled' | 'local', pid: number|null,
    startedAt: number, endedAt: number|null, exitCode: number|null,
    status: 'starting'|'running'|'succeeded'|'waiting'|'failed'|'interrupted'|'cancelled',
    reason: string|null
  }[]
  providers: Provider[]
  assistants: {id: ID, rootId: ID, parentId: ID|null, creatorId: ID|null, name: string, deletable: boolean, serviceId: ID|null, createdAt: number, deletedAt: number|null}[]
  services: {id: ID, providerId: ID|null, protocol: Protocol, rootId: ID, url: string, model: string, allowDelegation: boolean, configured: boolean, createdAt: number}[]
  sessions: {id: ID, assistantId: ID, serviceId: ID, createdAt: number}[]
  projectApprovals: (Review & {sessionId: ID|null, expiresAt: number, path: string,
                              detail: string, before?: string|null, after?: string})[]
  reviewHistory: (Review & {outcome: string})[]
  preapprovals: {treeId: ID, path: string, writePaths: string[], commands: string[], expiresAt: number}[]
  tasks: {id: ID, project: boolean, autonomous: boolean, codexMode: 'legacy'|'auto_review'|'manual'|'full_access', assistantInteraction: boolean, rootId: ID, assistantId: ID, initiatorId: ID|null, parentId: ID|null, sessionId: ID|null, serviceId: ID|null, backend: 'responses'|Cli, phase: 'standard'|'planning'|'leaf'|'summarizing', prompt: string, status: 'queued'|'running'|'waiting'|'succeeded'|'failed'|'cancelled'|'interrupted', result: string|null, createdAt: number, updatedAt: number}[]
  memories: {id: ID, assistantId: ID, taskId: ID|null, body: string, state: 'pending'|'retained'|'retired', createdAt: number, confirmedAt: number|null}[]
  events: {seq: number, taskId: ID, assistantId: ID, kind: string, detail: string, createdAt: number}[]
  live?: Record<ID, string> // 按任务 ID 返回当前执行中的文本预览
  workerRunning: boolean
  autostart: boolean|null    // null 表示不可查询
  cliTextSupported: boolean // 当前平台能否接受单次 CLI 文本任务，不表示已安装原版程序
  keychainSupported: boolean // 平台支持，锁定或授权失败在实际配置/执行时报错
}
```

- [软件更新](桌面更新.md)由主进程单独处理。自动读取 `update_status` 只获取进程内状态。检查、切换、下载并安装、打开固定发布页都需用户操作。通道切换清除旧候选。安装须匹配已经验签的候选。网络或校验失败会返回 `phase: 'failed'`，非法请求返回 `ok: false`。成功交给 Windows NSIS 或重启 Linux AppImage 后，原进程不再应答。界面不得依赖成功回执或自动补发。主窗口没有 updater 或 opener 插件权限。
- 仅 `availability: 'ready'` 允许检查和安装。Linux 的 `linux_manual` 表示安装方式或架构不支持，提示使用原包管理器或手动升级。`appimage_unavailable` 表示无法确认 AppImage 的运行方式、路径或权限安全。两种情况都保留发布页入口，禁止显示“已是最新版本”。WebView 不接收或指定安装路径、更新地址、公钥或启动参数。
- Windows 主窗口仅允许 WebView2 内置文档 `http://tauri.localhost/` 或其 `index.html`。Windows 原生后端返回 `cliTextSupported: false` 并拒绝单次文本任务 `submit_cli`。此限制不影响 `submit` 使用[内置 Codex 助手](内置Codex助手.md)。
- [交互式 CLI](交互式CLI使用与验收.md)仅由本人点击启动。本次选择或更改工具、模式后均需确认。主进程仅接收上列四个字段。选目录及信任确认由 Rust 调用原生对话框，WebView 不获得文件系统、终端或对话框插件权限。返回 `{ok:true,id:null}` 只表示启动请求已提交。取消或失败不自动重试。明确确认的目录可在 `snapshot.trustedProjects` 查看。服务、密钥、模型、开发内容和结果不经此 IPC，也不产生数据库事件。
- 初始化、写后及窗口恢复时刷新 `snapshot`。窗口可见且有活动进程记录或排队、运行、等待任务时，约每 300 毫秒轮询一次，其他可见时段约每 2.5 秒一次。读请求串行，写操作等待在途读结束。时间戳为 Unix 毫秒，数组顺序及字段含义见[核心接口契约](核心接口契约.md)。
- `codexProcesses` 先列活动记录，再列最近 64 条结束记录。按 `endedAt === null` 判断记录是否仍活动。`waiting` 表示进程已完成分派，任务可在之后恢复。每次尝试的 `id` 在本次后台运行中唯一。侧栏按 `taskId` 查任务的 `assistantId`，只列已有 PID、运行状态或退出码佐证的进程。详情从当前快照读取，刷新时复核记录编号、任务编号与开始时间。事件和审阅只关联到任务。查看进程不发送写请求。
- `snapshot.live` 映射任务 ID 到当前累计的可见输出。前端按任务 ID 替换预览内容，优先显示 `task.result`。工作线程结束本次执行时清理预览，包含挂起等待子任务的情形。任务快速结束或 Chat Completions、Claude Messages 返回普通 JSON 时可能没有中间文本。Responses 直连要求供应商支持 [Codex 原生流式事件](内置Codex助手.md)。工具进度从 `events` 中的 `kind='tool'` 读取，子任务按 `parentId` 关联。预览不作为工具授权或持久化结果。
- 「全局设置」中的发送快捷键和新助手默认管理授权保存在 WebView 本地存储 `thousandponds.preferences.v1`。初始值为 `ctrlToSend=false` 和 `defaultDelegation=true`。这两项偏好无独立 IPC。供应商、登录和更新仍经各自的请求处理。
- [百川阁 Connect](桌面运行说明.md#一键接入百川阁) 只由本人点击启动。`start_connect` 由原生主窗口处理，无参数。Rust 只在系统浏览器打开固定的百川阁授权页。WebView 仅取得本次操作 ID 和用于核对的回环来源，不得指定网关、应用 ID、回调或请求参数。模型列表通过 `connect_status` 获取。领取码、验证值、API Key 和凭证引用均不通过 IPC。
- 一次只允许一个接入请求。随机端口和路径仅监听 IPv4 回环，片段由本地回调页清除并同源提交给 Rust。10 分钟期限包括等待保存。`cancel_connect` 仅取消匹配的请求，关闭主窗口或退出会丢弃未保存的授权。`save_connect` 一次性消费待保存结果，校验所选模型并在系统凭证库写入成功后新增供应商，返回其 ID。原配置不会被替换。失败不自动重试。
- `fetch_models` 仅在用户点击时发起 GET 请求，成功返回去重后的模型 ID。新建时 `id: null`，编辑时传已有供应商 ID。仅当协议和标准化后的端点都不变时，才可传空密钥复用该供应商的凭证。保存前由后端检查默认模型在列表中、所有在用模型仍可选。快照不含密钥和凭证引用。
- `save_provider` 返回供应商 ID。创建助手省略供应商或模型时使用相应默认值。创建或首次绑定模型时，界面按全局偏好预选管理授权并显式传入 `allowDelegation`，用户可取消。兼容旧调用方，`create_assistant` 缺少此字段时宿主仍按 `false` 处理。未配置供应商可先创建未绑定助手。更改全局默认值不影响已有绑定。`bind_provider` 在同水系内按供应商、模型和授权复用活动版本。更换地址、协议或密钥时轮换受影响的服务版本。
- `create_assistant` 返回助手 ID，兼容旧版的 `configure` 返回服务 ID，`submit` 和 `submit_cli` 返回任务 ID，`add_memory` 返回记忆 ID。普通聊天点击「发送」或使用发送快捷键即提交 `authorized: true`，不再逐条弹窗。宿主拒绝缺少标记或标记为假的提交。
- `pick_project` 通过原生多选返回一次性标识、首个实际路径和有序的全部实际路径，取消选择返回 `project: null`。指定 `previousProjectId` 可以追加新一轮原生选择。追加生效后原标识作废。[网页端](本地执行端与网页服务.md#权限和平台)只领取执行端预选的目录，不接受追加参数。
- `pendingTrust` 列出还需本人确认的实际路径。非空时不能提交该选择。用户核对并确认后，`confirm_project_trust` 用本次选择的 `projectId` 复核目标并保存信任，返回同一标识。取消时 `cancel_project_trust` 作废待确认选择，返回 `id: null`。这些请求都不接受路径。
- `snapshot.trustedProjects` 仅列出明确确认的目录。`revoke_project_trust` 使用该列表中的记录 ID，返回 `id: null`。提交时按实际路径组件和目录身份重新核对[目录信任](内置Codex助手.md#目录信任)。撤销不取消已提交的任务。模型工具没有选择、确认或撤销信任的入口。
- 项目提交需同时提供匹配的 `projectId` 和 `projectAuthorized: true`，另需原有的服务授权。缺字段、空值或不匹配直接拒绝。两字段均省略时只允许原有受限聊天。请求不能直接指定项目根目录、任意命令或自定义启动参数。
- `review_project` 仅由主窗口提交一次性审批标识和决定。待处理记录包含执行任务、根目录和操作，写入分别展示原内容与待写内容。取消、应用退出或审批失效后不会执行。实际执行结果见 `kind='project'` 的操作摘要，逐级审阅事件为 `kind='review'`。详见[项目开发](内置Codex助手.md#项目开发)。
- 当前界面显式提交 `codexMode` 和 `assistantInteraction`，默认值为 `auto_review` 和 `true`。Full Access 要求本次选择项目、共享授权和独立的 `fullAccessConfirmed: true`。其他模式不接受该确认字段。旧客户端全部省略三个字段时保留旧行为，不能提交多目录。缺少部分字段、空值、未知模式和显式 `legacy` 均拒绝。
- `submit.preapproval` 仅同本次项目共享授权一起接受。新任务限自动审核、允许助手交互且只选择一个目录。限定真实项目内的相对写入路径、预设离线命令 ID 和 1 到 60 分钟的期限。提供时替代直接写入，过期或撤销后逐项人工审批。`revoke_preapproval` 仅撤销指定提交任务树的额外预授权。
- `submit.autonomous` 默认关闭，每次独立选择。新任务开启时可对已有材料多做一次授权内核对，无法判断仍交给用户。关闭助手交互时跳过代答和协调审阅，操作授权不变。技术问题只经 `answer_question` 回答，空字符串拒绝，其他答复去除首尾空白后为 1 到 2000 字。问题的 `path` 为空字符串，`detail` 为问题正文。
- `projectApprovals` 同时承载两种待办。`rootId` 是水系源泉助手 ID，`treeId` 是原始提交任务 ID，`taskId` 和 `sessionId` 指向实际执行任务及会话。答复只能使用当前单项的完整 `id`。不可用短编号、模型调用编号或任务 ID 代替。过期和重复答复均拒绝。`reviewHistory` 最多保留 64 条内存摘要，不用于恢复或重新批准。
- `submit` 一并发送当前的 `serviceId` 和 `sessionId`，入队事务复核助手、服务版本和会话归属。传 `sessionId: null` 创建新会话，再按返回的任务 ID 查询实际会话 ID。已有任务时可向同一会话追加消息，须等前序任务结束再执行。中断任务阻塞后续消息，用户可重试或取消。已删除助手保留历史身份，历史会话不可跨助手或版本继续。
- 新会话的 `recursive: true` 需要当前服务已授权管理下级。普通任务为 `standard`，递归任务从 `planning` 开始，之后为 `leaf` 或 `summarizing`。已有会话省略 `recursive` 时继承模式。所有分派都有独立 `sessionId`，`initiatorId` 对应分派者，`parentId` 对应上级任务。用户在此会话中提交的后续消息另有任务 ID，发件人为用户且上级为空，入队成功回执不表示正在执行的模型已收到消息。
- 使用 `bind_service` 共用服务时须显式选择同水系的活动版本。旧配置中无人使用的版本会回收凭证。全局供应商凭证则在删除或轮换后回收。
- 登录启动默认不主动注册，需用户切换。关窗隐藏，托盘/再次启动恢复，明确退出终止进程。UI 只显示 worker 实际状态，不声称连续在线时长。
- `fetch_models`、`save_provider`、旧版 `configure` 和 `submit_cli` 接收 `apiKey`，输入使用密码框，不写入日志或浏览器持久化存储。获取模型后密钥暂留在同一密码框，保存时清空。
- `submit_cli` 仅供用户手动选择单次文本工具。发送前须填写模型和本次专用密钥。界面提示可能计费、输入和结果会在本地保留。发送时立即清空密码框，丢失回执也不复用密钥。工具使用固定参数和空临时目录，不读取供应商凭证、记忆或历史。任务被取消或领取时，一次性授权即失效。重启后不会自动重发。
