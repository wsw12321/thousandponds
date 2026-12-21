//! Selection, binding and live checks use real temporary directories.
use super::*;
use std::{fs, path::Path};
use thousandponds_core::ReviewOptions;

fn directory(base: &Path, name: &str) -> PathBuf {
    let mut path = base.canonicalize().unwrap();
    for part in name.split('/') {
        path.push(part);
    }
    #[cfg(windows)]
    crate::windows_storage::ensure_private(&path).unwrap();
    #[cfg(unix)]
    fs::create_dir_all(&path).unwrap();
    path
}

fn policy() -> Preapproval {
    serde_json::from_value(json!({
        "writePaths":["a.js"], "commands":[], "minutes":10,
    }))
    .unwrap()
}

#[test]
fn append_reissues_the_token_and_never_combines_consent() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path().join("state.db")).unwrap();
    let projects = Projects::default();
    let first = directory(dir.path(), "one");
    let second = directory(dir.path(), "other/two");
    let nested = directory(&first, "child");
    let old = projects
        .pick(&db, None, std::slice::from_ref(&first))
        .unwrap();
    let id = old["id"].as_str().unwrap();
    assert_eq!(old["pendingTrust"], old["paths"]);
    assert!(
        projects
            .pick(&db, Some(id), std::slice::from_ref(&second))
            .is_err()
    );
    projects.decide_trust(&db, id, true).unwrap();
    assert!(projects.pick(&db, None, &[]).is_err());
    assert!(
        projects
            .pick(&db, Some(id), &[first.clone(), second.clone()])
            .is_err()
    );
    assert!(
        projects
            .pick(&db, Some(id), std::slice::from_ref(&nested))
            .is_err()
    );
    assert!(projects.pick(&db, None, &[nested, first.clone()]).is_err());
    assert!(
        projects
            .pick(&db, None, &[first.clone(), second.join("missing")])
            .is_err()
    );
    let selection = projects
        .pick(&db, Some(id), std::slice::from_ref(&second))
        .unwrap();
    assert_eq!(selection["paths"].as_array().unwrap().len(), 2);
    assert_eq!(selection["paths"][0], old["path"]);
    assert!(selection["paths"][1].as_str().unwrap().ends_with("two"));
    let current = selection["id"].as_str().unwrap().to_owned();
    assert_ne!(current, id);
    assert_eq!(selection["pendingTrust"], json!([selection["paths"][1]]));
    projects.decide_trust(&db, &current, false).unwrap();
    assert!(projects.decide_trust(&db, &current, true).is_err());
    let again = projects
        .pick(&db, Some(id), std::slice::from_ref(&second))
        .unwrap();
    let current = again["id"].as_str().unwrap().to_owned();
    projects.decide_trust(&db, &current, true).unwrap();
    assert!(projects.pick(&db, Some(id), &[first]).is_err());
    let invalid = |_: &str| panic!("unexpected authorization");
    assert!(
        projects
            .submit(id.into(), None, &db, true, invalid)
            .is_err()
    );
    assert!(
        projects
            .submit(current.clone(), None, &db, false, invalid)
            .is_err()
    );
    assert!(
        projects
            .submit(current.clone(), Some(policy()), &db, true, invalid)
            .is_err()
    );
    fs::rename(&second, second.with_file_name("moved")).unwrap();
    assert!(
        projects
            .submit(current.clone(), None, &db, true, invalid)
            .is_err()
    );
    directory(dir.path(), "other/two");
    assert!(projects.submit(current, None, &db, true, invalid).is_err());
}

#[test]
fn multi_root_identifiers_are_explicit_and_do_not_expose_ancestors() {
    let dir = tempfile::tempdir().unwrap();
    let a = directory(dir.path(), "private-parent/first");
    let b = directory(dir.path(), "second");
    fs::create_dir(a.join(".git")).unwrap();
    fs::write(a.join("file.txt"), "first").unwrap();
    fs::write(b.join("file.txt"), "second").unwrap();
    let mut roots = Roots::default();
    roots.extend(&[a, b.clone()]).unwrap();
    assert_eq!(roots.listing(), "@1/.  first\n@2/.  second");
    for invalid in [
        "",
        ".",
        "file.txt",
        "@1",
        "@0/file.txt",
        "@3/file.txt",
        "@1/",
        "@02/file.txt",
        "@+2/file.txt",
        "@2\\file.txt",
        "/file.txt",
    ] {
        assert!(roots.target(invalid).is_err(), "{invalid}");
    }
    for invalid in [
        "@2/../first/file.txt",
        "@1/.git/config",
        "@2//file.txt",
        "@2/.env",
    ] {
        let (root, name) = roots.target(invalid).unwrap();
        assert!(root.read(name).is_err());
        assert!(root.previous(name).is_err());
    }
    let (root, name) = roots.target("@2/file.txt").unwrap();
    assert_eq!(root.read(name).unwrap(), "second");
    let (root, command) = roots.target("@1/node_test").unwrap();
    assert_eq!(root.read("file.txt").unwrap(), "first");
    assert_eq!(sandbox::command(command).unwrap(), ["node", "--test"]);
    // The grant follows the selected directory, independent of Git metadata.
    fs::create_dir(b.join(".git")).unwrap();
    roots.check().unwrap();
}

