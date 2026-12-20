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

const GRANT: &str = "opaque-project-fixture";

#[test]
fn ordinary_assignments_inherit_exactly_one_owner_grant() {
    let (_dir, db, root, sid) = setup(true);
    let child = db.create_assistant(Some(&root), "开发", false).unwrap();
    db.bind_service(&child.id, Some(&sid)).unwrap();
    for (service, grant) in [("stale", GRANT), (sid.as_str(), "/tmp"), (&sid, "")] {
        assert!(
            db.submit_project(&root, None, "开发", service, None, grant)
                .is_err()
        );
    }
    let task = db
        .submit_project(&root, None, "开发", &sid, None, GRANT)
        .unwrap();
    assert!(task.project);
    assert!(
        db.submit_project(&root, None, "复用", &sid, None, GRANT)
            .is_err()
    );
    assert_eq!(db.snapshot().unwrap().sessions.len(), 1);
    let top = take(&db);
    assert_eq!(db.project_grant(&top).unwrap().as_deref(), Some(GRANT));
    db.record_project(&top, "读取 src/lib.rs").unwrap();
    assert!(db.record_project(&top, "伪造\n记录").is_err());
    assert_eq!(
        db.apply(
            &top,
            &[json!({"type":"function_call","call_id":"a"})],
            "a",
            Action::Delegate {
                assistant_id: child.id.clone(),
                prompt: "测试".into()
            },
        )
        .unwrap(),
        Step::Waiting
    );
    assert!(db.project_grant(&top).is_err());
    let sub = take(&db);
    assert!(sub.task.project);
    assert_eq!(sub.tree_id(), top.task.id);
    assert_eq!(db.project_grant(&sub).unwrap().as_deref(), Some(GRANT));
    let follow = db
        .submit_queued(&child.id, sub.task.session_id.as_deref(), "追问", &sid)
        .unwrap();
    assert!(!follow.project);
    db.finish(&sub, true, "已测试").unwrap();
    let resumed = take(&db);
    assert_eq!(resumed.task.id, top.task.id);
    assert_eq!(db.project_grant(&resumed).unwrap().as_deref(), Some(GRANT));
    let personal = take(&db);
    assert_eq!(personal.task.id, follow.id);
    assert_eq!(personal.tree_id(), follow.id);
    assert!(db.project_grant(&personal).unwrap().is_none());
    assert!(db.record_project(&personal, "未授权").is_err());
    let view = json!(db.snapshot().unwrap());
    assert_eq!(view["tasks"][0]["project"], true);
    assert_eq!(view["tasks"][2]["project"], false);
    assert!(!view.to_string().contains(GRANT));
}

#[test]
fn nested_project_grants_expire_together_and_never_block_a_chat_followup() {
    let (dir, db, root, sid) = setup(true);
    let task = db
        .submit_project(&root, None, "开发", &sid, Some(true), GRANT)
        .unwrap();
    let top = take(&db);
    assert!(db.record_project(&top, "禁止协调节点操作项目").is_err());
    db.decide(&top, split(&["开发工作", "说明文档"])).unwrap();
    let middle = take(&db);
    db.decide(&middle, split(&["修改代码", "单元测试"]))
        .unwrap();
    let sibling = take(&db);
    db.interrupt(&sibling, "用户关闭").unwrap();
    let branch = take(&db);
    db.decide(&branch, leaf()).unwrap();
    let worker = take(&db);
    assert_eq!(worker.task.phase, Phase::Leaf);
    assert_eq!(worker.tree_id(), task.id);
    assert_eq!(db.project_grant(&worker).unwrap().as_deref(), Some(GRANT));
    db.record_project(&worker, "修改 src/lib.rs").unwrap();
    let follow = db
        .submit_queued(&root, task.session_id.as_deref(), "追问", &sid)
        .unwrap();
    drop(db);
    let db = Store::open(dir.path().join("store.db")).unwrap();
    assert_eq!(db.recover().unwrap(), 5);
    assert_eq!(db.recover().unwrap(), 0);
    assert!(db.project_grant(&worker).is_err());
    assert!(db.retry(&sibling.task.id).is_err());
    assert!(
        db.snapshot().unwrap().tasks[..5]
            .iter()
            .all(|t| t.project && t.status == Status::Failed)
    );
    let next = take(&db);
    assert_eq!(next.task.id, follow.id);
    assert!(db.project_grant(&next).unwrap().is_none());
}

