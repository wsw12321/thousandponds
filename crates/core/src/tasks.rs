use crate::{
    db::{assistant, leased, list, task},
    *,
};
use rusqlite::{OptionalExtension, params};

pub(crate) fn event(db: &Connection, task_id: &str, kind: &str, detail: &str) -> Result<()> {
    db.execute(
        "INSERT INTO events(task_id,kind,detail,created_at) VALUES(?1,?2,?3,?4)",
        params![task_id, kind, detail, now()],
    )?;
    Ok(())
}

fn new_session(db: &Connection, assistant_id: &str, sid: &str) -> Result<String> {
    let session = id();
    db.execute(
        "INSERT INTO sessions(id,assistant_id,service_id,created_at) VALUES(?1,?2,?3,?4)",
        params![session, assistant_id, sid, now()],
    )?;
    Ok(session)
}

pub(crate) enum Origin<'a> {
    Owner {
        session: &'a str,
        options: ReviewOptions<'a>,
        codex: Option<(CodexMode, bool)>,
    },
    Assignment(&'a Task),
    Cli(Backend),
}

pub(crate) fn enqueue(
    db: &Connection,
    owner: &Assistant,
    origin: Origin<'_>,
    prompt: &str,
    phase: Phase,
) -> Result<Task> {
    require(bounded(prompt, 16384), "任务内容需为 1 至 16384 个字符")?;
    let (backend, session, parent, grant, autonomous, codex) = match origin {
        Origin::Owner {
            session,
            options,
            codex,
        } => (
            Backend::Responses,
            Some(session),
            None,
            options.grant,
            options.autonomous,
            codex,
        ),
        Origin::Assignment(parent) => (
            Backend::Responses,
            None,
            Some(parent),
            None,
            parent.autonomous,
            Some((parent.codex_mode, parent.assistant_interaction)),
        ),
        Origin::Cli(backend) => (backend, None, None, None, false, None),
    };
    let (mode, interaction) = codex.unwrap_or((CodexMode::Legacy, false));
    let tid = id();
    let tree_id = if let Some(parent) = parent {
        let tree: String =
            db.query_row("SELECT tree_id FROM tasks WHERE id=?1", [&parent.id], |r| {
                r.get(0)
            })?;
        let count: i64 = db.query_row(
            "SELECT count(*) FROM tasks WHERE tree_id=?1",
            [&tree],
            |r| r.get(0),
        )?;
        require(count < 32, "单棵任务树上限为 32 项")?;
        tree
    } else {
        tid.clone()
    };
    let sid = owner
        .service_id
        .as_deref()
        .filter(|_| backend == Backend::Responses);
    let assignment;
    let session = if let Some(parent) = parent {
        require(sid == parent.service_id.as_deref(), "分派服务与上级不一致")?;
        assignment = new_session(
            db,
            &owner.id,
            sid.ok_or(Error::Invalid("下级没有模型服务"))?,
        )?;
        Some(assignment.as_str())
    } else {
        session
    };
    db.execute(
        "INSERT INTO tasks(id,root_id,assistant_id,initiator_id,parent_id,tree_id,session_id,
        service_id,backend,prompt,status,created_at,updated_at,phase,project,autonomous,
        codex_mode,assistant_interaction)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,'queued',?11,?11,?12,?13,?14,?15,?16)",
        params![
            tid,
            owner.root_id,
            owner.id,
            parent.map(|t| &t.assistant_id),
            parent.map(|t| &t.id),
            tree_id,
            session,
            sid,
            backend,
            prompt,
            now(),
            phase,
            parent.map_or(grant.is_some(), |task| task.project),
            autonomous,
            mode,
            interaction
        ],
    )?;
    if let Some(grant) = grant {
        db.execute(
            "INSERT INTO project_grants(tree_id,assistant_id,service_id,grant_id) VALUES(?1,?2,?3,?4)",
            params![tid, owner.id, sid, grant],
        )?;
    }
    event(db, &tid, "queued", "任务已排队")?;
    let label = match mode {
        CodexMode::AutoReview => Some("自动审核"),
        CodexMode::Manual => Some("手动审批"),
        CodexMode::FullAccess => Some("Full Access（取消 Codex 文件和网络沙箱）"),
        CodexMode::Legacy => None,
    };
    if let Some(label) = label {
        let guidance = if interaction {
            "允许助手进行交互"
        } else {
            "交互直接交给用户"
        };
        event(db, &tid, "review", &format!("Codex · {label} · {guidance}"))?;
    } else if autonomous {
        event(db, &tid, "review", "技术询问由助手自主研判，项目权限不变")?;
    }
    task(db, &tid)
}

