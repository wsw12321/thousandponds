# 千潭阁桌面端

界面使用本地静态资源，通过 [Tauri 主窗口的 dispatch 命令](../docs/v1/桌面IPC契约.md)读取和操作水域。用户数据和调用授权由 Rust 后台处理。浏览器单独打开页面时会显示后台不可用，无法操作本机数据。

Windows x64 开发版使用 WebView2。按 [Windows 构建与实机清单](../docs/v1/Windows实机清单.md)构建当前用户 NSIS 安装包、核对程序版本和验收范围。Windows 的助手任务只提供 Responses，三款原版 CLI 由本人从侧栏打开独立控制台。

## 开发与验证

在本目录使用 Node.js 24、npm、Rust 和对应平台的 Tauri 2 构建依赖。测试还需要 Chromium。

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
- `npm start` 构建并启动桌面应用，使用实际本机数据及系统服务。此入口与测试进程彼此独立。需要验证外部服务时，先确认费用、数据范围和授权。
- `npm run tauri build` 构建应用。macOS 的系统钥匙串、登录启动、窗口恢复、签名、安装和长时间运行需按[验收计划](../docs/v1/实现与验收计划.md)在目标主机另验。

## 本人操作项目

侧栏「交互式 CLI」无需创建助手。选择保留登录或独立 API，按原生目录选择器和终端提示继续。此入口与助手任务分开，凭据不经页面。终端版本、完整 URL 格式和 [Linux 原生复验步骤](../docs/v1/交互式CLI使用与验收.md)单列。浏览器用例只模拟这个入口的 IPC。

## 助手任务的使用顺序

1. 在「水域总览」新建源泉。打开助手后可添加支流，或在「助手设置」查看创建者与删除保护。
2. 进入「模型服务」，配置完整 HTTPS Responses 端点、模型和密钥。需要层级协作时，勾选管理授权，并让下级助手明确共用同一服务版本。更换端点或凭证后开启新会话。
3. 输入任务，核对将发送的内容与授权范围。在支持单次 CLI 文本任务的平台上，若选择 Codex、Claude Code 或 OpenCode，每次都需要单独填写模型、API Key 并授权。工具在空临时目录运行，不读取现有项目。
4. 从「任务记录」查看分派树、进度、结果和事件。中断任务由用户决定取消或重试。CLI 中断后需取消原任务，重新提交并授权。
5. 从「记忆库」查看条目来源，逐条确认、弃用、恢复或删除。只在新的 Responses 请求中召回执行助手的保留项。删除记忆不会抹去历史对话、已发送内容或旧备份。
6. 在侧栏底部检查实际后台状态和登录启动选项。待命依赖主机保持唤醒和后台进程运行。
