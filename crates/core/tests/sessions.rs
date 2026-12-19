use rusqlite::Connection;
use thousandponds_core::{CodexMode, CodexSource, Phase, Status, Store};

fn legacy(path: &std::path::Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.execute_batch(include_str!("../src/schema.sql")).unwrap();
    db.execute_batch(
        "INSERT INTO assistants(id,root_id,name,deletable,depth,created_at)
            VALUES('top','top','上级',0,1,1);
         INSERT INTO services(id,root_id,url,model,allow_delegation,credential_ref,created_at)
            VALUES('s','top','https://example.invalid/v1/responses','model',1,'fixture',1);
         UPDATE assistants SET service_id='s';
         INSERT INTO assistants(id,root_id,parent_id,name,deletable,service_id,depth,created_at)
            VALUES('sub','top','top','下级',0,'s',2,2);
         INSERT INTO sessions VALUES('original','top','s',2);
         INSERT INTO tasks(id,root_id,assistant_id,initiator_id,parent_id,tree_id,session_id,
            service_id,backend,prompt,status,created_at,updated_at) VALUES
            ('p','top','top',NULL,NULL,'p','original','s','responses','父任务','waiting',2,2),
            ('c','top','sub','top','p','p',NULL,'s','responses','分派内容','interrupted',3,3);
         INSERT INTO sessions VALUES('newer','sub','s',4);
         INSERT INTO tasks(id,root_id,assistant_id,tree_id,session_id,service_id,backend,
            prompt,status,result,created_at,updated_at)
            VALUES('latest','top','sub','latest','newer','s','responses','新消息','succeeded','答复',4,4);
         INSERT INTO tool_calls(task_id,call_id,output,child_id) VALUES('p','assign','[]','c');
         INSERT INTO events(task_id,kind,detail,created_at) VALUES('c','queued','原事件',3);",
    )
    .unwrap();
    db
}

#[test]
fn v1_assignment_becomes_a_durable_session_and_blocks_early_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v1.db");
    drop(legacy(&path));
    let store = Store::open(&path).unwrap();
    let view = store.snapshot().unwrap();
    assert_eq!(view.sessions.len(), 3);
    assert_eq!(view.sessions.last().unwrap().id, "newer");
    assert_eq!(view.events[0].detail, "原事件");
    let child = &view.tasks[1];
    assert_eq!(child.phase, Phase::Standard);
    assert_eq!(child.initiator_id.as_deref(), Some("top"));
    assert_eq!(child.parent_id.as_deref(), Some("p"));
    let session = child.session_id.as_deref();
    assert!(session.is_some() && session != Some("original"));
    assert!(store.submit_queued("top", session, "冒领", "s").is_err());
    assert!(store.submit("sub", session, "抢跑").is_err());
    let followup = store
        .submit_queued("sub", session, "定向追问", "s")
        .unwrap();
    assert!(followup.initiator_id.is_none() && followup.parent_id.is_none());
    assert!(store.claim(4, 2).unwrap().is_none());
    drop(store);

    let store = Store::open(&path).unwrap();
    assert_eq!(store.snapshot().unwrap().sessions.len(), 3);
    store.retry("c").unwrap();
    let first = store.claim(4, 2).unwrap().unwrap();
    assert_eq!(first.task.id, "c");
    assert!(store.claim(4, 2).unwrap().is_none());
    store.finish(&first, true, "分派答复").unwrap();
    let parent = store.claim(4, 2).unwrap().unwrap();
    assert_eq!(parent.task.id, "p");
    let next = store.claim(4, 2).unwrap().unwrap();
    assert_eq!(next.task.id, followup.id);
    let history = store.context(&next).unwrap().history;
    assert_eq!(history[0]["content"], "分派内容");
    assert_eq!(history[1]["content"], "分派答复");
    assert_eq!(history[2]["content"], "定向追问");
    store.finish(&next, true, "私下答复").unwrap();
    let parent_context = serde_json::to_string(&store.context(&parent).unwrap().history).unwrap();
    assert!(parent_context.contains("分派答复") && !parent_context.contains("私下答复"));
    store.finish(&parent, true, "完成").unwrap();
    assert!(
        store
            .snapshot()
            .unwrap()
            .tasks
            .iter()
            .all(|t| t.status == Status::Succeeded)
    );
}