#[test]
fn no_mode_can_expand_a_scoped_or_revoked_grant() {
    let dir = tempfile::tempdir().unwrap();
    let root = directory(dir.path(), "authorized");
    let db = Store::open(dir.path().join("state.db")).unwrap();
    let projects = Projects::default();
    let owner = db.create_assistant(None, "test", false).unwrap();
    let service = db
        .configure(
            &owner.id,
            "https://example.invalid/v1/responses",
            "model",
            &Uuid::new_v4().to_string(),
            true,
        )
        .unwrap();
    for (mode, limited, direct) in [
        (CodexMode::AutoReview, false, true),
        (CodexMode::AutoReview, true, false),
        (CodexMode::Manual, false, false),
        (CodexMode::FullAccess, false, true),
    ] {
        let id = pick_confirmed(&projects, &db, &root);
        let tree = projects
            .submit(id, limited.then(policy), &db, true, |grant| {
                db.submit_codex(
                    &owner.id,
                    None,
                    "开发",
                    &service.id,
                    None,
                    ReviewOptions {
                        autonomous: false,
                        grant: Some(grant),
                    },
                    mode,
                    true,
                )
            })
            .unwrap();
        let lease = db.claim(1, 1).unwrap().unwrap();
        assert_eq!(projects.paths(&db, &lease).unwrap().len(), 1);
        assert_eq!(projects.permits_write(&tree, "b.js"), direct);
        assert!(!projects.permits_write(&tree, ".env"));
        assert_eq!(
            projects.guidance_scope(&tree).unwrap(),
            json!({
                "rootCount":1, "directWrites":direct,
                "scopedWriteReview":limited, "scopedCommandReview":false
            })
        );
        if limited {
            projects.revoke(&db, &tree).unwrap();
            assert_eq!(
                projects.guidance_scope(&tree).unwrap()["scopedWriteReview"],
                false
            );
            assert!(!projects.permits_write(&tree, "a.js"));
            assert!(!projects.permits_write(&tree, "b.js"));
        }
        projects.cancel(&db, &tree).unwrap();
        assert!(projects.guidance_scope(&tree).is_err());
        assert!(projects.paths(&db, &lease).is_err());
        assert!(!projects.permits_write(&tree, "b.js"));
    }
}

pub(super) fn pick_confirmed(projects: &Projects, db: &Store, path: &Path) -> String {
    let project = projects.pick(db, None, &[path.to_owned()]).unwrap();
    let id = project["id"].as_str().unwrap();
    if project["pendingTrust"] != json!([]) {
        projects.decide_trust(db, id, true).unwrap();
    }
    id.to_owned()
}

#[test]
fn trust_is_not_a_git_permission_or_location_test() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path().join("state.db")).unwrap();
    let projects = Projects::default();
    for name in [
        ".ssh/repo",
        ".aws",
        ".codex/private",
        ".git/objects",
        ".github/workflows",
        "credentials",
        "secrets/src",
        "oauth/personal",
        "com.water555.thousandponds",
    ] {
        let other = directory(dir.path(), name);
        fs::write(other.join(".git"), "gitdir: ../worktree").unwrap();
        pick_confirmed(&projects, &db, &other);
    }
    assert!(
        projects
            .pick(&db, None, &[dir.path().join("state.db")])
            .is_err()
    );
    assert!(
        projects
            .pick(&db, None, &[dir.path().join("missing")])
            .is_err()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let public = directory(dir.path(), "public");
        fs::set_permissions(&public, fs::Permissions::from_mode(0o777)).unwrap();
        symlink("missing", public.join(".git")).unwrap();
        pick_confirmed(&projects, &db, &public);
        for path in [std::env::home_dir().unwrap(), "/usr".into(), "/".into()] {
            let selection = projects.pick(&db, None, &[path]).unwrap();
            assert_eq!(selection["pendingTrust"], selection["paths"]);
            projects
                .decide_trust(&db, selection["id"].as_str().unwrap(), true)
                .unwrap();
        }
    }
}

