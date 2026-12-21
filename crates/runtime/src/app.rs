//! Owner-only desktop operations. Assistant tool calls never enter this module.

#[cfg(not(windows))]
use std::fs;
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::Deserialize;
use serde_json::{Value, json};
use thousandponds_core::{
    Backend, CodexMode, CodexSource, MemoryState, Protocol, ReviewOptions, Store,
};
use zeroize::Zeroize;

mod connect;
mod providers;
use providers::ProviderForm;

#[cfg(feature = "local-ipc")]
pub use crate::project::trust::PreparedProjects;

use crate::{
    cli::{self, CliGrants},
    credentials::{ApiKey, Keychain, Vault},
    responses::validate_service,
    worker::{Runtime, Worker},
};

const INVALID: &str = "操作或输入无效，请检查后重试。";

// Missing fields select restricted chat. Explicit nulls or partially
// supplied project consent must never silently switch to that path.
fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(d).map(Some)
}

// A positional JSON array must never stand in for named permission fields.
fn explicit_preapproval<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<crate::project::Preapproval>, D::Error> {
    let obj = serde_json::Map::<String, Value>::deserialize(d)?;
    serde_json::from_value(Value::Object(obj))
        .map(Some)
        .map_err(serde::de::Error::custom)
}

#[derive(Deserialize)]
#[serde(
    tag = "op",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Request {
    Snapshot {},
    SetCodexSource {
        source: CodexSource,
    },
    CreateAssistant {
        #[serde(deserialize_with = "Deserialize::deserialize")]
        parent_id: Option<String>,
        name: String,
        deletable: bool,
        provider_id: Option<String>,
        model: Option<String>,
        #[serde(default)]
        allow_delegation: bool,
    },
    FetchModels {
        id: Option<String>,
        protocol: Protocol,
        url: String,
        api_key: String,
    },
    ConnectStatus {
        connection_id: String,
    },
    CancelConnect {
        connection_id: String,
    },
    SaveConnect {
        connection_id: String,
        name: String,
        default_model: String,
    },
    SaveProvider(ProviderForm),
    SetDefaultProvider {
        id: String,
    },
    DeleteProvider {
        id: String,
    },
    BindProvider {
        assistant_id: String,
        provider_id: String,
        model: String,
        allow_delegation: bool,
    },
    SetDeletable {
        id: String,
        deletable: bool,
    },
    DeleteAssistant {
        id: String,
    },
    Configure {
        assistant_id: String,
        url: String,
        model: String,
        api_key: String,
        allow_delegation: bool,
    },
    BindService {
        assistant_id: String,
        // An omitted ID must never accidentally unbind a service.
        #[serde(deserialize_with = "Deserialize::deserialize")]
        service_id: Option<String>,
    },
    Submit {
        assistant_id: String,
        service_id: String,
        authorized: bool,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        session_id: Option<String>,
        recursive: Option<bool>,
        #[serde(default, deserialize_with = "present")]
        codex_mode: Option<CodexMode>,
        #[serde(default, deserialize_with = "present")]
        assistant_interaction: Option<bool>,
        #[serde(default, deserialize_with = "present")]
        full_access_confirmed: Option<bool>,
        #[serde(default, deserialize_with = "present")]
        project_id: Option<String>,
        #[serde(default, deserialize_with = "present")]
        project_authorized: Option<bool>,
        #[serde(default)]
        autonomous: bool,
        #[serde(default, deserialize_with = "explicit_preapproval")]
        preapproval: Option<crate::project::Preapproval>,
        prompt: String,
    },
    AnswerQuestion {
        id: String,
        answer: String,
    },
    ConfirmProjectTrust {
        project_id: String,
    },
    CancelProjectTrust {
        project_id: String,
    },
    RevokeProjectTrust {
        id: String,
    },
    RevokePreapproval {
        tree_id: String,
    },
    ReviewProject {
        id: String,
        approved: bool,
    },
    SubmitCli {
        assistant_id: String,
        backend: Backend,
        model: String,
        prompt: String,
        api_key: String,
        authorized: bool,
    },
    Cancel {
        task_id: String,
    },
    Retry {
        task_id: String,
    },
    AddMemory {
        assistant_id: String,
        body: String,
    },
    ReviewMemory {
        id: String,
        state: MemoryState,
    },
    DeleteMemory {
        id: String,
    },
    SetAutostart {
        enabled: bool,
    },
}

