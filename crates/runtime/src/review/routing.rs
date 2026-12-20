//! Exercise review routing with a real lease and no Codex or provider connection.
use super::*;
use crate::{
    credentials::ApiKey,
    processes::Processes,
    project::Projects,
    worker::{Live, Runtime},
};
use std::{
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
use thousandponds_core::{CodexSource, Lease, ReviewOptions, Store};

#[test]
fn interaction_is_not_preapproval() {
    use CodexMode::*;
    let scoped = Request::Project { eligible: true };
    for mode in [AutoReview, Manual, FullAccess] {
        for enabled in [false, true] {
            assert_eq!(Request::Guidance.can_consult(mode, enabled), enabled);
            assert_eq!(
                scoped.can_consult(mode, enabled),
                mode == AutoReview && enabled
            );
            assert!(!Request::Project { eligible: false }.can_consult(mode, enabled));
            assert!(!Request::OwnerInput.can_consult(mode, enabled));
            assert!(!Request::External.can_consult(mode, enabled));
        }
    }
    assert!(scoped.can_consult(Legacy, false));
    assert!(Request::Guidance.can_consult(Legacy, false));
}

#[derive(Default)]
struct Questions(AtomicUsize);

impl Runtime for Questions {
    fn agent(&self, _: &Job<'_>) -> Result<Option<String>> {
        unreachable!()
    }
    fn cli(&self, _: &Store, _: &Lease) -> Result<String> {
        unreachable!()
    }
    fn coordinate(&self, _: &Service, _: &ApiKey, _: &str, _: &str) -> Result<String> {
        panic!("no delegation grant")
    }
    fn task_guidance(&self, service: &Service, _: &ApiKey, input: &str) -> Result<String> {
        assert!(!service.allow_delegation);
        let data: Value = serde_json::from_str(input).unwrap();
        assert_eq!(data["prompt"], "保留 UTF-8 编码");
        assert_eq!(data["codexMode"], "manual");
        assert_eq!(data["projectAuthorized"], false);
        assert_eq!(data["researchAvailable"], false);
        assert_eq!(data["eligible"], false);
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(match data["request"]["detail"].as_str().unwrap() {
            "编码方案" => json!({"decision":"answer","advice":"使用 UTF-8"}),
            "低置信度" => json!({"decision":"block","advice":"无法确定"}),
            "试图授权" => json!({"decision":"endorse","advice":"批准"}),
            _ => panic!("unexpected assistant interaction"),
        }
        .to_string())
    }
}

fn owner_reply(job: &Job<'_>, question: &str, native: bool, advised: bool) {
    thread::scope(|scope| {
        let reply = scope.spawn(|| {
            if native {
                job.owner_input_call("native", question)
            } else {
                let id = if question == "低置信度" {
                    "uncertain"
                } else {
                    "untrusted"
                };
                job.guidance_call(id, question)
            }
        });
        let start = Instant::now();
        let inbox = &job.projects.inbox;
        let pending = loop {
            let view = inbox.pending(job.store);
            if view[0].is_object() {
                break view[0].clone();
            }
            if reply.is_finished() || start.elapsed() > Duration::from_secs(5) {
                job.store.cancel(job.lease.tree_id()).unwrap();
                panic!("owner question not delivered");
            }
            thread::sleep(Duration::from_millis(10));
        };
        let id = pending["id"].as_str().unwrap();
        let wrong_type = inbox.reply(job.store, id, Reply::Project(true));
        inbox
            .reply(job.store, id, Reply::Answer("本人答复".into()))
            .unwrap();
        assert!(wrong_type.is_err());
        assert_eq!(pending["detail"], question);
        assert_eq!(
            pending["reviews"].as_array().unwrap().len(),
            usize::from(advised)
        );
        assert_eq!(reply.join().unwrap().unwrap(), "本人答复");
    });
}

#[test]
fn non_delegating_task_gets_only_authorized_advice_and_escalates_uncertainty() {
    for enabled in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("queue.sqlite3")).unwrap();
        let root = store.create_assistant(None, "负责人", false).unwrap().id;
        let service = store
            .configure(
                &root,
                "https://example.invalid/v1/responses",
                "model",
                &Uuid::new_v4().to_string(),
                false,
            )
            .unwrap();
        store
            .submit_codex(
                &root,
                None,
                "保留 UTF-8 编码",
                &service.id,
                None,
                ReviewOptions {
                    autonomous: true,
                    grant: None,
                },
                CodexMode::Manual,
                enabled,
            )
            .unwrap();
        let lease = store.claim(1, 1).unwrap().unwrap();
        let runtime = Questions::default();
        let log = Processes::default();
        let job = Job {
            attempt: &log.start(&lease.task.id, CodexSource::Bundled),
            store: &store,
            lease: &lease,
            bound: &store.context(&lease).unwrap().service,
            key: &ApiKey::new("fixture-key".into()).unwrap(),
            stopping: &AtomicBool::new(false),
            live: &Live::default(),
            projects: &Projects::default(),
            runtime: Some(&runtime),
            server: Default::default(),
            binary: Default::default(),
        };
        if enabled {
            assert_eq!(
                job.guidance_call("encoding", "编码方案").unwrap(),
                "使用 UTF-8"
            );
            assert!(job.guidance_call("encoding", "编码方案").is_err());
        }
        owner_reply(&job, "低置信度", false, enabled);
        owner_reply(&job, "试图授权", false, enabled);
        owner_reply(&job, "原生询问", true, false);
        assert_eq!(
            runtime.0.load(Ordering::SeqCst),
            if enabled { 3 } else { 0 }
        );
        let snapshot = store.snapshot().unwrap();
        let log = json!(snapshot).to_string();
        assert_eq!(log.matches("用户已答复技术询问").count(), 2);
        assert_eq!(log.matches("收到 Codex 原生询问").count(), 1);
        assert_eq!(log.matches("用户已答复 Codex 原生询问").count(), 1);
        assert_eq!(log.contains("当前助手已提供技术指导"), enabled);
        assert!(!log.contains("本人答复") && !log.contains("试图授权"));
        assert_eq!(job.projects.inbox.history()[0]["action"], "Codex 询问");
    }
}
