use super::{Backend, CliError, Grant, Path, PathBuf, Result, State, fs};
use aws_lc_rs::digest;
use serde_json::json;
use std::{env, io::Read, process::Stdio};
use tokio::process::Command;

// Only these native distributions have a reviewed command/response contract.
pub(super) fn version(backend: Backend) -> &'static str {
    match backend {
        Backend::Codex => "0.178.0",
        Backend::Claude => "2.1.351",
        Backend::Opencode => "2.6.1",
        Backend::Responses => "",
    }
}

fn checksum(backend: Backend) -> Result<&'static str> {
    use Backend::*;
    Ok(match (env::consts::OS, env::consts::ARCH, backend) {
        ("linux", "x86_64", Codex) => {
            "fd1a66f8a2b9da897fab5da8918ed8fa34c821e16ab15c1ecf3dc82dce89d3f4"
        }
        ("linux", "x86_64", Claude) => {
            "cfd667c3c11e5d8678bc2230a69553bd3941332fb163b201dca7187584440850"
        }
        ("linux", "x86_64", Opencode) => {
            "25c545e46011ddbed9db0bd66c6fd5da406548572e51c74e4b918ed1f02761e6"
        }
        ("macos", "aarch64", Codex) => {
            "0c74a23811249746933bfb63fa345d14486cd88f199701b600ea503466e27532"
        }
        ("macos", "x86_64", Codex) => {
            "d5bad4527864a89b5052b9e688d3ef58c0e06ac0e5f67059446a3836cd5fba7b"
        }
        ("macos", "aarch64", Claude) => {
            "0f19a841eeb28706d4264421655fdf2a456d256ec2f3a154ee7f0bce0171634c"
        }
        ("macos", "x86_64", Claude) => {
            "28fc772f11e3ca5e3f55a77067f1ddfdd4b388318c67daaad0f3fc835dd5940c"
        }
        ("macos", "aarch64", Opencode) => {
            "2acaa978bed7935411026d2bc7ccb99ba8cf3630f630bfffc6243ecced20b8d7"
        }
        ("macos", "x86_64", Opencode) => {
            "92c565740dd204e6343898d9189bb85ec9afc2bcced08462839e74187b87e8f5"
        }
        _ => return Err(CliError::Version),
    })
}

pub(super) fn verify(path: &Path, backend: Backend) -> Result<()> {
    let expected = checksum(backend)?;
    let mut file = fs::File::open(path).map_err(|_| CliError::Missing)?;
    let metadata = file.metadata().map_err(|_| CliError::Version)?;
    if !metadata.is_file() || metadata.len() > 1024 * 1024 * 1024 {
        return Err(CliError::Version);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode();
        if mode & 0o111 == 0 || mode & 0o6002 != 0 {
            return Err(CliError::Version);
        }
    }
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|_| CliError::Version)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    if hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>()
        != expected
    {
        return Err(CliError::Version);
    }
    #[cfg(target_os = "macos")]
    {
        let (id, team) = match backend {
            Backend::Codex => ("codex", "2DC432GLL2"),
            Backend::Claude => ("com.anthropic.claude-code", "Q6L2SF6YDW"),
            Backend::Opencode => ("opencode", "5NZ4Q7NXJ4"),
            _ => return Err(CliError::Version),
        };
        let rule = format!(
            r#"=anchor apple generic and identifier "{id}" and certificate leaf[subject.OU] = "{team}""#
        );
        let ok = std::process::Command::new("/usr/bin/codesign")
            .env_clear()
            .args(["--verify", "--strict", "-R", &rule])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if !ok.is_ok_and(|s| s.success()) {
            return Err(CliError::Version);
        }
    }
    Ok(())
}

/// Resolve the native dependency of an npm launcher without executing JavaScript.
/// Both flattened and nested dependency trees are supported.
fn native_package(backend: Backend) -> PathBuf {
    let os = if cfg!(target_os = "macos") {
        "darwin"
    } else {
        "linux"
    };
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x64"
    };
    match backend {
        Backend::Codex => {
            let target = if os == "darwin" {
                "apple-darwin"
            } else {
                "unknown-linux-musl"
            };
            format!(
                "@openai/codex-{os}-{arch}/vendor/{}-{target}/bin/codex",
                env::consts::ARCH
            )
            .into()
        }
        Backend::Claude => format!("@anthropic-ai/claude-code-{os}-{arch}/claude").into(),
        Backend::Opencode => format!("@opencode/cli-{os}-{arch}/bin/opencode").into(),
        _ => unreachable!(),
    }
}