#[test]
fn changed_or_missing_project_authority_fails_closed() {
    let (dir, db, root, sid) = setup(true);
    let top = db
        .submit_project(&root, None, "分工", &sid, Some(true), GRANT)
        .unwrap();
    db.decide(&take(&db), split(&["开发", "测试"])).unwrap();
    let child = take(&db);
    assert_eq!(db.project_grant(&child).unwrap().as_deref(), Some(GRANT));
    let mut forged = child.clone();
    forged.task.phase = Phase::Leaf;
    assert!(db.project_grant(&forged).is_err());
    assert!(db.record_project(&forged, "伪造阶段").is_err());
    let raw = rusqlite::Connection::open(dir.path().join("store.db")).unwrap();
    raw.execute("UPDATE assistants SET service_id=NULL WHERE id=?1", [&root])
        .unwrap();
    assert!(db.project_grant(&child).is_err());
    raw.execute(
        "UPDATE assistants SET service_id=?1 WHERE id=?2",
        [&sid, &root],
    )
    .unwrap();
    raw.execute("UPDATE tasks SET project=0 WHERE id=?1", [&top.id])
        .unwrap();
    assert!(db.project_grant(&child).is_err());
    raw.execute("UPDATE tasks SET project=1 WHERE id=?1", [&top.id])
        .unwrap();
    raw.execute("DELETE FROM project_grants", []).unwrap();
    assert!(db.project_grant(&child).is_err());
    db.cancel(&top.id).unwrap();
    assert!(db.project_grant(&child).is_err());
}

#[test]
fn reviews_follow_the_actual_tree_and_owner_options_stop_at_the_next_message() {
    let (dir, db, root, sid) = setup(true);
    let top = db
        .submit_reviewed(
            &root,
            None,
            "搭建项目",
            &sid,
            Some(true),
            ReviewOptions {
                autonomous: true,
                grant: Some("one-tree"),
            },
        )
        .unwrap();
    db.record_preapproval(&top.id, "用户授予限时项目预授权")
        .unwrap();
    let plan = take(&db);
    assert!(db.begin_review(&plan, "refused", "x", "project").is_err());
    db.decide(&plan, split(&["开发服务", "提供样例"])).unwrap();
    let mid = take(&db);
    let side = take(&db);
    db.decide(&mid, split(&["修改结构", "测试服务"])).unwrap();
    db.cancel(&side.task.id).unwrap();
    let first = take(&db);
    db.decide(&first, leaf()).unwrap();
    let job = take(&db);
    assert_eq!(job.task.phase, Phase::Leaf);
    assert!(job.task.autonomous && job.task.project);
    assert!(db.review_route(&plan).is_err());
    let route = db.review_route(&job).unwrap();
    assert_eq!(route.len(), 2);
    assert_eq!(route[0].assistant_id, mid.task.assistant_id);
    assert_eq!(route[0].prompt.as_deref(), Some("开发服务"));
    assert_eq!(route[1].assistant_id, root);
    assert_eq!(route[1].prompt.as_deref(), Some("搭建项目"));
    assert!(route.iter().all(|node| node.same_service));
    assert!(db.record_preapproval(&job.task.id, "冒用上级").is_err());
    db.begin_review(&job, "write", "tool-1", "project").unwrap();
    db.review_event(&job, "write", "上级建议交由用户判断")
        .unwrap();
    let follow = db
        .submit_queued(
            &job.task.assistant_id,
            job.task.session_id.as_deref(),
            "继续",
            &sid,
        )
        .unwrap();
    assert!(!follow.autonomous && !follow.project);
    db.record_preapproval(&top.id, "用户撤销本次预授权")
        .unwrap();
    drop(db);
    let db = Store::open(dir.path().join("store.db")).unwrap();
    assert_eq!(db.recover().unwrap(), 4);
    assert!(db.finish_review(&job, "write", "过期批准").is_err());
    assert!(db.record_preapproval(&top.id, "过期授权").is_err());
    let view = db.snapshot().unwrap();
    assert!(
        view.tasks
            .iter()
            .filter(|t| t.id != follow.id)
            .all(|t| t.autonomous)
    );
    assert!(
        view.events
            .iter()
            .any(|e| e.task_id == job.task.id && e.kind == "review" && e.detail.contains("已失效"))
    );
    let new = take(&db);
    assert_eq!(new.task.id, follow.id);
    db.decide(&new, leaf()).unwrap();
    let new = take(&db);
    let path = db.review_route(&new).unwrap();
    assert_eq!(path.len(), 2);
    assert!(path.iter().all(|node| node.prompt.is_none()));
    assert!(db.begin_review(&new, "write", "other", "question").is_err());
}

