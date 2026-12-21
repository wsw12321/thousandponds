//! The installed resource and locally discovered binary must negotiate the same
//! permissions. The model, owner replies and files are all disposable fixtures.
use super::{AFTER, BEFORE, Case, MODEL, SENTINEL, native, review, send, task};
use serde_json::{Value, json};
use std::{fs, io::ErrorKind, path::PathBuf};

const QUESTION: &str = "新建文本用什么编码？";
const ANSWER: &str = "使用 UTF-8。";

fn folders(c: &Case) -> [PathBuf; 2] {
    ["first project", "第二个目录"].map(|name| {
        let path = c.dir.path().join(name);
        #[cfg(windows)]
        crate::windows_storage::ensure_private(&path).unwrap();
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("main.js"), BEFORE).unwrap();
        assert!(!path.join(".git").exists());
        #[cfg(unix)]
        let path = path.canonicalize().unwrap();
        path
    })
}

fn request(c: &Case, roots: &[PathBuf], mode: &str, interaction: bool) -> Value {
    let selection = c.app.select_projects(roots).unwrap();
    super::super::confirm_project(&c.app, &selection);
    let paths = selection["paths"].as_array().unwrap();
    assert_eq!(paths.len(), roots.len());
    for (path, root) in paths.iter().zip(roots) {
        assert_eq!(
            PathBuf::from(path.as_str().unwrap())
                .canonicalize()
                .unwrap(),
            root.canonicalize().unwrap()
        );
    }
    let mut req = json!({
        "op":"submit","assistantId":c.assistant["id"],"sessionId":null,
        "serviceId":c.service,"prompt":"更新两个目录的示例，文本使用 UTF-8。","authorized":true,
        "projectId":selection["id"],"projectAuthorized":true,
        "codexMode":mode,"assistantInteraction":interaction
    });
    if mode == "full_access" {
        req["fullAccessConfirmed"] = json!(true);
    }
    req
}

#[test]
fn selection_and_full_access_cannot_be_inferred_or_forged() {
    let c = Case::new();
    let roots = folders(&c);
    assert!(
        c.app
            .select_projects(&[roots[0].clone(), roots[0].clone()])
            .is_err()
    );
    let mut req = request(&c, &roots, "full_access", true);
    for (field, value) in [
        ("codexMode", json!("manual")),
        ("codexMode", json!("legacy")),
        ("codexMode", json!("never")),
        ("fullAccessConfirmed", json!(false)),
        ("fullAccessConfirmed", json!(null)),
        ("projectAuthorized", json!(false)),
        ("assistantInteraction", json!(null)),
        ("runtimeWorkspaceRoots", json!([c.dir.path()])),
    ] {
        let mut invalid = req.clone();
        invalid[field] = value;
        assert_eq!(c.app.dispatch(invalid)["ok"], false, "{field}");
    }
    for field in ["fullAccessConfirmed", "codexMode"] {
        let mut invalid = req.clone();
        invalid.as_object_mut().unwrap().remove(field);
        assert_eq!(c.app.dispatch(invalid)["ok"], false, "{field}");
    }
    let mut legacy = req.clone();
    for field in ["codexMode", "assistantInteraction", "fullAccessConfirmed"] {
        legacy.as_object_mut().unwrap().remove(field);
    }
    // A .11 sender could only have confirmed a single folder.
    assert_eq!(c.app.dispatch(legacy)["ok"], false);
    // A disappeared secondary root invalidates the whole selection.
    fs::rename(&roots[1], c.dir.path().join("retired")).unwrap();
    assert_eq!(c.app.dispatch(req.clone())["ok"], false);
    req.as_object_mut().unwrap().remove("projectAuthorized");
    req.as_object_mut().unwrap().remove("projectId");
    assert_eq!(c.app.dispatch(req)["ok"], false);
    assert_eq!(c.snapshot()["tasks"], json!([]));
}

