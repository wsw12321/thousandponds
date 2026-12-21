use crate::*;
use rusqlite::{OptionalExtension, Params, Row};

pub(crate) fn list<T>(
    db: &Connection,
    sql: &str,
    params: impl Params,
    map: fn(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    Ok(db
        .prepare(sql)?
        .query_map(params, map)?
        .collect::<rusqlite::Result<_>>()?)
}

// Map only public columns by name so adding a runtime-only column cannot expose it.
macro_rules! row_model {
    ($ty:ident { $($field:ident),+ }) => {
        impl $ty {
            pub(crate) fn read(r:&Row<'_>)->rusqlite::Result<Self>{
                Ok(Self { $($field:r.get(stringify!($field))?),+ })
            }
        }
    }
}
row_model!(Assistant {
    id,
    root_id,
    parent_id,
    creator_id,
    name,
    deletable,
    service_id,
    created_at,
    deleted_at
});
row_model!(Service {
    provider_id,
    protocol,
    id,
    root_id,
    url,
    model,
    allow_delegation,
    configured,
    created_at
});
row_model!(Session {
    id,
    assistant_id,
    service_id,
    created_at
});
row_model!(Task {
    id,
    root_id,
    assistant_id,
    initiator_id,
    parent_id,
    session_id,
    service_id,
    backend,
    phase,
    project,
    autonomous,
    codex_mode,
    assistant_interaction,
    prompt,
    status,
    result,
    created_at,
    updated_at
});
row_model!(Memory {
    id,
    assistant_id,
    task_id,
    body,
    state,
    created_at,
    confirmed_at
});
row_model!(Event {
    seq,
    task_id,
    assistant_id,
    kind,
    detail,
    created_at
});

pub(crate) fn assistant(db: &Connection, id: &str) -> Result<Assistant> {
    db.query_row(
        "SELECT * FROM assistants WHERE id=?1 AND deleted_at IS NULL",
        [id],
        Assistant::read,
    )
    .optional()?
    .ok_or(Error::Invalid("助手不存在或已删除"))
}

pub(crate) fn task(db: &Connection, id: &str) -> Result<Task> {
    db.query_row("SELECT * FROM tasks WHERE id=?1", [id], Task::read)
        .optional()?
        .ok_or(Error::Invalid("任务不存在"))
}

pub(crate) fn leased(db: &Connection, lease: &Lease) -> Result<Task> {
    db.query_row(
        "SELECT * FROM tasks WHERE id=?1 AND token=?2 AND status='running'",
        [&lease.task.id, &lease.token],
        Task::read,
    )
    .optional()?
    .ok_or(Error::Stale)
}

pub(crate) fn service(db: &Connection, id: &str) -> Result<RuntimeService> {
    db.query_row("SELECT * FROM active_services WHERE id=?1", [id], |r| {
        Ok(RuntimeService {
            service: Service::read(r)?,
            credential_ref: r.get("credential_ref")?,
        })
    })
    .optional()?
    .ok_or(Error::Invalid("服务配置不可用"))
}

fn check_channel(channel: &str) -> Result<()> {
    require(
        matches!(channel, "stable" | "preview"),
        "请选择正式版或预览版。",
    )
}

impl Store {
    pub fn trusted_projects(&self) -> Result<Vec<TrustedProject>> {
        list(
            &self.connect()?,
            "SELECT id,path,identity FROM desktop_project_trust ORDER BY rowid",
            [],
            |row| {
                Ok(TrustedProject {
                    id: row.get(0)?,
                    path: row.get(1)?,
                    identity: row.get(2)?,
                })
            },
        )
    }

    /// Only the trusted host supplies resolved paths and file identities.
    /// A multi-folder confirmation is a single atomic decision.
    pub fn trust_projects(&self, projects: &[(&Path, &str)]) -> Result<()> {
        self.write(|db| {
            for (path, identity) in projects {
                require(path.is_absolute() && !identity.is_empty(), "无效的项目目录")?;
                db.execute(
                    "INSERT INTO desktop_project_trust(id,path,identity) VALUES(?1,?2,?3)
                     ON CONFLICT(path) DO UPDATE SET id=excluded.id,identity=excluded.identity
                     WHERE identity<>excluded.identity",
                    (
                        id(),
                        path.to_str().ok_or(Error::Invalid("无法表示项目路径"))?,
                        identity,
                    ),
                )?;
            }
            Ok(())
        })
    }

    pub fn revoke_project_trust(&self, id: &str) -> Result<()> {
        self.write(|db| {
            require(
                db.execute("DELETE FROM desktop_project_trust WHERE id=?1", [id])? == 1,
                "目录信任已变更，请刷新后重试。",
            )
        })
    }

    pub fn codex_source(&self) -> Result<CodexSource> {
        Ok(self
            .connect()?
            .query_row("SELECT source FROM desktop_codex WHERE id=1", [], |row| {
                row.get(0)
            })
            .optional()?
            .unwrap_or(CodexSource::Bundled))
    }

    pub fn set_codex_source(&self, source: CodexSource) -> Result<()> {
        self.write(|db| {
            db.execute(
                "INSERT INTO desktop_codex(id,source) VALUES(1,?1)
                 ON CONFLICT(id) DO UPDATE SET source=excluded.source",
                [source],
            )?;
            Ok(())
        })
    }

    pub fn update_channel(&self) -> Result<String> {
        let channel: String = self
            .connect()?
            .query_row(
                "SELECT channel FROM desktop_updates WHERE id=1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_else(|| "stable".into());
        check_channel(&channel)?;
        Ok(channel)
    }

    pub fn set_update_channel(&self, channel: &str) -> Result<()> {
        check_channel(channel)?;
        self.write(|db| {
            db.execute(
                "INSERT INTO desktop_updates(id,channel) VALUES(1,?1)
                 ON CONFLICT(id) DO UPDATE SET channel=excluded.channel",
                [channel],
            )?;
            Ok(())
        })
    }

    /// Interrupted tasks remain durable and require a separate manual retry.
    pub fn has_active_tasks(&self) -> Result<bool> {
        Ok(self.connect()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE status IN ('queued','running','waiting'))",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let mut db = self.connect()?;
        let tx = db.transaction()?;
        let snapshot = Snapshot {
            providers: list(
                &tx,
                "SELECT * FROM providers ORDER BY rowid",
                [],
                Provider::read,
            )?,
            assistants: list(
                &tx,
                "SELECT * FROM assistants ORDER BY rowid",
                [],
                Assistant::read,
            )?,
            services: list(
                &tx,
                "SELECT * FROM active_services ORDER BY created_at,id",
                [],
                Service::read,
            )?,
            sessions: list(
                &tx,
                "SELECT * FROM sessions ORDER BY created_at,rowid",
                [],
                Session::read,
            )?,
            tasks: list(&tx, "SELECT * FROM tasks ORDER BY rowid", [], Task::read)?,
            memories: list(
                &tx,
                "SELECT * FROM memories ORDER BY rowid",
                [],
                Memory::read,
            )?,
            events: list(
                &tx,
                "SELECT events.*, tasks.assistant_id FROM events JOIN tasks ON tasks.id=events.task_id ORDER BY seq",
                [],
                Event::read,
            )?,
        };
        tx.commit()?;
        Ok(snapshot)
    }
}