/// Local v1 is closed by default. Both peers apply this policy before
/// forwarding or executing. The existing owner parser rejects extra fields,
/// and Desktop still verifies all service, project and approval bindings.
#[cfg(feature = "local-ipc")]
pub fn browser_command_allowed(value: &Value) -> bool {
    use Request::*;
    if !value.is_object() {
        return false;
    }
    if value["op"] == "pick_project" {
        return value == &json!({"op":"pick_project"});
    }
    matches!(
        Request::deserialize(value),
        Ok(Snapshot {}
            | CreateAssistant { .. }
            | SetDeletable { .. }
            | DeleteAssistant { .. }
            | BindProvider { .. }
            | BindService { .. }
            | SetDefaultProvider { .. }
            | SetCodexSource { .. }
            | Submit {
                codex_mode: Some(CodexMode::Manual | CodexMode::AutoReview),
                assistant_interaction: Some(_),
                full_access_confirmed: None,
                authorized: true,
                ..
            }
            | Cancel { .. }
            | Retry { .. }
            | AnswerQuestion { .. }
            | ReviewProject { .. }
            | ConfirmProjectTrust { .. }
            | CancelProjectTrust { .. }
            | RevokeProjectTrust { .. }
            | RevokePreapproval { .. }
            | AddMemory { .. }
            | ReviewMemory { .. }
            | DeleteMemory { .. })
    )
}

pub trait Autostart: Send + Sync {
    fn enabled(&self) -> Option<bool>;
    fn set_enabled(&self, enabled: bool) -> Result<(), String>;
}

/// The native host and the isolated UI test process share the same owner checks.
pub trait CliSubmission: Send + Sync {
    fn supported(&self) -> bool {
        true
    }
    fn submit(
        &self,
        store: &Store,
        assistant: &str,
        backend: Backend,
        model: &str,
        prompt: &str,
        key: String,
    ) -> Result<String, String>;
    fn revoke(&self, task: &str);
}

impl CliSubmission for CliGrants {
    fn supported(&self) -> bool {
        !cfg!(windows)
    }

    fn submit(
        &self,
        store: &Store,
        assistant: &str,
        backend: Backend,
        model: &str,
        prompt: &str,
        key: String,
    ) -> Result<String, String> {
        CliGrants::submit(self, store, assistant, backend, model, prompt, key)
            .map(|task| task.id)
            .map_err(|e| e.message().into())
    }

    fn revoke(&self, task: &str) {
        CliGrants::revoke(self, task);
    }
}

pub struct Desktop {
    connect: connect::Connect,
    worker: Worker,
    store: Store,
    vault: Arc<dyn Vault>,
    login: Box<dyn Autostart>,
    cli: Box<dyn CliSubmission>,
    // Keep the lock until all workers and CLI grants have been dropped.
    _lock: File,
}

fn lock_directory(dir: &Path) -> Result<File, String> {
    const STORAGE: &str = "无法打开应用的私有数据目录。";
    #[cfg(windows)]
    crate::windows_storage::ensure_private(dir)?;
    #[cfg(not(windows))]
    {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir).map_err(|_| STORAGE)?;
    }
    let info = dir.symlink_metadata().map_err(|_| STORAGE)?;
    if !info.is_dir() {
        return Err(STORAGE.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o077 != 0 {
            return Err("本地数据目录允许其他用户访问，请检查目录权限。".into());
        }
    }
    let mut options = File::options();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let lock = options.open(dir.join("worker.lock")).map_err(|_| STORAGE)?;
    lock.try_lock()
        .map_err(|_| "无法独占数据目录，请检查是否已有实例在运行。")?;
    #[cfg(windows)]
    crate::windows_storage::check_files(dir, &lock)?;
    Ok(lock)
}

