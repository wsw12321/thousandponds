# Codex CLI 接入验证

**建议首版使用官方原生程序的 `exec --json`，每次授权只处理一段文本。** 用户选定执行助手、模型和要发送的内容后，千潭阁启动一次进程，在独立空目录中运行。默认关掉工具。凭证和单次请求额度由本机服务掌握。生产入口在完成目标机隔离和真实账号验收前保持关闭。

最重要的实测是两种误判。模拟服务先发工具请求，Codex 即使无法执行它，也可能再请求一次，最终进程返回 0。模拟服务在发送文本后断开，CLI 仍可先报出一条完整的助手消息，随后才报告失败。因此不能用退出码、首条文本或 HTTP 请求重试次数单独判定成功或计费上限。

## 候选方案和可复用实现

| 接入点 | 查阅和实测 | 交互、恢复和首版取舍 |
| --- | --- | --- |
| [官方非交互入口](https://learn.chatgpt.com/docs/non-interactive-mode) 0.178.0 | [事件类型](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/exec/src/exec_events.rs) 和 [执行逻辑](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/exec/src/lib.rs) 都在官方 Rust 仓库。下文用实际二进制测了 stdin、JSONL、恢复和中止。 | 可以固定参数、进程、工作目录和生命周期。命令、文件变动等交互审批请求会被拒绝。采用此路径，显式绑定一次调用。 |
| [官方 app-server](https://learn.chatgpt.com/docs/app-server) 0.178.0 | 真实 stdio 握手、建线程、校验生效权限、发起并中断一轮。用同版本 `app-server generate-json-schema` 核对参数。 | 支持 `thread/resume`、分项审批、流式进度和 `turn/interrupt`，适合后续需要人在场的编辑工作。当前 CLI 帮助标为实验性。首次接入将增加双向 RPC、版本协商、断线和挂起审批处理。 |
| [官方 TypeScript SDK](https://learn.chatgpt.com/docs/codex-sdk) 0.178.0 | 查阅 [exec.ts](https://github.com/openai/codex/blob/rust-v0.178.0/sdk/typescript/src/exec.ts)。它构造 exec 参数，写 stdin，用 AbortSignal 控制子进程。未传独立环境时继承父进程，非零退出异常可含 stderr。 | Node 客户端能直接复用 startThread、resumeThread 和流式事件。Rust 服务已经需要控制进程组、环境与脱敏，首版不再捆绑 Node。SDK 未单独跑模型。 |
| [ACP 社区适配器](https://github.com/agentclientprotocol/codex-acp/tree/v2.16.1) 2.16.1 | [连接实现](https://github.com/agentclientprotocol/codex-acp/blob/v2.16.1/src/CodexAppServerClient.ts) 在 app-server 上映射中断、恢复和审批。[权限说明](https://github.com/agentclientprotocol/codex-acp/blob/v2.16.1/docs/permission-profiles.md) 显示空配置也可能请求自动审核。[旧 Zed 仓库](https://github.com/zed-industries/codex-acp) 已归档。 | 跨编辑器协议的价值在统一交互。仍需逐款校验本地权限、后端版本和工具行为。实装的三款握手见 [ACP 调研](ACP接入验证.md)。 |

[Codex 及 SDK](https://github.com/openai/codex/blob/rust-v0.178.0/LICENSE)、[现役 ACP 适配器](https://github.com/agentclientprotocol/codex-acp/blob/v2.16.1/LICENSE) 和 [OpenAI 官方 GitHub Action](https://github.com/openai/codex-action/blob/7c536bb5d85a1862fb9196883f1e73ac7f857114/LICENSE) 的仓库许可证均为 Apache-2.0。可参考 [官方 Action 的密钥代理及沙箱检测](https://github.com/openai/codex-action/blob/7c536bb5d85a1862fb9196883f1e73ac7f857114/action.yml)。其 CI 身份、安装步骤和代理本身不能实现千潭阁的一次授权。首版只调用用户安装且核验过的程序。若日后内置或改编，另核对 [NOTICE](https://github.com/openai/codex/blob/rust-v0.178.0/NOTICE)、传递依赖和服务条款。

## 可复现实验

2026-12-17 UTC，Debian 13 x86_64。Node 24.22.3、npm 11.19.1 用于安装，Git 2.47.3 建空仓库。用 Python 3.12.14 和 3.13.5 标准库跑 [验证脚本](../../research/codex/verify.py)。环境预装 0.172.0-alpha.2 只验证版本和帮助。测试固定官方 npm 0.178.0 的 Linux 原生二进制，核对 SHA-256 后才启动，不能据此推断早期、更新或 macOS 版兼容。

在干净 Linux 测试机的仓库根目录执行。安装需要 npm 网络。脚本不接收 URL、账户、密钥、项目路径或自定义提示。真实 CLI 只对接脚本内固定的本机 Responses SSE 服务，模型名 `fixture` 只用于识别测试请求。

```sh
D=$(mktemp -d)
npm install --prefix "$D" --ignore-scripts --no-audit --no-fund --save-exact @openai/codex@0.178.0
B="$D/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl/bin/codex"
python3 -I research/codex/verify.py "$B"
```

安装目录由运行者管理。脚本逐项创建并清理工作区、HOME、CODEX_HOME 和临时目录。可选用下列命令复核探针自身和子进程的 IP 连接。本次跟踪共 11 次 IP connect，均指向 127.0.0.1。该结果仅覆盖这些输入和版本。

```sh
strace -f -e trace=connect -o "$D/connect.log" python3 -I research/codex/verify.py "$B"
grep 'AF_INET' "$D/connect.log"
```

| 测试 | 本机 POST 数 | 观察和约束 |
| --- | ---: | --- |
| ephemeral | 1 | 首次成功，使用同一临时 HOME 和明确 UUID 再 resume 返回 1，无 JSONL，未再次发请求。没有 rollout 文件，仍创建 SQLite 状态和日志库及内置技能文件。 |
| durable | 2 | 仅此对照组保留会话。第二次用明确 UUID 成功接续同一线程，input_tokens 从 1 到 2。不能重复累加每次返回的累计值。 |
| token | 1 | 自定义提供方 env_key 读取合成随机口令，发 Bearer 头，请求正文与返回事件均未见口令。请求含 CLI 自带技能说明和临时绝对路径，最后一条用户文本与 stdin 一致。 |
| error | 1 | HTTP 400，退出 1。服务端合成标记进入顶层 error 及 turn.failed.error.message。两处原文都必须隔离。 |
| truncated | 1 | SSE 在输出消息后截断。先收到 agent_message，再收到 error、turn.failed，退出 1。 |
| unknown_tool | 2 | 服务端索要不存在的 fixture_unavailable，未提供任何实际工具。出现 tool_call，CLI 自动再请求，最终收到答案、turn.completed，退出 0。此组通过表示复现风险，产品必须拦截。 |
| cancel / timeout | 各 1 | 等本机服务收到请求后分别向独立进程组发 SIGINT、在 200 ms 测试时限后发 SIGTERM。均退出 1，最后事件为 turn.started。 |
| app | 1 | stdio 握手后 thread/start 返回 readOnly、networkAccess=false、approvalPolicy=never。按线程和轮次中断得到空对象应答，后续 turn/completed 的 turn.status 为 interrupted，关闭输入后进程退出 0。 |

一次成功的 stdout 样例保留真实事件结构，UUID 和警告文字已缩写。警告来自模拟模型缺少元数据。token 数由本机夹具指定，不代表真实用量。

```jsonl
{"type":"thread.started","thread_id":"<uuid>"}
{"type":"item.completed","item":{"id":"item_0","type":"error","message":"<fixture metadata>","severity":"warning"}}
{"type":"turn.started"}
{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"本机测试完成"}}
{"type":"turn.completed","usage":{"input_tokens":1,"cached_input_tokens":0,"cache_write_input_tokens":0,"output_tokens":1,"reasoning_output_tokens":0}}
```

## 拟采用的边界与回退

1. **程序与目录。** 先校验本机安装来源、规范绝对路径、文件完整性和准确版本。每次只启动该程序，提示经 stdin 后关闭输入。专用临时空 Git 仓库与 HOME，使用最小环境，保留系统强制策略。禁止自动信任项目、继承用户 MCP、钩子、代理或账户。探针对用户配置、项目配置和 AGENTS.md 放置合成标记，在 `--ignore-user-config`、`project_doc_max_bytes=0` 和空白信任记录下均未进入请求。换仓库或已有配置会改变结果，详见 [配置层与工具开关](https://learn.chatgpt.com/docs/config-file/config-reference) 和 [指令加载规则](https://learn.chatgpt.com/docs/agent-configuration/agents-md)。
2. **权限。** 组合使用 `--sandbox read-only`、`approval_policy="never"`、`--ephemeral`、`--strict-config` 和探针完整禁用列表。只读仍能读取文件，never 也不能禁止已有权限范围内的命令。实际请求仍见 message_user.request_user_input，见 [官方非交互处理](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/exec/src/lib.rs#L2690-L2760)。单独的进程跟踪还观察到 CLI 内部调用 git、getconf 和 lsb_release。关闭模型命令工具无法阻止程序自身调用辅助程序。首版只接受用户批准发送的纯文本，保留 [官方沙箱](https://learn.chatgpt.com/docs/agent-approvals-security)；无法验证隔离时拒绝启动。
3. **网络和费用。** 一次调用只授权一个服务、一个模型、一次 POST。用户明确批准后，由本机服务持有该次专用 API Key，只向 CLI 提供合成短期令牌。拟使用仅监听 127.0.0.1 随机端口的中继，逐项核验请求，保持强制指令和隐私限制，禁模型工具，拒绝第二次请求及重定向。上游目标固定为官方 HTTPS Responses 路径。收到工具、未知事件或不完整响应时，不给 CLI 执行机会。模拟提供方将请求和流重试都设为 0，仍会出现第二次工具回合。没有围绕真实上游验证过中继，单次请求也不能保证价格。
4. **落库。** 先记录本地任务、执行助手、调用 ID、开始时间和工具版本。收齐合法终态、最终文本、EOF 与退出码 0，且授权仍有效时，才写入一次成功。拒绝命令、文件、子助手和 MCP 等事件。区别警告与顶层错误。日志只留序号、类别、时长、状态和可选 token 数，原始输入、请求头、stderr、服务端错误及整条 JSONL 不入库。最终文本只作用户可见数据，不授权后续动作，不自动成为记忆。
5. **中断与清理。** 取消意图持久化在先，立即撤销中继，停止本轮进程组，宽限期后强制回收并清理临时目录。探针每次检查进程组消失和目录删除，设 15 秒总保护、每帧 256 KiB 上限。未模拟逃离进程组或宿主断电。重启后标为中断，等待用户明确重试。禁用按最近会话恢复和自动回退到另一模型、另一个 CLI 或更大权限。

**尚未验收**　未接入生产代码，未用用户仓库、真实凭证、订阅或付费模型。实测 app-server 返回的是声明的权限。未在 macOS 验证系统沙箱强制执行、临时目录崩溃清理、签名包、钥匙串及桌面调用。真实模型可能给出不同工具目录和消息阶段，兼容表扩大前须重新验证。单独的权限、费用和目标机确认齐备后，再从桌面做一次无敏感内容的端到端试跑。
