//! Desktop-only Codex attempts. Never collect arguments, paths, environment,
//! prompts, stdout, stderr or provider error strings. No on-disk process log.
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};
use thousandponds_core::CodexSource;

const FINISHED: usize = 64;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Starting,
    Running,
    Succeeded,
    Waiting,
    Failed,
    Interrupted,
    Cancelled,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    id: u64,
    task_id: String,
    source: CodexSource,
    status: Status,
    started_at: u64,
    ended_at: Option<u64>,
    pid: Option<u32>,
    exit_code: Option<i32>,
    reason: Option<&'static str>,
}

#[derive(Default)]
struct Log {
    next: u64,
    active: Vec<Record>,
    finished: VecDeque<Record>,
}

#[derive(Clone, Default)]
pub(crate) struct Processes(Arc<Mutex<Log>>);

// One task can suspend, resume and retry. PID and task ID are not unique.
pub(crate) struct Attempt<'a> {
    log: &'a Processes,
    id: u64,
    pub source: CodexSource,
}

impl Processes {
    pub fn start(&self, task_id: &str, source: CodexSource) -> Attempt<'_> {
        let mut log = self.0.lock().unwrap_or_else(|e| e.into_inner());
        log.next += 1;
        let id = log.next;
        log.active.push(Record {
            id,
            task_id: task_id.into(),
            source,
            status: Status::Starting,
            started_at: now(),
            ended_at: None,
            pid: None,
            exit_code: None,
            reason: None,
        });
        Attempt {
            log: self,
            id,
            source,
        }
    }

    pub fn snapshot(&self) -> serde_json::Value {
        let log = self.0.lock().unwrap_or_else(|e| e.into_inner());
        serde_json::json!(
            log.active
                .iter()
                .rev()
                .chain(&log.finished)
                .collect::<Vec<_>>()
        )
    }
}

impl Attempt<'_> {
    fn update(&self, f: impl FnOnce(&mut Record)) {
        let mut log = self.log.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(row) = log.active.iter_mut().find(|r| r.id == self.id) {
            f(row);
        }
    }

    pub fn spawned(&self, pid: Option<u32>) {
        self.update(|r| {
            r.pid = pid;
            r.started_at = now();
            r.status = Status::Running;
        });
    }

    pub fn exited(&self, code: Option<i32>) {
        self.update(|r| r.exit_code = code);
    }

    pub fn finish(&self, status: Status, reason: &'static str) {
        let mut log = self.log.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(index) = log.active.iter().position(|r| r.id == self.id) else {
            return;
        };
        let mut row = log.active.remove(index);
        row.status = status;
        row.ended_at = Some(now().max(row.started_at));
        row.reason = Some(reason);
        log.finished.push_front(row);
        log.finished.truncate(FINISHED);
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        // A worker panic must not leave a permanently active process badge.
        self.finish(Status::Interrupted, "执行线程异常中断，未能确认进程状态");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completed_records_are_bounded_independently_of_live_attempts() {
        let log = Processes::default();
        let first = log.start("task", CodexSource::Local);
        first.spawned(Some(42));
        for _ in 0..FINISHED + 10 {
            let run = log.start("task", CodexSource::Bundled);
            run.finish(Status::Succeeded, "完成");
        }
        let rows = log.snapshot();
        assert_eq!(rows.as_array().unwrap().len(), FINISHED + 1);
        assert_eq!(rows[0]["status"], "running");
        first.exited(Some(7));
        first.finish(Status::Failed, "异常退出");
        drop(first);
        let rows = log.snapshot();
        assert_eq!(rows.as_array().unwrap().len(), FINISHED);
        assert_eq!(rows[0]["pid"], 42);
        assert_eq!(rows[0]["source"], "local");
        assert_eq!(rows[0]["exitCode"], 7);
        assert_eq!(rows[0]["status"], "failed");
        assert!(rows[0]["endedAt"].is_number());
        drop(log.start("task", CodexSource::Bundled));
        assert_eq!(log.snapshot()[0]["status"], "interrupted");
    }
}
