# 内置 Codex Agent 的打包和核验

桌面助手通过 `app-server --stdio` 使用固定的 OpenAI Codex CLI **0.178.0**。安装包只带这一版的原生主程序和许可文件。助手默认不查找本机程序，不依赖个人 Codex 安装、登录和配置。手动选择本机后，后台只接受通过现有校验的同版原生程序。助手模型服务和受支持的单次文本入口复用同一个随包文件。侧栏的交互式 CLI 继续使用单独核验的本机程序。

## 开发机

按仓库说明安装 Node、Rust 和 Tauri 依赖。桌面构建还需 Python 3.11 或更新版本，在 Windows 上需可运行 `python`，在 macOS 和 Linux 上需可运行 `python3`。安装后的应用无需 Python。

在 `desktop` 目录运行 `npm ci` 后，使用 `npm start`、`npm run tauri dev` 或 `npm run tauri build` 会自动准备资源。首次通过 HTTPS 下载对应平台的官方 npm 包，下载量约 138 至 162 MiB。已准备好的程序每次都会重新校验。纯前端构建、Playwright 页面测试、直接运行 Cargo 单元测试或检查时无需下载该程序。需要运行助手的本地 Cargo 构建应先执行准备命令。

```sh
npm run agent:prepare
npm run agent:prepare -- --check
```

离线构建可将对应的原版归档提前放到仓库外，显式指定文件。下例适用于 Linux x64。

```sh
npm run agent:prepare -- --archive /path/to/codex-0.178.0-linux-x64.tgz
```

| 本机目标 | npm 版本 | 安装包内主程序位置 |
| --- | --- | --- |
| Windows x64 MSVC | `@openai/codex@0.178.0-win32-x64` | 安装目录下的 `codex-agent/codex.exe` |
| Linux x64 GNU | `@openai/codex@0.178.0-linux-x64` | AppImage 内的 `usr/libexec/thousandponds/codex-agent/codex` |
| macOS Apple Silicon | `@openai/codex@0.178.0-darwin-arm64` | `Contents/Resources/codex-agent/codex` |
| macOS Intel | `@openai/codex@0.178.0-darwin-x64` | `Contents/Resources/codex-agent/codex` |

许可文件随 Tauri 的 `codex-agent` 资源目录分发。Linux 打包工具 linuxdeploy 会改写 `usr/lib` 内 ELF 文件的 RUNPATH。AppImage 因此将原生程序放在 `usr/libexec`，保留 npm 原始字节。Linux 本地 Cargo 构建仍将它复制到主程序旁的 `codex-agent/`。

每个架构单独构建，暂不支持跨架构打包或通用 Mac 程序。不要将生成的主程序或整包归档提交到 Git。若版本或摘要不符，先核对来源和目标架构，再用匹配的官方归档按上述离线命令替换。检查失败会阻止打包。

## 发布检查

[准备脚本](prepare_codex.py)按[固定清单](codex.json)校验压缩包的字节数和 SHA-512，随后只从指定的 `package/vendor/<目标>/bin/` 提取主程序。通过长度和 SHA-256 校验后在同一文件系统替换目标。全程不运行 npm 安装脚本或包内文件。不要为助手打入命令执行器、Code Mode、语音组件、搜索程序或其他 CLI 附件。

固定清单时已经核对上述四个 npm 包的两份注册表签名。签名键的指纹为 `SHA256:DhQ8wR5APBvFHLF/+Tc+AYvPOdTpcIDqOhxsBHRwC7U`。构建按已审查的摘要校验，保持离线归档与联网下载使用同一套标准。

Tauri 在打包前再次离线校验资源。Windows 和 Linux 的[签名前检查](prepare_release.py)从 NSIS 或 AppImage 直接读取内置程序和所有许可文件，并核对 SHA-256。安装包继续遵守现有的更新大小限制。Windows 安装冒烟测试还会核对实际安装目录中的文件。Mac 需在目标机检查签名、公证及资源目录内原生程序的原版签名和摘要，避免在签名或优化时改写该程序。

在仓库根目录运行离线打包测试。真实 Agent 回归需先准备好上述资源，模型服务由本地测试夹具提供。Windows 使用相应的绝对 `codex.exe` 路径设置环境变量。

```sh
python3 -IB scripts/test_prepare_codex.py
python3 -IB scripts/test_prepare_release.py Preflight
PONDS_CODEX_TEST_BINARY="$PWD/desktop/src-tauri/codex-agent/codex" \
  cargo test --locked -p thousandponds-runtime --lib agent::tests:: -- --ignored --test-threads=1
```

## 来源、许可和升级

