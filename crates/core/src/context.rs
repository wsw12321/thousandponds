use crate::{
    db::{assistant, leased, list, service, task},
    *,
};
use rusqlite::params;
use serde_json::{Value, json};

pub(crate) fn add(
    db: &Connection,
    owner: &str,
    source: Option<&str>,
    body: &str,
) -> Result<Memory> {
    require(bounded(body, 2000), "记忆正文需为 1 至 2000 个字符")?;
    assistant(db, owner)?;
    let (state, confirmed) = if source.is_some() {
        (MemoryState::Pending, None)
    } else {
        (MemoryState::Retained, Some(now()))
    };
    Ok(db.query_row(
        "INSERT INTO memories(id,assistant_id,task_id,body,state,created_at,confirmed_at)
        VALUES(?1,?2,?3,?4,?5,?6,?7) RETURNING *",
        params![id(), owner, source, body, state, now(), confirmed],
        Memory::read,
    )?)
}

pub(crate) fn search(db: &Connection, owner: &str, query: &str) -> Result<Vec<String>> {
    require(bounded(query, 128), "检索词需为 1 至 128 个字符")?;
    list(
        db,
        "SELECT id FROM memories WHERE assistant_id=?1 AND state='retained'
            AND instr(lower(body),lower(?2))>0 ORDER BY rowid DESC LIMIT 5",
        [owner, query.trim()],
        |r| r.get(0),
    )
}

// Keep literal recall bounded. Exact prompts are tried first. For a question
// also try its words and adjacent pairs of Han characters, without sending
// the user's entire library to a search service.
fn recall(db: &Connection, owner: &str, prompt: &str) -> Result<Vec<Memory>> {
    let mut terms = vec![];
    if prompt.trim().chars().count() <= 128 {
        terms.push(prompt.trim().to_owned());
    }
    for word in prompt
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
    {
        if terms.len() >= 12 {
            break;
        }
        let chars: Vec<_> = word.chars().take(129).collect();
        if (2..=128).contains(&chars.len()) {
            terms.push(word.to_owned());
        }
        for pair in chars.windows(2) {
            if terms.len() >= 12 {
                break;
            }
            if pair.iter().all(|c| ('一'..='鿿').contains(c)) {
                terms.push(pair.iter().collect());
            }
        }
    }
    list(
        db,
        "SELECT * FROM memories WHERE assistant_id=?1 AND state='retained'
            AND EXISTS(SELECT 1 FROM json_each(?2) WHERE instr(lower(body),lower(value))>0)
            ORDER BY instr(lower(body),lower(?3))>0 DESC,rowid DESC LIMIT 5",
        params![
            owner,
            serde_json::to_string(&terms)?,
            (prompt.trim().chars().count() <= 128).then_some(prompt.trim())
        ],
        Memory::read,
    )
}

pub(crate) fn report(task: &Task) -> Value {
    json!({"taskId":task.id,"status":task.status,"result":task.result})
}

fn history(db: &Connection, current: &Task) -> Result<(Vec<Value>, usize)> {
    let mut items = vec![];
    if let Some(session) = &current.session_id {
        let recent = list(
            db,
            "SELECT substr(prompt,1,4096),substr(result,1,4096) FROM tasks
            WHERE session_id=?1 AND assistant_id=?2 AND service_id=?3 AND status='succeeded'
            ORDER BY rowid DESC LIMIT 6",
            params![session, current.assistant_id, current.service_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )?;
        for (q, a) in recent.into_iter().rev() {
            items.push(json!({"role":"user","content":q}));
            items.push(json!({"role":"assistant","content":a}));
        }
    }
    items.push(json!({"role":"user","content":current.prompt}));
    let mut stmt = db.prepare("SELECT * FROM tool_calls WHERE task_id=?1 ORDER BY rowid")?;
    let mut rows = stmt.query([&current.id])?;
    let mut round = 0;
    while let Some(row) = rows.next()? {
        let raw: String = row.get("output")?;
        items.extend(serde_json::from_str::<Vec<Value>>(&raw)?);
        let call_id: String = row.get("call_id")?;
        let response = if let Some(ids) = row.get::<_, Option<String>>("memory_ids")? {
            let hits = list(
                db,
                "SELECT id,body FROM memories WHERE assistant_id=?1 AND state='retained'
                AND id IN (SELECT value FROM json_each(?2)) ORDER BY rowid DESC",
                params![current.assistant_id, ids],
                |r| Ok(json!({"id":r.get::<_,String>(0)?,"body":r.get::<_,String>(1)?})),
            )?;
            json!({"memories":hits}).to_string()
        } else if let Some(child) = row.get::<_, Option<String>>("child_id")? {
            // Keep the v1 single-delegation shape. For a batch, resolve the
            // immutable child results in assignment order, not completion order.
            let members = list(
                db,
                "SELECT t.* FROM delegation_members m JOIN tasks t ON t.id=m.child_id
                 WHERE m.task_id=?1 AND m.call_id=?2 AND t.parent_id=?1 ORDER BY m.position",
                [&current.id, &call_id],
                |r| {
                    let child = Task::read(r)?;
                    let mut result = report(&child);
                    result["assistantId"] = Value::String(child.assistant_id);
                    Ok(result)
                },
            )?;
            if members.is_empty() {
                report(&task(db, &child)?).to_string()
            } else {
                json!({"tasks":members}).to_string()
            }
        } else {
            row.get("response")?
        };
        items.push(json!({"type":"function_call_output","call_id":call_id,"output":response}));
        round += 1;
    }
    Ok((items, round))
}

impl Store {
    pub fn add_memory(&self, assistant_id: &str, body: &str) -> Result<Memory> {
        self.write(|db| add(db, assistant_id, None, body))
    }

    pub fn review_memory(&self, id: &str, state: MemoryState) -> Result<()> {
        require(state != MemoryState::Pending, "请选择保留或弃用")?;
        self.write(|db| {
            let changed = db.execute(
                "UPDATE memories SET state=?1,
                confirmed_at=CASE WHEN ?1='retained' THEN ?2 ELSE confirmed_at END
                WHERE id=?3 AND assistant_id IN (SELECT id FROM assistants WHERE deleted_at IS NULL)",
                params![state, now(), id],
            )?;
            require(changed == 1, "记忆不存在或助手已删除")
        })
    }

    pub fn delete_memory(&self, id: &str) -> Result<()> {
        self.write(|db| {
            require(
                db.execute("DELETE FROM memories WHERE id=?1", [id])? == 1,
                "记忆不存在",
            )
        })
    }

    pub fn context(&self, lease: &Lease) -> Result<Context> {
        let mut db = self.connect()?;
        let tx = db.transaction()?;
        let current = leased(&tx, lease)?;
        let sid = current
            .service_id
            .as_deref()
            .ok_or(Error::Invalid("本机工具不读取会话和记忆"))?;
        let service = service(&tx, sid)?;
        let (history, round) = history(&tx, &current)?;
        let memories = recall(&tx, &current.assistant_id, &current.prompt)?;
        tx.commit()?;
        Ok(Context {
            service,
            history,
            memories,
            round,
        })
    }
}