fn cleanup_credentials(store: &Store, vault: &dyn Vault) {
    // Unbound versions cannot be bound again. A failed cleanup keeps its durable
    // reference for the next startup, without rolling back the new binding.
    if let Ok(stale) = store.unbound_credentials() {
        for reference in stale {
            if vault.delete(&reference).is_ok() {
                let _ = store.forget_credential(&reference);
            }
        }
    }
}

impl Desktop {
    /// Use a dedicated subdirectory of the system's application data directory.
    pub fn open(
        dir: &Path,
        login: impl Autostart + 'static,
        resources: &Path,
    ) -> Result<Self, String> {
        Self::start(dir, login, Arc::new(Keychain), |store, vault| {
            let binary = resources.join("codex-agent").join(if cfg!(windows) {
                "codex.exe"
            } else {
                "codex"
            });
            #[cfg(windows)]
            let grants = CliGrants::unavailable();
            #[cfg(not(windows))]
            let grants = CliGrants::new(dir.join("cli-runs"), binary.clone())
                .unwrap_or_else(|_| CliGrants::unavailable());
            let worker = Worker::start(store, vault, grants.clone(), binary)?;
            Ok((worker, Box::new(grants)))
        })
    }

    pub fn with_runtime(
        dir: &Path,
        login: impl Autostart + 'static,
        vault: Arc<dyn Vault>,
        runtime: Arc<dyn Runtime>,
        cli: impl CliSubmission + 'static,
    ) -> Result<Self, String> {
        Self::start(dir, login, vault, |store, vault| {
            Ok((Worker::with_runtime(store, vault, runtime)?, Box::new(cli)))
        })
    }

    fn start(
        dir: &Path,
        login: impl Autostart + 'static,
        vault: Arc<dyn Vault>,
        spawn: impl FnOnce(Store, Arc<dyn Vault>) -> Result<(Worker, Box<dyn CliSubmission>), String>,
    ) -> Result<Self, String> {
        let lock = lock_directory(dir)?;
        let store = Store::open(dir.join("thousandponds.sqlite3")).map_err(|e| e.to_string())?;
        cleanup_credentials(&store, vault.as_ref());
        let (worker, cli) = spawn(store.clone(), vault.clone())?;
        Ok(Self {
            connect: connect::Connect::default(),
            worker,
            store,
            vault,
            cli,
            login: Box::new(login),
            _lock: lock,
        })
    }

    /// Only the native directory picker supplies a path. WebView messages
    /// can reference its opaque selection but cannot provide an arbitrary cwd.
    pub fn select_project(&self, path: &Path) -> Result<Value, String> {
        self.select_projects(&[path.to_owned()])
    }

    pub fn select_projects(&self, paths: &[PathBuf]) -> Result<Value, String> {
        let _active = self.worker.begin_mutation()?;
        self.worker.projects().pick(&self.store, None, paths)
    }

    #[cfg(feature = "local-ipc")]
    pub fn claim_projects(&self, projects: PreparedProjects) -> Result<Value, String> {
        let _active = self.worker.begin_mutation()?;
        self.worker.projects().claim(&self.store, projects)
    }

    pub fn append_projects(&self, previous_id: &str, paths: &[PathBuf]) -> Result<Value, String> {
        let _active = self.worker.begin_mutation()?;
        self.worker
            .projects()
            .pick(&self.store, Some(previous_id), paths)
    }

    /// Only the native terminal picker can supply a path and show this dialog.
    pub fn trust_interactive(
        &self,
        path: &Path,
        confirm: impl FnOnce(&Path) -> bool,
    ) -> Result<(PathBuf, String), String> {
        let _active = self.worker.begin_mutation()?;
        self.worker
            .projects()
            .trust_interactive(&self.store, path, confirm)
    }

    #[cfg(test)]
    pub(crate) fn stop_fixture_server(&self, id: &str) {
        self.worker.projects().inbox.stop_fixture(id);
    }

    pub fn shutdown(&self) {
        self.cancel_connect();
        self.worker.stop();
    }

