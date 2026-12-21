//! Only run with scripts/windows_projects.ps1 on a disposable Windows runner.
#![cfg(windows)]

use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File},
    io::ErrorKind,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};
use thousandponds_core::{Lease, Store};
use thousandponds_runtime::{
    app::{Autostart, Desktop},
    cli::CliGrants,
    credentials::{ApiKey, Vault},
    responses::TurnError,
    worker::{Job, Runtime},
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, READ_CONTROL,
};

// Keep the real desktop dispatcher, queue, project grants and filesystem. No
// credential manager, network requests, CLI, or sandbox support required.
struct Offline;
impl Autostart for Offline {
    fn enabled(&self) -> Option<bool> {
        None
    }
    fn set_enabled(&self, _: bool) -> Result<(), String> {
        unreachable!()
    }
}

impl Vault for Offline {
    fn supported(&self) -> bool {
        true
    }
    fn save(&self, _: &str, _: &str, _: ApiKey) -> Result<String, String> {
        Ok(uuid::Uuid::new_v4().to_string())
    }
    fn read(&self, _: &str, _: &str, _: &str) -> Result<ApiKey, String> {
        ApiKey::new("picker-fixture-only".into())
    }
    fn delete(&self, _: &str) -> Result<(), String> {
        unreachable!()
    }
}

impl Runtime for Offline {
    fn agent(&self, job: &Job<'_>) -> Result<Option<String>, TurnError> {
        job.project_call(
            "edit",
            "project_write",
            &json!({"path":"main.js","content":"export default 42;\n"}),
        )?;
        Ok(Some("done".into()))
    }
    fn cli(&self, _: &Store, _: &Lease) -> Result<String, TurnError> {
        unreachable!()
    }
}

fn send(app: &Desktop, request: Value) -> Value {
    let reply = app.dispatch(request);
    assert_eq!(reply["ok"], true, "{reply}");
    reply
}

fn snapshot(app: &Desktop) -> Value {
    send(app, json!({"op":"snapshot"}))["snapshot"].take()
}

