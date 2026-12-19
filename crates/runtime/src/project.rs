//! A folder picker yields a one-use selection. The durable database binds an
//! unrelated nonce to the resulting task tree. Neither is a filesystem path.
mod files;
mod policy;
pub(crate) use policy::Preapproval;
use policy::{Operation, Policy};
mod sandbox;
#[cfg(test)]
mod tests;

use crate::{responses::TurnError, worker::Job};
use files::Root;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use thousandponds_core::{CodexMode, Lease, MAX_ROUNDS, Store, Task};
use uuid::Uuid;

const EXPIRED: &str = "项目授权已失效或任务身份已变更，请重新选择项目并授权。";
const INVALID: &str = "项目工具请求无效或超出本次授权，已停止。";
type Result<T> = std::result::Result<T, TurnError>;

// Preserve picker order, including when appending folders from other parents.
// Each root retains handles for its ancestor chain, so bound the handle cost.
const MAX_ROOTS: usize = 16;

#[derive(Clone, Default)]
struct Roots(Vec<Arc<Root>>);

impl Roots {
    fn extend(&mut self, paths: &[PathBuf]) -> std::result::Result<(), String> {
        if paths.is_empty() || paths.len() > MAX_ROOTS - self.0.len() {
            return Err(format!("一个项目请选择 1 到 {MAX_ROOTS} 个目录。"));
        }
        for path in paths {
            let root = Root::open(path)?;
            if self.0.iter().any(|prior| prior.overlaps(&root)) {
                return Err("项目目录不能重复或相互包含，请重新选择。".into());
            }
            self.0.push(Arc::new(root));
        }
        self.check()
    }

    fn check(&self) -> std::result::Result<(), String> {
        self.0.iter().try_for_each(|root| root.check())
    }

    fn paths(&self) -> Vec<PathBuf> {
        self.0.iter().map(|root| root.path().to_owned()).collect()
    }

