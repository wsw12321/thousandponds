//! A folder picker yields a one-use selection. The durable database binds an
//! unrelated nonce to the resulting task tree. Neither is a filesystem path.
mod files;
mod sandbox;

use crate::{responses::TurnError, worker::Job};
use files::Root;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use thousandponds_core::{Lease, Store, Task};
use uuid::Uuid;

const EXPIRED: &str = "项目授权已失效或任务身份已变更，请重新选择项目并授权。";
const INVALID: &str = "项目工具请求无效或超出本次授权，已停止。";
type Result<T> = std::result::Result<T, TurnError>;

struct Pending {
    view: Value,
    lease: Lease,
    reply: mpsc::Sender<bool>,
}

#[derive(Default)]
struct Registry {
    selected: Option<(String, Arc<Root>)>,
    grants: HashMap<String, (String, Arc<Root>)>,
}

#[derive(Default)]
pub(crate) struct Projects {
    registry: Mutex<Registry>,
    pending: Mutex<HashMap<String, Pending>>,
    // Includes cancellation so a pending commit cannot start after Cancel returns.
    edits: Mutex<()>,
}

impl Projects {
    pub fn select(&self, path: &Path) -> std::result::Result<Value, String> {
        let root = Arc::new(Root::open(path)?);
        let id = Uuid::new_v4().to_string();
        let view = json!({"id": id, "path":root.path()});
        self.registry.lock().map_err(|_| EXPIRED)?.selected = Some((id, root));
        Ok(view)
    }

    pub fn submit(
        &self,
        id: String,
        submit: impl FnOnce(&str) -> thousandponds_core::Result<Task>,
    ) -> std::result::Result<String, String> {
        // Hold the registry lock across the database commit. A fast worker
        // must not see the marker before its in-memory capability is ready.
        let mut registry = self.registry.lock().map_err(|_| EXPIRED)?;
        let (_, root) = registry
            .selected
            .as_ref()
            .filter(|(key, _)| key == &id)
            .ok_or(EXPIRED)?;
        root.check()?;
        let root = root.clone();
        let nonce = Uuid::new_v4().to_string();
        let task = submit(&nonce).map_err(|e| e.to_string())?;
        registry.selected = None;
        registry.grants.insert(nonce, (task.id.clone(), root));
        Ok(task.id)
    }

    pub fn release(&self, task: &str) {
        if let Ok(mut registry) = self.registry.lock() {
            registry.grants.retain(|_, (owner, _)| owner != task);
        }
    }

    pub fn cancel(&self, store: &Store, task: &str) -> std::result::Result<(), String> {
        let _lock = self.edits.lock().map_err(|_| EXPIRED)?;
        store.cancel(task).map_err(|e| e.to_string())?;
        self.release(task);
        if let Ok(mut pending) = self.pending.lock() {
            pending.retain(|_, request| matches!(store.active(&request.lease), Ok(true)));
        }
        Ok(())
    }

    fn root(&self, store: &Store, lease: &Lease) -> Result<Arc<Root>> {
        let invalid = || TurnError::Failed(EXPIRED.into());
        let nonce = store
            .project_grant(lease)
            .ok()
            .flatten()
            .ok_or_else(invalid)?;
        let root = self
            .registry
            .lock()
            .map_err(|_| invalid())?
            .grants
            .get(&nonce)
            .filter(|(task, _)| task == lease.tree_id())
            .ok_or_else(invalid)?
            .1
            .clone();
        root.check().map_err(TurnError::Failed)?;
        Ok(root)
    }

    pub fn check(&self, store: &Store, lease: &Lease) -> Result<()> {
        if lease.task.project {
            self.root(store, lease)?;
        }
        Ok(())
    }

    pub fn approvals(&self) -> Value {
        self.pending
            .lock()
            .map(|pending| {
                let mut items = pending.values().map(|p| &p.view).collect::<Vec<_>>();
                items.sort_by_key(|item| item["id"].as_str());
                json!(items)
            })
            .unwrap_or_else(|_| json!([]))
    }

    pub fn review(
        &self,
        store: &Store,
        id: &str,
        approved: bool,
    ) -> std::result::Result<(), String> {
        let request = self
            .pending
            .lock()
            .map_err(|_| EXPIRED)?
            .remove(id)
            .ok_or(EXPIRED)?;
        self.root(store, &request.lease).map_err(|_| EXPIRED)?;
        request.reply.send(approved).map_err(|_| EXPIRED.into())
    }

