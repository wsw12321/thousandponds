use serde_json::{Value, json};
use std::{
    sync::{Arc, Barrier},
    thread,
};
use tempfile::{TempDir, tempdir};
use thousandponds_core::*;
use uuid::Uuid;

fn fixture() -> (TempDir, Store, String) {
    let dir = tempdir().unwrap();
    let store = Store::open(dir.path().join("store.db")).unwrap();
    let root = root(&store);
    (dir, store, root)
}

fn root(store: &Store) -> String {
    let id = store.create_assistant(None, "同名", false).unwrap().id;
    configure(store, &id, true);
    id
}

fn configure(store: &Store, owner: &str, delegate: bool) -> Service {
    store
        .configure(
            owner,
            "https://example.invalid/v1/responses",
            "test",
            &Uuid::new_v4().to_string(),
            delegate,
        )
        .unwrap()
}

fn child(store: &Store, parent: &str, deletable: bool) -> String {
    let node = store
        .create_assistant(Some(parent), "同名", deletable)
        .unwrap();
    let sid = store
        .snapshot()
        .unwrap()
        .assistants
        .into_iter()
        .find(|a| a.id == parent)
        .unwrap()
        .service_id
        .unwrap();
    store.bind_service(&node.id, Some(&sid)).unwrap();
    node.id
}

fn claim(store: &Store) -> Lease {
    store.claim(1, 1).unwrap().unwrap()
}

fn get(store: &Store, tid: &str) -> Task {
    store
        .snapshot()
        .unwrap()
        .tasks
        .into_iter()
        .find(|t| t.id == tid)
        .unwrap()
}

#[test]
fn update_channel_is_an_additive_owner_setting_for_existing_v1_databases() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("existing.db");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../src/schema.sql"))
        .unwrap();
    old.execute(
        "INSERT INTO assistants(id,root_id,name,deletable,depth,created_at)
         VALUES('existing','existing','原有助手',0,1,1)",
        [],
    )
    .unwrap();
    drop(old);

    let store = Store::open(&path).unwrap();
    assert_eq!(store.update_channel().unwrap(), "stable");
    store.set_update_channel("preview").unwrap();
    for bad in ["", "beta", "preview ", "Stable", "https://example.invalid"] {
        assert!(store.set_update_channel(bad).is_err());
    }
    drop(store);
    let reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.update_channel().unwrap(), "preview");
    assert_eq!(reopened.snapshot().unwrap().assistants[0].id, "existing");
    reopened.set_update_channel("stable").unwrap();
    assert_eq!(
        Store::open(&path).unwrap().update_channel().unwrap(),
        "stable"
    );

    // Reject unexpected stored values even if someone bypassed CHECK.
    rusqlite::Connection::open(&path)
        .unwrap()
        .execute_batch(
            "PRAGMA ignore_check_constraints=ON; UPDATE desktop_updates SET channel='other';",
        )
        .unwrap();
    assert!(reopened.update_channel().is_err());
}

#[test]
fn update_check_detects_queued_running_and_waiting_even_after_child_interruption() {
    let (_dir, s, owner) = fixture();
    let target = child(&s, &owner, true);
    assert!(!s.has_active_tasks().unwrap());
    let parent = s.submit(&owner, None, "委派").unwrap();
    assert!(s.has_active_tasks().unwrap());
    let lease = claim(&s);
    assert!(s.has_active_tasks().unwrap());
    assert_eq!(
        delegate(&s, &lease, &target, "child").unwrap(),
        Step::Waiting
    );
    s.interrupt(&claim(&s), "已中断").unwrap();
    assert_eq!(get(&s, &parent.id).status, Status::Waiting);
    assert!(s.has_active_tasks().unwrap());
    s.cancel(&parent.id).unwrap();
    assert!(!s.has_active_tasks().unwrap());
    s.submit_cli(&owner, Backend::Codex, "单次文本").unwrap();
    assert!(s.has_active_tasks().unwrap());
    s.recover().unwrap();
    assert!(!s.has_active_tasks().unwrap());
}

