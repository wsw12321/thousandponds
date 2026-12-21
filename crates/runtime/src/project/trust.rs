//! A picker result is a proposal. Only the owner can confirm the exact
//! displayed targets. Trust records are independent of one-use task grants.
use super::{EXPIRED, MAX_ROOTS, Projects, Registry, Roots, files};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use thousandponds_core::{Store, TrustedProject};
use uuid::Uuid;

const CHANGED: &str = "项目目录已变更，请重新选择并核对实际路径。";
const UNTRUSTED: &str = "尚未信任项目目录或已撤销信任，请重新选择项目。";

fn identity((volume, index, created): files::Identity) -> String {
    format!("{volume}:{index}:{created}")
}

#[cfg(windows)]
fn display_path(canonical: PathBuf) -> PathBuf {
    // Only remove extended-length syntax if the ordinary spelling round
    // trips to this exact target. Preserve unusual names as-is.
    let Some(text) = canonical.to_str() else {
        return canonical;
    };
    let ordinary = if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{share}"))
    } else if let Some(drive) = text.strip_prefix(r"\\?\") {
        PathBuf::from(drive)
    } else {
        return canonical;
    };
    if ordinary.is_absolute() && ordinary.canonicalize().is_ok_and(|path| path == canonical) {
        ordinary
    } else {
        canonical
    }
}

pub(crate) fn directory(path: &Path) -> Result<(PathBuf, String), String> {
    if !path.is_absolute() {
        return Err("请选择目录的绝对路径。".into());
    }
    let target = path
        .canonicalize()
        .map_err(|e| format!("无法解析所选目录：{e}"))?;
    #[cfg(windows)]
    let target = display_path(target);
    // Neither JSON clients nor Codex can represent a lossy OS path safely.
    target
        .to_str()
        .ok_or("无法以 UTF-8 显示所选目录的实际路径。")?;
    let id = identity(files::directory_identity(&target)?);
    Ok((target, id))
}

#[derive(Clone, PartialEq)]
struct Choice {
    original: PathBuf,
    target: PathBuf,
    identity: String,
}

impl Choice {
    fn new(original: &Path) -> Result<Self, String> {
        let (target, identity) = directory(original)?;
        Ok(Self {
            original: original.to_owned(),
            target,
            identity,
        })
    }

