# 内置 Codex 助手

桌面安装包自带 Codex CLI 0.178.0。**选择 OpenAI Responses 时，所选 Codex 直接向绑定的供应商发起推理请求。** 选择 OpenAI Chat Completions 或 Claude Messages 时，千潭阁在本机转换协议。三种方式都使用助手选定的模型和供应商凭证，无需另装 Codex、登录 ChatGPT 或运行常驻服务器。

## 选择来源与查看进程

「全局设置 → 助手 Codex 来源」默认为内置。若选择本机，需预先安装受支持平台的原版 Codex 0.178.0。后台沿用原生程序查找和校验规则，无法通过脚本、任意路径或其他版本启动。所选程序缺失、校验不通过时停止，并提示检查安装。两种来源都沿用千潭阁的授权、隔离和计费设置，均不使用个人 CLI 登录。

- **助手模型服务**在每次领取任务准备启动时读取设置。正在执行的进程不变，重试和分派后恢复会启动新进程。
- **Codex 单次文本**在提交授权时固定来源和程序，排队后改设置也不会改动这次授权。此入口在 Linux、macOS 上可用，沿用单次模型和密钥、空目录和只读沙箱。
- **交互式 CLI**仍由用户单独选择项目、授权并启动本机程序。助手不会代开终端。Claude Code 和 OpenCode 的选择方式不变。

点击侧栏「Codex 进程」查看助手正在启动、执行中的进程和最近 64 条结束记录。点击记录可展开查看来源、状态、起止时间、可用的 PID 和退出码、结束原因，再点「查看任务」回到任务详情。分派、恢复和重试会分别留下记录。启动失败时可能没有 PID。应用只在内存保留这些摘要，退出后清空。不会额外记录命令行、环境变量、服务地址、提示词、原始输出或错误流。原有任务和会话仍按原规则保存在本机。

## 供应商设置

打开「全局设置 → 供应商设置」，选择协议，填写可信的 HTTPS 地址和 API Key。点击「获取模型」或手动填写供应商支持的模型 ID。「获取模型」始终由[千潭阁客户端](../../crates/runtime/src/discovery.rs)请求该供应商的模型列表。获取成功只表明列表接口可用，模型权限、流式支持和费用由供应商决定。

已有标准配置可直接沿用，**无需重填地址和密钥，也不用手动追加 `/responses`**。例如，使用同一个网关前缀时，下表中两种填法等效。

| Responses 服务 URL | Codex 使用的 `base_url` | 最终请求路径 |
| --- | --- | --- |
| `https://gateway.example.com/team/v1` | `https://gateway.example.com/team/v1` | `POST /team/v1/responses` |
| `https://gateway.example.com/team/v1/responses` | `https://gateway.example.com/team/v1` | `POST /team/v1/responses` |

