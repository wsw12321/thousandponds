//! An owner can let a supervisor approve exact offline actions within an
//! already selected project. Never deserialize a runtime grant from the model.
use super::{EXPIRED, Grant, Job, Projects, Result, Root, Store, TurnError, files, sandbox};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub(super) const REVOKED: &str = "项目预授权已撤销或到期，操作已停止。";
const INVALID: &str = "预授权需指定有效的项目相对路径或离线命令，期限为 1 到 60 分钟。";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Preapproval {
    write_paths: Vec<String>,
    commands: Vec<String>,
    minutes: u32,
}

pub(super) struct Policy {
    consent: Preapproval,
    directories: HashSet<String>,
    deadline: Instant,
    expires_at: SystemTime,
}

#[derive(Clone, Copy)]
pub(super) enum Operation<'a> {
    Write(&'a str),
    Command(&'a str),
}

impl Preapproval {
    pub(super) fn bind(self, root: &Root) -> std::result::Result<Policy, String> {
        if !(1..=60).contains(&self.minutes)
            || self.write_paths.len() > 32
            || self.commands.len() > 8
            || (self.write_paths.is_empty() && self.commands.is_empty())
            || self
                .commands
                .iter()
                .any(|name| sandbox::command(name).is_err())
            || self.commands.iter().collect::<HashSet<_>>().len() != self.commands.len()
            || self.write_paths.iter().collect::<HashSet<_>>().len() != self.write_paths.len()
        {
            return Err(INVALID.into());
        }
        let mut directories = HashSet::new();
        for path in &self.write_paths {
            if path.len() > 512 || path.contains(['\u{200b}', '\u{200c}', '\u{200d}', '\u{feff}']) {
                return Err(INVALID.into());
            }
            if root.directory_scope(path)? {
                directories.insert(path.clone());
            }
        }
        let ttl = Duration::from_secs(u64::from(self.minutes) * 60);
        Ok(Policy {
            consent: self,
            directories,
            deadline: Instant::now() + ttl,
            expires_at: SystemTime::now() + ttl,
        })
    }
}

impl Policy {
    pub(super) fn summary(&self) -> String {
        format!(
            "用户授予限时项目预授权（{} 分钟，{} 个写入范围，{} 个离线命令）",
            self.consent.minutes,
            self.consent.write_paths.len(),
            self.consent.commands.len()
        )
    }

    // Do not let clock rollback extend the grant, or system suspend pause it.
    fn active(&self) -> bool {
        Instant::now() < self.deadline && SystemTime::now() < self.expires_at
    }

    // Paths have already passed Root::previous, including all parent checks.
    fn matches(&self, op: Operation<'_>) -> bool {
        match op {
            Operation::Command(id) => self.consent.commands.iter().any(|name| name == id),
            Operation::Write(path) => {
                files::supported_write_path(path)
                    && self.consent.write_paths.iter().any(|scope| {
                        if self.directories.contains(scope) {
                            scope == "."
                                || path.strip_prefix(scope).is_some_and(|s| s.starts_with('/'))
                        } else {
                            path == scope
                        }
                    })
            }
        }
    }
}

impl Grant {
    fn expire_policy(&mut self) {
        // Once a deadline has elapsed even a subsequent clock change
        // cannot make this authorization valid again.
        if self.policy.as_ref().is_some_and(|p| !p.active()) {
            self.policy = None;
        }
    }
}

impl Projects {
    pub fn preapprovals(&self) -> Value {
        let Ok(mut registry) = self.registry.lock() else {
            return json!([]);
        };
        let mut items = registry
            .grants
            .values_mut()
            .filter_map(|grant| {
                grant.expire_policy();
                let p = grant.policy.as_ref()?;
                Some(json!({
                    "treeId":grant.tree, "path":grant.roots.0[0].path(),
                    "writePaths":p.consent.write_paths, "commands":p.consent.commands,
                    "expiresAt":p.expires_at.duration_since(UNIX_EPOCH).ok()?.as_millis()
                }))
            })
            .collect::<Vec<_>>();
        items.sort_by_key(|item| item["expiresAt"].as_u64());
        json!(items)
    }

    pub fn revoke(&self, store: &Store, tree_id: &str) -> std::result::Result<(), String> {
        // Same order as a write, process spawn or cancellation. Once revoked,
        // no outstanding supervisor decision can be used to start an operation.
        let _lock = self.edits.lock().map_err(|_| EXPIRED)?;
        let mut registry = self.registry.lock().map_err(|_| EXPIRED)?;
        registry
            .grants
            .values_mut()
            .find(|grant| grant.tree == tree_id)
            .and_then(|grant| grant.policy.take())
            .filter(Policy::active)
            .ok_or(REVOKED)?;
        store
            .record_preapproval(tree_id, "用户撤销本次项目预授权，后续操作需逐项批准")
            .map_err(|_| "预授权已撤销，但无法保存撤销记录。".to_owned())
    }

    // A tool-free adviser only needs the type of access. Never include
    // paths, commands or grant identifiers, or treat advice as permission.
    pub(crate) fn guidance_scope(&self, tree: &str) -> Result<Value> {
        let invalid = || TurnError::Failed(EXPIRED.into());
        let mut registry = self.registry.lock().map_err(|_| invalid())?;
        let grant = registry
            .grants
            .values_mut()
            .find(|g| g.tree == tree)
            .ok_or_else(invalid)?;
        grant.expire_policy();
        let scoped = grant.policy.as_ref().map(|p| &p.consent);
        Ok(json!({
            "rootCount":grant.roots.0.len(),
            "directWrites":grant.direct_writes,
            "scopedWriteReview":scoped.is_some_and(|p| !p.write_paths.is_empty()),
            "scopedCommandReview":scoped.is_some_and(|p| !p.commands.is_empty()),
        }))
    }

    pub(super) fn permits_write(&self, tree: &str, path: &str) -> bool {
        files::supported_write_path(path)
            && self.registry.lock().is_ok_and(|registry| {
                registry
                    .grants
                    .values()
                    .any(|grant| grant.tree == tree && grant.direct_writes)
            })
    }

    fn scope(&self, tree: &str, op: Operation<'_>) -> Result<(bool, &'static str)> {
        let invalid = || TurnError::Failed(EXPIRED.into());
        let mut registry = self.registry.lock().map_err(|_| invalid())?;
        let grant = registry
            .grants
            .values_mut()
            .find(|grant| grant.tree == tree)
            .ok_or_else(invalid)?;
        grant.expire_policy();
        Ok(match &grant.policy {
            Some(p) if p.matches(op) => (
                true,
                "执行助手不能自行放行。申请在用户预授权内，须经有权上级审阅，否则仍需用户单次批准。",
            ),
            Some(_) => (false, "超出用户预授权范围，需用户单次批准。"),
            None => (false, "无有效预授权，需用户逐项批准。"),
        })
    }
}

// A one-shot owner reply never changes the tree policy. An approval based on
// preauthorization remains conditional on that grant until the actual effect.
pub(super) struct Permit<'a>(Option<Operation<'a>>);

