//! Only run with scripts/windows_projects.ps1 on a disposable Windows runner.
#![cfg(windows)]

use std::{env, path::PathBuf};
use thousandponds_runtime::app::{Autostart, Desktop};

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
    use std::{fs::File, io::ErrorKind, os::windows::fs::OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
        READ_CONTROL,
    };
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
        check("plain", app.select_projects(&[plain.clone()]), 1);
        check("git", app.select_projects(&[git.clone()]), 1);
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
    for name in ["shared", "junction", "foreign"] {
        let invalid = if name == "foreign" {
            folder("PONDS_TEST_FOREIGN")
        } else {
            projects.join(name)
        };
        assert!(invalid.is_dir());
        assert!(
            app.select_projects(&[projects.join("plain"), invalid])
                .is_err(),
            "{name}"
        );
        println!("PASS rejected {name}");
    }
    app.shutdown();
    assert_eq!(failures, 0);
}
