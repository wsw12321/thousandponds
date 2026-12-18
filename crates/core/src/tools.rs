use crate::{
    assistants::{archive, create, subordinate},
    context::{add, report, search},
    db::{leased, list, service, task},
    tasks::{enqueue, event, transition},
    *,
};
use rusqlite::params;
use serde_json::{Value, json};

enum Reply {
    Text(Value),
    Child(String),
    Batch(Vec<String>),
    Memories(Vec<String>),
}

// Avoid putting model-supplied names, arguments or output in the event log.
fn label(action: &Action) -> &'static str {
    use Action::*;
    match action {
        CreateChild { .. } => "创建下级助手",
        ListChildren => "列出下级助手",
        DeleteChild { .. } => "删除下级助手",
        Delegate { .. } => "分派子任务",
        DelegateBatch { .. } => "批量分派子任务",
        TaskStatus { .. } => "查询子任务状态",
        SuggestMemory { .. } => "提交记忆建议",
        SearchMemory { .. } => "检索记忆",
        Reject { .. } => "未知工具",
    }
}

fn delegate(db: &Connection, actor: &Task, assistant_id: &str, prompt: &str) -> Result<String> {
    let target = subordinate(db, actor, assistant_id)?;
    Ok(enqueue(
        db,
        &target,
        Backend::Responses,
        None,
        Some(actor),
        prompt,
        Phase::Standard,
    )?
    .id)
}

fn invoke(db: &Connection, actor: &Task, config: &Service, action: Action) -> Result<Reply> {
    use Action::*;
    if !matches!(
        action,
        SuggestMemory { .. } | SearchMemory { .. } | Reject { .. }
    ) {
        require(config.allow_delegation, "用户未授权该服务管理下级")?;
    }
    let owner = &actor.assistant_id;
    let value = match action {
        CreateChild { name } => {
            let a = create(db, Some(owner), &name, true, true)?;
            json!({"id":a.id,"name":a.name})
        }
        ListChildren => {
            let children = list(
                db,
                "SELECT id,name,parent_id,deletable,
                EXISTS(SELECT 1 FROM unfinished WHERE assistant_id=a.id)
                FROM assistants a WHERE parent_id=?1 AND service_id=?2 AND deleted_at IS NULL
                ORDER BY rowid LIMIT 100",
                [owner, &config.id],
                |r| {
                    Ok(json!({
                        "id": r.get::<_,String>(0)?,
                        "name": r.get::<_,String>(1)?,
                        "parentId": r.get::<_,String>(2)?,
                        "deletable": r.get::<_,bool>(3)?,
                        "busy": r.get::<_,bool>(4)?,
                    }))
                },
            )?;
            json!({"children":children})
        }
        DeleteChild { assistant_id } => {
            let target = subordinate(db, actor, &assistant_id)?;
            archive(db, &target, true)?;
            json!({"deleted":assistant_id})
        }
        Delegate {
            assistant_id,
            prompt,
        } => return Ok(Reply::Child(delegate(db, actor, &assistant_id, &prompt)?)),
        DelegateBatch { tasks } => {
            require(
                (1..=MAX_BATCH_TASKS).contains(&tasks.len()),
                "每批需分派 1 至 8 项任务",
            )?;
            let mut ids = Vec::with_capacity(tasks.len());
            for (assistant_id, prompt) in tasks {
                ids.push(delegate(db, actor, &assistant_id, &prompt)?);
            }
            return Ok(Reply::Batch(ids));
        }
        TaskStatus { task_id } => {
            let allowed: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1
                AND initiator_id=?2 AND service_id=?3)",
                [&task_id, owner, &config.id],
                |r| r.get(0),
            )?;
            require(allowed, "只能查看自己在当前授权下分派的任务")?;
            report(&task(db, &task_id)?)
        }
        SuggestMemory { body } => {
            let m = add(db, owner, Some(&actor.id), &body)?;
            json!({"id":m.id,"state":m.state})
        }
        SearchMemory { query } => return Ok(Reply::Memories(search(db, owner, &query)?)),
        Reject { .. } => return Err(Error::Invalid("不支持的工具或参数")),
    };
    Ok(Reply::Text(value))
}

