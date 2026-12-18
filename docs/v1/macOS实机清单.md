# macOS 发布前预检与实机清单

从仓库根目录执行。每种目标架构单列结果。先做 A。B 至 E 各有自己的授权条件，预检不会串联后续步骤。缺少条件填“未验”，失败填“阻塞”。所有记录只留测试标识、时间、计数、版本和结论，不复制密钥、终端环境、原始模型输出或个人资料。

| 记录项 | 实测填写 |
| --- | --- |
| 提交 SHA、测试时间与时区、测试账户代号 | |
| 系统版本、原生架构、SDK、Rust host、Node、npm | |
| Codex、Claude Code、OpenCode 各自版本及结果 | |
| 应用版本、预期签名团队、安装介质 SHA-256、安装方式 | |
| A / B / C / D / E 各项结论与证据位置 | |

## A · 静态预检，无需账户或模型密钥

在可信工程和工具链上，使用原生终端及已安装的 Python 3.9+。可断网执行。无需安装 npm 依赖、编译项目或启动应用。

~~~sh
git rev-parse HEAD
python3 -IB scripts/macos_preflight.py
~~~

- [预检脚本](../../scripts/macos_preflight.py)检查当前系统、处理器与 Rust host，报告工具版本，核对 Node 约束、当前 [Tauri 2.13.1](https://docs.rs/crate/tauri/2.13.1/source/Cargo.toml) 声明的 Rust 1.92 下限、已选择的开发目录、SDK 内的 Security.framework 和系统 Git。使用临时主目录调用开发工具查询版本，不执行三款 AI CLI、读取其配置内容、访问钥匙串、启动应用、签名或上传。检测到 [Rosetta](https://developer.apple.com/documentation/apple-silicon/about-the-rosetta-translation-environment) 时改用原生终端重测。
- 从[运行时规则](../../crates/runtime/src/cli/command.rs)提取版本、摘要和签名身份，对已安装的原生程序做文件权限、SHA-256 与系统签名验证。版本按摘要认定，不运行包装器的 `--version`。审核基线为 Codex 0.178.0、Claude Code 2.1.351、OpenCode 2.6.1，见[平台包表](平台验证.md)。找不到文件、遇到不兼容受管配置或无法唯一解析规则均阻塞，勿关闭管理策略。终端和 Finder 的搜索路径可能不同，必须另验安装版。
- 返回码 `0` 表示所选静态检查通过，`1` 表示至少一项阻塞，`2` 表示平台不适用或参数有误。不带包参数时明确跳过应用检查。静态结果不能证明缓存、实际编译、权限弹窗、沙箱、进程回收或服务可用性。
- 如已有**经独立授权提供的已签名应用**，从可信发布记录取得预期 Team ID，替换下方两个值后再执行。无包或无预期身份时不要填写样例值充当结果。

~~~sh
APP='/Applications/千潭阁.app'
TEAM_ID='替换为预期的10位团队ID'
python3 -IB scripts/macos_preflight.py --app "$APP" --team-id "$TEAM_ID"
~~~

检查 [Info.plist](https://github.com/tauri-apps/tauri/blob/dev/crates/tauri-bundler/src/bundle/macos/app.rs) 中的包类型、标识、版本、主程序及其架构，对已有包执行 [codesign 严格验证](https://developer.apple.com/documentation/technotes/tn3161-inside-code-signing-certificates)。预期团队由验收人提供，不能从待验文件自取后回填。验证签名不等于完成[公证](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution/)或 Gatekeeper 验收。

## B · 本地回归与合成钥匙串条目

- [ ] 使用独立测试账户。先按[桌面运行说明](桌面运行说明.md)核对构建依赖。缓存齐备后执行以下离线回归。缺缓存时记录缺项，不自动联网安装或调用托管运行器。

~~~sh
cargo test --offline --locked --workspace --all-targets
npm --prefix desktop run build
cargo test --offline --locked --manifest-path desktop/src-tauri/Cargo.toml
~~~

- [ ] **另经允许写入并删除测试条目后**，在该账户单独执行下列命令。仅运行[现有的随机标识合成条目测试](../../crates/runtime/src/credentials.rs)，不要泛跑全部 ignored 测试。须看到该测试具名通过一次，零项不算。检查首次读回、错误模型拒绝、删除后不可读和再次删除。权限拒绝或清理异常都要记录，勿输出密码。

~~~sh
cargo test --offline --locked -p thousandponds-runtime --lib credentials::tests::native_keychain_round_trip -- --ignored --exact
~~~

## C · 已有候选包与本机行为，无需真实模型

- [ ] 侧栏交互入口另查官方 WezTerm 20240203-110809-5046fc22 Universal 包是否位于 `/Applications/WezTerm.app`。A 的静态脚本不检查终端。对照[固定文件与验签规则](../../desktop/src-tauri/src/terminal.rs)核对 WezTerm、三款 CLI 和系统签名。用全新测试账户从 Finder 打开，在可信空目录验证原生目录选择与取消、终端中文确认、错误协议拒绝和关闭回收。停在连接确认前，不在此步骤使用任何真实登录或密钥。

- [ ] 核准安装来源及测试账户后，比对既有安装介质的 SHA-256 与独立发布记录，核对公证记录和系统默认安全策略下的安装结果。对安装后的应用重跑 A 的带包检查。禁止跳过 Gatekeeper。此清单不生成、签名、公证或发布安装介质。
- [ ] 在没有历史队列、登录或真实凭证的隔离账户从 Finder 启动。已有数据的账户启动时可能恢复排队请求。按[桌面运行说明](桌面运行说明.md)验证两水系、三级助手、记忆归属与删除、关窗待命、托盘恢复、单实例、显式退出、重启数据和登录启动开关。恢复原登录设置。
- [ ] 钥匙串操作另经授权后，在安装版使用合成凭证和保留的测试地址，只配置、不发送。核对轮换、解绑、授权拒绝和旧会话隔离。确认无明文回显及明文存储降级。B 的测试进程通过不能替代已签名应用的授权验证。

## D · 真实服务，可能计费，单独审批

- [ ] 开始前记录已批准的服务商、精确模型、内容、调用范围和费用上限。只用专用测试凭证，从界面输入。无明确授权时停止本节。逐项核对服务端用量，超限、回执丢失或结果不明时停止，不自动重试。
- [ ] 每项在新助手、新会话上手动提交一次“只回复验收完成”。Responses 关闭管理分派，避免无关记忆。三 CLI 各自核对工具、模型和计费来源并逐次勾选。按[调用约定](CLI运行约定.md)检查正常终态、私有目录清理、OpenCode 独立服务退出，确认既有用户服务未复用或终止。一次任务可能涉及多轮，不能将任务数当成费用上限。

| 路径 | 预期提供方 | 授权记录 / 任务 ID / 起止时间 / 终态 / 请求数 / 费用 / 清理 |
| --- | --- | --- |
| Responses | 已核准的完整 HTTPS 端点 | |
| Codex CLI | OpenAI Responses | |
| Claude Code CLI | Anthropic Messages | |
| OpenCode CLI | OpenAI Chat Completions | |

### 交互式开发另行授权

- [ ] 每款工具的保留登录和独立 API 分别记录是否获准，未获准的组合跳过。使用独立 Mac 测试账户、可信空项目和可控预算。让本人在原版界面核对账号、模型与费用。手工发送一段无害短文本，核对服务端请求数和自动标题费用。独立 API 只在前台提示输入完整地址、模型和 Key，Claude Code 的环境口令须本人决定是否接受。
- [ ] 分别检查取消授权、明确拒绝权限、正常退出和关闭终端，确认没有多出的任务、记忆、临时服务或错误计费回退。再选保留登录，由本人核实现有账户仍有效。不要在日常账户执行注销测试。参见[使用与验收](交互式CLI使用与验收.md)。

## E · 双源泉连续 24 小时，独立授权与计时

- [ ] D 的一次性授权不覆盖此项。使用两个独立源泉，分别绑定经批准的测试端点和模型，关闭管理分派。预先批准频率、总费用上限、内容和停止条件。无授权时只可演练离线步骤，不能记录为 D2 通过。
- [ ] 主机保持唤醒、账户保持登录。建议在第 0、6、12、18、24 小时各向两个源泉手动发送一条带独立编号的短消息，合计 10 项任务。以批准的频率为准。期间至少一次提交后立即关窗，从托盘恢复核对已落库结果。另一次检查重复启动回到同一窗口。
- [ ] 每次另记进程连续性、睡眠或断网、任务失败和恢复情况。用实际起止时间确认至少 24 小时，不能只看后台状态灯或两个时间点。进程退出、睡眠或证据断档时保留失败记录，连续性另起一轮并核对剩余授权。睡眠唤醒、注销登录及进程异常恢复在长测之外独立检查。

| 计划时点 | 实际时间与时区 | 源泉甲任务 ID / 终态 / 延迟 | 源泉乙任务 ID / 终态 / 延迟 | 进程与窗口 / 异常 / 累计费用 |
| --- | --- | --- | --- | --- |
| 开始 | | | | |
| +6 h | | | | |
| +12 h | | | | |
| +18 h | | | | |
| +24 h | | | | |

最后按[验收计划 D1、D2](实现与验收计划.md)汇总。对照[已有 Linux 记录](验收记录.md)，分开记录本机替身、真实进程、真实提供方和 macOS 实机结果。
