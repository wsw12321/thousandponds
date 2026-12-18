//! Codex 0.178.0 interactive launcher. The parent owns the TTY, clean environment,
//! private session directory and model-locked Responses relay.
use super::Api;
use std::{fs, io, path::Path, process::Command};

const POLICY_ERROR: &str = "无法确认 Codex 的系统或受管配置与独立 API 兼容，未启动。";
const PROJECT_ERROR: &str = "无法隔离此项目的 Codex 配置，请检查项目配置后再使用独立 API。";

pub(super) fn configure(
    cmd: &mut Command,
    dir: &Path,
    api: Option<&Api<'_>>,
) -> Result<(), String> {
    // The caller sets current_dir. Let Codex handle its own login and trust UI.
    let Some(api) = api else { return Ok(()) };
    check_policy(dir)?;
    configure_api(cmd, dir, api)
}

pub(super) fn check_policy(dir: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    if has_forced_preferences() {
        return Err(POLICY_ERROR.into());
    }
    #[cfg(windows)]
    if !super::windows_policy::codex() {
        return Err(POLICY_ERROR.into());
    }
    #[cfg(not(windows))]
    check_policy_files(Path::new("/etc/codex"))?;
    check_project(dir)
}

fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

#[cfg(any(not(windows), test))]
fn check_policy_files(system: &Path) -> Result<(), String> {
    // Codex resolves required providers and credential stores *before* session
    // flags. Never attempt to override or disable an administrator's policy.
    for name in ["requirements.toml", "managed_config.toml"] {
        if exists(&system.join(name)).map_err(|_| POLICY_ERROR)? {
            return Err(POLICY_ERROR.into());
        }
    }
    // Some installations ship only a catalog of bundled plugins. Plugins are
    // disabled below. No user login files or project configuration are read.
    let path = system.join("config.toml");
    if exists(&path).map_err(|_| POLICY_ERROR)? {
        let metadata = fs::symlink_metadata(&path).map_err(|_| POLICY_ERROR)?;
        if !metadata.is_file() || metadata.len() > 256 * 1024 {
            return Err(POLICY_ERROR.into());
        }
        let text = fs::read_to_string(path).map_err(|_| POLICY_ERROR)?;
        let table: toml::Table = toml::from_str(&text).map_err(|_| POLICY_ERROR)?;
        if table
            .keys()
            .any(|key| !matches!(key.as_str(), "plugins" | "marketplaces"))
        {
            return Err(POLICY_ERROR.into());
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn has_forced_preferences() -> bool {
    use core_foundation::{base::TCFType, string::CFString};
    use core_foundation_sys::preferences::{
        CFPreferencesAppSynchronize, CFPreferencesAppValueIsForced,
    };
    let domain = CFString::new("com.openai.codex");
    // SAFETY: All CFString objects outlive these non-owning calls. Query only
    // the enforcement bits, not the underlying configuration or credentials.
    unsafe {
        CFPreferencesAppSynchronize(domain.as_concrete_TypeRef()) == 0
            || ["config_toml_base64", "requirements_toml_base64"]
                .iter()
                .any(|key| {
                    CFPreferencesAppValueIsForced(
                        CFString::new(key).as_concrete_TypeRef(),
                        domain.as_concrete_TypeRef(),
                    ) != 0
                })
    }
}

fn check_project(dir: &Path) -> Result<(), String> {
    // The default discovery scope is cwd through its nearest .git marker, or
    // cwd alone outside a repository. A trusted layer may start MCP servers or
    // supply shell settings. Empty table overrides do not remove those entries.
    let mut root = dir;
    for ancestor in dir.ancestors() {
        if exists(&ancestor.join(".git")).map_err(|_| PROJECT_ERROR)? {
            root = ancestor;
            break;
        }
    }
    for ancestor in dir.ancestors() {
        #[cfg(windows)]
        let clear = super::windows_policy::files_absent(ancestor, &[".codex"], &["config.toml"]);
        #[cfg(not(windows))]
        let clear = !exists(&ancestor.join(".codex/config.toml")).map_err(|_| PROJECT_ERROR)?;
        if !clear {
            return Err(PROJECT_ERROR.into());
        }
        if ancestor == root {
            break;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn windows_shell_env(root: &Path) -> Result<String, String> {
    use windows_sys::Win32::UI::Shell::FOLDERID_Windows;
    let windows = crate::windows_storage::known_folder(&FOLDERID_Windows)?;
    let path = super::windows_environment::system_path()?;
    // Match the launcher's disposable home. Native shell tools need the
    // system directory, but must not inherit Codex's relay credential or a
    // user's profile paths. Serialize each value separately for TOML.
    let mut entries = Vec::new();
    for (key, value) in [
        ("HOME", root.join("home")),
        ("USERPROFILE", root.join("home")),
        ("APPDATA", root.join("config")),
        ("LOCALAPPDATA", root.join("data")),
        ("TMP", root.join("tmp")),
        ("TEMP", root.join("tmp")),
        ("SystemRoot", windows.clone()),
        ("WINDIR", windows),
        ("PATH", path.into()),
    ] {
        let value = serde_json::to_string(&value).map_err(|_| "Codex 临时目录路径无法编码。")?;
        entries.push(format!("{key}={value}"));
    }
    Ok(format!(
        "shell_environment_policy.set={{{}}}",
        entries.join(",")
    ))
}

fn configure_api(cmd: &mut Command, dir: &Path, api: &Api<'_>) -> Result<(), String> {
    let port = api
        .origin
        .strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok());
    if !port.is_some_and(|p| p != 0 && api.origin == format!("http://127.0.0.1:{p}"))
        || api.model.is_empty()
        || api.model.starts_with('-')
        || api
            .model
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
        || api.token.trim().is_empty()
    {
        return Err("Codex 本次独立 API 的本地连接或模型无效。".into());
    }
    // Dynamic TOML string values must be quoted independently of argv. Only a
    // disposable loopback token is given to Codex, never the provider secret.
    #[cfg(windows)]
    let shell_env = windows_shell_env(api.root)?;
    #[cfg(not(windows))]
    let shell_env = {
        let path = |name: &str| {
            serde_json::to_string(&api.root.join(name)).map_err(|_| "Codex 临时目录路径无法编码。")
        };
        format!(
            r#"shell_environment_policy.set={{HOME={},TMPDIR={},PATH="/usr/bin:/bin"}}"#,
            path("home")?,
            path("tmp")?
        )
    };
    cmd.env("CODEX_HOME", api.root.join("config"))
        .env("PONDS_RELAY_TOKEN", api.token)
        .args(["--no-daemon", "--strict-config", "--cd"])
        .arg(dir)
        .args([
            "--model",
            api.model,
            "--sandbox",
            "workspace-write",
            "--ask-for-approval",
            "on-request",
        ]);
    for setting in [
        r#"model_provider="thousandponds""#,
        r#"model_providers.thousandponds.name="ThousandPonds""#,
        &format!(
            r#"model_providers.thousandponds.base_url="{}/v1""#,
            api.origin
        ),
        r#"model_providers.thousandponds.wire_api="responses""#,
        r#"model_providers.thousandponds.env_key="PONDS_RELAY_TOKEN""#,
        "model_providers.thousandponds.requires_openai_auth=false",
        "model_providers.thousandponds.supports_websockets=false",
        "model_providers.thousandponds.request_max_retries=0",
        "model_providers.thousandponds.stream_max_retries=0",
        r#"cli_auth_credentials_store="ephemeral""#,
        r#"mcp_oauth_credentials_store="disabled""#,
        r#"forced_login_method="api""#,
        r#"history.persistence="none""#,
        "analytics.enabled=false",
        "feedback.enabled=false",
        "check_for_update_on_startup=false",
        "allow_login_shell=false",
        r#"shell_environment_policy.inherit="none""#,
        "shell_environment_policy.ignore_default_excludes=false",
        &shell_env,
        "sandbox_workspace_write.network_access=false",
        "sandbox_workspace_write.exclude_slash_tmp=true",
        r#"web_search="disabled""#,
    ] {
        cmd.args(["-c", setting]);
    }
    // --config accepts only legacy fields, even when the config schema knows
    // the new feature. Use the dedicated argument for every feature switch.
    for feature in [
        "hooks",
        "plugins",
        "plugin_hooks",
        "shell_snapshot",
        "shell_snapshot_v2",
        "chatgpt_account_switching",
        "remote_control",
        "api_key_model_discovery",
        "multi_agent",
        "realtime_conversation",
        "use_agent_identity",
    ] {
        cmd.args(["--disable", feature]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn policy_marker(path: &Path) {
        #[cfg(unix)]
        std::os::unix::fs::symlink("missing", path).unwrap();
        #[cfg(windows)]
        fs::write(path, "").unwrap();
    }

    fn fixture(root: &Path) -> Api<'_> {
        Api {
            root,
            origin: "http://127.0.0.1:19173",
            token: "fake-loopback-only",
            model: "fixture",
        }
    }

    #[test]
    fn daily_login_preserves_native_configuration() {
        let mut cmd = Command::new("codex");
        cmd.env_clear().env("CODEX_HOME", "/daily");
        configure(&mut cmd, Path::new("/project"), None).unwrap();
        assert_eq!(cmd.get_args().count(), 0);
        assert_eq!(
            cmd.get_envs().collect::<Vec<_>>(),
            [(OsStr::new("CODEX_HOME"), Some(OsStr::new("/daily")))]
        );
    }

    #[test]
    fn api_uses_one_isolated_responses_provider_and_no_input_or_approval_bypass() {
        #[cfg(windows)]
        let (project, api) = (
            Path::new(r"C:\项目 ; --demo"),
            fixture(Path::new(r"C:\Users\用户 1\AppData\Local\临时目录")),
        );
        #[cfg(not(windows))]
        let project = Path::new("/项目 ; --demo");
        #[cfg(not(windows))]
        let api = fixture(Path::new("/private/with \"quotes\""));
        let mut cmd = Command::new("codex");
        cmd.env_clear();
        configure_api(&mut cmd, project, &api).unwrap();
        let args = cmd
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            &args[..10],
            [
                "--no-daemon",
                "--strict-config",
                "--cd",
                project.to_str().unwrap(),
                "--model",
                api.model,
                "--sandbox",
                "workspace-write",
                "--ask-for-approval",
                "on-request",
            ]
        );
        assert!(!args.iter().any(|a| a.contains(api.token)));
        let mut settings = String::new();
        let mut disabled = Vec::new();
        for pair in args[10..].chunks(2) {
            match pair {
                ["-c", value] => {
                    settings.push_str(value);
                    settings.push('\n');
                }
                ["--disable", feature] => disabled.push(*feature),
                _ => panic!("unexpected interactive arguments"),
            }
        }
        for feature in [
            "plugins",
            "hooks",
            "shell_snapshot",
            "chatgpt_account_switching",
        ] {
            assert!(disabled.contains(&feature));
        }
        let config: toml::Table = toml::from_str(&settings).unwrap();
        assert_eq!(config["model_provider"].as_str(), Some("thousandponds"));
        let providers = config["model_providers"].as_table().unwrap();
        assert_eq!(providers.len(), 1);
        let provider = &providers["thousandponds"];
        assert_eq!(
            provider["base_url"].as_str(),
            Some("http://127.0.0.1:19173/v1")
        );
        assert_eq!(provider["wire_api"].as_str(), Some("responses"));
        assert_eq!(provider["requires_openai_auth"].as_bool(), Some(false));
        assert_eq!(
            config["cli_auth_credentials_store"].as_str(),
            Some("ephemeral")
        );
        assert_eq!(config["forced_login_method"].as_str(), Some("api"));
        let shell = &config["shell_environment_policy"];
        assert_eq!(shell["inherit"].as_str(), Some("none"));
        assert_eq!(
            shell["set"]["HOME"].as_str(),
            api.root.join("home").to_str()
        );
        #[cfg(windows)]
        {
            for (key, name) in [
                ("USERPROFILE", "home"),
                ("APPDATA", "config"),
                ("LOCALAPPDATA", "data"),
                ("TEMP", "tmp"),
                ("TMP", "tmp"),
            ] {
                assert_eq!(shell["set"][key].as_str(), api.root.join(name).to_str());
            }
            let path = shell["set"]["PATH"].as_str().unwrap();
            assert!(std::env::split_paths(path).all(|p| p.is_absolute()));
            assert!(!path.contains("/usr/bin"));
        }
        let key = provider["env_key"].as_str().unwrap();
        assert!(shell["set"].get(key).is_none());
        let vars = cmd.get_envs().collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(vars.len(), 2);
        assert_eq!(vars[OsStr::new(key)], Some(OsStr::new(api.token)));
        assert_eq!(
            vars[OsStr::new("CODEX_HOME")],
            Some(api.root.join("config").as_os_str())
        );
    }

    #[test]
    fn invalid_relay_or_model_never_starts_native_login() {
        let root = Path::new("/private");
        for origin in [
            "https://external.invalid",
            "http://127.0.0.1:0",
            "http://127.0.0.1:1/path",
        ] {
            let mut cmd = Command::new("codex");
            let api = Api {
                origin,
                ..fixture(root)
            };
            assert!(configure_api(&mut cmd, root, &api).is_err());
            assert_eq!(cmd.get_args().count(), 0);
        }
        let mut cmd = Command::new("codex");
        let api = Api {
            model: "--cloud",
            ..fixture(root)
        };
        assert!(configure_api(&mut cmd, root, &api).is_err());
        let api = Api {
            token: "",
            ..fixture(root)
        };
        assert!(configure_api(&mut cmd, root, &api).is_err());
    }

    #[test]
    fn stop_on_managed_unknown_or_malformed_system_layers() {
        let system = tempfile::tempdir().unwrap();
        let path = system.path().join("config.toml");
        fs::write(&path, "[plugins.example]\nenabled = true\n[marketplaces]").unwrap();
        check_policy_files(system.path()).unwrap();
        for name in ["requirements.toml", "managed_config.toml"] {
            let managed = system.path().join(name);
            policy_marker(&managed);
            assert!(check_policy_files(system.path()).is_err());
            fs::remove_file(managed).unwrap();
        }
        for text in ["[", "model_provider = 'other'", "[mcp_servers.sample]"] {
            fs::write(&path, text).unwrap();
            assert!(check_policy_files(system.path()).is_err());
        }
    }

    #[test]
    fn stop_on_project_layer_even_in_parent_of_nested_directory() {
        let repo = tempfile::tempdir().unwrap();
        let project = repo.path().join("nested");
        fs::create_dir(&project).unwrap();
        fs::write(repo.path().join(".git"), "gitdir: ../worktree").unwrap();
        check_project(&project).unwrap();
        fs::create_dir(repo.path().join(".codex")).unwrap();
        policy_marker(&repo.path().join(".codex/config.toml"));
        assert!(check_project(&project).is_err());
        assert!(check_project(repo.path()).is_err());
    }
}