#[test]
fn immutable_services_sessions_and_revocation() {
    let (_dir, s, a) = fixture();
    let b = root(&s);
    let c = child(&s, &a, true);
    let sid = s.snapshot().unwrap().assistants[0]
        .service_id
        .clone()
        .unwrap();
    let key = s.runtime_service(&sid).unwrap().credential_ref;
    assert!(
        !serde_json::to_string(&s.snapshot().unwrap())
            .unwrap()
            .contains(&key)
    );
    assert!(s.bind_service(&b, Some(&sid)).is_err());
    assert!(s.forget_credential(&key).is_err());
    for url in [
        "http://example.invalid",
        "https://alice:secret@example.invalid",
        "https://example.invalid/?key=oops",
        "https://example.invalid/#secret",
    ] {
        assert!(
            s.configure(&a, url, "a", &Uuid::new_v4().to_string(), true)
                .is_err()
        );
    }
    assert!(
        s.configure(&a, "https://example.invalid", "a", "plaintext", true)
            .is_err()
    );
    let first = s.submit_authorized(&a, None, "首轮", &sid).unwrap();
    let session = first.session_id.as_deref();
    assert!(s.submit(&a, session, "重叠").is_err());
    assert!(s.bind_service(&a, None).is_err());
    let lease = claim(&s);
    s.finish(&lease, true, "答复").unwrap();
    assert!(s.submit(&c, session, "同服务但不同助手").is_err());
    let second = s.submit(&a, session, "下一轮").unwrap();
    s.cancel(&second.id).unwrap();
    configure(&s, &a, false);
    assert!(s.submit(&a, session, "旧会话").is_err());
    assert!(s.submit_authorized(&a, None, "未确认新版本", &sid).is_err());
    assert_eq!(s.snapshot().unwrap().sessions.len(), 1);
    assert!(s.unbound_credentials().unwrap().is_empty());
    s.delete_assistant(&c).unwrap();
    assert_eq!(s.unbound_credentials().unwrap(), std::slice::from_ref(&key));
    assert!(s.bind_service(&a, Some(&sid)).is_err());
    assert!(s.runtime_service(&sid).is_err());
    s.forget_credential(&key).unwrap();
    assert!(s.unbound_credentials().unwrap().is_empty());
    assert_eq!(get(&s, &first.id).result.as_deref(), Some("答复"));
}

#[test]
fn restart_never_replays_external_or_cli_calls() {
    let (dir, s, a) = fixture();
    let running = s.submit(&a, None, "正在执行").unwrap();
    let old = claim(&s);
    let queued = s.submit(&a, None, "未开始").unwrap();
    for backend in [Backend::Codex, Backend::Claude, Backend::Opencode] {
        let cli = s.submit_cli(&a, backend, "CLI").unwrap();
        assert!(cli.session_id.is_none() && cli.service_id.is_none());
    }
    drop(s);
    let s = Store::open(dir.path().join("store.db")).unwrap();
    assert_eq!(s.recover().unwrap(), 4);
    assert_eq!(s.recover().unwrap(), 0);
    assert!(!s.active(&old).unwrap());
    assert!(s.submit_cli(&a, Backend::Responses, "test").is_err());
    let next = claim(&s);
    assert_eq!(next.task.id, queued.id);
    s.finish(&next, true, "完成").unwrap();
    assert!(s.claim(4, 2).unwrap().is_none());
    for t in s
        .snapshot()
        .unwrap()
        .tasks
        .iter()
        .filter(|t| t.backend != Backend::Responses)
    {
        assert_eq!(t.status, Status::Interrupted);
        assert!(s.retry(&t.id).is_err());
        s.cancel(&t.id).unwrap();
    }
    assert!(s.delete_assistant(&a).is_err());
    s.retry(&running.id).unwrap();
    let replacement = claim(&s);
    assert!(!s.active(&old).unwrap());
    assert!(s.finish(&old, true, "旧令牌").is_err());
    s.finish(&replacement, true, "完成").unwrap();
    s.delete_assistant(&a).unwrap();
    assert!(s.submit(&a, None, "已删").is_err());
    assert!(s.submit_cli(&a, Backend::Codex, "已删").is_err());
}

