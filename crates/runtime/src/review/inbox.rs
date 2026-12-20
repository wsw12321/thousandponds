//! Owner replies are addressed to a fresh host ID. The model's tool ID
//! never indexes this map. Only a live waiter can receive a decision.
use super::Request;
use crate::{agent::ServerProcess, responses::TurnError, worker::Job};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque, hash_map::Entry},
    sync::{Mutex, mpsc},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use thousandponds_core::{CodexMode, Lease, Store};

const TTL: Duration = Duration::from_secs(600);
const EXPIRED: &str = "待办已失效或已处理，请查看最新任务记录。";
const TIMEOUT: &str = "等待用户处理超过十分钟，待办已失效。";

pub(crate) enum Reply {
    Answer(String),
    Project(bool),
}

impl Reply {
    fn validate(&mut self, request: Request) -> Result<&'static str, String> {
        match (self, request) {
            (Self::Project(approved), Request::Project { .. }) => Ok(if *approved {
                "用户仅批准本次项目操作"
            } else {
                "用户拒绝本次项目操作"
            }),
            (Self::Answer(answer), Request::Guidance | Request::OwnerInput) => {
                if answer.is_empty() {
                    return Ok(if request == Request::OwnerInput {
                        "用户拒绝回答 Codex 原生询问"
                    } else {
                        "用户拒绝回答技术询问"
                    });
                }
                let trimmed = answer.trim();
                if trimmed.is_empty() || trimmed.contains('\0') || trimmed.chars().count() > 2000 {
                    return Err("答复需为 1 到 2000 个字符。".into());
                }
                *answer = trimmed.to_owned();
                Ok(if request == Request::OwnerInput {
                    "用户已答复 Codex 原生询问"
                } else {
                    "用户已答复技术询问"
                })
            }
            _ => Err("答复类型与待办不匹配。".into()),
        }
    }
}

struct Pending {
    request: Request,
    view: Value,
    server: ServerProcess,
    lease: Lease,
    reply: mpsc::Sender<Reply>,
    deadline: Instant,
    expires_at: SystemTime,
}

impl Pending {
    fn active(&self) -> bool {
        !self.expired() && self.server.running()
    }

    // Wall clock accounts for suspend. A clock rollback cannot extend the TTL.
    fn expired(&self) -> bool {
        Instant::now() >= self.deadline || SystemTime::now() >= self.expires_at
    }
}

#[derive(Default)]
pub(crate) struct Inbox {
    requests: Mutex<HashMap<String, Pending>>,
    history: Mutex<VecDeque<Value>>,
}

impl Inbox {
    #[cfg(test)]
    pub(crate) fn stop_fixture(&self, id: &str) {
        self.requests.lock().unwrap()[id].server.stop_fixture();
    }

    pub(crate) fn prune(&self, store: &Store) {
        if let Ok(mut requests) = self.requests.lock() {
            requests.retain(|id, item| {
                if item.expired() {
                    let _ = store.finish_review(&item.lease, id, TIMEOUT);
                    return false;
                }
                matches!(store.active(&item.lease), Ok(true))
            });
        }
    }

    pub(crate) fn pending(&self, store: &Store) -> Value {
        self.prune(store);
        let Ok(requests) = self.requests.lock() else {
            return json!([]);
        };
        let mut items: Vec<_> = requests
            .values()
            .filter(|item| item.active())
            .map(|item| &item.view)
            .collect();
        items.sort_by_key(|item| (item["expiresAt"].as_u64(), item["id"].as_str()));
        json!(items)
    }

    pub(crate) fn history(&self) -> Value {
        self.history
            .lock()
            .map(|h| json!(*h))
            .unwrap_or_else(|_| json!([]))
    }

    // Keep the advisory chain, never the local folder, source, question or
    // reply. The durable event log separately records host-authored outcomes.
    pub(crate) fn remember(&self, view: &Value, outcome: &str) {
        if let Ok(mut history) = self.history.lock() {
            let mut row = json!({"outcome":outcome});
            for field in [
                "id", "kind", "taskId", "treeId", "rootId", "action", "risk", "policy", "reviews",
            ] {
                row[field] = view[field].clone();
            }
            history.push_front(row);
            history.truncate(64);
        }
    }