// The caller holds an immediate transaction and has validated the prior state.
// Any transition out of running revokes the token, including suspension.
pub(crate) fn transition(
    db: &Connection,
    tid: &str,
    status: Status,
    result: Option<&str>,
    detail: &str,
) -> Result<()> {
    reviews::expire(db, tid)?;
    db.execute(
        "UPDATE tasks SET status=?1,result=?2,token=NULL,updated_at=?3 WHERE id=?4",
        params![status, result, now(), tid],
    )?;
    event(db, tid, status.as_str(), detail)
}

fn wake(db: &Connection, child: &Task) -> Result<()> {
    if let Some(parent) = &child.parent_id {
        // A parent suspends on one call at a time. Only its last terminal child
        // may resume it. Interrupted siblings still need an explicit retry/cancel.
        let pending: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM unfinished WHERE parent_id=?1)",
            [parent],
            |row| row.get(0),
        )?;
        if pending {
            return Ok(());
        }
        let changed = db.execute(
            "UPDATE tasks SET status='queued',updated_at=?1 WHERE id=?2 AND status='waiting'
            AND (phase='summarizing' OR EXISTS (SELECT 1 FROM tool_calls WHERE task_id=?2 AND child_id=?3)
              OR EXISTS (SELECT 1 FROM delegation_members WHERE task_id=?2 AND child_id=?3))",
            params![now(), parent, child.id],
        )?;
        require(changed == 1, "父任务等待状态不一致")?;
        event(db, parent, "resumed", "子任务已结束，等待继续处理")?;
    }
    Ok(())
}

// Validate the current execution token and the complete queued identity, then
// resolve only the grant attached to this exact owner submission. The marker
// and grant must agree even when a row is missing. An invalid binding cannot
// be mistaken for the default, unprivileged chat mode.
pub(crate) fn project_grant(db: &Connection, lease: &Lease) -> Result<Option<String>> {
    let actor = leased(db, lease)?;
    if actor != lease.task {
        return Err(Error::Stale);
    }
    db.query_row(
        "SELECT g.grant_id FROM tasks t
         JOIN tasks top ON top.id=t.tree_id AND top.parent_id IS NULL
         LEFT JOIN project_grants g ON g.tree_id=top.id
         WHERE t.id=?1 AND t.tree_id=?2 AND top.project=t.project AND top.autonomous=t.autonomous
           AND top.codex_mode=t.codex_mode AND top.assistant_interaction=t.assistant_interaction
           AND ((t.project=0 AND g.tree_id IS NULL)
             OR (t.project=1 AND g.assistant_id=top.assistant_id
               AND g.service_id=top.service_id AND t.service_id=top.service_id
               AND t.root_id=top.root_id
               AND EXISTS(SELECT 1 FROM active_services
                          WHERE id=g.service_id AND root_id=t.root_id AND configured=1)
               AND NOT EXISTS (
                 SELECT 1 FROM unfinished u LEFT JOIN assistants a ON a.id=u.assistant_id
                 WHERE u.tree_id=top.id AND (u.project<>1 OR u.root_id<>top.root_id
                   OR u.codex_mode<>top.codex_mode OR u.assistant_interaction<>top.assistant_interaction
                   OR u.service_id IS NOT g.service_id OR a.service_id IS NOT g.service_id
                   OR a.deleted_at IS NOT NULL))))",
        [&actor.id, &lease.tree_id],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(Error::Invalid("项目授权与任务或服务不一致，请重新选择项目"))
}

#[derive(Default)]
struct Submission<'a> {
    expected: Option<&'a str>,
    allow_queue: bool,
    recursive: Option<bool>,
    options: ReviewOptions<'a>,
    codex: Option<(CodexMode, bool)>,
}

impl Store {
    pub fn submit(
        &self,
        assistant_id: &str,
        session_id: Option<&str>,
        prompt: &str,
    ) -> Result<Task> {
        self.submit_inner(assistant_id, session_id, prompt, Submission::default())
    }

    /// Check the version displayed at confirmation inside the same transaction
    /// as session creation. A concurrent reconfiguration cannot redirect the prompt.
    pub fn submit_authorized(
        &self,
        assistant_id: &str,
        session_id: Option<&str>,
        prompt: &str,
        service_id: &str,
    ) -> Result<Task> {
        self.submit_inner(
            assistant_id,
            session_id,
            prompt,
            Submission {
                expected: Some(service_id),
                ..Submission::default()
            },
        )
    }