fn apply(s: &Store, lease: &Lease, call: &str, action: Action) -> Result<Step> {
    let output = json!({"type":"function_call","call_id":call, "arguments":"{}"});
    s.apply(lease, &[output], call, action)
}

fn last(s: &Store, lease: &Lease) -> Value {
    let ctx = s.context(lease).unwrap();
    let last = ctx.history.last().unwrap();
    assert_eq!(last["type"], "function_call_output");
    serde_json::from_str(last["output"].as_str().unwrap()).unwrap()
}

fn delegate(s: &Store, lease: &Lease, target: &str, call: &str) -> Result<Step> {
    apply(
        s,
        lease,
        call,
        Action::Delegate {
            assistant_id: target.into(),
            prompt: "下一步".into(),
        },
    )
}

fn delete(s: &Store, lease: &Lease, target: &str, call: &str) -> Value {
    apply(
        s,
        lease,
        call,
        Action::DeleteChild {
            assistant_id: target.into(),
        },
    )
    .unwrap();
    last(s, lease)
}

#[test]
fn scope_is_derived_from_the_live_lease() {
    let (_dir, s, a) = fixture();
    let b = root(&s);
    let c = child(&s, &a, false);
    let sibling = child(&s, &a, true);
    let alt = child(&s, &a, true);
    configure(&s, &alt, true);
    let lower = child(&s, &c, true);
    let foreign = child(&s, &b, true);
    let other = s.submit(&b, None, "不应透露").unwrap();
    s.cancel(&other.id).unwrap();
    s.submit(&c, None, "处理").unwrap();
    let mut lease = claim(&s);
    // Mutating the public copy must not change the authenticated actor.
    lease.task.assistant_id = a.clone();
    for (i, target) in [&a, &c, &sibling, &foreign].iter().enumerate() {
        assert!(delete(&s, &lease, target, &format!("del{i}"))["error"].is_string());
    }
    apply(
        &s,
        &lease,
        "status",
        Action::TaskStatus { task_id: other.id },
    )
    .unwrap();
    assert!(last(&s, &lease)["error"].is_string());
    apply(
        &s,
        &lease,
        "new",
        Action::CreateChild {
            name: "支流".into(),
        },
    )
    .unwrap();
    let node = last(&s, &lease)["id"].as_str().unwrap().to_string();
    let created = s
        .snapshot()
        .unwrap()
        .assistants
        .into_iter()
        .find(|n| n.id == node)
        .unwrap();
    assert_eq!(created.creator_id.as_ref(), Some(&c));
    assert_eq!(created.parent_id.as_ref(), Some(&c));
    assert!(created.deletable);
    assert!(s.set_deletable(&node, false).is_err());
    assert!(
        apply(
            &s,
            &lease,
            "new",
            Action::CreateChild {
                name: "重复".into()
            }
        )
        .is_err()
    );
    s.finish(&lease, true, "完成").unwrap();
    s.submit(&a, None, "清理").unwrap();
    let root_lease = claim(&s);
    assert_eq!(
        delegate(&s, &root_lease, &alt, "version").unwrap(),
        Step::Continue
    );
    assert!(last(&s, &root_lease)["error"].is_string());
    assert!(
        delete(&s, &root_lease, &c, "protected")["error"]
            .as_str()
            .unwrap()
            .contains("保护")
    );
    s.set_deletable(&c, true).unwrap();
    assert!(
        delete(&s, &root_lease, &c, "blocked")["error"]
            .as_str()
            .unwrap()
            .contains("下级")
    );
    for (i, target) in [&lower, &node, &c].iter().enumerate() {
        assert_eq!(
            delete(&s, &root_lease, target, &format!("allowed{i}"))["deleted"],
            target.as_str()
        );
    }
    let snapshot = s.snapshot().unwrap();
    assert_eq!(
        snapshot
            .assistants
            .iter()
            .filter(|n| n.deleted_at.is_some())
            .count(),
        3
    );
    assert!(snapshot.assistants.iter().all(|n| n.name != "重复"));
    configure(&s, &sibling, false);
    s.finish(&root_lease, true, "完成").unwrap();
    s.submit(&sibling, None, "管理已关闭").unwrap();
    let disabled = claim(&s);
    apply(
        &s,
        &disabled,
        "new",
        Action::CreateChild {
            name: "无权".into(),
        },
    )
    .unwrap();
    assert!(last(&s, &disabled)["error"].is_string());
}