- [Codex rust-v0.178.0](https://github.com/openai/codex/tree/rust-v0.178.0) 的原生程序随包原样分发。保留上游 [Apache-2.0 许可证](../desktop/src-tauri/codex-agent/LICENSE)和 [NOTICE](../desktop/src-tauri/codex-agent/NOTICE)。
- NOTICE 涉及的 Ratatui 代码附带 [MIT 许可证](../desktop/src-tauri/codex-agent/RATATUI-LICENSE)。文件取自上游 Cargo.lock 固定的 [ratatui 0.30.2](https://crates.io/crates/ratatui/0.30.2)。
- 升级时重新核验 npm 包的来源、签名、归档摘要、主程序摘要和许可，更新本清单与 Rust 运行时的固定版本及校验值。复测各平台的工具范围、临时配置、回环服务、协议事件、取消、进程回收和安装升级，再发布含新版本的整包。回退也需通过相同的核验和发布流程。

## 助手权限核查

本次核查以随包 0.178.0 可执行文件的 `app-server generate-ts --experimental --out <临时目录>`、隔离的 `app-server --stdio` 实测和同版本[上游预设](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/utils/approval-presets/src/lib.rs#L28-L61)、[客户端权限选择](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/tui/src/chatwidget/permissions_menu.rs#L173-L199)为依据。具体模式和用户确认步骤见[内置助手说明](../docs/v1/内置Codex助手.md#本次-codex-权限)。

- 进程先以只读、禁止审批启动。在 `thread/start` 分别设置 `sandbox`、`approvalPolicy`、`approvalsReviewer` 和 `runtimeWorkspaceRoots`。自动审核、手动审批使用同样的项目写入沙箱和按需审批，分别选 `auto_review`、`user`。Full Access 需要用户单独确认，选择 `danger-full-access`、`never`、`user`。交互开关不参与上述设置。
- 进程的工作目录始终是私有临时目录。核对线程、唯一的本地执行环境、实际工作目录、授权根目录和返回的沙箱。允许工作区写入时禁用网络和系统临时目录例外。无项目时工作区只有私有目录，不开放项目工具。校验 `experimentalFeature/list`，自动审核要求 `guardian_approval` 生效。新任务还核对 `default_mode_request_user_input`，仅在直连 Responses 时启用，与技术交互开关独立。缺少所需能力、版本或回执不符时停止。实测 Linux 上 `unified_exec` 可能仍显示启用，单独验证 `shell_tool` 关闭，固定模型的 `shell_type` 为 `disabled` 并检查发给供应商的工具清单。
- [自动审核](https://learn.chatgpt.com/docs/sandboxing/auto-review)针对 Codex 原生审批。[动态工具](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/core/src/tools/handlers/dynamic.rs#L124-L164)由宿主实现。[原生审核支持范围](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/core/src/guardian/recorded_tool_call.rs#L138-L172)有限，实测直接请求 `thread/guardianReview` 审核项目动态工具得到 `-32600`。项目读写按本次明确授权和千潭阁的逐次路径校验执行，离线命令保留独立沙箱。模式回执只能确认有效配置，不能据此声称某次操作通过了原生模型复核。
- 可交给助手的技术问题通过 `ask_guidance` 处理。审阅上下文中的 `projectAccess` 仅说明目录数、是否允许直接写入、是否有范围受限的写入或命令审阅，不提供本机绝对路径、授权标识或可执行凭据。
- [0.178.0 原生问题和答复结构](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/app-server-protocol/src/protocol/v2/item.rs#L1987-L2056)没有可验证的技术问题分类或答复人字段。不能按问题文字、选项、`isSecret` 或 `isBlocking` 代答。[阻塞标志取决于计划模式](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/core/src/tools/handlers/request_user_input.rs#L73-L85)，[审核规则允许原生答复成为授权证据](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/prompts/templates/guardian/policy_template.md#L5-L7)。[原生用户回复可能进入确认上下文](https://github.com/openai/codex/blob/rust-v0.178.0/codex-rs/core/src/session/retained_context.rs#L53-L96)，因此 `item/tool/requestUserInput` 只接受本人答复，不据此修改千潭阁授权。Responses 直连网关还需支持命名空间工具 `message_user.request_user_input`。不支持的原生审批或询问会安全停止。
- 回归测试使用临时项目、占位凭据、回环服务和真实进程。Linux 本机来源用隔离 PATH 发现同版程序，Windows 使用专用的本机发行包测试环境。普通桌面构建使用复制到可执行文件旁的资源。Linux PR 打包检查另从 AppImage 读取内置程序，核对字节后重跑三种模式与交互开关组合。代码入口见[线程核验](../crates/runtime/src/agent/permissions.rs)和[真实进程测试](../crates/runtime/src/agent/tests/access.rs)。