    /// Queue a follow-up on the selected service version. Its context is built
    /// when claimed, so it sees the completed answers of earlier turns.
    pub fn submit_queued(
        &self,
        assistant_id: &str,
        session_id: Option<&str>,
        prompt: &str,
        service_id: &str,
    ) -> Result<Task> {
        self.submit_with_mode(assistant_id, session_id, prompt, service_id, None)
    }

    /// Only the first owner message selects the mode. Further messages inherit
    /// it, including when sent directly to a delegated conversation.
    pub fn submit_with_mode(
        &self,
        assistant_id: &str,
        session_id: Option<&str>,
        prompt: &str,
        service_id: &str,
        recursive: Option<bool>,
    ) -> Result<Task> {
        self.submit_reviewed(
            assistant_id,
            session_id,
            prompt,
            service_id,
            recursive,
            ReviewOptions::default(),
        )
    }

    /// The trusted host has registered a one-tree authorization in memory.
    /// Never accept a project path or scope from a tool or a previous turn.
    pub fn submit_project(
        &self,
        assistant_id: &str,
        session_id: Option<&str>,
        prompt: &str,
        service_id: &str,
        recursive: Option<bool>,
        grant: &str,
    ) -> Result<Task> {
        self.submit_reviewed(
            assistant_id,
            session_id,
            prompt,
            service_id,
            recursive,
            ReviewOptions {
                grant: Some(grant),
                ..ReviewOptions::default()
            },
        )
    }

    /// The owner choice and queue entry commit together. A later message
    /// cannot inherit autonomy or a project grant from session history.
    pub fn submit_reviewed(
        &self,
        assistant_id: &str,
        session_id: Option<&str>,
        prompt: &str,
        service_id: &str,
        recursive: Option<bool>,
        options: ReviewOptions<'_>,
    ) -> Result<Task> {
        self.submit_inner(
            assistant_id,
            session_id,
            prompt,
            Submission {
                expected: Some(service_id),
                allow_queue: true,
                recursive,
                options,
                codex: None,
            },
        )
    }

