# 三款本机 CLI 的单次调用

本文仅适用于手动选择的本机单次文本任务。默认助手通过[内置 Codex](内置Codex助手.md) 执行。Windows 缺少该入口依赖的 Unix 隔离机制，桌面不提供这个选项，后台也拒绝这类请求。Windows 的三款原版程序安装位置见 [Windows 实机清单](Windows实机清单.md)。本人开发项目请使用[原版交互入口](交互式CLI使用与验收.md)，可选择原生登录或独立 API。

用户在任务窗口选择工具、助手和准确的模型 ID，确认发送文本、计费来源与本次专用 API Key。仅限个人生产力和本人有权处理的材料。点击发送或使用发送快捷键即授权本次文本，发送时无需另行确认。程序新建空工作目录，不读现有项目、历史会话或记忆，不接受自定义命令、参数、工作区、网关地址或模型发起的 CLI 请求。

| 本机原生程序 | 对接的官方 API | 成功还需检查 |
| --- | --- | --- |
| [Codex 0.178.0](Codex接入验证.md) | OpenAI `POST https://api.openai.com/v1/responses` | thread.started、turn.started、单个最终 agent_message、turn.completed 和用量。区分非致命警告和顶层错误。 |
| [Claude Code 2.1.351](Claude接入验证.md) | Anthropic `POST https://api.anthropic.com/v1/messages?beta=true` | 同一会话，初始化声明沙箱启用、工具与 MCP 为空、凭证来源正确，唯一成功结果、正常结束且无拒绝。 |
| [OpenCode 2.6.1](OpenCode接入验证.md) | OpenAI `POST https://api.openai.com/v1/chat/completions` | 同一会话与消息的单次 step_start、text、step_finish，正常 stop。须确认 standalone 私有服务退出。 |

模型 ID 要与实际响应一致。模型别名如果被服务解析成另一个 ID，本次会失败且可能已计费。首版不借用订阅、Responses 服务凭证、OAuth 登录或用户的既有 CLI 配置。只执行精确匹配的原生程序。Rust [程序选择和模板](../../crates/runtime/src/cli/command.rs) 固定了各版本 SHA-256，支持 Linux x86_64 及 macOS 两种架构的特定分发包。搜索常见系统位置、用户安装目录、PATH 和 npm 平台依赖，跳过脚本包装器。Mac 还须通过系统 codesign 严格签名、应用 ID 与团队校验。找不到兼容构建时显示失败，不能切换工具或放开权限。

## 一次请求的生命周期

1. [授权表](../../crates/runtime/src/cli.rs)与本地任务 ID、执行助手、工具和任务文本摘要绑定。一次性授权在内存中最多可排队 5 分钟，最多 32 个待领。领取即消费。任务与文本结果按本地任务的留存规则保存。数据库不会保存本次专用密钥。
2. [进程管理器](../../crates/runtime/src/cli/process.rs)使用私有临时根、空环境、专用 HOME、缓存和配置，固定参数，以 stdin 传入最多 32 KiB 的文本。程序和参数不能由模型决定。CLI 可自动加入工具自身的系统说明，转发时去除本机识别性元数据和已知的临时根路径。保留官方权限控制，禁用命令、插件与工具，拒绝不兼容的受管设置。
3. [本机中继](../../crates/runtime/src/cli/relay.rs)只监听 127.0.0.1 临时端口，每次使用独立的 256 位随机令牌。CLI 不持有真实密钥。核对 Host、路径、令牌、模型、消息和工具声明，拒绝浏览器跨站请求。OpenCode 的三种本机模型发现由中继返回 404。最多一次上游 POST，不跟随跳转、不继承代理、不重试、不转发客户端自选头。实际用量和费用以服务商为准。
4. [协议转换](../../crates/runtime/src/cli/protocol.rs)只向固定官方端点提交非流式文本请求，最多 4096 个输出 token。检查模型、响应类型、完整终态、非工具文本和实际用量后，按原生 CLI 预期转换为本机 SSE。上游工具请求、混合输出、缺失用量和错误体均不传给 CLI。最终文本必须与 CLI 成功回报一致。程序退出码 0 只是条件之一。
5. HTTP 正文和每路进程输出上限分别为 1 MiB，stdout 每行不超过 256 KiB，结果不超过 64 KiB。上游时限 60 秒，本机 CLI 运行时限 90 秒。取消时撤销执行令牌，停止转发和本次进程组。Linux 用直接子进程、程序路径、参数和 pidfd 跟踪 OpenCode 独立服务。Mac 用 libproc 识别直接子进程并等候其管道关闭后退出。无法确认资源回收时报告中断。重启只清理应用专有目录内符合调用命名的临时目录，不重跑未决请求。

## 复核命令与边界

常规测试覆盖无授权、未知程序、错误模型、异常响应、秘密回显、跨站请求、无效令牌、篡改文本、错误路径和重放。

```sh
cargo test --locked -p thousandponds-runtime --lib cli::tests
```

下面的实装测试单独运行，需 Linux x86_64 上的 Git、bubblewrap、socat、ps 及三款原生程序。示例把程序安装到一次性 npm 前缀。下载需网络，测试使用固定回环假上游。若 socat 不在系统目录，可用 `PONDS_TEST_SOCAT_DIR` 指向经核验的 socat 所在目录。测试专用覆盖参数仅在 `cfg(test)` 编译。

```sh
D=$(mktemp -d)
npm install --prefix "$D" --cache "$D/cache" --ignore-scripts --no-audit --no-fund --save-exact \
  @openai/codex@0.178.0 @anthropic-ai/claude-code-linux-x64@2.1.351 @opencode/cli-linux-x64@2.6.1
export PONDS_TEST_CODEX="$D/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex"
export PONDS_TEST_CLAUDE="$D/node_modules/@anthropic-ai/claude-code-linux-x64/claude"
export PONDS_TEST_OPENCODE="$D/node_modules/@opencode/cli-linux-x64/bin/opencode"
cargo test --locked -p thousandponds-runtime --lib cli::tests::installed_clis -- --ignored --nocapture
```

在 Debian 13 x86_64 上，[实装测试](../../crates/runtime/src/cli/tests.rs)通过了三款程序各五个场景，共 15 项。每项从 Rust 提交、SQLite 领取、原生进程和中继走到结果或安全失败，验证正常文本、401 反射假密钥、工具请求、上游超时、已发送后用户取消。另检查拒绝再次消费授权、快照无假密钥及临时目录为空。超时用例单独缩短测试 HTTP 时限。同一轮用 strace 跟踪测试进程与子进程的 connect，观察到 68 次 IP 连接，目标均为 127.0.0.1。此数包含本机发现和测试服务通信。

**仍需验证**　目标 Mac 的平台包仅做了静态摘要和签名信息检查。实际签名校验、沙箱强制效果、脱离进程组的服务回收、受管机器策略、真实官方服务计费、模型可用性和从桌面发出的真实请求均未验收。CLI 的官方沙箱和本机中继约束本次模型调用，不能保证阻断原生程序自身的所有系统行为。未授权真实账号测试，夹具中的模型、用量和文本均为合成数据。
