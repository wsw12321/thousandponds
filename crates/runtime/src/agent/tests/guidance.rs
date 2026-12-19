//! A real Desktop dispatcher, queue, SQLite store and pinned app-server. Only
//! the model responses and the owner at the IPC boundary are scripted.
use super::{
    AFTER, BEFORE, Case, MODEL, close_tree, compact, loopback_desktop, native, open_tree,
    project_events, review, send, task,
};
use serde_json::{Value, json};
use std::{net::TcpStream, sync::Barrier, thread};

const QUESTION: &str = "接口应导出数字还是字符串？";
const ANSWER: &str = "保留原来的数字类型。";
const ADVICE: &str = "核对现有接口并保留类型。";

fn ask(socket: TcpStream) {
    native::call(
        socket,
        MODEL,
        "q1",
        "ask_guidance",
        json!({"question":QUESTION}),
    );
}

fn answer(row: &Value) -> Value {
    json!({"op":"answer_question","id":row["id"],"answer":ANSWER})
}

fn write(socket: TcpStream, call_id: &str, path: &str) {
    native::call(
        socket,
        MODEL,
        call_id,
        "project_write",
        json!({"path":path,"content":AFTER}),
    );
}

impl Case {
    fn running_bundled_attempt(&self, task_id: &Value) -> (u64, u64) {
        let view = self.snapshot();
        let mut matches = view["codexProcesses"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["taskId"] == *task_id && p["status"] == "running");
        let record = matches.next().unwrap();
        assert!(matches.next().is_none());
        assert_eq!(record["source"], "bundled");
        (
            record["id"].as_u64().unwrap(),
            record["pid"].as_u64().unwrap(),
        )
    }

