//! Foreground-only handoff. The webview cannot supply a command, directory or credential.
#[cfg(unix)]
use aws_lc_rs::digest;
use serde::Deserialize;
use serde_json::Value;
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
};
#[cfg(unix)]
use std::{
    fs::{self, File},
    io::Read,
    os::unix::fs::PermissionsExt,
};
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_dialog::{DialogExt, FilePath, MessageDialogButtons};
use thousandponds_runtime::{app::Desktop, interactive};

const FLAG: &str = "--native-tui";
const INVALID: &str = "请重新选择工具和连接方式，并确认本次授权。";
const FAILED: &str = "无法打开受支持的本机终端，请检查安装及图形环境。";
const DIRECTORY: &str = "请选择有效的工作目录。";
static PICKING: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    OpenInteractive {
        backend: String,
        mode: String,
        authorized: bool,
    },
}

fn supported(backend: &str, mode: &str) -> bool {
    matches!(backend, "codex" | "claude" | "opencode") && matches!(mode, "login" | "api")
}

fn selection(request: Value) -> Result<(String, String), &'static str> {
    let Request::OpenInteractive {
        backend,
        mode,
        authorized,
    } = serde_json::from_value(request).map_err(|_| INVALID)?;
    if !authorized || !supported(&backend, &mode) {
        return Err(INVALID);
    }
    Ok((backend, mode))
}

pub(super) fn run_helper(mut args: Vec<OsString>) -> Option<i32> {
    if args.first()?.as_os_str() != FLAG {
        return None;
    }
    args.remove(0);
    let [tool, mode, dir] = args.as_slice() else {
        return Some(2);
    };
    if !supported(tool.to_str().unwrap_or(""), mode.to_str().unwrap_or(""))
        || !Path::new(dir).is_absolute()
    {
        return Some(2);
    }
    // The independent console may outlive the tray app that launched it.
    #[cfg(any(windows, target_os = "linux"))]
    let Ok(_session) = super::update_platform::shared() else {
        return Some(2);
    };
    Some(interactive::terminal_main(args))
}

fn directory(picked: Option<FilePath>) -> Result<PathBuf, &'static str> {
    match picked {
        None => Err("已取消选择工作目录，未打开终端。"),
        Some(FilePath::Path(p)) if p.is_absolute() => Ok(p),
        _ => Err(DIRECTORY),
    }
}

fn pick<R: Runtime>(app: &AppHandle<R>, title: &str) -> Result<Option<FilePath>, String> {
    // dispatch runs on a blocking worker. The plugin presents the picker on the UI thread.
    let window = app.get_webview_window("main").ok_or(DIRECTORY)?;
    Ok(app
        .dialog()
        .file()
        .set_parent(&window)
        .set_title(title)
        .blocking_pick_folder())
}

pub(super) fn pick_project<R: Runtime>(app: &AppHandle<R>) -> Result<Option<Vec<PathBuf>>, String> {
    let _guard = PICKING.try_lock().map_err(|_| "请先完成上一次目录选择。")?;
    // Pass the original paths to the shared resolver, including links and
    // junctions. Never silently drop an entry from a selection.
    let window = app.get_webview_window("main").ok_or(DIRECTORY)?;
    let picked = app
        .dialog()
        .file()
        .set_parent(&window)
        .set_title("为本次助手任务选择项目目录（可多选）")
        .blocking_pick_folders();
    picked
        .map(|items| {
            items
                .into_iter()
                .map(|item| match item {
                    FilePath::Path(path) if path.is_absolute() => Ok(path),
                    _ => Err(DIRECTORY.to_owned()),
                })
                .collect()
        })
        .transpose()
}

