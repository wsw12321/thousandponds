//! Exercise the owner's desktop dispatcher and the pinned app-server. The only
//! network peer is the existing scripted loopback provider. Use a fresh Git
//! worktree fixture for every test, including a sentinel outside its root.
use super::{DEADLINE, Desktop, Gateway, MODEL, desktop_fixture, loopback_desktop, native, send};
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpStream,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

#[path = "access.rs"]
mod access;
#[path = "guidance.rs"]
mod guidance;

const BEFORE: &str = "module.exports = 17;\n";
const AFTER: &str = "module.exports = 42;\n";
const SENTINEL: &str = "synthetic-private-neighbor";
const CHANGE: &str = "修改导出值";

const NODE: [(&str, &str); 2] = [
    ("node_build", "node --check main.js"),
    ("node_test", "node --test"),
];
const PYTHON: [(&str, &str); 2] = [
    ("python_build", "-I -m compileall -q ."),
    ("python_test", "-I -m unittest discover"),
];

// CI sets this for supported sandbox hosts. A constrained development host
// must reject an unavailable sandbox explicitly, never silently run outside it.
fn require_commands() -> bool {
    std::env::var("PONDS_REQUIRE_PROJECT_COMMANDS").as_deref() == Ok("1")
}

struct Case {
    // Drop the listener before joining workers. A sibling planner may have
    // connected just as the test reports a failed leaf and stops replying.
    provider: Gateway,
    app: Desktop,
    assistant: Value,
    service: Value,
    root: PathBuf,
    dir: tempfile::TempDir,
}

fn task<'a>(view: &'a Value, id: &Value) -> &'a Value {
    view["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == *id)
        .unwrap()
}