impl Store {
    /// Commit function call, effect and return-value linkage as one unit.
    /// Only safe, expected domain denials are returned to the model.
    pub fn apply(
        &self,
        lease: &Lease,
        output: &[Value],
        call_id: &str,
        action: Action,
    ) -> Result<Step> {
        require(
            !call_id.is_empty()
                && call_id.len() <= 256
                && call_id.bytes().all(|b| b.is_ascii_graphic()),
            "无效的工具调用编号",
        )?;
        let mut items = output.to_vec();
        let mut calls = items.iter_mut().filter(|v| v["type"] == "function_call");
        let call = calls.next().ok_or(Error::Invalid("缺少工具调用"))?;
        require(
            call["call_id"] == call_id && calls.next().is_none(),
            "工具调用数量或编号不一致",
        )?;
        // Do not turn a proposal into another durable copy of the memory body.
        if matches!(action, Action::SuggestMemory { .. }) {
            call["arguments"] = Value::String(json!({"body":"[提议正文已省略]"}).to_string());
        }
        let output = serde_json::to_string(&items)?;
        require(output.len() <= 1_048_576, "工具回合过长")?;
        self.write(|db| {
            let actor = leased(db, lease)?;
            require(
                actor.phase == Phase::Standard
                    || (actor.phase == Phase::Leaf
                        && matches!(
                            action,
                            Action::SuggestMemory { .. } | Action::SearchMemory { .. }
                        )),
                "当前递归阶段不能执行此工具",
            )?;
            let sid = actor
                .service_id
                .as_deref()
                .ok_or(Error::Invalid("本机工具任务不能管理助手"))?;
            let bound = service(db, sid)?;
            let (count, duplicate): (i64, bool) = db.query_row(
                "SELECT count(*), count(*) FILTER(WHERE call_id=?2)>0
                 FROM tool_calls WHERE task_id=?1",
                [&actor.id, call_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            require(!duplicate, "本次工具调用已处理")?;
            require(count < MAX_ROUNDS as i64, "超过工具调用次数上限")?;
            let tool = label(&action);
            // Return a domain denial to the model while undoing all effects of
            // the call, including earlier assignments in a partially invalid batch.
            let effects = db.savepoint()?;
            let (reply, detail) = match invoke(&effects, &actor, &bound.service, action) {
                Ok(x) => {
                    effects.commit()?;
                    (x, format!("已完成 · {tool}"))
                }
                Err(Error::Invalid(reason)) => {
                    effects.finish()?; // roll back and release the savepoint
                    (
                        Reply::Text(json!({"error":reason})),
                        format!("{tool}未执行 · {reason}"),
                    )
                }
                Err(err) => return Err(err),
            };
            let (response, child, ids) = match &reply {
                Reply::Text(value) => (Some(value.to_string()), None, None),
                Reply::Child(id) => (None, Some(id), None),
                Reply::Batch(children) => (None, children.first(), None),
                Reply::Memories(ids) => (None, None, Some(serde_json::to_string(ids)?)),
            };
            db.execute(
                "INSERT INTO tool_calls(task_id,call_id,output,response,child_id,memory_ids)
                VALUES(?1,?2,?3,?4,?5,?6)",
                params![actor.id, call_id, output, response, child, ids],
            )?;
            if let Reply::Batch(children) = &reply {
                let mut insert = db.prepare(
                    "INSERT INTO delegation_members(task_id,call_id,position,child_id)
                     VALUES(?1,?2,?3,?4)",
                )?;
                for (position, id) in children.iter().enumerate() {
                    insert.execute(params![actor.id, call_id, position as i64, id])?;
                }
            }
            event(db, &actor.id, "tool", &detail)?;
            if child.is_some() {
                transition(db, &actor.id, Status::Waiting, None, "等待子任务")?;
                Ok(Step::Waiting)
            } else {
                Ok(Step::Continue)
            }
        })
    }
}
