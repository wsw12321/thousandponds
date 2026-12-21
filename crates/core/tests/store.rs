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
fn explicit_project_trust_is_local_atomic_and_independent_of_other_preferences() {
    let (dir, db, _) = fixture();
    let path = dir.path().join("项目");
    let second = dir.path().join("second");
    db.set_codex_source(CodexSource::Local).unwrap();
    assert!(db.trusted_projects().unwrap().is_empty());
    assert!(db.trust_projects(&[(&path, "1"), (&second, "")]).is_err());
    assert!(db.trusted_projects().unwrap().is_empty());
    db.trust_projects(&[(&path, "1"), (&second, "2")]).unwrap();
    let reopened = Store::open(dir.path().join("store.db")).unwrap();
    let entries = reopened.trusted_projects().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].path, path.to_str().unwrap());
    assert_eq!(entries[0].identity, "1");
    assert!(json!(entries)[0].get("identity").is_none());
    assert!(
        !json!(reopened.snapshot().unwrap())
            .to_string()
            .contains("项目")
    );
    reopened.trust_projects(&[(&path, "replaced")]).unwrap();
    assert!(db.revoke_project_trust(&entries[0].id).is_err());
    db.revoke_project_trust(&entries[1].id).unwrap();
    let remaining = db.trusted_projects().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].identity, "replaced");
    assert_eq!(reopened.codex_source().unwrap(), CodexSource::Local);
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
fn queued_followups_keep_session_order_across_interruptions() {
    let (_dir, s, a) = fixture();
    let b = child(&s, &a, true);
    let first = s.submit(&a, None, "第一问").unwrap();
    let sid = first.service_id.as_deref().unwrap();
    let session = first.session_id.as_deref();
    assert!(s.submit_authorized(&a, session, "传统接口", sid).is_err());
    assert!(s.submit_queued(&a, session, "版本不符", "other").is_err());
    assert!(s.submit_queued(&b, session, "助手不符", sid).is_err());
    let second = s.submit_queued(&a, session, "第二问", sid).unwrap();
    let third = s.submit_queued(&a, session, "第三问", sid).unwrap();
    let other = s.submit_queued(&a, None, "独立会话", sid).unwrap();
    let head = claim(&s);
    assert_eq!(head.task.id, first.id);
    let separate = s.claim(4, 2).unwrap().unwrap();
    assert_eq!(separate.task.id, other.id);
    s.finish(&separate, true, "独立答案").unwrap();
    assert!(s.claim(4, 2).unwrap().is_none());
    s.interrupt(&head, "网络中断").unwrap();
    assert!(s.claim(4, 2).unwrap().is_none());
    s.retry(&first.id).unwrap();
    let retry = claim(&s);
    assert_eq!(retry.task.id, first.id);
    s.finish(&retry, true, "第一答").unwrap();
    let next = claim(&s);
    assert_eq!(next.task.id, second.id);
    s.cancel(&second.id).unwrap();
    assert!(s.finish(&next, true, "已取消的答复").is_err());
    let last = claim(&s);
    assert_eq!(last.task.id, third.id);
    assert_eq!(
        s.context(&last).unwrap().history,
        vec![
            json!({"role":"user","content":"第一问"}),
            json!({"role":"assistant","content":"第一答"}),
            json!({"role":"user","content":"第三问"}),
        ]
    );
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
fn parallel_delegation_replays_in_submission_order_before_queued_followups() {
    let (_dir, s, a) = fixture();
    let b = child(&s, &a, true);
    let c = child(&s, &a, true);
    let top = s.submit(&a, None, "并行分派").unwrap();
    let sid = top.service_id.as_deref().unwrap();
    let follow = s
        .submit_queued(&a, top.session_id.as_deref(), "追问", sid)
        .unwrap();
    let parent = claim(&s);
    let tasks = vec![
        (b.clone(), "私有内容一".into()),
        (c.clone(), "私有内容二".into()),
    ];
    let action = || Action::DelegateBatch {
        tasks: tasks.clone(),
    };
    assert_eq!(
        apply(&s, &parent, "batch", action()).unwrap(),
        Step::Waiting
    );
    assert!(!s.active(&parent).unwrap());
    let first = claim(&s);
    let second = s.claim(4, 2).unwrap().unwrap();
    assert_eq!(first.task.assistant_id, b);
    assert_eq!(second.task.assistant_id, c);
    s.finish(&second, false, "失败").unwrap();
    assert!(s.claim(4, 2).unwrap().is_none());
    assert_eq!(get(&s, &top.id).status, Status::Waiting);
    s.finish(&first, true, "成功").unwrap();
    let resumed = claim(&s);
    assert_eq!(resumed.task.id, top.id);
    assert_eq!(s.context(&resumed).unwrap().round, 1);
    assert_eq!(
        last(&s, &resumed),
        json!({"tasks":[
            {"taskId":first.task.id,"assistantId":b,"status":"succeeded","result":"成功"},
            {"taskId":second.task.id,"assistantId":c,"status":"failed","result":"失败"},
        ]})
    );
    assert!(apply(&s, &resumed, "batch", action()).is_err());
    s.finish(&resumed, true, "合并报告").unwrap();
    let next = claim(&s);
    assert_eq!(next.task.id, follow.id);
    assert_eq!(s.context(&next).unwrap().history[1]["content"], "合并报告");
    let events = s.snapshot().unwrap().events;
    assert_eq!(events.iter().filter(|e| e.kind == "resumed").count(), 1);
    let encoded = json!(events).to_string();
    assert!(encoded.contains("批量分派") && !encoded.contains("私有内容"));
}

#[test]
fn interrupted_batch_waits_for_retry_or_cancellation_across_reopen() {
    let (dir, s, a) = fixture();
    let b = child(&s, &a, true);
    let top = s.submit(&a, None, "分派").unwrap();
    let batch = || Action::DelegateBatch {
        tasks: vec![(b.clone(), "任务甲".into()), (b.clone(), "任务乙".into())],
    };
    apply(&s, &claim(&s), "first", batch()).unwrap();
    let first = claim(&s);
    let second = s.claim(4, 2).unwrap().unwrap();
    drop(s);
    let s = Store::open(dir.path().join("store.db")).unwrap();
    assert_eq!(s.recover().unwrap(), 2);
    s.cancel(&first.task.id).unwrap();
    assert!(s.claim(4, 2).unwrap().is_none());
    assert_eq!(get(&s, &top.id).status, Status::Waiting);
    s.retry(&second.task.id).unwrap();
    let retry = claim(&s);
    assert!(s.finish(&second, true, "迟到").is_err());
    s.finish(&retry, true, "完成").unwrap();
    let resumed = claim(&s);
    assert_eq!(last(&s, &resumed)["tasks"][0]["status"], "cancelled");
    assert_eq!(last(&s, &resumed)["tasks"][1]["result"], "完成");
    apply(&s, &resumed, "second", batch()).unwrap();
    let running = claim(&s);
    s.cancel(&top.id).unwrap();
    assert!(s.finish(&running, true, "迟到").is_err());
    assert!(!s.has_active_tasks().unwrap());
    assert_eq!(get(&s, &top.id).status, Status::Cancelled);
}

#[test]
fn concurrent_completion_and_cancellation_wake_parent_once() {
    let (_dir, s, a) = fixture();
    let b = child(&s, &a, true);
    let top = s.submit(&a, None, "协作").unwrap();
    let action = Action::DelegateBatch {
        tasks: vec![(b.clone(), "任务甲".into()), (b.clone(), "任务乙".into())],
    };
    apply(&s, &claim(&s), "batch", action).unwrap();
    let first = claim(&s);
    let second = s.claim(4, 2).unwrap().unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let finishing = {
        let s = s.clone();
        let barrier = barrier.clone();
        thread::spawn(move || {
            barrier.wait();
            s.finish(&first, true, "完成").unwrap();
        })
    };
    barrier.wait();
    s.cancel(&second.task.id).unwrap();
    finishing.join().unwrap();
    let resumed = claim(&s);
    assert_eq!(resumed.task.id, top.id);
    let results = last(&s, &resumed);
    assert_eq!(results["tasks"][0]["status"], "succeeded");
    assert_eq!(results["tasks"][1]["status"], "cancelled");
    let events = s.snapshot().unwrap().events;
    assert_eq!(events.iter().filter(|e| e.kind == "resumed").count(), 1);

    let one = Action::DelegateBatch {
        tasks: vec![(b, "补充".into())],
    };
    apply(&s, &resumed, "one", one).unwrap();
    s.finish(&claim(&s), true, "补充答复").unwrap();
    let next = claim(&s);
    assert_eq!(last(&s, &next)["tasks"][0]["result"], "补充答复");
    assert_eq!(s.context(&next).unwrap().round, 2);
}

#[test]
fn batch_denials_roll_back_all_assignments_but_keep_the_call_result() {
    let (_dir, s, a) = fixture();
    let b = child(&s, &a, true);
    let foreign = root(&s);
    let other = child(&s, &a, true);
    configure(&s, &other, true);
    s.submit(&a, None, "分派").unwrap();
    let parent = claim(&s);
    let valid = (b.clone(), "有效".into());
    for (i, tasks) in [
        vec![],
        vec![valid.clone(); MAX_BATCH_TASKS + 1],
        vec![valid.clone(), (foreign, "跨水系".into())],
        vec![valid.clone(), (other, "不同服务".into())],
        vec![valid.clone(), (b.clone(), " ".into())],
    ]
    .into_iter()
    .enumerate()
    {
        let action = Action::DelegateBatch { tasks };
        assert_eq!(
            apply(&s, &parent, &format!("deny{i}"), action).unwrap(),
            Step::Continue
        );
        assert!(last(&s, &parent)["error"].is_string());
        assert_eq!(s.snapshot().unwrap().tasks.len(), 1);
    }
    // A valid batch still cannot exceed the existing 32-task tree budget.
    for (i, count) in [8, 8, 8, 6].into_iter().enumerate() {
        let lease = if i == 0 { parent.clone() } else { claim(&s) };
        let action = Action::DelegateBatch {
            tasks: vec![valid.clone(); count],
        };
        assert_eq!(
            apply(&s, &lease, &format!("ok{i}"), action).unwrap(),
            Step::Waiting
        );
        for _ in 0..count {
            s.finish(&claim(&s), true, "完成").unwrap();
        }
    }
    let resumed = claim(&s);
    let too_many = Action::DelegateBatch {
        tasks: vec![valid; 2],
    };
    assert_eq!(
        apply(&s, &resumed, "overflow", too_many).unwrap(),
        Step::Continue
    );
    assert!(last(&s, &resumed)["error"].as_str().unwrap().contains("32"));
    assert_eq!(s.snapshot().unwrap().tasks.len(), 31);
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

#[test]
fn skipped_assistants_remain_in_the_route_without_cross_service_task_context() {
    let (_dir, db, owner) = fixture();
    let middle = child(&db, &owner, true);
    let lower = child(&db, &middle, true);
    configure(&db, &middle, true);
    db.submit(&owner, None, "仅限同版本").unwrap();
    let top = claim(&db);
    assert!(db.review_route(&top).unwrap().is_empty());
    assert_eq!(delegate(&db, &top, &lower, "job").unwrap(), Step::Waiting);
    let worker = claim(&db);
    let path = db.review_route(&worker).unwrap();
    assert_eq!(path.len(), 2);
    assert_eq!(path[0].assistant_id, middle);
    assert!(!path[0].same_service && path[0].prompt.is_none());
    assert_eq!(path[1].assistant_id, owner);
    assert!(path[1].same_service);
    assert_eq!(path[1].prompt.as_deref(), Some("仅限同版本"));
    let mut tampered = worker.clone();
    tampered.task.autonomous = true;
    assert!(db.review_route(&tampered).is_err());
    assert!(
        db.begin_review(&tampered, "wrong", "call", "question")
            .is_err()
    );
    assert!(
        db.begin_review(&worker, "wrong", "call", "project")
            .is_err()
    );
    db.begin_review(&worker, "active", "call", "question")
        .unwrap();
    db.cancel(&top.task.id).unwrap();
    assert!(db.review_route(&worker).is_err());
    assert!(db.finish_review(&worker, "active", "迟到答复").is_err());
    assert!(
        db.snapshot()
            .unwrap()
            .events
            .iter()
            .any(|e| e.detail.contains("已失效") && e.detail.contains("#active"))
    );
}

#[test]
fn review_has_one_winner_and_cannot_be_replayed_on_a_new_lease() {
    let (dir, db, owner) = fixture();
    let task = db.submit(&owner, None, "核对").unwrap();
    let lease = claim(&db);
    let untrusted = "opaque-provider-id-do-not-log";
    db.begin_review(&lease, "live", untrusted, "question")
        .unwrap();
    assert!(
        db.begin_review(&lease, "also", "other", "question")
            .is_err()
    );
    assert!(apply(&db, &lease, "new", Action::ListChildren).is_err());
    assert!(db.review_event(&lease, "live", "无效\n内容").is_err());
    db.submit(&owner, None, "独立任务").unwrap();
    let second = db.claim(4, 2).unwrap().unwrap();
    assert!(db.finish_review(&second, "live", "冒领").is_err());
    assert!(db.review_event(&second, "live", "冒领").is_err());
    assert!(
        db.begin_review(&second, "live", "fresh", "question")
            .is_err()
    );
    db.finish(&second, true, "完成").unwrap();
    let barrier = Barrier::new(2);
    thread::scope(|scope| {
        let answer = || {
            barrier.wait();
            db.finish_review(&lease, "live", "用户已答复").is_ok()
        };
        let winner = scope.spawn(answer);
        assert_ne!(answer(), winner.join().unwrap());
    });
    assert!(db.review_event(&lease, "live", "迟到").is_err());
    db.begin_review(&lease, "lost", "pending-restart", "question")
        .unwrap();
    drop(db);
    let file = dir.path().join("store.db");
    let db = Store::open(&file).unwrap();
    assert_eq!(db.recover().unwrap(), 1);
    db.retry(&task.id).unwrap();
    let new = claim(&db);
    assert!(db.finish_review(&lease, "lost", "过期").is_err());
    assert!(db.finish_review(&new, "lost", "过期").is_err());
    for id in [untrusted, "pending-restart"] {
        assert!(db.begin_review(&new, "replay", id, "question").is_err());
        assert!(apply(&db, &new, id, Action::ListChildren).is_err());
    }
    assert_eq!(db.context(&new).unwrap().history.len(), 1);
    let view = db.snapshot().unwrap();
    assert_eq!(
        view.events
            .iter()
            .filter(|e| e.detail.contains("用户已答复"))
            .count(),
        1
    );
    assert!(!serde_json::to_string(&view).unwrap().contains(untrusted));
    let db = rusqlite::Connection::open(file).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM reviews WHERE closed_at IS NOT NULL AND length(call_digest)=32",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
}

#[test]
fn stale_owner_reply_is_checked_under_the_audit_write_lock_and_consumed_once() {
    let (dir, db, owner) = fixture();
    db.submit(&owner, None, "核对").unwrap();
    let lease = claim(&db);
    db.begin_review(&lease, "delayed", "call", "question")
        .unwrap();
    let probe = rusqlite::Connection::open(dir.path().join("store.db")).unwrap();
    probe.busy_timeout(std::time::Duration::ZERO).unwrap();
    probe.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
    let accepted = db
        .finish_review_if_current(&lease, "delayed", "用户已答复", || {
            // No sleeps or scheduling races. This second connection can prove
            // the expiry check happens while the first owns the write lock.
            let err = probe.execute_batch("BEGIN IMMEDIATE").unwrap_err();
            assert_eq!(
                err.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy)
            );
            false
        })
        .unwrap();
    assert!(!accepted);
    assert!(db.finish_review(&lease, "delayed", "用户已答复").is_err());
    assert!(
        db.begin_review(&lease, "replay", "call", "question")
            .is_err()
    );
    let outcome: String = probe
        .query_row(
            "SELECT outcome FROM reviews WHERE id='delayed' AND closed_at IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(outcome.contains("未送达"));
    let events = db.snapshot().unwrap().events;
    assert_eq!(
        events
            .iter()
            .filter(|e| e.detail.contains(&outcome))
            .count(),
        1
    );
    assert!(!events.iter().any(|e| e.detail.contains("用户已答复")));
}

#[test]
fn reviews_and_durable_actions_share_ids_and_budget_across_retries() {
    let (_dir, db, owner) = fixture();
    let task = db.submit(&owner, None, "核对").unwrap();
    let lease = claim(&db);
    apply(&db, &lease, "list", Action::ListChildren).unwrap();
    assert!(db.begin_review(&lease, "id", "list", "question").is_err());
    for i in 1..MAX_ROUNDS {
        let id = format!("request-{i}");
        db.begin_review(&lease, &id, &format!("call-{i}"), "question")
            .unwrap();
        db.finish_review(&lease, &id, "已答复").unwrap();
    }
    db.interrupt(&lease, "断线").unwrap();
    db.retry(&task.id).unwrap();
    let retry = claim(&db);
    assert!(
        db.begin_review(&retry, "overflow", "extra", "question")
            .is_err()
    );
    assert!(apply(&db, &retry, "extra", Action::ListChildren).is_err());
}

#[test]
fn standard_assignment_retry_and_resume_use_the_owner_snapshot() {
    let (_dir, db, root) = fixture();
    let target = child(&db, &root, true);
    let sid = db.snapshot().unwrap().services[0].id.clone();
    let task = db
        .submit_codex(
            &root,
            None,
            "分工",
            &sid,
            None,
            ReviewOptions {
                autonomous: true,
                grant: None,
            },
            CodexMode::AutoReview,
            false,
        )
        .unwrap();
    let parent = claim(&db);
    assert_eq!(
        delegate(&db, &parent, &target, "assign").unwrap(),
        Step::Waiting
    );
    let child = claim(&db);
    db.interrupt(&child, "断线").unwrap();
    db.retry(&child.task.id).unwrap();
    let retry = claim(&db);
    db.begin_review(&retry, "ask", "one", "question").unwrap();
    db.finish_review(&retry, "ask", "用户答复").unwrap();
    db.finish(&retry, true, "完成").unwrap();
    let resumed = claim(&db);
    assert_eq!(resumed.task.id, task.id);
    for job in [child, retry, resumed] {
        assert_eq!(job.task.codex_mode, CodexMode::AutoReview);
        assert!(!job.task.assistant_interaction && job.task.autonomous);
        assert!(!job.task.project);
    }
}