#[test]
fn codex_options_are_fixed_for_the_tree_and_expire_with_the_project() {
    let (dir, db, root, sid) = setup(true);
    let submit = |mode, grant| {
        db.submit_codex(
            &root,
            None,
            "分工",
            &sid,
            Some(true),
            ReviewOptions {
                autonomous: false,
                grant,
            },
            mode,
            true,
        )
    };
    assert!(submit(CodexMode::FullAccess, None).is_err());
    assert!(submit(CodexMode::FullAccess, Some("")).is_err());
    assert!(submit(CodexMode::Legacy, Some(GRANT)).is_err());
    assert!(db.snapshot().unwrap().sessions.is_empty());

    let top = submit(CodexMode::FullAccess, Some(GRANT)).unwrap();
    let follow = db
        .submit_codex(
            &root,
            top.session_id.as_deref(),
            "追问",
            &sid,
            None,
            ReviewOptions::default(),
            CodexMode::Manual,
            false,
        )
        .unwrap();
    db.decide(&take(&db), split(&["开发", "测试"])).unwrap();
    let mid = take(&db);
    db.decide(&mid, split(&["逻辑", "文档"])).unwrap();
    let leaf = take(&db);
    let snapshot = db.snapshot().unwrap();
    for task in snapshot.tasks.iter().filter(|t| t.id != follow.id) {
        assert!(task.project && task.assistant_interaction);
        assert_eq!(task.codex_mode, CodexMode::FullAccess);
        assert!(snapshot.events.iter().any(|e| e.task_id == task.id
            && e.kind == "review"
            && e.detail.contains("取消 Codex 文件和网络沙箱")));
    }
    assert!(!json!(snapshot).to_string().contains(GRANT));
    assert_eq!(db.project_grant(&leaf).unwrap().as_deref(), Some(GRANT));
    let mut forged = leaf.clone();
    forged.task.codex_mode = CodexMode::AutoReview;
    assert!(db.project_grant(&forged).is_err());
    let mut forged = leaf.clone();
    forged.task.assistant_interaction = false;
    assert!(db.project_grant(&forged).is_err());
    let path = dir.path().join("store.db");
    let raw = rusqlite::Connection::open(&path).unwrap();
    for sql in [
        "UPDATE tasks SET assistant_interaction=1 WHERE id=?1",
        "UPDATE tasks SET codex_mode='auto_review' WHERE id=?1",
    ] {
        assert!(raw.execute(sql, [&follow.id]).is_err());
    }
    let reopened = Store::open(&path).unwrap();
    assert_eq!(reopened.recover().unwrap(), 5);
    let next = take(&reopened);
    assert_eq!(next.task.id, follow.id);
    assert_eq!(json!(next.task)["codexMode"], "manual");
    assert_eq!(json!(next.task)["assistantInteraction"], false);
    assert!(reopened.project_grant(&next).unwrap().is_none());
}
