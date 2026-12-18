//! User-approved, single-turn text jobs. The CLI never receives the upstream key.
use crate::processes::{Attempt, Processes, Status};
use aws_lc_rs::digest::{self, SHA256};
use std::{
    collections::HashMap,
    fmt, fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use thousandponds_core::{Backend, CodexSource, Lease, Store, Task};
use zeroize::Zeroizing;

mod command;
pub(crate) mod process;
mod protocol;
mod relay;
#[cfg(test)]
mod tests;

type Result<T> = std::result::Result<T, CliError>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CliError {
    Invalid,
    Missing,
    Bundled,
    Version,
    Sandbox,
    Denied,
    Busy,
    Process,
    Protocol,
    Policy,
    Credentials,
    Provider,
    Limit,
    Interrupted,
    Cleanup,
}

impl CliError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Invalid => "请检查工具、模型名称、任务文本和本次专用密钥",
            Self::Bundled => "内置 Codex 0.178.0 缺失或校验失败，请重新安装千潭阁",
            Self::Missing => "未找到本机 CLI 原生程序，请检查安装及路径",
            Self::Version => "CLI 版本、签名或平台未通过兼容性校验",
            Self::Sandbox => "工作目录、沙箱依赖或受管策略不满足隔离要求",
            Self::Denied => "本次 CLI 授权无效或已过期，请重新确认",
            Self::Busy => "待执行的本机任务已满，请稍后再试",
            Self::Process => "本机 CLI 启动或执行失败",
            Self::Protocol => "CLI 或服务未返回完整的单轮文本结果",
            Self::Policy => "检测到工具调用、额外请求或授权以外的内容，已拒绝",
            Self::Credentials => "服务拒绝了本次凭证，请检查账户和模型权限",
            Self::Provider => "指定服务未接受请求，请检查模型、配额及服务状态",
            Self::Limit => "本次 CLI 输入或输出超过限制",
            Self::Interrupted => "CLI 调用中断，可能已计费，请核实后重新授权",
            Self::Cleanup => "本机进程或临时目录回收未确认，请检查后再运行",
        }
    }

    pub fn interrupted(&self) -> bool {
        matches!(self, Self::Interrupted | Self::Cleanup)
    }
}
impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}
impl std::error::Error for CliError {}

pub fn valid_model(model: &str) -> bool {
    model.len() <= 128
        && model
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
}

struct Grant {
    backend: Backend,
    owner: String,
    prompt_hash: digest::Digest,
    model: String,
    key: Zeroizing<String>,
    executable: PathBuf,
    source: Option<CodexSource>,
    expires: Instant,
}

#[derive(Default)]
struct State {
    pending: Mutex<HashMap<String, Grant>>,
    stopped: AtomicBool,
    root: Option<PathBuf>,
    bundled: PathBuf,
    processes: Processes,
    #[cfg(test)]
    fixture: Option<tests::Fixture>,
}

/// Share the same value between the owner interface and the worker pool.
#[derive(Clone, Default)]
pub struct CliGrants(Arc<State>);

impl CliGrants {
    /// Disable only CLI submission if the private run directory is unavailable.
    pub fn unavailable() -> Self {
        let grants = Self::default();
        grants.shutdown();
        grants
    }

    /// Use only the application's private run directory after the singleton lock is held.
    pub fn new(workspace: impl AsRef<Path>, bundled: PathBuf) -> Result<Self> {
        let path = workspace.as_ref();
        let clean = || -> std::io::Result<()> {
            fs::create_dir_all(path)?;
            if !fs::symlink_metadata(path)?.is_dir() {
                return Err(std::io::ErrorKind::InvalidInput.into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
            }
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                if entry.file_type()?.is_dir()
                    && entry.file_name().to_str().is_some_and(|n| {
                        n.strip_prefix("run-").is_some_and(|s| {
                            s.len() == 24 && s.bytes().all(|b| b.is_ascii_alphanumeric())
                        })
                    })
                {
                    fs::remove_dir_all(entry.path())?;
                }
            }
            Ok(())
        };
        clean().map_err(|_| CliError::Cleanup)?;
        Ok(Self(Arc::new(State {
            bundled,
            root: Some(path.canonicalize().map_err(|_| CliError::Sandbox)?),
            ..State::default()
        })))
    }

