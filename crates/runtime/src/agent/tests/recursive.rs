//! Desktop IPC, leased jobs and the real pinned app-server. The provider is
//! local and scripted, including planning decisions and out-of-order replies.
use super::{DEADLINE, PROMPT, RESULT, desktop_fixture, native, send};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    thread,
    time::{Duration, Instant},
};

const CHECK: &str = "复核目录与索引";
const LAYOUT: &str = "检查封面版式";
const INDEX: &str = "核对索引条目";
const PAGES: &str = "核对目录页码";
const FOLLOW: &str = "只告诉我原文页码";
const PRIVATE: &str = "第 23 页";

fn plan(prompt: &str) -> Value {
    match prompt {
        PROMPT => json!({"kind":"split","tasks":[
            {"name":"资料组","prompt":CHECK}, {"name":"排版组","prompt":LAYOUT}
        ]}),
        CHECK => json!({"kind":"split","tasks":[
            {"name":"索引员","prompt":INDEX}, {"name":"校对员","prompt":PAGES}
        ]}),
        _ => json!({"kind":"leaf","reason":"只需核实单项内容，无法继续独立拆分"}),
    }
}

fn summarize(prompt: &str, children: &[Value]) -> &'static str {
    let (expected, result) = match prompt {
        PROMPT => ([(CHECK, "资料已核实"), (LAYOUT, "版式正确")], RESULT),
        CHECK => ([(INDEX, "索引正确"), (PAGES, "页码正确")], "资料已核实"),
        _ => panic!("unexpected summary"),
    };
    assert_eq!(children.len(), expected.len());
    for (row, (task, answer)) in children.iter().zip(expected) {
        assert_eq!(row["prompt"], task);
        assert_eq!(row["status"], "succeeded");
        assert_eq!(row["result"], answer);
    }
    result
}

fn task<'a>(view: &'a Value, prompt: &str) -> &'a Value {
    view["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["prompt"] == prompt)
        .unwrap()
}

