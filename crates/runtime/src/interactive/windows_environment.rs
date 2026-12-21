//! A clean environment at both handoffs. Only the daily login can see native
//! profile overrides. An API session gets a private Windows and XDG profile.
use super::{Backend, Mode, selection};
use crate::windows_storage::{known_folder, local_app_data, local_path};
use std::{env, ffi::OsString, path::Path, process::Command};
use windows_sys::Win32::UI::Shell::{
    FOLDERID_Profile, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_RoamingAppData,
    FOLDERID_Windows,
};

const INVALID: &str = "无法确认本机用户配置目录，未切换到其他账号。";

pub(super) fn system_path() -> Result<OsString, String> {
    let win = known_folder(&FOLDERID_Windows)?;
    let git = known_folder(&FOLDERID_ProgramFiles)?.join(r"Git\cmd");
    let mut paths = vec![
        win.join("System32"),
        win.join(r"System32\WindowsPowerShell\v1.0"),
        win,
    ];
    if local_path(&git) && git.is_dir() {
        paths.push(git);
    }
    env::join_paths(paths).map_err(|_| INVALID.to_owned())
}

fn system(cmd: &mut Command) -> Result<(), String> {
    let win = known_folder(&FOLDERID_Windows)?;
    let program_files = known_folder(&FOLDERID_ProgramFiles)?;
    let data = known_folder(&FOLDERID_ProgramData)?;
    // SHGetKnownFolderPath in a filtered child may need to expand
    // %SystemDrive% or %ALLUSERSPROFILE%. Rebuild those paths from the
    // validated system folders rather than copying the launch environment.
    let drive = win.components().next().ok_or(INVALID)?.as_os_str();
    cmd.env_clear()
        .env("SystemDrive", drive)
        .env("SystemRoot", &win)
        .env("WINDIR", &win)
        .env("ProgramFiles", &program_files)
        .env("ProgramW6432", &program_files)
        .env("ProgramData", &data)
        .env("ALLUSERSPROFILE", &data)
        .env("PATH", system_path()?)
        .env("PATHEXT", ".COM;.EXE;.BAT;.CMD")
        .env("NoDefaultCurrentDirectoryInExePath", "1");
    Ok(())
}

fn daily(cmd: &mut Command, get: impl Fn(&str) -> Option<OsString>) -> Result<(), String> {
    let profile = known_folder(&FOLDERID_Profile)?;
    let local = local_app_data()?;
    let temp = local.join("Temp");
    let home = get("HOME").unwrap_or_else(|| profile.clone().into());
    if !local_path(Path::new(&home)) || !Path::new(&home).is_dir() || !local_path(&temp) {
        return Err(INVALID.into());
    }
    cmd.env("HOME", home)
        .env("USERPROFILE", profile)
        .env("LOCALAPPDATA", &local)
        .env("APPDATA", known_folder(&FOLDERID_RoamingAppData)?)
        .env("TEMP", &temp)
        .env("TMP", &temp);
    for name in [
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_CONFIG",
        "OPENCODE_DB",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
    ] {
        if let Some(value) = get(name) {
            if !local_path(Path::new(&value)) {
                return Err(INVALID.into());
            }
            cmd.env(name, value);
        }
    }
    Ok(())
}

/// Configure only the fixed GUI helper. It discovers binaries via Windows
/// known folders, independent of the caller's PATH or provider environment.
pub fn windows_helper_environment(cmd: &mut Command, tool: &str, mode: &str) -> Result<(), String> {
    let (backend, mode) = selection(tool, mode)?;
    system(cmd)?;
    if mode == Mode::Login {
        daily(cmd, |name| match name {
            "CODEX_HOME" if backend != Backend::Codex => None,
            "CLAUDE_CONFIG_DIR" if backend != Backend::Claude => None,
            name if name.starts_with("OPENCODE_") && backend != Backend::Opencode => None,
            _ => env::var_os(name),
        })?;
    } else {
        // The helper must find the pinned native programs before creating
        // a private API profile. Only the helper sees these OS-known paths.
        // environment() clears them all before launching the vendor program.
        cmd.env("USERPROFILE", known_folder(&FOLDERID_Profile)?)
            .env("LOCALAPPDATA", local_app_data()?)
            .env("APPDATA", known_folder(&FOLDERID_RoamingAppData)?);
    }
    Ok(())
}