    /// A trusted host confirms the settings for this owner message only.
    /// No model action or session default can choose the mode of a new tree.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_codex(
        &self,
        assistant_id: &str,
        session_id: Option<&str>,
        prompt: &str,
        service_id: &str,
        recursive: Option<bool>,
        options: ReviewOptions<'_>,
        codex_mode: CodexMode,
        assistant_interaction: bool,
    ) -> Result<Task> {
        require(
            codex_mode != CodexMode::Legacy,
            "请选择有效的 Codex 审批模式",
        )?;
        require(
            codex_mode != CodexMode::FullAccess || options.grant.is_some(),
            "Full Access 需要本次项目授权",
        )?;
        self.submit_inner(
            assistant_id,
            session_id,
            prompt,
            Submission {
                expected: Some(service_id),
                allow_queue: true,
                recursive,
                options,
                codex: Some((codex_mode, assistant_interaction)),
            },
        )
    }

    fn submit_inner(
        &self,
        assistant_id: &str,
        session_id: Option<&str>,
        prompt: &str,
        options: Submission<'_>,
    ) -> Result<Task> {
        let Submission {
            expected,
            allow_queue,
            recursive,
            options,
            codex,
        } = options;
        if let Some(grant) = options.grant {
            require(
                (1..=128).contains(&grant.len())
                    && grant
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
                "项目授权标识无效",
            )?;
        }
        self.write(|db| {
            let owner = assistant(db, assistant_id)?;
            let sid = owner
                .service_id
                .as_deref()
                .ok_or(Error::Invalid("请先配置模型服务"))?;
            require(
                expected.is_none_or(|v| v == sid),
                "模型服务已变更，请重新确认",
            )?;
            let (session, recursive) = if let Some(session) = session_id {
                let allowed: bool = db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM sessions
                    WHERE id=?1 AND assistant_id=?2 AND service_id=?3)",
                    [session, assistant_id, sid],
                    |r| r.get(0),
                )?;
                require(allowed, "会话与当前助手或服务不一致，请新建会话")?;
                if !allow_queue {
                    let busy: bool = db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM unfinished WHERE session_id=?1)",
                        [session],
                        |r| r.get(0),
                    )?;
                    require(!busy, "当前会话还有未结束请求")?;
                }
                let inherited: bool = db.query_row(
                    "SELECT phase<>'standard' FROM tasks WHERE session_id=?1 ORDER BY rowid LIMIT 1",
                    [session], |r| r.get(0),
                )?;
                require(recursive.is_none_or(|mode| mode == inherited), "更换委派模式请新建会话")?;
                (session.to_owned(), inherited)
            } else {
                (new_session(db, assistant_id, sid)?, recursive.unwrap_or(false))
            };
            let phase = if recursive {
                let config = db::service(db, sid)?.service;
                require(config.configured && config.allow_delegation, "用户未授权此服务递归分派")?;
                Phase::Planning
            } else {
                Phase::Standard
            };
            enqueue(db, &owner, Origin::Owner { session: &session, options, codex }, prompt, phase)
        })
    }

    /// Host must register a matching one-use grant before allowing the worker to consume it.
    pub fn submit_cli(&self, assistant_id: &str, backend: Backend, prompt: &str) -> Result<Task> {
        require(backend != Backend::Responses, "请选择本机工具")?;
        self.write(|db| {
            enqueue(
                db,
                &assistant(db, assistant_id)?,
                Origin::Cli(backend),
                prompt,
                Phase::Standard,
            )
        })
    }

    pub fn claim(&self, global_limit: usize, per_root_limit: usize) -> Result<Option<Lease>> {
        let global = global_limit.min(4) as i64;
        let per_root = per_root_limit.min(2) as i64;
        self.write(|db| {
            // FIFO within a session, even across interruption and resumption.
            // Only one-shot CLI tasks run without a session.
            let next: Option<(String, String, String)> = db
                .query_row(
                    "SELECT t.id,t.root_id,t.tree_id FROM tasks t JOIN assistants a ON a.id=t.root_id
                 WHERE t.status='queued' AND (SELECT count(*) FROM tasks WHERE status='running')<?1
                 AND (SELECT count(*) FROM tasks r WHERE r.status='running' AND r.root_id=t.root_id)<?2
                 AND NOT EXISTS (SELECT 1 FROM tasks prev
                    WHERE prev.session_id=t.session_id AND prev.rowid<t.rowid
                    AND prev.status IN ('queued','running','waiting','interrupted'))
                 ORDER BY a.last_turn,t.rowid LIMIT 1",
                    [global, per_root],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((tid, root, tree_id)) = next else { return Ok(None) };
            let token = id();
            db.execute("UPDATE tasks SET status='running',token=?1,updated_at=?2 WHERE id=?3", params![token, now(), tid])?;
            event(db, &tid, "running", "任务开始执行")?;
            db.execute("UPDATE assistants SET last_turn=(SELECT max(seq) FROM events) WHERE id=?1", [root])?;
            Ok(Some(Lease { task: task(db, &tid)?, token, tree_id }))
        })
    }

    pub fn active(&self, lease: &Lease) -> Result<bool> {
        Ok(self.connect()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE id=?1 AND token=?2 AND status='running')",
            [&lease.task.id, &lease.token],
            |r| r.get(0),
        )?)
    }

    /// Resolving an ID never grants filesystem access. The host must also
    /// find and revalidate its matching in-memory capability before use.
    pub fn project_grant(&self, lease: &Lease) -> Result<Option<String>> {
        let mut db = self.connect()?;
        let tx = db.transaction()?;
        project_grant(&tx, lease)
    }

    /// A trusted host supplies a sanitized summary, never file or process
    /// contents. Coordinators may check a grant but cannot report execution.
    pub fn record_project(&self, lease: &Lease, detail: &str) -> Result<()> {
        require(
            bounded(detail, 1024) && !detail.chars().any(char::is_control),
            "项目操作摘要无效",
        )?;
        self.write(|db| {
            require(
                project_grant(db, lease)?.is_some()
                    && matches!(lease.task.phase, Phase::Standard | Phase::Leaf),
                "未授权此任务执行项目操作",
            )?;
            event(db, &lease.task.id, "project", detail)
        })
    }

    pub fn record(&self, lease: &Lease, kind: &str, detail: &str) -> Result<()> {
        require(
            matches!(
                (kind, detail),
                ("model", "正在请求模型服务") | ("cli", "正在调用本机工具")
            ),
            "不允许记录此事件",
        )?;
        self.write(|db| {
            let task = leased(db, lease)?;
            require(
                (kind == "model") == (task.backend == Backend::Responses),
                "事件与任务类型不符",
            )?;
            event(db, &task.id, kind, detail)
        })
    }

    pub fn record_cli(&self, lease: &Lease, version: &str, elapsed_ms: u64) -> Result<()> {
        require(
            !version.is_empty()
                && version.len() <= 20
                && version
                    .split('.')
                    .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
            "工具版本无效",
        )?;
        self.write(|db| {
            let task = leased(db, lease)?;
            require(task.backend != Backend::Responses, "仅限本机工具任务")?;
            event(
                db,
                &task.id,
                "cli_end",
                &format!(
                    "{} · {} · 耗时 {} ms",
                    task.backend.as_str(),
                    version,
                    elapsed_ms
                ),
            )
        })
    }

    pub fn finish(&self, lease: &Lease, success: bool, result: &str) -> Result<()> {
        require(bounded(result, MAX_RESULT), "任务结果为空或过长")?;
        self.write(|db| {
            let current = leased(db, lease)?;
            require(
                !success || current.phase != Phase::Planning,
                "任务尚未完成拆分判断",
            )?;
            // A model cannot promote an incomplete branch to a successful
            // delivery. Propagate partial failure all the way to the root.
            let partial;
            let (status, detail, result) = if !success {
                (Status::Failed, "任务失败", result)
            } else if current.phase == Phase::Summarizing {
                let (done, total): (i64, i64) = db.query_row(
                    "SELECT count(*) FILTER(WHERE status='succeeded'), count(*)
                     FROM tasks WHERE parent_id=?1",
                    [&current.id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                if done == 0 {
                    (
                        Status::Failed,
                        "没有可汇总的成果",
                        "子任务均未成功，请查看各支流的任务记录",
                    )
                } else if done < total {
                    partial = format!("汇总不完整，仅 {done}/{total} 个子任务成功。\n{result}")
                        .chars()
                        .take(MAX_RESULT)
                        .collect::<String>();
                    (Status::Failed, "部分子任务未成功", partial.as_str())
                } else {
                    (Status::Succeeded, "汇总完成", result)
                }
            } else {
                (Status::Succeeded, "任务成功", result)
            };
            transition(db, &current.id, status, Some(result), detail)?;
            wake(db, &current)
        })
    }

    pub fn interrupt(&self, lease: &Lease, reason: &str) -> Result<()> {
        require(bounded(reason, MAX_RESULT), "中断原因无效")?;
        self.write(|db| {
            transition(
                db,
                &leased(db, lease)?.id,
                Status::Interrupted,
                Some(reason),
                "任务中断，请人工处理",
            )
        })
    }

    /// Call once, after taking the process lock and before starting any workers.
    pub fn recover(&self) -> Result<usize> {
        self.write(|db| {
            // Every project capability lives only in the prior process. Fail
            // the whole unfinished tree together, including suspended parents
            // and interrupted leaves, without resuming or blocking follow-ups.
            let expired = list(
                db,
                "SELECT id FROM unfinished WHERE project=1 ORDER BY created_at,id",
                [],
                |r| r.get::<_, String>(0),
            )?;
            for tid in &expired {
                transition(
                    db,
                    tid,
                    Status::Failed,
                    Some("重启后项目授权已失效，请检查已有变更并重新选择项目发送任务"),
                    "项目授权已失效，未继续执行",
                )?;
            }
            let ids = list(
                db,
                "SELECT id FROM tasks WHERE status='running'
                OR (status='queued' AND backend<>'responses') ORDER BY rowid",
                [],
                |r| r.get::<_, String>(0),
            )?;
            for tid in &ids {
                transition(
                    db,
                    tid,
                    Status::Interrupted,
                    Some("程序已重启，请确认任务结果或重新授权"),
                    "重启后不自动重发",
                )?;
            }
            Ok(expired.len() + ids.len())
        })
    }

    pub fn retry(&self, task_id: &str) -> Result<()> {
        self.write(|db| {
            let current = task(db, task_id)?;
            require(
                current.backend == Backend::Responses,
                "本机工具需取消旧任务并重新授权",
            )?;
            require(current.status == Status::Interrupted, "仅能重试中断任务")?;
            transition(db, task_id, Status::Queued, None, "用户已确认重试")
        })
    }

    pub fn cancel(&self, task_id: &str) -> Result<()> {
        self.write(|db| {
            let current = task(db, task_id)?;
            let ids = list(
                db,
                "WITH RECURSIVE branch(id) AS (
                SELECT id FROM unfinished WHERE id=?1
                UNION ALL SELECT t.id FROM unfinished t JOIN branch b ON b.id=t.parent_id)
                SELECT id FROM branch",
                [task_id],
                |r| r.get::<_, String>(0),
            )?;
            require(!ids.is_empty(), "任务已经结束")?;
            for tid in ids {
                transition(db, &tid, Status::Cancelled, None, "用户已取消")?;
            }
            // Only the outermost parent may still be waiting after a subtree cancellation.
            wake(db, &current)
        })
    }
}