千潭阁保留已存的服务地址、版本和凭证绑定。仅在启动 Codex 时去掉完整端点末尾的 `/responses`，由 Codex 追加一次。旧版已存的 `/v1` 基础地址也可沿用。若早期配置保存了无法判明用途的自定义路径、重复后缀或其他协议的端点，应用会停止并提示重新配置。请向供应商核实最终地址，再按[配置说明](桌面运行说明.md#供应商设置)调整。

## 网关兼容性

| 协议 | 发送请求及认证 | 网关响应要求 |
| --- | --- | --- |
| OpenAI Responses | Codex 直接发送，使用 Bearer 认证 | 支持原生 Responses 事件流和 Codex 的工具格式 |
| OpenAI Chat Completions | 千潭阁转换为 `/chat/completions`，使用 Bearer 认证 | 支持流式响应或同次请求返回完整 JSON |
| Claude Messages | 千潭阁转换为 `/messages`，使用 `x-api-key` | 支持流式响应或同次请求返回完整 JSON |

**Responses 需要原生 SSE 事件流**。调试自建网关时，请检查响应头 `Content-Type: text/event-stream` 和下面几类事件。

- `response.output_text.delta` 传输文字增量，`response.output_item.done` 交付完整文本或函数调用。
- `response.completed` 标记整轮结束。收到完整输出项后，最终事件的 `response.output` 字段可以缺失、为空或内容不同。千潭阁依据 Codex 报告的 `agentMessage` 和成功的 `turn/completed` 确认最终文本。
- 只返回普通 JSON 不支持直连。若传完文字后直接断开，或只用 `[DONE]` 结尾，任务可能显示「已中断」。若服务仅支持 Chat Completions，请在供应商设置中选择该协议。

管理和分派任务需要模型支持函数调用。对要求在工具回合回传明文 `reasoning_content` 的 Chat Completions 服务，请使用非思考模式或兼容模型。千潭阁的协议转换不会保存或回传明文推理。

## 试用协作

新建助手时默认勾选「授权助手管理下级并分派任务」。这允许助手创建下级、管理同服务版本的下级并分派任务，包含删除符合条件的下级。可在创建时取消或更改全局偏好。已有绑定不受默认值变更影响。用户创建的助手仍默认受删除保护。

试着向已获管理授权的助手发送下面这条消息。

> 请创建两个支流，分别负责审查下面方案的成本和实施风险。并行分派后，等两方返回，再汇总建议。方案是用每周两次的线上小班课代替每月一次的线下大课。

对话页展示在途文本、工具调用记录和子任务。点击子任务可查看分派关系与结果。执行进度以任务记录和助手树为准。一次发送可能产生多轮费用，包括下级助手的请求。

## 引擎和数据边界

- 桌面后台默认只使用随应用分发的固定程序。显式选择本机后才查找已安装的程序。启动前核对摘要，缺失或不符会停止任务。不会自动改换来源、个人订阅或供应商。安装包构建、版本校验及许可见[打包说明](../../scripts/CODEX.md)。
- [执行器](../../crates/runtime/src/agent.rs)每次领取任务后创建隔离的临时配置和空工作目录，启动 `codex app-server --stdio`。临时线程使用只读沙箱，禁用 shell、联网搜索、插件和内建子代理。手动打开的交互式终端和单次文本工具各自独立，无法由模型触发。
- **Responses 直连**。运行时从系统凭证库读取密钥，核对原有地址及模型绑定，通过本次 Codex 子进程的环境变量 `PONDS_TOKEN` 传入。命令行只指定变量名。密钥不会写入用户的 Codex 配置。请保护本机账户，避免分享进程环境、崩溃转储或含敏感信息的诊断记录。
- [直连执行器](../../crates/runtime/src/agent/native.rs)通过临时模型配置 `model_catalog_json` 原样传入模型 ID，锁定 `shell_type=disabled`。应用关闭了环境上下文和内置技能，只提供助手获准使用的工具。千潭阁提供的输入项合计上限为 2 MiB，Codex 构造请求时添加的客户端元数据等内容不计入这一上限。
- Codex 自行组织 HTTP 请求和解析事件流。千潭阁关闭请求重试和流重试，不自动改用其他接口。直连的代理和重定向行为由 Codex 的网络客户端决定。请使用可信的最终 HTTPS 地址，并核实供应商的数据保留政策。
- **Chat Completions 和 Claude Messages**。所选 Codex 使用本机回环地址和随机口令连接[协议转换服务](../../crates/runtime/src/agent/relay.rs)。桌面后台持有供应商密钥，按所选协议组织请求、核对返回的工具调用并处理[流式响应](../../crates/runtime/src/responses/stream.rs)。
- 千潭阁只通过[已登记的动态工具](../../crates/runtime/src/responses.rs)开放助手管理、分派和记忆操作。收到完整的 `item/tool/call` 后，后台校验调用所属线程、轮次、工具名称、调用编号和参数，在数据库事务中核对任务状态、服务权限和上下级关系。**直连模式下，工具可能在整轮响应结束前执行。** 即使随后中断，已创建的助手或已提交的分派仍可生效，重试前请先查看任务记录。

## 会话、记忆和恢复

- 可以在任务运行时继续发送消息。每个会话按提交顺序执行。用户手动录入的记忆立即保留，助手建议的记忆须经用户确认。新会话可以召回本助手已保留的相关记忆，不带入其他会话的问答。
- 直连时，千潭阁用 `thread/inject_items` 把本地历史、已保留的相关记忆和已完成的工具调用及结果传入临时线程。执行工具后、向 Codex 回传结果前，若发现已送入线程的历史或记忆发生变化，任务会中断。选择「重试」会根据 SQLite 中的最新记录新建线程。**删除或弃用记忆无法收回已发送的数据**，也不会删除历史问答中引用过的文字。
- `delegate` 和 `delegate_batch` 在同一事务中入队并挂起父任务。父任务释放进程与并发名额。全部子任务结束后，后台重新领取父任务，在新线程中恢复已完成的调用及下级结果。成功、失败及取消的子任务按原分派顺序返回。中断任务等待用户重试或取消。执行期间可取消整棵任务树，已发出的网络请求仍可能计费。
- 当前限制为全局 4 个运行任务、每水系 2 个、每批 1 至 8 项、每棵任务树 32 项、每个任务 12 次工具动作。每次处理一个完整工具调用。存储保留原来的 `responses` 后端标识及历史任务，批量关系采用增量表。请勿在仍有批量任务运行时降级到旧版。
- 重启后，未执行的助手任务继续排队，仍在等待子任务的父任务保留等待状态。若先前运行的任务显示「已中断」，先核对供应商的调用记录和费用，再选择重试或取消。中断未处理前，同一会话的后续消息会继续等待。详见[任务调度与恢复](任务调度验证.md)。

## 兼容性复测

在 Linux x64 上从仓库根目录运行以下命令。首次准备内置程序需要下载构建资源。Python 探针测试原版 app-server，`discovery` 测试地址处理与模型列表，`agent` 测试桌面运行层与固定版本程序的协作。验证模型请求使用本地合成网关和测试凭证。

```sh
npm --prefix desktop run agent:prepare
export PONDS_CODEX_TEST_BINARY="$PWD/desktop/src-tauri/codex-agent/codex"
python3 -IB research/codex/agent_probe.py "$PONDS_CODEX_TEST_BINARY"
cargo test --locked -p thousandponds-runtime --lib discovery::tests::
cargo test --locked -p thousandponds-runtime --lib agent::tests:: -- --include-ignored --test-threads=1
PONDS_TEST_CODEX="$PONDS_CODEX_TEST_BINARY" cargo test --locked -p thousandponds-runtime --lib cli::tests::codex_sources_and_one_time_authorization -- --ignored --exact
```

测试覆盖自定义地址和路径前缀、模型选择、三协议工具回合、文字增量、完成事件中输出列表的差异、断流、取消、鉴权失败和密钥回显。完整协作用例从桌面提交命令开始，连续创建两个下级，等两个请求都到达网关后才给出回复，再检查主助手汇总和排队追问。

本地网关使用 `third-party/DeepSeek-V3.2` 作为示例标识。验证范围限于协议、工具调度和数据处理。没有接入该厂商的真实模型，也没有验证付费账户、所有兼容服务、Windows 和 macOS 实机。