pub(super) fn discover(backend: Backend, _state: &State) -> Result<PathBuf> {
    #[cfg(test)]
    if let Some(f) = &_state.fixture {
        verify(&f.binary, backend)?;
        return Ok(f.binary.clone());
    }
    let name = backend.as_str();
    let mut candidates = vec![
        PathBuf::from("/usr/local/bin").join(name),
        PathBuf::from("/opt/homebrew/bin").join(name),
        PathBuf::from("/usr/bin").join(name),
    ];
    if let Some(home) = env::home_dir() {
        candidates.push(home.join(".local/bin").join(name));
        if backend == Backend::Opencode {
            candidates.push(home.join(".opencode/bin/opencode"));
        }
    }
    // Search only fixed executable names. Wrappers and unsigned substitutions fail the digest check.
    if let Some(search) = env::var_os("PATH") {
        candidates.extend(
            env::split_paths(&search)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(name)),
        );
    }
    let native = native_package(backend);
    let mut modules = Vec::new();
    for candidate in &candidates {
        if let Some(bin) = candidate.parent() {
            if bin.ends_with(".bin")
                && let Some(base) = bin.parent()
            {
                modules.push(base.to_path_buf());
            }
            if let Some(base) = bin.parent() {
                modules.push(base.join("lib/node_modules"));
            }
        }
    }
    let launcher = match backend {
        Backend::Codex => "@openai/codex",
        Backend::Claude => "@anthropic-ai/claude-code",
        Backend::Opencode => "@opencode/cli",
        _ => return Err(CliError::Invalid),
    };
    for base in modules {
        candidates.push(base.join(&native));
        candidates.push(base.join(launcher).join("node_modules").join(&native));
    }
    let mut error = CliError::Missing;
    for candidate in candidates {
        if candidate.is_file()
            && let Ok(path) = candidate.canonicalize()
        {
            match verify(&path, backend) {
                Ok(()) => return Ok(path),
                Err(e) => error = e,
            }
        }
    }
    Err(error)
}

