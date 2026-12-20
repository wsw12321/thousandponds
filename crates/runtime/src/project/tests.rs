//! Selection, binding and live checks use real temporary directories.
use super::*;
use std::fs;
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
    let old = projects.select(&first).unwrap();
    let id = old["id"].as_str().unwrap();
    assert!(projects.select_many(&[]).is_err());
    assert!(
        projects
            .append(id, &[first.clone(), second.clone()])
            .is_err()
    );
    assert!(projects.append(id, std::slice::from_ref(&nested)).is_err());
    assert!(projects.select_many(&[nested, first.clone()]).is_err());
    assert!(
        projects
            .select_many(&[first.clone(), second.join("missing")])
            .is_err()
    );
    let selection = projects.append(id, std::slice::from_ref(&second)).unwrap();
    assert_eq!(selection["paths"].as_array().unwrap().len(), 2);
    assert_eq!(selection["paths"][0], old["path"]);
    assert!(selection["paths"][1].as_str().unwrap().ends_with("two"));
    let current = selection["id"].as_str().unwrap().to_owned();
    assert_ne!(current, id);
    assert!(projects.append(id, &[first]).is_err());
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
    // Changing one marker invalidates the *whole* set, including the other root.
    fs::create_dir(b.join(".git")).unwrap();
    assert!(roots.check().is_err());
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
        let id = projects.select(&root).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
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

#[test]
fn reject_sensitive_roots_and_invalid_git_markers() {
    let dir = tempfile::tempdir().unwrap();
    let safe = directory(dir.path(), "safe");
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
    ] {
        let other = directory(dir.path(), name);
        assert!(projects.select_many(&[safe.clone(), other]).is_err());
    }
    let other = directory(dir.path(), "other");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let alias = other.with_file_name("link");
        symlink(&other, &alias).unwrap();
        assert!(projects.select_many(&[safe.clone(), alias]).is_err());
        let public = directory(dir.path(), "public");
        fs::set_permissions(&public, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(projects.select_many(&[safe.clone(), public]).is_err());
        symlink(&safe, other.join(".git")).unwrap();
    }
    #[cfg(windows)]
    fs::write(other.join(".git"), "gitdir: ../safe").unwrap();
    assert!(projects.select_many(&[safe, other]).is_err());
}

#[cfg(unix)]
#[test]
fn a_private_agent_profile_cannot_be_selected_or_appended() {
    let dir = tempfile::tempdir().unwrap();
    let safe = directory(dir.path(), "ordinary");
    let projects = Projects::default();
    let selected = projects.select(&safe).unwrap();
    let id = selected["id"].as_str().unwrap();
    let profile = crate::interactive::profile().unwrap();
    let private = profile.path().canonicalize().unwrap();
    for path in [
        private.clone(),
        private.join("config"),
        private.join("work"),
    ] {
        fs::create_dir_all(&path).unwrap();
        assert!(projects.select_many(&[safe.clone(), path.clone()]).is_err());
        assert!(projects.append(id, &[path]).is_err());
    }
    let second = directory(dir.path(), "thousandponds-tui-example");
    let appended = projects.append(id, &[second]).unwrap();
    assert_eq!(appended["paths"].as_array().unwrap().len(), 2);
}
