//! Set PONDS_CODEX_TEST_BINARY to the packaged native executable and run
//! cargo test -p thousandponds-runtime --lib agent::tests:: -- --ignored
//! Only the provider socket is replaced. The app-server, credential checks,
//! protocol translators, tool handlers, leases and SQLite records are real.
mod native;
mod project;
mod project_protocols;
mod recursive;
use native::End;

use super::run_local;
use crate::{
    app::Desktop,
    credentials::ApiKey,
    discovery,
    responses::TurnError,
    worker::{Job, Live},
};
use serde_json::{Value, json};
use std::{
    env,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use thousandponds_core::{Lease, Protocol, Provider, Status, Store};
use uuid::Uuid;

const KEY: &str = "fixture-credential-for-loopback-only";
const MODEL: &str = "third-party/DeepSeek-V3.2";
const PROMPT: &str = "安排下级协作并汇总";
const RESULT: &str = "已完成分工和汇总";
// A cold Windows 11 runner may translate the pinned x64 binaries on first use.
const DEADLINE: Duration = Duration::from_secs(if cfg!(windows) { 60 } else { 15 });

fn prepare(protocol: Protocol, allow: bool) -> (tempfile::TempDir, Store, Lease) {
    prepare_model(protocol, allow, MODEL)
}

fn prepare_model(
    protocol: Protocol,
    allow: bool,
    model: &str,
) -> (tempfile::TempDir, Store, Lease) {
    let (url, _) =
        discovery::endpoints(protocol, "https://gateway.example.invalid/custom/v1").unwrap();
    prepare_stored(protocol, allow, model, url)
}

fn prepare_stored(
    protocol: Protocol,
    allow: bool,
    model: &str,
    url: String,
) -> (tempfile::TempDir, Store, Lease) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("agent.sqlite3")).unwrap();
    let provider = Provider {
        id: Uuid::new_v4().to_string(),
        name: "Fixture".into(),
        protocol,
        url,
        models: vec![],
        custom_models: vec![model.into()],
        default_model: model.into(),
        is_default: true,
    };
    store
        .save_provider(&provider, &Uuid::new_v4().to_string(), None, true)
        .unwrap();
    let root = store
        .create_with_provider(None, "源泉", false, None, None, allow)
        .unwrap();
    store.submit(&root.id, None, PROMPT).unwrap();
    let lease = store.claim(4, 2).unwrap().unwrap();
    (dir, store, lease)
}

struct Gateway {
    model: String,
    protocol: Protocol,
    listener: TcpListener,
    live: Live,
}

impl Gateway {
    fn next(&self) -> (TcpStream, Value) {
        self.next_at("/custom/v1")
    }

    fn next_at(&self, base: &str) -> (TcpStream, Value) {
        let (socket, body) = self.receive(base);
        assert!(body.to_string().contains(PROMPT));
        if self.protocol == Protocol::Openai {
            native::assert_request(&body);
        }
        (socket, body)
    }

    fn receive(&self, base: &str) -> (TcpStream, Value) {
        self.receive_checked(base, || {})
    }

    fn receive_checked(&self, base: &str, check: impl Fn()) -> (TcpStream, Value) {
        let start = Instant::now();
        let mut next_check = start;
        let socket = loop {
            match self.listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == ErrorKind::WouldBlock && start.elapsed() < DEADLINE => {
                    if Instant::now() >= next_check {
                        check();
                        next_check = Instant::now() + Duration::from_millis(100);
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                _ => panic!("missing provider request for {:?}", self.protocol),
            }
        };
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(DEADLINE)).unwrap();
        let mut reader = BufReader::new(&socket);
        let suffix = match self.protocol {
            Protocol::Openai => "responses",
            Protocol::OpenaiChat => "chat/completions",
            Protocol::Claude => "messages",
        };
        let mut first = String::new();
        reader.read_line(&mut first).unwrap();
        assert_eq!(first, format!("POST {base}/{suffix} HTTP/1.1\r\n"));
        let mut length = 0;
        let mut credentials = Vec::new();
        for line in reader.by_ref().lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            match name.to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().unwrap(),
                "authorization" | "x-api-key" => {
                    credentials.push((name.to_ascii_lowercase(), value.trim().to_owned()))
                }
                _ => {}
            }
        }
        let expected = match self.protocol {
            Protocol::Claude => ("x-api-key".into(), KEY.to_owned()),
            _ => ("authorization".into(), format!("Bearer {KEY}")),
        };
        assert!(credentials == [expected]);
        assert!((1..=2_097_152).contains(&length));
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["model"], self.model);
        assert_eq!(body["stream"], true);
        let raw = body.to_string();
        assert!(!raw.contains(KEY));
        assert!(!raw.contains("skill-creator"));
        assert!(!raw.contains("thousandponds-tui-"));
        assert!(!raw.contains("<environment_context>"));
        (socket, body)
    }
}