fn coordination_input(request: &Value) -> Value {
    assert!(request.get("tools").is_none());
    assert!(request.get("tool_choice").is_none());
    assert!(request.get("text").is_none());
    assert_eq!(request["store"], false);
    assert_eq!(request["input"][0]["role"], "user");
    let data: Value =
        serde_json::from_str(request["input"][0]["content"].as_str().unwrap()).unwrap();
    assert_eq!(data["projectAuthorized"], false);
    data
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn same_responses_service_handles_standard_and_recursive_turns_with_metadata() {
    use thousandponds_core::Protocol;

    let model = "gpt-6.3-astra";
    let (_dir, desktop, gateway, assistant, service) =
        super::desktop_fixture_model(Protocol::Openai, model);
    let snapshot = || send(&desktop, json!({"op":"snapshot"}))["snapshot"].take();
    let reply =
        |socket, value| native::split_text(socket, model, value, "", || {}, super::End::IdOnly);
    for recursive in [false, true] {
        let result = send(
            &desktop,
            json!({"op":"submit","assistantId":assistant["id"],"sessionId":null,
                "serviceId":service,"prompt":PROMPT,"authorized":true,"recursive":recursive}),
        );
        if recursive {
            let (socket, request) = gateway.receive("/custom/v1");
            assert_eq!(coordination_input(&request)["prompt"], PROMPT);
            assert_eq!(snapshot()["codexProcesses"].as_array().unwrap().len(), 1);
            reply(socket, r#"{"kind":"leaf","reason":"单项检查"}"#);
        }
        let (socket, request) = gateway.next();
        assert_eq!(native::has_tool(&request, "list_children"), !recursive);
        assert!(!native::has_tool(&request, "project_list"));
        reply(socket, RESULT);
        let start = Instant::now();
        loop {
            let view = snapshot();
            let row = view["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["id"] == result["id"])
                .unwrap();
            if row["status"] == "succeeded" {
                assert_eq!(row["result"], RESULT);
                assert_eq!(row["phase"], if recursive { "leaf" } else { "standard" });
                break;
            }
            assert!(start.elapsed() < DEADLINE, "{row:?}");
            thread::sleep(Duration::from_millis(20));
        }
    }
    desktop.shutdown();
    let view = snapshot();
    assert_eq!(view["tasks"].as_array().unwrap().len(), 2);
    let processes = view["codexProcesses"].as_array().unwrap();
    assert_eq!(processes.len(), 2);
    assert!(
        processes
            .iter()
            .all(|p| p["source"] == "bundled" && p["status"] == "succeeded")
    );
    assert_eq!(
        gateway.listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn recursive_desktop_only_runs_leaves_and_delivers_a_private_follow_up() {
    verify_recursive_desktop("bundled");
}

#[cfg(unix)]
#[test]
#[ignore = "requires the packaged Codex executable"]
fn recursive_leaves_use_the_selected_local_codex() {
    super::with_local_codex(
        "agent::tests::recursive::recursive_leaves_use_the_selected_local_codex",
        || verify_recursive_desktop("local"),
    );
}

fn verify_recursive_desktop(source: &str) {
    let (_dir, desktop, gateway, assistant, service) = desktop_fixture();
    let snapshot = || send(&desktop, json!({"op":"snapshot"}))["snapshot"].take();
    if source == "local" {
        send(&desktop, json!({"op":"set_codex_source","source":source}));
    }
    assert_eq!(snapshot()["codexSource"], source);
    send(
        &desktop,
        json!({"op":"submit","assistantId":assistant["id"],"sessionId":null,
        "serviceId":service,"prompt":PROMPT,"authorized":true,"recursive":true}),
    );

    // The two jobs per root can arrive in either order. Each node must be
    // planned once before it executes or joins. No paid request may repeat.
    let mut plans = HashSet::from([PROMPT, CHECK, LAYOUT, INDEX, PAGES, FOLLOW]);
    let mut executions = HashSet::from([LAYOUT, INDEX, PAGES, FOLLOW]);
    let mut joins = HashSet::from([PROMPT, CHECK]);
    while !plans.is_empty() || !executions.is_empty() || !joins.is_empty() {
        let (socket, request) = gateway.receive("/custom/v1");
        if request.get("tools").is_none() {
            let data = coordination_input(&request);
            let prompt = data["prompt"].as_str().unwrap();
            if let Some(children) = data["children"].as_array().filter(|x| !x.is_empty()) {
                assert!(!plans.contains(prompt) && joins.remove(prompt));
                assert!(!data.to_string().contains(FOLLOW));
                assert!(!data.to_string().contains(PRIVATE));
                native::split_text(
                    socket,
                    super::MODEL,
                    summarize(prompt, children),
                    "",
                    || {},
                    super::End::IdOnly,
                );
            } else {
                assert!(plans.remove(prompt), "unexpected plan for {prompt}");
                if prompt == FOLLOW {
                    assert_eq!(task(&snapshot(), PAGES)["status"], "succeeded");
                }
                native::split_text(
                    socket,
                    super::MODEL,
                    &plan(prompt).to_string(),
                    "",
                    || {},
                    super::End::IdOnly,
                );
            }
            continue;
        }

        native::assert_request(&request);
        for tool in request["tools"].as_array().unwrap() {
            assert!(matches!(
                tool["name"].as_str(),
                Some("search_memory" | "suggest_memory" | "ask_guidance")
            ));
        }
        let prompt = request["input"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|item| item["role"] == "user")
            .unwrap()["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            !plans.contains(prompt) && executions.remove(prompt),
            "unexpected CLI for {prompt}"
        );
        let answer = match prompt {
            LAYOUT => "版式正确",
            INDEX => "索引正确",
            PAGES => {
                // Deliberately withhold the native response until the user's
                // next turn has actually been persisted against this session.
                let view = snapshot();
                let target = task(&view, PAGES);
                assert_eq!(target["status"], "running");
                assert!(view["codexProcesses"].as_array().unwrap().iter().any(|p| {
                    p["taskId"] == target["id"]
                        && p["status"] == "running"
                        && p["source"] == source
                        && p["pid"].is_number()
                }));
                assert_eq!(target["initiatorId"], task(&view, CHECK)["assistantId"]);
                assert_eq!(target["parentId"], task(&view, CHECK)["id"]);
                assert!(target["sessionId"].is_string());
                send(
                    &desktop,
                    json!({"op":"submit","assistantId":target["assistantId"],
                    "sessionId":target["sessionId"],"serviceId":service,
                    "prompt":FOLLOW,"authorized":true}),
                );
                let view = snapshot();
                let follow_up = task(&view, FOLLOW);
                assert_eq!(follow_up["status"], "queued");
                assert_eq!(follow_up["phase"], "planning");
                assert!(follow_up["initiatorId"].is_null() && follow_up["parentId"].is_null());
                assert_eq!(follow_up["sessionId"], target["sessionId"]);
                assert_eq!(follow_up["assistantId"], target["assistantId"]);
                "页码正确"
            }
            FOLLOW => {
                assert!(native::has_message(&request, "assistant", "页码正确"));
                assert!(!request.to_string().contains(INDEX));
                PRIVATE
            }
            _ => unreachable!(),
        };
        native::text(socket, answer);
    }

    let start = Instant::now();
    loop {
        let view = snapshot();
        assert_eq!(view["assistants"].as_array().unwrap().len(), 5);
        assert_eq!(view["sessions"].as_array().unwrap().len(), 5);
        let tasks = view["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 6);
        if tasks.iter().all(|t| t["status"] == "succeeded") {
            assert_eq!(task(&view, PROMPT)["result"], RESULT);
            assert_eq!(task(&view, FOLLOW)["result"], PRIVATE);
            // Each leaf gets exactly one attempt. Planning and joining must
            // never start a process, regardless of the selected source.
            let rows = view["codexProcesses"].as_array().unwrap();
            assert_eq!(rows.len(), 4);
            for prompt in [LAYOUT, INDEX, PAGES, FOLLOW] {
                let leaf = task(&view, prompt);
                assert_eq!(leaf["phase"], "leaf");
                let row = rows.iter().find(|p| p["taskId"] == leaf["id"]).unwrap();
                assert_eq!(row["source"], source);
                assert_eq!(row["status"], "succeeded");
                assert_eq!(row["exitCode"], 0);
                assert!(row["pid"].is_number() && row["endedAt"].is_number());
            }
            let visible = view["codexProcesses"].to_string();
            for private in [PROMPT, RESULT, CHECK, PAGES, FOLLOW, PRIVATE] {
                assert!(!visible.contains(private));
            }
            break;
        }
        assert!(start.elapsed() < DEADLINE, "{tasks:?}");
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn cancelling_parallel_planners_blocks_late_execution_and_new_assignments() {
    let (_dir, desktop, gateway, assistant, service) = desktop_fixture();
    let snapshot = || send(&desktop, json!({"op":"snapshot"}))["snapshot"].take();
    let root = send(
        &desktop,
        json!({"op":"submit","assistantId":assistant["id"],"sessionId":null,
        "serviceId":service,"prompt":PROMPT,"authorized":true,"recursive":true}),
    );
    let (socket, request) = gateway.receive("/custom/v1");
    assert_eq!(coordination_input(&request)["prompt"], PROMPT);
    native::text(socket, &plan(PROMPT).to_string());

    // Prove concurrent planning by withholding both responses until both
    // children are on the wire. Their replies must not resurrect either job.
    let first = gateway.receive("/custom/v1");
    let second = gateway.receive("/custom/v1");
    let view = snapshot();
    assert_eq!(task(&view, PROMPT)["status"], "waiting");
    for prompt in [CHECK, LAYOUT] {
        assert_eq!(task(&view, prompt)["phase"], "planning");
        assert_eq!(task(&view, prompt)["status"], "running");
    }
    send(&desktop, json!({"op":"cancel","taskId":root["id"]}));
    assert!(
        snapshot()["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["status"] == "cancelled")
    );
    for (socket, request) in [first, second] {
        let data = coordination_input(&request);
        native::text(socket, &plan(data["prompt"].as_str().unwrap()).to_string());
    }
    desktop.shutdown();
    let view = snapshot();
    assert_eq!(view["codexProcesses"], json!([]));
    assert_eq!(view["assistants"].as_array().unwrap().len(), 3);
    let tasks = view["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 3);
    assert!(tasks.iter().all(|task| task["status"] == "cancelled"));
    assert_eq!(
        gateway.listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

// Exercise the same owner request as the conversation composer. A successful
// HTTP status is not a planning decision, even if a complete-looking item
// arrives before a refusal, truncation or conflicting final envelope.
fn failed_planning_stream(events: &[Value], diagnostic: &str) {
    use std::io::{ErrorKind, Write};

    let (_dir, desktop, gateway, assistant, service) = desktop_fixture();
    let submitted = send(
        &desktop,
        json!({"op":"submit","assistantId":assistant["id"],"sessionId":null,
            "serviceId":service,"prompt":PROMPT,"authorized":true,"recursive":true}),
    );
    let (mut socket, request) = gateway.receive("/custom/v1");
    assert_eq!(coordination_input(&request)["prompt"], PROMPT);
    let mut response = String::from(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Request-Id: private-upstream-id\r\nConnection: close\r\n\r\n",
    );
    for event in events {
        let kind = event["type"].as_str().unwrap();
        response.push_str(&format!("event: {kind}\ndata: {event}\n\n"));
    }
    socket.write_all(response.as_bytes()).unwrap();
    drop(socket);

    let start = Instant::now();
    loop {
        assert_eq!(
            gateway.listener.accept().unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        let view = send(&desktop, json!({"op":"snapshot"}))["snapshot"].take();
        let visible = view.to_string();
        for private in [PRIVATE, CHECK, LAYOUT] {
            assert!(!visible.contains(private), "provider text leaked");
        }
        assert_eq!(view["codexProcesses"], json!([]));
        for field in ["assistants", "sessions", "tasks"] {
            assert_eq!(view[field].as_array().unwrap().len(), 1, "{field}");
        }
        let root = &view["tasks"][0];
        assert_eq!(root["id"], submitted["id"]);
        assert_eq!(root["phase"], "planning");
        if root["status"] != "running" {
            assert_eq!(root["status"], "failed");
            let events = view["events"].as_array().unwrap();
            assert_eq!(events.iter().filter(|e| e["kind"] == "model").count(), 1);
            assert!(
                !events
                    .iter()
                    .any(|e| e["kind"] == "cli" || e["kind"] == "tool")
            );
            let message = root["result"].as_str().unwrap();
            assert!(!message.contains(PROMPT));
            assert!(message.contains("评估拆分 · OpenAI Responses"));
            assert!(!visible.contains("private-upstream-id"));
            assert!(
                message.contains(diagnostic),
                "expected {diagnostic}, got {message}"
            );
            break;
        }
        assert!(start.elapsed() < DEADLINE, "planner did not terminate");
        thread::sleep(Duration::from_millis(20));
    }
    desktop.shutdown();
    assert_eq!(
        gateway.listener.accept().unwrap_err().kind(),
        ErrorKind::WouldBlock
    );
}

fn planning_message(decision: Value) -> Value {
    json!({"type":"message","role":"assistant","status":"completed",
        "content":[{"type":"output_text","text":decision.to_string()}]})
}

#[test]
fn desktop_planner_does_not_retry_or_execute_after_metadata_and_an_error_or_tool() {
    let metadata = json!({"type":"response.metadata","response_id":"resp_1","sequence_number":2,
        "metadata":{"openai_chatgpt_moderation_metadata":{"prompt":{"omnimod":{"protection_type":"omnimod"}}}}});
    failed_planning_stream(
        &[
            json!({"type":"response.created","response":{"id":"resp_1","status":"in_progress"}}),
            json!({"type":"response.in_progress","response":{"id":"resp_1","status":"in_progress"}}),
            metadata.clone(),
            json!({"type":"error","code":"server_is_overloaded","message":PRIVATE}),
        ],
        "生成失败",
    );
    failed_planning_stream(
        &[
            metadata.clone(),
            json!({"type":"response.output_item.done","item":{"type":"function_call",
                "name":"delegate_batch","arguments":plan(PROMPT).to_string()}}),
            json!({"type":"response.completed","response":{"id":"resp_1"}}),
        ],
        "工具调用",
    );
    failed_planning_stream(
        &[
            metadata,
            json!({"type":"response.output_item.done","item":planning_message(json!({"kind":"leaf","reason":PRIVATE,"extra":true}))}),
            json!({"type":"response.completed","response":{"id":"resp_1"}}),
        ],
        "拆分或叶子 JSON",
    );
}

#[test]
fn desktop_planner_rejects_reasoning_without_an_answer() {
    let item = json!({"type":"reasoning","status":"completed",
        "summary":[{"type":"summary_text","text":PRIVATE}]});
    failed_planning_stream(
        &[
            json!({"type":"response.output_item.done","item":item}),
            json!({"type":"response.completed","response":{"status":"completed","output":[item]}}),
        ],
        "正文",
    );
}

#[test]
fn desktop_planner_reports_a_refusal_without_echoing_it() {
    let item = json!({"type":"message","role":"assistant","status":"completed",
        "content":[{"type":"refusal","refusal":PRIVATE}]});
    failed_planning_stream(
        &[
            json!({"type":"response.refusal.delta","delta":PRIVATE}),
            json!({"type":"response.output_item.done","item":item}),
            json!({"type":"response.completed","response":{"status":"completed","output":[item]}}),
        ],
        "拒绝",
    );
}

#[test]
fn desktop_planner_rejects_truncation_after_a_valid_leaf_item() {
    let item = planning_message(json!({"kind":"leaf","reason":PRIVATE}));
    failed_planning_stream(
        &[
            json!({"type":"response.output_item.done","item":item}),
            json!({"type":"response.incomplete","response":{"status":"incomplete","output":[item],
                "incomplete_details":{"reason":"max_output_tokens"}}}),
        ],
        "截断",
    );
}

#[test]
fn desktop_planner_rejects_conflicting_leaf_and_split_results() {
    let leaf = planning_message(json!({"kind":"leaf","reason":PRIVATE}));
    let split = planning_message(plan(PROMPT));
    failed_planning_stream(
        &[
            json!({"type":"response.output_item.done","item":leaf}),
            json!({"type":"response.completed","response":{"status":"completed","output":[split]}}),
        ],
        "不一致",
    );
}