#[test]
fn three_levels_suspend_and_wake_after_reopen() {
    let (dir, s, a) = fixture();
    let b = child(&s, &a, true);
    let c = child(&s, &b, true);
    let second = root(&s);
    let top = s.submit(&a, None, "父").unwrap();
    let parent = claim(&s);
    assert_eq!(delegate(&s, &parent, &b, "a-to-b").unwrap(), Step::Waiting);
    assert!(!s.active(&parent).unwrap());
    s.submit(&second, None, "独立水系").unwrap();
    let other = claim(&s);
    assert_eq!(other.task.assistant_id, second);
    s.finish(&other, true, "独立完成").unwrap();
    let middle = claim(&s);
    assert_eq!(middle.task.initiator_id.as_ref(), Some(&a));
    assert_eq!(middle.task.parent_id.as_ref(), Some(&top.id));
    assert_eq!(delegate(&s, &middle, &c, "b-to-c").unwrap(), Step::Waiting);
    let leaf = claim(&s);
    assert_eq!(leaf.task.assistant_id, c);
    assert_eq!(leaf.task.parent_id.as_ref(), Some(&middle.task.id));
    drop(s);
    let s = Store::open(dir.path().join("store.db")).unwrap();
    assert_eq!(s.recover().unwrap(), 1);
    assert_eq!(get(&s, &top.id).status, Status::Waiting);
    assert!(s.claim(4, 2).unwrap().is_none());
    s.retry(&leaf.task.id).unwrap();
    assert!(s.finish(&leaf, true, "迟到").is_err());
    s.finish(&claim(&s), false, "叶节点失败").unwrap();
    drop(s);
    let s = Store::open(dir.path().join("store.db")).unwrap();
    assert_eq!(s.recover().unwrap(), 0);
    let resumed = claim(&s);
    let ctx = s.context(&resumed).unwrap();
    assert_eq!(ctx.round, 1);
    assert_eq!(ctx.history.last().unwrap()["call_id"], "b-to-c");
    assert_eq!(last(&s, &resumed)["result"], "叶节点失败");
    assert!(delegate(&s, &resumed, &c, "b-to-c").is_err());
    s.finish(&resumed, true, "已处理下级失败").unwrap();
    let final_turn = claim(&s);
    assert_eq!(last(&s, &final_turn)["result"], "已处理下级失败");
    s.finish(&final_turn, true, "汇总").unwrap();
    assert_eq!(get(&s, &top.id).result.unwrap(), "汇总");
    let snapshot = s.snapshot().unwrap();
    assert_eq!(snapshot.tasks.len(), 4);
    assert!(snapshot.events.windows(2).all(|e| e[0].seq < e[1].seq));
}

#[test]
fn cancellation_of_branch_wakes_only_its_parent() {
    let (_dir, s, a) = fixture();
    let b = child(&s, &a, true);
    let c = child(&s, &b, true);
    let top = s.submit(&a, None, "父").unwrap();
    delegate(&s, &claim(&s), &b, "first").unwrap();
    let middle = claim(&s);
    delegate(&s, &middle, &c, "second").unwrap();
    let leaf = claim(&s);
    s.cancel(&middle.task.id).unwrap();
    assert_eq!(get(&s, &leaf.task.id).status, Status::Cancelled);
    assert!(apply(&s, &leaf, "late", Action::ListChildren).is_err());
    let resumed = claim(&s);
    assert_eq!(last(&s, &resumed)["status"], "cancelled");
    delegate(&s, &resumed, &b, "third").unwrap();
    s.cancel(&top.id).unwrap();
    assert!(
        s.snapshot()
            .unwrap()
            .tasks
            .iter()
            .all(|t| t.status == Status::Cancelled)
    );
    assert!(s.claim(4, 2).unwrap().is_none());
}

