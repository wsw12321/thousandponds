use tempfile::{TempDir, tempdir};
use thousandponds_core::{Protocol, Provider, Service, Store};
use uuid::Uuid;

fn id() -> String {
    Uuid::new_v4().to_string()
}

fn fixture() -> (TempDir, Store, Provider, String) {
    let dir = tempdir().unwrap();
    let db = Store::open(dir.path().join("store.db")).unwrap();
    let p = Provider {
        id: id(),
        name: "主服务".into(),
        protocol: Protocol::Openai,
        url: "https://first.invalid/v1/responses".into(),
        models: vec!["listed".into()],
        custom_models: vec!["custom".into(), "another".into()],
        default_model: "listed".into(),
        is_default: false,
    };
    let key = id();
    db.save_provider(&p, &key, None, true).unwrap();
    (dir, db, p, key)
}

fn second(db: &Store) -> Provider {
    let p = Provider {
        id: id(),
        name: "另一个供应商".into(),
        protocol: Protocol::Claude,
        url: "https://second.invalid/v1/messages".into(),
        models: vec![],
        custom_models: vec!["manual".into()],
        default_model: "manual".into(),
        is_default: false,
    };
    db.save_provider(&p, &id(), None, true).unwrap();
    p
}

fn binding(db: &Store, assistant_id: &str) -> Service {
    let owner = db
        .snapshot()
        .unwrap()
        .assistants
        .into_iter()
        .find(|a| a.id == assistant_id)
        .unwrap();
    db.runtime_service(&owner.service_id.unwrap())
        .unwrap()
        .service
}

#[test]
fn selections_survive_default_changes_and_reopen() {
    let (dir, db, mut p, key) = fixture();
    let q = second(&db);
    let original = db.create_assistant(None, "原有助手", false).unwrap();
    let first = binding(&db, &original.id);
    assert_eq!(first.provider_id.as_ref(), Some(&p.id));
    assert_eq!(first.model, "listed");
    assert!(!first.allow_delegation);

    p.default_model = "custom".into();
    db.save_provider(&p, &key, Some(&key), false).unwrap();
    let child = db
        .create_assistant(Some(&original.id), "新助手", false)
        .unwrap();
    assert_eq!(binding(&db, &child.id).model, "custom");
    db.set_default_provider(&q.id).unwrap();
    assert!(db.set_default_provider("missing").is_err());
    drop(db);

    let db = Store::open(dir.path().join("store.db")).unwrap();
    assert_eq!(binding(&db, &original.id).id, first.id);
    let other = db.create_assistant(None, "新源泉", false).unwrap();
    let service = binding(&db, &other.id);
    assert_eq!(service.protocol, Protocol::Claude);
    assert_eq!(service.url, q.url);
    assert_eq!(service.model, "manual");
    let explicit = db
        .create_with_provider(None, "另选", false, Some(&p.id), Some("another"), true)
        .unwrap();
    assert_eq!(binding(&db, &explicit.id).model, "another");
    db.bind_provider(&original.id, &q.id, "manual", false)
        .unwrap();
    assert_eq!(binding(&db, &original.id).provider_id, Some(q.id));
    let view = serde_json::to_string(&db.snapshot().unwrap()).unwrap();
    assert!(!view.contains(&key));
    assert!(!view.contains("credential_ref"));
}

#[test]
fn invalid_catalog_or_selection_cannot_partially_apply() {
    let (_dir, db, p, key) = fixture();
    let owner = db.create_assistant(None, "原有助手", false).unwrap();
    let before = serde_json::to_value(db.snapshot().unwrap()).unwrap();
    for (provider, model) in [("missing", "listed"), (&p.id[..], "missing")] {
        assert!(
            db.create_with_provider(None, "失败", false, Some(provider), Some(model), false)
                .is_err()
        );
        assert!(db.bind_provider(&owner.id, provider, model, false).is_err());
    }
    for invalid in [
        Provider {
            default_model: "missing".into(),
            ..p.clone()
        },
        Provider {
            custom_models: vec!["listed".into()],
            ..p.clone()
        },
        Provider {
            custom_models: vec!["bad id".into()],
            ..p.clone()
        },
        Provider {
            url: "http://first.invalid/v1".into(),
            ..p.clone()
        },
        // The catalog is valid on its own, but an assistant still uses "listed".
        Provider {
            models: vec![],
            default_model: "custom".into(),
            ..p.clone()
        },
    ] {
        assert!(db.save_provider(&invalid, &id(), Some(&key), true).is_err());
    }
    assert_eq!(
        before,
        serde_json::to_value(db.snapshot().unwrap()).unwrap()
    );
    assert!(db.unbound_credentials().unwrap().is_empty());
}

