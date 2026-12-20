//! Live replies and file contents stay in the host. The database keeps only
//! a replay guard and host-authored audit entries tied to the original task.
use crate::{
    db::{assistant, service, task},
    tasks::{event, project_grant},
    *,
};
use aws_lc_rs::digest::{SHA256, digest};
use rusqlite::{OptionalExtension, params};

const INVALID: &str = "审阅请求与当前任务不一致或已失效";
const ROUTE: &str = "上报路径与当前任务树或服务不一致";

fn valid_detail(detail: &str) -> Result<()> {
    require(
        bounded(detail, 1024) && !detail.chars().any(char::is_control),
        "审阅摘要无效",
    )
}

fn audit(db: &Connection, task: &str, id: &str, detail: &str) -> Result<()> {
    event(db, task, "review", &format!("{detail} · #{:.8}", id))
}

// Validate the complete actor, including the lease token, task tree, session,
// project binding and mode, even when this is a non-project question.
fn route(db: &Connection, lease: &Lease) -> Result<Vec<ReviewNode>> {
    project_grant(db, lease)?;
    let actor = &lease.task;
    require(
        actor.backend == Backend::Responses && matches!(actor.phase, Phase::Standard | Phase::Leaf),
        INVALID,
    )?;
    let sid = actor.service_id.as_deref().ok_or(Error::Stale)?;
    let config = service(db, sid)?.service;
    let mut current = assistant(db, &actor.assistant_id)?;
    require(
        config.configured
            && config.root_id == actor.root_id
            && current.root_id == actor.root_id
            && current.service_id == actor.service_id,
        ROUTE,
    )?;

    // Standard delegation may target an indirect descendant. Walk every
    // assistant link, but consume a task link only at its actual assigner.
    let mut path = Vec::new();
    let mut assignment = actor.clone();
    while let Some(parent) = current.parent_id {
        require(path.len() < 7, ROUTE)?;
        current = assistant(db, &parent)?;
        require(current.root_id == actor.root_id, ROUTE)?;
        let same_service = current.service_id == actor.service_id && config.allow_delegation;
        let prompt = if assignment.initiator_id.as_deref() == Some(&parent) {
            let tid = assignment.parent_id.as_deref().ok_or(Error::Stale)?;
            assignment = task(db, tid)?;
            require(
                same_service
                    && assignment.assistant_id == parent
                    && assignment.root_id == actor.root_id
                    && assignment.service_id == actor.service_id
                    && assignment.project == actor.project
                    && assignment.autonomous == actor.autonomous
                    && assignment.codex_mode == actor.codex_mode
                    && assignment.assistant_interaction == actor.assistant_interaction
                    && assignment.status == Status::Waiting,
                ROUTE,
            )?;
            Some(assignment.prompt.clone())
        } else {
            None
        };
        path.push(ReviewNode {
            assistant_id: parent,
            prompt,
            same_service,
        });
    }
    require(
        current.id == actor.root_id
            && assignment.id == lease.tree_id()
            && assignment.parent_id.is_none(),
        ROUTE,
    )?;
    Ok(path)
}

