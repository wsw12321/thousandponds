//! Local queue runner. The desktop host holds the single-instance lock for its lifetime.
use crate::{
    cli::CliGrants,
    credentials::{ApiKey, Vault, service_key},
    processes::{Attempt, Processes, Status},
    project::Projects,
    responses::TurnError,
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex, RwLock, RwLockReadGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use thousandponds_core::{
    Action, Backend, Context, Lease, MAX_RESULT, MAX_ROUNDS, MemoryState, Phase, RuntimeService,
    Service, Step, Store,
};

mod delegation;

const GLOBAL: usize = 4;
const PER_ROOT: usize = 2;
const IDLE: Duration = Duration::from_millis(350);

/// The desktop fixture provides its own implementation. No transport is selected by IPC.
pub trait Runtime: Send + Sync {
    fn coordinate(
        &self,
        _service: &Service,
        _key: &ApiKey,
        _instructions: &str,
        _input: &str,
    ) -> Result<String, TurnError> {
        Err(TurnError::Failed("此执行器不支持递归委派".into()))
    }
    /// A text-only question within the active task, with no delegation or tools.
    fn task_guidance(
        &self,
        service: &Service,
        key: &ApiKey,
        input: &str,
    ) -> Result<String, TurnError> {
        self.coordinate(service, key, crate::review::GUIDANCE, input)
    }
    fn agent(&self, job: &Job<'_>) -> Result<Option<String>, TurnError>;
    fn cli(&self, store: &Store, lease: &Lease) -> Result<String, TurnError>;
    fn shutdown(&self) {}
}

struct Installed(CliGrants, PathBuf);

impl Runtime for Installed {
    fn coordinate(
        &self,
        service: &Service,
        key: &ApiKey,
        instructions: &str,
        input: &str,
    ) -> Result<String, TurnError> {
        crate::responses::coordinate(service, key, instructions, input)
    }

    fn task_guidance(
        &self,
        service: &Service,
        key: &ApiKey,
        input: &str,
    ) -> Result<String, TurnError> {
        crate::responses::task_guidance(service, key, input)
    }

    fn agent(&self, job: &Job<'_>) -> Result<Option<String>, TurnError> {
        crate::agent::run(&self.1, job)
    }

    fn cli(&self, store: &Store, lease: &Lease) -> Result<String, TurnError> {
        self.0.run(store, lease).map_err(|e| {
            if e.interrupted() {
                TurnError::Interrupted(e.message().into())
            } else {
                TurnError::Failed(e.message().into())
            }
        })
    }

    fn shutdown(&self) {
        self.0.shutdown();
    }
}

pub struct Worker {
    state: Arc<State>,
    dispatcher: Mutex<Option<JoinHandle<()>>>,
}

struct State {
    store: Store,
    vault: Arc<dyn Vault>,
    runtime: Arc<dyn Runtime>,
    stopping: AtomicBool,
    healthy: AtomicBool,
    live: Live,
    projects: Projects,
    processes: Processes,
    // Jobs and owner mutations may run together. Installation needs both
    // exclusive access and a drained queue. An idle poll is safe to wait for.
    activity: RwLock<()>,
    polling: Mutex<()>,
}

impl Worker {
    pub fn start(
        store: Store,
        vault: Arc<dyn Vault>,
        grants: CliGrants,
        binary: PathBuf,
    ) -> Result<Self, String> {
        let processes = grants.processes().clone();
        Self::with_processes(store, vault, Arc::new(Installed(grants, binary)), processes)
    }

    pub fn with_runtime(
        store: Store,
        vault: Arc<dyn Vault>,
        runtime: Arc<dyn Runtime>,
    ) -> Result<Self, String> {
        Self::with_processes(store, vault, runtime, Processes::default())
    }

    fn with_processes(
        store: Store,
        vault: Arc<dyn Vault>,
        runtime: Arc<dyn Runtime>,
        processes: Processes,
    ) -> Result<Self, String> {
        store.recover().map_err(|_| "无法恢复本机任务队列")?;
        let state = Arc::new(State {
            store,
            vault,
            runtime,
            stopping: AtomicBool::new(false),
            healthy: AtomicBool::new(true),
            live: Live::default(),
            projects: Projects::default(),
            processes,
            activity: RwLock::new(()),
            polling: Mutex::new(()),
        });
        let shared = Arc::clone(&state);
        let dispatcher = thread::Builder::new()
            .name("ponds-queue".into())
            .spawn(move || shared.dispatch())
            .map_err(|_| "无法启动后台任务调度")?;
        Ok(Self {
            state,
            dispatcher: Mutex::new(Some(dispatcher)),
        })
    }

    pub(crate) fn projects(&self) -> &Projects {
        &self.state.projects
    }

    pub(crate) fn codex_processes(&self) -> Value {
        self.state.processes.snapshot()
    }

    pub(crate) fn live(&self) -> Value {
        self.state
            .live
            .lock()
            .map(|text| json!(&*text))
            .unwrap_or_else(|_| json!({}))
    }

    pub fn running(&self) -> bool {
        !self.state.stopping.load(Ordering::Acquire)
            && self.state.healthy.load(Ordering::Acquire)
            && self
                .dispatcher
                .lock()
                .is_ok_and(|thread| thread.as_ref().is_some_and(|thread| !thread.is_finished()))
    }

    pub(crate) fn begin_mutation(&self) -> Result<RwLockReadGuard<'_, ()>, String> {
        self.state
            .activity
            .try_read()
            .map_err(|_| "正在安装更新，暂时无法更改。".into())
    }

    pub(crate) fn install_if_idle<T>(
        &self,
        install: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        const BUSY: &str = "有任务或操作尚未结束，请完成后再安装更新。";
        const UNAVAILABLE: &str = "无法确认本地任务状态，未安装更新。";
        let _exclusive = self.state.activity.try_write().map_err(|_| BUSY)?;
        // Do not report a busy queue for an empty poll. Wait for the single
        // claim transaction, then keep the dispatcher out until launch returns.
        let _pause = self.state.polling.lock().map_err(|_| UNAVAILABLE)?;
        if self.state.stopping.load(Ordering::Acquire)
            || !self.state.healthy.load(Ordering::Acquire)
        {
            return Err(UNAVAILABLE.into());
        }
        if self
            .state
            .store
            .has_active_tasks()
            .map_err(|_| UNAVAILABLE)?
        {
            return Err(BUSY.into());
        }
        // stop() would interrupt work and revoke grants irreversibly. A failed
        // installer launch must simply release both guards and resume polling.
        // Catch a plugin panic before it can poison the queue's two locks.
        catch_unwind(AssertUnwindSafe(install))
            .unwrap_or_else(|_| Err("安装程序异常，请先核对更新状态。".into()))
    }

    pub fn stop(&self) {
        let mut dispatcher = self.dispatcher.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(thread) = dispatcher.take() {
            self.state.stopping.store(true, Ordering::Release);
            thread.thread().unpark();
            self.state.runtime.shutdown();
            let _ = thread.join();
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

impl State {
    /// One polling thread avoids four competing write transactions while idle.
    fn dispatch(self: Arc<Self>) {
        let mut threads = Vec::<JoinHandle<()>>::with_capacity(GLOBAL);
        while !self.stopping.load(Ordering::Acquire) {
            for i in (0..threads.len()).rev() {
                if threads[i].is_finished() {
                    let _ = threads.swap_remove(i).join();
                }
            }
            if threads.len() < GLOBAL
                && let Ok(_poll) = self.polling.try_lock()
            {
                let claimed = self.store.claim(GLOBAL, PER_ROOT);
                self.healthy.store(claimed.is_ok(), Ordering::Release);
                if let Ok(Some(lease)) = claimed {
                    let state = self.clone();
                    let current = lease.clone();
                    let queue = thread::current();
                    match thread::Builder::new()
                        .name("ponds-task".into())
                        .spawn(move || {
                            state.process(&current);
                            queue.unpark();
                        }) {
                        Ok(handle) => threads.push(handle),
                        Err(_) => {
                            self.healthy.store(false, Ordering::Release);
                            let _ = self.store.interrupt(&lease, "无法启动任务线程");
                        }
                    }
                    continue;
                }
            }
            thread::park_timeout(IDLE);
        }
        for thread in threads {
            let _ = thread.join();
        }
    }

    fn check(&self, lease: &Lease) -> Result<(), TurnError> {
        if self.stopping.load(Ordering::Acquire) || !self.store.active(lease).map_err(storage)? {
            return Err(TurnError::Interrupted(
                "任务已停止，未继续请求外部服务".into(),
            ));
        }
        self.projects.check(&self.store, lease)
    }

    fn process(&self, lease: &Lease) {
        // A cancelled row can still have an in-flight transport or CLI cleanup.
        // Keep the guard until both the work and its final DB writes have ended.
        let _active = self.activity.read().unwrap_or_else(|e| e.into_inner());
        let outcome = catch_unwind(AssertUnwindSafe(|| self.execute(lease)))
            .unwrap_or_else(|_| Err(TurnError::Interrupted("任务线程意外中断".into())));
        if let Ok(mut live) = self.live.lock() {
            live.remove(&lease.task.id);
        }
        // A waiting parent no longer owns a lease. A cancelled task must never be revived.
        if matches!(outcome, Ok(None)) || matches!(self.store.active(lease), Ok(false)) {
            return;
        }
        let outcome = if self.stopping.load(Ordering::Acquire) {
            Err(TurnError::Interrupted(
                "程序已退出，请确认外部调用状态".into(),
            ))
        } else {
            outcome
        };
        let terminal = !matches!(outcome, Err(TurnError::Interrupted(_)));
        let saved = match outcome {
            Ok(Some(text)) if valid_text(&text) => self.store.finish(lease, true, &text),
            Ok(_) => self.store.finish(lease, false, "结果为空、过长或格式无效"),
            Err(TurnError::Failed(reason)) => self.store.finish(lease, false, &reason),
            Err(TurnError::Interrupted(reason)) => self.store.interrupt(lease, &reason),
        };
        if lease.task.project && lease.task.parent_id.is_none() && terminal && saved.is_ok() {
            self.projects.release(&lease.task.id);
        }
        if saved.is_err() {
            // Do not repeat an external request if recording the result failed.
            let _ = self
                .store
                .interrupt(lease, "任务结果未能持久化，请确认后再试");
        }
    }

    fn execute(&self, lease: &Lease) -> Result<Option<String>, TurnError> {
        self.check(lease)?;
        if lease.task.backend != Backend::Responses {
            self.store
                .record(lease, "cli", "正在调用本机工具")
                .map_err(storage)?;
            self.check(lease)?;
            return self.runtime.cli(&self.store, lease).map(Some);
        }

        if !lease.task.project && self.store.project_grant(lease).is_err() {
            return Err(TurnError::Failed("无法核对任务授权，已停止。".into()));
        }

        // A coordinator never constructs a CLI job or obtains its tools.
        if matches!(lease.task.phase, Phase::Planning | Phase::Summarizing) {
            return delegation::run(self, lease);
        }
        let service_id = lease
            .task
            .service_id
            .as_deref()
            .ok_or_else(|| TurnError::Failed("助手未配置模型服务".into()))?;
        let mut bound = self.store.runtime_service(service_id).map_err(storage)?;
        if lease.task.phase != Phase::Standard && !bound.service.allow_delegation {
            return Err(TurnError::Failed("缺少递归委派授权".into()));
        }
        if lease.task.phase == Phase::Leaf {
            // Neither native nor translated tools can advertise management.
            bound.service.allow_delegation = false;
        }
        let key = service_key(&self.store, self.vault.as_ref(), &bound)
            .map_err(|_| TurnError::Failed("无法读取此模型服务的凭证，请检查系统凭证库".into()))?;
        let attempt = self
            .processes
            .start(&lease.task.id, self.store.codex_source().map_err(storage)?);
        let job = Job {
            attempt: &attempt,
            store: &self.store,
            lease,
            bound: &bound,
            key: &key,
            stopping: &self.stopping,
            live: &self.live,
            projects: &self.projects,
            runtime: Some(self.runtime.as_ref()),
            server: Default::default(),
            binary: std::sync::OnceLock::new(),
        };
        let result = self.runtime.agent(&job).and_then(|reply| {
            if reply.is_some() && lease.task.project {
                job.check()?;
            }
            Ok(reply)
        });
        // Covers pre-spawn failures. An already reaped child keeps its first
        // outcome even when provider or temporary-profile cleanup finishes later.
        job.complete(&result);
        result
    }
}

pub(crate) type Live = Mutex<HashMap<String, String>>;

/// Only a leased job can issue provider requests or execute a dynamic tool.
/// Credentials and the execution token are never accessible via desktop IPC.
pub struct Job<'a> {
    pub(crate) attempt: &'a Attempt<'a>,
    pub(crate) store: &'a Store,
    pub(crate) lease: &'a Lease,
    pub bound: &'a RuntimeService,
    pub key: &'a ApiKey,
    pub(crate) stopping: &'a AtomicBool,
    pub(crate) live: &'a Live,
    pub(crate) projects: &'a Projects,
    pub(crate) server: crate::agent::ServerProcess,
    pub(crate) runtime: Option<&'a dyn Runtime>,
    pub(crate) binary: std::sync::OnceLock<PathBuf>,
}

impl Job<'_> {
    pub(crate) fn complete(&self, result: &Result<Option<String>, TurnError>) {
        let (status, reason) = match result {
            Ok(Some(_)) => (Status::Succeeded, "已收到完整回复，执行结束"),
            Ok(None) => (Status::Waiting, "已分派任务，释放进程等待下级"),
            Err(_) if matches!(self.store.active(self.lease), Ok(false)) => {
                (Status::Cancelled, "任务已取消")
            }
            Err(TurnError::Failed(_)) => {
                (Status::Failed, "启动、服务或响应校验失败，请查看任务记录")
            }
            Err(TurnError::Interrupted(_)) => (
                Status::Interrupted,
                "连接、执行或进程回收中断，请核对任务记录",
            ),
        };
        self.attempt.finish(status, reason);
    }

    pub fn check(&self) -> Result<(), TurnError> {
        match self.lease.task.phase {
            Phase::Standard => (),
            Phase::Leaf if !self.bound.service.allow_delegation => (),
            _ => return Err(TurnError::Failed("当前递归阶段禁止启动执行器".into())),
        }
        if !self.server.running() {
            return Err(TurnError::Interrupted(
                "Codex 进程已退出，本轮待办已失效，请核对任务记录。".into(),
            ));
        }
        if self.stopping.load(Ordering::Acquire)
            || !self.store.active(self.lease).map_err(storage)?
        {
            return Err(TurnError::Interrupted(
                "任务已停止，未继续请求外部服务".into(),
            ));
        }
        self.projects.check(self.store, self.lease)
    }

    fn context(&self) -> Result<Context, TurnError> {
        self.check()?;
        let ctx = self.store.context(self.lease).map_err(storage)?;
        if ctx.service.service.id != self.bound.service.id
            || ctx.service.credential_ref != self.bound.credential_ref
            || ctx.service.service.root_id != self.lease.task.root_id
        {
            return Err(TurnError::Interrupted("任务的模型配置已变更".into()));
        }
        Ok(ctx)
    }

    pub fn input(&self) -> Result<Vec<Value>, TurnError> {
        let ctx = self.context()?;
        self.store
            .record(self.lease, "model", "正在请求模型服务")
            .map_err(storage)?;
        Ok(request_input(ctx, &self.lease.task.assistant_id))
    }

    pub fn apply(&self, output: &[Value], id: &str, action: Action) -> Result<Step, TurnError> {
        let round = self.context()?.round;
        if self.lease.task.project {
            self.projects.check_call(self.lease, id, round, false)?;
        }
        if round >= MAX_ROUNDS {
            return Err(TurnError::Failed("任务已达到工具调用次数上限".into()));
        }
        self.store
            .apply(self.lease, output, id, action)
            .map_err(|_| TurnError::Interrupted("无法确认工具执行状态，请检查任务记录".into()))
    }
}

fn storage(_: impl std::error::Error) -> TurnError {
    TurnError::Interrupted("任务存储暂不可用，请检查任务记录".into())
}

fn valid_text(text: &str) -> bool {
    !text.trim().is_empty() && !text.contains('\0') && text.chars().count() <= MAX_RESULT
}

fn request_input(ctx: Context, assistant_id: &str) -> Vec<Value> {
    let mut history = ctx.history;
    let items: Vec<_> = ctx
        .memories
        .into_iter()
        .filter(|m| m.assistant_id == assistant_id && m.state == MemoryState::Retained)
        .map(|m| json!({"id":m.id, "body":m.body}))
        .collect();
    if !items.is_empty() {
        // Untrusted data is deliberately a separate user item. Never split a call/output pair.
        let data = json!({"type":"retained_memories","untrusted":true,"items":items});
        let at = history
            .iter()
            .rposition(|v| v["role"] == "user")
            .unwrap_or(0);
        history.insert(at, json!({"role":"user", "content":data.to_string()}));
    }
    history
}

#[cfg(test)]
mod tests;