#[test]
fn rotate_all_roots_together_without_crossing_grant_boundaries() {
    let (_dir, db, p, key) = fixture();
    let root = db.create_assistant(None, "甲", false).unwrap();
    let child = db.create_assistant(Some(&root.id), "甲一", false).unwrap();
    let other = db.create_assistant(None, "乙", false).unwrap();
    let sid = root.service_id.unwrap();
    assert_eq!(child.service_id.as_ref(), Some(&sid));
    assert_ne!(other.service_id.as_ref(), Some(&sid));
    assert!(db.bind_service(&other.id, Some(&sid)).is_err());
    db.bind_provider(&child.id, &p.id, "listed", true).unwrap();
    assert_ne!(binding(&db, &child.id).id, sid);
    db.bind_provider(&child.id, &p.id, "listed", false).unwrap();
    assert_eq!(binding(&db, &child.id).id, sid);

    let task = db.submit(&root.id, None, "执行").unwrap();
    let replacement = id();
    assert!(
        db.save_provider(&p, &replacement, Some(&key), true)
            .is_err()
    );
    assert!(db.bind_provider(&root.id, &p.id, "custom", false).is_err());
    assert!(db.unbound_credentials().unwrap().is_empty());
    let lease = db.claim(1, 1).unwrap().unwrap();
    assert_eq!(db.context(&lease).unwrap().service.credential_ref, key);
    db.finish(&lease, true, "完成").unwrap();

    db.save_provider(&p, &replacement, Some(&key), true)
        .unwrap();
    assert!(db.save_provider(&p, &id(), Some(&key), true).is_err());
    let rotated = binding(&db, &root.id);
    assert_ne!(rotated.id, sid);
    assert_eq!(binding(&db, &child.id).id, rotated.id);
    assert_ne!(binding(&db, &other.id).id, other.service_id.unwrap());
    assert!(db.runtime_service(&sid).is_err());
    assert!(
        db.submit_authorized(&root.id, None, "过期授权", &sid)
            .is_err()
    );
    assert!(
        db.submit(&root.id, task.session_id.as_deref(), "旧会话")
            .is_err()
    );
    for s in db.snapshot().unwrap().services {
        assert_eq!(
            db.runtime_service(&s.id).unwrap().credential_ref,
            replacement
        );
    }
    assert_eq!(db.unbound_credentials().unwrap(), [key]);
}

#[test]
fn deleting_provider_requires_unbinding_but_preserves_history_and_cleanup() {
    let (dir, db, p, key) = fixture();
    let q = second(&db);
    let owner = db.create_assistant(None, "助手", false).unwrap();
    let task = db.submit(&owner.id, None, "保留历史").unwrap();
    db.finish(&db.claim(1, 1).unwrap().unwrap(), true, "已完成")
        .unwrap();
    assert!(db.delete_provider(&p.id).is_err());
    db.bind_service(&owner.id, None).unwrap();
    assert!(db.unbound_credentials().unwrap().is_empty());
    db.delete_provider(&p.id).unwrap();
    drop(db);

    let db = Store::open(dir.path().join("store.db")).unwrap();
    let view = db.snapshot().unwrap();
    assert_eq!(view.providers.len(), 1);
    assert!(view.providers[0].is_default);
    assert_eq!(view.providers[0].id, q.id);
    assert_eq!(view.tasks[0].id, task.id);
    assert_eq!(view.tasks[0].result.as_deref(), Some("已完成"));
    assert_eq!(
        db.unbound_credentials().unwrap(),
        std::slice::from_ref(&key)
    );
    db.forget_credential(&key).unwrap();
    assert!(db.unbound_credentials().unwrap().is_empty());
    db.delete_provider(&q.id).unwrap();
    assert!(
        db.create_assistant(None, "待配置", false)
            .unwrap()
            .service_id
            .is_none()
    );
}

#[test]
fn v1_binding_keeps_its_original_endpoint_and_credentials() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("existing.db");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(include_str!("../src/schema.sql"))
        .unwrap();
    let reference = id();
    old.execute_batch(
        "INSERT INTO assistants(id,root_id,name,deletable,depth,created_at)
                       VALUES('a','a','原有助手',0,1,1);",
    )
    .unwrap();
    old.execute(
        "INSERT INTO services(id,root_id,url,model,allow_delegation,credential_ref,created_at)
                 VALUES('s','a','https://legacy.invalid/custom','legacy',0,?1,1)",
        [&reference],
    )
    .unwrap();
    old.execute("UPDATE assistants SET service_id='s' WHERE id='a'", [])
        .unwrap();
    drop(old);
    let db = Store::open(path).unwrap();
    second(&db);
    let old = db.runtime_service("s").unwrap();
    assert_eq!(old.credential_ref, reference);
    assert_eq!(old.service.protocol, Protocol::Openai);
    assert_eq!(old.service.provider_id, None);
    assert_eq!(old.service.url, "https://legacy.invalid/custom");
    assert_eq!(
        db.submit("a", None, "继续").unwrap().service_id.as_deref(),
        Some("s")
    );
}