    /// The host calls this only after confirming the exact tool, model, text and billing source.
    pub fn submit(
        &self,
        store: &Store,
        assistant_id: &str,
        backend: Backend,
        model: &str,
        prompt: &str,
        api_key: String,
    ) -> Result<Task> {
        let key = Zeroizing::new(api_key);
        // The reviewed one-shot sandbox depends on Unix process isolation.
        // Windows still supports isolated app-server jobs and the foreground terminal.
        if cfg!(windows) || self.0.stopped.load(Ordering::Acquire) {
            return Err(CliError::Sandbox);
        }
        if backend == Backend::Responses
            || !valid_model(model)
            || prompt.trim().is_empty()
            || prompt.contains('\0')
            || prompt.len() > 32768
            || !(8..=4096).contains(&key.len())
            || !key.bytes().all(|b| b.is_ascii_graphic())
            || prompt.contains(key.as_str())
            || model.contains(key.as_str())
        {
            return Err(CliError::Invalid);
        }
        // Bind the chosen source and executable to this exact authorization.
        // Changing the preference later must not redirect a queued CLI grant.
        let source = (backend == Backend::Codex)
            .then(|| store.codex_source().map_err(|_| CliError::Denied))
            .transpose()?;
        let executable = match source {
            Some(CodexSource::Bundled) => {
                verify_bundled(&self.0.bundled)?;
                self.0.bundled.clone()
            }
            _ => command::discover(backend, &self.0)?,
        };
        let mut pending = self.0.pending.lock().map_err(|_| CliError::Denied)?;
        if self.0.stopped.load(Ordering::Acquire) {
            return Err(CliError::Denied);
        }
        pending.retain(|_, g| g.expires > Instant::now());
        if pending.len() >= 32 {
            return Err(CliError::Busy);
        }
        // The worker must acquire this lock before it can consume a newly inserted row.
        let task = store
            .submit_cli(assistant_id, backend, prompt)
            .map_err(|_| CliError::Invalid)?;
        pending.insert(
            task.id.clone(),
            Grant {
                backend,
                owner: assistant_id.into(),
                prompt_hash: digest::digest(&SHA256, task.prompt.as_bytes()),
                model: model.into(),
                key,
                executable,
                source,
                expires: Instant::now() + Duration::from_secs(300),
            },
        );
        Ok(task)
    }

    pub fn revoke(&self, task_id: &str) {
        if let Ok(mut pending) = self.0.pending.lock() {
            pending.remove(task_id);
        }
    }

    pub fn shutdown(&self) {
        self.0.stopped.store(true, Ordering::Release);
        if let Ok(mut pending) = self.0.pending.lock() {
            pending.clear();
        }
    }

    pub(crate) fn processes(&self) -> &Processes {
        &self.0.processes
    }

    pub fn run(&self, store: &Store, lease: &Lease) -> Result<String> {
        let task = &lease.task;
        let active =
            || !self.0.stopped.load(Ordering::Acquire) && store.active(lease).unwrap_or(false);
        if !active() {
            return Err(CliError::Denied);
        }
        let grant = self
            .0
            .pending
            .lock()
            .map_err(|_| CliError::Denied)?
            .remove(&task.id)
            .ok_or(CliError::Denied)?;
        if grant.owner != task.assistant_id
            || grant.backend != task.backend
            || grant.prompt_hash.as_ref()
                != digest::digest(&SHA256, task.prompt.as_bytes()).as_ref()
            || task.parent_id.is_some()
            || task.session_id.is_some()
            || task.initiator_id.is_some()
            || task.service_id.is_some()
            || grant.expires <= Instant::now()
        {
            return Err(CliError::Denied);
        }
        let attempt = grant
            .source
            .map(|source| self.processes().start(&task.id, source));
        let result = self.invoke(store, lease, &grant, attempt.as_ref(), &active);
        if let Some(attempt) = attempt {
            let (status, reason) = match &result {
                Ok(_) => (Status::Succeeded, "单次文本已返回，执行结束"),
                Err(_) if matches!(store.active(lease), Ok(false)) => {
                    (Status::Cancelled, "任务已取消")
                }
                Err(e) if e.interrupted() => (Status::Interrupted, e.message()),
                Err(e) => (Status::Failed, e.message()),
            };
            attempt.finish(status, reason);
        }
        result
    }

    fn invoke(
        &self,
        store: &Store,
        lease: &Lease,
        grant: &Grant,
        attempt: Option<&Attempt<'_>>,
        active: &dyn Fn() -> bool,
    ) -> Result<String> {
        let task = &lease.task;
        if grant.source == Some(CodexSource::Bundled) {
            verify_bundled(&grant.executable)?;
        } else {
            command::verify(&grant.executable, grant.backend)?;
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("run-").rand_bytes(24);
        let temp = match &self.0.root {
            Some(root) => builder.tempdir_in(root),
            None => builder.tempdir(),
        }
        .map_err(|_| CliError::Sandbox)?;
        let start = Instant::now();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| CliError::Process)?;
        let result = runtime.block_on(process::invoke(
            &self.0,
            grant,
            temp.path(),
            &task.prompt,
            active,
            attempt,
        ));
        drop(runtime);
        temp.close().map_err(|_| CliError::Cleanup)?;
        if !active() {
            return Err(CliError::Interrupted);
        }
        store
            .record_cli(
                lease,
                command::version(task.backend),
                start.elapsed().as_millis() as u64,
            )
            .map_err(|_| CliError::Interrupted)?;
        result
    }
}

// Windows keeps read-only handles across CreateProcess. The bundle contains
// only the reviewed main executable, not the local terminal's companion tools.
pub(crate) fn verify_bundled(path: &Path) -> Result<Vec<fs::File>> {
    if !path.is_absolute() || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(CliError::Bundled);
    }
    #[cfg(unix)]
    {
        verify_native(path, Backend::Codex).map_err(|_| CliError::Bundled)?;
        Ok(vec![])
    }
    #[cfg(windows)]
    windows::verify_agent(path)
        .map(|file| vec![file])
        .map_err(|_| CliError::Bundled)
}

#[cfg(unix)]
pub(crate) fn verified_native(backend: Backend) -> Result<PathBuf> {
    command::discover(backend, &State::default())
}

#[cfg(unix)]
pub(crate) fn verify_native(path: &Path, backend: Backend) -> Result<()> {
    command::verify(path, backend)
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::{verified_native, verify_native};
