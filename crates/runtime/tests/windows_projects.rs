//! Only run with scripts/windows_projects.ps1 on a disposable Windows runner.
#![cfg(windows)]

use std::{env, fs::File, io::ErrorKind, os::windows::fs::OpenOptionsExt, path::PathBuf, slice};
use thousandponds_runtime::app::{Autostart, Desktop};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, READ_CONTROL,
};

struct NoLogin;
impl Autostart for NoLogin {
    fn enabled(&self) -> Option<bool> {
        None
    }
    fn set_enabled(&self, _: bool) -> Result<(), String> {
        unreachable!()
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
    let app = Desktop::open(&folder("PONDS_TEST_PROFILE"), NoLogin, &projects).unwrap();
    let mut failures = 0;
    for (label, parent) in [
        ("Documents", projects.clone()),
        ("traversable ancestor without READ_CONTROL", limited),
    ] {
        let plain = parent.join("plain");
        let git = parent.join("git-project");
        assert!(!plain.join(".git").exists() && git.join(".git").is_dir());
        let canonical = plain.canonicalize().unwrap();
        assert!(canonical.to_str().unwrap().starts_with(r"\\?\"));
        let mut check = |name, result: Result<serde_json::Value, String>, count| match result {
            Ok(view) if view["paths"].as_array().unwrap().len() == count => {
                println!("PASS {label} / {name}");
            }
            other => {
                failures += 1;
                println!("FAIL {label} / {name} / {:?}", other.err());
            }
        };
        check("plain", app.select_projects(slice::from_ref(&plain)), 1);
        check("git", app.select_projects(slice::from_ref(&git)), 1);
        check("canonical", app.select_projects(&[canonical]), 1);
        check(
            "multi",
            app.select_projects(&[plain.clone(), git.clone()]),
            2,
        );
        check(
            "append",
            app.select_projects(&[plain])
                .and_then(|first| app.append_projects(first["id"].as_str().unwrap(), &[git])),
            2,
        );
    }
    for (name, invalid, reason) in [
        ("shared", projects.join("shared"), "写入权限"),
        ("inherited write", projects.join("shared/child"), "写入权限"),
        ("junction", projects.join("junction"), "目录链接"),
        ("foreign", folder("PONDS_TEST_FOREIGN"), "本人拥有"),
        ("unreadable ACL", folder("PONDS_TEST_PARENT"), "访问权限"),
    ] {
        assert!(invalid.is_dir());
        let error = app
            .select_projects(&[projects.join("plain"), invalid])
            .unwrap_err();
        assert!(error.contains(reason), "{name}");
        assert!(!error.contains(['\\', '/']) && !error.contains("S-1-"));
        println!("PASS rejected {name}");
    }
    app.shutdown();
    assert_eq!(failures, 0);
}
