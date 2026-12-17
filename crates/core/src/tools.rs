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
    Memories(Vec<String>),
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
        } => {
            let target = subordinate(db, actor, &assistant_id)?;
            let child = enqueue(db, &target, Backend::Responses, None, Some(actor), &prompt)?;
            return Ok(Reply::Child(child.id));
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
            let (reply, detail) = match invoke(db, &actor, &bound.service, action) {
                Ok(x) => (x, "已处理工具调用"),
                Err(Error::Invalid(reason)) => (Reply::Text(json!({"error":reason})), reason),
                Err(err) => return Err(err),
            };
            let (response, child, ids) = match reply {
                Reply::Text(value) => (Some(value.to_string()), None, None),
                Reply::Child(id) => (None, Some(id), None),
                Reply::Memories(ids) => (None, None, Some(serde_json::to_string(&ids)?)),
            };
            db.execute(
                "INSERT INTO tool_calls(task_id,call_id,output,response,child_id,memory_ids)
                VALUES(?1,?2,?3,?4,?5,?6)",
                params![actor.id, call_id, output, response, child, ids],
            )?;
            event(db, &actor.id, "tool", detail)?;
            if child.is_some() {
                transition(db, &actor.id, Status::Waiting, None, "等待子任务")?;
                Ok(Step::Waiting)
            } else {
                Ok(Step::Continue)
            }
        })
    }
}