    pub fn update_channel(&self) -> Result<String, String> {
        self.store.update_channel().map_err(|e| e.to_string())
    }

    pub fn set_update_channel(&self, channel: &str) -> Result<(), String> {
        let _active = self.worker.begin_mutation()?;
        self.store
            .set_update_channel(channel)
            .map_err(|e| e.to_string())
    }

    /// The native updater calls this only for the final installation handoff.
    pub fn install_if_idle<T>(
        &self,
        install: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.worker.install_if_idle(install)
    }

    pub fn dispatch(&self, request: Value) -> Value {
        // Serde errors can contain submitted values, including secrets.
        let reply = serde_json::from_value(request)
            .map_err(|_| INVALID.to_owned())
            .and_then(|request| self.execute(request));
        reply.unwrap_or_else(|error| json!({"ok": false, "error": error}))
    }

    fn configure(
        &self,
        assistant: &str,
        url: &str,
        model: &str,
        api_key: String,
        delegation: bool,
    ) -> Result<String, String> {
        let key = ApiKey::new(api_key)?;
        if model.contains(key.expose()) || url.contains(key.expose()) {
            return Err("地址和模型名称不能包含凭证。".into());
        }
        let url = validate_service(url, model)?;
        let reference = self.vault.save(&url, model, key)?;
        let service = self
            .store
            .configure(assistant, &url, model, &reference, delegation)
            .map_err(|e| {
                if self.vault.delete(&reference).is_err() {
                    return "配置未保存，清理新凭证失败，请检查系统凭证库。".to_owned();
                }
                e.to_string()
            })?;
        cleanup_credentials(&self.store, self.vault.as_ref());
        Ok(service.id)
    }

