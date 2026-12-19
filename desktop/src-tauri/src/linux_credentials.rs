//! Explicit owner actions only. The native side determines and confirms the
//! entire installation plan. No shell, package, path or arguments cross IPC.
mod service;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use service::Service;
use std::{
    ffi::CString,
    fs,
    os::unix::fs::MetadataExt,
    process::{Command, Stdio},
    sync::Mutex,
};
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use thousandponds_runtime::credentials::{SecretTool, secret_tool_status};

const PKEXEC: &str = "/usr/bin/pkexec";
const APT: &str = "/usr/bin/apt-get";
const CANCELLED: &str = "已取消安装。";
const DENIED: &str = "未获系统授权。请检查桌面 PolicyKit 授权代理和系统安全策略，或联系管理员。";
const FAILED: &str = "安装未完成。请在系统软件管理器中检查软件源、网络和其他安装任务后重试。";
const ACTIVATION_FAILED: &str = "桌面未能启动 Secret Service。";
static BUSY: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    LinuxCredentialStatus {},
    InstallLinuxCredentials {},
    ActivateLinuxCredentials {},
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Installer {
    Apt,
    Unsupported,
    Restricted,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
struct Status {
    tool: SecretTool,
    service: Service,
    installer: Installer,
    packages: &'static [&'static str],
    message: Option<&'static str>,
}

fn supported_distribution(release: &str) -> bool {
    let mut ids = release.lines().filter_map(|line| line.strip_prefix("ID="));
    matches!(
        ids.next(),
        Some("debian" | "ubuntu" | "\"debian\"" | "\"ubuntu\"" | "'debian'" | "'ubuntu'")
    ) && ids.next().is_none()
}

fn system_executable(path: &str, setuid: bool) -> bool {
    fs::symlink_metadata(path).is_ok_and(|f| {
        f.is_file() && f.uid() == 0 && f.mode() & 0o022 == 0 && (!setuid || f.mode() & 0o4000 != 0)
    }) && CString::new(path).is_ok_and(|path| {
        // SAFETY: path is a live, NUL-terminated string.
        unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
    })
}

fn installer() -> Installer {
    if !fs::read_to_string("/etc/os-release").is_ok_and(|s| supported_distribution(&s)) {
        return Installer::Unsupported;
    }
    // SAFETY: only querying the caller's identity and no_new_privs flag.
    if unsafe {
        libc::getuid() == 0
            || libc::geteuid() == 0
            || libc::prctl(libc::PR_GET_NO_NEW_PRIVS, 0, 0, 0, 0) != 0
    } {
        return Installer::Restricted;
    }
    if !system_executable(APT, false) || !system_executable(PKEXEC, true) {
        return Installer::Unavailable;
    }
    Installer::Apt
}

fn packages(tool: SecretTool, service: Service, installer: Installer) -> &'static [&'static str] {
    use SecretTool::*;
    use Service as S;
    match (installer, tool, service) {
        (Installer::Apt, Missing, S::Missing) => &["libsecret-tools", "gnome-keyring"],
        (Installer::Apt, Ready, S::Missing) => &["gnome-keyring"],
        (Installer::Apt, Missing, S::Ready | S::Inactive | S::Locked | S::Unconfigured) => {
            &["libsecret-tools"]
        }
        _ => &[],
    }
}

fn diagnose(activate: bool) -> Status {
    let tool = secret_tool_status();
    let service = service::check(activate);
    let installer = installer();
    Status {
        tool,
        service,
        installer,
        packages: packages(tool, service, installer),
        message: None,
    }
}

// A working secret-tool alone cannot store a grant. Check the session before
// sending the user to the browser, without starting or unlocking the keyring.
pub(super) fn can_start_connect() -> bool {
    can_store(secret_tool_status(), service::check(false))
}

fn can_store(tool: SecretTool, service: Service) -> bool {
    tool == SecretTool::Ready
        && matches!(
            service,
            Service::Ready | Service::Inactive | Service::Unconfigured | Service::Locked
        )
}

// AppImage's loader, GTK modules, bundled tools and any APT_CONFIG must
// stay out of the host process. PolicyKit contacts its own system bus.
fn host_environment(command: &mut Command) {
    command
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin");
}

