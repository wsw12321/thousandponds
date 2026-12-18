# OpenCode 接入验证

**首版建议**　使用用户本机已安装、版本经核验的 OpenCode v2，逐任务运行一次 `run --standalone --format json`。只接收用户确认的文本，禁用工具、隐式续接和共享服务。过渡到真实服务前，还需验证单次请求限制、密钥隔离、目标机的系统策略和进程回收。以下是接入调研和可重放的测试，尚未交付生产适配器。

## 证据和取舍

2026-12-17 UTC，在 Linux x86_64、Python 3.12.14、Node 24.22.3、npm 11.19.1 环境检查 npm 发布包和源码。实测 `@opencode/cli-linux-x64@2.6.1` 的 `--version` 输出 `opencode v2.6.1`，`run --help` 支持 `--standalone`、`--format json`、`--title`、`--archived`、`--model`。同名旧包 `opencode-linux-x64@1.19.6` 的 `run --help` 缺少 `--standalone`。只将 **2.6.1 这一版** 列入已测集合，不能据此推断其他补丁或平台兼容。对应 [v2.6.1 源码](https://github.com/anomalyco/opencode/tree/a16cfc2336b4e7a1f9ce2f0f9b218eb35c22a222) 和 [MIT 许可](https://github.com/anomalyco/opencode/blob/v2.6.1/LICENSE)，首版不捆绑分发 CLI。安装入口参考[官方 CLI 命令](https://opencode.ai/docs/cli/commands/)。

| 方案 | 核实的行为 | 对千潭阁的影响 |
| --- | --- | --- |
| 单次 run JSON | 默认发现或启动用户共享服务。加 `--standalone` 后自建随机口令、环回临时端口的私有服务，stdin 传正文，stdout 逐行 JSON。[默认行为](https://opencode.ai/docs/cli/) · [私有服务](https://github.com/anomalyco/opencode/blob/v2.6.1/packages/cli/src/services/standalone.ts) | 生命周期清楚、无额外 SDK。每次启动有开销，工具请求不适合转交人工审批。适合作为首版受限文本入口。 |
| serve + 客户端 | 实测 `serve --stdio --hostname 127.0.0.1 --port 0` 先输出带 `url` 的 JSON，仍开 HTTP 端口。对本次实例的 `GET /api/info` 无鉴权返回 401，正确 Basic 返回 200。关闭 stdin 后退出。官方 [API](https://opencode.ai/docs/build/api) 含会话、事件、权限、文件、终端等能力。 | 若将来需要常驻会话、交互审批，可由后端独占并校验随机端口、鉴权、事件来源和中断。不得把端口、口令或通用转发暴露给 WebView。 |
| 嵌入 SDK | [官方 SDK](https://opencode.ai/docs/build/sdk/) 的 `@opencode/sdk` 在宿主内组装服务，调用经过内存路由，和连接外部进程的 `@opencode/client` 分开。 | 适合已有兼容 JS 服务的项目。当前 Rust 宿主需额外处理 JS 运行时、插件和资源生命期。本次只审阅资料，未运行 SDK。 |
| ACP v1 | 实测 `opencode acp` 自带私有服务，stdio JSON-RPC 完成 initialize、session/new、session/prompt、session/cancel，返回 cancelled，关闭 stdin 后退出。[官方协议说明](https://opencode.ai/docs/cli/acp/) · [实现](https://github.com/anomalyco/opencode/blob/v2.6.1/packages/cli/src/commands/handlers/acp.ts) | 适合有在场用户的交互模式。一次提示观察到两次 POST，其中一次为标题生成。需另行控制费用、权限和会话重放。详见 [三种 ACP 入口对照](ACP接入验证.md)。 |

对成熟项目做了两处源码对照。Vibe Kanban 的 [Rust 执行器](https://github.com/BloopAI/vibe-kanban/blob/09576b3e6589abe3ee11d090fc1abd506bc39272/crates/executors/src/executors/opencode.rs#L92-L161) 与 [会话驱动](https://github.com/BloopAI/vibe-kanban/blob/09576b3e6589abe3ee11d090fc1abd506bc39272/crates/executors/src/executors/opencode/sdk.rs#L261-L393) 分离启动、就绪、鉴权、事件、审批和中断。可借鉴其生命周期管理。其代码针对旧版 `opencode-ai@1.4.7`，动态安装、监听提示文本和旧 API 路径不能直接用于 v2。[Apache-2.0 许可](https://github.com/BloopAI/vibe-kanban/blob/09576b3e6589abe3ee11d090fc1abd506bc39272/LICENSE)。Zed 的 [ACP 客户端](https://github.com/zed-industries/zed/blob/729ff577c89b4a54253cd8cde5fa253e7a0c6c88/crates/agent_servers/src/acp.rs#L1102-L1157) 将权限请求绑定线程，取消时撤销未完成的审批并向对端回报。参考这一行为，未复用其 [GPL-3.0-or-later 模块](https://github.com/zed-industries/zed/blob/729ff577c89b4a54253cd8cde5fa253e7a0c6c88/crates/agent_servers/Cargo.toml)。

## 无账号复现

在无用户资料、无系统级 OpenCode 配置的临时 Linux x64 测试机上，从仓库根目录运行。需要支持 pidfd 的 Linux、procps、Python 3.11+、npm、tar。以下命令仅下载固定平台包到临时目录，探针检查实际可执行文件的 SHA-256 后才会启动，没有安装脚本或全局设置变更。

```sh
D=$(mktemp -d)
npm pack --ignore-scripts --pack-destination "$D" @opencode/cli-linux-x64@2.6.1
tar -xzf "$D/opencode-cli-linux-x64-2.6.1.tgz" -C "$D"
python3 -I research/opencode/probe.py "$D/package/bin/opencode"
```

[探针源码](../../research/opencode/probe.py) 每组创建独立 HOME、XDG 各目录、SQLite、临时目录和测试工作区。只有续接与新建对照组共用该组的临时数据库。固定路径以外不解析可执行文件，不读取账户或已有 API Key。假网关只监听 127.0.0.1 的随机端口，检查随机假令牌和模型名，按用例返回 SSE、401、429 或挂起响应。测试使用 OpenCode 的 OpenAI-compatible 提供商，观察到 `/v1/chat/completions`，**不能用它证明 Responses 接口已通过验收**。

独立复核可在上述 Python 命令前加 `strace -f -e trace=connect,bind,getsockname -o "$D/network.log"`。本次复核的 IPv4 连接只有 127.0.0.1，12 个目标端口与本次监听端口吻合。探针使用配置和地址覆盖，未建立操作系统级网络隔离。该结果限于当前版本、机器与测试输入。下载包解压目录由试验者保管，探针自动回收每组的临时资料。

| 实测场景 | 观察结果 | 必须检查的条件 |
| --- | --- | --- |
| success | exit 0，1 次 POST，见[成功事件](../../research/opencode/samples/success.jsonl) | stdin 中文与类似开关的文本保持原文。请求未提供工具，损坏的项目配置和 AGENTS.md 标记未进入请求。 |
| resume / fresh | 同一临时资料内显式 `--session` 恢复 ID 和首条用户消息。省略该参数生成新 ID，模型输入没有旧消息。各 1 次 POST。 | `--archived` 仍留本机历史。私有服务也会使用磁盘数据库。 |
| denied | 假服务发起对合成文件的 read，返回 [tool_use 错误](../../research/opencode/samples/denied.jsonl)，文件标记没有外发。随后又有 1 次 POST，最终 exit 0。 | 工具拒绝后仍可得到成功退出码。单次文本适配器必须在工具事件出现时失败。 |
| auth | 假服务在 401 中回显假令牌。exit 1，出现 [provider.auth](../../research/opencode/samples/auth.jsonl)。stdout、临时 SQLite 和 OpenCode 日志均含假令牌。 | 只过滤前端或 stdout 无法保护底层文件。 |
| retry | 首次返回 429，出现 [retry](../../research/opencode/samples/retry.jsonl)，attempt 为 2。CLI 再发一次 POST 后 exit 0。 | 启动一次进程不能保证模型只收一次请求。 |
| cancel / timeout / crash | 假网关收到 POST 后挂起。SIGINT 退出 130，等 250 ms 后发 SIGTERM 退出 143，直接 SIGKILL 观察到 Python 返回 -9。 | 独立跟踪私有服务进程，在 6 秒观察窗内退出。250 ms 仅是夹具等待值。无法由此推断服务方撤销了请求。 |
| serve / acp | 前述鉴权与取消流程均通过，退出码 0。serve 无模型请求，ACP 本次有 2 次。 | ACP 协商成功、取消及私有服务停止各自验收。 |

上述 JSONL 采自二进制的 stdout。样例统一替换动态 ID，时间折算为相对首事件的毫秒，假密钥改为 `[redacted]`。其中 token 数量由夹具提供，cost 为 0 不构成真实账单依据。

## 首版接入约束

1. **授权与执行**　用户确认本次助手、任务、程序、发送正文、服务、模型和费用范围。后端校验固定程序来源、版本和能力，消费一次性授权。保持受控临时工作目录，以参数数组启动，无 shell。探针实际命令为 `opencode run --standalone --format json --model fixture/test --title offline --archived`。正文只走 stdin 并关闭写端。显式标题避免以正文作标题或触发自动命名。禁止用户文本或模型改变参数、指定 server、自动批准、附带文件、启动工作树或续接任意会话。缺少能力时提示不可用，不回退到共享服务、旧版或其他模型。
2. **权限与目录**　采用 v2 的 `permissions` 全拒绝和 `policies` 的 `tool.use` 硬拒绝，同时限制 provider、integration、MCP、skill、plugin 和 websearch。非交互模式默认拒绝需询问的操作，不能据此假设其他操作也均被禁止。使用全新环境白名单，禁用项目配置、Claude 配置、远端模型目录更新与自动升级。检查系统目录和 macOS 受管配置，遇冲突停用此通道，不绕过管理策略。配置不能代替文件和网络沙箱。[权限](https://opencode.ai/docs/permissions/) · [策略](https://opencode.ai/docs/policies/) · [配置来源](https://opencode.ai/docs/config/) · [指令文件](https://opencode.ai/docs/instructions/) · [交互处理](https://github.com/anomalyco/opencode/blob/v2.6.1/packages/cli/src/run/noninteractive.ts)
3. **网络与凭证**　首次仅限制 provider 并关闭模型目录更新时，仍观察到对本机 1234、11434、8000 端口的发现尝试。最终脚本把 LM Studio、Ollama、vLLM 各自的 `settings.baseURL` 定向到受控测试端点并拒绝相关 GET。详见[本地模型发现](https://opencode.ai/docs/providers/)。生产建议由千潭阁后端独占短期环回中继，CLI 只持本次临时令牌。真实 Key 留在系统凭证库与后端请求内存。中继验证令牌、路径、上游、模型、请求体和无工具约束，转发前原子消费次数，拒绝重定向、重试、标题生成及越界请求。只向 CLI 返回清洗过的结果和固定错误，不能将上游错误体透传。该中继尚需单独验证，不能只替换 URL 就宣称支持仅提供 Responses 的服务。
4. **结果与观察**　并发限量读取 stdout 与 stderr。以本地 task_id、assistant_id、attempt 绑定单一 sessionID，校验每一行的类型、顺序、messageID 和结束原因。只有完整的 step_start、同一消息非空 text、step_finish(stop)、EOF、exit 0 且没有撤销授权或错误才接受。工具、重试、额外回合、未知事件、截断和超限一律视为异常。允许记录版本、阶段、耗时、状态、受限计数与本地关联 ID。只将已脱敏的最终文本作为任务结果，禁止记录原始事件、提示、目录、stderr、错误 body、口令和工具输入。CLI 历史不导入长期记忆。
5. **取消与恢复**　先关闭中继转发，向本次客户端发送取消信号，限时等待并核实其私有服务结束。实测 `serve --stdio --port 0` 在另一个进程组，仅杀客户端进程组不足以确认回收。探针在 Linux 通过父子关系、可执行文件、固定参数和 pidfd 确认实例，并由 subreaper 负责崩溃后的孤儿回收。超时只能处置本次可验证的实例，严禁按进程名批量终止。进程退出后清理私有目录，宿主崩溃时下次启动检查归属，再处理遗留目录。已发请求结果不明标记中断，旧授权作废。禁止自动重放或按最后会话继续。用户确认后创建新尝试。[私有服务测试](https://github.com/anomalyco/opencode/blob/v2.6.1/packages/cli/test/standalone.test.ts) · [官方进程用例](https://github.com/anomalyco/opencode/blob/v2.6.1/packages/cli/test/run/process.test.ts)

**发布前仍需验证**　macOS 实装二进制与平台隔离、受管配置、真实凭证和费用授权、真实兼容服务、回环中继与超限行为、桌面入口取消和宿主崩溃重启。Linux 假网关结果不能覆盖这些项目。