#[test]
fn memory_lookup_rechecks_ownership_and_confirmation_on_replay() {
    let (dir, s, a) = fixture();
    let c = child(&s, &a, true);
    let b = root(&s);
    let first = s.submit(&a, None, "记录偏好").unwrap();
    let lease = claim(&s);
    apply(
        &s,
        &lease,
        "save",
        Action::SuggestMemory {
            body: "茉莉花茶：周二".into(),
        },
    )
    .unwrap();
    let m = s.snapshot().unwrap().memories.remove(0);
    assert_eq!(m.task_id.as_ref(), Some(&first.id));
    assert_eq!(m.state, MemoryState::Pending);
    s.finish(&lease, true, "已提交建议").unwrap();
    s.add_memory(&c, "花茶：子助手保密").unwrap();
    s.add_memory(&b, "花茶：其他水系保密").unwrap();
    let extra = s.add_memory(&a, "AI周报50%_甲").unwrap();
    let next = s.submit(&a, None, "花茶").unwrap();
    let run = claim(&s);
    assert!(s.context(&run).unwrap().memories.is_empty());
    s.review_memory(&m.id, MemoryState::Retained).unwrap();
    let context = s.context(&run).unwrap();
    assert_eq!(context.history.len(), 1);
    assert_eq!(context.memories.len(), 1);
    assert_eq!(context.memories[0].id, m.id);
    for (i, q) in ["茶", "花茶", "茉莉花茶", "ai周报", "%_"]
        .iter()
        .enumerate()
    {
        apply(
            &s,
            &run,
            &format!("query{i}"),
            Action::SearchMemory { query: (*q).into() },
        )
        .unwrap();
        assert_eq!(last(&s, &run)["memories"].as_array().unwrap().len(), 1);
    }
    s.review_memory(&m.id, MemoryState::Retired).unwrap();
    assert!(
        !json!(s.context(&run).unwrap().history)
            .to_string()
            .contains("周二")
    );
    s.review_memory(&m.id, MemoryState::Retained).unwrap();
    assert!(
        json!(s.context(&run).unwrap().history)
            .to_string()
            .contains("周二")
    );
    s.interrupt(&run, "人工确认").unwrap();
    s.delete_memory(&m.id).unwrap();
    drop(s);
    let s = Store::open(dir.path().join("store.db")).unwrap();
    s.retry(&next.id).unwrap();
    let resumed = claim(&s);
    let context = s.context(&resumed).unwrap();
    assert!(context.memories.is_empty());
    let history = json!(context.history).to_string();
    assert!(!history.contains("周二") && !history.contains("保密") && history.contains(&extra.id));
    s.finish(&resumed, true, "收到").unwrap();
    s.submit(&a, next.session_id.as_deref(), "继续").unwrap();
    let follow = claim(&s);
    let hist = s.context(&follow).unwrap().history;
    assert_eq!(hist.len(), 3);
    assert_eq!(hist[1]["content"], "收到");
    s.finish(&follow, true, "结束").unwrap();
    s.delete_assistant(&c).unwrap();
    s.delete_assistant(&a).unwrap();
    s.delete_memory(&extra.id).unwrap();
    assert!(
        s.snapshot()
            .unwrap()
            .memories
            .iter()
            .all(|m| m.assistant_id != a)
    );
}