fn edit(app: &Desktop, request: Value, directory: &Path, expected: &str) {
    let file = directory.join("main.js");
    assert!(!file.exists());
    let id = send(app, request)["id"].take();
    let start = Instant::now();
    loop {
        let view = snapshot(app);
        let task = view["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == id)
            .unwrap();
        if !matches!(task["status"].as_str(), Some("queued" | "running")) {
            assert_eq!(task["status"], expected, "{task}");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(20), "{task}");
        thread::sleep(Duration::from_millis(25));
    }
    if expected == "succeeded" {
        assert_eq!(fs::read_to_string(file).unwrap(), "export default 42;\n");
    } else {
        assert!(!file.exists());
    }
}

#[test]
#[ignore = "requires a disposable standard-user profile"]
fn windows_picker_authorization() {
    let folder = |key| PathBuf::from(env::var_os(key).unwrap());
    let projects = folder("PONDS_TEST_PROJECTS");
    let limited = folder("PONDS_TEST_PARENT");
    let open = |access| {
        File::options()
            .access_mode(access)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&limited)
    };
    open(FILE_READ_ATTRIBUTES).unwrap();
    assert_eq!(
        open(FILE_READ_ATTRIBUTES | READ_CONTROL)
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    println!("PASS ancestor allows attributes, denies READ_CONTROL");
    let launch = || {
        Desktop::with_runtime(
            &folder("PONDS_TEST_PROFILE"),
            Offline,
            Arc::new(Offline),
            Arc::new(Offline),
            CliGrants::unavailable(),
        )
        .unwrap()
    };
    let app = launch();
    let confirm = |pick: &Value| json!({"op":"confirm_project_trust","projectId":pick["id"]});
    let cancel = |pick: &Value| json!({"op":"cancel_project_trust","projectId":pick["id"]});
    for parent in [&projects, &limited] {
        let plain = parent.join("plain");
        let git = parent.join("git-project");
        assert!(!plain.join(".git").exists() && git.join(".git").is_dir());
        let canonical = plain.canonicalize().unwrap();
        assert!(canonical.to_str().unwrap().starts_with(r"\\?\"));
        let both = app.select_projects(&[canonical, git.clone()]).unwrap();
        assert_eq!(both["pendingTrust"], json!([plain, git]));
        send(&app, cancel(&both));
    }
    let shared = projects.join("shared");
    let worktree = shared.join("worktree");
    fs::create_dir(&worktree).unwrap();
    fs::write(worktree.join(".git"), "gitdir: ../unavailable\n").unwrap();
    assert!(app.select_project(&worktree.join(".git")).is_err());
    assert!(app.select_project(&shared.join("unavailable")).is_err());
    for dir in [
        limited,
        folder("USERPROFILE"),
        projects.ancestors().last().unwrap().to_owned(),
        shared.clone(),
        worktree,
        projects.join("git-project").join(".git"),
    ] {
        let pick = app.select_project(&dir).unwrap();
        assert_eq!(pick["pendingTrust"], json!([pick["path"]]));
        send(&app, cancel(&pick));
    }
    assert_eq!(snapshot(&app)["trustedProjects"], json!([]));
    println!("PASS multi-select, canonical path, limited ACL, home, drive root and .git");

    let assistant = send(
        &app,
        json!({
            "op":"create_assistant","parentId":null,"name":"测试","deletable":false
        }),
    );
    let service = send(
        &app,
        json!({
            "op":"configure","assistantId":assistant["id"],"url":"https://example.invalid/v1/responses",
            "model":"test","apiKey":"picker-fixture-only","allowDelegation":false
        }),
    );
    let submit = |pick: &Value| {
        json!({
            "op":"submit","assistantId":assistant["id"],"serviceId":service["id"],"sessionId":null,
            "prompt":"修改项目","authorized":true,"projectId":pick["id"],"projectAuthorized":true,
            "codexMode":"auto_review","assistantInteraction":false
        })
    };
    let plain = shared.join("plain");
    let git = shared.join("git-project");
    for dir in [&plain, &git] {
        let pick = app.select_project(dir).unwrap();
        assert_eq!(pick["pendingTrust"], json!([dir]));
        assert_eq!(app.dispatch(submit(&pick))["ok"], false);
        send(&app, cancel(&pick));
        assert_eq!(app.dispatch(confirm(&pick))["ok"], false);
        let pick = app.select_project(dir).unwrap();
        assert_eq!(pick["pendingTrust"], json!([dir]));
        send(&app, confirm(&pick));
        edit(&app, submit(&pick), dir, "succeeded");
        println!(
            "PASS inherited write: cancel, trust and offline project_write (Git: {})",
            dir.join(".git").is_dir()
        );
    }
    app.shutdown();
    drop(app);

    let app = launch();
    let trust = snapshot(&app)["trustedProjects"].take();
    let entries = trust.as_array().unwrap();
    assert_eq!(entries.len(), 2);
    let first = app.select_project(&plain).unwrap();
    let both = app
        .append_projects(first["id"].as_str().unwrap(), std::slice::from_ref(&git))
        .unwrap();
    assert_eq!(both["paths"], json!([plain, git]));
    assert_eq!(both["pendingTrust"], json!([]));
    let child = plain.join("child");
    let pick = app.select_project(&child).unwrap();
    assert_eq!(pick["paths"], json!([child]));
    assert_eq!(pick["pendingTrust"], json!([]));
    edit(&app, submit(&pick), &child, "succeeded");
    assert_eq!(snapshot(&app)["trustedProjects"], trust);
    println!("PASS restart, append, inherited trust and offline child task");

    let sibling = shared.join("plain-other");
    let alias = plain.join("escape");
    let pick = app.select_project(&alias).unwrap();
    assert_eq!(pick["paths"], json!([sibling]));
    assert_eq!(pick["pendingTrust"], json!([sibling]));
    // Remove just the junction, then put a different directory at its path.
    fs::remove_dir(&alias).unwrap();
    fs::create_dir(&alias).unwrap();
    assert_eq!(app.dispatch(confirm(&pick))["ok"], false);
    assert_eq!(
        app.select_project(&sibling).unwrap()["pendingTrust"],
        json!([sibling])
    );
    println!("PASS junction escape, changed target and same-prefix sibling");

    let pending = app.select_project(&child).unwrap();
    let entry = entries
        .iter()
        .find(|row| row["path"] == json!(plain))
        .unwrap();
    send(&app, json!({"op":"revoke_project_trust","id":entry["id"]}));
    assert_eq!(app.dispatch(submit(&pending))["ok"], false);
    app.shutdown();
    drop(app);
    let app = launch();
    assert_eq!(
        app.select_project(&child).unwrap()["pendingTrust"],
        json!([child])
    );
    assert_eq!(app.select_project(&git).unwrap()["pendingTrust"], json!([]));
    println!("PASS revocation invalidates pending selection and persists across restart");

    let foreign = folder("PONDS_TEST_FOREIGN");
    assert_eq!(
        File::create_new(foreign.join("main.js"))
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied,
    );
    let pick = app.select_project(&foreign).unwrap();
    assert_eq!(pick["pendingTrust"], json!([foreign]));
    send(&app, confirm(&pick));
    edit(&app, submit(&pick), &foreign, "failed");
    println!("PASS foreign read-only directory selectable and trusted, OS write still denied");
    app.shutdown();
}