pub(super) async fn build(
    grant: &Grant,
    root: &Path,
    origin: &str,
    token: &str,
    _state: &State,
) -> Result<Command> {
    // These managed hooks/configurations can run outside the CLI model-tool policy.
    let managed: &[&str] = match grant.backend {
        Backend::Claude => &[
            "/etc/claude-code",
            "/Library/Application Support/ClaudeCode",
            "/Library/Managed Preferences/com.anthropic.claudecode.plist",
        ],
        Backend::Opencode => &["/etc/opencode", "/Library/Application Support/opencode"],
        _ => &[],
    };
    if managed
        .iter()
        .any(|p| Path::new(p).try_exists().unwrap_or(true))
    {
        return Err(CliError::Sandbox);
    }
    for name in [
        "home", "work", "tmp", "config", "state", "cache", "data", "runtime",
    ] {
        fs::create_dir(root.join(name)).map_err(|_| CliError::Sandbox)?;
    }
    let work = root.join("work");
    let mut cmd = Command::new(&grant.executable);
    cmd.env_clear()
        .current_dir(&work)
        .env("HOME", root.join("home"))
        .env("PATH", "/usr/bin:/bin")
        .env("TMPDIR", root.join("tmp"))
        .env("LANG", "C.UTF-8")
        .env("HTTP_PROXY", origin)
        .env("HTTPS_PROXY", origin)
        .env("NO_PROXY", "127.0.0.1")
        .env("XDG_RUNTIME_DIR", root.join("runtime"));
    for key in ["STATE", "CONFIG", "CACHE", "DATA"] {
        cmd.env(
            format!("XDG_{key}_HOME"),
            root.join(key.to_ascii_lowercase()),
        );
    }
    match grant.backend {
        Backend::Codex => {
            let status = Command::new("/usr/bin/git")
                .env_clear()
                .env("HOME", root.join("home"))
                .env("PATH", "/usr/bin:/bin")
                .current_dir(&work)
                .args(["init", "-q", "--template="])
                .kill_on_drop(true)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await
                .map_err(|_| CliError::Sandbox)?;
            if !status.success() {
                return Err(CliError::Sandbox);
            }
            cmd.env("CODEX_HOME", root.join("home"))
                .env("PONDS_TOKEN", token)
                .args([
                    "exec",
                    "--json",
                    "--ephemeral",
                    "--ignore-user-config",
                    "--strict-config",
                    "--sandbox",
                    "read-only",
                    "--model",
                    &grant.model,
                ]);
            for feature in [
                "shell_tool",
                "shell_snapshot",
                "multi_agent",
                "goals",
                "hooks",
                "plugins",
                "apps",
                "browser_use",
                "image_generation",
                "view_image",
                "computer_use",
                "code_mode_host",
                "daemon_auto_start",
                "daemon_updates",
                "send_message_to_user_async",
            ] {
                cmd.args(["--disable", feature]);
            }
            for setting in [
                r#"approval_policy="never""#,
                r#"web_search="disabled""#,
                "project_doc_max_bytes=0",
                "analytics.enabled=false",
                r#"model_provider="ponds""#,
                r#"model_providers.ponds.name="ThousandPonds""#,
                r#"model_providers.ponds.env_key="PONDS_TOKEN""#,
                r#"model_providers.ponds.wire_api="responses""#,
                "model_providers.ponds.request_max_retries=0",
                "model_providers.ponds.stream_max_retries=0",
                &format!(r#"model_providers.ponds.base_url="{origin}/v1""#),
            ] {
                cmd.args(["-c", setting]);
            }
            cmd.arg("-");
        }
        Backend::Claude => {
            #[cfg(test)]
            if let Some(f) = &_state.fixture {
                cmd.env("PATH", format!("{}:/usr/bin:/bin", f.socat_dir.display()));
            }
            let settings = json!({"sandbox":{"enabled":true,"failIfUnavailable":true,
                "autoAllowBashIfSandboxed":false,"allowUnsandboxedCommands":false}});
            cmd.env("ANTHROPIC_API_KEY", token)
                .env("ANTHROPIC_BASE_URL", origin)
                .env("CLAUDE_CONFIG_DIR", root.join("home"))
                .env("DISABLE_AUTOUPDATER", "1")
                .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
                .env("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1")
                .env("CLAUDE_CODE_DISABLE_REPLAYED_THINKING_PROBE", "1")
                .env("CLAUDE_CODE_MAX_RETRIES", "0")
                .env("CLAUDE_CODE_NONSTREAMING_TIMEOUT_RETRIES", "0")
                .args([
                    "--restricted",
                    "--safe-mode",
                    "--bare",
                    "--disable-slash-commands",
                    "--tools",
                    "",
                    "--strict-mcp-config",
                    "--disallowedTools",
                    "mcp__*",
                    "--no-chrome",
                    "--permission-mode",
                    "dontAsk",
                    "--permission-prompts",
                    "none",
                    "--settings",
                    &settings.to_string(),
                    "--system-prompt",
                    "只回答给出的文本问题。",
                    "--model",
                    &grant.model,
                    "--no-session-persistence",
                    "--max-turns",
                    "1",
                    "--output-format",
                    "stream-json",
                    "--verbose",
                    "-p",
                ]);
        }
        Backend::Opencode => {
            let mut policies: Vec<_> = [
                "provider.use",
                "tool.use",
                "mcp.use",
                "plugin.use",
                "skill.use",
                "websearch.use",
                "integration.use",
                "integration.connect",
            ]
            .into_iter()
            .map(|a| json!({"action":a,"resource":"*","effect":"deny"}))
            .collect();
            for a in ["provider.use", "integration.use"] {
                policies.push(json!({"action":a,"resource":"ponds","effect":"allow"}));
            }
            let model = format!("ponds/{}", grant.model);
            let mut config = json!({"model":model,"update":"disable","snapshots":false,
                "providers":{"ponds":{"package":"@opencode/ai/providers/openai-compatible",
                    "env":["PONDS_TOKEN"],"settings":{"baseURL":format!("{origin}/v1")},
                    "models":{(grant.model.clone()):{"modelID":grant.model}}}},
                "permissions":[{"action":"*","resource":"*","effect":"deny"}],"policies":policies});
            for provider in ["lmstudio", "ollama", "vllm"] {
                config["providers"][provider] =
                    json!({"settings":{"baseURL":format!("{origin}/{provider}/v1")}});
            }
            cmd.env("PONDS_TOKEN", token)
                .env("OPENCODE_DB", root.join("private.db"))
                .env("OPENCODE_CONFIG_DIR", root.join("config/opencode"))
                .env("OPENCODE_CONFIG_CONTENT", config.to_string())
                .args([
                    "run",
                    "--standalone",
                    "--format",
                    "json",
                    "--model",
                    &model,
                    "--title",
                    "千潭阁",
                    "--archived",
                ]);
            for flag in [
                "AUTOUPDATE",
                "MODELS_FETCH",
                "PROJECT_CONFIG",
                "FREE_MODELS",
                "FILEWATCHER",
                "FFF",
                "CLAUDE_CODE",
                "GZIP",
            ] {
                cmd.env(format!("OPENCODE_DISABLE_{flag}"), "1");
            }
        }
        Backend::Responses => return Err(CliError::Invalid),
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    Ok(cmd)
}
