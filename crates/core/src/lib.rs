//! Local single-owner store. Only the trusted host may call owner and runtime APIs.
//! All model actions require a current lease and are authorized inside a write transaction.

mod assistants;
mod context;
mod db;
mod delegation;
mod model;
mod providers;
mod reviews;
mod tasks;
mod tools;

pub use delegation::Decision;
pub use model::*;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::{
    fs::OpenOptions,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub const MAX_ROUNDS: usize = 12;
pub const MAX_BATCH_TASKS: usize = 8;
pub const MAX_RESULT: usize = 65_536;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(&'static str),
    #[error("本次任务执行权已失效")]
    Stale,
    #[error("本地数据库操作失败，请检查磁盘空间或稍后重试")]
    Storage(#[from] rusqlite::Error),
    #[error("无法打开本地数据文件")]
    File(#[from] std::io::Error),
    #[error("本地工具记录格式无效")]
    Format(#[from] serde_json::Error),
}

fn require(condition: bool, reason: &'static str) -> Result<()> {
    if !condition {
        return Err(Error::Invalid(reason));
    }
    Ok(())
}

fn bounded(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && !value.contains('\0') && value.chars().count() <= limit
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn id() -> String {
    Uuid::new_v4().to_string()
}

#[derive(Clone)]
pub struct Store {
    path: PathBuf,
}

impl Store {
    /// The host supplies its private app-data directory. In-memory databases are
    /// intentionally unsupported because each transaction owns a connection.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        require(
            !path.as_os_str().is_empty() && path != Path::new(":memory:"),
            "需要本地数据库文件",
        )?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if let Err(e) = options.open(path)
            && e.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(e.into());
        }
        let path = std::path::absolute(path)?;
        let file = path
            .file_name()
            .ok_or(Error::Invalid("需要本地数据库文件"))?;
        let directory = path
            .parent()
            .ok_or(Error::Invalid("需要本地数据目录"))?
            .canonicalize()?;
        let path = directory.join(file);
        require(
            path.symlink_metadata()?.is_file(),
            "数据库必须为本机普通文件，不能使用符号链接",
        )?;
        let store = Self { path };
        let mut db = store.connect()?;
        let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        require(mode == "wal", "此目录不支持 SQLite WAL，请使用本机存储")?;
        // SQLite's table replacement procedure (lang_altertable.html §8).
        // This bootstrap connection is private to open(). Check every reference
        // before commit. All runtime connections enforce FKs from the start.
        let migrate = db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))? < 2;
        if migrate {
            db.pragma_update(None, "foreign_keys", false)?;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |r| r.get(0))?;
        match version {
            0 => tx.execute_batch(include_str!("schema.sql"))?,
            1..=5 => (),
            _ => return Err(Error::Invalid("本地数据版本不兼容，请更新应用")),
        }
        if version < 2 {
            tx.execute_batch(include_str!("sessions_v2.sql"))?;
        }
        if version < 3 {
            tx.execute_batch(include_str!("projects_v3.sql"))?;
        }
        if version < 4 {
            tx.execute_batch(include_str!("reviews_v4.sql"))?;
        }
        if version < 5 {
            tx.execute_batch(include_str!("codex_v5.sql"))?;
        }
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS desktop_updates (
                 id INTEGER PRIMARY KEY CHECK(id=1),
                 channel TEXT NOT NULL CHECK(channel IN ('stable','preview'))
             ) STRICT;",
        )?;
        // Store only the owner-selected source, never a program path or arguments.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS desktop_codex (
                 id INTEGER PRIMARY KEY CHECK(id=1),
                 source TEXT NOT NULL CHECK(source IN ('bundled','local'))
             ) STRICT;",
        )?;
        // Local owner config only. Existing selections, tasks and grants do
        // not imply trust and never populate this table.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS desktop_project_trust (
                 id TEXT PRIMARY KEY,
                 path TEXT NOT NULL UNIQUE,
                 identity TEXT NOT NULL
             ) STRICT;",
        )?;
        tx.execute_batch(include_str!("providers.sql"))?;
        // Keep v1 single-child records untouched. For a batch, child_id
        // identifies the first task and this table stores the whole ordered set.
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS delegation_members (
                task_id TEXT NOT NULL,
                call_id TEXT NOT NULL,
                position INTEGER NOT NULL CHECK(position>=0),
                child_id TEXT NOT NULL UNIQUE REFERENCES tasks,
                PRIMARY KEY(task_id,call_id,position),
                FOREIGN KEY(task_id,call_id) REFERENCES tool_calls(task_id,call_id)
             ) STRICT;",
        )?;
        if version < 5 {
            require(
                !tx.prepare("PRAGMA foreign_key_check")?.exists([])?,
                "本地会话关联不一致，升级已回滚",
            )?;
        }
        tx.commit()?;
        Ok(store)
    }

    fn connect(&self) -> Result<Connection> {
        let db = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA foreign_keys=ON; PRAGMA synchronous=FULL;
                          PRAGMA secure_delete=ON; PRAGMA trusted_schema=OFF;",
        )?;
        Ok(db)
    }

    fn write<T>(
        &self,
        action: impl FnOnce(&mut rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let mut db = self.connect()?;
        let mut tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = action(&mut tx)?;
        tx.commit()?;
        Ok(value)
    }
}
