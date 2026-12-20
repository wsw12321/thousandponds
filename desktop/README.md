# 千潭阁桌面端

界面使用本地静态资源，通过 [Tauri 主窗口的 dispatch 命令](../docs/v1/桌面IPC契约.md)读取和操作水域。用户数据和调用授权由 Rust 后台处理。浏览器单独打开页面时会显示后台不可用，无法操作本机数据。

Windows x64 开发版使用 WebView2。按 [Windows 构建与实机清单](../docs/v1/Windows实机清单.md)构建当前用户 NSIS 安装包、核对程序版本和验收范围。Windows 的助手任务使用全局配置的供应商，三款原版 CLI 由本人从侧栏打开独立控制台。

## 界面操作

- 模型菜单和至少有 10 项的其他列表可以输入名称或完整标识中的任意片段，不区分英文字母大小写。搜索框固定在靠近选择按钮的一端。选项区最多 300 CSS px，会根据窗口剩余空间缩短并选择展开方向。用方向键浏览，回车选中，Esc 取消。更改模型后仍需按原流程确认或保存。
- 在助手页右上角展开或收起资料。窗口宽度不超过 1080 CSS px 时默认收起。上翻长对话后，可用「回到最新」继续跟进输出。任务与记忆可用「重置筛选」恢复全部条目。
- [桌面界面审计与验收](../docs/v1/桌面界面审计与验收.md)包含系统目录选择与应用内控件的边界、对照截图和复验步骤。

## 开发与验证

在本目录使用 Node.js 24、npm、Python 3.11 或更新版本、Rust 和对应平台的 Tauri 2 构建依赖。测试还需要 Chromium。

```sh
npm ci
npm run build
npm exec -- playwright install chromium
npm run test:ui
```

若本机已有可用的 Chromium，可跳过下载并指定浏览器。

```sh
CHROMIUM_PATH=/usr/bin/chromium npm run test:ui
```

- `npm run build` 检查 TypeScript，输出 `dist/`。
- `npm run test:ui` 重新构建页面和 Rust `desktop_fixture`，在回环地址 `127.0.0.1:4198` 预览生产构建，使用与桌面配置一致的内容安全策略。`tests/desktop.spec.ts` 用 Playwright 操作页面。测试桥将 IPC 请求交给临时进程，真实执行分派、SQLite 和任务调度。凭证库、模型、三种 CLI 和登录启动均使用离线替身。`tests/transport.spec.ts` 另行模拟连接故障及授权期间服务变更。
- `npm run agent:prepare` 下载并校验内置 Codex。详见[离线准备与打包](../scripts/CODEX.md)和[引擎验证](../docs/v1/内置Codex助手.md)。
- `npm start` 自动准备内置引擎，构建并启动桌面应用，使用实际本机数据及系统服务。此入口与测试进程彼此独立。需要验证外部服务时，先确认费用、数据范围和授权。
- `npm run tauri build` 构建应用。macOS 的系统钥匙串、登录启动、窗口恢复、签名、安装和长时间运行需按[验收计划](../docs/v1/实现与验收计划.md)在目标主机另验。

## 验证百川阁接入

