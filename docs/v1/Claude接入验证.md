# Claude Code 作为本机任务入口

**首版建议**　运行用户已安装并明确授权的 Claude Code。每个任务启动一个前台进程，标准输入只传获准的文本或代码片段，禁用全部工具。优先用 `-p --output-format stream-json --verbose` 观察权限和异常，限制一轮。即使用户只看最终文本，单个 JSON 结果也可能掩盖一次被拒绝的文件读取。CLI 连接 Anthropic 的 Messages 接口，助手的 Responses 地址和密钥不交给它。

## 如何复现

[探针](../../research/claude/probe.py)使用 Python 3.11 以上的标准库。在无用户账号、无受管配置的 Linux x86_64 测试机，从仓库根目录执行。准备好 `bubblewrap`、`socat` 和 `strace`。获取软件包需联网，探针运行时可把测试机的网络限定在回环接口。探针拒绝不同散列的二进制。升级要另行复验。

```sh
D=$(mktemp -d)
npm install --cache "$D/cache" --prefix "$D" --ignore-scripts --no-audit --no-fund --save-exact \
  @anthropic-ai/claude-code-linux-x64@2.1.351
CLI="$D/node_modules/@anthropic-ai/claude-code-linux-x64/claude"
strace -f -e trace=connect -o "$D/connect.log" \
  python3 -I research/claude/probe.py "$CLI"
grep AF_INET "$D/connect.log"
```

本次环境是 Debian 13 x86_64、Python 3.12.14、bubblewrap 0.12.0、socat 1.8.0.3。系统缺少 socat，核对 Debian 签名索引和 SHA-256 后把包解到临时目录，给探针追加 `--socat-dir 解包目录/usr/bin`。运行 `--version` 得到 `2.1.351 (Claude Code)`，CLI 的 SHA-256 为 `cfd667c3c11e5d8678bc2230a69553bd3941332fb163b201dca7187584440850`。这是实测基线，未证明更早或更晚版本兼容。

[14 个用例的脱敏实测记录](../../research/claude/observed.txt)覆盖真实 CLI 进程。探针从空环境创建子进程，临时 HOME、CLI 配置目录、工作目录与用户隔离。一次性假 Key 只用于本机测试，在 `127.0.0.1` 随机端口模拟 `POST /v1/messages?beta=true` 的 SSE、401 及无响应。检查请求鉴权、工具列表、内容标记和次数。记录中的 10 次 IPv4/IPv6 套接字连接全部指向 127.0.0.1。连接跟踪只说明这次观察结果，部署时仍须约束实际出站目标。

| 用例 | 本次观察 | 适配器应如何处理 |
| --- | --- | --- |
| JSON、流式各一次 | 各发 1 次请求、退出 0，正文均为“本机测试完成” | 按下节联合判断成功。CLI 即使用本机假用量也估算费用，不能据此认定真实扣款 |
| 隐藏沙箱依赖，分别用两种格式 | 请求均为 0、退出 1。JSON 只有 stderr，流式有 `startup_failure_reason=sandbox_required_unavailable` | 启动失败时可没有 init、result 或 stdout。拒绝运行，保留安全错误码 |
| `--bare` 只给假 OAuth、非 bare 空登录 | 各发 0 次、退出 1，均为 `api_error=no_credential`，同时出现 `subtype=success` | 分别提示缺少单独 API Key、CLI 尚未登录。不能替换认证方式 |
| 401 回显假 Key | 关闭重试后仅发 1 次，退出 1，CLI 原始输出中能找到假 Key | 不保存或转发原始错误、事件和 stderr。仅展示本地映射的状态码说明 |
| 禁用 Read，模拟服务要求读测试文件 | 放宽到 2 轮做对照，CLI 第二次请求含失败的 `tool_result`，未出现文件内容，最终退出 0 且 `permission_denials=[]` | 空拒绝列表不能证明没有工具请求。发现工具事件立即中止，记录策略冲突 |
| 同一禁用工具请求，限 1 轮 | 只发 1 次，退出 1，`error_max_turns`、`stop_reason=tool_use`，`num_turns=2` | 轮数与实际请求次数须分别记录 |
| 取消、超时 | 服务器接到请求后暂停。分别立即取消、等待 200 ms 触发超时，均退出 143，无 result | 以本地触发源区分原因，回收进程组，不自动补发 |
| 不保存后恢复、显式保存后恢复 | 一次性会话虽有 ID，恢复仍退出 1 且无请求。临时保存和按 ID 恢复各退出 0，恢复请求含上一轮助手消息 | 默认禁用会话保存。仅实验在临时目录保存并清理 |