/// Durable tool calls and transient reviews share one budget and ID space.
/// Both callers hold the same immediate transaction as the subsequent effect.
pub(crate) fn check_call(db: &Connection, task: &str, call_id: &str) -> Result<()> {
    let (count, duplicate, pending): (i64, bool, bool) = db.query_row(
        "SELECT
          (SELECT count(*) FROM tool_calls WHERE task_id=?1)
            + (SELECT count(*) FROM reviews WHERE task_id=?1),
          EXISTS(SELECT 1 FROM tool_calls WHERE task_id=?1 AND call_id=?2)
            OR EXISTS(SELECT 1 FROM reviews WHERE task_id=?1 AND call_digest=?3),
          EXISTS(SELECT 1 FROM reviews WHERE task_id=?1 AND closed_at IS NULL)",
        params![task, call_id, digest(&SHA256, call_id.as_bytes()).as_ref()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    require(!duplicate, "本次工具调用已处理")?;
    require(!pending, "请等待当前审阅完成")?;
    require(count < MAX_ROUNDS as i64, "超过工具调用次数上限")
}

// Every release of a running lease closes its one possible outstanding row
// in the same transaction, including shutdown recovery and subtree cancel.
pub(crate) fn expire(db: &Connection, task: &str) -> Result<()> {
    let detail = "任务状态已变更，未完成的审阅已失效";
    let id: Option<String> = db
        .query_row(
            "UPDATE reviews SET outcome=?1,closed_at=?2
             WHERE task_id=?3 AND closed_at IS NULL RETURNING id",
            params![detail, now(), task],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = id {
        audit(db, task, &id, detail)?;
    }
    Ok(())
}

impl Store {
    pub fn review_route(&self, lease: &Lease) -> Result<Vec<ReviewNode>> {
        let mut db = self.connect()?;
        let tx = db.transaction()?;
        route(&tx, lease)
    }

    /// The host generates a fresh opaque request ID. A provider's call ID
    /// is untrusted and is never copied to the review table or event stream.
    pub fn begin_review(&self, lease: &Lease, id: &str, call_id: &str, kind: &str) -> Result<()> {
        // Both question sources use the same single-use reply protocol in
        // SQLite. Preserve the host's distinction in the durable audit log.
        let (kind, detail) = match kind {
            "question" => ("question", "收到技术询问"),
            "codex_input" => ("question", "收到 Codex 原生询问"),
            "project" if lease.task.project => ("project", "收到项目操作申请"),
            _ => return Err(Error::Invalid(INVALID)),
        };
        require(
            (1..=128).contains(&id.len())
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
                && (1..=256).contains(&call_id.len())
                && call_id.bytes().all(|c| c.is_ascii_graphic()),
            INVALID,
        )?;
        self.write(|db| {
            route(db, lease)?;
            let task = &lease.task.id;
            check_call(db, task, call_id)?;
            let inserted = db.execute(
                "INSERT INTO reviews(id,task_id,call_digest,kind,created_at)
                 VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO NOTHING",
                params![
                    id,
                    task,
                    digest(&SHA256, call_id.as_bytes()).as_ref(),
                    kind,
                    now()
                ],
            )?;
            require(inserted == 1, INVALID)?;
            audit(db, task, id, detail)
        })
    }

    /// Pass host-authored summaries only, without model text or user replies.
    pub fn review_event(&self, lease: &Lease, id: &str, detail: &str) -> Result<()> {
        valid_detail(detail)?;
        self.write(|db| {
            route(db, lease)?;
            let task = &lease.task.id;
            let pending: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM reviews WHERE id=?1 AND task_id=?2 AND closed_at IS NULL)",
                [id, task],
                |r| r.get(0),
            )?;
            require(pending, INVALID)?;
            audit(db, task, id, detail)
        })
    }

    /// Only the winner of this transaction can continue the live request.
    pub fn finish_review(&self, lease: &Lease, id: &str, outcome: &str) -> Result<()> {
        self.finish_review_if_current(lease, id, outcome, || true)
            .map(|_| ())
    }

    /// Evaluate host liveness after acquiring SQLite's write lock. A reply
    /// that expired while waiting is consumed with a failure audit only.
    pub fn finish_review_if_current(
        &self,
        lease: &Lease,
        id: &str,
        outcome: &str,
        current: impl FnOnce() -> bool,
    ) -> Result<bool> {
        valid_detail(outcome)?;
        self.write(|db| {
            route(db, lease)?;
            let task = &lease.task.id;
            let accepted = current();
            let outcome = if accepted {
                outcome
            } else {
                "待办已超时或 Codex 已退出，答复未送达"
            };
            let changed = db.execute(
                "UPDATE reviews SET outcome=?1,closed_at=?2
                 WHERE id=?3 AND task_id=?4 AND closed_at IS NULL",
                params![outcome, now(), id, task],
            )?;
            require(changed == 1, INVALID)?;
            audit(db, task, id, outcome)?;
            Ok(accepted)
        })
    }

    /// This entry only records an owner action. It never confers authority.
    pub fn record_preapproval(&self, tree_id: &str, detail: &str) -> Result<()> {
        valid_detail(detail)?;
        self.write(|db| {
            let valid: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM unfinished t
                  JOIN project_grants g ON g.tree_id=t.id AND g.assistant_id=t.assistant_id
                    AND g.service_id=t.service_id
                  JOIN assistants a ON a.id=t.assistant_id AND a.root_id=t.root_id
                    AND a.service_id=t.service_id AND a.deleted_at IS NULL
                  JOIN active_services s ON s.id=t.service_id AND s.configured=1
                  WHERE t.id=?1 AND t.tree_id=t.id AND t.project=1 AND t.parent_id IS NULL)",
                [tree_id],
                |r| r.get(0),
            )?;
            require(valid, "项目预授权与当前任务不一致或已失效")?;
            event(db, tree_id, "review", detail)
        })
    }
}