fn install_command(plan: &Status) -> Command {
    let mut command = Command::new(PKEXEC);
    host_environment(&mut command);
    command
        .args([
            "--disable-internal-agent",
            APT,
            "install",
            "--assume-yes",
            "--no-remove",
            "--no-upgrade",
            "--no-install-recommends",
        ])
        .args(plan.packages)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn confirm<R: Runtime>(app: &AppHandle<R>, plan: &Status) -> bool {
    let Some(window) = app.get_webview_window("main") else {
        return false;
    };
    let integration = if plan.packages.contains(&"gnome-keyring") {
        "gnome-keyring 软件包可能自带桌面登录启动项。"
    } else {
        ""
    };
    app.dialog()
        .message(format!(
            "将通过 APT 安装 {} 及必要依赖，并按需请求桌面启动 Secret Service。{integration}\n\n请仅在系统授权窗口输入密码。千潭阁不会接收密码或另行设置登录启动项。",
            plan.packages.join("、")
        ))
        .title("安装系统凭证库")
        .parent(&window)
        .buttons(MessageDialogButtons::OkCancelCustom("继续安装".into(), "取消".into()))
        .blocking_show()
}

fn run(
    request: Request,
    diagnose: impl Fn(bool) -> Status,
    confirm: impl FnOnce(&Status) -> bool,
    install: impl FnOnce(&Status) -> Option<i32>,
) -> Status {
    let mut current = diagnose(false);
    let mut installed = false;
    match request {
        Request::LinuxCredentialStatus {} => return current,
        Request::ActivateLinuxCredentials {} if current.service != Service::Inactive => {
            return current;
        }
        Request::ActivateLinuxCredentials {} => (),
        Request::InstallLinuxCredentials {} => {
            if current.packages.is_empty() {
                current.message = Some("当前没有可自动安装的组件，请检查凭证库状态。");
                return current;
            }
            if !confirm(&current) {
                current.message = Some(CANCELLED);
                return current;
            }
            // Never broaden an approved plan when the desktop changes behind a dialog.
            let mut checked = diagnose(false);
            if checked.packages != current.packages {
                checked.message = Some("系统状态已变化，请重新确认安装内容。");
                return checked;
            }
            let code = install(&checked);
            current = diagnose(false);
            current.message = match code {
                Some(0) => None,
                Some(126) => Some(CANCELLED),
                Some(127) => Some(DENIED),
                _ => Some(FAILED),
            };
            if current.message.is_some() {
                return current;
            }
            installed = true;
        }
    }
    if current.service == Service::Inactive {
        current = diagnose(true);
    }
    if installed && (current.tool != SecretTool::Ready || current.service == Service::Missing) {
        current.message = Some("安装后仍未检测到所需组件，请在系统软件管理器中检查安装状态。");
    } else if matches!(
        current.service,
        Service::Inactive | Service::Unavailable | Service::NoSession
    ) {
        current.message = Some(ACTIVATION_FAILED);
    } else if installed {
        current.message = Some("软件包安装完成。");
    }
    current
}

pub(super) fn dispatch<R: Runtime>(app: &AppHandle<R>, request: &Value) -> Option<Value> {
    if request.as_object()?.len() != 1 {
        return None;
    }
    let action = Request::deserialize(request).ok()?;
    let Ok(_guard) = BUSY.try_lock() else {
        return Some(json!({"ok":false, "error":"已有凭证库操作正在进行，请稍后重新检查。"}));
    };
    let status = run(
        action,
        diagnose,
        |plan| confirm(app, plan),
        |plan| install_command(plan).status().ok()?.code(),
    );
    Some(json!({"ok":true, "credentials":status}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use Request::*;
    use std::cell::Cell;

    fn status(tool: SecretTool, service: Service) -> Status {
        let installer = Installer::Apt;
        Status {
            tool,
            service,
            installer,
            packages: packages(tool, service, installer),
            message: None,
        }
    }

    #[test]
    fn connect_requires_a_tool_and_a_service_but_allows_first_use() {
        use Service::*;
        for service in [Ready, Inactive, Unconfigured, Locked] {
            assert!(can_store(SecretTool::Ready, service));
            assert!(!can_store(SecretTool::Missing, service));
            assert!(!can_store(SecretTool::Unsafe, service));
        }
        for service in [Missing, Denied, NoSession, Unavailable] {
            assert!(!can_store(SecretTool::Ready, service));
        }
    }

    #[test]
    fn release_id_is_an_exact_allowlist() {
        for release in ["ID=ubuntu\nID_LIKE=debian", "ID=\"debian\"", "ID='ubuntu'"] {
            assert!(supported_distribution(release));
        }
        for release in [
            "",
            "ID_LIKE=debian",
            "ID=mint\nID_LIKE=ubuntu",
            "ID=debian\nID=unknown",
            "ID=ubuntu;echo shell",
            "ID=$(id)",
            "ID=debian-test",
        ] {
            assert!(!supported_distribution(release));
        }
    }

    #[test]
    fn never_replace_a_service_or_guess_when_state_is_uncertain() {
        use SecretTool as T;
        use Service as S;
        for service in [S::Ready, S::Inactive, S::Locked, S::Unconfigured] {
            assert_eq!(status(T::Missing, service).packages, ["libsecret-tools"]);
            assert!(status(T::Ready, service).packages.is_empty());
        }
        assert_eq!(status(T::Ready, S::Missing).packages, ["gnome-keyring"]);
        assert!(status(T::Unsafe, S::Missing).packages.is_empty());
        for service in [S::Denied, S::Unavailable, S::NoSession] {
            assert!(status(T::Missing, service).packages.is_empty());
        }
        for installer in [
            Installer::Unavailable,
            Installer::Unsupported,
            Installer::Restricted,
        ] {
            assert!(packages(T::Missing, S::Missing, installer).is_empty());
        }
    }

    #[test]
    fn fixed_host_install_drops_appimage_environment() {
        let cmd = install_command(&status(SecretTool::Missing, Service::Missing));
        assert_eq!(cmd.get_program(), PKEXEC);
        assert_eq!(cmd.get_current_dir().unwrap(), std::path::Path::new("/"));
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            [
                "--disable-internal-agent",
                "/usr/bin/apt-get",
                "install",
                "--assume-yes",
                "--no-remove",
                "--no-upgrade",
                "--no-install-recommends",
                "libsecret-tools",
                "gnome-keyring"
            ]
        );
        let mut probe = Command::new("/usr/bin/env");
        for key in [
            "APPDIR",
            "APPIMAGE",
            "LD_LIBRARY_PATH",
            "LD_PRELOAD",
            "APT_CONFIG",
            "PATH",
            "GTK_PATH",
            "GIO_EXTRA_MODULES",
            "DBUS_SYSTEM_BUS_ADDRESS",
        ] {
            probe.env(key, "/tmp/.mount_fixture");
        }
        host_environment(&mut probe);
        assert_eq!(
            probe.output().unwrap().stdout,
            b"PATH=/usr/sbin:/usr/bin:/sbin:/bin\n"
        );
    }

    #[test]
    fn only_explicit_actions_can_prompt_or_request_activation() {
        for (request, service) in [
            (LinuxCredentialStatus {}, Service::Missing),
            (LinuxCredentialStatus {}, Service::Inactive),
            (ActivateLinuxCredentials {}, Service::Missing),
            (InstallLinuxCredentials {}, Service::Locked),
            (InstallLinuxCredentials {}, Service::Ready),
        ] {
            let before = status(SecretTool::Ready, service);
            let result = run(
                request,
                |activate| {
                    assert!(!activate);
                    before
                },
                |_| panic!("unexpected confirmation"),
                |_| panic!("unexpected install"),
            );
            assert_eq!(result.service, before.service);
        }
    }

    #[test]
    fn cancellation_or_a_changed_plan_never_reaches_pkexec() {
        let before = status(SecretTool::Missing, Service::Missing);
        let result = run(
            InstallLinuxCredentials {},
            |_| before,
            |_| false,
            |_| panic!(),
        );
        assert_eq!(result.message, Some(CANCELLED));
        let next = Cell::new(before);
        let result = run(
            InstallLinuxCredentials {},
            |_| next.get(),
            |_| {
                next.set(status(SecretTool::Missing, Service::Ready));
                true
            },
            |_| panic!(),
        );
        assert_eq!(result.packages, ["libsecret-tools"]);
        assert!(result.message.unwrap().contains("状态已变化"));
    }

    #[test]
    fn errors_and_even_zero_exit_require_a_fresh_check() {
        let before = status(SecretTool::Missing, Service::Missing);
        for (exit, expected) in [
            (Some(126), CANCELLED),
            (Some(127), DENIED),
            (Some(100), FAILED),
            (None, FAILED),
            (Some(0), "仍未检测到"),
        ] {
            let checks = Cell::new(0);
            let result = run(
                InstallLinuxCredentials {},
                |activate| {
                    assert!(!activate);
                    checks.set(checks.get() + 1);
                    before
                },
                |_| true,
                |_| exit,
            );
            assert_eq!(checks.get(), 3);
            assert!(result.message.unwrap().contains(expected));
        }
    }

    #[test]
    fn activation_is_requested_once_after_install_and_failure_is_visible() {
        let next = Cell::new(status(SecretTool::Missing, Service::Missing));
        let result = run(
            InstallLinuxCredentials {},
            |activate| {
                if activate {
                    assert_eq!(next.get().service, Service::Inactive);
                    next.set(status(SecretTool::Ready, Service::Unavailable));
                }
                next.get()
            },
            |_| true,
            |_| {
                next.set(status(SecretTool::Ready, Service::Inactive));
                Some(0)
            },
        );
        assert_eq!(result.message, Some(ACTIVATION_FAILED));
        assert!(result.packages.is_empty());
    }
}
