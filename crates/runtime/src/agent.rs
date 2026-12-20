//! The sole desktop agent driver. One ephemeral Codex app-server per lease.
//! Codex owns Responses transport. Only Chat Completions and Claude Messages
//! need the loopback adapter to translate their provider protocols.
use crate::{
    cli, interactive,
    responses::{self, Turn, TurnError},
    worker::Job,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    process::Stdio,
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
use thousandponds_core::{Backend, CodexMode, CodexSource, MAX_RESULT, MAX_ROUNDS, Protocol, Step};
use tokio::{
    net::TcpListener,
    process::Command,
    sync::oneshot,
    time::{sleep, timeout},
};

mod native;
mod permissions;
mod relay;
mod rpc;
#[cfg(test)]
mod tests;

// Keep the actual child handle available to the synchronous review worker
// and owner IPC while the async RPC loop is waiting. A PID alone can be reused.
// The offline test fixture never attaches a child.
#[derive(Clone, Default)]
pub(crate) struct ServerProcess(Arc<Mutex<Option<tokio::process::Child>>>);

impl ServerProcess {
    pub(crate) fn running(&self) -> bool {
        self.0.lock().is_ok_and(|mut slot| {
            slot.as_mut()
                .is_none_or(|child| matches!(child.try_wait(), Ok(None)))
        })
    }

    #[cfg(test)]
    pub(crate) fn stop_fixture(&self) {
        self.0
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .start_kill()
            .unwrap();
    }
}

type Result<T> = std::result::Result<T, TurnError>;
type Exchange = [Value; 2];
type Request = (oneshot::Sender<Result<Turn>>, Option<Exchange>);

// Project payloads and guidance exchanges live only for this app-server session.
// Reinsert them between durable calls after every fresh context lookup, so
// revoking a memory still takes effect and tool call IDs cannot be reused.
#[derive(Default)]
struct Transient(Vec<(usize, Exchange)>);

impl Transient {
    fn merge(&mut self, history: &mut Vec<Value>, next: Option<Exchange>) -> Result<()> {
        if self.0.is_empty() && next.is_none() {
            return Ok(());
        }
        let positions: Vec<_> = history
            .iter()
            .enumerate()
            .filter(|(_, item)| item["type"] == "function_call")
            .map(|(index, _)| index)
            .chain(std::iter::once(history.len()))
            .collect();
        if let Some(pair) = next {
            self.0.push((positions.len() - 1, pair));
        }
        for (ordinal, pair) in self.0.iter().rev() {
            let index = *positions.get(*ordinal).ok_or_else(invalid)?;
            history.splice(index..index, pair.clone());
        }
        if serde_json::to_vec(history).map_err(|_| invalid())?.len() > responses::MAX_REQUEST {
            return Err(TurnError::Failed("工具内容超出单次请求限制，已停止".into()));
        }
        Ok(())
    }
}

fn transient_exchange(job: &Job<'_>, name: &str, call_id: &str, args: &Value) -> Result<Exchange> {
    // Reviews can make blocking provider requests. Run them outside the Tokio
    // context and outside the per-model-response timeout. The scoped worker
    // checks cancellation while waiting and cannot outlive the current lease.
    let text = thread::scope(|scope| {
        thread::Builder::new()
            .name("ponds-review".into())
            .spawn_scoped(scope, || match name {
                "ask_guidance" => {
                    job.guidance_call(call_id, args["question"].as_str().ok_or_else(invalid)?)
                }
                _ if job.lease.task.project => job.project_call(call_id, name, args),
                _ => Err(invalid()),
            })
            .map_err(|_| stopped())?
            .join()
            .map_err(|_| stopped())?
    })?;
    job.check()?;
    if text.contains(job.key.expose())
        || text.contains('\0')
        || (name == "ask_guidance" && text.trim().is_empty())
    {
        return Err(invalid());
    }
    Ok([
        json!({"type":"function_call","name":name,"call_id":call_id,"arguments":args.to_string()}),
        json!({"type":"function_call_output","call_id":call_id,"output":text}),
    ])
}

fn stopped() -> TurnError {
    TurnError::Interrupted("Codex 连接中断或超时，请核对任务后再重试".into())
}
fn invalid() -> TurnError {
    TurnError::Failed("Codex 返回了不支持的事件或工具请求，已停止".into())
}
fn missing() -> TurnError {
    TurnError::Failed(cli::CliError::Bundled.message().into())
}

#[derive(Clone, Copy)]
enum Destination {
    Bound,
    #[cfg(test)]
    Local(std::net::SocketAddr),
}

pub(crate) fn run(binary: &Path, job: &Job<'_>) -> Result<Option<String>> {
    start(binary, job, Destination::Bound)
}

#[cfg(test)]
fn run_local(binary: &Path, job: &Job<'_>, addr: std::net::SocketAddr) -> Result<Option<String>> {
    start(binary, job, Destination::Local(addr))
}

// Each model step starts a separate line in the task's bounded live preview.
fn display<'a>(job: &'a Job<'_>) -> impl FnMut(&str) + 'a {
    let mut first = true;
    move |chunk| {
        if let Ok(mut live) = job.live.lock() {
            let current = live.entry(job.lease.task.id.clone()).or_default();
            if first && !current.is_empty() {
                current.push('\n');
            }
            first = false;
            if current.len() + chunk.len() <= 4 * MAX_RESULT {
                current.push_str(chunk);
            }
        }
    }
}

// Keep the blocking HTTPS adapter off the process/RPC event loop. The scoped
// thread cannot outlive the lease or initiate another POST on its own.
fn provider(job: &Job<'_>, target: Destination, requests: mpsc::Receiver<Request>) {
    let service = &job.bound.service;
    let project = job.lease.task.project;
    let mut history = Transient::default();
    for (reply, next) in requests {
        if reply.is_closed() {
            break;
        }
        let result = job.input().and_then(|mut input| {
            history.merge(&mut input, next)?;
            let mut display = display(job);
            let mut on_text = |chunk: &str| {
                if !reply.is_closed() {
                    display(chunk);
                }
            };
            job.check()?;
            match target {
                Destination::Bound => {
                    responses::agent_turn(service, job.key, &input, project, &mut on_text)
                }
                #[cfg(test)]
                Destination::Local(addr) => responses::agent_turn_local(
                    service,
                    job.key,
                    &input,
                    project,
                    &mut on_text,
                    addr,
                ),
            }
        });
        if reply.send(result).is_err() {
            break;
        }
    }
}

fn start(binary: &Path, job: &Job<'_>, target: Destination) -> Result<Option<String>> {
    job.check()?;
    let local_error = |_| {
        TurnError::Failed(
            "本机 Codex 0.178.0 未安装或校验失败，请检查安装或在全局设置中选择内置版本".into(),
        )
    };
    let (binary, _pinned) = match job.attempt.source {
        CodexSource::Bundled => (
            binary.to_owned(),
            cli::verify_bundled(binary).map_err(|_| missing())?,
        ),
        CodexSource::Local => {
            let path = cli::verified_native(Backend::Codex).map_err(local_error)?;
            #[cfg(windows)]
            let pinned = cli::verify_native(&path, Backend::Codex).map_err(local_error)?;
            #[cfg(unix)]
            let pinned = vec![];
            (path, pinned)
        }
    };
    job.binary.set(binary.clone()).map_err(|_| invalid())?;
    let profile = interactive::profile().map_err(TurnError::Failed)?;
    let mut cmd = interactive::agent_command(&binary, profile.path()).map_err(TurnError::Failed)?;
    native::configure_model(
        &mut cmd,
        profile.path(),
        &job.bound.service.model,
        job.lease.task.project,
    )?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| stopped())?;
    let result = match job.bound.service.protocol {
        Protocol::Openai => runtime.block_on(native::launch(cmd, job, target)),
        Protocol::OpenaiChat | Protocol::Claude => thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            scope.spawn(move || provider(job, target, rx));
            runtime.block_on(translated(cmd, job, tx))
        }),
    };
    drop(runtime);
    profile.close().map_err(|_| {
        TurnError::Interrupted("无法清理 Codex 临时目录，请检查本机任务记录".into())
    })?;
    result
}

