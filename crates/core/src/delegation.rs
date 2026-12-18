//! Recursive decisions are a separate capability from model tools. Every
//! decision consumes the planning lease, including a decision to execute.
use crate::{
    assistants::create,
    db::{assistant, leased, list, service},
    tasks::{enqueue, transition},
    *,
};
use rusqlite::params;
use serde_json::{Value, json};
use std::collections::HashSet;

pub enum Decision {
    Leaf { reason: String },
    Split { tasks: Vec<(String, String)> },
}

fn normalized(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn coordinator(db: &Connection, lease: &Lease, phase: Phase) -> Result<Task> {
    let actor = leased(db, lease)?;
    require(actor.phase == phase, "任务阶段不允许该操作")?;
    let sid = actor
        .service_id
        .as_deref()
        .ok_or(Error::Invalid("缺少分派授权"))?;
    let config = service(db, sid)?.service;
    require(
        config.allow_delegation
            && config.configured
            && config.root_id == actor.root_id
            && assistant(db, &actor.assistant_id)?.service_id == actor.service_id,
        "用户未授权此服务递归分派",
    )?;
    Ok(actor)
}

impl Store {
    /// Atomically validate the whole split, create independent direct children,
    /// enqueue them on the same service and release the parent's concurrency slot.
    pub fn decide(&self, lease: &Lease, decision: Decision) -> Result<()> {
        self.write(|db| {
            let actor = coordinator(db, lease, Phase::Planning)?;
            let (phase, status, detail) = match decision {
                Decision::Leaf { reason } => {
                    require(bounded(&reason, 512), "缺少不可再拆分的理由")?;
                    (Phase::Leaf, Status::Queued, "已判定为不可再拆分的任务，等待执行")
                }
                Decision::Split { tasks } => {
                    require(
                        (2..=MAX_BATCH_TASKS).contains(&tasks.len()),
                        "递归分派需要 2 至 8 项独立任务",
                    )?;
                    let mut prompts: HashSet<String> = list(
                        db,
                        "SELECT prompt FROM tasks WHERE tree_id=(SELECT tree_id FROM tasks WHERE id=?1)",
                        [&actor.id],
                        |r| r.get::<_, String>(0),
                    )?.into_iter().map(|p| normalized(&p)).collect();
                    let mut names = HashSet::new();
                    for (name, prompt) in tasks {
                        let key = normalized(&prompt);
                        require(!key.is_empty() && prompts.insert(key), "任务为空或重复拆解，已停止分派")?;
                        require(names.insert(normalized(&name)), "同批子助手名称不能重复")?;
                        let child = create(db, Some(&actor.assistant_id), &name, true, true)?;
                        enqueue(db, &child, Backend::Responses, None, Some(&actor), &prompt, Phase::Planning)?;
                    }
                    (Phase::Summarizing, Status::Waiting, "递归分派完成，等待子任务返回后汇总")
                }
            };
            db.execute("UPDATE tasks SET phase=?1 WHERE id=?2", params![phase, actor.id])?;
            transition(db, &actor.id, status, None, detail)
        })
    }

    /// Include exactly this split's assignments, never private follow-ups sent
    /// to a child later, even if they have already finished in the same session.
    pub fn reports(&self, lease: &Lease) -> Result<Vec<Value>> {
        let mut db = self.connect()?;
        let tx = db.transaction()?;
        let actor = coordinator(&tx, lease, Phase::Summarizing)?;
        let children = list(
            &tx,
            "SELECT * FROM tasks WHERE parent_id=?1 AND service_id=?2 ORDER BY rowid",
            params![actor.id, actor.service_id],
            Task::read,
        )?;
        require(
            (2..=MAX_BATCH_TASKS).contains(&children.len())
                && children.iter().all(|child| {
                    matches!(
                        child.status,
                        Status::Succeeded | Status::Failed | Status::Cancelled
                    )
                }),
            "子任务尚未全部结束，不能汇总",
        )?;
        Ok(children
            .iter()
            .map(|child| {
                json!({
                    "prompt":child.prompt,"status":child.status,"result":child.result
                })
            })
            .collect())
    }
}
