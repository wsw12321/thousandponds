# Windows x64 构建、安装与验收

本页适用于千潭阁 Windows x64 开发版。应用使用 Tauri 2、React、Rust 工作线程、SQLite 和系统 WebView2。安装包未签名，未发布。下方把桌面实测、原版程序启动配置和需要人操作的检查分开记录。

## 从源码构建

在有图形桌面的原生 x64 Windows 上，以普通用户准备 [Tauri Windows 依赖](https://v2.tauri.app/start/prerequisites/)。需要 Visual Studio 的 C++ 桌面开发工具、Windows SDK、Rustup、Python 3.11 或更高版本、Node.js 24 和 [WebView2 Evergreen](https://developer.microsoft.com/microsoft-edge/webview2/)。首次构建需要联网下载依赖。命令从已检出的源码根目录在 PowerShell 7 中执行。每步检查成功后再继续。

~~~powershell
git rev-parse HEAD
rustup toolchain install 1.100.1-x86_64-pc-windows-msvc --profile minimal
$env:RUSTUP_TOOLCHAIN = '1.100.1-x86_64-pc-windows-msvc'
$env:CARGO_TARGET_DIR = Join-Path $PWD 'target'
Push-Location desktop
npm ci --no-audit --no-fund
npm run tauri build -- --bundles nsis -- --locked
Pop-Location
$setup = Get-Item -LiteralPath 'target/release/bundle/nsis/千潭阁_0.1.0_x64-setup.exe'
Get-FileHash -LiteralPath $setup.FullName -Algorithm SHA256
~~~

在 `desktop` 下运行 `npm start` 可直接构建和启动开发版，会使用当前用户的真实数据目录。验收安装、开机登录项及卸载时请用安装版，在独立的空白测试用户下操作。调试版和安装版不要并行运行。安装包包含版本和时间等构建信息，不同环境或重复构建的摘要可能不同。校验摘要只确认特定文件的字节，不能替代发布者签名。遇到安全策略或 SmartScreen 拦截时保持系统防护开启。

## 首次使用

1. 打开自己核对过的安装包。按[当前用户 NSIS 配置](../../desktop/src-tauri/tauri.windows.conf.json)安装，默认路径为 `%LOCALAPPDATA%\千潭阁\thousandponds.exe`。安装器提供简体中文和英文。缺少 WebView2 时由[官方引导器](https://v2.tauri.app/distribute/windows-installer/)联网补齐。离线设备需事先备好 WebView2。
2. 从开始菜单打开千潭阁。侧栏底部「全局设置」可查看后台状态，选择「开启登录时启动」。只登记 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下的 `千潭阁` 字符串，值为带双引号的应用路径和 `--background`。桌面只管理与当前程序匹配的值。路径与参数合计超过 260 个 UTF-16 代码单元或存在同名异值时不覆盖。任务管理器或组织策略仍可能禁止实际启动。
3. 关闭窗口后工作线程继续运行。托盘菜单「打开千潭阁」或再次启动可恢复窗口。「退出并停止待命」会结束后台。独立终端需另行退出。睡眠、注销或关机期间不承诺在线。
4. 需要手动操作项目时，打开侧栏「交互式 CLI」，选择工具、连接方式，阅读提示并确认本次项目授权。使用系统选择器选择项目，按提示核对实际目录并决定是否信任。在单独打开的控制台再次核对目录、账号或端点，按提示本人输入 `yes`。项目路径只是启动目录。原版工具能按其权限读取其他文件，项目内容、插件或命令都可能影响运行。
5. Windows 助手任务使用已授权的供应商服务，可选择 OpenAI Responses、OpenAI Chat Completions 或 Claude Messages。一次性 CLI 文本任务依赖 Unix 专用隔离，Windows 隐藏该选项并在后端拒绝。交互入口不接收任意程序、命令或脚本，不代替用户审批，不为助手创建任务或记忆。

## 助手项目开发与升级

若正在使用预览版 .5，请在托盘选择「退出并停止待命」，确认后台进程完全退出，再重新备份整个 `%LOCALAPPDATA%\com.water555.thousandponds\local-v1`。请保留这份包含 .5 新数据的备份。首次启动会迁移到数据库 v3，旧版无法直接打开新库。先前的任务不获得项目权限。

助手使用随包附带的 Codex 0.178.0。项目选择、受限查看和逐项批准的编辑无需另外安装 Codex。**离线构建和测试还需要 Windows 本身提供 [Microsoft Execution Containers](https://developers.openai.com/codex/windows/#mxc-compatibility) 的进程隔离能力**。这项能力不随安装包分发。请通过 Windows 更新使用 Windows 11 24H2（26100.9278 起）或 25H2（26200.9278 起）等支持版本。系统能力逐步启用，实际以设备和组织策略为准。应用已显式请求 MXC，无需修改个人 Codex 配置。缺失或被禁用时会在预检停止。请保持系统防护开启。

编译器、解释器和项目依赖不随包安装。按项目需要使用系统级安装。Python 检查 `%ProgramFiles%\Python314`、`Python313` 或 `Python312` 下的 `python.exe`，Node.js 检查 `%ProgramFiles%\nodejs\node.exe`。仅在用户目录中安装或调整 PATH 不生效。

用普通账户在临时共享目录下创建普通文件夹和 Git 仓库，在「属性 → 安全 → 高级」确认两者都继承了其他用户的写入权限。点「选择项目」选取一个目录，先取消信任，再重新选择并信任。用「添加目录」选取另一个，核对实际路径和顺序。两者都应能选择和信任，无需发送任务、提升权限或改动目录权限。

重启后选择已信任目录的子目录，应直接选中。选择同名前缀的相邻目录或指向未信任位置的目录联接（junction），应显示实际目标并要求确认。在「全局设置 → 已信任的项目目录」撤销父目录的信任后，重新选择仅从它继承信任的子目录，应再次询问。详见[目录信任](内置Codex助手.md#目录信任)。

1. 用空白测试用户建立临时 Git 仓库，创建 `main.js`，写入 `module.exports = 17;`。另创建 `test_value.py`，内容如下。仅使用获准共享的合成内容及测试供应商。

   ```python
   import pathlib, unittest

   class TestProject(unittest.TestCase):
       def test_value(self):
           self.assertIn("42", pathlib.Path("main.js").read_text())
   ```

2. 选择已配置的助手，在普通会话点「选择项目」，授权本次读取，要求将 17 改为 42 并运行 Python 编译、单元测试。逐次检查新旧内容和命令后批准。用系统编辑器确认项目文件确实改变。任务记录应分别显示 `python3 -I -m compileall -q .` 和 `python3 -I -m unittest discover` 的进程号和退出码 0。缺少工具、预检失败和非零退出码均不算验证通过。
3. 把文件还原为 17，在新会话勾选「递归委派」，重新选择项目并授权。要求分层安排开发和复核，核对写入者为叶子，上级没有 Codex 进程。再次检查磁盘内容、两次审批及命令退出码。详见[项目范围与副本限制](内置Codex助手.md#项目开发)。

## 三款原版程序

请从厂商可信渠道获取指定版本。参见 [Codex Windows 说明](https://developers.openai.com/codex/windows/)、[Claude Code 安装帮助](https://code.claude.com/docs/en/setup) 和 [OpenCode 安装说明](https://opencode.ai/docs/)。助手使用安装包附带的 [Codex 0.178.0](内置Codex助手.md)。以下安装要求仅适用于手动打开的交互式 CLI。只接受下面已核验的 x64 原生文件。程序从 Windows 已知文件夹查找，不依赖搜索路径、批处理、PowerShell 包装脚本或 WSL。升级后的新版本需重新核验，不能靠重命名通过。安装包和 CLI 的架构要求均不包括 ARM64 或 32 位 Windows。

| 工具 | 支持的本机安装布局 | 独立 API 路径 |
| --- | --- | --- |
| [Codex 0.178.0](https://github.com/openai/codex/releases/tag/rust-v0.178.0) | [官方安装器](https://github.com/openai/codex/blob/rust-v0.178.0/scripts/install/install.ps1)的 `%USERPROFILE%\.codex\packages\standalone\current` 须指向该目录下 `releases\0.178.0-x86_64-pc-windows-msvc`。也可将官方 `codex-package-x86_64-pc-windows-msvc.tar.gz` 的完整包目录放在 `%LOCALAPPDATA%\Programs\OpenAI\Codex`，包含 `bin\codex.exe`、`codex-package.json`、`codex-path` 与 `codex-resources` | Responses，`/v1/responses` |
| [Claude Code 2.1.351](https://code.claude.com/docs/en/setup) | `%USERPROFILE%\.local\bin\claude.exe`。需要 Git Bash 的功能请按原版说明另备 Git for Windows，标准 `Program Files\Git\cmd` 可加入受限搜索路径 | Anthropic Messages，`/v1/messages` |
| [OpenCode 2.6.1](https://github.com/anomalyco/opencode/releases/tag/v2.6.1) | 将官方 Windows x64 或 baseline ZIP 中的 `opencode.exe` 放在 `%LOCALAPPDATA%\Programs\OpenCode` 或 `%USERPROFILE%\.opencode\bin`。不支持 AVX2 的 CPU 仅允许 baseline | Chat Completions，`/v1/chat/completions` |

另支持标准 `%APPDATA%\npm\node_modules` 下厂商原生包的平铺或嵌套安装。Codex 使用 `@openai/codex-win32-x64` 中的完整 vendor 包。Claude Code 使用 `@anthropic-ai/claude-code-win32-x64`，OpenCode 使用 `@opencode/cli-windows-x64` 或其 `-baseline` 包。后两者也检查对应主包安装后生成的原生 EXE。脚本、全局自定义前缀、未核验复制品或网络目录均不作为替代入口。

可用 PowerShell 的 `Get-FileHash -LiteralPath $path -Algorithm SHA256` 核对所选程序，`$path` 为本机 EXE 的完整路径。比对[大小及主程序摘要](../../crates/runtime/src/cli/windows.rs)与 [Codex 附属文件清单](../../crates/runtime/src/cli/codex-windows-x64.sha256)。完整性核对覆盖 Codex 的隔离、执行及资源组件。每次进入控制台会重新查找程序，启动前再次校验并持有只读句柄。此处不提供下载执行脚本。

## 连接方式与数据

- **保留登录**沿用原版账户和本地配置，只传必要的路径及相应工具的有效配置目录。千潭阁不读取登录文件、令牌或账户余额。用户本人在原版界面检查实际服务商、账号、授权与费用。仅依靠自定义脚本、代理、环境密钥或非本地目录的登录可能不可用。
- **独立 API**在控制台输入完整 HTTPS 地址和准确模型 ID，确认后再输入本次密钥。输入不回显。前台辅助进程使用本次服务地址与 Key，厂商进程只得到本机回环端点与随机口令。每次使用单独的 HOME、USERPROFILE、APPDATA、LOCALAPPDATA、XDG、临时目录及工具配置，不注销原有账号。策略、目录或校验有冲突时停止，不改用其他账户。只适用于获准自主选择服务的非受管个人环境。参看[完整协议与费用说明](交互式CLI使用与验收.md)。
- **人工审批**保留原版登录和信任提示。控制台独立分配，拒绝管道代答。后台通过 [Job Object](https://learn.microsoft.com/windows/win32/procthread/job-objects)管理本次进程树。选择共享目录或 UNC 路径时，请核对实际位置和可修改项目内容的人员。目录信任不改变系统权限或原版工具的运行要求。
- **本机数据**位于 `%LOCALAPPDATA%\com.water555.thousandponds\local-v1`。SQLite 包含任务、正文、服务信息与凭据随机引用，不加密正文。应用检查目录 ACL、数据库相关文件和锁文件，拒绝不安全链接。备份前退出后台，保留完整目录。独立 API 临时目录位于同级的 `terminal-v1\session-*`。正常结束时清理，强杀或断电后可能残留。确认没有会话使用后再处理。
- **服务凭据**由 [Windows 凭据管理器](https://learn.microsoft.com/windows/win32/api/wincred/nf-wincred-credwritew)保存为当前用户本机通用凭据 `thousandponds.responses.v1/<随机 UUID>`。地址、模型、Key 的 UTF-8 字节加两个分隔符合计最多 2560 字节。超过限制或系统拒绝时保存失败，不回退到明文。备份数据库不能迁移凭据。
- **卸载**前先关闭登录启动，需要清除服务凭据时先解除所有助手的相关服务绑定。退出所有终端和托盘后台后，从 Windows「设置 → 应用」卸载。标准[卸载器](https://github.com/tauri-apps/tauri/blob/tauri-cli-v2.13.1/crates/tauri-bundler/src/bundle/windows/nsis/installer.nsi#L647-L653)会删除同名登录项，默认保留用户数据。删除应用数据不会同时清除系统凭据。永久清理时，在凭据管理器中仅处理经本人确认属于本应用、且不再需要的条目。不要删除厂商登录项或仍在使用的配置。

## 升级

已安装的旧预览版没有更新入口。首次升级须核对发布来源，保存工作并退出托盘和终端，再为同一用户安装具备更新功能的版本。无需先卸载或清空数据。后续可在「全局设置 → 软件更新」中主动检查。普通开发构建会明确显示未配置签名。渠道、签名、失败恢复和一次性测试见[桌面更新](桌面更新.md)。

## 重复验证

[自动验证](../../.github/workflows/windows-x64.yml)只在公开仓库的此开发分支使用标准 Windows Server 2022 运行器。脚本只对没有安装、数据、旧登录项和同名进程的空白用户运行。请勿在日常用户下运行，也不要传入来源不明的安装包。以下命令接续前面的构建步骤。凭据测试只创建、核对并删除一条随机的合成凭据。

~~~powershell
./scripts/windows_smoke.ps1 -Installer $setup.FullName -ConfirmDisposable
cargo test --release --workspace --locked
cargo test --release --locked -p thousandponds-runtime --lib credentials::tests::native_keychain_round_trip -- --ignored --exact
cargo test --release --locked --manifest-path desktop/src-tauri/Cargo.toml
~~~

[冒烟脚本](../../scripts/windows_smoke.ps1)只为本次已安装的测试进程临时启用[本机 WebView2 测试端口](https://learn.microsoft.com/microsoft-edge/webview2/how-to/playwright)，通过 [Playwright](../../desktop/tests/windows-webview.mjs)操作内置页面。测试不输入凭据，不勾选项目授权，不调用真实服务。登录启动切换会修改该一次性用户的 HKCU。卸载检查会留下空白测试库，下次需换新用户。

[原版包预检](../../scripts/windows_cli_fixture.py)仅在一次性 Windows CI 中下载并按固定 SHA-512 校验 npm 归档，只解出需要的文件。测试经过前台查找、过滤后的辅助进程环境和各工具启动参数构造。不会启动厂商程序或代答登录、信任与执行提示。

## 2026 年 12 月 18 日验收记录

本次验证以 [`bdf167f`](https://github.com/wsw12321/thousandponds/commit/bdf167fac0a4648e74d2bf04a8cda5edfcbbf5e7) 的程序和测试为准。使用一次性 Windows Server 2022 x64 桌面、MSVC、Rust 1.100.1、Node.js 24 和模拟服务。构建与安装过程需要获取依赖，验证模型请求只使用本机替身。未登录个人账号，也未读取真实凭据。

| 范围 | 实测结果 |
| --- | --- |
| 原生构建与安装 | 通过。构建未签名的 x64 NSIS 安装包，以当前用户安装并核对注册信息。卸载移除应用、卸载登记和启动项，保留用户数据库。 |
| 安装后的桌面入口 | 通过。启动已安装的程序，验证隐藏启动、再次启动恢复同一窗口、WebView2 显示 React 页面、交互式 CLI 未授权时禁止选择项目、取消、切换登录启动、关窗后台待命、再次恢复。SQLite 完整性检查和零业务记录检查通过。 |
| 工作线程与凭据 | 工作区 71 项通过，含模拟上游、崩溃恢复、中文路径、目录权限、原生控制台和进程树。另有 8 项桌面外壳测试及 1 项系统临时凭据读写删除测试通过。Unix 专用的单次 CLI 集成测试跳过。 |
| 三款原版程序 | 另行执行原版包预检，1 项测试覆盖 Codex、Claude Code、OpenCode 各自的保留登录与独立 API，6 组启动配置均通过。未执行厂商 TUI，不能据此确认登录、计费或审批流程。 |
| Linux 回归 | Rust 工作区 65 项、Tauri 外壳 8 项、Playwright 页面 16 项通过。原版单次 CLI 集成测试需要三款指定程序、bwrap 和 socat，本次未运行。 |
| 交叉构建与其他平台 | Linux 上另行生成 `x86_64-pc-windows-gnu` 未签名包，校验 NSIS 归档、解包后的 AMD64 主程序和 WebView2Loader.dll。此 GNU 包未上机运行。macOS 预检脚本 7 项通过，未在 Mac 上运行应用。 |

**安装包校验**　[原生验证日志](https://github.com/wsw12321/thousandponds/actions/runs/50223645050)中记录的 MSVC 安装包 SHA-256 为 `e2f0c52490db9d2793cd7110138e9679aaa5f821e434a1dd80c5378eb46541f1`。工作流没有上传二进制，运行器回收后无该文件下载。Linux 交叉构建的 GNU 安装包 SHA-256 为 `7774522fb2fcee3ef418042f2761d1f6c8640d42266c71a8103c0952a6e9597f`。两者不可互用摘要或实测结论。

**复测过程**　[首轮](https://github.com/wsw12321/thousandponds/actions/runs/50220960228)暴露了界面控件发现超时、崩溃测试路径和进程退出判断问题。改用进程与窗口句柄定位、已安装 WebView2 的页面操作、绝对目录和进程实际退出检查。[第二轮](https://github.com/wsw12321/thousandponds/actions/runs/50222669507)通过安装及桌面流程，在预检时暴露出清理环境后的系统目录解析问题。修复保留了必要的系统路径展开变量，并在独立 API 进程启动前再次清空环境、设置本次私有目录。

## 仍需人工完成

1. 在独立的 Windows 10/11 x64 测试桌面核对中文路径、显示缩放、托盘打开与退出、重新登录后隐藏启动、更新及卸载。缺少 WebView2 的设备单独检查引导器。若系统策略拒绝安装或启动，记录该限制。
2. 在未登录的空白测试用户、无敏感文件的中文项目中，对三款原版程序各做两遍。保留登录模式只确认能看到原版界面或登录提示，随后退出。独立 API 模式仅使用经授权的 HTTPS 模拟上游与合成标记，核对地址、模型、隐藏输入和审批提示，拒绝实际更改。结束后检查该会话进程和临时目录消失，再开保留登录模式确认没有继承临时服务。禁止用脚本自动同意。
3. 真实订阅、真实 Key、真实计费、签名与公开发行需要另行授权。本次不执行这些操作。