async fn translated(
    mut cmd: std::process::Command,
    job: &Job<'_>,
    tx: mpsc::Sender<Request>,
) -> Result<Option<String>> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|_| stopped())?;
    let host = listener.local_addr().map_err(|_| stopped())?.to_string();
    let origin = format!("http://{host}");
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|_| stopped())?;
    let token = secret
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    cmd.env("PONDS_TOKEN", &token)
        .env("HTTP_PROXY", &origin)
        .env("HTTPS_PROXY", &origin)
        .env("NO_PROXY", "127.0.0.1");
    let relay = relay::Relay {
        listener,
        host,
        token,
        tx,
    };
    launch(cmd, job, &format!("{origin}/v1"), Some(relay)).await
}

async fn launch(
    mut cmd: std::process::Command,
    job: &Job<'_>,
    base_url: &str,
    relay: Option<relay::Relay>,
) -> Result<Option<String>> {
    let model = &job.bound.service.model;
    cmd.args(["app-server", "--stdio", "--strict-config"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for setting in [
        &format!("model={}", json!(model)),
        r#"model_provider="ponds""#,
        r#"model_providers.ponds.name="ThousandPonds""#,
        &format!("model_providers.ponds.base_url={}", json!(base_url)),
        r#"model_providers.ponds.wire_api="responses""#,
        r#"model_providers.ponds.env_key="PONDS_TOKEN""#,
        "model_providers.ponds.requires_openai_auth=false",
        "model_providers.ponds.supports_websockets=false",
        "model_providers.ponds.request_max_retries=0",
        "model_providers.ponds.stream_max_retries=0",
        r#"cli_auth_credentials_store="ephemeral""#,
        r#"mcp_oauth_credentials_store="disabled""#,
        r#"history.persistence="none""#,
        r#"approval_policy="never""#,
        r#"sandbox_mode="read-only""#,
        r#"web_search="disabled""#,
        r#"shell_environment_policy.inherit="none""#,
        "project_doc_max_bytes=0",
        "sandbox_workspace_write.exclude_slash_tmp=true",
        "sandbox_workspace_write.exclude_tmpdir_env_var=true",
        "sandbox_workspace_write.network_access=false",
        "include_environment_context=false",
        "include_permissions_instructions=false",
        "skills.include_instructions=false",
        "skills.bundled.enabled=false",
        "analytics.enabled=false",
        "feedback.enabled=false",
        "check_for_update_on_startup=false",
    ] {
        cmd.args(["-c", setting]);
    }
    // The process itself always starts read-only. Only the lease-specific
    // ephemeral thread can be given the selected permissions.
    if job.lease.task.codex_mode != CodexMode::Legacy && relay.is_none() {
        cmd.args([
            "--enable",
            "default_mode_request_user_input",
            "-c",
            "tools.experimental_request_user_input.enabled=true",
        ]);
    } else {
        cmd.args(["-c", "tools.experimental_request_user_input.enabled=false"]);
    }
    #[cfg(windows)]
    if matches!(
        job.lease.task.codex_mode,
        CodexMode::AutoReview | CodexMode::Manual
    ) {
        cmd.args(["-c", r#"windows.sandbox="mxc""#]);
    }
    for feature in [
        "request_permissions_tool",
        "skill_mcp_dependency_install",
        "shell_tool",
        "unified_exec",
        "code_mode",
        "code_mode_only",
        "multi_agent_v2",
        "unbounded_connection_retries",
        "use_agent_identity",
        "sleep_tool",
        "memories",
        "shell_snapshot",
        "shell_snapshot_v2",
        "multi_agent",
        "goals",
        "hooks",
        "plugins",
        "plugin_hooks",
        "apps",
        "browser_use",
        "image_generation",
        "view_image",
        "computer_use",
        "code_mode_host",
        "daemon_auto_start",
        "daemon_updates",
        "send_message_to_user_async",
        "remote_control",
        "api_key_model_discovery",
        "chatgpt_account_switching",
        "realtime_conversation",
    ] {
        cmd.args(["--disable", feature]);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    job.check()?;
    #[cfg(unix)]
    if job.attempt.source == CodexSource::Local {
        // Recheck after profile setup, just before handing over the scoped environment.
        cli::verify_native(Path::new(cmd.get_program()), Backend::Codex)
            .map_err(|_| TurnError::Failed("本机 Codex 在启动前未通过复核".into()))?;
        job.check()?;
    }
    let work = cmd.get_current_dir().ok_or_else(invalid)?.to_owned();
    #[cfg(unix)]
    let work = work.canonicalize().map_err(|_| stopped())?;
    let mut child = Command::from(cmd)
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| TurnError::Failed("Codex 进程启动失败，请检查安装和执行权限".into()))?;
    job.attempt.spawned(child.id());
    let mut rpc = rpc::Session::attach(&mut child, work)?;
    *job.server.0.lock().map_err(|_| stopped())? = Some(child);
    let cancelled = async {
        loop {
            sleep(Duration::from_millis(150)).await;
            job.check()?;
        }
    };
    let drive = async {
        match &relay {
            Some(adapter) => drive_translated(job, &mut rpc, adapter).await,
            None => native::drive(job, &mut rpc).await,
        }
    };
    let result = tokio::select! {
        r = drive => r,
        r = cancelled => r,
    };
    // A suspended parent releases the worker and its process. Its tool call and
    // child IDs have already committed. Resume starts from the stored context.
    if !matches!(result, Ok(Some(_))) {
        let _ = timeout(Duration::from_millis(300), rpc.interrupt()).await;
    }
    drop(rpc);
    drop(relay);
    let mut child = job
        .server
        .0
        .lock()
        .map_err(|_| stopped())?
        .take()
        .ok_or_else(stopped)?;
    let exited = match timeout(Duration::from_secs(2), child.wait()).await {
        Ok(Ok(status)) => {
            job.attempt.exited(status.code());
            status.success()
        }
        _ => {
            if child.kill().await.is_err() {
                job.attempt.finish(
                    crate::processes::Status::Interrupted,
                    "进程回收失败，无法确认 Codex 已退出",
                );
            }
            false
        }
    };
    let result = if !exited && matches!(result, Ok(Some(_))) {
        Err(stopped())
    } else {
        result
    };
    // The blocking provider adapter can outlive the child after cancellation.
    job.complete(&result);
    result
}

async fn drive_translated(
    job: &Job<'_>,
    rpc: &mut rpc::Session,
    relay: &relay::Relay,
) -> Result<Option<String>> {
    timeout(Duration::from_secs(20), rpc.begin(job, None))
        .await
        .map_err(|_| stopped())??;
    let mut prior = None;
    let mut next = None;
    for _ in 0..=MAX_ROUNDS {
        // Neither a provider tool proposal nor a server RPC on its own can
        // cause a side effect. Both must agree on this exact call and turn.
        let pair = async {
            tokio::try_join!(
                relay.exchange(job, prior.as_deref(), next.take()),
                rpc.action(|_| Ok(()))
            )
        };
        let (turn, event) = timeout(Duration::from_secs(85), pair)
            .await
            .map_err(|_| stopped())??;
        job.check()?;
        match (turn, event) {
            (Turn::Final(text), rpc::Event::Final(actual)) if text == actual => {
                return Ok(Some(text));
            }
            (
                Turn::Transient {
                    name,
                    call_id,
                    arguments,
                },
                rpc::Event::Call { params },
            ) => {
                if params["callId"] != call_id
                    || params["tool"] != name
                    || params["arguments"] != arguments
                    || !params["namespace"].is_null()
                {
                    return Err(invalid());
                }
                let pair = transient_exchange(job, &name, &call_id, &arguments)?;
                rpc.respond(&call_id, pair[1]["output"].as_str().ok_or_else(invalid)?)
                    .await?;
                next = Some(pair);
                prior = Some(call_id);
            }
            (
                Turn::Call {
                    output,
                    call_id,
                    action,
                },
                rpc::Event::Call { params },
            ) => {
                let call = output.last().ok_or_else(invalid)?;
                let args: Value =
                    serde_json::from_str(call["arguments"].as_str().ok_or_else(invalid)?)
                        .map_err(|_| invalid())?;
                if params["callId"] != call_id
                    || params["tool"] != call["name"]
                    || params["arguments"] != args
                    || !params["namespace"].is_null()
                {
                    return Err(invalid());
                }
                if job.apply(&output, &call_id, action)? == Step::Waiting {
                    return Ok(None);
                }
                let ctx = job.store.context(job.lease).map_err(|_| stopped())?;
                let last = ctx
                    .history
                    .last()
                    .filter(|v| v["call_id"] == call_id)
                    .ok_or_else(stopped)?;
                let text = last["output"].as_str().ok_or_else(stopped)?;
                rpc.respond(&call_id, text).await?;
                prior = Some(call_id);
            }
            _ => return Err(invalid()),
        }
    }
    Err(TurnError::Failed("任务已达到工具调用次数上限".into()))
}