#[test]
fn competing_creation_or_assignment_and_archival_have_one_winner() {
    let (_dir, s, a) = fixture();
    s.submit(&a, None, "分派").unwrap();
    let parent = claim(&s);
    for assign in [false, true] {
        let target = child(&s, &a, true);
        let barrier = Arc::new(Barrier::new(2));
        let deleting = {
            let s = s.clone();
            let target = target.clone();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                s.delete_assistant(&target).is_ok()
            })
        };
        barrier.wait();
        let created = if assign {
            delegate(&s, &parent, &target, "race").unwrap() == Step::Waiting
        } else {
            s.create_assistant(Some(&target), "新支流", true).is_ok()
        };
        let deleted = deleting.join().unwrap();
        assert_ne!(created, deleted);
        let view = s.snapshot().unwrap();
        assert_eq!(
            view.assistants
                .iter()
                .any(|n| n.id == target && n.deleted_at.is_some()),
            deleted
        );
        if deleted {
            assert!(!view.tasks.iter().any(|t| t.assistant_id == target));
            assert!(
                !view
                    .assistants
                    .iter()
                    .any(|n| n.parent_id.as_ref() == Some(&target))
            );
        }
    }
}

#[test]
fn budgets_apply_to_the_entire_tree_and_each_turn() {
    let (_dir, s, a) = fixture();
    let b = child(&s, &a, true);
    let c = child(&s, &b, true);
    let mut deep = c.clone();
    for _ in 3..8 {
        deep = child(&s, &deep, true);
    }
    assert!(s.create_assistant(Some(&deep), "过深", true).is_err());
    s.submit(&a, None, "汇总").unwrap();
    // Two branches of 13 nodes and one branch of 5, plus their root.
    for (i, total) in [12, 12, 4].into_iter().enumerate() {
        let top = claim(&s);
        assert_eq!(
            delegate(&s, &top, &b, &format!("branch{i}")).unwrap(),
            Step::Waiting
        );
        for j in 0..total {
            let mid = claim(&s);
            assert_eq!(
                delegate(&s, &mid, &c, &format!("leaf{j}")).unwrap(),
                Step::Waiting
            );
            s.finish(&claim(&s), true, "叶").unwrap();
        }
        let mid = claim(&s);
        if total == 12 {
            assert!(apply(&s, &mid, "overflow", Action::ListChildren).is_err());
        } else {
            assert_eq!(delegate(&s, &mid, &c, "overflow").unwrap(), Step::Continue);
            assert!(last(&s, &mid)["error"].as_str().unwrap().contains("32"));
        }
        s.finish(&mid, true, "支流").unwrap();
    }
    s.finish(&claim(&s), true, "汇总").unwrap();
    assert_eq!(s.snapshot().unwrap().tasks.len(), 32);
}

#[test]
fn cli_has_no_tools_or_conversation_and_records_only_metadata() {
    let (_dir, s, a) = fixture();
    s.add_memory(&a, "用户私有资料").unwrap();
    s.submit_cli(&a, Backend::Codex, "资料").unwrap();
    let lease = claim(&s);
    assert!(s.context(&lease).is_err());
    assert!(apply(&s, &lease, "tool", Action::ListChildren).is_err());
    assert!(s.record(&lease, "cli", "非授权内容").is_err());
    assert!(s.record_cli(&lease, "fake-secret", 2).is_err());
    s.record_cli(&lease, "0.178.0", 2).unwrap();
    s.finish(&lease, true, "完成").unwrap();
    let encoded = json!(s.snapshot().unwrap().events).to_string();
    assert!(encoded.contains("0.178.0") && !encoded.contains("fake-secret"));
}

#[cfg(unix)]
#[test]
fn reject_symlink_and_future_database_versions() {
    let (dir, s, _) = fixture();
    let file = dir.path().join("store.db");
    let link = dir.path().join("link.db");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    assert!(Store::open(&link).is_err());
    drop(s);
    let db = rusqlite::Connection::open(&file).unwrap();
    db.pragma_update(None, "user_version", 100).unwrap();
    assert!(Store::open(&file).is_err());
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        100
    );
}