impl Permit<'_> {
    pub(super) fn valid(&self, job: &Job<'_>) -> bool {
        job.server.running()
            && self.0.is_none_or(|op| {
                matches!(job.projects.scope(job.lease.tree_id(), op), Ok((true, _)))
            })
    }

    pub(super) fn check(&self, job: &Job<'_>) -> Result<()> {
        job.check()?;
        if !self.valid(job) {
            return Err(TurnError::Failed(REVOKED.into()));
        }
        Ok(())
    }
}

impl Job<'_> {
    pub(super) fn confirm_operation<'a>(
        &self,
        call_id: &str,
        op: Operation<'a>,
        mut view: Value,
    ) -> Result<Permit<'a>> {
        self.check()?;
        if let Operation::Write(path) = op
            && self.projects.permits_write(self.lease.tree_id(), path)
        {
            return Ok(Permit(None));
        }
        let (eligible, policy) = self.projects.scope(self.lease.tree_id(), op)?;
        view["policy"] = json!(policy);
        let delegated = self.review_project(call_id, view, eligible)?;
        if delegated && !eligible {
            return Err(TurnError::Failed(REVOKED.into()));
        }
        Ok(Permit(delegated.then_some(op)))
    }
}

#[cfg(test)]
mod tests {
    use super::{Operation::*, *};
    use std::{fs, path::Path, thread};
    use uuid::Uuid;

