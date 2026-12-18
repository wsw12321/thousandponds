//! OpenCode 2.6.1 native, user-operated TUI. The parent owns the terminal,
//! environment allowlist, working directory, private profile and local relay.
use super::Api;
use serde_json::json;
use std::{path::Path, process::Command};

pub(super) fn configure(
    cmd: &mut Command,
    _dir: &Path,
    api: Option<&Api<'_>>,
) -> Result<(), String> {
    // Standalone isolates the server process, not its accounts or database.
    cmd.arg("--standalone");
    if let Some(api) = api {
        check_unmanaged()?;
        configure_api(cmd, api);
    }
    Ok(())
}

fn configure_api(cmd: &mut Command, api: &Api<'_>) {
    // A default model alone can fall back to any available provider. Within
    // one policy document the last matching statement wins.
    let mut policies: Vec<_> = [
        "provider.use",
        "integration.use",
        "integration.connect",
        "plugin.use",
        "mcp.use",
        "skill.use",
        "websearch.use",
        "experimental.server.pair",
    ]
    .into_iter()
    .map(|action| json!({"action":action,"resource":"*","effect":"deny"}))
    .collect();
    for action in ["provider.use", "integration.use"] {
        policies.push(json!({"action":action,"resource":"ponds","effect":"allow"}));
    }
    let mut config = json!({
        "model": format!("ponds/{}", api.model),
        "providers": {
            "ponds": {
                "package": "@opencode/ai/providers/openai-compatible",
                "env": ["PONDS_TOKEN"],
                "settings": {"baseURL": format!("{}/v1", api.origin)},
                "models": {(api.model): {"modelID": api.model}}
            }
        },
        "policies": policies,
        "permissions": [{"action":"*","resource":"*","effect":"ask"}],
        "update": "disable",
        "snapshots": false
    });
    // The built-in discovery plugins probe local servers even when policy
    // denies their providers. Send probes to non-forwarded relay paths.
    for provider in ["lmstudio", "ollama", "vllm"] {
        config["providers"][provider] =
            json!({"settings":{"baseURL":format!("{}/{provider}/v1", api.origin)}});
    }

    cmd.env("PONDS_TOKEN", api.token)
        .env("OPENCODE_DB", api.root.join("private.db"))
        .env("OPENCODE_CONFIG_DIR", api.root.join("config/opencode"))
        .env("OPENCODE_CONFIG_CONTENT", config.to_string())
        .env("OPENCODE_CONFIG_PROJECT_DISABLE", "1");
    for flag in [
        "AUTOUPDATE",
        "MODELS_FETCH",
        "FREE_MODELS",
        "CLAUDE_CODE",
        "GZIP",
    ] {
        cmd.env(format!("OPENCODE_DISABLE_{flag}"), "1");
    }
}

const MANAGED: &str = "无法排除 OpenCode 受管配置与临时 API 设置冲突，已停止启动。";

#[cfg(any(unix, test))]
fn require_absent(path: &Path) -> Result<(), String> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        _ => Err(MANAGED.into()),
    }
}

// These sources outrank both the temporary provider settings and policies.
// Leave them intact and fail closed on unreadable locations or symlinks.
fn check_unmanaged() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return require_absent(Path::new("/etc/opencode"));
    #[cfg(target_os = "macos")]
    {
        let prefs = Path::new("/Library/Managed Preferences");
        let file = "ai.opencode.managed.plist";
        require_absent(Path::new("/Library/Application Support/opencode"))?;
        require_absent(&prefs.join(file))?;
        require_absent(&prefs.join(super::effective_user()?).join(file))
    }
    #[cfg(windows)]
    {
        super::windows_policy::opencode()
            .then_some(())
            .ok_or_else(|| MANAGED.into())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    Err(MANAGED.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::ffi::OsStr;

    fn env<'a>(cmd: &'a Command, key: &str) -> &'a OsStr {
        cmd.get_envs()
            .find(|(name, _)| *name == key)
            .and_then(|(_, value)| value)
            .unwrap()
    }

    #[test]
    fn native_session_keeps_user_profile_without_injecting_a_prompt() {
        let mut cmd = Command::new("opencode");
        let dir = Path::new("/project with spaces/--auto");
        cmd.env_clear().env("HOME", "/user").current_dir(dir);
        configure(&mut cmd, dir, None).unwrap();
        assert!(cmd.get_args().eq(["--standalone"]));
        assert_eq!(cmd.get_current_dir(), Some(dir));
        assert_eq!(cmd.get_envs().count(), 1);
        assert_eq!(env(&cmd, "HOME"), "/user");
    }

    #[test]
    fn api_session_has_one_model_no_account_fallback_and_manual_permissions() {
        let profile = tempfile::tempdir().unwrap();
        let api = Api {
            root: profile.path(),
            origin: "http://127.0.0.1:41678",
            token: "disposable-test-token",
            model: "test-1.2-local",
        };
        let mut cmd = Command::new("opencode");
        cmd.env_clear();
        configure_api(&mut cmd, &api);
        assert_eq!(env(&cmd, "OPENCODE_DB"), api.root.join("private.db"));
        assert_eq!(
            env(&cmd, "OPENCODE_CONFIG_DIR"),
            api.root.join("config/opencode")
        );
        assert_eq!(env(&cmd, "PONDS_TOKEN"), api.token);
        assert_eq!(env(&cmd, "OPENCODE_CONFIG_PROJECT_DISABLE"), "1");
        assert_eq!(env(&cmd, "OPENCODE_DISABLE_FREE_MODELS"), "1");
        let raw = env(&cmd, "OPENCODE_CONFIG_CONTENT").to_str().unwrap();
        assert!(!raw.contains(api.token));
        let cfg: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(cfg["model"], "ponds/test-1.2-local");
        let provider = &cfg["providers"]["ponds"];
        assert_eq!(provider["env"], json!(["PONDS_TOKEN"]));
        assert_eq!(
            provider["models"],
            json!({(api.model): {"modelID":api.model}})
        );
        assert_eq!(
            provider["settings"]["baseURL"],
            format!("{}/v1", api.origin)
        );
        for name in ["lmstudio", "ollama", "vllm"] {
            assert_eq!(
                cfg["providers"][name]["settings"]["baseURL"],
                format!("{}/{name}/v1", api.origin)
            );
        }
        let rules = cfg["policies"].as_array().unwrap();
        let allows: Vec<_> = rules.iter().filter(|p| p["effect"] == "allow").collect();
        assert_eq!(allows.len(), 2);
        for action in ["integration.use", "provider.use", "integration.connect"] {
            let mut relevant = rules.iter().filter(|p| p["action"] == action);
            assert_eq!(
                relevant.next(),
                Some(&json!({"action":action,"resource":"*","effect":"deny"}))
            );
            if action != "integration.connect" {
                assert_eq!(
                    relevant.next(),
                    Some(&json!({"action":action,"resource":"ponds","effect":"allow"}))
                );
            }
            assert!(relevant.next().is_none());
        }
        assert_eq!(
            cfg["permissions"],
            json!([{"action":"*", "resource":"*", "effect":"ask"}])
        );
    }

    #[test]
    fn managed_config_and_unresolved_links_fail_closed() {
        let profile = tempfile::tempdir().unwrap();
        assert!(require_absent(profile.path()).is_err());
        let path = profile.path().join("managed");
        require_absent(&path).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("missing", &path).unwrap();
            assert!(require_absent(&path).is_err());
        }
    }
}