    pub(crate) fn reply(&self, store: &Store, id: &str, mut reply: Reply) -> Result<(), String> {
        let mut requests = self.requests.lock().map_err(|_| EXPIRED)?;
        let item = requests.get(id).ok_or(EXPIRED)?;
        let outcome = reply.validate(item.request)?;
        // Validation errors above leave the right request available. From
        // here there is just one consumer, even for concurrent IPC requests.
        let item = requests.remove(id).ok_or(EXPIRED)?;
        if item.expired() {
            let _ = store.finish_review(&item.lease, id, TIMEOUT);
            return Err(EXPIRED.into());
        }
        // Acquiring the database write lock can outlast the deadline. Check
        // both the clock and the server inside the single-use audit update.
        let accepted = store
            .finish_review_if_current(&item.lease, id, outcome, || item.active())
            .map_err(|_| EXPIRED)?;
        if !accepted {
            return Err(EXPIRED.into());
        }
        item.reply.send(reply).map_err(|_| EXPIRED.into())
    }

    fn register(
        &self,
        lease: &Lease,
        view: &Value,
        request: Request,
        server: ServerProcess,
    ) -> Result<mpsc::Receiver<Reply>, TurnError> {
        let invalid = || TurnError::Failed(EXPIRED.into());
        let id = view["id"].as_str().ok_or_else(invalid)?;
        let task = &lease.task;
        if request == Request::External
            || view["kind"] != request.kind()
            || view["taskId"] != task.id
            || view["treeId"] != lease.tree_id()
            || view["rootId"] != task.root_id
            || view["sessionId"].as_str() != task.session_id.as_deref()
            || !((view["kind"] == "question"
                && (!task.autonomous || task.codex_mode != CodexMode::Legacy))
                || (view["kind"] == "project" && task.project))
        {
            return Err(invalid());
        }
        let (reply, rx) = mpsc::channel();
        let mut requests = self.requests.lock().map_err(|_| invalid())?;
        let Entry::Vacant(slot) = requests.entry(id.to_owned()) else {
            return Err(invalid());
        };
        let expires_at = SystemTime::now() + TTL;
        let mut view = view.clone();
        view["expiresAt"] = json!(
            expires_at
                .duration_since(UNIX_EPOCH)
                .map_err(|_| invalid())?
                .as_millis()
        );
        slot.insert(Pending {
            request,
            view,
            server,
            lease: lease.clone(),
            reply,
            deadline: Instant::now() + TTL,
            expires_at,
        });
        Ok(rx)
    }

    pub(super) fn wait(
        &self,
        job: &Job<'_>,
        view: &Value,
        request: Request,
    ) -> Result<Reply, TurnError> {
        let id = view["id"]
            .as_str()
            .ok_or_else(|| TurnError::Failed(EXPIRED.into()))?;
        job.check()?;
        let rx = self.register(job.lease, view, request, job.server.clone())?;
        let result = loop {
            if let Err(e) = job.check() {
                break Err(e);
            }
            match rx.recv_timeout(Duration::from_millis(150)) {
                Ok(reply) => break job.check().map(|_| reply),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let Ok(requests) = self.requests.lock() else {
                        break Err(TurnError::Failed(EXPIRED.into()));
                    };
                    if requests.get(id).is_some_and(Pending::expired) {
                        break Err(TurnError::Failed(TIMEOUT.into()));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break job.check().and(Err(TurnError::Failed(EXPIRED.into())));
                }
            }
        };
        if result.is_err()
            && let Ok(mut requests) = self.requests.lock()
            && let Some(item) = requests.remove(id)
        {
            let detail = if item.expired() {
                TIMEOUT
            } else {
                "待办已中止"
            };
            let _ = job.store.finish_review(job.lease, id, detail);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use thousandponds_core::ReviewOptions;
    use uuid::Uuid;

    fn request(kind: &str) -> (tempfile::TempDir, Store, Lease, Value) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("queue.sqlite3")).unwrap();
        let root = store.create_assistant(None, "负责人", false).unwrap().id;
        let service = store
            .configure(
                &root,
                "https://example.invalid/v1/responses",
                "model",
                &Uuid::new_v4().to_string(),
                true,
            )
            .unwrap();
        store
            .submit_reviewed(
                &root,
                None,
                "核对项目",
                &service.id,
                None,
                ReviewOptions {
                    grant: (kind == "project").then_some("fixture"),
                    autonomous: false,
                },
            )
            .unwrap();
        let lease = store.claim(1, 1).unwrap().unwrap();
        store.begin_review(&lease, "request", "call", kind).unwrap();
        let view = json!({"kind":kind,"id":"request","taskId":lease.task.id,
            "sessionId":lease.task.session_id,"treeId":lease.tree_id(),"rootId":root});
        (dir, store, lease, view)
    }