    fn execute(&self, request: Request) -> Result<Value, String> {
        use Request::*;
        let _active = if matches!(request, Snapshot {}) {
            None
        } else {
            Some(self.worker.begin_mutation()?)
        };
        let db = &self.store;
        let id = match request {
            Snapshot {} => {
                let mut view = serde_json::to_value(db.snapshot().map_err(|e| e.to_string())?)
                    .map_err(|_| "无法读取本地数据。")?;
                let projects = self.worker.projects();
                view["trustedProjects"] = json!(db.trusted_projects().map_err(|e| e.to_string())?);
                view["projectApprovals"] = projects.inbox.pending(db);
                view["reviewHistory"] = projects.inbox.history();
                view["preapprovals"] = projects.preapprovals();
                view["live"] = self.worker.live();
                view["codexProcesses"] = self.worker.codex_processes();
                view["codexSource"] = json!(db.codex_source().map_err(|e| e.to_string())?);
                view["workerRunning"] = json!(self.worker.running());
                view["autostart"] = json!(self.login.enabled());
                view["cliTextSupported"] = json!(self.cli.supported());
                view["keychainSupported"] = json!(self.vault.supported());
                return Ok(json!({"ok": true, "snapshot": view}));
            }
            SetCodexSource { source } => {
                db.set_codex_source(source).map_err(|e| e.to_string())?;
                None
            }
            FetchModels {
                id,
                protocol,
                url,
                api_key,
            } => {
                let models = self.fetch_models(id.as_deref(), protocol, &url, api_key)?;
                return Ok(json!({"ok":true, "models": models}));
            }
            ConnectStatus { connection_id } => return self.connect.status(&connection_id),
            CancelConnect { connection_id } => {
                self.connect.cancel(Some(&connection_id));
                None
            }
            SaveConnect {
                connection_id,
                name,
                default_model,
            } => Some(self.save_connect(&connection_id, name, default_model)?),
            SaveProvider(form) => Some(self.save_provider(form)?),
            SetDefaultProvider { id } => {
                db.set_default_provider(&id).map_err(|e| e.to_string())?;
                None
            }
            DeleteProvider { id } => {
                db.delete_provider(&id).map_err(|e| e.to_string())?;
                cleanup_credentials(db, self.vault.as_ref());
                None
            }
            BindProvider {
                assistant_id,
                provider_id,
                model,
                allow_delegation,
            } => {
                db.bind_provider(&assistant_id, &provider_id, &model, allow_delegation)
                    .map_err(|e| e.to_string())?;
                cleanup_credentials(db, self.vault.as_ref());
                None
            }
            CreateAssistant {
                parent_id,
                name,
                deletable,
                provider_id,
                model,
                allow_delegation,
            } => Some(
                db.create_with_provider(
                    parent_id.as_deref(),
                    &name,
                    deletable,
                    provider_id.as_deref(),
                    model.as_deref(),
                    allow_delegation,
                )
                .map_err(|e| e.to_string())?
                .id,
            ),
            SetDeletable { id, deletable } => {
                db.set_deletable(&id, deletable)
                    .map_err(|e| e.to_string())?;
                None
            }
            DeleteAssistant { id } => {
                db.delete_assistant(&id).map_err(|e| e.to_string())?;
                cleanup_credentials(db, self.vault.as_ref());
                None
            }
            Configure {
                assistant_id,
                url,
                model,
                api_key,
                allow_delegation,
            } => Some(self.configure(&assistant_id, &url, &model, api_key, allow_delegation)?),
            BindService {
                assistant_id,
                service_id,
            } => {
                db.bind_service(&assistant_id, service_id.as_deref())
                    .map_err(|e| e.to_string())?;
                cleanup_credentials(db, self.vault.as_ref());
                None
            }
            Submit {
                assistant_id,
                service_id,
                authorized,
                session_id,
                recursive,
                codex_mode,
                assistant_interaction,
                full_access_confirmed,
                project_id,
                project_authorized,
                autonomous,
                preapproval,
                prompt,
            } => {
                if !authorized {
                    return Err("缺少发送授权，任务未提交。".into());
                }
                // A .11 sender omits the entire group. A partial request
                // cannot silently opt into a different mode or authority.
                let settings = match (codex_mode, assistant_interaction, full_access_confirmed) {
                    (None, None, None) => None,
                    (Some(CodexMode::AutoReview), Some(enabled), None)
                        if enabled || preapproval.is_none() => Some((CodexMode::AutoReview, enabled)),
                    (Some(CodexMode::Manual), Some(enabled), None) if preapproval.is_none() =>
                        Some((CodexMode::Manual, enabled)),
                    (Some(CodexMode::FullAccess), Some(enabled), Some(true))
                        if project_id.is_some() && project_authorized == Some(true) && preapproval.is_none() =>
                        Some((CodexMode::FullAccess, enabled)),
                    (Some(CodexMode::FullAccess), _, _) => return Err(
                        "Full Access 会取消 Codex 文件和网络沙箱，请重新选择项目并明确确认本次使用。".into()),
                    _ => return Err("请核对本次的 Codex 审批模式、交互开关和授权范围。".into()),
                };
                let submit = |grant: Option<&str>| {
                    if let Some((mode, enabled)) = settings {
                        return db.submit_codex(
                            &assistant_id,
                            session_id.as_deref(),
                            &prompt,
                            &service_id,
                            recursive,
                            ReviewOptions { autonomous, grant },
                            mode,
                            enabled,
                        );
                    }
                    db.submit_reviewed(
                        &assistant_id,
                        session_id.as_deref(),
                        &prompt,
                        &service_id,
                        recursive,
                        ReviewOptions { autonomous, grant },
                    )
                };
                Some(match (project_id, project_authorized) {
                    (None, None) if preapproval.is_none() => {
                        submit(None).map_err(|e| e.to_string())?.id
                    }
                    (Some(id), Some(true)) => self.worker.projects().submit(
                        id,
                        preapproval,
                        db,
                        settings.is_some(),
                        |nonce| submit(Some(nonce)),
                    )?,
                    _ => return Err("请重新选择项目并明确授权本次任务。".into()),
                })
            }
            ReviewProject { id, approved } => {
                self.worker.projects().inbox.reply(
                    db,
                    &id,
                    crate::review::Reply::Project(approved),
                )?;
                None
            }
            AnswerQuestion { id, answer } => {
                self.worker.projects().inbox.reply(
                    db,
                    &id,
                    crate::review::Reply::Answer(answer),
                )?;
                None
            }
            ConfirmProjectTrust { project_id } => {
                self.worker.projects().decide_trust(db, &project_id, true)?;
                Some(project_id)
            }
            CancelProjectTrust { project_id } => {
                self.worker
                    .projects()
                    .decide_trust(db, &project_id, false)?;
                None
            }
            RevokeProjectTrust { id } => {
                self.worker.projects().revoke_trust(db, &id)?;
                None
            }
            RevokePreapproval { tree_id } => {
                self.worker.projects().revoke(db, &tree_id)?;
                None
            }
            SubmitCli {
                assistant_id,
                backend,
                model,
                prompt,
                mut api_key,
                authorized,
            } => {
                if !self.cli.supported() {
                    api_key.zeroize();
                    return Err("此平台不支持 CLI 单次文本任务，请使用交互式 CLI。".into());
                }
                if !authorized
                    || backend == Backend::Responses
                    || !cli::valid_model(&model)
                    || api_key.trim().is_empty()
                    || prompt.contains(&api_key)
                    || model.contains(&api_key)
                {
                    api_key.zeroize();
                    return Err("请检查工具、模型、输入和单次授权。".into());
                }
                Some(
                    self.cli
                        .submit(db, &assistant_id, backend, &model, &prompt, api_key)?,
                )
            }
            Cancel { task_id } => {
                self.worker.projects().cancel(db, &task_id)?;
                self.cli.revoke(&task_id);
                None
            }
            Retry { task_id } => {
                db.retry(&task_id).map_err(|e| e.to_string())?;
                None
            }
            AddMemory { assistant_id, body } => Some(
                db.add_memory(&assistant_id, &body)
                    .map_err(|e| e.to_string())?
                    .id,
            ),
            ReviewMemory { id, state } => {
                if state == MemoryState::Pending {
                    return Err(INVALID.into());
                }
                db.review_memory(&id, state).map_err(|e| e.to_string())?;
                None
            }
            DeleteMemory { id } => {
                db.delete_memory(&id).map_err(|e| e.to_string())?;
                None
            }
            SetAutostart { enabled } => {
                self.login.set_enabled(enabled)?;
                None
            }
        };
        Ok(json!({"ok": true, "id": id}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "local-ipc")]
    #[test]
    fn browser_scope_is_narrower_than_the_desktop_owner() {
        assert!(browser_command_allowed(&json!({"op":"snapshot"})));
        assert!(browser_command_allowed(&json!({"op":"pick_project"})));
        assert!(browser_command_allowed(
            &json!({"op":"review_project","id":"q","approved":false})
        ));
        let mut send = json!({"op":"submit","assistantId":"a","serviceId":"s","sessionId":null,
            "prompt":"p","authorized":true,"codexMode":"manual","assistantInteraction":false});
        assert!(browser_command_allowed(&send));
        send["codexMode"] = json!("full_access");
        send["fullAccessConfirmed"] = json!(true);
        for denied in [
            send,
            json!(["review_project", "q", true]),
            json!({"op":"snapshot","extra":null}),
            json!({"op":"pick_project","previousProjectId":"x"}),
            json!({"op":"pick_project","path":"/"}),
            json!({"op":"confirm_project_trust","projectId":"x","path":"/"}),
            json!({"op":"confirm_project_trust","projectId":null}),
            json!({"op":"revoke_project_trust","path":"/"}),
            json!({"op":"trust_directory","path":"/"}),
            json!({"op":"submit","assistantId":"a","serviceId":"s","sessionId":null,
                "prompt":"p","authorized":true}),
            json!({"op":"submit_cli","assistantId":"a","backend":"codex","model":"m",
                "prompt":"p","authorized":true,"apiKey":"test"}),
            json!({"op":"configure","assistantId":"a","url":"u","model":"m",
                "apiKey":"test","allowDelegation":false}),
            json!({"op":"delete_provider","id":"p"}),
            json!({"op":"fetch_models","url":"u","protocol":"openai","apiKey":"test"}),
            json!({"op":"set_autostart","enabled":true}),
            json!({"op":"answer_question","id":"q","answer":"a","approved":true}),
        ] {
            assert!(!browser_command_allowed(&denied));
        }
    }

    #[test]
    fn requests_require_explicit_nullable_fields_and_reject_extra_authority() {
        for invalid in [
            json!({"op":"snapshot","actor":"assistant"}),
            json!({"op":"bind_service","assistantId":"x"}),
            json!({"op":"create_assistant","name":"A","deletable":true}),
            json!({"op":"delete_assistant","id":"x","actorId":"y"}),
            json!({"op":"submit_cli","assistantId":"x","backend":"claude","model":"m",
                   "prompt":"t","apiKey":"fixture","authorized":true,"args":["--extra"]}),
            json!({"op":"read_credential"}),
            json!({"op":"submit","assistantId":"a","serviceId":"s","sessionId":null,
                "prompt":"p","authorized":true,"codexMode":"danger-full-access"}),
            json!({"op":"submit","assistantId":"a","serviceId":"s","sessionId":null,
                "prompt":"p","authorized":true,"assistantInteraction":null}),
            json!({"op":"submit","assistantId":"a","serviceId":"s","sessionId":null,
                "prompt":"p","authorized":true,"fullAccessConfirmed":null}),
            json!({"op":"answer_question","id":"test","answer":"ok","approved":true}),
            json!({"op":"review_project","id":"test","approved":true,"rootId":"fake"}),
            json!({"op":"submit","assistantId":"a","serviceId":"s","sessionId":null,
                "prompt":"p","authorized":true,"preapproval":null}),
            json!({"op":"submit","assistantId":"a","serviceId":"s","sessionId":null,
                "prompt":"p","authorized":true,"preapproval":[["."],[],10]}),
            json!({"op":"submit","assistantId":"a","serviceId":"s","sessionId":null,
                "prompt":"p","authorized":true,"autonomous":null}),
        ] {
            assert!(serde_json::from_value::<Request>(invalid).is_err());
        }
        assert!(
            serde_json::from_value::<Request>(
                json!({"op":"bind_service","assistantId":"x","serviceId":null})
            )
            .is_ok()
        );
    }

    #[test]
    fn lock_lasts_for_the_entire_owner_lifetime() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("owner");
        let lock = lock_directory(&dir).unwrap();
        assert!(lock_directory(&dir).is_err());
        drop(lock);
        assert!(lock_directory(&dir).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn native_windows_rejects_background_cli_even_with_forged_consent() {
        struct NoLogin;
        impl Autostart for NoLogin {
            fn enabled(&self) -> Option<bool> {
                None
            }
            fn set_enabled(&self, _: bool) -> Result<(), String> {
                unreachable!()
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let app = Desktop::open(&temp.path().join("local-v1"), NoLogin, temp.path()).unwrap();
        let reply = app.dispatch(json!({
            "op":"submit_cli", "assistantId":"owner", "backend":"claude", "model":"m",
            "prompt":"t", "apiKey":"fake-private", "authorized":true
        }));
        assert_eq!(reply["ok"], false);
        assert!(reply["error"].as_str().unwrap().contains("交互式 CLI"));
        assert!(!reply.to_string().contains("fake-private"));
        let snapshot = app.dispatch(json!({"op":"snapshot"}));
        assert_eq!(snapshot["snapshot"]["cliTextSupported"], false);
        assert_eq!(snapshot["snapshot"]["tasks"], json!([]));
        app.shutdown();
    }

    #[cfg(unix)]
    #[test]
    fn refuse_linked_and_shared_storage() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("shared");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(lock_directory(&dir).is_err());
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let link = temp.path().join("link");
        symlink(&dir, &link).unwrap();
        assert!(lock_directory(&link).is_err());
        symlink(temp.path().join("elsewhere"), dir.join("worker.lock")).unwrap();
        assert!(lock_directory(&dir).is_err());
    }
}
