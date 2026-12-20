//! Use the same verified Codex as the current app-server. Build scripts run
//! only under its named offline sandbox, in a fresh, filtered copy. There is
//! no path from command output or generated files back to the original tree.
use super::{
    Job, Result, Root, TurnError,
    policy::{Operation, Permit},
};
use crate::{cli, interactive};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const UNAVAILABLE: &str = if cfg!(windows) {
    "Codex 沙箱预检或启动失败。请确认 Windows 11 支持 MXC 且策略允许使用。"
} else {
    "Codex 沙箱预检或启动失败，请检查系统沙箱支持。"
};

fn missing(program: &str) -> TurnError {
    TurnError::Failed(format!(
        "未找到适用于 Codex 沙箱的系统工具 {program}，未执行。"
    ))
}

fn unavailable() -> TurnError {
    TurnError::Failed(UNAVAILABLE.into())
}

// Never split a model string into arguments, even after approval. The first
// argument always identifies a tool from our sanitized system path.
pub(super) fn command(id: &str) -> Result<&'static [&'static str]> {
    match id {
        "node_build" => Ok(&["node", "--check", "main.js"]),
        "node_test" => Ok(&["node", "--test"]),
        "python_build" => Ok(&["python3", "-I", "-m", "compileall", "-q", "."]),
        "python_test" => Ok(&["python3", "-I", "-m", "unittest", "discover"]),
        "npm_build" => Ok(&["npm", "--offline", "--ignore-scripts", "run", "build"]),
        "npm_test" => Ok(&["npm", "--offline", "--ignore-scripts", "test"]),
        "cargo_build" => Ok(&["cargo", "build", "--offline"]),
        "cargo_test" => Ok(&["cargo", "test", "--offline"]),
        _ => Err(TurnError::Failed(super::INVALID.into())),
    }
}

#[cfg(unix)]
fn executable(program: &str) -> Result<PathBuf> {
    // macOS :minimal includes /usr/bin but cannot execute arbitrary
    // Homebrew installations or their dependency trees. Accept an exact
    // standalone Node binary, never broaden the profile to a package prefix.
    #[cfg(target_os = "macos")]
    if program == "node" {
        let standalone = PathBuf::from("/usr/local/bin/node");
        if standalone.symlink_metadata().is_ok_and(|m| m.is_file())
            && standalone.canonicalize().as_ref().ok() == Some(&standalone)
        {
            return Ok(standalone);
        }
    }
    #[cfg(target_os = "macos")]
    let folders = ["/usr/bin"];
    #[cfg(not(target_os = "macos"))]
    let folders = ["/usr/bin", "/usr/local/bin"];
    folders
        .into_iter()
        .map(|dir| Path::new(dir).join(program))
        .find(|path| path.is_file())
        .ok_or_else(|| missing(program))
}

#[cfg(windows)]
fn executable(program: &str) -> Result<PathBuf> {
    use windows_sys::Win32::UI::Shell::FOLDERID_ProgramFiles;
    let root =
        crate::windows_storage::known_folder(&FOLDERID_ProgramFiles).map_err(|_| unavailable())?;
    // npm.cmd would invoke a host command interpreter. Use the system Node
    // distribution's JavaScript entry point inside the sandbox instead.
    let choices: &[&str] = match program {
        "node" | "npm" => &[r"nodejs\node.exe"],
        "python3" => &[
            r"Python314\python.exe",
            r"Python313\python.exe",
            r"Python312\python.exe",
        ],
        "cargo" => &[r"Rust stable MSVC 1.0\bin\cargo.exe"],
        _ => return Err(unavailable()),
    };
    choices
        .iter()
        .map(|name| root.join(name))
        .find(|path| crate::windows_storage::local_path(path) && path.is_file())
        .ok_or_else(|| missing(program))
}