    #[test]
    fn expired_approval_is_never_delivered_or_replayed() {
        let (_dir, store, lease, view) = request("project");
        let inbox = Inbox::default();
        let rx = inbox
            .register(
                &lease,
                &view,
                Request::Project { eligible: false },
                Default::default(),
            )
            .unwrap();
        assert!(inbox.pending(&store)[0]["expiresAt"].is_u64());
        inbox
            .requests
            .lock()
            .unwrap()
            .get_mut("request")
            .unwrap()
            .deadline = Instant::now();
        assert!(
            inbox
                .reply(&store, "request", Reply::Project(true))
                .is_err()
        );
        assert!(rx.recv().is_err());
        assert_eq!(inbox.pending(&store), json!([]));
        assert!(store.finish_review(&lease, "request", "用户批准").is_err());
        assert!(
            store
                .begin_review(&lease, "next", "call", "project")
                .is_err()
        );
        assert!(
            store
                .snapshot()
                .unwrap()
                .events
                .iter()
                .any(|e| e.detail.contains(TIMEOUT))
        );
    }

    #[test]
    fn owner_reply_is_typed_scoped_and_single_use() {
        let (_dir, store, lease, view) = request("question");
        let inbox = Inbox::default();
        for field in ["taskId", "sessionId", "treeId", "rootId"] {
            let mut forged = view.clone();
            forged[field] = json!("other");
            assert!(
                inbox
                    .register(&lease, &forged, Request::Guidance, Default::default())
                    .is_err()
            );
        }
        let mut automatic = lease.clone();
        automatic.task.autonomous = true;
        assert!(
            inbox
                .register(&automatic, &view, Request::Guidance, Default::default())
                .is_err()
        );
        let rx = inbox
            .register(&lease, &view, Request::Guidance, Default::default())
            .unwrap();
        assert!(
            inbox
                .reply(&store, "request", Reply::Project(true))
                .is_err()
        );
        for answer in [" ".into(), "a\0b".into(), "字".repeat(2001)] {
            assert!(
                inbox
                    .reply(&store, "request", Reply::Answer(answer))
                    .is_err()
            );
        }
        let answer = || inbox.reply(&store, "request", Reply::Answer(" 私有答复 ".into()));
        std::thread::scope(|scope| {
            let other = scope.spawn(answer);
            assert_ne!(answer().is_ok(), other.join().unwrap().is_ok());
        });
        assert!(matches!(rx.recv(), Ok(Reply::Answer(text)) if text == "私有答复"));
        assert!(rx.recv().is_err());
        assert!(
            !json!(store.snapshot().unwrap())
                .to_string()
                .contains("私有答复")
        );
    }

    #[test]
    fn native_refusal_uses_the_host_request_type_and_never_becomes_advice() {
        let (_dir, store, lease, mut view) = request("codex_input");
        view["kind"] = json!("question");
        view["detail"] = json!("技术询问 · 私有选项");
        let inbox = Inbox::default();
        let rx = inbox
            .register(&lease, &view, Request::OwnerInput, Default::default())
            .unwrap();
        inbox
            .reply(&store, "request", Reply::Answer(String::new()))
            .unwrap();
        assert!(matches!(rx.recv(), Ok(Reply::Answer(answer)) if answer.is_empty()));
        let log = json!(store.snapshot().unwrap().events).to_string();
        assert!(log.contains("收到 Codex 原生询问"));
        assert!(log.contains("用户拒绝回答 Codex 原生询问"));
        assert!(!log.contains("技术询问") && !log.contains("私有选项"));
    }

    #[test]
    fn cancellation_invalidates_even_an_already_displayed_owner_request() {
        let (_dir, store, lease, view) = request("question");
        let inbox = Inbox::default();
        let rx = inbox
            .register(&lease, &view, Request::Guidance, Default::default())
            .unwrap();
        store.cancel(lease.tree_id()).unwrap();
        assert!(
            inbox
                .reply(&store, "request", Reply::Answer("答复".into()))
                .is_err()
        );
        assert!(rx.recv().is_err());
        assert_eq!(inbox.pending(&store), json!([]));
    }

    #[test]
    fn recent_advice_drops_raw_inputs_and_is_bounded() {
        let inbox = Inbox::default();
        for id in 0..65 {
            inbox.remember(
                &json!({"id":id,"path":"private","detail":"private",
                "before":"private","after":"private","answer":"private",
                "reviews":[{"source":"policy","advice":"已阻止"}]}),
                "结束",
            );
        }
        let history = inbox.history();
        assert_eq!(history.as_array().unwrap().len(), 64);
        assert_eq!(history[0]["id"], 64);
        assert_eq!(history[0]["reviews"][0]["advice"], "已阻止");
        assert!(!history.to_string().contains("private"));
    }
}
