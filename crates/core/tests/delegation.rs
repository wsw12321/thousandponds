use serde_json::json;
use tempfile::{TempDir, tempdir};
use thousandponds_core::*;
use uuid::Uuid;

fn setup(grant: bool) -> (TempDir, Store, String, String) {
    let dir = tempdir().unwrap();
    let db = Store::open(dir.path().join("store.db")).unwrap();
    let root = db.create_assistant(None, "源泉", false).unwrap().id;
    let sid = db
        .configure(
            &root,
            "https://example.invalid/v1/responses",
            "model",
            &Uuid::new_v4().to_string(),
            grant,
        )
        .unwrap()
        .id;
    (dir, db, root, sid)
}

fn start(db: &Store, owner: &str, sid: &str) -> Lease {
    let task = db
        .submit_with_mode(owner, None, "项目审查", sid, Some(true))
        .unwrap();
    let lease = take(db);
    assert_eq!(lease.task.id, task.id);
    assert_eq!(lease.task.phase, Phase::Planning);
    lease
}

fn take(db: &Store) -> Lease {
    db.claim(10, 10).unwrap().unwrap()
}

fn split(prompts: &[&str]) -> Decision {
    Decision::Split {
        tasks: prompts
            .iter()
            .enumerate()
            .map(|(i, p)| (format!("支流{i}"), p.to_string()))
            .collect(),
    }
}

fn leaf() -> Decision {
    Decision::Leaf {
        reason: "只有一个核对项".into(),
    }
}

fn no_management(db: &Store, lease: &Lease) {
    let mut forged = lease.clone();
    forged.task.phase = Phase::Standard;
    assert!(
        db.apply(
            &forged,
            &[json!({"type":"function_call","call_id":"x"})],
            "x",
            Action::CreateChild {
                name: "不能创建".into()
            }
        )
        .is_err()
    );
}

#[test]
fn each_level_consumes_its_lease_and_only_the_last_terminal_sibling_wakes_its_parent() {
    let (dir, db, root, sid) = setup(true);
    let top = start(&db, &root, &sid);
    assert!(db.finish(&top, true, "绕过拆分").is_err());
    no_management(&db, &top);
    db.decide(&top, split(&["成本", "周期"])).unwrap();
    assert!(!db.active(&top).unwrap());
    assert!(db.decide(&top, leaf()).is_err());
    let mid = take(&db);
    let side = take(&db);
    assert!(db.claim(10, 10).unwrap().is_none());
    assert_ne!(mid.task.assistant_id, side.task.assistant_id);
    assert_ne!(mid.task.session_id, side.task.session_id);
    assert_eq!(mid.task.initiator_id.as_deref(), Some(root.as_str()));
    db.decide(&mid, split(&["材料", "人工"])).unwrap();
    db.decide(&side, leaf()).unwrap();
    let side_leaf = take(&db);
    assert_eq!(side_leaf.task.phase, Phase::Leaf);
    no_management(&db, &side_leaf);
    assert!(db.decide(&side_leaf, split(&["x", "y"])).is_err());
    db.finish(&side_leaf, true, "一周").unwrap();
    let a = take(&db);
    let b = take(&db);
    db.decide(&a, leaf()).unwrap();
    db.decide(&b, leaf()).unwrap();
    let a = take(&db);
    let b = take(&db);
    db.finish(&b, true, "人工 3 元").unwrap();
    db.interrupt(&a, "断线").unwrap();
    assert!(db.claim(10, 10).unwrap().is_none());
    drop(db);
    let db = Store::open(dir.path().join("store.db")).unwrap();
    db.retry(&a.task.id).unwrap();
    let a = take(&db);
    assert_eq!(a.task.phase, Phase::Leaf);
    db.finish(&a, true, "材料 4 元").unwrap();
    let summary = take(&db);
    assert_eq!(summary.task.id, mid.task.id);
    assert_eq!(summary.task.phase, Phase::Summarizing);
    assert!(db.decide(&summary, leaf()).is_err());
    no_management(&db, &summary);
    let reports = db.reports(&summary).unwrap();
    assert_eq!(reports[0]["result"], "材料 4 元");
    assert_eq!(reports[1]["result"], "人工 3 元");
    db.finish(&summary, true, "成本 7 元").unwrap();
    let final_job = take(&db);
    assert_eq!(final_job.task.id, top.task.id);
    let reports = db.reports(&final_job).unwrap();
    assert_eq!(reports[0]["result"], "成本 7 元");
    assert_eq!(reports[1]["result"], "一周");
    db.finish(&final_job, true, "完成").unwrap();
    let view = db.snapshot().unwrap();
    assert_eq!(view.tasks.len(), 5);
    assert_eq!(view.sessions.len(), 5);
    assert!(view.tasks.iter().all(|t| t.phase != Phase::Standard
        && t.service_id.as_deref() == Some(&sid)
        && t.status == Status::Succeeded));
}