fn prepare(cmd: &mut Command, binary: &Path, profile: &Path, args: Option<&[&str]>) -> Result<()> {
    let tool = if let Some(args) = args {
        executable(args[0])?
    } else {
        // A fixed, harmless native check distinguishes unavailable sandbox
        // hosts (notably Windows without MXC) from failing project tests.
        #[cfg(unix)]
        let check = PathBuf::from("/usr/bin/true");
        #[cfg(windows)]
        let check =
            crate::windows_storage::known_folder(&windows_sys::Win32::UI::Shell::FOLDERID_Windows)
                .map_err(|_| unavailable())?
                .join(r"System32\cmd.exe");
        check
    };
    let work = profile.join("work");
    let mut paths = vec![tool.parent().ok_or_else(unavailable)?.to_owned()];
    let mut environment = Vec::new();
    for (name, value) in cmd.get_envs() {
        let Some(value) = value else { continue };
        let name = name.to_str().ok_or_else(unavailable)?;
        if name == "PATH" {
            paths.extend(std::env::split_paths(value));
        } else if matches!(
            name,
            "SystemRoot"
                | "SystemDrive"
                | "WINDIR"
                | "ProgramFiles"
                | "PATHEXT"
                | "NoDefaultCurrentDirectoryInExePath"
        ) {
            environment.push(format!(
                "{name}={}",
                json!(value.to_str().ok_or_else(unavailable)?)
            ));
        }
    }
    let path = std::env::join_paths(paths).map_err(|_| unavailable())?;
    environment.push(format!(
        "PATH={}",
        json!(path.to_str().ok_or_else(unavailable)?)
    ));
    for name in [
        "HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
        "USERPROFILE",
        "CARGO_HOME",
        "APPDATA",
        "LOCALAPPDATA",
    ] {
        environment.push(format!("{name}={}", json!(work)));
    }
    let mut config = format!(
        r#"default_permissions = "build"
approval_policy = "never"
allow_login_shell = false
shell_environment_policy.inherit = "none"
shell_environment_policy.set = {{ {} }}
analytics.enabled = false
feedback.enabled = false
check_for_update_on_startup = false
[permissions.build.filesystem]
":minimal" = "read"
"#,
        environment.join(",")
    );
    // Linux's sandbox re-execs Codex to install its inner restrictions.
    // Grant read access to the one program, never its installation directory.
    if cfg!(target_os = "linux") {
        let path = binary.to_str().ok_or_else(unavailable)?;
        if path.contains(['*', '?', '[', ']', '{', '}']) {
            return Err(unavailable());
        }
        config.push_str(&format!("{} = \"read\"\n", json!(path)));
    }
    #[cfg(target_os = "macos")]
    if tool == Path::new("/usr/local/bin/node") {
        config.push_str("\"/usr/local/bin/node\" = \"read\"\n");
    }
    config.push_str(
        r#"[permissions.build.filesystem.":workspace_roots"]
"." = "write"
[permissions.build.network]
enabled = false
"#,
    );
    #[cfg(windows)]
    config.push_str("[windows]\nsandbox = \"mxc\"\n");
    fs::write(profile.join("config/config.toml"), config).map_err(|_| unavailable())?;
    cmd.args([
        "sandbox",
        "--include-managed-config",
        "--permission-profile",
        "build",
        "--",
    ])
    .arg(&tool);
    if let Some(args) = args {
        #[cfg(windows)]
        if args[0] == "npm" {
            cmd.arg(
                tool.parent()
                    .ok_or_else(unavailable)?
                    .join(r"node_modules\npm\bin\npm-cli.js"),
            );
        }
        cmd.args(&args[1..]);
    } else {
        #[cfg(windows)]
        cmd.args(["/d", "/c", "exit", "0"]);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Disposable integration runner only. The probe runs a fixed no-op,
    // never user scripts or project commands, with no provider configuration.
    #[cfg(all(test, windows))]
    if args.is_none() && std::env::var("PONDS_REQUIRE_PROJECT_COMMANDS").as_deref() == Ok("1") {
        cmd.stderr(Stdio::inherit());
    }
    Ok(())
}

struct Build {
    child: Child,
    #[cfg(windows)]
    job: interactive::WindowsJob,
}

impl Build {
    fn spawn(cmd: &mut Command) -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let child = cmd.process_group(0).spawn().map_err(|_| unavailable())?;
            Ok(Self { child })
        }
        #[cfg(windows)]
        {
            let job = interactive::WindowsJob::new().map_err(|_| unavailable())?;
            let child = job
                .spawn_with_flags(cmd, windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
                .map_err(|_| unavailable())?;
            Ok(Self { child, job })
        }
    }

    fn wait(&mut self, job: &Job<'_>, permit: &Permit<'_>) -> Result<i32> {
        let start = Instant::now();
        loop {
            permit.check(job)?;
            if let Some(status) = self.child.try_wait().map_err(|_| unavailable())? {
                #[cfg(windows)]
                self.job.finish().map_err(|_| unavailable())?;
                return status.code().ok_or_else(unavailable);
            }
            if start.elapsed() > Duration::from_secs(120) {
                return Err(TurnError::Failed(
                    "Codex 沙箱运行超过两分钟，已停止。".into(),
                ));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Build {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // SAFETY: this child owns a new process group, never the desktop's.
            let pid = self.child.id() as i32;
            if pid > 0 {
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
            }
        }
        #[cfg(windows)]
        let _ = self.job.finish();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn run(
    job: &Job<'_>,
    root: &Root,
    call_id: &str,
    id: &str,
    prefix: &str,
) -> Result<String> {
    let args = command(id)?;
    let label = format!("{prefix}{}", args.join(" "));
    let binary = job.binary.get().ok_or_else(unavailable)?;
    let profile = interactive::profile().map_err(TurnError::Failed)?;
    let mut probe =
        interactive::agent_command(binary, profile.path()).map_err(TurnError::Failed)?;
    let (files, fingerprint) = {
        let _lock = job.projects.edits.lock().map_err(|_| unavailable())?;
        job.check()?;
        root.snapshot(&profile.path().join("work"))
            .map_err(TurnError::Failed)?
    };
    if files == 0 {
        return Err(TurnError::Failed("项目没有可用于构建的源文件。".into()));
    }
    let detail = format!(
        "在离线 Codex 沙箱中执行 {label}。源文件副本共 {files} 个文件，可能运行项目脚本。副本仅含支持的源码和清单，省略隐藏文件、敏感文件和依赖目录。不会回写构建产物。退出码不代表覆盖了所有测试。"
    );
    let permit = job.confirm_operation(
        call_id,
        Operation::Command(id),
        json!({
            "taskId":job.lease.task.id, "path":root.path(), "action":label, "detail":detail,
            "risk":"构建和测试可能执行项目脚本。仅限隔离副本，禁止联网和安装依赖。"
        }),
    )?;
    job.record_project(&format!("请求运行 {label}"))?;
    let unchanged = || {
        if root.fingerprint().map_err(TurnError::Failed)? != fingerprint {
            return Err(TurnError::Failed(
                "源文件已变更，沙箱副本已失效。请检查最新文件后重新运行。".into(),
            ));
        }
        permit.check(job)
    };
    prepare(&mut probe, binary, profile.path(), None)?;
    // Both local and bundled paths already passed their source-specific
    // checks. Re-verify the exact executable after the approval wait.
    let _pin = cli::verify_bundled(binary).map_err(|_| unavailable())?;
    let mut check = {
        let _lock = job.projects.edits.lock().map_err(|_| unavailable())?;
        unchanged()?;
        Build::spawn(&mut probe)?
    };
    if check.wait(job, &permit)? != 0 {
        return Err(unavailable());
    }
    drop(check);
    let mut cmd =
        interactive::private_codex_command(binary, profile.path()).map_err(TurnError::Failed)?;
    prepare(&mut cmd, binary, profile.path(), Some(args))?;
    let mut build = {
        let _lock = job.projects.edits.lock().map_err(|_| unavailable())?;
        unchanged()?;
        Build::spawn(&mut cmd)?
    };
    let started = Instant::now();
    job.record_project(&format!("Codex 沙箱 · {label} · PID {}", build.child.id()))?;
    let code = build.wait(job, &permit)?;
    drop(build);
    profile
        .close()
        .map_err(|_| TurnError::Interrupted("无法清理 Codex 沙箱的临时目录。".into()))?;
    let result = format!(
        "{label} · 退出码 {code} · {} ms",
        started.elapsed().as_millis()
    );
    job.record_project(&result)?;
    if code != 0 {
        return Err(TurnError::Failed(format!(
            "Codex 沙箱返回非零状态，{result}。请检查项目、依赖和工具安装。"
        )));
    }
    let _lock = job.projects.edits.lock().map_err(|_| unavailable())?;
    unchanged()?;
    Ok(format!(
        "{result} · 仅确认过滤副本上的进程退出码，未统计用例或覆盖范围"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_shell_text_or_file_names_in_command_selection() {
        for name in [
            "test",
            "npm run build",
            "node_test --test",
            "node_test;echo",
            "deploy",
            "../cargo_build",
            "",
        ] {
            assert!(command(name).is_err());
        }
    }
}
