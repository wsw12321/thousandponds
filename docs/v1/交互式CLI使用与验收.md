# 交互式 CLI 的连接、费用与验收

在千潭阁侧栏选择**交互式 CLI**。无需新建助手。两种连接方式都启动本机同一份原版程序，操作和审批由本人在终端完成。代码、提示词和工具结果可能发给所选服务商，请只选择本人有权使用的可信项目和服务。

![千潭阁 Linux 实际窗口中的工具和连接选项](screenshots/interactive-cli.png)

## 第一次启动

1. 按 [Windows x64](Windows实机清单.md) 或 [Linux 与 macOS](CLI运行约定.md) 的说明安装已核验的原生程序，Codex 0.178.0、Claude Code 2.1.351、OpenCode 2.6.1 任选所需工具。须匹配发行文件摘要，版本号相同的其他构建也可能被拒绝。桌面按钮还需要下表的终端。不要关闭系统保护或替换其他版本的校验值。
2. 选择工具和连接方式，确认本次项目授权，点击「选择项目目录」。在系统对话框选择项目，核对实际路径后决定是否信任。取消信任不会打开终端。这里与助手共用[目录信任](内置Codex助手.md#目录信任)，已信任目录和子目录无需重复确认。仍需在终端核对本次启动位置，原版工具可以按其权限访问其他文件。
3. 选择**保留登录**时，在终端核对后输入 `yes`。工具沿用日常账号和配置。若需登录，在原版界面由本人完成，检查实际提供方和计费方式。原有提供方、项目配置、插件和工具权限可能生效。符合条件的本人订阅可由原版工具使用。既有登录不代表本次一定消耗订阅额度，千潭阁不查看账号、余额或登录 token。
4. 选择**独立 API**时，先输入完整 HTTPS 推理地址和服务接受的准确模型 ID。核对服务、目录和计费风险后输入 `yes`，再输入本次 Key，输入时不回显。只能使用获准自行选择服务的非受管环境。不要把密钥填在 URL、模型名、命令行、聊天框或项目文件中。Claude Code 可能要求选择主题并确认环境中的临时口令，显示的后缀与真实 Key 不同。请本人决定是否继续。若要求切换账号或登录其他服务，请退出重查。
5. 在原版界面输入开发请求、核对改动和审批。离开时先在原版界面退出，确认终端结束。仅关千潭阁窗口、退出桌面后台或取消其他助手任务都不能代替结束独立终端。中断请求后仍可能产生费用。需要切换模式或 Key 时，结束本次会话再重新打开。

| 桌面平台 | 从侧栏打开所需终端 | 验证范围 |
| --- | --- | --- |
| Windows x64 | 系统独立控制台，使用 Unicode 输入和 UTF-8 代码页 | 只认[指定位置与摘要](Windows实机清单.md)的原生 EXE。桌面、控制台和原版交互分别验收。 |
| Debian 13 amd64 | [xterm 398-1](https://packages.debian.org/trixie/xterm) 安装到 `/usr/bin/xterm`，使用本地 X11 或 XWayland，需中文字体 | 校验可执行文件、大小和 SHA-256。已在隔离 Xvfb 验证。 |
| macOS Intel / Apple Silicon | [WezTerm 20240203-110809-5046fc22 官方 Universal 版](https://github.com/wezterm/wezterm/releases/tag/20240203-110809-5046fc22)，安装到 `/Applications/WezTerm.app` | 对照官方包摘要和签名标识，启动时还会检查系统签名。实机未验。 |

已打开可信本机终端且不使用上述图形终端时，也可自行启动同一前台入口。直接运行 `--native-tui` 不会保存目录信任。以下示例从源码仓库根目录执行，先完成[桌面构建](桌面运行说明.md)。将目录替换为真实的项目绝对路径。第二个参数可选 `codex`、`claude` 或 `opencode`，连接方式可选 `login` 或 `api`。不得通过脚本或管道替用户输入凭据或批准。

~~~sh
cargo run --locked --manifest-path desktop/src-tauri/Cargo.toml -- --native-tui codex login "/绝对路径/本机项目"
~~~

## 独立 API 的服务契约

| 原版工具 | 例示 URL，仅说明路径 | 支持的认证与传输 |
| --- | --- | --- |
| [Codex](../../crates/runtime/src/interactive/codex.rs) | `https://api.openai.com/v1/responses` | Responses，Bearer，HTTP 流。独立提供方和临时凭证存储。 |
| [Claude Code](../../crates/runtime/src/interactive/claude.rs) | `https://api.anthropic.com/v1/messages` | Anthropic Messages，x-api-key 与 anthropic-version。CLI 本机请求可带 `?beta=true`，上游按确认的完整地址发送。没有通用 OpenAI 转换。 |
| [OpenCode](../../crates/runtime/src/interactive/opencode.rs) | `https://api.openai.com/v1/chat/completions` | Chat Completions，Bearer。仅启用本次提供方，单独的配置、数据库和私有服务。 |

可使用相同协议的可信 HTTPS 网关和必要的路径前缀。地址使用小写 ASCII 主机名、规范端口和未编码路径，不能含用户名、密码、查询参数、片段或相对路径段。不接受回环及链路本地 IP 字面量。允许主动选择的私网 HTTPS 服务。客户端不判定域名的最终解析结果或运营方可信度。请勿向不明服务提供 Key。模型名为 1 至 128 位英文字母、数字、点、短横线或下划线，首字符为字母或数字。服务若要求不同认证、模型前缀或路径，当前不支持。

**切换的作用范围**　每次 API 启动都在私有临时目录创建新的 HOME、XDG 和工具配置。之前的独立登录不会参与选择。按各家提供方配置使用本次密钥，不执行全局 logout，也不更改日常账号或替用户完成 OAuth。原版 CLI 的环境只包含随机回环地址和会话口令等必要配置。真正的服务地址和密钥由前台辅助进程在内存处理。保留登录模式不会启动 API 凭据隔离层。依赖自定义环境凭证、代理、远程服务或启动脚本的日常登录可能不可用。选中的本机配置路径必须为绝对路径。

**计费边界**　一次确认允许本次交互会话进行多次模型请求。自动标题、工具循环、重试和压缩也可能收费。[Codex 自动标题源码](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/tui/src/app/thread_title.rs#L99-L112)与离线实测均支持此提醒。应用不会将失败静默切到订阅、其他账号、模型、协议或单次文本任务。服务返回其他模型 ID 时会拒绝结果，即便调用已计费。服务未声明实际模型或在内部改变路由，客户端无法代为核实。使用前请在提供方设定预算。

**数据与安全边界**　[桌面主进程](../../desktop/src-tauri/src/terminal.rs)和[前台入口](../../crates/runtime/src/interactive.rs)不向助手、任务和记忆写入输入输出。登录模式的 CLI 可按其本身设置保存或同步历史。[本机 API 凭据隔离层](../../crates/runtime/src/interactive/guard.rs)为核对路径、口令、协议、模型和错误回显，在内存处理请求与响应。只在会话期间监听 IPv4 回环随机端口，不读取订阅凭据，不转发任意请求头，不使用系统代理、不重定向、不主动重试。每次最多 6 路在途请求，单请求 8 MiB、单响应 32 MiB、单事件 2 MiB，单请求总时限 10 分钟。终端断开或工具退出后撤销本机口令，回收本次进程和配置。强杀、断电、同用户恶意程序、备份和提供方留存不在清理保证内。临时目录可能残留于 Windows 的 `%LOCALAPPDATA%\com.water555.thousandponds\terminal-v1\session-*` 或 Unix 的 `/tmp/thousandponds-tui-*`，不要删除仍在使用的配置。

该机制不能隔离所有本机行为。原版工具有自己的项目权限、配置和联网能力。服务能看到所发送的内容和自身的 API Key。错误体过滤不能防御恶意服务刻意编码秘密。若有组织策略、账号归属或端点兼容疑问，先停止并核实。参见[来源、成熟方案与授权评审](交互式CLI决策.md)。

## 离线复核

以下命令在仓库根目录执行。测试使用临时目录、合成凭据和测试提供方。专用脚本需要 Debian 13 amd64、可创建网络命名空间的 bubblewrap、Python 3.11+、OpenSSL、桌面运行库和固定原生程序。先按[单次调用验证](CLI运行约定.md)准备三个 `PONDS_TEST_*` 程序路径，把 `APP` 改为本机刚构建的可执行文件路径。

~~~sh
cargo test --locked --offline -p thousandponds-runtime --lib interactive::
python3 -IB scripts/test_interactive_offline.py "$APP" "$PONDS_TEST_CODEX" "$PONDS_TEST_CLAUDE" "$PONDS_TEST_OPENCODE"
~~~

[实装脚本](../../scripts/test_interactive_offline.py)使用独立 PID 和网络命名空间，只有回环网卡。临时文件系统内生成测试证书，`ponds.invalid` 仅解析到夹具。它拒绝管道确认，在测试终端按固定顺序向辅助进程输入合成连接资料。只向已识别的 Codex、OpenCode 主对话界面提交固定无工具样本。不会选择原版账号、批准权限、提交 Claude 密钥确认或调用外部服务。可用 `--extra-usr` 指向可信的已解包 Debian 运行库目录，本轮以只读覆盖层提供 WebKitGTK 等缺失依赖。

### 2026-12-18 UTC · Debian 13 x86_64

| 检查 | 实际结果 |
| --- | --- |
| 本机桌面 | Tauri 调试构建，Xvfb + WebKitGTK。在无助手的实际窗口操作侧栏、两个模式、原生目录对话框、xterm 和中文确认提示。取消后可再开。给 Codex 填 Messages URL，在输入 Key 前被拒绝。退出后隔离库完整性正常，助手、任务、服务、事件、会话和记忆均零行，无测试域名。 |
| 原版前台 | 六个工具与模式组合均观察到指定原生程序接管前台。空配置下的启动不能证明日常账户可用。Codex 和 OpenCode 走应用的 API 隔离层、真实 TLS 和本地 SSE 各收到合成回复，一次输入各有两次请求。未发送真实服务请求。 |
| Claude Code | 独立 API 到达原版欢迎界面。另一次隔离探针只选择了主题，原版程序识别临时口令并出现默认拒绝的使用确认，未代答。空登录断网时出现服务连接失败。Messages 的路由和认证通过本机模拟请求，原版确认后的往返仍未验。 |
| 凭据、权限与清理 | 独立测试检查隐藏输入、原版 CLI 参数和环境不含上游标记、私有目录内受检小文件无测试 Key。模拟 OpenCode 读文件停在权限页，没有批准。关闭其终端及对其他会话发送终止信号后，未见存活的原版程序或私有服务，未见本次临时配置残留。 |
| 单元测试和回归 | 根工作区通过 65 项，含交互模块 26 项。原单次文本的 15 个原版程序场景另跑通过。桌面 Rust 7 项、Chromium 15 项通过。新增的 3 项浏览器用例模拟 IPC，不能代替原生窗口验收。 |
| 平台缺口 | 两个 Darwin 架构对前台终端、提供方参数、受管检查和进程清理做了独立编译检查，外围依赖用替身。完整 Mac 构建、WezTerm 运行、钥匙串、实际账号、订阅扣费、真实模型和长时间运行仍待[实机验收](macOS实机清单.md)。 |