    fn fixture() -> (tempfile::TempDir, Root) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("sample");
        #[cfg(windows)]
        crate::windows_storage::ensure_private(&path).unwrap();
        fs::create_dir_all(path.join(".git")).unwrap();
        fs::create_dir(path.join("src")).unwrap();
        fs::write(path.join("main.js"), "original").unwrap();
        (dir, Root::open(&path).unwrap())
    }

    fn consent(paths: &[&str], commands: &[&str], minutes: u32) -> Preapproval {
        serde_json::from_value(json!({
            "writePaths":paths, "commands":commands, "minutes":minutes
        }))
        .unwrap()
    }

    #[test]
    fn bind_only_explicit_offline_scopes_in_the_selected_project() {
        let (_dir, root) = fixture();
        for invalid in [
            json!({"commands":["node_build"],"minutes":10}),
            json!({"writePaths":["."],"commands":[],"minutes":1,"network":true}),
            json!({"writePaths":[],"commands":["npm_build"],"minutes":1.5}),
        ] {
            assert!(serde_json::from_value::<Preapproval>(invalid).is_err());
        }
        for invalid in [
            consent(&[], &[], 10),
            consent(&["."], &[], 0),
            consent(&["."], &[], 61),
            consent(&["src", "src"], &[], 1),
            consent(&[], &["python_test", "python_test"], 1),
            consent(&[], &["npm install"], 1),
            consent(&["src"], &["cargo_build --release"], 1),
        ] {
            assert!(invalid.bind(&root).is_err());
        }
        for path in [
            "",
            "..",
            "/main.js",
            "../main.js",
            ".git",
            "src/",
            "src/*",
            "secret.txt",
            "src//main.js",
            "src/../main.js",
            "missing/main.js",
            "main.js:other.js",
            "src/\u{200b}hidden.js",
            "src\\main.js",
            "./main.js",
        ] {
            assert!(consent(&[path], &[], 1).bind(&root).is_err(), "{path}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.path().join("src"), root.path().join("alias")).unwrap();
            assert!(consent(&["alias"], &[], 1).bind(&root).is_err());
        }
        let policy = consent(&["src", "main.js", "new.js"], &["python_test"], 60)
            .bind(&root)
            .unwrap();
        assert!(policy.matches(Write("src/a.js")));
        assert!(policy.matches(Write("src/deeper/a.js")));
        assert!(!policy.matches(Write("src-other/a.js")));
        assert!(policy.matches(Write("main.js")));
        assert!(!policy.matches(Write("main.js/other.js")));
        assert!(policy.matches(Write("new.js")));
        fs::create_dir(root.path().join("new.js")).unwrap();
        assert!(!policy.matches(Write("new.js/child.js")));
        assert!(policy.matches(Command("python_test")));
        assert!(!policy.matches(Command("node_test")));
        let broad = consent(&["."], &[], 5).bind(&root).unwrap();
        assert!(broad.matches(Write("main.js")));
        assert!(!broad.matches(Command("python_test")));
        for path in [
            "../main.js",
            "src/../main.js",
            "src//main.js",
            ".env",
            "secret.json",
            "main.bin",
        ] {
            assert!(!broad.matches(Write(path)));
            assert!(!policy.matches(Write(path)));
            assert!(root.previous(path).is_err());
        }
    }

    fn submit(projects: &Projects, db: &Store, path: &Path, policy: Option<Preapproval>) -> String {
        let owner = db
            .create_assistant(None, &Uuid::new_v4().to_string(), false)
            .unwrap();
        let service = db
            .configure(
                &owner.id,
                "https://example.invalid/v1/responses",
                "model",
                &Uuid::new_v4().to_string(),
                true,
            )
            .unwrap();
        let id = projects.select(path).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            projects
                .submit(
                    id.clone(),
                    Some(consent(&["../main.js"], &[], 1)),
                    db,
                    false,
                    |_| { panic!("invalid policy must not submit") }
                )
                .is_err()
        );
        let task = projects
            .submit(id.clone(), policy, db, false, |nonce| {
                db.submit_project(&owner.id, None, "开发", &service.id, None, nonce)
            })
            .unwrap();
        assert!(
            projects
                .submit(id, None, db, false, |_| panic!("reused selection"))
                .is_err()
        );
        task
    }

    #[test]
    fn only_one_revoke_succeeds_and_other_submissions_stay_manual() {
        let (dir, root) = fixture();
        let db = Store::open(dir.path().join("state.db")).unwrap();
        let projects = Projects::default();
        let task = submit(
            &projects,
            &db,
            root.path(),
            Some(consent(&["main.js"], &["node_test"], 5)),
        );
        let other = submit(&projects, &db, root.path(), None);
        let op = Write("main.js");
        let view = projects.preapprovals();
        assert_eq!(view.as_array().unwrap().len(), 1);
        assert_eq!(view[0]["treeId"], task);
        assert_eq!(view[0]["commands"], json!(["node_test"]));
        assert_eq!(view[0]["writePaths"], json!(["main.js"]));
        assert!(view[0]["expiresAt"].is_u64());
        assert!(projects.scope(&task, op).unwrap().0);
        assert!(!projects.scope(&other, op).unwrap().0);
        assert!(projects.revoke(&db, &other).is_err());
        let revoke = || projects.revoke(&db, &task).is_ok();
        thread::scope(|scope| {
            let a = scope.spawn(revoke);
            let b = scope.spawn(revoke);
            assert_ne!(a.join().unwrap(), b.join().unwrap());
        });
        assert_eq!(projects.preapprovals(), json!([]));
        assert!(!projects.scope(&task, op).unwrap().0);
        assert!(!projects.scope(&task, Command("node_test")).unwrap().0);
        assert!(!projects.scope(&other, op).unwrap().0);
        let events = db.snapshot().unwrap().events;
        assert_eq!(
            events
                .iter()
                .filter(|e| e.detail.contains("用户撤销"))
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| e.detail.contains("用户授予"))
                .count(),
            1
        );
        projects.cancel(&db, &task).unwrap();
        assert!(projects.scope(&task, op).is_err());
    }

    #[test]
    fn expiry_during_staging_does_not_commit_or_restore_a_grant() {
        let (dir, root) = fixture();
        let db = Store::open(dir.path().join("state.db")).unwrap();
        let projects = Projects::default();
        for wall_clock in [true, false] {
            let task = submit(
                &projects,
                &db,
                root.path(),
                Some(consent(&["."], &["node_test"], 1)),
            );
            let file = "main.js";
            let before = root.previous(file).unwrap();
            assert!(projects.scope(&task, Write(file)).unwrap().0);
            let result = root.write_checked(
                file,
                "expired",
                &before,
                || true,
                || {
                    let mut registry = projects.registry.lock().unwrap();
                    let grant = registry
                        .grants
                        .values_mut()
                        .find(|g| g.tree == task)
                        .unwrap();
                    let policy = grant.policy.as_mut().unwrap();
                    if wall_clock {
                        policy.expires_at = UNIX_EPOCH;
                    } else {
                        policy.deadline = Instant::now();
                    }
                    drop(registry);
                    projects.scope(&task, Write(file)).unwrap().0
                },
            );
            assert_eq!(result.unwrap_err(), REVOKED);
            assert_eq!(root.read(file).unwrap(), "original");
            assert!(!projects.scope(&task, Command("node_test")).unwrap().0);
            assert_eq!(projects.preapprovals(), json!([]));
            assert!(projects.revoke(&db, &task).is_err());
            projects.cancel(&db, &task).unwrap();
        }
    }
}