pub(super) fn environment(
    cmd: &mut Command,
    root: Option<&Path>,
    get: impl Fn(&str) -> Option<OsString>,
) -> Result<(), String> {
    system(cmd)?;
    if let Some(root) = root {
        for (key, name) in [
            ("HOME", "home"),
            ("USERPROFILE", "home"),
            ("APPDATA", "config"),
            ("LOCALAPPDATA", "data"),
            ("TEMP", "tmp"),
            ("TMP", "tmp"),
            ("TMPDIR", "tmp"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_DATA_HOME", "data"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_RUNTIME_DIR", "runtime"),
        ] {
            cmd.env(key, root.join(name));
        }
    } else {
        daily(cmd, get)?;
    }
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "requires the three pinned Windows distributions in an unmanaged disposable user"]
fn installed_cli_preflight() {
    // Run the actual desktop checks and construct the native commands. Never
    // execute vendor code, access accounts or provide input to an approval.
    use crate::interactive::{Api, check, prepare};
    use crate::windows_storage::ensure_private;
    // Re-run the same test in the exact filtered helper environment, so
    // known-folder lookup is verified without the runner's inherited PATH.
    const TOOL: &str = "THOUSANDPONDS_TEST_TOOL";
    const MODE: &str = "THOUSANDPONDS_TEST_MODE";
    if let Ok(tool) = env::var(TOOL) {
        let mode = env::var(MODE).unwrap();
        let project = env::current_dir().unwrap();
        for (name, id) in [
            ("Windows", FOLDERID_Windows),
            ("ProgramData", FOLDERID_ProgramData),
            ("ProgramFiles", FOLDERID_ProgramFiles),
            ("Profile", FOLDERID_Profile),
            ("RoamingAppData", FOLDERID_RoamingAppData),
        ] {
            known_folder(&id).unwrap_or_else(|_| panic!("helper cannot resolve {name}"));
        }
        let launch = prepare(&tool, &mode, &project).unwrap();
        let session = crate::interactive::profile().unwrap();
        let api = Api {
            root: session.path(),
            origin: "http://127.0.0.1:1234",
            token: "synthetic-loopback-only",
            model: "fixture",
        };
        let cmd = launch.command((mode == "api").then_some(&api)).unwrap();
        assert_eq!(cmd.get_current_dir(), Some(launch.dir.as_path()));
        assert_eq!(
            launch.dir.canonicalize().unwrap(),
            project.canonicalize().unwrap()
        );
        assert_eq!(cmd.get_program(), launch.executable);
        assert!(cmd.get_program().to_str().unwrap().ends_with(".exe"));
        assert!(!cmd.get_args().any(|a| a == api.token));
        session.close().unwrap();
        std::process::exit(73);
    }
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("例子 & 空格 (test) %PATH%");
    ensure_private(&project).unwrap();
    let (project, identity) = crate::project::directory(&project).unwrap();
    let mut failed = vec![];
    for tool in ["codex", "claude", "opencode"] {
        for mode in ["login", "api"] {
            check(tool, mode, &project, &identity).unwrap();
            let mut child = Command::new(env::current_exe().unwrap());
            windows_helper_environment(&mut child, tool, mode).unwrap();
            let status = child
                .args([
                    "--ignored",
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .current_dir(&project)
                .env(TOOL, tool)
                .env(MODE, mode)
                .status()
                .unwrap();
            if status.code() == Some(73) {
                println!("Verified {tool} {mode} launch configuration");
            } else {
                failed.push((tool, mode));
            }
        }
    }
    assert!(failed.is_empty(), "failed launch configurations {failed:?}");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::BTreeMap, ffi::OsStr, fs};

    #[test]
    fn login_and_two_private_sessions_do_not_share_profiles_or_api_environment() {
        let daily = tempfile::tempdir().unwrap();
        let account = daily.path().join("login");
        fs::write(&account, "daily").unwrap();
        let mut previous = None;
        for isolated in [false, true, true, false] {
            let profile = isolated.then(|| {
                crate::windows_storage::private_temp_in(&daily.path().join("terminal-v1")).unwrap()
            });
            let root = profile.as_ref().map(|t| t.path());
            let mut cmd = Command::new("codex.exe");
            cmd.env("OPENAI_API_KEY", "synthetic")
                .env(super::super::PROJECT_IDENTITY, "synthetic");
            environment(&mut cmd, root, |name| match name {
                "CODEX_HOME" | "HOME" => Some(daily.path().into()),
                "ANTHROPIC_API_KEY"
                | "HTTPS_PROXY"
                | "NODE_OPTIONS"
                | "OPENCODE_CONFIG_CONTENT" => Some("synthetic".into()),
                _ => None,
            })
            .unwrap();
            let vars: BTreeMap<_, _> = cmd.get_envs().map(|(k, v)| (k, v.unwrap())).collect();
            assert!(!vars.values().any(|v| *v == "synthetic"));
            if let Some(root) = root {
                assert_ne!(previous.as_deref(), Some(root));
                assert!(!vars.contains_key(OsStr::new("CODEX_HOME")));
                for key in [
                    "HOME",
                    "USERPROFILE",
                    "APPDATA",
                    "LOCALAPPDATA",
                    "TEMP",
                    "TMP",
                    "XDG_DATA_HOME",
                    "XDG_CONFIG_HOME",
                ] {
                    assert!(Path::new(vars[OsStr::new(key)]).starts_with(root));
                }
                previous = Some(root.to_owned());
                profile.unwrap().close().unwrap();
                assert!(!previous.as_ref().unwrap().exists());
            } else {
                assert_eq!(vars[OsStr::new("CODEX_HOME")], daily.path());
            }
            assert_eq!(fs::read_to_string(&account).unwrap(), "daily");
        }
    }

    #[test]
    fn login_rejects_remote_overrides_and_helper_never_takes_unknown_modes() {
        assert!(
            environment(&mut Command::new("codex.exe"), None, |k| {
                (k == "CODEX_HOME").then(|| r"\\server\share\auth".into())
            })
            .is_err()
        );
        assert!(
            windows_helper_environment(&mut Command::new("fixture.exe"), "claude", "exec").is_err()
        );
    }
}
