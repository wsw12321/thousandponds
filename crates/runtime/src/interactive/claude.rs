//! User-operated Claude Code 2.1.351. The caller clears the environment,
//! checks the model and owns the private profile and Messages relay.
use super::Api;
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    path::Path,
    process::Command,
};

// A custom base URL prevents Claude Code fetching server-managed settings.
// The launcher also requires the user's explicit non-managed confirmation.
// Never open a policy file or treat an unreadable or dangling one as absent.
#[cfg(any(unix, test))]
fn absent(path: &Path) -> bool {
    matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

#[cfg(any(target_os = "macos", test))]
fn unmanaged_preferences(root: &Path, user: &str) -> bool {
    const DOMAIN: &str = "com.anthropic.claudecode.plist";
    absent(&root.join(DOMAIN)) && absent(&root.join(user).join(DOMAIN))
}

#[cfg(target_os = "macos")]
fn forced_preferences() -> bool {
    use core_foundation::{base::TCFType, string::CFString};
    use core_foundation_sys::preferences::{
        CFPreferencesAppSynchronize, CFPreferencesAppValueIsForced,
    };
    let domain = CFString::new("com.anthropic.claudecode");
    // Check routing and permission enforcement even without a visible plist.
    // SAFETY: the CFStrings live through each call. Only enforcement bits
    // are queried, never preference values, identities or credentials.
    unsafe {
        CFPreferencesAppSynchronize(domain.as_concrete_TypeRef()) == 0
            || [
                "env",
                "allowedProviders",
                "allowedAdminConsoleOrgUUIDs",
                "forceLoginMethod",
                "forceLoginOrgUUID",
                "forceLoginGatewayUrl",
                "forceRemoteSettingsRefresh",
                "apiKeyHelper",
                "customHeadersHelper",
                "model",
                "availableModels",
                "modelOverrides",
                "sandbox",
                "permissions",
                "hooks",
                "enabledPlugins",
                "allowedMcpServers",
            ]
            .iter()
            .any(|key| {
                CFPreferencesAppValueIsForced(
                    CFString::new(key).as_concrete_TypeRef(),
                    domain.as_concrete_TypeRef(),
                ) != 0
            })
    }
}

fn unmanaged() -> bool {
    #[cfg(target_os = "macos")]
    {
        absent(Path::new("/Library/Application Support/ClaudeCode"))
            && super::effective_user().is_ok_and(|user| {
                unmanaged_preferences(Path::new("/Library/Managed Preferences"), &user)
            })
            && !forced_preferences()
    }
    #[cfg(target_os = "linux")]
    {
        absent(Path::new("/etc/claude-code"))
    }
    #[cfg(windows)]
    {
        super::windows_policy::claude()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    false
}

pub(super) fn configure(
    cmd: &mut Command,
    _dir: &Path,
    api: Option<&Api<'_>>,
) -> Result<(), String> {
    let Some(api) = api else {
        // No provider flags, login changes or application credentials.
        return Ok(());
    };
    if !unmanaged() {
        return Err("无法排除 Claude Code 管理策略冲突，已停止独立 API 启动。".into());
    }
    configure_api(cmd, api)
}

fn configure_api(cmd: &mut Command, api: &Api<'_>) -> Result<(), String> {
    let relay = api
        .origin
        .strip_prefix("http://")
        .and_then(|s| s.parse::<SocketAddrV4>().ok());
    if !relay.is_some_and(|addr| *addr.ip() == Ipv4Addr::LOCALHOST && addr.port() != 0)
        || !api.root.is_absolute()
        || api.token.is_empty()
        || !api.token.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err("Claude Code 临时连接无效。".into());
    }

    // Only a disposable loopback credential enters this process. --bare
    // excludes saved identities but still reads settings; --restricted
    // excludes project/local/user settings, including provider overrides.
    cmd.env("CLAUDE_CONFIG_DIR", api.root.join("config"))
        .env("ANTHROPIC_BASE_URL", api.origin)
        .env("ANTHROPIC_API_KEY", api.token)
        .env("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB", "1")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1")
        .env("CLAUDE_CODE_DISABLE_REPLAYED_THINKING_PROBE", "1")
        .env("CLAUDE_CODE_MAX_RETRIES", "0")
        .env("CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES", "0")
        .env("DISABLE_AUTOUPDATER", "1")
        .args([
            "--bare",
            "--restricted",
            "--safe-mode",
            "--strict-mcp-config",
            "--disallowedTools",
            "mcp__*",
            "--no-chrome",
            "--model",
            api.model,
        ]);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, ffi::OsStr, fs};

    fn fixture(root: &Path) -> Api<'_> {
        Api {
            root,
            origin: "http://127.0.0.1:43123",
            token: "temporary-relay-key",
            model: "claude-sonnet-4-6",
        }
    }

    #[test]
    fn native_leaves_cli_auth_and_interaction_untouched() {
        let dir = Path::new("/development/project with spaces");
        let mut cmd = Command::new("claude");
        cmd.env_clear().current_dir(dir).env("HOME", "/original");
        configure(&mut cmd, dir, None).unwrap();
        assert_eq!(cmd.get_current_dir(), Some(dir));
        assert_eq!(cmd.get_args().count(), 0);
        assert_eq!(
            cmd.get_envs().collect::<Vec<_>>(),
            [(OsStr::new("HOME"), Some(OsStr::new("/original")))]
        );
    }

    #[test]
    fn api_sessions_keep_their_own_config_and_credential_out_of_arguments() {
        let temp = tempfile::tempdir().unwrap();
        for (name, token) in [("first user", "first"), ("第二次", "second")] {
            let root = temp.path().join(name);
            let mut cmd = Command::new("claude");
            cmd.env_clear();
            let api = Api {
                token,
                ..fixture(&root)
            };
            configure_api(&mut cmd, &api).unwrap();
            let env: HashMap<_, _> = cmd.get_envs().map(|(k, v)| (k, v.unwrap())).collect();
            assert_eq!(
                env[OsStr::new("CLAUDE_CONFIG_DIR")],
                api.root.join("config")
            );
            assert_eq!(env[OsStr::new("ANTHROPIC_BASE_URL")], api.origin);
            assert_eq!(env[OsStr::new("ANTHROPIC_API_KEY")], token);
            assert_eq!(env[OsStr::new("CLAUDE_CODE_SUBPROCESS_ENV_SCRUB")], "1");
            for name in [
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST",
            ] {
                assert!(!env.contains_key(OsStr::new(name)));
            }
            assert!(cmd.get_args().eq([
                "--bare",
                "--restricted",
                "--safe-mode",
                "--strict-mcp-config",
                "--disallowedTools",
                "mcp__*",
                "--no-chrome",
                "--model",
                api.model,
            ]));
        }
    }

    #[test]
    fn reject_non_relay_or_missing_auth_before_setting_the_endpoint() {
        let temp = tempfile::tempdir().unwrap();
        let mut api = fixture(temp.path());
        for origin in [
            "http://localhost:1234",
            "http://127.0.0.1:0",
            "http://127.0.0.1:1234/v1",
            "https://example.org",
        ] {
            let mut cmd = Command::new("claude");
            assert!(configure_api(&mut cmd, &Api { origin, ..api }).is_err());
            assert_eq!(cmd.get_envs().count(), 0);
        }
        api.token = "";
        assert!(configure_api(&mut Command::new("claude"), &api).is_err());
    }

    #[test]
    fn refuse_global_user_and_broken_managed_preferences() {
        let root = tempfile::tempdir().unwrap();
        let user = root.path().join("user");
        fs::create_dir(&user).unwrap();
        assert!(unmanaged_preferences(root.path(), "user"));
        let domain = "com.anthropic.claudecode.plist";
        let global = root.path().join(domain);
        fs::write(&global, b"").unwrap();
        assert!(!unmanaged_preferences(root.path(), "user"));
        fs::rename(&global, user.join(domain)).unwrap();
        assert!(!unmanaged_preferences(root.path(), "user"));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("missing", &global).unwrap();
            assert!(!unmanaged_preferences(root.path(), "different-user"));
        }
    }
}