pub(super) fn open<R: Runtime>(
    app: &AppHandle<R>,
    host: &Desktop,
    request: Value,
) -> Result<(), String> {
    let (backend, mode) = selection(request)?;
    let _guard = PICKING.try_lock().map_err(|_| "请先完成上一次目录选择。")?;
    // Cover the picker, preflight and launch until the child has actually exited.
    #[cfg(any(windows, target_os = "linux"))]
    let session = super::update_platform::shared()?;
    let picked = directory(pick(app, "选择项目目录")?)?;
    let window = app.get_webview_window("main").ok_or(DIRECTORY)?;
    let (dir, identity) = host.trust_interactive(&picked, |target| {
        app.dialog()
            .message(format!(
                "实际目录\n{}\n\n此目录和子目录将自动受信任。其他人可能修改其中的代码或配置。可在全局设置中撤销信任。原版工具的权限仍需单独确认。",
                interactive::display_directory(target)
            ))
            .parent(&window)
            .title("信任项目目录？")
            .buttons(MessageDialogButtons::OkCancelCustom("信任目录".into(), "取消".into()))
            .blocking_show()
    })?;
    interactive::check(&backend, &mode, &dir, &identity)?;
    let exe = env::current_exe().map_err(|_| FAILED)?;
    #[cfg(unix)]
    let mut command = launch(
        verified_terminal()?,
        &exe.canonicalize().map_err(|_| FAILED)?,
        &backend,
        &mode,
        &dir,
        |k| env::var_os(k),
    )?;
    #[cfg(windows)]
    let mut command = windows_helper(&exe, &backend, &mode, &dir)?;
    let mut child = command
        .env(interactive::PROJECT_IDENTITY, identity)
        .spawn()
        .map_err(|_| FAILED)?;
    // A successful spawn acknowledges the request, not the CLI session.
    std::thread::spawn(move || {
        let _ = child.wait();
        #[cfg(any(windows, target_os = "linux"))]
        drop(session);
    });
    Ok(())
}

#[cfg(windows)]
fn local_drive(path: &Path) -> bool {
    path.is_absolute()
        && matches!(path.components().next(), Some(std::path::Component::Prefix(p))
            if matches!(p.kind(), std::path::Prefix::Disk(_)))
}

// The same GUI binary allocates a fresh Windows console in --native-tui mode.
// Never launch a shell, a file association or a terminal found via PATH.
#[cfg(windows)]
fn windows_helper(exe: &Path, backend: &str, mode: &str, dir: &Path) -> Result<Command, String> {
    if !supported(backend, mode)
        || !dir.is_absolute()
        || !local_drive(exe)
        || !exe
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        return Err(FAILED.into());
    }
    let mut cmd = Command::new(exe);
    cmd.env_clear()
        .current_dir(exe.parent().ok_or(FAILED)?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([FLAG, backend, mode])
        .arg(dir);
    interactive::windows_helper_environment(&mut cmd, backend, mode)?;
    Ok(cmd)
}

#[cfg(unix)]
struct Terminal {
    path: &'static str,
    size: u64,
    sha256: &'static str,
    args: &'static [&'static str],
}

// Debian 13 xterm 398-1 amd64. Do not follow alternatives to unreviewed wrappers.
#[cfg(unix)]
const XTERM: Terminal = Terminal {
    path: "/usr/bin/xterm",
    size: 911_192,
    sha256: "141372c1b48f0becdacc5649bbcbb0b26bb059c2e31f4a905c96ed0bdbad9b1d",
    args: &[
        // Use fontconfig fallback for CJK approval prompts, not the bitmap default.
        "-fa",
        "monospace",
        "-fs",
        "12",
        "+ls",
        "+lc",
        "-u8",
        "+l",
        "-xrm",
        "*logInhibit:true",
        "-xrm",
        "*allowSendEvents:false",
        "-xrm",
        "*allowWindowOps:false",
        "-e",
    ],
};

// WezTerm 20240203-110809-5046fc22, official universal app. No user Lua or existing mux.
#[cfg(unix)]
const WEZTERM: Terminal = Terminal {
    path: "/Applications/WezTerm.app/Contents/MacOS/wezterm-gui",
    size: 136_679_296,
    sha256: "994efe1b96a5d02df9405ef95f22f1836d34f9474a99b7c768b152e47e0dca7b",
    args: &[
        "--skip-config",
        "--config",
        "check_for_updates=false",
        "--config",
        "default_prog={'/usr/bin/false'}",
        "start",
        "--always-new-process",
        "--no-auto-connect",
        "--",
    ],
};

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|m| {
        let mode = m.permissions().mode();
        m.is_file() && mode & 0o111 != 0 && mode & 0o6022 == 0
    })
}