    fn check(&self) -> Result<(), String> {
        if Self::new(&self.original)? != *self {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    fn trusted(&self, trust: &[TrustedProject], confirmed_now: &[PathBuf]) -> bool {
        trust.iter().any(|record| {
            let root = Path::new(&record.path);
            // Some providers report neither a file number nor a birth time.
            // A volume alone cannot identify a saved directory. Honor the
            // current confirmation only, never reuse it for a later choice.
            if record.identity.ends_with(":0:0") {
                return self.target == root
                    && self.identity == record.identity
                    && confirmed_now.contains(&self.target);
            }
            // Check components before any I/O. Don't touch unrelated (possibly
            // disconnected) shares, or follow a saved path to a new target.
            if self.target == root {
                self.identity == record.identity
            } else {
                self.target.starts_with(root)
                    && directory(root).is_ok_and(|(path, id)| path == root && id == record.identity)
            }
        })
    }

    fn record(&self) -> (&Path, &str) {
        (&self.target, &self.identity)
    }
}

fn records(db: &Store) -> Result<Vec<TrustedProject>, String> {
    db.trusted_projects().map_err(|e| e.to_string())
}

pub(super) struct Selection {
    pub(super) id: String,
    choices: Vec<Choice>,
    pending: Vec<PathBuf>,
}

impl Selection {
    fn missing(&self, db: &Store, confirmed_now: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
        let trust = records(db)?;
        let mut missing = Vec::new();
        for choice in &self.choices {
            choice.check()?;
            if !choice.trusted(&trust, confirmed_now) {
                missing.push(choice.target.clone());
            }
        }
        Ok(missing)
    }

    pub(super) fn bind(&self, db: &Store) -> Result<Roots, String> {
        if !self.missing(db, &self.pending)?.is_empty() {
            return Err(UNTRUSTED.into());
        }
        // Pin execution handles only now, never while deciding whether the
        // person may select or trust a directory.
        let mut roots = Roots::default();
        roots.extend(
            &self
                .choices
                .iter()
                .map(|c| c.target.clone())
                .collect::<Vec<_>>(),
        )?;
        for (choice, root) in self.choices.iter().zip(&roots.0) {
            if choice.identity != identity(root.identity()) {
                return Err(CHANGED.into());
            }
        }
        Ok(roots)
    }
}

/// The executor can resolve a console selection well before the user asks
/// for it in the browser. Keep only those targets here, never a trust decision.
pub struct PreparedProjects(Vec<Choice>);

impl PreparedProjects {
    pub fn new(paths: &[PathBuf]) -> Result<Self, String> {
        Self::extend(Vec::new(), paths)
    }

    fn extend(mut choices: Vec<Choice>, paths: &[PathBuf]) -> Result<Self, String> {
        if paths.is_empty() || paths.len() > MAX_ROOTS - choices.len() {
            return Err(format!("一个项目请选择 1 到 {MAX_ROOTS} 个目录。"));
        }
        for path in paths {
            let next = Choice::new(path)?;
            if choices
                .iter()
                .any(|c| c.target.starts_with(&next.target) || next.target.starts_with(&c.target))
            {
                return Err("项目目录不能重复或相互包含，请重新选择。".into());
            }
            choices.push(next);
        }
        Ok(Self(choices))
    }

    fn present(self, registry: &mut Registry, db: &Store) -> Result<Value, String> {
        let mut selection = Selection {
            id: Uuid::new_v4().to_string(),
            choices: self.0,
            pending: Vec::new(),
        };
        selection.pending = selection.missing(db, &[])?;
        let paths: Vec<_> = selection.choices.iter().map(|c| &c.target).collect();
        let view = json!({"id":selection.id, "path":paths[0], "paths":paths, "pendingTrust":selection.pending});
        // Keep the existing draft usable if the owner cancels an append.
        // A pending ID can neither submit nor expand an existing grant.
        if selection.pending.is_empty() {
            registry.selected = Some(selection);
            registry.pending = None;
        } else {
            registry.pending = Some(selection);
        }
        Ok(view)
    }
}

impl Projects {
    pub fn pick(
        &self,
        db: &Store,
        previous: Option<&str>,
        paths: &[PathBuf],
    ) -> Result<Value, String> {
        let Some(key) = previous else {
            return self.claim(db, PreparedProjects::new(paths)?);
        };
        let mut registry = self.registry.lock().map_err(|_| EXPIRED)?;
        let choices = registry
            .selected
            .as_ref()
            .filter(|s| s.id == key)
            .ok_or(EXPIRED)?
            .choices
            .clone();
        PreparedProjects::extend(choices, paths)?.present(&mut registry, db)
    }

    pub fn claim(&self, db: &Store, projects: PreparedProjects) -> Result<Value, String> {
        let mut registry = self.registry.lock().map_err(|_| EXPIRED)?;
        projects.present(&mut registry, db)
    }

    pub fn decide_trust(&self, db: &Store, id: &str, confirm: bool) -> Result<(), String> {
        let mut registry = self.registry.lock().map_err(|_| EXPIRED)?;
        let pending = registry
            .pending
            .as_ref()
            .filter(|s| s.id == id)
            .ok_or(EXPIRED)?;
        if confirm {
            if pending.missing(db, &[])? != pending.pending {
                return Err(CHANGED.into());
            }
            let entries: Vec<_> = pending
                .choices
                .iter()
                .filter(|c| pending.pending.contains(&c.target))
                .map(Choice::record)
                .collect();
            db.trust_projects(&entries).map_err(|e| e.to_string())?;
            registry.selected = registry.pending.take();
        } else {
            registry.pending = None;
        }
        Ok(())
    }

    pub fn revoke_trust(&self, db: &Store, id: &str) -> Result<(), String> {
        // Serialize with confirmation and submission. Running tasks have
        // independent grants and can still be cancelled explicitly.
        let _registry = self.registry.lock().map_err(|_| EXPIRED)?;
        db.revoke_project_trust(id).map_err(|e| e.to_string())
    }

    pub fn trust_interactive(
        &self,
        db: &Store,
        path: &Path,
        confirm: impl FnOnce(&Path) -> bool,
    ) -> Result<(PathBuf, String), String> {
        let choice = Choice::new(path)?;
        let needs_confirmation = !choice.trusted(&records(db)?, &[]);
        if needs_confirmation && !confirm(&choice.target) {
            return Err("已取消信任，未打开终端。".into());
        }
        let _registry = self.registry.lock().map_err(|_| EXPIRED)?;
        choice.check()?;
        if !choice.trusted(&records(db)?, &[]) {
            if !needs_confirmation {
                return Err(UNTRUSTED.into());
            }
            db.trust_projects(&[choice.record()])
                .map_err(|e| e.to_string())?;
        }
        Ok((choice.target, choice.identity))
    }
}

#[test]
fn a_volume_number_alone_cannot_transfer_trust() {
    let root = std::env::current_dir().unwrap();
    let choice = Choice {
        original: root.clone(),
        target: root.clone(),
        identity: identity((1, 0, 0)),
    };
    let records = [TrustedProject {
        path: root.to_str().unwrap().to_owned(),
        id: "id".to_owned(),
        identity: choice.identity.clone(),
    }];
    assert!(choice.trusted(&records, std::slice::from_ref(&root)));
    assert!(!choice.trusted(&records, &[]));
    let child = Choice {
        target: root.join("child"),
        ..choice
    };
    assert!(!child.trusted(&records, &[root]));
}