## 协议与授权

以下节选保留实测字段，省去路径、UUID、计时、完整用量及其它事件。前三行来自正常流，最后一行来自独立的未登录测试。事件次序可变，`system/ui_invalidate` 可以先于 init 出现。增量与完整消息不能拼接两次。

```jsonl
{"type":"system","subtype":"init","tools":[],"mcp_servers":[],"permissionMode":"dontAsk","apiKeySource":"ANTHROPIC_API_KEY","sandbox_enabled":true}
{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"本机测试完成"}}}
{"type":"result","subtype":"success","is_error":false,"terminal_reason":"completed","stop_reason":"end_turn","num_turns":1,"permission_denials":[],"result":"本机测试完成"}
{"type":"result","subtype":"success","is_error":true,"terminal_reason":"api_error","api_error":"no_credential"}
```

- 使用固定的程序绝对路径和参数数组。探针里的 `FLAGS` 叠加 `--no-session-persistence --max-turns 1`。流式增量另加 `--include-partial-messages`。用显式静态系统提示减少环境信息，用户正文经 stdin 写完后关闭。生产须核对用户批准的模型、费用、目录和材料，测试未指定真实推理服务。参见 [CLI 参数](https://code.claude.com/docs/en/cli-reference)。
- `-p` 跳过工作区信任对话框。`--bare` 仍可读取设置和权限规则。叠加 `--restricted --safe-mode --strict-mcp-config --disable-slash-commands --no-chrome`，不传插件、附加目录和用户自定参数。测试给用户、项目、本地设置、CLAUDE.md 和 `@test.txt` 写入标记，另设回环 MCP。正常请求无标记，也未接到 MCP 请求。组织级策略和受管插件钩子仍可生效，无法确认边界时停止，不能覆盖管理策略。参见 [非交互调用](https://code.claude.com/docs/en/headless)。
- `--tools ""` 移除工具，额外拒绝 `mcp__*`。`--permission-mode dontAsk --permission-prompts none` 用于拒绝需要问人的操作。显式设置 `sandbox.enabled`、`sandbox.failIfUnavailable` 为真，`autoAllowBashIfSandboxed`、`allowUnsandboxedCommands` 为假。实测单靠工具禁用参数时 init 报沙箱未启用。启用后报告为真，未执行任何 shell 命令来检验隔离强度。命令沙箱不管文件工具、钩子或 MCP，初始化事件也无法阻止已经开始的外发。参见[沙箱范围](https://code.claude.com/docs/en/sandboxing)和[设置说明](https://code.claude.com/docs/en/settings-reference#sandbox-failifunavailable)。
- **显式 API Key** 采用 `--bare`。只向该进程提供用户单独授权的 `ANTHROPIC_API_KEY`，禁止继承网关、云平台和其他鉴权变量。**订阅** 单独测试原版 CLI 自己的登录状态，去掉 `--bare`，不给 Key，不读取、复制或代管 OAuth。非交互模式中环境 Key 可能改变计费归属，遇到认证来源不明就停。本次只验证了无登录时的拒绝路径。参见[凭证优先级](https://code.claude.com/docs/en/authentication#authentication-precedence)。
- 探针限制 `CLAUDE_CODE_MAX_RETRIES=0`、`CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES=0`、`CLAUDE_CODE_DISABLE_REPLAYED_THINKING_PROBE=1`，禁用后台任务和非必要流量。未限制时 401 测试观察到重复 POST。不能假定所有错误均只发一次。不得在失败后自动换模型、换账号、换 CLI 或重跑。参见[环境变量](https://code.claude.com/docs/en/env-vars)。

## 进程、可观测性和恢复

建议为每次调用绑定水系、执行助手、任务、尝试 ID、版本、认证方式、授权状态。按顺序记录开始、受限初始化、拒绝、完成或中断，以及耗时、退出码、估算用量。仅返回经过长度和密钥检查的最终文本。失败时仅使用本地错误分类，禁止写入原始事件、诊断、环境、请求头和进程参数。流式进度只展示状态，避免在后续事件到来前泄露分片中的内容。

生产端应并发排空 stdout、stderr，读取时限制单行和总字节、总时长及并发数。探针使用有限的合成输入，输出上限只在收集后断言。按行解析 UTF-8 JSON，核对会话、init 的工具、沙箱和鉴权来源。未知的权限请求、工具事件、截断、重复结果、失败标志和超限都应停下。等到 EOF 和退出码 0，且唯一 result 满足 `success`、`is_error=false`、`completed`、`end_turn`、无拒绝、有效正文，再提交结果。不能假定流中最后一行必为 result。详见[输出和退出行为](https://code.claude.com/docs/en/headless#stream-responses)。

每次创建独立进程组，取消时先记录本地原因，向组发 SIGTERM，超出宽限再 SIGKILL，并 wait 回收。探针在 Linux 中使用子进程收养机制回收 CLI 退出时遗留的 socat，检查进程组和临时目录消失。此次未触发强制终止，也未覆盖脱离进程组的进程。真实 macOS 后台服务仍需验证关窗、崩溃和子进程清理。CLI 会话 ID 可跨目录查找，禁止 `--continue` 或由模型指定路径、会话。若后续开放恢复，要在本机验证所有权、授权、工作区和登录身份，再按确切 ID 恢复。重启时遇到已开始但没有确认结果的调用应标为中断，等待用户决定。参见[官方终止说明](https://code.claude.com/docs/en/headless#stop-a-run-with-sigterm)。

## 成熟方案和许可边界

| 路线 | 核验依据 | 取舍 |
| --- | --- | --- |
| 原版 CLI 的 `-p` | 本次真实进程覆盖单 JSON 及逐行 JSON。官方 npm 二进制的 LICENSE.md 指向 [Claude Code 条款](https://code.claude.com/docs/en/legal-and-compliance) | Rust 可直接启动，优先逐行输出。首版不分发或修改 CLI。发布前核验商业条款、认证方式、用户自行结算及品牌限制 |
| Python Agent SDK 0.2.198 | [子进程适配源码](https://github.com/anthropics/claude-agent-sdk-python/blob/8433741e03643a585fa2b98991a67a2fd44fb51f/src/claude_agent_sdk/_internal/transport/subprocess_cli.py#L1292-L1318)处理关闭 stdin、超时和逐级终止，同文件处理流分帧和缓冲上限。[SDK 源码许可为 MIT](https://github.com/anthropics/claude-agent-sdk-python/blob/8433741e03643a585fa2b98991a67a2fd44fb51f/LICENSE) | 有持续交互、审批回调和会话管理需求时再评估。仍需管理 CLI 版本与 Python 运行时。未实跑 SDK 会话 |
| claude-agent-acp 0.118.1 | [依赖](https://github.com/agentclientprotocol/claude-agent-acp/blob/37be4f3713172c663ab048485f34e683e117bdc7/package.json)含 TS SDK 0.3.347。[审批映射](https://github.com/agentclientprotocol/claude-agent-acp/blob/37be4f3713172c663ab048485f34e683e117bdc7/src/v1/acp-agent.ts#L9640-L9699)和[取消](https://github.com/agentclientprotocol/claude-agent-acp/blob/37be4f3713172c663ab048485f34e683e117bdc7/src/v1/acp-agent.ts#L8011-L8040)需要关联多个事件。[适配器为 Apache-2.0](https://github.com/agentclientprotocol/claude-agent-acp/blob/37be4f3713172c663ab048485f34e683e117bdc7/LICENSE)，已装 TS SDK 的 LICENSE.md 单独指向 Anthropic 条款 | 适合有交互审批的编辑器。版本协商和会话生命周期成本较高。见 [ACP 初始化实测](ACP接入验证.md) |

[Agent SDK 的认证说明](https://code.claude.com/docs/en/agent-sdk/overview#get-started)单独限制第三方产品提供 claude.ai 登录或额度。不能将某层源码的开源许可推及随附二进制、服务或订阅。实际订阅登录、真实 Key、真实用量和 macOS 桌面到 CLI 的端到端流程均未验收。