#[cfg(unix)]
fn matches_digest(path: &Path, pin: &Terminal) -> std::io::Result<bool> {
    if path.canonicalize()? != path || !executable(path) {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    if file.metadata()?.len() != pin.size {
        return Ok(false);
    }
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let size = file.read(&mut buf)?;
        if size == 0 {
            break;
        }
        hash.update(&buf[..size]);
    }
    Ok(hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        == pin.sha256)
}

#[cfg(unix)]
fn verified_terminal() -> Result<&'static Terminal, &'static str> {
    let (terminal, message) = match (env::consts::OS, env::consts::ARCH) {
        ("linux", "x86_64") => (
            &XTERM,
            "请安装受支持的 Debian 13 xterm 398-1 (amd64) 原版程序。",
        ),
        ("macos", "x86_64" | "aarch64") => (
            &WEZTERM,
            "请将官方 WezTerm 20240203-110809-5046fc22 安装到“应用程序”文件夹。",
        ),
        _ => return Err(FAILED),
    };
    if !matches_digest(Path::new(terminal.path), terminal).unwrap_or(false) {
        return Err(message);
    }
    #[cfg(target_os = "macos")]
    {
        let requirement = r#"=anchor apple generic and identifier "com.github.wez.wezterm" and certificate leaf[subject.OU] = "P4A6FU9KZ3""#;
        let verified = Command::new("/usr/bin/codesign")
            .env_clear()
            .args([
                "--verify",
                "--strict",
                "-R",
                requirement,
                "/Applications/WezTerm.app",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !verified.is_ok_and(|status| status.success()) {
            return Err("WezTerm 未通过系统签名和开发者身份校验。");
        }
    }
    Ok(terminal)
}

#[cfg(unix)]
fn launch(
    terminal: &Terminal,
    exe: &Path,
    backend: &str,
    mode: &str,
    dir: &Path,
    get: impl Fn(&str) -> Option<OsString>,
) -> Result<Command, &'static str> {
    if !executable(Path::new("/usr/bin/false")) || !exe.is_absolute() || !executable(exe) {
        return Err(FAILED);
    }
    let mut cmd = Command::new(terminal.path);
    cmd.env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // xterm 398 falls back to SHELL after exec failure, even with multiple -e args.
        .env("SHELL", "/usr/bin/false")
        .args(terminal.args)
        .arg(exe)
        .args([FLAG, backend, mode])
        .arg(dir);
    let absolute = |p: &Path| {
        p.is_absolute()
            && p.to_str().is_some_and(|s| !s.contains(char::is_control))
            && !p
                .components()
                .any(|part| part == std::path::Component::ParentDir)
    };
    let path: Vec<_> = env::split_paths(&get("PATH").unwrap_or_default())
        .filter(|p| absolute(p))
        .collect();
    if path.is_empty() {
        cmd.env("PATH", "/usr/bin:/bin");
    } else {
        cmd.env("PATH", env::join_paths(path).map_err(|_| FAILED)?);
    }
    for name in [
        "HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG",
        "OPENCODE_DB",
        "XAUTHORITY",
    ] {
        if (name == "CODEX_HOME" && (backend, mode) != ("codex", "login"))
            || (name == "CLAUDE_CONFIG_DIR" && (backend, mode) != ("claude", "login"))
            || (name.starts_with("OPENCODE_") && (backend, mode) != ("opencode", "login"))
            || (name == "XAUTHORITY" && !cfg!(target_os = "linux"))
        {
            continue;
        }
        if let Some(value) = get(name) {
            if !absolute(Path::new(&value)) {
                return Err("本机用户目录或终端环境路径无效。");
            }
            cmd.env(name, value);
        }
    }
    for name in ["LANG", "LC_CTYPE", "LC_ALL"] {
        if let Some(value) = get(name).filter(|v| {
            v.to_str().is_some_and(|s| {
                s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
            })
        }) {
            cmd.env(name, value);
        }
    }
    if terminal.path == XTERM.path {
        let display = get("DISPLAY")
            .and_then(|s| s.into_string().ok())
            .ok_or(FAILED)?;
        let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        if !display
            .strip_prefix(':')
            .is_some_and(|s| match s.split_once('.') {
                Some((display, screen)) => number(display) && number(screen),
                None => number(s),
            })
        {
            return Err("请使用本地 X11 或 XWayland 图形会话。");
        }
        cmd.env("DISPLAY", display);
    }
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[cfg(unix)]
    use std::{collections::HashMap, os::unix::fs::symlink};

    #[test]
    fn only_accepts_a_fresh_choice_without_commands_paths_or_secrets() {
        let template =
            json!({"op":"open_interactive","backend":"codex","mode":"api","authorized":true});
        for backend in ["codex", "claude", "opencode"] {
            for mode in ["login", "api"] {
                let mut req = template.clone();
                req["backend"] = json!(backend);
                req["mode"] = json!(mode);
                assert_eq!(selection(req).unwrap(), (backend.into(), mode.into()));
            }
        }
        for (key, value) in [
            ("backend", json!("responses")),
            ("mode", json!("api --yes")),
            ("authorized", json!(false)),
            ("authorized", json!("true")),
            ("directory", json!("/tmp")),
            ("args", json!([])),
            ("apiKey", json!("fixture-secret")),
            ("model", json!("model")),
        ] {
            let mut req = template.clone();
            req[key] = value;
            assert_eq!(selection(req), Err(INVALID));
        }
        for key in ["op", "backend", "mode", "authorized"] {
            let mut req = template.clone();
            req.as_object_mut().unwrap().remove(key);
            assert_eq!(selection(req), Err(INVALID));
        }
    }

    #[test]
    fn helper_rejects_extra_or_unexpected_arguments_before_gui_start() {
        assert_eq!(run_helper(vec![]), None);
        assert_eq!(run_helper(vec!["--background".into()]), None);
        for args in [
            vec![FLAG],
            vec![FLAG, "codex", "api", "/tmp", "--help"],
            vec![FLAG, "sh", "login", "/tmp"],
            vec![FLAG, "claude", "--version", "/tmp"],
            vec![FLAG, "opencode", "login", "relative"],
        ] {
            assert_eq!(
                run_helper(args.into_iter().map(Into::into).collect()),
                Some(2)
            );
        }
    }

    #[test]
    fn cancel_and_invalid_native_paths_never_grant_access() {
        assert!(directory(None).unwrap_err().contains("已取消"));
        assert_eq!(
            directory(Some(FilePath::Path("relative".into()))),
            Err(DIRECTORY)
        );
        assert_eq!(
            directory(Some(FilePath::Url("file:///tmp".parse().unwrap()))),
            Err(DIRECTORY)
        );
    }

    #[cfg(windows)]
    #[test]
    fn picker_hands_unc_and_verbatim_paths_to_the_shared_resolver() {
        for path in [
            r"\\server\share\project",
            r"\\?\C:\special",
            r"\\?\UNC\server\share\project",
            r"C:\",
        ] {
            assert_eq!(
                directory(Some(FilePath::Path(path.into()))).unwrap(),
                Path::new(path)
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn only_the_gui_exe_receives_fixed_args_and_an_intact_native_path() {
        let exe = Path::new(r"C:\千潭 阁\thousandponds.exe");
        let dir = Path::new(r"C:\项目 & %PATH% (个人) ; --");
        for backend in ["codex", "claude", "opencode"] {
            for mode in ["login", "api"] {
                let cmd = windows_helper(exe, backend, mode, dir).unwrap();
                assert_eq!(cmd.get_program(), exe);
                assert_eq!(cmd.get_current_dir(), exe.parent());
                let args: Vec<_> = cmd.get_args().collect();
                assert_eq!(
                    args,
                    [
                        FLAG.as_ref(),
                        backend.as_ref(),
                        mode.as_ref(),
                        dir.as_os_str()
                    ]
                );
                assert!(cmd.get_envs().all(|(k, _)| !matches!(
                    k.to_str(),
                    Some("ANTHROPIC_API_KEY" | "OPENAI_API_KEY" | "OPENCODE_CONFIG_CONTENT")
                )));
            }
        }
        assert!(windows_helper(Path::new(r"C:\fake.cmd"), "codex", "api", dir).is_err());
        assert!(windows_helper(exe, "codex", "api --extra", dir).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn picker_preserves_links_and_control_characters_for_the_shared_resolver() {
        let data = tempfile::tempdir().unwrap();
        let newline = data.path().join("demo\nfolder");
        fs::create_dir(&newline).unwrap();
        assert_eq!(
            directory(Some(FilePath::Path(newline.clone()))).unwrap(),
            newline
        );
        let link = data.path().join("link");
        symlink(data.path(), &link).unwrap();
        assert_eq!(directory(Some(FilePath::Path(link.clone()))).unwrap(), link);
    }

    #[cfg(unix)]
    #[test]
    fn verify_program_bytes_and_permissions_not_just_file_name_or_size() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().canonicalize().unwrap().join("terminal");
        let pin = Terminal {
            size: 3,
            sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ..XTERM
        };
        fs::write(&path, b"abc").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(matches_digest(&path, &pin).unwrap());
        let link = data.path().join("link");
        symlink(&path, &link).unwrap();
        assert!(!matches_digest(&link, &pin).unwrap());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!matches_digest(&path, &pin).unwrap());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&path, b"xyz").unwrap();
        assert!(!matches_digest(&path, &pin).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn both_emulators_get_only_fixed_arguments_and_allowlisted_environment() {
        let get = |name: &str| {
            Some(OsString::from(match name {
                "PATH" => ".::/bin:relative:/usr/bin",
                "DISPLAY" => ":12.0",
                "LANG" => "zh_CN.UTF-8",
                "LC_ALL" | "LC_CTYPE" => return None,
                "CODEX_HOME" => "/home/test/codex",
                "CLAUDE_CONFIG_DIR" => "/home/test/claude",
                "OPENCODE_DB" => "/home/test/open.db",
                "OPENCODE_CONFIG" | "OPENCODE_CONFIG_DIR" => "/home/test/open",
                "HOME" | "XDG_CONFIG_HOME" | "XDG_DATA_HOME" | "XDG_STATE_HOME"
                | "XDG_CACHE_HOME" | "XDG_RUNTIME_DIR" | "XAUTHORITY" => "/home/test",
                _ => "fixture-secret",
            }))
        };
        let exe = env::current_exe().unwrap();
        let dir = Path::new("/tmp/我的项目 ; $()* --");
        for terminal in [&XTERM, &WEZTERM] {
            for mode in ["login", "api"] {
                let cmd = launch(terminal, &exe, "codex", mode, dir, get).unwrap();
                assert_eq!(cmd.get_program(), terminal.path);
                let args: Vec<_> = cmd.get_args().collect();
                assert_eq!(
                    args[terminal.args.len()..],
                    [
                        exe.as_os_str(),
                        FLAG.as_ref(),
                        "codex".as_ref(),
                        mode.as_ref(),
                        dir.as_os_str()
                    ]
                );
                let vars: HashMap<_, _> = cmd
                    .get_envs()
                    .map(|(k, v)| (k.to_str().unwrap(), v.unwrap().to_str().unwrap()))
                    .collect();
                assert_eq!(vars["SHELL"], "/usr/bin/false");
                assert_eq!(vars["PATH"], "/bin:/usr/bin");
                assert_eq!(vars.contains_key("CODEX_HOME"), mode == "login");
                assert!(!vars.contains_key("CLAUDE_CONFIG_DIR"));
                assert!(!vars.contains_key("OPENCODE_DB"));
                let open = launch(terminal, &exe, "opencode", mode, dir, get).unwrap();
                assert_eq!(
                    open.get_envs()
                        .any(|(k, v)| k == "OPENCODE_DB"
                            && v.is_some_and(|p| p == "/home/test/open.db")),
                    mode == "login"
                );
                assert!(!vars.values().any(|v| v.contains("fixture-secret")));
            }
        }
        assert!(
            launch(&XTERM, &exe, "codex", "api", dir, |k| {
                if k == "DISPLAY" {
                    Some("remote:0".into())
                } else {
                    get(k)
                }
            })
            .is_err()
        );
    }
}