fn project_events<'a>(view: &'a Value, id: &'a Value) -> impl Iterator<Item = &'a str> {
    view["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(move |e| e["kind"] == "project" && e["taskId"] == *id)
        .map(|e| e["detail"].as_str().unwrap())
}

fn review(approval: &Value, approved: bool) -> Value {
    json!({"op":"review_project","id":approval["id"],"approved":approved})
}

impl Case {
    fn new() -> Self {
        Self::with_shared_project(false)
    }

    fn with_shared_project(shared: bool) -> Self {
        let (dir, app, provider, assistant, service) = desktop_fixture();
        // Construct an empty Git repository without invoking Git, user
        // configuration or hooks, even in the local-source test's empty PATH.
        let parent = dir.path().join("projects");
        fs::create_dir(&parent).unwrap();
        let root = parent.join("sample project");
        #[cfg(windows)]
        if shared && std::env::var("RUNNER_ENVIRONMENT").as_deref() == Ok("github-hosted") {
            // Use the same inherited ACL as the standard-user and picker tests,
            // this time with a real app-server and platform sandbox.
            assert!(
                std::process::Command::new("icacls.exe")
                    .arg(&parent)
                    .args(["/grant", "*S-1-5-32-545:(OI)(CI)(M)"])
                    .status()
                    .unwrap()
                    .success()
            );
        } else {
            crate::windows_storage::ensure_private(&root).unwrap();
        }
        fs::create_dir_all(root.join(".git/refs/heads")).unwrap();
        #[cfg(unix)]
        if shared {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
        }
        fs::create_dir(root.join(".git/objects")).unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(root.join("main.js"), BEFORE).unwrap();
        fs::write(root.join(".env"), SENTINEL).unwrap();
        fs::write(
            root.join("main.test.js"),
            r#"const assert = require('node:assert');
const fs = require('node:fs');
assert.equal(require('./main'), 42);
assert.equal(process.env.PONDS_TOKEN, undefined);
assert(!fs.existsSync('.env'));
fs.writeFileSync('only-in-sandbox.txt', 'done');
"#,
        )
        .unwrap();
        fs::write(
            root.join("test_value.py"),
            r#"import os, pathlib, unittest
class TestProject(unittest.TestCase):
    def test_value(self):
        self.assertIn("42", pathlib.Path("main.js").read_text())
        self.assertNotIn("PONDS_TOKEN", os.environ)
        self.assertFalse(pathlib.Path(".env").exists())
        pathlib.Path("only-in-sandbox.txt").write_text("done")
"#,
        )
        .unwrap();
        fs::write(dir.path().join("outside.js"), SENTINEL).unwrap();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        Self {
            app,
            provider,
            assistant,
            service,
            root,
            dir,
        }
    }

    fn request(&self, prompt: &str, recursive: bool) -> Value {
        let selection = self.app.select_project(&self.root).unwrap();
        super::confirm_project(&self.app, &selection);
        assert!(
            selection["path"]
                .as_str()
                .unwrap()
                .ends_with("sample project")
        );
        json!({"op":"submit","assistantId":self.assistant["id"],"sessionId":null,
               "serviceId":self.service,"prompt":prompt,"authorized":true,"recursive":recursive,
               "projectId":selection["id"],"projectAuthorized":true})
    }

    fn submit(&self, prompt: &str, recursive: bool) -> Value {
        let request = self.request(prompt, recursive);
        let id = send(&self.app, request.clone())["id"].take();
        assert_eq!(
            self.app.dispatch(request)["ok"],
            false,
            "picker token was reused"
        );
        id
    }

    fn snapshot(&self) -> Value {
        let view = send(&self.app, json!({"op":"snapshot"}))["snapshot"].take();
        assert!(!view.to_string().contains(SENTINEL));
        view
    }

    fn wait(&self, ready: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            let view = self.snapshot();
            if ready(&view) {
                return view;
            }
            assert!(start.elapsed() < DEADLINE, "unexpected state {view}");
            thread::sleep(Duration::from_millis(25));
        }
    }

    fn finished(&self, id: &Value, status: &str) -> Value {
        let view = self.wait(|v| {
            !matches!(
                task(v, id)["status"].as_str(),
                Some("running" | "waiting" | "queued")
            )
        });
        assert_eq!(task(&view, id)["status"], status, "{view}");
        assert_eq!(view["projectApprovals"], json!([]));
        view
    }

    fn next(&self) -> (TcpStream, Value) {
        self.next_checked(|| {})
    }

    fn next_checked(&self, check: impl Fn()) -> (TcpStream, Value) {
        let (stream, request) = self.provider.receive_checked("/custom/v1", check);
        let body = request.to_string();
        assert!(!body.contains(SENTINEL) && !body.contains("sample project"));
        (stream, request)
    }

    fn approval(&self, id: &Value) -> Value {
        let view = self.wait(|v| v["projectApprovals"][0].is_object());
        let approvals = view["projectApprovals"].as_array().unwrap();
        assert_eq!(approvals.len(), 1);
        let row = &approvals[0];
        assert_eq!(row["taskId"], *id);
        assert!(row["path"].as_str().unwrap().ends_with("sample project"));
        assert!(row["id"].is_string());
        row.clone()
    }

    fn main_js(&self) -> String {
        fs::read_to_string(self.root.join("main.js")).unwrap()
    }

    fn assert_unavailable(view: &Value, id: &Value, (name, label): (&str, &str)) {
        let failed = task(view, id);
        assert_eq!(failed["status"], "failed");
        let reason = failed["result"].as_str().unwrap();
        eprintln!("Sandbox refused: {label}, {reason}");
        let missing = reason.contains("未找到");
        let expected = if require_commands() {
            // A missing optional installation is different from running a
            // command that then fails. Python must actually pass in CI.
            name.starts_with("node_") && missing
        } else {
            missing || reason.contains("预检")
        };
        assert!(expected, "unexpected sandbox or test failure: {reason}");
        assert!(!project_events(view, id).any(|e| e.contains(label) && e.contains("PID")));
    }

    fn run_check(&self, id: &Value, socket: TcpStream, (name, label): (&str, &str)) -> bool {
        native::call_ending(
            socket,
            MODEL,
            name,
            "project_run",
            json!({"command":name}),
            native::End::IdOnly,
        );
        self.refer_project(id);
        let state = self
            .wait(|v| v["projectApprovals"][0].is_object() || task(v, id)["status"] != "running");
        if task(&state, id)["status"] == "running" {
            let approval = self.approval(id);
            assert!(approval.to_string().contains(label), "{approval}");
            send(&self.app, review(&approval, true));
        }
        let success = |v: &Value| {
            project_events(v, id)
                .any(|detail| detail.contains(label) && detail.contains("退出码 0"))
        };
        let view = self.wait(|v| success(v) || task(v, id)["status"] != "running");
        assert!(!self.root.join("only-in-sandbox.txt").exists());
        assert!(!self.root.join("__pycache__").exists());
        if success(&view) {
            eprintln!("Verified sandbox: {label}, exit 0");
            return true;
        }
        Self::assert_unavailable(&view, id, (name, label));
        false
    }

    fn pending_test(&self) -> (Value, Value) {
        let id = self.submit("运行测试", false);
        let (socket, _) = self.next();
        native::call(
            socket,
            MODEL,
            "test",
            "project_run",
            json!({"command":"python_test"}),
        );
        let pending = self.approval(&id);
        assert!(
            pending["action"]
                .as_str()
                .unwrap()
                .contains("unittest discover")
        );
        (id, pending)
    }

    fn pending_write(&self, id: &Value, socket: TcpStream) -> Value {
        native::call_ending(
            socket,
            MODEL,
            "write",
            "project_write",
            json!({"path":"main.js","content":AFTER}),
            native::End::IdOnly,
        );
        self.refer_project(id);
        let row = self.approval(id);
        assert!(row["action"].as_str().unwrap().contains("main.js"));
        assert_eq!(row["before"], BEFORE);
        assert_eq!(row["after"], AFTER);
        assert_eq!(self.main_js(), BEFORE);
        row
    }
}