#[test]
fn upgrading_sessions_preserves_the_existing_desktop_codex_choice() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desktop-v1.db");
    legacy(&path)
        .execute_batch(
            "CREATE TABLE desktop_codex (
                 id INTEGER PRIMARY KEY CHECK(id=1),
                 source TEXT NOT NULL CHECK(source IN ('bundled','local'))
             ) STRICT;
             INSERT INTO desktop_codex VALUES(1,'local');",
        )
        .unwrap();
    let store = Store::open(&path).unwrap();
    assert_eq!(store.codex_source().unwrap(), CodexSource::Local);
    assert_eq!(store.snapshot().unwrap().sessions.len(), 3);
}

#[test]
fn broken_foreign_key_rolls_back_migration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("broken.db");
    let old = legacy(&path);
    old.execute_batch("PRAGMA foreign_keys=OFF; UPDATE events SET task_id='missing';")
        .unwrap();
    assert!(Store::open(&path).is_err());
    assert_eq!(
        old.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        old.query_row("SELECT count(*) FROM sessions", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn v2_tasks_and_sessions_migrate_without_project_access() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v2.db");
    let db = legacy(&path);
    db.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    db.execute_batch(include_str!("../src/sessions_v2.sql"))
        .unwrap();
    db.execute("UPDATE tasks SET phase='leaf' WHERE id='c'", [])
        .unwrap();
    let store = Store::open(&path).unwrap();
    assert_eq!(
        db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0))
            .unwrap(),
        5
    );
    let view = store.snapshot().unwrap();
    assert_eq!(view.tasks.len(), 3);
    assert!(view.tasks.iter().all(|task| !task.project));
    assert_eq!(view.tasks[1].phase, Phase::Leaf);
    assert_eq!(view.tasks[2].result.as_deref(), Some("答复"));
    assert_eq!(store.recover().unwrap(), 0);
    store.retry("c").unwrap();
    let active = store.claim(4, 2).unwrap().unwrap();
    assert!(store.project_grant(&active).unwrap().is_none());
}

#[test]
fn v3_upgrade_preserves_the_tree_and_defaults_to_owner_guidance() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v3.db");
    let db = legacy(&path);
    db.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    db.execute_batch(include_str!("../src/sessions_v2.sql"))
        .unwrap();
    db.execute_batch(include_str!("../src/projects_v3.sql"))
        .unwrap();
    let store = Store::open(&path).unwrap();
    let view = store.snapshot().unwrap();
    assert!(view.tasks.iter().all(|task| !task.autonomous));
    store.retry("c").unwrap();
    let child = store.claim(1, 1).unwrap().unwrap();
    assert_eq!(
        store.review_route(&child).unwrap()[0].prompt.as_deref(),
        Some("父任务")
    );
    store
        .begin_review(&child, "question", "call", "question")
        .unwrap();
    store.finish_review(&child, "question", "已答复").unwrap();
}

#[test]
fn v4_queue_and_interrupted_tree_keep_legacy_settings_after_upgrade() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v4.db");
    let db = legacy(&path);
    db.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    for migration in [
        include_str!("../src/sessions_v2.sql"),
        include_str!("../src/projects_v3.sql"),
        include_str!("../src/reviews_v4.sql"),
    ] {
        db.execute_batch(migration).unwrap();
    }
    db.execute_batch(
        "UPDATE tasks SET status='queued', result=NULL WHERE id='latest';
         UPDATE tasks SET autonomous=1 WHERE tree_id='p';",
    )
    .unwrap();
    let store = Store::open(&path).unwrap();
    assert_eq!(store.recover().unwrap(), 0);
    let queued = store.claim(1, 1).unwrap().unwrap();
    assert_eq!(queued.task.id, "latest");
    assert_eq!(queued.task.codex_mode, CodexMode::Legacy);
    assert!(!queued.task.assistant_interaction && !queued.task.project);
    store.finish(&queued, true, "答复").unwrap();
    store.retry("c").unwrap();
    for id in ["c", "p"] {
        let job = store.claim(1, 1).unwrap().unwrap();
        assert_eq!(job.task.id, id);
        assert_eq!(job.task.codex_mode, CodexMode::Legacy);
        assert!(job.task.autonomous && !job.task.assistant_interaction);
        store.finish(&job, true, "完成").unwrap();
    }
}
