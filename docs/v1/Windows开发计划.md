# Windows x64 首版计划

基线为合并后的 `d38cf18`。只在 `feat/windows-desktop` 开发。沿用 Tauri 2、React、Rust worker、SQLite 和现有的本机单用户信任边界。

## 调研与选择

- [Tauri Windows 安装](https://v2.tauri.app/distribute/windows-installer/)支持 NSIS 和 MSI。选 NSIS 当前用户安装、系统 Evergreen WebView2 和缺失时的官方引导器。仅允许内置主文档及原有窄 IPC。沿用托盘、单实例和[用户登录启动插件](https://v2.tauri.app/plugin/autostart/)，核对卸载清理。
- 用微软 [Credential Manager](https://learn.microsoft.com/windows/win32/api/wincred/nf-wincred-credwritew) 存当前用户通用凭据，保留 URL、模型绑定及随机引用。拒绝超限，不降级到明文。数据和临时配置使用本机用户目录，检查 ACL、重解析点和目录身份。
- 原生 [Windows 控制台](https://learn.microsoft.com/windows/console/allocconsole) 独立显示确认与隐藏输入，固定参数直接启动。用 [Job Object](https://learn.microsoft.com/windows/win32/procthread/job-objects) 管理进程树。禁用 WSL、脚本包装器、拼接命令和代答。单次 CLI 文本任务依赖 Unix 隔离，Windows 明确拒绝，Responses 工作线程照常运行。
- [Codex](https://developers.openai.com/codex/windows/)、[Claude Code](https://code.claude.com/docs/en/setup) 和 [OpenCode](https://opencode.ai/docs/) 均提供原生 x64 程序。按现有适配器版本核实官方产物与 SHA-256，未核实则拒绝。保留登录仅传白名单原生路径。独立 API 延用一次性回环口令与协议校验，隔离 Windows 用户目录、提供方配置与受管策略。保留原版人类审批，不读取登录文件或转交真实 Key。
- [GitHub Actions 计费](https://docs.github.com/en/billing/concepts/product-billing/github-actions)说明公开仓库标准托管 runner 免费。仅在此公开开发分支尝试 Windows x64 标准 runner，最小只读权限，不使用账户密钥、付费 runner、发布或部署。

## 分阶段验收

1. 独立审查本计划。按审查结论落实凭据、目录、前台控制台、CLI 核验与隔离、桌面安装集成。各部分分别提交。
2. 验证 Linux 回归、UI、模拟上游、Windows 目标编译与平台专用测试。真实 Windows 环境可用时从安装入口验证 WebView2、SQLite、单实例、托盘、登录项、卸载及无签名包摘要。
3. 分开记录原生实测、交叉构建和未测项。真实账号、真实服务、签名发布、无人值守 CLI 均不在本次范围内。

## 独立审查结果

开发前的独立审查同意技术方向。落实以下条件后按项验收。

- Windows 主文档使用 WebView2 本地源，测试外域和非主窗口拒绝。先在后端拒绝单次 CLI 文本授权，再开放前台原版程序发现。
- 固定 CLI 和关键附属程序的来源与摘要，只接受本机路径。受管文件和注册表无法排除时拒绝独立 API。
- 终端每项清空预输入，密钥不回显。进程开始执行之前完成 Job 绑定。临时目录、用户配置、实际目标地址及凭据长度独立校验。
- 卸载检查用户登录项。桌面冒烟检查真实页面交互和数据，单独标注原版 TUI 与人工操作的证据范围。

## 实施调整

[Windows 构建与验收记录](Windows实机清单.md)列出具体版本和实测边界。核对插件实现后，Windows 登录项改用 `windows-registry` 直接管理当前用户的同名 Run 值，避免插件尝试修改机器范围的启动项。Linux 与 macOS 继续使用原插件。Windows 浏览器控件采用 InPrivate 并关闭表单自动填充。