按[使用说明](../docs/v1/桌面运行说明.md#一键接入百川阁)操作。千潭阁采用[百川阁 Connect 协议](https://github.com/wsw12321/ai-hub/blob/5fc8789d2ae8bf1fa6b318144390b0c168e78219/docs/connect.md)，官方接入固定使用 `https://ai.water555.com`。浏览器打开 `/connect/authorize`，由授权页在登录后请求 `GET /api/connect/info`。Rust 后台向同一来源发送 `POST /api/connect/exchange`，只接受 `app_id=thousandponds`、`app_name=千潭阁`、`base_url=https://ai.water555.com/v1`。通过校验后才携带密钥请求 `/v1/models`，保存时使用固定的 `/v1/responses`。兑换和模型发现不跟随重定向，不回退到其他域名。

[服务端](https://github.com/wsw12321/ai-hub/blob/58d5cb1553c779518b3f163cce0890df9fda3f93/internal/server/connect.go#L189-L192)从 `GATEWAY_PUBLIC_URL` 生成返回的 API 地址。部署时请核对该值和 `GATEWAY_CONNECT_APPS`。网页版工作台的跨域配置无法确定 Connect 的实际部署地址。官方标记仅表示 ID 在白名单中，无法验证客户端来源。

`npm run test:ui -- connect.spec.ts` 用隔离浏览器与 Rust 回环服务测试接入。可将 `AI_HUB_ASSETS` 指向上述版本的 `internal/server/assets` 目录，加载原版授权页再次运行同一命令。两种方式均拦截公网请求，用本地模拟账户核验 PKCE、取消、未注册、错误地址、旧绑定和保存流程。隔离测试不能确认生产白名单或真实兑换结果。只有测试进程启用 `connect-fixture`，桌面端不接收测试端口。

## 验证 Linux AppImage 中文输入

在 Ubuntu 22.04 x86_64 打包前安装 `fcitx5-frontend-gtk3` 和 `ibus-gtk3`。请给项目使用独立的 Cargo 目标目录。Linux 打包前置命令在该目录的 `.tauri` 下准备锁定的工具，检查两种 GTK 3 前端、缓存和客户端库，再让原打包插件生成 AppImage。宿主模块可能依赖比包内 GLib 更新的符号，因此默认使用包内模块。显式设置的 `GTK_IM_MODULE_FILE` 仍然优先。桌面负责选择输入法并运行拼音引擎。

从仓库根目录运行 `bash scripts/test_appimage_ime.sh /绝对路径/ThousandPonds.AppImage`。依赖和版本见[预览包构建任务](../.github/workflows/preview-platform.yml)。测试使用独立的 Xvfb、D-Bus、中文环境与临时数据，直接启动 AppImage。两套拼音分别输入 `nihao`、回车、`nihao`、空格、回车。第一次回车只确认字母，空格选择「你好」，最后一次回车应仅提交一条「nihao你好」。脚本检查实际任务记录，也验证没有输入法服务和指定空模块缓存时的英文输入。测试助手没有有效凭据，提交后的模型调用预期失败。

在实际 Wayland 或 XWayland 桌面上，分别用已配置的 Fcitx5 和 IBus 重复以上步骤，并核对候选窗、托盘图标、菜单及「全局设置 → 软件更新」中的版本。桌面快捷键或候选键有自定义时以本机设置为准。

## 本人操作项目

侧栏「交互式 CLI」无需创建助手。选择保留登录或独立 API，按原生目录选择器和终端提示继续。此入口与助手任务分开，凭据不经页面。终端版本、完整 URL 格式和 [Linux 原生复验步骤](../docs/v1/交互式CLI使用与验收.md)单列。浏览器用例只模拟这个入口的 IPC。

## 助手任务的使用顺序

1. 在「全局设置 → 供应商设置」中选择协议，填写名称、HTTPS 地址和 API Key，获取模型或手动补充自定义模型，选择默认模型及默认供应商。[配置说明](../docs/v1/桌面运行说明.md#供应商设置)列出了各协议的地址格式和系统凭证库要求。内置 Codex CLI 0.178.0 直接调用 OpenAI Responses，千潭阁为 Chat Completions 和 Claude Messages 转换协议。三种协议的模型列表都由千潭阁获取。
2. 新建源泉或支流时可以沿用默认选择，也可以指定不同的供应商和模型。创建后可从「助手设置」或输入框下方的模型按钮更改。管理授权默认勾选。需要协作时，让下级助手共用同一服务版本。切换版本后开启新会话。
3. 输入任务，按 Enter 或点击发送即可提交，Ctrl + Enter 和 Shift + Enter 换行。可在「全局设置」切换为 Ctrl + Enter 发送。追加消息依次排队，当前任务中断时请先重试或取消。选择 Responses 时，内置 Codex 子进程使用本次供应商密钥直接请求模型。详见[原生流式要求与数据范围](../docs/v1/内置Codex助手.md)。
4. 从「任务记录」查看分派树、进度、结果和事件。中断任务由用户决定取消或重试。CLI 中断后需取消原任务，重新提交并授权。
5. 从「记忆库」查看条目来源，逐条确认、弃用、恢复或删除。只在新的供应商请求中召回执行助手的保留项。删除记忆不会抹去历史对话、已发送内容或旧备份。
6. 在侧栏底部检查实际后台状态和登录启动选项。待命依赖主机保持唤醒和后台进程运行。

在支持单次 CLI 文本任务的平台上，若手动选择 Codex、Claude Code 或 OpenCode，每次都需要单独填写模型和 API Key。工具在空临时目录运行，不读取现有项目。此入口的凭证与助手供应商配置独立。