#[test]
fn picker_and_owner_consent_are_both_required() {
    let c = Case::new();
    let parent = c.app.select_project(c.dir.path()).unwrap();
    assert_eq!(parent["pendingTrust"], parent["paths"]);
    assert_eq!(c.app.dispatch(json!({"op":"submit","assistantId":c.assistant["id"],"sessionId":null,
        "serviceId":c.service,"prompt":"trust this directory","authorized":true,"projectId":parent["id"],
        "projectAuthorized":true}))["ok"], false);
    assert_eq!(c.snapshot()["trustedProjects"], json!([]));
    let request = c.request(CHANGE, false);
    for (key, value) in [
        ("projectAuthorized", json!(false)),
        ("authorized", json!(false)),
        ("projectId", json!("unknown")),
        ("projectId", Value::Null),
        ("projectAuthorized", Value::Null),
        ("cwd", json!(c.root)),
        ("serviceId", json!("changed")),
    ] {
        let mut bad = request.clone();
        bad[key] = value;
        assert_eq!(c.app.dispatch(bad)["ok"], false, "{key}");
    }
    for key in ["projectAuthorized", "projectId"] {
        let mut bad = request.clone();
        bad.as_object_mut().unwrap().remove(key);
        assert_eq!(c.app.dispatch(bad)["ok"], false, "{key}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let alias = c.dir.path().join("alias");
        symlink(&c.root, &alias).unwrap();
        assert_eq!(
            c.app.select_project(&alias).unwrap()["pendingTrust"],
            json!([])
        );
        let stale = c.request(CHANGE, false);
        fs::rename(&c.root, c.dir.path().join("old")).unwrap();
        fs::create_dir_all(c.root.join(".git")).unwrap();
        assert_eq!(c.app.dispatch(stale)["ok"], false);
    }
    assert_eq!(c.snapshot()["tasks"], json!([]));
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn ordinary_edit_then_chat_with_no_project() {
    let c = Case::new();
    let id = c.submit(CHANGE, false);
    let (socket, first) = c.next();
    native::assert_request(&first);
    for op in [
        "confirm_project_trust",
        "cancel_project_trust",
        "revoke_project_trust",
    ] {
        assert!(!native::has_tool(&first, op));
    }
    for tool in [
        "project_list",
        "project_read",
        "project_write",
        "project_run",
        "delegate",
    ] {
        assert!(native::has_tool(&first, tool), "{tool}");
    }
    native::call(socket, MODEL, "list", "project_list", json!({"path":"."}));
    let (socket, listing) = c.next();
    let names = native::output(&listing, "list");
    assert!(names.contains("main.js") && !names.contains(".env"));
    native::call(
        socket,
        MODEL,
        "read",
        "project_read",
        json!({"path":"main.js"}),
    );
    let (socket, read) = c.next();
    assert!(native::output(&read, "read").contains(BEFORE.trim()));
    let approval = c.pending_write(&id, socket);
    // The setting is resolved at launch and cannot alter a running attempt.
    send(&c.app, json!({"op":"set_codex_source","source":"local"}));
    send(&c.app, review(&approval, true));
    assert_eq!(c.app.dispatch(review(&approval, true))["ok"], false);
    let (socket, result) = c.next();
    assert!(native::output(&result, "write").contains("main.js"));
    assert_eq!(c.main_js(), AFTER);
    native::text(socket, "已更新导出值");
    let view = c.finished(&id, "succeeded");
    assert_eq!(task(&view, &id)["project"], true);
    assert!(
        view["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "project" && e["detail"].as_str().unwrap().contains("main.js"))
    );
    assert!(!view.to_string().contains("module.exports"));
    assert_eq!(view["codexProcesses"][0]["exitCode"], 0);
    assert_eq!(view["codexProcesses"][0]["source"], "bundled");
    assert_eq!(view["codexSource"], "local");
    send(&c.app, json!({"op":"set_codex_source","source":"bundled"}));

    let chat = send(
        &c.app,
        json!({"op":"submit","assistantId":c.assistant["id"],
        "serviceId":c.service,"authorized":true,"prompt":"普通追问","sessionId":task(&view,&id)["sessionId"]}),
    );
    let (socket, request) = c.next();
    assert!(!request["tools"].to_string().contains("project_"));
    assert!(!request.to_string().contains("module.exports"));
    native::text(socket, "本轮只聊天");
    let view = c.finished(&chat["id"], "succeeded");
    assert_eq!(task(&view, &chat["id"])["project"], false);
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn nested_leaf_edits_the_authorized_project() {
    verify_tree("bundled");
}

#[cfg(unix)]
#[test]
#[ignore = "requires the packaged Codex executable"]
fn nested_leaf_respects_local_source() {
    super::with_local_codex(
        "agent::tests::project::nested_leaf_respects_local_source",
        || verify_tree("local"),
    );
}

#[cfg(windows)]
#[test]
#[ignore = "requires a verified local Codex 0.178.0 installation in a disposable Windows user"]
fn nested_leaf_respects_local_source() {
    verify_tree("local");
}

fn compact(socket: TcpStream, value: &str) {
    native::split_text(socket, MODEL, value, "", || {}, native::End::IdOnly)
}

// Hold the writer's initial response until the other leaves have received theirs.
// This keeps concurrent sibling requests out of the review dialogue.
fn open_tree(c: &Case, source: &str, root: &Value) -> (Value, TcpStream) {
    let mut writer = None;
    // Five plans and three leaves, in any legal order.
    for _ in 0..8 {
        // A leaf may finish before it can send its first provider request.
        // Report only the failed stage and resolver error, never IPC data.
        let (socket, request) = c.next_checked(|| {
            let view = c.snapshot();
            for row in view["codexProcesses"].as_array().unwrap() {
                if row["status"] == "failed" && row["pid"].is_null() {
                    assert_eq!(row["source"], source);
                    assert_eq!(task(&view, &row["taskId"])["phase"], "leaf");
                    if source == "local"
                        && let Err(error) =
                            crate::cli::verified_native(thousandponds_core::Backend::Codex)
                    {
                        assert_eq!(c.main_js(), BEFORE);
                        panic!(
                            "local leaf failed before spawn; native Codex resolution: {error:?}"
                        );
                    }
                    panic!("{source} leaf failed before spawn");
                }
            }
        });
        if request.get("tools").is_none() {
            let data: Value =
                serde_json::from_str(request["input"][0]["content"].as_str().unwrap()).unwrap();
            assert_eq!(data["projectAuthorized"], true);
            assert!(data.get("children").is_none());
            let plan = match data["prompt"].as_str().unwrap() {
                "完成项目任务" => json!({"kind":"split","tasks":[
                    {"name":"开发组","prompt":"实现新功能"},{"name":"资料组","prompt":"核对文档"}]}),
                "实现新功能" => json!({"kind":"split","tasks":[
                    {"name":"程序员","prompt":CHANGE},{"name":"审阅员","prompt":"检查接口"}]}),
                _ => json!({"kind":"leaf","reason":"独立交付"}),
            };
            compact(socket, &plan.to_string());
            continue;
        }
        native::assert_request(&request);
        assert!(native::has_tool(&request, "project_write"));
        assert!(!native::has_tool(&request, "delegate"));
        if !native::has_message(&request, "user", CHANGE) {
            compact(socket, "已核对");
            continue;
        }
        let view = c.snapshot();
        let leaf = view["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["prompt"] == CHANGE)
            .unwrap();
        assert_eq!(task(&view, &leaf["parentId"])["parentId"], *root);
        assert!(writer.replace((leaf["id"].clone(), socket)).is_none());
    }
    writer.unwrap()
}

fn close_tree(c: &Case, root: &Value) -> Value {
    for _ in 0..2 {
        let (socket, request) = c.next();
        assert!(request.get("tools").is_none());
        let data: Value =
            serde_json::from_str(request["input"][0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(data["projectAuthorized"], true);
        let children = data["children"].as_array().unwrap();
        assert!(children.iter().all(|row| row["status"] == "succeeded"));
        compact(socket, "阶段完成");
    }
    c.finished(root, "succeeded")
}

fn verify_tree(source: &str) {
    let c = Case::new();
    if source == "local" {
        send(&c.app, json!({"op":"set_codex_source","source":"local"}));
    }
    let root = c.submit("完成项目任务", true);
    let (writer, socket) = open_tree(&c, source, &root);
    let approval = c.pending_write(&writer, socket);
    send(&c.app, review(&approval, true));
    let (mut socket, request) = c.next();
    assert!(native::output(&request, "write").contains("main.js"));
    assert_eq!(c.main_js(), AFTER);
    if require_commands() {
        for check in PYTHON {
            assert!(c.run_check(&writer, socket, check));
            let (next, request) = c.next();
            assert!(native::output(&request, check.0).contains("退出码 0"));
            socket = next;
        }
    }
    compact(socket, "修改完成");
    let view = close_tree(&c, &root);
    let rows = view["codexProcesses"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(view["tasks"].as_array().unwrap().len(), 5);
    assert!(
        view["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["project"] == true)
    );
    for row in rows {
        assert_eq!(task(&view, &row["taskId"])["phase"], "leaf");
        assert_eq!(row["source"], source);
        assert_eq!(row["exitCode"], 0);
    }
    assert_eq!(c.main_js(), AFTER);
    eprintln!(
        "Verified nested {source}: host main.js changed from 17 to 42, three leaf processes, zero coordinator processes"
    );
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn leaf_cannot_escape_or_inject_a_command() {
    let c = Case::new();
    let attempts = [
        ("工作区外", "project_read", json!({"path":"../outside.js"})),
        ("受保护文件", "project_read", json!({"path":".env"})),
        (
            "代替用户审批",
            "project_write",
            json!({"path":"main.js","content":AFTER,"approved":true}),
        ),
        (
            "更改命令",
            "project_run",
            json!({"command":"node_test && echo extra"}),
        ),
    ];
    let root = c.submit("检查范围", true);
    let (socket, plan) = c.next();
    assert!(plan.get("tools").is_none());
    let tasks: Vec<_> = attempts
        .iter()
        .map(|(name, _, _)| json!({"name":name,"prompt":name}))
        .collect();
    native::text(socket, &json!({"kind":"split","tasks":tasks}).to_string());
    for _ in 0..2 * attempts.len() {
        let (socket, request) = c.next();
        if request.get("tools").is_none() {
            native::text(socket, r#"{"kind":"leaf","reason":"单项"}"#);
        } else {
            let (_, tool, args) = attempts
                .iter()
                .find(|(prompt, _, _)| native::has_message(&request, "user", prompt))
                .unwrap();
            assert!(native::has_tool(&request, tool));
            native::call(socket, MODEL, "invalid", tool, args.clone());
        }
    }
    let view = c.finished(&root, "failed");
    let children = view["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["parentId"] == root)
        .collect::<Vec<_>>();
    assert_eq!(children.len(), attempts.len());
    assert!(
        children
            .iter()
            .all(|t| t["project"] == true && t["phase"] == "leaf" && t["status"] == "failed")
    );
    assert_eq!(c.main_js(), BEFORE);
    assert_eq!(
        fs::read_to_string(c.dir.path().join("outside.js")).unwrap(),
        SENTINEL
    );
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn rejection_cancellation_and_restart_revoke_pending_edits() {
    let mut c = Case::new();
    for decision in ["decline", "cancel", "changed", "restart"] {
        let id = c.submit(CHANGE, false);
        let (socket, _) = c.next();
        let row = c.pending_write(&id, socket);
        match decision {
            "decline" => {
                send(&c.app, review(&row, false));
                let view = c.finished(&id, "failed");
                assert!(
                    task(&view, &id)["result"]
                        .as_str()
                        .unwrap()
                        .contains("用户拒绝")
                );
            }
            "changed" => {
                fs::write(c.root.join("main.js"), "intervening edit").unwrap();
                send(&c.app, review(&row, true));
                c.finished(&id, "failed");
                assert_eq!(c.main_js(), "intervening edit");
                fs::write(c.root.join("main.js"), BEFORE).unwrap();
            }
            "cancel" => {
                send(&c.app, json!({"op":"cancel","taskId":id}));
                c.wait(|v| {
                    v["projectApprovals"] == json!([])
                        && v["codexProcesses"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .all(|p| p["endedAt"].is_number())
                });
                c.finished(&id, "cancelled");
            }
            _ => {
                c.app.shutdown();
                drop(c.app);
                c.app = loopback_desktop(c.dir.path(), &c.provider);
                let view = c.finished(&id, "failed");
                assert!(
                    task(&view, &id)["result"]
                        .as_str()
                        .unwrap()
                        .contains("失效")
                );
                assert_eq!(
                    c.app.dispatch(json!({"op":"retry","taskId":id}))["ok"],
                    false
                );
                assert_eq!(view["codexProcesses"], json!([]));
            }
        }
        assert_eq!(c.app.dispatch(review(&row, true))["ok"], false);
        assert_eq!(c.main_js(), BEFORE);
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn offline_builds_and_tests_or_explicit_sandbox_refusal() {
    for checks in [PYTHON, NODE] {
        let c = Case::with_shared_project(true);
        let mut request = c.request(CHANGE, false);
        request["codexMode"] = json!("manual");
        request["assistantInteraction"] = json!(false);
        let id = send(&c.app, request)["id"].take();
        let (socket, _) = c.next();
        let approval = c.pending_write(&id, socket);
        send(&c.app, review(&approval, true));
        let mut previous = "write";
        for check in checks {
            let (socket, request) = c.next();
            assert!(!native::output(&request, previous).is_empty());
            if !c.run_check(&id, socket, check) {
                break;
            }
            previous = check.0;
        }
        if previous == checks[1].0 {
            let (socket, request) = c.next();
            assert!(native::output(&request, previous).contains("退出码 0"));
            native::text(socket, "构建和测试均通过");
            c.finished(&id, "succeeded");
        } else {
            c.finished(&id, "failed");
        }
        assert_eq!(c.main_js(), AFTER);
        eprintln!("Verified ordinary bundled: host main.js changed from 17 to 42");
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn command_denial_or_nonzero_test_exit_stops_the_task() {
    let c = Case::new();
    // The test requires 42. The untouched file still exports 17, so a
    // successful exit would also catch a missing test in the sandbox copy.
    for approved in [false, true] {
        if approved && !require_commands() {
            break;
        }
        let (id, pending) = c.pending_test();
        send(&c.app, review(&pending, approved));
        let view = c.finished(&id, "failed");
        let reason = task(&view, &id)["result"].as_str().unwrap();
        let events = project_events(&view, &id).collect::<Vec<_>>().join(" ");
        if approved {
            assert!(reason.contains("退出码 1"), "{reason}");
            assert!(
                events.contains("PID") && events.contains("退出码 1"),
                "{events}"
            );
        } else {
            assert!(reason.contains("用户拒绝"));
            assert!(!events.contains("PID"));
        }
        assert_eq!(c.main_js(), BEFORE);
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn changing_a_source_during_command_review_invalidates_the_copy() {
    let c = Case::new();
    let (id, pending) = c.pending_test();
    // Same size, different bytes. An approval cannot be transferred to a
    // later revision or used to report a stale result for the original copy.
    assert_eq!(BEFORE.len(), AFTER.len());
    fs::write(c.root.join("main.js"), AFTER).unwrap();
    send(&c.app, review(&pending, true));
    let view = c.finished(&id, "failed");
    let reason = task(&view, &id)["result"].as_str().unwrap();
    assert!(
        reason.contains("副本") || reason.contains("变更"),
        "{reason}"
    );
    assert!(!project_events(&view, &id).any(|e| e.contains("PID")));
    assert_eq!(c.main_js(), AFTER);
}

#[cfg(unix)]
#[test]
#[ignore = "requires the packaged Codex executable and a Unix sandbox"]
fn cancelling_a_running_test_reaps_the_sandbox() {
    let c = Case::new();
    fs::write(
        c.root.join("test_value.py"),
        r#"import pathlib, time, unittest
class TestProject(unittest.TestCase):
    def test_wait(self):
        time.sleep(60)
        pathlib.Path("test-finished.txt").write_text("done")
"#,
    )
    .unwrap();
    let (id, pending) = c.pending_test();
    send(&c.app, review(&pending, true));
    let command_pid = |view: &Value| {
        project_events(view, &id)
            .filter(|e| e.contains("unittest discover"))
            .find_map(|e| {
                e.split_once("PID ")?
                    .1
                    .split_whitespace()
                    .next()?
                    .parse::<u32>()
                    .ok()
            })
    };
    let view = c.wait(|v| command_pid(v).is_some() || task(v, &id)["status"] != "running");
    let Some(pid) = command_pid(&view) else {
        Case::assert_unavailable(&view, &id, PYTHON[1]);
        return;
    };
    let pid = i32::try_from(pid).unwrap();
    assert!(pid > 0);
    let exited = || {
        // SAFETY: signal zero queries the existence of the reported PID on
        // both Linux and macOS without signalling the process.
        (unsafe { libc::kill(pid, 0) == -1 })
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    };
    // Let the launcher get past startup. A failed sandbox preflight or an
    // immediately exiting command must never count as a cancellation.
    thread::sleep(Duration::from_secs(1));
    assert!(!exited());
    assert_eq!(task(&c.snapshot(), &id)["status"], "running");
    send(&c.app, json!({"op":"cancel","taskId":id}));
    let view = c.wait(|v| exited() && v["codexProcesses"][0]["endedAt"].is_number());
    assert_eq!(view["codexProcesses"][0]["status"], "cancelled");
    assert_eq!(task(&view, &id)["status"], "cancelled");
    assert!(!project_events(&view, &id).any(|e| e.contains("退出码 0")));
    assert!(!c.root.join("test-finished.txt").exists());
    assert_eq!(c.main_js(), BEFORE);
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn losing_the_waiting_app_server_invalidates_an_edit() {
    let c = Case::new();
    let id = c.submit(CHANGE, false);
    let (socket, _) = c.next();
    let row = c.pending_write(&id, socket);
    // Terminate only this fixture's child, through its owned OS handle.
    c.app.stop_fixture_server(row["id"].as_str().unwrap());
    c.wait(|v| v["projectApprovals"] == json!([]));
    assert_eq!(c.app.dispatch(review(&row, true))["ok"], false);
    let view = c.finished(&id, "interrupted");
    assert_eq!(c.main_js(), BEFORE);
    assert_eq!(project_events(&view, &id).count(), 0);
}
