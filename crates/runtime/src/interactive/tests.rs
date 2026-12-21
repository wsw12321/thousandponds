use super::*;
use std::{
    collections::BTreeMap,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
};

#[test]
fn interactive_targets_accept_roots_links_and_shared_directories() {
    assert!(selection("responses", "api").is_err());
    assert!(selection("codex", "exec").is_err());
    assert!(selection("opencode", "login --attach").is_err());
    assert!(selection("claude", "login").is_ok());
    assert!(directory(Path::new("/")).is_ok());
    for bad in ["", ".", "..", "file:///work"] {
        assert!(directory(Path::new(bad)).is_err());
    }
    let base = tempfile::tempdir().unwrap();
    let dir = base.path().join("我的项目 ; $() ' --");
    fs::create_dir(&dir).unwrap();
    let (path, identity) = directory(&dir).unwrap();
    let alias = base.path().join("alias");
    symlink(&dir, &alias).unwrap();
    assert_eq!(directory(&alias).unwrap(), (path.clone(), identity.clone()));
    let launch = Launch {
        backend: Backend::Codex,
        mode: Mode::Login,
        executable: env::current_exe().unwrap(),
        dir: path.clone(),
        identity: identity.clone(),
    };
    launch.check_target(&path, &identity).unwrap();
    assert!(launch.check_target(&alias, &identity).is_err());
    fs::rename(&dir, base.path().join("old")).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
    let (replacement, new_identity) = directory(&dir).unwrap();
    assert_eq!(replacement, path);
    assert!(launch.check_target(&replacement, &new_identity).is_err());
}

#[test]
fn display_does_not_interpret_terminal_controls_or_direction_overrides() {
    let dir = Path::new("/tmp/项目");
    assert_eq!(display_directory(dir), "/tmp/项目");
    for control in ['\n', '\x1b', '\u{202e}'] {
        let escaped = display_directory(&dir.join(format!("demo{control}folder")));
        assert!(!escaped.contains(control));
        assert!(escaped.contains("demo") && escaped.contains("folder"));
    }
}

fn accounts(home: &Path) -> BTreeMap<&'static str, OsString> {
    BTreeMap::from([
        ("HOME", home.as_os_str().to_owned()),
        ("CODEX_HOME", home.join("codex").into()),
        ("CLAUDE_CONFIG_DIR", home.join("claude").into()),
        ("XDG_DATA_HOME", home.join("data").into()),
        ("PATH", "/usr/bin:.:bin::/bin".into()),
        ("OPENCODE_DB", home.join("db").into()),
        ("ANTHROPIC_API_KEY", "fake-private".into()),
        ("ANTHROPIC_AUTH_TOKEN", "fake-private".into()),
        ("OPENAI_BASE_URL", "https://invalid.example".into()),
        ("OPENAI_API_KEY", "fake-private".into()),
        ("OPENCODE_CONFIG_CONTENT", "fake-private".into()),
        ("OPENCODE_SERVER_PASSWORD", "fake-private".into()),
        ("LD_PRELOAD", "fake-private".into()),
        ("HTTPS_PROXY", "fake-private".into()),
    ])
}

// The test binary acts as a native fixture, never a user-controlled script or shell.
// It sees exactly the process environment the launcher would supply to a CLI.
#[test]
fn fixture_binary() {
    let Ok(mode) = env::var("PONDS_TEST_FIXTURE_CHILD") else {
        return;
    };
    let home = PathBuf::from(env::var_os("HOME").unwrap());
    let path = home.join("account");
    if mode == "login" {
        assert_eq!(fs::read_to_string(path).unwrap(), "daily");
        assert_eq!(env::var("PATH").unwrap(), "/usr/bin:/bin");
        assert_eq!(
            PathBuf::from(env::var_os("OPENCODE_DB").unwrap()),
            home.join("db")
        );
        assert_eq!(
            PathBuf::from(env::var_os("CODEX_HOME").unwrap()),
            home.join("codex")
        );
        assert_eq!(
            PathBuf::from(env::var_os("CLAUDE_CONFIG_DIR").unwrap()),
            home.join("claude")
        );
    } else {
        assert!(!path.exists());
        assert!(env::var_os("OPENCODE_DB").is_none());
        assert!(env::var_os("CODEX_HOME").is_none() && env::var_os("CLAUDE_CONFIG_DIR").is_none());
        fs::write(path, "test-session").unwrap();
    }
    assert!(env::var_os(PROJECT_IDENTITY).is_none());
    assert!(env::vars_os().all(|(_, v)| v != "fake-private" && v != "https://invalid.example"));
    assert!(env::current_dir().unwrap().ends_with("我的项目 ; $() ' --"));
    println!("fixture verified");
}

#[test]
fn switching_modes_never_reuses_a_private_profile_or_changes_the_daily_one() {
    let home = tempfile::tempdir().unwrap();
    fs::write(home.path().join("account"), "daily").unwrap();
    let project = home.path().join("我的项目 ; $() ' --");
    fs::create_dir(&project).unwrap();
    let vars = accounts(home.path());
    let mut last = None;
    for mode in ["login", "api", "api", "login"] {
        let temp = (mode == "api").then(|| profile().unwrap());
        let root = temp.as_ref().map(|r| r.path());
        if let Some(p) = root {
            assert_ne!(Some(p), last.as_deref());
            assert_eq!(fs::metadata(p).unwrap().mode() & 0o777, 0o700);
        }
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.env(PROJECT_IDENTITY, "fixture-target");
        cmd.current_dir(&project).args([
            "--exact",
            "interactive::tests::fixture_binary",
            "--nocapture",
        ]);
        environment(&mut cmd, root, |k| vars.get(k).cloned()).unwrap();
        let out = cmd.env("PONDS_TEST_FIXTURE_CHILD", mode).output().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("fixture verified"));
        if let Some(t) = temp {
            last = Some(t.path().to_owned());
            t.close().unwrap();
            assert!(!last.as_ref().unwrap().exists());
        }
        assert_eq!(
            fs::read_to_string(home.path().join("account")).unwrap(),
            "daily"
        );
    }
}

#[test]
fn no_mode_downgrade_and_no_unverified_program() {
    let home = tempfile::tempdir().unwrap();
    let (dir, identity) = directory(home.path()).unwrap();
    let mut launch = Launch {
        backend: Backend::Codex,
        mode: Mode::Api,
        executable: env::current_exe().unwrap(),
        dir,
        identity,
    };
    assert!(launch.command(None).is_err());
    launch.mode = Mode::Login;
    assert!(
        launch
            .command(Some(&Api {
                root: home.path(),
                origin: "http://127.0.0.1:9",
                token: "test",
                model: "test"
            }))
            .is_err()
    );
    assert!(cli::verify_native(&launch.executable, Backend::Codex).is_err());
}
