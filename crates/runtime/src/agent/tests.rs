//! Set PONDS_CODEX_TEST_BINARY to the packaged native executable and run
//! cargo test -p thousandponds-runtime --lib agent::tests:: -- --ignored
//! Only the provider socket is replaced. The app-server, credential checks,
//! protocol translators, tool handlers, leases and SQLite records are real.
use super::run_local;
use crate::{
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
const DEADLINE: Duration = Duration::from_secs(15);

fn prepare(protocol: Protocol, allow: bool) -> (tempfile::TempDir, Store, Lease) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("agent.sqlite3")).unwrap();
    let (url, _) =
        discovery::endpoints(protocol, "https://gateway.example.invalid/custom/v1").unwrap();
    let provider = Provider {
        id: Uuid::new_v4().to_string(),
        name: "Fixture".into(),
        protocol,
        url,
        models: vec![],
        custom_models: vec![MODEL.into()],
        default_model: MODEL.into(),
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
    protocol: Protocol,
    listener: TcpListener,
    live: Live,
}

impl Gateway {
    fn next(&self) -> (TcpStream, Value) {
        let start = Instant::now();
        let socket = loop {
            match self.listener.accept() {
                Ok((s, _)) => break s,
                Err(e) if e.kind() == ErrorKind::WouldBlock && start.elapsed() < DEADLINE => {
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
        assert_eq!(first, format!("POST /custom/v1/{suffix} HTTP/1.1\r\n"));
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
        assert_eq!(body["model"], MODEL);
        assert_eq!(body["stream"], true);
        let raw = body.to_string();
        assert!(raw.contains(PROMPT));
        assert!(!raw.contains(KEY));
        assert!(!raw.contains("skill-creator"));
        (socket, body)
    }
}

fn run(
    store: &Store,
    lease: &Lease,
    script: impl FnOnce(&Gateway),
) -> Result<Option<String>, TurnError> {
    let binary = PathBuf::from(
        env::var_os("PONDS_CODEX_TEST_BINARY").expect("provide a pinned binary path"),
    );
    run_with_binary(&binary, store, lease, script)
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
        protocol: bound.service.protocol,
        listener: TcpListener::bind("127.0.0.1:0").unwrap(),
        live: Live::default(),
    };
    gateway.listener.set_nonblocking(true).unwrap();
    thread::scope(|scope| {
        let agent = scope.spawn(|| {
            let job = Job {
                store,
                lease,
                bound: &bound,
                key: &key,
                stopping: &AtomicBool::new(false),
                live: &gateway.live,
            };
            run_local(binary, &job, gateway.listener.local_addr().unwrap())
        });
        script(&gateway);
        let result = agent.join().unwrap();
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

fn sse_reply(mut socket: TcpStream, item: Value, before_end: impl FnOnce()) {
    write!(
        socket,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut event = |data: Value| write!(socket, "data: {data}\n\n").unwrap();
    event(json!({"type":"response.created","response":{"status":"in_progress","output":[]}}));
    if item["type"] == "message" {
        event(json!({"type":"response.output_text.delta","delta":RESULT}));
    }
    before_end();
    event(json!({"type":"response.output_item.done","output_index":0,"item":item}));
    event(json!({"type":"response.completed","response":{"status":"completed","output":[item]}}));
}

fn answer() -> Value {
    json!({"type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":RESULT}]})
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
fn custom_providers_drive_a_real_tool_and_follow_up() {
    for protocol in [Protocol::Openai, Protocol::OpenaiChat, Protocol::Claude] {
        let (_dir, store, lease) = prepare(protocol, true);
        let outcome = run(&store, &lease, |gateway| {
            let (socket, request) = gateway.next();
            let tools = request["tools"].to_string();
            assert!(tools.contains("create_child") && tools.contains("delegate_batch"));
            let args = json!({"name":"审核助手"});
            match protocol {
                Protocol::Openai => sse_reply(
                    socket,
                    json!({"type":"function_call","call_id":"call_1",
                    "name":"create_child","arguments":args.to_string(),"status":"completed"}),
                    || {},
                ),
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
            let history = second.get("input").unwrap_or(&second["messages"]);
            let output = history.as_array().unwrap().last().unwrap().to_string();
            assert!(output.contains("call_1") && output.contains(&child.id));
            match protocol {
                Protocol::Openai => sse_reply(socket, answer(), || {
                    let start = Instant::now();
                    while !gateway
                        .live
                        .lock()
                        .unwrap()
                        .get(&lease.task.id)
                        .is_some_and(|s| s.contains(RESULT))
                    {
                        assert!(
                            start.elapsed() < Duration::from_secs(3),
                            "no text before completion"
                        );
                        thread::sleep(Duration::from_millis(10));
                    }
                }),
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
        json_reply(
            socket,
            json!({"status":"completed","output":[{"type":"function_call",
            "name":"delegate_batch","arguments":json!({"tasks":tasks}).to_string(),"call_id":"batch"}]}),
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
        let last = request["input"].as_array().unwrap().last().unwrap();
        assert_eq!(last["call_id"], "batch");
        let output: Value = serde_json::from_str(last["output"].as_str().unwrap()).unwrap();
        assert_eq!(output["tasks"][0]["result"], "子任务完成");
        assert_eq!(output["tasks"][1]["result"], "子任务失败");
        json_reply(socket, json!({"status":"completed","output":[answer()]}));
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
        json_reply(
            socket,
            json!({"status":"completed","output":[{"type":"function_call",
            "name":"create_child","arguments":"{\"name\":\"迟到\"}","call_id":"late"}]}),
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

/// Exercise the entire desktop submit -> worker -> app-server -> three
/// assistants -> join -> final answer path with only the provider substituted.
#[test]
#[ignore = "requires the packaged Codex executable"]
fn desktop_parallel_delegation_and_queued_follow_up() {
    use crate::{
        app::{Autostart, Desktop},
        cli::CliGrants,
        credentials::Vault,
        worker::Runtime,
    };
    use std::sync::Arc;

    struct Loopback(std::net::SocketAddr, PathBuf);
    impl Runtime for Loopback {
        fn agent(&self, job: &Job<'_>) -> Result<Option<String>, TurnError> {
            run_local(&self.1, job, self.0)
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

    let gateway = Gateway {
        protocol: Protocol::Openai,
        listener: TcpListener::bind("127.0.0.1:0").unwrap(),
        live: Live::default(),
    };
    gateway.listener.set_nonblocking(true).unwrap();
    let fixture = Loopback(
        gateway.listener.local_addr().unwrap(),
        env::var_os("PONDS_CODEX_TEST_BINARY").unwrap().into(),
    );
    let dir = tempfile::tempdir().unwrap();
    let desktop = Desktop::with_runtime(
        &dir.path().join("state"),
        Fixture,
        Arc::new(Fixture),
        Arc::new(fixture),
        CliGrants::unavailable(),
    )
    .unwrap();
    let send = |req| {
        let data = desktop.dispatch(req);
        assert_eq!(data["ok"], true, "{data}");
        assert!(!data.to_string().contains(KEY));
        data
    };
    let supplier = send(
        json!({"op":"save_provider","id":null,"name":"受控测试","url":"https://gateway.example.invalid/custom/v1",
        "apiKey":KEY,"protocol":"openai","models":[],"customModels":[MODEL],"defaultModel":MODEL,"isDefault":true}),
    );
    let assistant = send(
        json!({"op":"create_assistant","parentId":null,"name":"主助手","deletable":false,
        "providerId":supplier["id"],"model":MODEL,"allowDelegation":true}),
    );
    let snapshot = || send(json!({"op":"snapshot"}))["snapshot"].take();
    let service = snapshot()["assistants"][0]["serviceId"].clone();
    let submit = |text: &str, session: &Value| {
        send(
            json!({"op":"submit","assistantId":assistant["id"],"sessionId":session,
        "serviceId":service,"prompt":text,"authorized":true}),
        )
    };
    let task = submit(PROMPT, &Value::Null);
    let call = |socket, id: &str, name: &str, args: Value| {
        json_reply(
            socket,
            json!({"status":"completed","output":[{
        "type":"function_call","call_id":id,"name":name,"arguments":args.to_string()}]}),
        )
    };
    let (socket, _) = gateway.next();
    let queued = submit("接着复核", &snapshot()["tasks"][0]["sessionId"]);
    call(socket, "new-a", "create_child", json!({"name":"调研"}));
    let (socket, _) = gateway.next();
    call(socket, "new-b", "create_child", json!({"name":"审核"}));
    let (socket, _) = gateway.next();
    let state = snapshot();
    let participants = &state["assistants"];
    assert_eq!(participants.as_array().unwrap().len(), 3);
    call(
        socket,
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
    assert_ne!(first["input"], second["input"]);
    let state = snapshot();
    assert_eq!(state["tasks"][0]["status"], "waiting");
    assert_eq!(state["tasks"][1]["status"], "queued");
    for (socket, part) in [(b, "乙方回执"), (a, "甲方回执")] {
        let mut item = answer();
        item["content"][0]["text"] = json!(part);
        json_reply(socket, json!({"status":"completed","output":[item]}));
    }
    let (socket, joined) = gateway.next();
    let input = joined["input"].as_array().unwrap().last().unwrap();
    assert_eq!(input["call_id"], "team");
    for part in ["甲方回执", "乙方回执"] {
        assert!(input["output"].as_str().unwrap().contains(part));
    }
    json_reply(socket, json!({"status":"completed","output":[answer()]}));
    let (socket, follow_up) = gateway.next();
    assert_eq!(follow_up["input"][1]["content"], RESULT);
    assert_eq!(follow_up["input"][2]["content"], "接着复核");
    json_reply(socket, json!({"status":"completed","output":[answer()]}));
    let start = Instant::now();
    loop {
        let state = snapshot();
        let tasks = state["tasks"].as_array().unwrap();
        assert_eq!(tasks.len(), 4);
        assert_eq!(tasks[0]["id"], task["id"]);
        assert_eq!(tasks[1]["id"], queued["id"]);
        if tasks.iter().all(|task| task["status"] == "succeeded") {
            break;
        }
        assert!(start.elapsed() < DEADLINE, "{tasks:?}");
        thread::sleep(Duration::from_millis(25));
    }
}