#[test]
fn unauthorized_mode_changes_invalid_splits_and_stale_decisions_leave_no_orphans() {
    let (_dir, db, root, sid) = setup(false);
    assert!(
        db.submit_with_mode(&root, None, "拆分", &sid, Some(true))
            .is_err()
    );
    assert!(db.snapshot().unwrap().sessions.is_empty());
    let (_dir, db, root, sid) = setup(true);
    let top = start(&db, &root, &sid);
    for decision in [
        split(&["仅一项"]),
        split(&["复核 A", "复核-a。"]),
        split(&["新任务", " 项目 审查！"]),
        split(&["x", "y", "z", "a", "b", "c", "d", "e", "f"]),
        Decision::Leaf { reason: " ".into() },
    ] {
        assert!(db.decide(&top, decision).is_err());
        let view = db.snapshot().unwrap();
        assert_eq!(
            (view.assistants.len(), view.sessions.len(), view.tasks.len()),
            (1, 1, 1)
        );
    }
    db.decide(&top, split(&["甲任务", "乙任务"])).unwrap();
    let a = take(&db);
    let b = take(&db);
    assert!(db.decide(&a, split(&["小项", "项目审查"])).is_err());
    assert!(
        db.submit_with_mode(
            &a.task.assistant_id,
            a.task.session_id.as_deref(),
            "追问",
            &sid,
            Some(false)
        )
        .is_err()
    );
    let follow = db
        .submit_queued(
            &a.task.assistant_id,
            a.task.session_id.as_deref(),
            "追问",
            &sid,
        )
        .unwrap();
    assert_eq!(follow.phase, Phase::Planning);
    assert!(follow.parent_id.is_none());
    db.cancel(&top.task.id).unwrap();
    assert!(db.decide(&a, leaf()).is_err());
    assert!(db.decide(&b, split(&["新甲", "新乙"])).is_err());
    let view = db.snapshot().unwrap();
    assert_eq!(view.assistants.len(), 3);
    assert!(
        view.tasks[..3]
            .iter()
            .all(|t| t.status == Status::Cancelled)
    );
    // A later, independently authorized user turn remains visible and deliverable.
    assert_eq!(take(&db).task.id, follow.id);
}

#[test]
fn limits_fail_closed_without_turning_coordinators_into_workers() {
    let (_dir, db, root, sid) = setup(true);
    let mut parent = root.clone();
    for level in 2..=8 {
        let child = db
            .create_assistant(Some(&parent), &format!("节点{level}"), false)
            .unwrap();
        db.bind_service(&child.id, Some(&sid)).unwrap();
        parent = child.id;
    }
    let deepest = start(&db, &parent, &sid);
    assert!(db.decide(&deepest, split(&["任务甲", "任务乙"])).is_err());
    assert!(db.finish(&deepest, true, "强行执行").is_err());
    db.cancel(&deepest.task.id).unwrap();

    let top = start(&db, &root, &sid);
    let batch = |i: usize, n: usize| Decision::Split {
        tasks: (0..n)
            .map(|j| (format!("下级{j}"), format!("任务{i}的部分{j}")))
            .collect(),
    };
    db.decide(&top, batch(0, 8)).unwrap();
    for i in 1..=2 {
        db.decide(&take(&db), batch(i, 8)).unwrap();
    }
    db.decide(&take(&db), batch(3, 6)).unwrap();
    let next = take(&db);
    let before = db.snapshot().unwrap();
    assert_eq!(before.tasks.len(), 32); // 31 in this tree plus the cancelled task.
    assert!(db.decide(&next, batch(4, 2)).is_err());
    let after = db.snapshot().unwrap();
    assert_eq!(before.assistants.len(), after.assistants.len());
    assert_eq!(before.tasks.len(), after.tasks.len());
    assert_eq!(before.sessions.len(), after.sessions.len());
    assert!(db.finish(&next, true, "越权").is_err());
}

#[test]
fn a_model_cannot_claim_success_after_children_failed_or_were_cancelled() {
    for partial in [false, true] {
        let (_dir, db, root, sid) = setup(true);
        let top = start(&db, &root, &sid);
        db.decide(&top, split(&["甲", "乙"])).unwrap();
        let a = take(&db);
        let b = take(&db);
        db.cancel(&a.task.id).unwrap();
        if partial {
            db.decide(&b, leaf()).unwrap();
            db.finish(&take(&db), true, "乙结果").unwrap();
        } else {
            db.finish(&b, false, "计划无效").unwrap();
        }
        let summary = take(&db);
        assert_eq!(summary.task.phase, Phase::Summarizing);
        db.finish(&summary, true, "全部完成").unwrap();
        let view = db.snapshot().unwrap();
        let task = &view.tasks[0];
        assert_eq!(task.status, Status::Failed);
        let result = task.result.as_deref().unwrap();
        if partial {
            assert!(result.starts_with("汇总不完整，仅 1/2"));
        } else {
            assert!(!result.contains("全部完成"));
        }
    }
}