    fn target<'a>(&self, name: &'a str) -> Result<(&Root, &'a str)> {
        if let [root] = self.0.as_slice() {
            return Ok((root, name));
        }
        // A multi-root operation must be unambiguous. In particular, never
        // default a missing or out-of-range prefix to the first directory.
        let (number, relative) = numbered(name).ok_or_else(|| TurnError::Failed(INVALID.into()))?;
        let root = self
            .0
            .get(number - 1)
            .ok_or_else(|| TurnError::Failed(INVALID.into()))?;
        Ok((root, relative))
    }

    fn listing(&self) -> String {
        self.0
            .iter()
            .enumerate()
            .map(|(index, root)| {
                let number = index + 1;
                format!("@{number}/.  {}", root.label().unwrap_or_default())
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub(crate) fn numbered(name: &str) -> Option<(usize, &str)> {
    let (number, value) = name.strip_prefix('@')?.split_once('/')?;
    let index: usize = number.parse().ok()?;
    ((1..=MAX_ROOTS).contains(&index) && index.to_string() == number && !value.is_empty())
        .then_some((index, value))
}

struct Grant {
    tree: String,
    roots: Roots,
    // Frozen at submission. Expiry/revocation of a narrower preapproval
    // must never turn it into blanket project write permission.
    direct_writes: bool,
    policy: Option<Policy>,
    // Keep project action IDs across interruptions and delegation/resume, but
    // never put file contents, request arguments or snapshots in SQLite.
    calls: HashMap<String, HashSet<String>>,
}

#[derive(Default)]
struct Registry {
    selected: Option<(String, Roots)>,
    grants: HashMap<String, Grant>,
}

#[derive(Default)]
pub(crate) struct Projects {
    registry: Mutex<Registry>,
    pub(crate) inbox: crate::review::Inbox,
    // Includes cancellation so a pending commit cannot start after Cancel returns.
    edits: Mutex<()>,
}

impl Projects {
    pub fn select(&self, path: &Path) -> std::result::Result<Value, String> {
        self.select_many(&[path.to_owned()])
    }

    pub fn select_many(&self, paths: &[PathBuf]) -> std::result::Result<Value, String> {
        self.pick(None, paths)
    }

    pub fn append(&self, previous: &str, paths: &[PathBuf]) -> std::result::Result<Value, String> {
        self.pick(Some(previous), paths)
    }

    fn pick(
        &self,
        previous: Option<&str>,
        paths: &[PathBuf],
    ) -> std::result::Result<Value, String> {
        let mut registry = self.registry.lock().map_err(|_| EXPIRED)?;
        let mut roots = match previous {
            None => Roots::default(),
            Some(key) => registry
                .selected
                .as_ref()
                .filter(|(id, _)| key == id)
                .ok_or(EXPIRED)?
                .1
                .clone(),
        };
        roots.extend(paths)?;
        // Mint a new selection even when appending. A previously displayed
        // consent must not authorize a larger set of roots.
        let id = Uuid::new_v4().to_string();
        let view = json!({"id": id, "path":roots.0[0].path(), "paths":roots.paths()});
        registry.selected = Some((id, roots));
        Ok(view)
    }

    pub fn submit(
        &self,
        id: String,
        policy: Option<Preapproval>,
        store: &Store,
        multi_root_confirmed: bool,
        submit: impl FnOnce(&str) -> thousandponds_core::Result<Task>,
    ) -> std::result::Result<String, String> {
        // Hold the registry lock across the database commit. A fast worker
        // must not see the marker before its in-memory capability is ready.
        let mut registry = self.registry.lock().map_err(|_| EXPIRED)?;
        let (_, roots) = registry
            .selected
            .as_ref()
            .filter(|(key, _)| key == &id)
            .ok_or(EXPIRED)?;
        // A legacy sender only knows about the first displayed directory.
        if !multi_root_confirmed && roots.0.len() > 1 {
            return Err("请核对全部项目目录和本次 Codex 授权。".into());
        }
        roots.check()?;
        let policy = match (policy, roots.0.as_slice()) {
            (None, _) => None,
            (Some(policy), [root]) => Some(policy.bind(root)?),
            (Some(_), _) => return Err("限时预授权仅支持单目录项目。".into()),
        };
        let roots = roots.clone();
        let nonce = Uuid::new_v4().to_string();
        let task = submit(&nonce).map_err(|e| e.to_string())?;
        registry.selected = None;
        registry.grants.insert(
            nonce,
            Grant {
                tree: task.id.clone(),
                roots,
                direct_writes: policy.is_none()
                    && matches!(
                        task.codex_mode,
                        CodexMode::AutoReview | CodexMode::FullAccess
                    ),
                // The submission is committed. Fail closed to individual review
                // if we cannot audit this optional additional authorization.
                policy: policy.filter(|p| store.record_preapproval(&task.id, &p.summary()).is_ok()),
                calls: HashMap::new(),
            },
        );
        Ok(task.id)
    }

    pub fn release(&self, task: &str) {
        if let Ok(mut registry) = self.registry.lock() {
            registry.grants.retain(|_, grant| grant.tree != task);
        }
    }

    pub fn cancel(&self, store: &Store, task: &str) -> std::result::Result<(), String> {
        let _lock = self.edits.lock().map_err(|_| EXPIRED)?;
        store.cancel(task).map_err(|e| e.to_string())?;
        self.release(task);
        self.inbox.prune(store);
        Ok(())
    }

    fn roots(&self, store: &Store, lease: &Lease) -> Result<Roots> {
        let invalid = || TurnError::Failed(EXPIRED.into());
        let nonce = store
            .project_grant(lease)
            .ok()
            .flatten()
            .ok_or_else(invalid)?;
        let roots = self
            .registry
            .lock()
            .map_err(|_| invalid())?
            .grants
            .get(&nonce)
            .filter(|grant| grant.tree == lease.tree_id())
            .ok_or_else(invalid)?
            .roots
            .clone();
        roots.check().map_err(TurnError::Failed)?;
        Ok(roots)
    }

    pub fn paths(&self, store: &Store, lease: &Lease) -> Result<Vec<PathBuf>> {
        Ok(self.roots(store, lease)?.paths())
    }

    pub fn check_call(&self, lease: &Lease, id: &str, round: usize, reserve: bool) -> Result<()> {
        let invalid = || TurnError::Failed(EXPIRED.into());
        let mut registry = self.registry.lock().map_err(|_| invalid())?;
        let grant = registry
            .grants
            .values_mut()
            .find(|grant| grant.tree == lease.tree_id())
            .ok_or_else(invalid)?;
        let calls = grant.calls.entry(lease.task.id.clone()).or_default();
        if calls.len() + round >= MAX_ROUNDS {
            return Err(TurnError::Failed("任务已达到工具调用次数上限".into()));
        }
        if calls.contains(id) {
            return Err(TurnError::Failed("此项目操作已请求过，未重复执行。".into()));
        }
        if reserve {
            calls.insert(id.to_owned());
        }
        Ok(())
    }

    pub fn check(&self, store: &Store, lease: &Lease) -> Result<()> {
        if lease.task.project {
            self.roots(store, lease)?;
        }
        Ok(())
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
    pub fn project_call(&self, id: &str, name: &str, args: &Value) -> Result<String> {
        self.check()?;
        let projects = self.projects;
        let roots = projects.roots(self.store, self.lease)?;
        let context = self
            .store
            .context(self.lease)
            .map_err(|_| TurnError::Failed(EXPIRED.into()))?;
        if id.is_empty()
            || id.len() > 256
            || context.history.iter().any(|item| item["call_id"] == id)
        {
            return Err(TurnError::Failed(INVALID.into()));
        }
        projects.check_call(self.lease, id, context.round, true)?;
        let invalid = || TurnError::Failed(INVALID.into());
        let fields = args.as_object().ok_or_else(invalid)?;
        let field = |key: &str| fields.get(key).and_then(Value::as_str).ok_or_else(invalid);
        if name == "project_run" && fields.len() == 1 {
            let requested = field("command")?;
            let (root, command) = roots.target(requested)?;
            let prefix = &requested[..requested.len() - command.len()];
            return sandbox::run(self, root, id, command, prefix);
        }
        if name == "project_request" && fields.len() == 2 {
            let kind = field("kind")?;
            let reason = field("reason")?;
            if !matches!(kind, "network" | "install" | "publish")
                || reason.trim().is_empty()
                || reason.chars().count() > 1000
                || reason.chars().any(char::is_control)
            {
                return Err(invalid());
            }
            self.protect(reason)?;
            return self.block_external(id, kind, reason);
        }
        let requested = field("path")?;
        if requested.len() > 512 || requested.chars().any(char::is_control) {
            return Err(invalid());
        }
        self.protect(requested)?;
        if name == "project_list" && fields.len() == 1 && requested == "." && roots.0.len() > 1 {
            let listing = roots.listing();
            self.protect(&listing)?;
            self.record_project(&format!("列出项目目录 · {} 个", roots.0.len()))?;
            return Ok(listing);
        }
        let (root, path) = roots.target(requested)?;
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
                self.record_project(&format!("读取 {requested} · {} 字节", data.len()))?;
                Ok(data)
            }
            ("project_write", 2) => {
                let content = field("content")?;
                files::text_ok(content).map_err(TurnError::Failed)?;
                self.protect(content)?;
                let before = {
                    let _lock = guard()?;
                    self.check()?;
                    let before = root.previous(path).map_err(TurnError::Failed)?;
                    if let Some(old) = before.text() {
                        self.protect(old)?;
                        // Retries can carry a new provider call ID. Avoid a
                        // second approval and replacement for identical bytes.
                        if old == content {
                            let summary = format!("{requested} · 内容相同，未重复写入");
                            self.record_project(&summary)?;
                            return Ok(summary);
                        }
                    }
                    before
                };
                let action = format!("写入 {requested}");
                let summary = format!(
                    "{action} · {} → {} 字节",
                    before.text().map_or(0, str::len),
                    content.len()
                );
                let permit = self.confirm_operation(id, Operation::Write(path), json!({
                    "taskId":self.lease.task.id, "path":root.path(),
                    "action":action, "detail":summary, "before":before.text(), "after":content,
                    "risk":"直接新建或替换项目源文件。取消任务或撤销预授权不会回滚已写入的文件。"
                }))?;
                let _lock = guard()?;
                permit.check(self)?;
                root.write_checked(
                    path,
                    content,
                    &before,
                    || self.check().is_ok(),
                    || permit.valid(self),
                )
                .map_err(TurnError::Failed)?;
                self.record_project(&summary)?;
                Ok(summary)
            }
            _ => Err(invalid()),
        }
    }
}