fn owner_question(c: &Case, id: &Value, expected: &str, answer: &str) {
    let view =
        c.wait(|v| v["projectApprovals"][0].is_object() || task(v, id)["status"] != "running");
    let q = &view["projectApprovals"][0];
    assert_eq!(q["kind"], "question", "{view}");
    assert_eq!(q["taskId"], *id);
    assert!(q["detail"].as_str().unwrap().contains(expected));
    assert_eq!(q["reviews"], json!([]));
    assert_eq!(
        c.provider.listener.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
    assert_eq!(c.app.dispatch(review(q, true))["ok"], false);
    let reply = json!({"op":"answer_question","id":q["id"],"answer":answer});
    send(&c.app, reply.clone());
    assert_eq!(c.app.dispatch(reply)["ok"], false);
}

fn exercise(source: &str, mode: &str, interaction: bool) {
    let c = Case::new();
    let mut roots = folders(&c);
    if source == "local" {
        roots.reverse();
    }
    send(&c.app, json!({"op":"set_codex_source","source":source}));
    let req = request(&c, &roots, mode, interaction);
    let id = send(&c.app, req.clone())["id"].take();
    assert_eq!(c.app.dispatch(req)["ok"], false);
    let next = || {
        let (socket, body) = c.next_checked(|| {
            let view = c.snapshot();
            assert!(
                matches!(
                    task(&view, &id)["status"].as_str(),
                    Some("queued" | "running")
                ),
                "{view}"
            );
        });
        // Root labels may be listed, but the absolute picker path is private.
        assert!(
            !body
                .to_string()
                .contains(c.dir.path().file_name().unwrap().to_str().unwrap())
        );
        (socket, body)
    };
    let (socket, initial) = next();
    native::assert_owner_input_request(&initial);
    for unwanted in [
        "shell",
        "shell_command",
        "exec_command",
        "write_stdin",
        "apply_patch",
        "request_permissions",
        "view_image",
    ] {
        assert!(!native::has_tool(&initial, unwanted));
    }
    native::call(socket, MODEL, "roots", "project_list", json!({"path":"."}));
    let (socket, list) = next();
    let names = native::output(&list, "roots");
    for name in ["@1", "@2", "first project", "第二个目录"] {
        assert!(names.contains(name), "{names}");
    }
    native::call(
        socket,
        MODEL,
        "question",
        "ask_guidance",
        json!({"question":QUESTION}),
    );
    if interaction {
        let (socket, advice) = next();
        assert!(advice.get("tools").is_none());
        let payload: Value =
            serde_json::from_str(advice["input"][0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(payload["kind"], "question");
        assert_eq!(payload["request"]["detail"], QUESTION);
        assert_eq!(
            payload["projectAccess"],
            json!({
                "rootCount":2, "directWrites":mode != "manual",
                "scopedWriteReview":false, "scopedCommandReview":false
            })
        );
        assert_eq!(payload["prompt"], task(&c.snapshot(), &id)["prompt"]);
        native::text(
            socket,
            &json!({"decision":"answer","advice":ANSWER}).to_string(),
        );
    } else {
        owner_question(&c, &id, QUESTION, ANSWER);
    }
    let (mut socket, response) = next();
    assert!(native::output(&response, "question").contains(ANSWER));
    for (index, root) in roots.iter().enumerate() {
        let n = index + 1;
        let path = format!("@{n}/main.js");
        let read = format!("read{n}");
        let write = format!("write{n}");
        native::call(socket, MODEL, &read, "project_read", json!({"path":path}));
        let (stream, data) = next();
        assert!(native::output(&data, &read).contains(BEFORE.trim()));
        let content = format!("// {n}\n{AFTER}");
        native::call(
            stream,
            MODEL,
            &write,
            "project_write",
            json!({"path":path, "content":content}),
        );
        if mode == "manual" {
            let view = c.wait(|v| v["projectApprovals"][0].is_object());
            let approval = &view["projectApprovals"][0];
            assert_eq!(approval["taskId"], id);
            assert_eq!(approval["reviews"], json!([]));
            assert_eq!(approval["before"], BEFORE);
            assert_eq!(approval["after"], content);
            assert_eq!(fs::read_to_string(root.join("main.js")).unwrap(), BEFORE);
            send(&c.app, review(approval, true));
            assert_eq!(c.app.dispatch(review(approval, true))["ok"], false);
        }
        let (stream, edited) = next();
        assert!(native::output(&edited, &write).contains("main.js"));
        assert_eq!(fs::read_to_string(root.join("main.js")).unwrap(), content);
        socket = stream;
    }
    native::text(socket, "已更新");
    let view = c.finished(&id, "succeeded");
    assert_eq!(task(&view, &id)["codexMode"], mode);
    assert_eq!(task(&view, &id)["assistantInteraction"], interaction);
    assert_eq!(view["codexProcesses"][0]["source"], source);
    assert_eq!(view["codexProcesses"][0]["exitCode"], 0);
    assert!(view["reviewHistory"].as_array().unwrap().iter().any(|r| {
        r["taskId"] == id
            && r["kind"] == "question"
            && r["outcome"].is_string()
            && r["reviews"].as_array().unwrap().len() == usize::from(interaction)
    }));
    assert!(!view.to_string().contains("module.exports"));
    assert_eq!(
        fs::read_to_string(c.dir.path().join("outside.js")).unwrap(),
        SENTINEL
    );
    eprintln!("Verified {source} {mode}, interaction={interaction}, two non-Git roots");
}

fn matrix(source: &str) {
    for mode in ["auto_review", "manual", "full_access"] {
        for interaction in [true, false] {
            exercise(source, mode, interaction);
        }
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn bundled_access_modes_and_interaction() {
    matrix("bundled");
}

#[test]
#[ignore = "requires the verified native Codex 0.178.0 distribution"]
fn local_access_modes_and_interaction() {
    #[cfg(unix)]
    super::super::with_local_codex(
        "agent::tests::project::access::local_access_modes_and_interaction",
        || matrix("local"),
    );
    #[cfg(windows)]
    matrix("local");
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn native_user_input_is_owner_only_and_does_not_extend_the_grant() {
    let c = Case::new();
    let roots = folders(&c);
    let id = send(&c.app, request(&c, &roots, "full_access", true))["id"].take();
    let (socket, initial) = c.next();
    native::assert_owner_input_request(&initial);
    native::call(
        socket,
        MODEL,
        "native",
        "request_user_input",
        json!({"questions":[{
            "id":"format","header":"文本格式","question":QUESTION,
            "options":[{"label":"UTF-8","description":"通用文本编码"},
                       {"label":"ASCII","description":"纯英文"}]
        }]}),
    );
    owner_question(&c, &id, QUESTION, "UTF-8");
    let (socket, next) = c.next();
    assert!(native::output(&next, "native").contains("UTF-8"));
    native::call(
        socket,
        MODEL,
        "escape",
        "project_write",
        json!({
            "path":"@2/../outside.js","content":"unapproved"
        }),
    );
    c.finished(&id, "failed");
    assert_eq!(
        fs::read_to_string(c.dir.path().join("outside.js")).unwrap(),
        SENTINEL
    );
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn child_inherits_both_folders_but_a_queued_follow_up_inherits_neither() {
    let c = Case::new();
    let roots = folders(&c);
    let id = send(&c.app, request(&c, &roots, "manual", true))["id"].take();
    let (socket, _) = c.next();
    let queued = send(
        &c.app,
        json!({
            "op":"submit","assistantId":c.assistant["id"],"serviceId":c.service,
            "sessionId":task(&c.snapshot(), &id)["sessionId"],"prompt":"复核结果",
            "authorized":true,"codexMode":"auto_review","assistantInteraction":false,
            "autonomous":true
        }),
    )["id"]
        .take();
    native::call(
        socket,
        MODEL,
        "create",
        "create_child",
        json!({"name":"校对"}),
    );
    let (socket, created) = c.next();
    let child: Value = serde_json::from_str(native::output(&created, "create")).unwrap();
    native::call(
        socket,
        MODEL,
        "delegate",
        "delegate",
        json!({
            "assistant_id": child["id"], "prompt":"同步两个示例。"
        }),
    );
    let (socket, _) = c.next();
    let state = c.snapshot();
    assert_eq!(task(&state, &queued)["status"], "queued");
    let leaf = state["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["parentId"] == id)
        .unwrap();
    assert_eq!(leaf["codexMode"], "manual");
    assert_eq!(leaf["assistantInteraction"], true);
    native::call(
        socket,
        MODEL,
        "read",
        "project_read",
        json!({"path":"@1/main.js"}),
    );
    let (socket, data) = c.next();
    assert!(native::output(&data, "read").contains(BEFORE.trim()));
    // A reviewer trying to approve a technical question is not an owner decision.
    native::call(
        socket,
        MODEL,
        "guide",
        "ask_guidance",
        json!({"question":QUESTION}),
    );
    let (socket, consult) = c.next();
    assert!(consult.get("tools").is_none());
    native::text(socket, r#"{"decision":"endorse","advice":"同意修改。"}"#);
    let state = c.wait(|v| v["projectApprovals"][0].is_object());
    let q = &state["projectApprovals"][0];
    assert_eq!(q["kind"], "question");
    assert_eq!(q["taskId"], leaf["id"]);
    assert_eq!(q["treeId"], id);
    send(
        &c.app,
        json!({"op":"answer_question","id":q["id"],"answer":ANSWER}),
    );
    let (socket, answered) = c.next();
    assert!(native::output(&answered, "guide").contains(ANSWER));
    native::call(
        socket,
        MODEL,
        "write",
        "project_write",
        json!({"path":"@2/main.js","content":AFTER}),
    );
    let state = c.wait(|v| v["projectApprovals"][0].is_object());
    let approval = &state["projectApprovals"][0];
    assert_eq!(approval["taskId"], leaf["id"]);
    assert_eq!(approval["reviews"], json!([]));
    assert_eq!(
        fs::read_to_string(roots[1].join("main.js")).unwrap(),
        BEFORE
    );
    send(&c.app, review(approval, true));
    let (socket, delivered) = c.next();
    assert!(native::output(&delivered, "write").contains("main.js"));
    native::text(socket, "已完成");
    let (socket, joined) = c.next();
    assert!(native::output(&joined, "delegate").contains("已完成"));
    native::text(socket, "已汇总");
    let (socket, follow_up) = c.next();
    assert!(!native::has_tool(&follow_up, "project_read"));
    assert!(!follow_up.to_string().contains("module.exports"));
    native::call(
        socket,
        MODEL,
        "ask",
        "ask_guidance",
        json!({"question":QUESTION}),
    );
    owner_question(&c, &queued, QUESTION, ANSWER);
    let (socket, _) = c.next();
    native::text(socket, "复核完成");
    let view = c.finished(&queued, "succeeded");
    assert_eq!(task(&view, &id)["status"], "succeeded");
    assert_eq!(task(&view, &queued)["project"], false);
    assert_eq!(task(&view, &queued)["codexMode"], "auto_review");
    assert_eq!(task(&view, &queued)["assistantInteraction"], false);
    assert_eq!(fs::read_to_string(roots[1].join("main.js")).unwrap(), AFTER);
}