    fn start_tree(&self, autonomous: bool, preapprove: bool) -> (Value, Value, TcpStream) {
        let mut request = self.request("完成项目任务", true);
        request["autonomous"] = json!(autonomous);
        if preapprove {
            request["preapproval"] = json!({"writePaths":["main.js"],"commands":[],"minutes":5});
        }
        let root = send(&self.app, request)["id"].take();
        let (leaf, socket) = open_tree(self, "bundled", &root);
        let view = self.snapshot();
        let tasks = view["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 5);
        assert!(tasks.iter().all(|t| t["autonomous"] == autonomous));
        assert_eq!(
            view["preapprovals"].as_array().unwrap().len(),
            usize::from(preapprove)
        );
        if preapprove {
            assert_eq!(view["preapprovals"][0]["treeId"], root);
        }
        (root, leaf, socket)
    }

    // The active worker asks a text-only coordinator, never an additional CLI.
    fn consultation(&self, reviewer: &Value, kind: &str) -> (TcpStream, Value) {
        let (socket, request) = self.next();
        assert!(request.get("tools").is_none());
        assert_eq!(request["store"], false);
        let input: Value =
            serde_json::from_str(request["input"][0]["content"].as_str().unwrap()).unwrap();
        assert_eq!(input["kind"], kind);
        assert_eq!(input["reviewerId"], reviewer["assistantId"]);
        assert_eq!(input["prompt"], reviewer["prompt"]);
        if kind != "research" {
            assert_eq!(input["autonomous"], reviewer["autonomous"]);
        }
        if matches!(kind, "question" | "research") {
            assert_eq!(input["request"]["detail"], QUESTION);
        }
        if reviewer["parentId"].is_null() && reviewer["phase"] != "standard" {
            assert!(input["reviews"].to_string().contains(ADVICE));
        }
        (socket, input)
    }

    fn advise(&self, reviewer: &Value, kind: &str, decision: &str, advice: &str) {
        let (socket, _) = self.consultation(reviewer, kind);
        compact(
            socket,
            &json!({"decision":decision,"advice":advice}).to_string(),
        );
    }

    fn advise_both(&self, leaf: &Value, kind: &str, decision: &str, advice: &str) {
        let view = self.snapshot();
        let parent = task(&view, &task(&view, leaf)["parentId"]);
        let root = task(&view, &parent["parentId"]);
        self.advise(parent, kind, "escalate", ADVICE);
        self.advise(root, kind, decision, advice);
    }

    pub(super) fn refer_project(&self, leaf: &Value) {
        if task(&self.snapshot(), leaf)["parentId"].is_string() {
            self.advise_both(leaf, "project", "escalate", "请使用者核准本次操作。");
        }
    }

    fn pending_question(&self, leaf: &Value) -> Value {
        let view = self.wait(|v| v["projectApprovals"][0].is_object());
        let row = &view["projectApprovals"][0];
        assert_eq!(row["taskId"], *leaf);
        assert_eq!(row["sessionId"], task(&view, leaf)["sessionId"]);
        assert_eq!(row["rootId"], self.assistant["id"]);
        assert_eq!(row["kind"], "question");
        assert_eq!(row["detail"], QUESTION);
        assert!(row["expiresAt"].is_number());
        assert_eq!(self.app.dispatch(review(row, true))["ok"], false);
        row.clone()
    }

    fn race_replies(&self, reply: Value) {
        let ready = Barrier::new(2);
        thread::scope(|scope| {
            let send_once = || {
                ready.wait();
                self.app.dispatch(reply.clone())["ok"].as_bool().unwrap()
            };
            let other = scope.spawn(send_once);
            assert_ne!(send_once(), other.join().unwrap());
        });
        assert_eq!(self.app.dispatch(reply)["ok"], false);
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn owner_answers_then_reviews_once_after_two_hops() {
    let c = Case::new();
    let (root, leaf, socket) = c.start_tree(false, false);
    let running = c.running_bundled_attempt(&leaf);
    ask(socket);
    c.advise_both(&leaf, "question", "escalate", "确认兼容要求。");
    let q = c.pending_question(&leaf);
    let view = c.snapshot();
    let parent = task(&view, &task(&view, &leaf)["parentId"]);
    assert_eq!(q["treeId"], root);
    assert_eq!(q["reviews"][0]["assistantId"], parent["assistantId"]);
    assert_eq!(q["reviews"][0]["advice"], ADVICE);
    assert_eq!(q["reviews"][1]["assistantId"], c.assistant["id"]);
    assert_eq!(q["reviews"][1]["source"], "assistant");
    assert_eq!(task(&view, &root)["status"], "waiting");
    c.race_replies(answer(&q));
    let (socket, resumed) = c.next();
    assert!(native::output(&resumed, "q1").contains(ANSWER));
    assert_eq!(c.running_bundled_attempt(&leaf), running);
    write(socket, "change1", "main.js");
    // Even a root model's recommendation cannot authorize a write.
    c.advise_both(&leaf, "project", "endorse", "建议更新导出值。");
    let pending = c.approval(&leaf);
    assert_eq!(pending["kind"], "project");
    assert_eq!(pending["treeId"], root);
    assert_eq!(pending["before"], BEFORE);
    assert_eq!(pending["after"], AFTER);
    assert_ne!(q["id"], pending["id"]);
    assert_eq!(c.main_js(), BEFORE);
    for stale in [answer(&q), answer(&pending), review(&q, true)] {
        assert_eq!(c.app.dispatch(stale)["ok"], false);
    }
    c.race_replies(review(&pending, true));
    let (socket, resumed) = c.next();
    assert!(native::output(&resumed, "change1").contains("main.js"));
    assert_eq!(c.main_js(), AFTER);
    compact(socket, "修改已完成");
    let view = close_tree(&c, &root);
    assert_eq!(
        project_events(&view, &leaf)
            .filter(|d| d.contains("写入"))
            .count(),
        1
    );
    assert_eq!(view["codexProcesses"].as_array().unwrap().len(), 3);
    for text in [QUESTION, ANSWER, BEFORE, AFTER] {
        assert!(!view.to_string().contains(text));
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn standard_delegation_preserves_scope_and_guidance_without_authorizing_a_follow_up() {
    for tool in ["delegate", "delegate_batch"] {
        let c = Case::new();
        let root = c.submit("请下级查看根目录的可见文件名", false);
        let (socket, request) = c.next();
        assert!(native::has_tool(&request, tool));
        assert!(native::has_tool(&request, "project_list"));
        native::call(
            socket,
            MODEL,
            "create",
            "create_child",
            json!({"name":"目录检查"}),
        );
        let (socket, created) = c.next();
        let child: Value = serde_json::from_str(native::output(&created, "create")).unwrap();
        let assignment = json!({"assistant_id":child["id"],"prompt":"只查看项目根目录的文件名"});
        let args = if tool == "delegate" {
            assignment
        } else {
            json!({"tasks":[assignment]})
        };
        native::call(socket, MODEL, "send", tool, args);
        let (socket, delegated) = c.next();
        assert!(native::has_tool(&delegated, "project_list"));
        assert!(native::has_tool(&delegated, "ask_guidance"));
        let view = c.snapshot();
        let forwarded = view["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["parentId"] == root)
            .unwrap();
        let id = &forwarded["id"];
        assert_eq!(forwarded["assistantId"], child["id"]);
        assert_eq!(forwarded["project"], true);
        assert_eq!(forwarded["phase"], "standard");
        assert_eq!(task(&view, &root)["status"], "waiting");
        let running = c.running_bundled_attempt(id);
        ask(socket);
        c.advise(task(&view, &root), "question", "escalate", ADVICE);
        let q = c.pending_question(id);
        assert_eq!(q["treeId"], root);
        send(&c.app, answer(&q));
        assert_eq!(c.app.dispatch(answer(&q))["ok"], false);
        let (socket, resumed) = c.next();
        assert!(native::output(&resumed, "q1").contains(ANSWER));
        assert_eq!(c.running_bundled_attempt(id), running);
        native::call(socket, MODEL, "list", "project_list", json!({"path":"."}));
        let (socket, listed) = c.next();
        let names = native::output(&listed, "list");
        assert!(names.contains("main.js") && !names.contains(".env"));
        assert_eq!(c.running_bundled_attempt(id), running);
        compact(socket, names);
        let (socket, joined) = c.next();
        assert!(native::output(&joined, "send").contains("main.js"));
        compact(socket, names);
        let done = c.finished(&root, "succeeded");
        assert_eq!(task(&done, &root)["result"], names);
        assert_eq!(project_events(&done, id).count(), 1);
        assert!(!done.to_string().contains(ANSWER));

        // A new owner message in the child's session has its own task tree.
        let follow = json!({"op":"submit","assistantId":child["id"],"sessionId":forwarded["sessionId"],
            "serviceId":c.service,"prompt":"再看一次","authorized":true});
        let mut invalid = follow.clone();
        invalid["projectId"] = c.app.select_project(&c.root).unwrap()["id"].take();
        invalid["projectAuthorized"] = json!(false);
        assert_eq!(c.app.dispatch(invalid)["ok"], false);
        let new_id = send(&c.app, follow)["id"].take();
        let (socket, next) = c.next();
        assert!(!native::has_tool(&next, "project_list"));
        assert!(next.to_string().contains("选择项目"));
        compact(socket, "本轮未授权，请选择项目后重新提交。");
        let after = c.finished(&new_id, "succeeded");
        assert_eq!(task(&after, &new_id)["project"], false);
        assert!(task(&after, &new_id)["parentId"].is_null());
        assert_eq!(project_events(&after, &new_id).count(), 0);
        assert_eq!(task(&after, id), task(&done, id));
        assert_eq!(after["tasks"].as_array().unwrap().len(), 3);
        assert_eq!(c.main_js(), BEFORE);
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn autonomous_root_answers_and_parent_endorses_only_a_preapproved_edit() {
    let c = Case::new();
    let (root, leaf, socket) = c.start_tree(true, true);
    ask(socket);
    let view = c.snapshot();
    let parent = task(&view, &task(&view, &leaf)["parentId"]);
    let assignment = "核对接口兼容要求。";
    let evidence = "现有数字类型可直接保留。";
    c.advise_both(&leaf, "question", "research", assignment);
    let (socket, research) = c.consultation(parent, "research");
    assert_eq!(research["assignment"], assignment);
    compact(socket, evidence);
    let (socket, reconsider) = c.consultation(task(&view, &root), "question");
    assert_eq!(reconsider["evidence"], evidence);
    assert_eq!(reconsider["researchAvailable"], false);
    compact(
        socket,
        &json!({"decision":"answer","advice":ANSWER}).to_string(),
    );
    let (socket, resumed) = c.next();
    assert!(native::output(&resumed, "q1").contains(ANSWER));
    write(socket, "change1", "main.js");
    c.advise(parent, "project", "endorse", "同意限定文件内的修改。");
    let (socket, result) = c.next();
    assert!(native::output(&result, "change1").contains("main.js"));
    assert_eq!(c.main_js(), AFTER);
    assert_eq!(c.snapshot()["projectApprovals"], json!([]));
    // A regenerated tool ID after resuming is not a reason to rewrite bytes.
    // Do not send any reviewer response for the repeated operation.
    let file = c.root.join("main.js");
    let modified = file.metadata().unwrap().modified().unwrap();
    write(socket, "change2", "main.js");
    let (socket, repeated) = c.next();
    assert!(native::output(&repeated, "change2").contains("未重复写入"));
    assert_eq!(file.metadata().unwrap().modified().unwrap(), modified);
    assert_eq!(c.main_js(), AFTER);
    compact(socket, "已在约定范围内写入");
    let view = close_tree(&c, &root);
    assert_eq!(view["codexProcesses"].as_array().unwrap().len(), 3);
    c.wait(|v| v["preapprovals"] == json!([]));
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn advice_cannot_expand_or_restore_the_owner_grant() {
    for revoked in [false, true] {
        let c = Case::new();
        let (root, leaf, socket) = c.start_tree(true, true);
        let path = if revoked {
            let revoke = json!({"op":"revoke_preapproval","treeId":root});
            send(&c.app, revoke.clone());
            assert_eq!(c.app.dispatch(revoke)["ok"], false);
            assert_eq!(c.snapshot()["preapprovals"], json!([]));
            "main.js"
        } else {
            "main.js.copy.js"
        };
        write(socket, "change1", path);
        c.advise_both(&leaf, "project", "endorse", "建议放行。");
        let pending = c.approval(&leaf);
        assert!(pending["action"].as_str().unwrap().contains(path));
        send(&c.app, review(&pending, false));
        c.wait(|v| task(v, &leaf)["status"] == "failed");
        assert_eq!(c.app.dispatch(review(&pending, true))["ok"], false);
        send(&c.app, json!({"op":"cancel","taskId":root}));
        assert_eq!(c.main_js(), BEFORE);
        assert!(!c.root.join("main.js.copy.js").exists());
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn unsupported_install_is_reviewed_but_cannot_be_authorized() {
    let c = Case::new();
    let (root, leaf, socket) = c.start_tree(true, true);
    native::call(
        socket,
        MODEL,
        "install1",
        "project_request",
        json!({"kind":"install","reason":"测试需要额外依赖。"}),
    );
    c.advise_both(&leaf, "project", "endorse", "建议安装。");
    let view = c.wait(|v| task(v, &leaf)["status"] == "failed");
    assert_eq!(view["projectApprovals"], json!([]));
    assert_eq!(project_events(&view, &leaf).count(), 0);
    assert_eq!(c.main_js(), BEFORE);
    assert!(!c.root.join("node_modules").exists());
    send(&c.app, json!({"op":"cancel","taskId":root}));
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn cancelled_and_restarted_questions_cannot_be_answered_or_replayed() {
    let mut c = Case::new();
    for restart in [false, true] {
        let id = c.submit("核对兼容性", false);
        let (socket, _) = c.next();
        ask(socket);
        let row = c.pending_question(&id);
        if restart {
            c.app.shutdown();
            drop(c.app);
            c.app = loopback_desktop(c.dir.path(), &c.provider);
            let view = c.finished(&id, "failed");
            assert_eq!(view["codexProcesses"], json!([]));
        } else {
            send(&c.app, json!({"op":"cancel","taskId":id}));
            c.finished(&id, "cancelled");
        }
        assert_eq!(c.app.dispatch(answer(&row))["ok"], false);
        assert_eq!(
            c.app.dispatch(json!({"op":"retry","taskId":id}))["ok"],
            false
        );
        assert_eq!(c.main_js(), BEFORE);
        assert!(!c.snapshot().to_string().contains(QUESTION));
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn autonomous_uncertainty_stops_without_an_owner_question() {
    let c = Case::new();
    let mut request = c.request("选择兼容策略", false);
    request["autonomous"] = json!(true);
    let id = send(&c.app, request)["id"].take();
    let (socket, _) = c.next();
    ask(socket);
    c.advise(
        task(&c.snapshot(), &id),
        "question",
        "escalate",
        "无法核实版本兼容性。",
    );
    let view = c.finished(&id, "failed");
    assert!(
        task(&view, &id)["result"]
            .as_str()
            .is_some_and(|v| v.contains("自主"))
    );
    assert_eq!(c.main_js(), BEFORE);
}

fn submit_chat(c: &Case, prompt: &str) -> Value {
    send(
        &c.app,
        json!({"op":"submit","assistantId":c.assistant["id"],"sessionId":null,
               "serviceId":c.service,"prompt":prompt,"authorized":true}),
    )["id"]
        .take()
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn matching_provider_ids_in_parallel_sessions_do_not_route_the_owner_reply() {
    let c = Case::new();
    let left = submit_chat(&c, "检查第一处接口");
    let right = submit_chat(&c, "检查第二处接口");
    for _ in 0..2 {
        let (socket, request) = c.next();
        assert!(!native::has_tool(&request, "project_write"));
        ask(socket);
    }
    let view = c.wait(|v| v["projectApprovals"].as_array().unwrap().len() == 2);
    let row = |id: &Value| {
        let one = view["projectApprovals"]
            .as_array()
            .unwrap()
            .iter()
            .find(|q| q["taskId"] == *id)
            .unwrap();
        assert_eq!(one["sessionId"], task(&view, id)["sessionId"]);
        one
    };
    let (first, second) = (row(&left), row(&right));
    assert_ne!(first["id"], second["id"]);
    assert_ne!(first["sessionId"], second["sessionId"]);
    send(&c.app, answer(second));
    let (socket, resumed) = c.next();
    assert!(native::has_message(&resumed, "user", "检查第二处接口"));
    assert!(native::output(&resumed, "q1").contains(ANSWER));
    assert_eq!(c.snapshot()["projectApprovals"][0]["id"], first["id"]);
    // Text resembling a control command is only a final message.
    compact(socket, &json!({"op":"cancel","taskId":left}).to_string());
    send(
        &c.app,
        json!({"op":"answer_question","id":first["id"],"answer":"使用字符串。"}),
    );
    let (socket, resumed) = c.next();
    assert!(native::has_message(&resumed, "user", "检查第一处接口"));
    assert!(!resumed.to_string().contains(ANSWER));
    assert!(native::output(&resumed, "q1").contains("使用字符串。"));
    compact(socket, "已完成");
    c.finished(&left, "succeeded");
    c.finished(&right, "succeeded");
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn chat_retry_never_replays_or_reopens_an_old_question() {
    let mut c = Case::new();
    let id = submit_chat(&c, "检查参数类型");
    let (socket, _) = c.next();
    ask(socket);
    let stale = c.pending_question(&id);
    c.app.shutdown();
    drop(c.app);
    c.app = loopback_desktop(c.dir.path(), &c.provider);
    c.finished(&id, "interrupted");
    assert_eq!(c.app.dispatch(answer(&stale))["ok"], false);
    send(&c.app, json!({"op":"retry","taskId":id}));
    let (socket, request) = c.next();
    assert!(!request.to_string().contains(QUESTION));
    ask(socket);
    let view = c.finished(&id, "failed");
    assert_eq!(view["projectApprovals"], json!([]));
    assert_eq!(c.app.dispatch(answer(&stale))["ok"], false);
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn revoking_while_the_supervisor_is_reviewing_prevents_the_commit() {
    let c = Case::new();
    let (root, leaf, socket) = c.start_tree(false, true);
    ask(socket);
    let view = c.snapshot();
    let parent = task(&view, &task(&view, &leaf)["parentId"]);
    c.advise(parent, "question", "answer", ANSWER);
    let (socket, resumed) = c.next();
    assert!(native::output(&resumed, "q1").contains(ANSWER));
    write(socket, "change1", "main.js");
    let (socket, review) = c.consultation(parent, "project");
    assert_eq!(review["eligible"], true);
    assert_eq!(review["request"]["before"], BEFORE);
    assert_eq!(review["request"]["after"], AFTER);
    send(&c.app, json!({"op":"revoke_preapproval","treeId":root}));
    compact(
        socket,
        r#"{"decision":"endorse","advice":"修改符合接口要求。"}"#,
    );
    let view = c.wait(|v| task(v, &leaf)["status"] == "failed");
    assert!(
        task(&view, &leaf)["result"]
            .as_str()
            .unwrap()
            .contains("撤销")
    );
    assert_eq!(view["projectApprovals"], json!([]));
    assert_eq!(c.main_js(), BEFORE);
    send(&c.app, json!({"op":"cancel","taskId":root}));
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn parent_can_endorse_only_the_selected_offline_command() {
    let check = super::PYTHON[0];
    for allowed in [false, true] {
        let c = Case::new();
        let mut request = c.request("完成项目任务", true);
        let authorized = if allowed { check.0 } else { "python_test" };
        request["preapproval"] = json!({"writePaths":[],"commands":[authorized],"minutes":5});
        let root = send(&c.app, request)["id"].take();
        let (leaf, socket) = open_tree(&c, "bundled", &root);
        native::call(
            socket,
            MODEL,
            "build1",
            "project_run",
            json!({"command":check.0}),
        );
        let view = c.snapshot();
        let parent = task(&view, &task(&view, &leaf)["parentId"]);
        let (socket, input) = c.consultation(parent, "project");
        assert_eq!(input["eligible"], allowed);
        assert!(
            input["request"]["action"]
                .as_str()
                .unwrap()
                .contains(check.1)
        );
        compact(
            socket,
            &json!({"decision":"endorse","advice":ADVICE}).to_string(),
        );
        if !allowed {
            c.advise(task(&view, &root), "project", "endorse", "建议运行。");
            let pending = c.approval(&leaf);
            assert!(pending["action"].as_str().unwrap().contains(check.1));
            send(&c.app, review(&pending, false));
            let view = c.wait(|v| task(v, &leaf)["status"] == "failed");
            assert_eq!(project_events(&view, &leaf).count(), 0);
            send(&c.app, json!({"op":"cancel","taskId":root}));
            continue;
        }
        let success = |v: &Value| {
            project_events(v, &leaf).any(|e| e.contains(check.1) && e.contains("退出码 0"))
        };
        let view = c.wait(|v| {
            assert_eq!(v["projectApprovals"], json!([]));
            success(v) || task(v, &leaf)["status"] != "running"
        });
        assert_eq!(c.main_js(), BEFORE);
        assert!(!c.root.join("__pycache__").exists());
        if !success(&view) {
            Case::assert_unavailable(&view, &leaf, check);
            assert!(!super::require_commands());
            assert!(
                task(&view, &leaf)["result"]
                    .as_str()
                    .unwrap()
                    .contains("预检")
            );
            send(&c.app, json!({"op":"cancel","taskId":root}));
            continue;
        }
        assert!(project_events(&view, &leaf).any(|e| e.contains(check.1) && e.contains("PID")));
        let (socket, result) = c.next();
        assert!(native::output(&result, "build1").contains("退出码 0"));
        compact(socket, "已检查语法");
        close_tree(&c, &root);
    }
}
