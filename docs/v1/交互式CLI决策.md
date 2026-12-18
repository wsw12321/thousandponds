# 从千潭阁打开原版 CLI

基线为 `d48268f`。目标是让本人选择工具、连接方式和有权开发的目录，在原生终端里自行输入、批准和停止。千潭阁的助手、计划任务和消息不会进入该终端，终端也不向它们提供会话、记忆、模型结果或订阅额度。[原有单次文本模式](CLI运行约定.md)有不同的数据流和授权，不作为启动失败的后备。

## 先判断由谁使用账号

| 已核对的原版工具 | 用户保留登录 | 做成产品时的边界 |
| --- | --- | --- |
| [Codex 0.178.0](https://github.com/openai/codex/blob/rust-v0.178.0/LICENSE) · Apache 2.0 | [官方登录](https://developers.openai.com/codex/auth/)支持符合条件的 ChatGPT 计划和按量 API，现有提供方配置也可能改变计费。 | [使用条款](https://openai.com/policies/terms-of-use/)限制共享账号、自动提取等。[App Server](https://learn.chatgpt.com/docs/app-server#auth-endpoints)可提供线程、事件和审批，现有本地开源集成与商业托管权限有别。新应用若要直接使用计划额度，另审 [Sign in with ChatGPT 授权](https://developers.openai.com/siwc/token-sharing-open-source)、[限制](https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations)和[专门条款](https://openai.com/policies/sign-in-with-chatgpt-terms/)。用户另行同意额度授权，身份登录本身不授予额度。禁止收集本机 token、混池或转售。 |
| [Claude Code 2.1.351](https://github.com/anthropics/claude-code/blob/main/LICENSE.md) · 专有 | [原版用户本人登录](https://code.claude.com/docs/en/legal-and-compliance#authentication-and-credential-use)可使用适用计划。按[凭据优先级](https://code.claude.com/docs/en/authentication#authentication-precedence)也可能使用云平台或网关，由本人在原生界面核对。 | 产品运行需复核[商业条款](https://www.anthropic.com/legal/commercial-terms)和[产品接入条件](https://code.claude.com/docs/en/legal-and-compliance#can-customers-offer-claude-code-in-their-products)，保留原版登录选择，用户直接付费。不得接管登录、代理订阅或代用户无人值守操作。[个人条款](https://www.anthropic.com/legal/consumer-terms)、[SDK 授权](https://code.claude.com/docs/en/agent-sdk/overview)和[计划计费说明](https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan)分别约束操作、集成与扣费。某些直接使用的 SDK 调用可用计划额度，不能据此在第三方产品中自动用 Claude.ai 登录。 |
| [OpenCode 2.6.1](https://github.com/anomalyco/opencode/blob/v2.6.1/LICENSE) · MIT | [提供方清单](https://github.com/anomalyco/opencode/blob/v2.6.1/services/site/src/docs/content/providers.mdx)区分 ChatGPT、Copilot 设备授权和 API。[Claude Agent](https://opencode.ai/docs/claude-agent/)通过原版 Claude Code 工作，不能把 Claude 订阅转成 Anthropic API Key。 | [Zen / Go](https://opencode.ai/docs/console/go)有各自模型、额度和余额规则，可能产生额外费用。开源许可不授予提供方账号权限，逐家核对[服务条款](https://opencode.ai/legal/terms-of-service)。[官方 CLI](https://opencode.ai/docs/cli/)默认可能连接共享服务，选用 `--standalone`，仍须单独隔离 API 配置和数据。 |

这些规则和支持的版本会变化。发布前重新确认适用地区、组织策略、席位、商业用途和提供方条件。未经确认不承诺“免费”“一定走订阅”或“通用兼容”。千潭阁不分发原版程序。

## 成熟实现的取舍

- **优先外部原生 TUI**。[Zed Terminal Threads](https://zed.dev/docs/ai/terminal-threads)证明终端与编辑器可独立。这里去掉 shell 初始化命令、提示词注入、转录与自动恢复。[WezTerm start](https://wezterm.org/cli/start.html) 及[直接传参源码](https://github.com/wezterm/wezterm/blob/5046fc22/pty/src/cmdbuilder.rs#L508-L521)、[xterm 的 -e](https://invisible-island.net/xterm/manpage/xterm.html)允许直接指定可执行文件和参数数组。原生终端与本机系统须可信。
- **暂缓嵌入 PTY**。[VS Code](https://github.com/microsoft/vscode/blob/main/package.json) 使用 xterm.js 与 node-pty。Rust 可选 [portable-pty](https://github.com/wezterm/wezterm/blob/main/pty/Cargo.toml)。嵌入层必须接触键盘和屏幕字节，另需防护[终端转义与脚本](https://xtermjs.org/docs/guides/security/)、[会话持久化](https://code.visualstudio.com/docs/terminal/advanced#_persistent-sessions)、[自动注入](https://code.visualstudio.com/docs/terminal/shell-integration#_automatic-script-injection)、剪贴板和焦点。即便关掉日志也增加了凭据接触面。
- **结构化代理独立评审**。[Zed 外接代理](https://zed.dev/docs/ai/external-agents)与[订阅说明](https://zed.dev/docs/ai/use-an-existing-subscription)区分客户端和代理。参见[三个适配器实测](ACP接入验证.md)。Codex 的官方 App Server 与社区 ACP 适配器、Claude 的 Agent SDK 与外部适配器维护主体不同。OpenCode [原生 ACP](https://opencode.ai/docs/cli/acp/#authentication)与 [serve](https://opencode.ai/docs/cli/commands/#serve)支持编程控制。[ACP](https://agentclientprotocol.com/protocol/v1/security)不赋予额外授权或文件隔离。当前无需让宿主接收内容、翻译审批或开放服务。

## 实施契约与审查结论

1. 主窗口每次由用户选择工具、保留登录或独立 API、确认个人授权和原生权限风险，系统原生目录选择器绑定真实目录。只允许已验证的固定终端和同一个已核验的原版二进制。无自定义程序、脚本、命令行文本、自动批准、后台续跑或模型入口。终端中再确认目录、模式、费用与权限。桌面仅报告启动请求状态，CLI 执行结果只在终端查看。
2. 保留登录使用用户原目录和配置，白名单环境剔除应用的密钥、代理与服务地址，不读取钥匙串、凭据文件或会话。不替用户回答任何提示。环境变量专用登录可能需要用户在原版界面重新配置。原生项目设置、插件、信任与工具权限可能生效，须选可信项目，工作目录本身不构成沙箱。
3. 独立 API 每次建立新私有配置，上一份登录不参与本次选择，退出销毁临时配置。此处使用官方提供方设置切换身份，**不调用日常账号 logout**。全局注销会影响其他工作、未必撤销服务端会话，留待另行审查并显式确认影响范围。拒绝不兼容的受管环境，绝不改策略。仅供获准自行选择端点的个人环境。
4. 在终端直接输入完整 HTTPS 推理 URL、准确模型和隐藏回显的 Key，无真实 Key 或服务 URL 进入桌面 IPC、任务、配置或参数。拟用仅本次前台 API 会话存活的本机凭据隔离层。原版 CLI 只见一次会话的随机口令与回环地址。限定端点、协议、模型和认证头，不跟随重定向、不换模型或账号，不处理任何订阅凭据。CLI 可发起多轮、辅助请求和工具使用，费用和所选项目内容可能送往用户指定的服务。拒绝无法满足契约的组合。此设计须用真实原版 TUI 的离线行为复核。
5. Codex 使用自定义 [Responses 提供方](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/model-provider-info/src/lib.rs#L537-L555)，OpenCode 使用单一 Chat Completions 提供方及[隔离配置](https://github.com/anomalyco/opencode/blob/v2.6.1/packages/core/src/config/discovery.ts#L72-L99)，Claude 只接受 [Messages 协议](https://code.claude.com/docs/en/llm-gateway-protocol#request-headers)和 x-api-key。不能只改 [Claude 地址](https://code.claude.com/docs/en/llm-gateway-connect#conflicts-with-an-existing-login)，可能转发已有登录。另核验 [bare](https://code.claude.com/docs/en/headless#start-faster-with-bare-mode) 是否支持交互和[受管策略](https://code.claude.com/docs/en/server-managed-settings#platform-availability)是否冲突。不得以跳过组织策略来实现切换。

## 分阶段验收

| 阶段 | 证据要求 | 不通过时 |
| --- | --- | --- |
| 运行时 | 假程序、两个假账号连续切换、环境隔离、原目录未改、路径特殊字符、非 TTY、无效 URL、Key 回显、路由及重定向、退出清理 | 拒绝启动或中断，仅提示非敏感错误 |
| 原版离线 | 固定版本隔离 HOME，禁止外网，仅本机合成提供方，检查交互 UI 与实际协议、子进程退出；记录未测项 | 不把帮助页、退出码或旧文本测试当成交互实测 |
| 桌面 | 实际入口与 UI 测试，目录取消、缺程序、确认和重复点击，不落任务或记忆 | 不静默切换到单次文本 |
| 发布 | Mac 实机验证签名、终端、组织策略、钥匙串与真实用户操作。每家真实登录、扣费、模型工具另获授权后分开验证 | 保持未验状态，不自动试登、注销或请求服务 |

本次评审在代码实现前完成。已有验证仅覆盖基线、原版帮助、源码和官方资料。没有访问真实用户账号、操作登录、验证订阅余额或调用收费模型。