#[test]
fn inherited_trust_survives_restart_but_never_expands_the_grant() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("state.db");
    let parent = directory(dir.path(), "app");
    let child = directory(&parent, "nested/project");
    let sibling = directory(dir.path(), "app2");
    let db = Store::open(&file).unwrap();
    let projects = Projects::default();
    let pick = projects
        .pick(&db, None, std::slice::from_ref(&parent))
        .unwrap();
    let pending = pick["id"].as_str().unwrap();
    let never = |_: &str| panic!("unconfirmed project must not submit");
    assert!(
        projects
            .submit(pending.to_owned(), None, &db, true, never)
            .is_err()
    );
    projects.decide_trust(&db, pending, false).unwrap();
    assert!(projects.decide_trust(&db, pending, true).is_err());
    assert!(db.trusted_projects().unwrap().is_empty());
    let old = pick_confirmed(&projects, &db, &parent);
    assert!(projects.decide_trust(&db, &old, true).is_err());
    drop(projects);
    drop(db);

    let db = Store::open(&file).unwrap();
    let projects = Projects::default();
    assert!(projects.submit(old, None, &db, true, never).is_err());
    let project = projects
        .pick(&db, None, std::slice::from_ref(&child))
        .unwrap();
    assert_eq!(project["pendingTrust"], json!([]));
    assert_eq!(project["paths"].as_array().unwrap().len(), 1);
    assert_eq!(
        Path::new(project["path"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        child.canonicalize().unwrap()
    );
    let other = projects.pick(&db, None, &[sibling]).unwrap();
    assert_eq!(other["pendingTrust"], other["paths"]);
    let entries = db.trusted_projects().unwrap();
    assert_eq!(entries.len(), 1);
    projects.revoke_trust(&db, &entries[0].id).unwrap();
    assert!(
        projects
            .submit(
                project["id"].as_str().unwrap().to_owned(),
                None,
                &db,
                true,
                never
            )
            .is_err()
    );
    let fresh = projects.pick(&db, None, &[child]).unwrap();
    assert_eq!(fresh["pendingTrust"], fresh["paths"]);
}

#[cfg(unix)]
#[test]
fn links_and_replaced_directories_never_transfer_trust() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path().join("state.db")).unwrap();
    let projects = Projects::default();
    let parent = directory(dir.path(), "repo");
    let child = directory(&parent, "child");
    let outside = directory(dir.path(), "outside");
    let alias = parent.join("alias");
    pick_confirmed(&projects, &db, &parent);
    let pick = |path: &Path| projects.pick(&db, None, &[path.to_owned()]).unwrap();
    symlink(&outside, &alias).unwrap();
    let offer = trust::PreparedProjects::new(std::slice::from_ref(&alias)).unwrap();
    let pending = pick(&alias);
    assert_eq!(pending["pendingTrust"], json!([outside]));
    fs::remove_file(&alias).unwrap();
    symlink(&child, &alias).unwrap();
    assert!(projects.claim(&db, offer).is_err());
    assert!(
        projects
            .decide_trust(&db, pending["id"].as_str().unwrap(), true)
            .is_err()
    );
    let inherited = pick(&alias);
    assert_eq!(inherited["pendingTrust"], json!([]));
    assert_eq!(inherited["path"], json!(child));
    fs::remove_file(&alias).unwrap();
    symlink(&outside, &alias).unwrap();
    assert!(
        projects
            .submit(
                inherited["id"].as_str().unwrap().to_owned(),
                None,
                &db,
                true,
                |_| panic!("changed alias submitted")
            )
            .is_err()
    );
    pick_confirmed(&projects, &db, &alias);
    assert_eq!(pick(&outside)["pendingTrust"], json!([]));
    fs::rename(&parent, dir.path().join("moved")).unwrap();
    let replaced = directory(dir.path(), "repo/child");
    let fresh = pick(&replaced);
    assert_eq!(fresh["pendingTrust"], fresh["paths"]);
    assert_eq!(db.trusted_projects().unwrap().len(), 2);
}