fn run(
    store: &Store,
    lease: &Lease,
    script: impl FnOnce(&Gateway),
) -> Result<Option<String>, TurnError> {
    run_with_binary(&pinned_binary(), store, lease, script)
}

// Inspect the real response independently of the request builder. A UI mode
// or an audit row alone cannot establish an effective app-server permission.
pub(super) fn assert_thread(job: &Job<'_>, thread: &Value) {
    use thousandponds_core::CodexMode;

    assert_eq!(thread["thread"]["cliVersion"], "0.178.0");
    let work = PathBuf::from(thread["cwd"].as_str().unwrap());
    assert!(work.ends_with("work") && work.is_absolute());
    assert!(work.parent().unwrap().join("config").is_dir());
    let writable = if job.lease.task.project {
        let roots = job.projects.paths(job.store, job.lease).unwrap();
        assert!(!roots.is_empty() && !roots.contains(&work));
        assert_eq!(thread["runtimeWorkspaceRoots"], json!(roots));
        roots
    } else {
        assert_eq!(thread["runtimeWorkspaceRoots"], json!([work]));
        vec![]
    };
    let mode = job.lease.task.codex_mode;
    let reviewer = match mode {
        CodexMode::AutoReview => "auto_review",
        CodexMode::Manual | CodexMode::FullAccess => "user",
        CodexMode::Legacy => panic!("legacy task was upgraded"),
    };
    assert_eq!(thread["approvalsReviewer"], reviewer);
    if mode == CodexMode::FullAccess {
        assert!(job.lease.task.project);
        assert_eq!(thread["approvalPolicy"], "never");
        assert_eq!(thread["sandbox"], json!({"type":"dangerFullAccess"}));
    } else {
        assert_eq!(thread["approvalPolicy"], "on-request");
        assert_eq!(
            thread["sandbox"],
            json!({"type":"workspaceWrite", "writableRoots":writable,
                   "networkAccess":false, "excludeTmpdirEnvVar":true, "excludeSlashTmp":true})
        );
    }
}

fn pinned_binary() -> PathBuf {
    PathBuf::from(env::var_os("PONDS_CODEX_TEST_BINARY").expect("provide a pinned binary path"))
}

fn run_with_binary(
    binary: &Path,
    store: &Store,
    lease: &Lease,
    script: impl FnOnce(&Gateway),
) -> Result<Option<String>, TurnError> {
    let key = ApiKey::new(KEY.into()).unwrap();
    let bound = store.context(lease).unwrap().service;
    let gateway = Gateway {
        model: bound.service.model.clone(),
        protocol: bound.service.protocol,
        listener: TcpListener::bind("127.0.0.1:0").unwrap(),
        live: Live::default(),
    };
    gateway.listener.set_nonblocking(true).unwrap();
    thread::scope(|scope| {
        let agent = scope.spawn(|| {
            let log = crate::processes::Processes::default();
            let attempt = log.start(&lease.task.id, store.codex_source().unwrap());
            let job = Job {
                attempt: &attempt,
                store,
                lease,
                bound: &bound,
                key: &key,
                stopping: &AtomicBool::new(false),
                live: &gateway.live,
                projects: &crate::project::Projects::default(),
                runtime: None,
                server: Default::default(),
                binary: std::sync::OnceLock::new(),
            };
            run_local(binary, &job, gateway.listener.local_addr().unwrap())
        });
        script(&gateway);
        // Reject an unexpected retry immediately instead of leaving a paid
        // replay connected until the provider timeout.
        while !agent.is_finished() {
            assert_eq!(
                gateway.listener.accept().unwrap_err().kind(),
                ErrorKind::WouldBlock
            );
            thread::sleep(Duration::from_millis(10));
        }
        let result = agent.join().unwrap();
        assert!(
            gateway
                .live
                .lock()
                .unwrap()
                .values()
                .all(|s| !s.contains(KEY))
        );
        assert!(
            !serde_json::to_string(&store.snapshot().unwrap())
                .unwrap()
                .contains(KEY)
        );
        assert_eq!(
            gateway.listener.accept().unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        result
    })
}

fn json_reply(mut socket: TcpStream, reply: Value) {
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{reply}"
    )
    .unwrap();
}

