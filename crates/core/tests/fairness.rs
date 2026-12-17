use std::{
    collections::HashSet,
    sync::{Arc, Barrier},
    thread,
};
use thousandponds_core::*;
use uuid::Uuid;

#[test]
fn sixteen_claimants_serve_six_roots_before_repeating() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("fair.db")).unwrap();
    for _ in 0..6 {
        let root = store.create_assistant(None, "同名源泉", false).unwrap();
        let service = store
            .configure(
                &root.id,
                "https://test.invalid/v1/responses",
                "test",
                &Uuid::new_v4().to_string(),
                false,
            )
            .unwrap();
        for _ in 0..3 {
            store
                .submit_authorized(&root.id, None, "日程", &service.id)
                .unwrap();
        }
    }
    let barrier = Arc::new(Barrier::new(16));
    let handles: Vec<_> = (0..16)
        .map(|_| {
            let store = store.clone();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                store.claim(4, 2).unwrap()
            })
        })
        .collect();
    let leases: Vec<_> = handles
        .into_iter()
        .filter_map(|h| h.join().unwrap())
        .collect();
    assert_eq!(leases.len(), 4);
    let mut seen = HashSet::new();
    for lease in leases {
        assert!(seen.insert(lease.task.root_id.clone()));
        store.cancel(&lease.task.id).unwrap();
        assert!(!store.active(&lease).unwrap());
        assert!(store.finish(&lease, true, "迟到").is_err());
    }
    for _ in 0..2 {
        let lease = store.claim(4, 2).unwrap().unwrap();
        assert!(seen.insert(lease.task.root_id.clone()));
        store.finish(&lease, true, "完成").unwrap();
    }
    assert_eq!(seen.len(), 6);
    // Retain just one busy root to check that per-root slots still apply.
    let keep = seen.iter().next().unwrap();
    for t in store.snapshot().unwrap().tasks {
        if t.status == Status::Queued && &t.root_id != keep {
            store.cancel(&t.id).unwrap();
        }
    }
    assert!(store.claim(4, 1).unwrap().is_some());
    assert!(store.claim(4, 1).unwrap().is_none());
    assert!(store.claim(4, 2).unwrap().is_some());
}