    fn confirm(
        &self,
        job: &Job<'_>,
        root: &Root,
        action: &str,
        detail: &str,
        edit: Option<(Option<&str>, &str)>,
    ) -> Result<()> {
        job.check()?;
        let id = Uuid::new_v4().to_string();
        let (reply, rx) = mpsc::channel();
        let mut view = json!({
            "id":id,"taskId":job.lease.task.id,"path":root.path(),"action":action,"detail":detail
        });
        if let Some((before, after)) = edit {
            view["before"] = json!(before);
            view["after"] = json!(after);
        }
        self.pending
            .lock()
            .map_err(|_| TurnError::Failed(EXPIRED.into()))?
            .insert(
                id.clone(),
                Pending {
                    view,
                    lease: job.lease.clone(),
                    reply,
                },
            );
        let start = Instant::now();
        let result = loop {
            if let Err(e) = job.check() {
                break Err(e);
            }
            match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(true) => break job.check(),
                Ok(false) => {
                    break Err(TurnError::Failed(
                        "用户拒绝了此次项目操作，任务已停止。".into(),
                    ));
                }
                Err(mpsc::RecvTimeoutError::Timeout)
                    if start.elapsed() < Duration::from_secs(600) =>
                {
                    continue;
                }
                _ => break Err(TurnError::Failed("项目操作审批已失效，未执行。".into())),
            }
        };
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&id);
        }
        result
    }
}

impl Job<'_> {
    fn record_project(&self, detail: &str) -> Result<()> {
        self.store
            .record_project(self.lease, detail)
            .map_err(|_| TurnError::Interrupted("无法确认项目操作记录，请检查项目后再试。".into()))
    }

    fn protect(&self, text: &str) -> Result<()> {
        if text.contains(self.key.expose()) || text.contains('\0') {
            return Err(TurnError::Failed(
                "项目内容可能含有凭据或二进制数据，已停止。".into(),
            ));
        }
        Ok(())
    }

    /// Invoked by an authenticated app-server call or by the offline fixture.
    /// No owner IPC request can reach this entry point directly.
    pub fn project_call(&self, name: &str, args: &Value) -> Result<String> {
        self.check()?;
        let projects = self.projects;
        let root = projects.root(self.store, self.lease)?;
        let invalid = || TurnError::Failed(INVALID.into());
        let fields = args.as_object().ok_or_else(invalid)?;
        let field = |key: &str| fields.get(key).and_then(Value::as_str).ok_or_else(invalid);
        if name == "project_run" && fields.len() == 1 {
            return sandbox::run(self, &root, field("command")?);
        }
        let path = field("path")?;
        if path.len() > 512 || path.chars().any(char::is_control) {
            return Err(invalid());
        }
        self.protect(path)?;
        let guard = || projects.edits.lock().map_err(|_| invalid());
        match (name, fields.len()) {
            ("project_list" | "project_read", 1) => {
                let _lock = guard()?;
                self.check()?;
                let data = if name == "project_list" {
                    root.list(path)
                } else {
                    root.read(path)
                }
                .map_err(TurnError::Failed)?;
                self.protect(&data)?;
                self.record_project(&format!("读取 {path} · {} 字节", data.len()))?;
                Ok(data)
            }
            ("project_write", 2) => {
                let content = field("content")?;
                if content.len() > 65536 {
                    return Err(invalid());
                }
                self.protect(content)?;
                let before = {
                    let _lock = guard()?;
                    root.previous(path).map_err(TurnError::Failed)?
                };
                if let Some(old) = &before {
                    self.protect(old)?;
                }
                let action = format!("写入 {path}");
                let summary = format!(
                    "{action} · {} → {} 字节",
                    before.as_ref().map_or(0, String::len),
                    content.len()
                );
                projects.confirm(
                    self,
                    &root,
                    &action,
                    &summary,
                    Some((before.as_deref(), content)),
                )?;
                let _lock = guard()?;
                self.check()?;
                root.write(path, content, before.as_deref())
                    .map_err(TurnError::Failed)?;
                self.record_project(&summary)?;
                Ok(summary)
            }
            _ => Err(invalid()),
        }
    }
}