#[test]
fn missing_or_unpinned_binary_never_falls_back_to_a_provider() {
    let (dir, store, lease) = prepare(Protocol::Openai, true);
    let binary = dir.path().join(format!("codex{}", env::consts::EXE_SUFFIX));
    let check = || {
        assert_eq!(
            run_with_binary(&binary, &store, &lease, |_| {}),
            Err(super::missing())
        );
        assert!(store.active(&lease).unwrap());
        assert!(
            !store
                .snapshot()
                .unwrap()
                .events
                .iter()
                .any(|e| e.kind == "model")
        );
    };
    check();
    std::fs::write(&binary, b"wrong build").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    check();
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn stored_base_and_full_endpoint_make_the_same_single_responses_request() {
    for path in ["/v1", "/v1/responses", "/v1/responses/"] {
        let url = format!("https://gateway.example.invalid{path}");
        let (_dir, store, lease) = prepare_stored(Protocol::Openai, false, MODEL, url.clone());
        let result = run(&store, &lease, |gateway| {
            let (socket, _) = gateway.next_at("/v1");
            native::text(socket, RESULT);
        });
        assert_eq!(result, Ok(Some(RESULT.into())));
        assert_eq!(store.context(&lease).unwrap().service.service.url, url);
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn custom_providers_drive_a_real_tool_and_follow_up() {
    for protocol in [Protocol::Openai, Protocol::OpenaiChat, Protocol::Claude] {
        let (_dir, store, lease) = prepare(protocol, true);
        let outcome = run(&store, &lease, |gateway| {
            let (socket, request) = gateway.next();
            let tools = request["tools"].to_string();
            assert!(tools.contains("create_child") && tools.contains("delegate_batch"));
            let args = json!({"name":"审核助手"});
            match protocol {
                Protocol::Openai => native::call(socket, MODEL, "call_1", "create_child", args),
                Protocol::OpenaiChat => json_reply(
                    socket,
                    json!({"choices":[{
                    "finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{
                    "id":"call_1","type":"function","function":{"name":"create_child","arguments":args.to_string()}}]}}]}),
                ),
                Protocol::Claude => json_reply(
                    socket,
                    json!({"type":"message","role":"assistant",
                    "stop_reason":"tool_use","content":[{"type":"tool_use","id":"call_1",
                    "name":"create_child","input":args}]}),
                ),
            }
            let (socket, second) = gateway.next();
            let snapshot = store.snapshot().unwrap();
            assert_eq!(snapshot.assistants.len(), 2);
            let child = snapshot
                .assistants
                .iter()
                .find(|a| a.name == "审核助手")
                .unwrap();
            assert_eq!(child.creator_id.as_ref(), Some(&lease.task.assistant_id));
            if protocol == Protocol::Openai {
                assert!(native::output(&second, "call_1").contains(&child.id));
            } else {
                let output = second["messages"]
                    .as_array()
                    .unwrap()
                    .last()
                    .unwrap()
                    .to_string();
                assert!(output.contains("call_1") && output.contains(&child.id));
            }
            match protocol {
                Protocol::Openai => native::split_text(
                    socket,
                    MODEL,
                    "已完成分工",
                    "和汇总",
                    || {
                        let start = Instant::now();
                        while !gateway
                            .live
                            .lock()
                            .unwrap()
                            .get(&lease.task.id)
                            .is_some_and(|s| s.contains("已完成分工"))
                        {
                            assert!(
                                start.elapsed() < Duration::from_secs(5),
                                "no live text before the second delta"
                            );
                            thread::sleep(Duration::from_millis(10));
                        }
                    },
                    End::Normal,
                ),
                Protocol::OpenaiChat => json_reply(
                    socket,
                    json!({"choices":[{"finish_reason":"stop",
                    "message":{"role":"assistant","content":RESULT}}]}),
                ),
                Protocol::Claude => json_reply(
                    socket,
                    json!({"type":"message","role":"assistant",
                    "stop_reason":"end_turn","content":[{"type":"text","text":RESULT}]}),
                ),
            }
        });
        assert_eq!(outcome, Ok(Some(RESULT.to_owned())));
        assert_eq!(store.context(&lease).unwrap().round, 1);
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn astra_gets_scoped_memory_and_dynamic_tools_but_cannot_delegate_to_another_root() {
    const ASTRA: &str = "gpt-6.3-astra";
    const NOTE: &str = "安排下级协作并汇总时核对紫藤工作表";
    const PRIVATE: &str = "安排下级协作并汇总时核对其他水系的记录";
    let (_dir, store, lease) = prepare_model(Protocol::Openai, true, ASTRA);
    let other = store
        .create_with_provider(None, "另一个源泉", false, None, None, true)
        .unwrap();
    store.add_memory(&lease.task.assistant_id, NOTE).unwrap();
    store.add_memory(&other.id, PRIVATE).unwrap();
    let result =
        run(&store, &lease, |gateway| {
            let (socket, request) = gateway.next();
            let items = request["input"].as_array().unwrap();
            assert!(native::has_tool(&request, "delegate"));
            assert!(items.iter().any(|item| {
                item["role"] == "user" && item["content"].to_string().contains(NOTE)
            }));
            assert!(!request.to_string().contains(PRIVATE));
            native::call(
                socket,
                ASTRA,
                "outside",
                "delegate",
                json!({"assistant_id":other.id,"prompt":"不得执行"}),
            );
            let (socket, next) = gateway.next();
            let output: Value = serde_json::from_str(native::output(&next, "outside")).unwrap();
            assert!(output["error"].is_string());
            assert!(!next.to_string().contains(PRIVATE));
            native::split_text(socket, ASTRA, "无权分派", "", || {}, End::Normal);
        });
    assert_eq!(result, Ok(Some("无权分派".into())));
    assert_eq!(store.snapshot().unwrap().tasks.len(), 1);
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn withdrawing_a_memory_stops_the_native_thread_before_another_request() {
    let (_dir, store, lease) = prepare(Protocol::Openai, true);
    let note = store
        .add_memory(&lease.task.assistant_id, "安排下级协作并汇总时核对工作表")
        .unwrap();
    let result = run(&store, &lease, |gateway| {
        let (socket, request) = gateway.next();
        assert!(request["input"].to_string().contains(&note.body));
        store.delete_memory(&note.id).unwrap();
        native::call(socket, MODEL, "inspect", "list_children", json!({}));
    });
    assert!(matches!(result, Err(TurnError::Interrupted(_))));
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn completed_output_can_be_missing_empty_or_rewritten_after_item_done() {
    for end in [
        End::IdOnly,
        End::MissingOutput,
        End::EmptyOutput,
        End::DifferentOutput,
    ] {
        let (_dir, store, lease) = prepare(Protocol::Openai, false);
        let result = run(&store, &lease, |gateway| {
            let (socket, _) = gateway.next();
            native::split_text(socket, MODEL, RESULT, "", || {}, end);
        });
        assert_eq!(result, Ok(Some(RESULT.into())));
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn disconnect_after_item_done_is_interrupted_without_retry() {
    let (_dir, store, lease) = prepare(Protocol::Openai, false);
    let result = run(&store, &lease, |gateway| {
        let (socket, _) = gateway.next();
        native::split_text(socket, MODEL, RESULT, "", || {}, End::Disconnected);
    });
    assert!(matches!(result, Err(TurnError::Interrupted(_))));
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn split_credential_echo_is_rejected_even_in_a_successful_response() {
    let (_dir, store, lease) = prepare(Protocol::Openai, false);
    let result = run(&store, &lease, |gateway| {
        let (socket, _) = gateway.next();
        let (first, last) = KEY.split_at(KEY.len() / 2);
        native::split_text(socket, MODEL, first, last, || {}, End::Normal);
    });
    assert!(matches!(result, Err(TurnError::Failed(e)) if !e.contains(KEY)));
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn credential_in_dynamic_tool_arguments_is_rejected_before_any_effect() {
    let (_dir, store, lease) = prepare(Protocol::Openai, true);
    let result = run(&store, &lease, |gateway| {
        let (socket, _) = gateway.next();
        native::call(socket, MODEL, "echo", "create_child", json!({"name":KEY}));
    });
    assert!(matches!(result, Err(TurnError::Failed(e)) if !e.contains(KEY)));
    assert_eq!(store.snapshot().unwrap().assistants.len(), 1);
    assert_eq!(store.context(&lease).unwrap().round, 0);
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn suspended_batch_resumes_once_with_both_results_in_order() {
    let (_dir, store, parent) = prepare(Protocol::Openai, true);
    let tasks: Vec<_> = ["甲", "乙"]
        .iter()
        .map(|name| {
            let child = store
                .create_with_provider(
                    Some(&parent.task.assistant_id),
                    name,
                    false,
                    None,
                    None,
                    true,
                )
                .unwrap();
            json!({"assistant_id":child.id,"prompt":name})
        })
        .collect();
    let result = run(&store, &parent, |gateway| {
        let (socket, _) = gateway.next();
        native::call(
            socket,
            MODEL,
            "batch",
            "delegate_batch",
            json!({"tasks":tasks}),
        );
    });
    assert_eq!(result, Ok(None));
    let first = store.claim(4, 2).unwrap().unwrap();
    let second = store.claim(4, 2).unwrap().unwrap();
    store.finish(&second, false, "子任务失败").unwrap();
    assert!(store.claim(4, 2).unwrap().is_none());
    store.finish(&first, true, "子任务完成").unwrap();
    let resumed = store.claim(4, 2).unwrap().unwrap();
    assert_eq!(resumed.task.id, parent.task.id);
    let result = run(&store, &resumed, |gateway| {
        let (socket, request) = gateway.next();
        let output: Value = serde_json::from_str(native::output(&request, "batch")).unwrap();
        assert_eq!(output["tasks"][0]["result"], "子任务完成");
        assert_eq!(output["tasks"][1]["result"], "子任务失败");
        native::text(socket, RESULT);
    });
    assert_eq!(result, Ok(Some(RESULT.to_owned())));
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn cancellation_blocks_a_late_tool() {
    let (_dir, store, lease) = prepare(Protocol::Openai, true);
    let result = run(&store, &lease, |gateway| {
        let (socket, _) = gateway.next();
        store.cancel(&lease.task.id).unwrap();
        native::call(
            socket,
            MODEL,
            "late",
            "create_child",
            json!({"name":"迟到"}),
        );
    });
    assert!(result.is_err());
    let snapshot = store.snapshot().unwrap();
    assert_eq!(snapshot.assistants.len(), 1);
    assert_eq!(snapshot.tasks[0].status, Status::Cancelled);
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn rejected_credentials_are_not_echoed_or_retried() {
    let (_dir, store, lease) = prepare(Protocol::Openai, false);
    let result = run(&store, &lease, |gateway| {
        let (mut socket, request) = gateway.next();
        assert!(!request["tools"].to_string().contains("create_child"));
        write!(
            socket,
            "HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\n{KEY}"
        )
        .unwrap();
    });
    assert!(matches!(result,Err(TurnError::Failed(e)) if !e.contains(KEY)));
}

fn send(desktop: &Desktop, req: Value) -> Value {
    let data = desktop.dispatch(req);
    assert_eq!(data["ok"], true, "{data}");
    assert!(!data.to_string().contains(KEY));
    data
}

fn confirm_project(desktop: &Desktop, selected: &Value) {
    if selected["pendingTrust"] != json!([]) {
        send(
            desktop,
            json!({"op":"confirm_project_trust","projectId": selected["id"]}),
        );
    }
}

fn loopback_desktop(dir: &Path, gateway: &Gateway) -> Desktop {
    use crate::{app::Autostart, cli::CliGrants, credentials::Vault, worker::Runtime};
    use std::sync::Arc;
    use thousandponds_core::Phase;

    struct Loopback(std::net::SocketAddr);
    impl Runtime for Loopback {
        fn coordinate(
            &self,
            service: &thousandponds_core::Service,
            key: &ApiKey,
            instructions: &str,
            input: &str,
        ) -> Result<String, TurnError> {
            crate::responses::coordinate_local(service, key, instructions, input, self.0)
        }

        fn task_guidance(
            &self,
            service: &thousandponds_core::Service,
            key: &ApiKey,
            input: &str,
        ) -> Result<String, TurnError> {
            crate::responses::task_guidance_local(service, key, input, self.0)
        }

        fn agent(&self, job: &Job<'_>) -> Result<Option<String>, TurnError> {
            assert!(matches!(
                job.lease.task.phase,
                Phase::Standard | Phase::Leaf
            ));
            run_local(&pinned_binary(), job, self.0)
        }
        fn cli(&self, _: &Store, _: &Lease) -> Result<String, TurnError> {
            unreachable!()
        }
    }
    struct Fixture;
    impl Autostart for Fixture {
        fn enabled(&self) -> Option<bool> {
            None
        }
        fn set_enabled(&self, _: bool) -> Result<(), String> {
            unreachable!()
        }
    }
    impl Vault for Fixture {
        fn supported(&self) -> bool {
            true
        }
        fn save(&self, _: &str, _: &str, key: ApiKey) -> Result<String, String> {
            assert!(key.expose() == KEY);
            Ok(Uuid::new_v4().to_string())
        }
        fn read(&self, _: &str, _: &str, _: &str) -> Result<ApiKey, String> {
            ApiKey::new(KEY.into())
        }
        fn delete(&self, _: &str) -> Result<(), String> {
            unreachable!()
        }
    }

    let fixture = Loopback(gateway.listener.local_addr().unwrap());
    Desktop::with_runtime(
        &dir.join("state"),
        Fixture,
        Arc::new(Fixture),
        Arc::new(fixture),
        CliGrants::unavailable(),
    )
    .unwrap()
}

fn desktop_fixture() -> (tempfile::TempDir, Desktop, Gateway, Value, Value) {
    desktop_fixture_for(Protocol::Openai)
}

fn desktop_fixture_for(kind: Protocol) -> (tempfile::TempDir, Desktop, Gateway, Value, Value) {
    desktop_fixture_model(kind, MODEL)
}

fn desktop_fixture_model(
    kind: Protocol,
    model: &str,
) -> (tempfile::TempDir, Desktop, Gateway, Value, Value) {
    let gateway = Gateway {
        model: model.into(),
        protocol: kind,
        listener: TcpListener::bind("127.0.0.1:0").unwrap(),
        live: Live::default(),
    };
    gateway.listener.set_nonblocking(true).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let desktop = loopback_desktop(dir.path(), &gateway);
    let send = |req| send(&desktop, req);
    let supplier = send(
        json!({"op":"save_provider","id":null,"name":"受控测试","url":"https://gateway.example.invalid/custom/v1",
        "apiKey":KEY,"protocol":kind,"models":[],"customModels":[model],"defaultModel":model,"isDefault":true}),
    );
    let assistant = send(
        json!({"op":"create_assistant","parentId":null,"name":"主助手","deletable":false,
        "providerId":supplier["id"],"model":model,"allowDelegation":true}),
    );
    let snapshot = || send(json!({"op":"snapshot"}))["snapshot"].take();
    let service = snapshot()["assistants"][0]["serviceId"].clone();
    (dir, desktop, gateway, assistant, service)
}

/// Exercise the entire desktop submit -> worker -> app-server -> three
/// assistants -> join -> final answer path with only the provider substituted.
#[test]
#[ignore = "requires the packaged Codex executable"]
fn desktop_parallel_delegation_and_queued_follow_up() {
    let (_dir, desktop, gateway, assistant, service) = desktop_fixture();
    let send = |req| send(&desktop, req);
    let snapshot = || send(json!({"op":"snapshot"}))["snapshot"].take();
    let submit = |text: &str, session: &Value| {
        send(
            json!({"op":"submit","assistantId":assistant["id"],"sessionId":session,
        "serviceId":service,"prompt":text,"authorized":true}),
        )
    };
    let task = submit(PROMPT, &Value::Null);
    let (socket, _) = gateway.next();
    let running = &snapshot()["codexProcesses"][0];
    assert_eq!(running["source"], "bundled");
    assert_eq!(running["taskId"], task["id"]);
    assert_eq!(running["status"], "running");
    assert!(running["pid"].is_number() && running["startedAt"].is_number());
    assert!(running["endedAt"].is_null());
    let queued = submit("接着复核", &snapshot()["tasks"][0]["sessionId"]);
    native::call(
        socket,
        MODEL,
        "new-a",
        "create_child",
        json!({"name":"调研"}),
    );
    let (socket, _) = gateway.next();
    native::call(
        socket,
        MODEL,
        "new-b",
        "create_child",
        json!({"name":"审核"}),
    );
    let (socket, _) = gateway.next();
    let state = snapshot();
    let participants = &state["assistants"];
    assert_eq!(participants.as_array().unwrap().len(), 3);
    native::call(
        socket,
        MODEL,
        "team",
        "delegate_batch",
        json!({"tasks":[
            {"assistant_id":participants[1]["id"],"prompt":format!("{PROMPT} 甲")},
            {"assistant_id":participants[2]["id"],"prompt":format!("{PROMPT} 乙")}
        ]}),
    );

    // Neither child gets an answer until BOTH have actually reached the wire.
    let (a, first) = gateway.next();
    let (b, second) = gateway.next();
    let prompts = [format!("{PROMPT} 甲"), format!("{PROMPT} 乙")];
    for prompt in &prompts {
        assert_ne!(
            native::has_message(&first, "user", prompt),
            native::has_message(&second, "user", prompt)
        );
    }
    let state = snapshot();
    assert_eq!(state["tasks"][0]["status"], "waiting");
    assert_eq!(state["tasks"][1]["status"], "queued");
    for (socket, request) in [(b, &second), (a, &first)] {
        let part = if native::has_message(request, "user", &prompts[0]) {
            "甲方回执"
        } else {
            "乙方回执"
        };
        native::text(socket, part);
    }
    let (socket, joined) = gateway.next();
    let output: Value = serde_json::from_str(native::output(&joined, "team")).unwrap();
    assert_eq!(output["tasks"][0]["result"], "甲方回执");
    assert_eq!(output["tasks"][1]["result"], "乙方回执");
    native::text(socket, RESULT);
    let (socket, follow_up) = gateway.next();
    assert!(native::has_message(&follow_up, "assistant", RESULT));
    assert!(native::has_message(&follow_up, "user", "接着复核"));
    native::text(socket, RESULT);
    let start = Instant::now();
    loop {
        let state = snapshot();
        let tasks = state["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 4);
        assert_eq!(tasks[0]["id"], task["id"]);
        assert_eq!(tasks[1]["id"], queued["id"]);
        if tasks.iter().all(|task| task["status"] == "succeeded") {
            let rows = state["codexProcesses"].as_array().unwrap();
            assert_eq!(rows.len(), 5);
            assert_eq!(rows.iter().filter(|p| p["taskId"] == task["id"]).count(), 2);
            assert!(rows.iter().any(|p| p["status"] == "waiting"));
            assert!(
                rows.iter()
                    .all(|p| p["endedAt"].is_number() && p["pid"].is_number())
            );
            assert_eq!(
                rows.iter()
                    .filter(|p| p["status"] == "succeeded" && p["exitCode"] == 0)
                    .count(),
                4
            );
            let public = state["codexProcesses"].to_string();
            for private in [MODEL, PROMPT, RESULT, KEY, "gateway.example.invalid"] {
                assert!(!public.contains(private));
            }
            break;
        }
        assert!(start.elapsed() < DEADLINE, "{tasks:?}");
        thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(unix)]
fn with_local_codex(name: &str, verify: impl FnOnce()) {
    // Give only the child test a simulated local installation. The native
    // resolver, binary verification and actual app-server protocol all run.
    let binary = PathBuf::from(env::var_os("PONDS_CODEX_TEST_BINARY").unwrap());
    if env::var_os("PONDS_TEST_DISCOVER_LOCAL").is_none() {
        let status = std::process::Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", name])
            .env("PONDS_TEST_DISCOVER_LOCAL", "1")
            .env("PATH", binary.parent().unwrap())
            .status()
            .unwrap();
        assert!(status.success());
    } else {
        verify();
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires the packaged Codex executable"]
fn explicit_local_codex_uses_native_discovery_when_bundle_is_missing() {
    with_local_codex(
        "agent::tests::explicit_local_codex_uses_native_discovery_when_bundle_is_missing",
        || {
            let (dir, store, lease) = prepare(Protocol::Openai, false);
            store
                .set_codex_source(thousandponds_core::CodexSource::Local)
                .unwrap();
            let result =
                run_with_binary(&dir.path().join("no-bundle"), &store, &lease, |gateway| {
                    let (socket, _) = gateway.next();
                    native::text(socket, RESULT);
                });
            assert_eq!(result, Ok(Some(RESULT.into())));
        },
    );
}
