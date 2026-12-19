use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener},
    thread::{self, JoinHandle},
};

const KEY: &str = "fake-secret-only";
const URL: &str = "https://api.example.invalid/custom/responses";

fn service() -> Service {
    Service {
        protocol: Protocol::Openai,
        provider_id: None,
        id: Uuid::new_v4().to_string(),
        root_id: Uuid::new_v4().to_string(),
        url: URL.into(),
        model: "fixture".into(),
        configured: true,
        allow_delegation: true,
        created_at: 0,
    }
}

fn key() -> ApiKey {
    ApiKey::new(KEY.into()).unwrap()
}

fn input() -> Vec<Value> {
    vec![json!({"role":"user","content":"整理笔记"})]
}

// The worker's isolated in-process fixture only emits one synthetic text or
// tool item. This format is deliberately unavailable to a production agent.
pub(super) fn worker_item(bytes: &[u8]) -> Result<Item, TurnError> {
    let reply: Value = decode(bytes)?;
    let [item] = reply["output"].as_array().ok_or_else(protocol)?.as_slice() else {
        return Err(protocol());
    };
    if reply["status"] != "completed" || !reply["error"].is_null() {
        return Err(protocol());
    }
    let string = |v: &Value| v.as_str().map(str::to_owned).ok_or_else(protocol);
    match item["type"].as_str() {
        Some("message")
            if item["role"] == "assistant" && item["content"][0]["type"] == "output_text" =>
        {
            Ok(Item::Message(string(&item["content"][0]["text"])?))
        }
        Some("function_call") => Ok(Item::FunctionCall {
            call_id: string(&item["call_id"])?,
            name: string(&item["name"])?,
            arguments: string(&item["arguments"])?,
        }),
        _ => Err(protocol()),
    }
}

fn chat_service() -> Service {
    Service {
        protocol: Protocol::OpenaiChat,
        url: "https://api.example.invalid/v1/chat/completions".into(),
        ..service()
    }
}

// Exercise the real transport, including auth headers, request path and limits.
// The mock never logs request details, even when a check fails.
fn gateway(status: &str, body: &str) -> (SocketAddr, JoinHandle<Value>) {
    provider_gateway(Protocol::OpenaiChat, status, body)
}

fn provider_gateway(kind: Protocol, status: &str, body: &str) -> (SocketAddr, JoinHandle<Value>) {
    gateway_reply(kind, status, "application/json", body)
}

fn gateway_reply(
    kind: Protocol,
    status: &str,
    mime: &str,
    body: &str,
) -> (SocketAddr, JoinHandle<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut request_line = String::new();
        reader.read_line(&mut request_line).unwrap();
        let path = match kind {
            Protocol::Openai => "/v1/responses",
            Protocol::Claude => "/v1/messages",
            Protocol::OpenaiChat => "/v1/chat/completions",
        };
        assert_eq!(request_line, format!("POST {path} HTTP/1.1\r\n"));
        let mut size = None;
        let mut auth = false;
        let mut anthropic_version = false;
        let mut request_id = None;
        let mut accepts_stream = false;
        for line in reader.by_ref().lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("authorization") {
                assert_ne!(kind, Protocol::Claude);
                assert!(!auth && value.trim() == format!("Bearer {KEY}"));
                auth = true;
            }
            if name.eq_ignore_ascii_case("x-api-key") {
                assert_eq!(kind, Protocol::Claude);
                assert!(!auth && value.trim() == KEY);
                auth = true;
            }
            if name.eq_ignore_ascii_case("anthropic-version") {
                assert_eq!(value.trim(), "2023-06-01");
                anthropic_version = true;
            }
            if name.eq_ignore_ascii_case("content-length") {
                size = Some(value.trim().parse::<usize>().unwrap());
            }
            if name.eq_ignore_ascii_case("x-client-request-id") {
                assert!(request_id.is_none());
                request_id = Some(Uuid::parse_str(value.trim()).unwrap());
            }
            if name.eq_ignore_ascii_case("accept") {
                accepts_stream = value.trim() == "text/event-stream";
            }
        }
        assert!(auth);
        assert_eq!(anthropic_version, kind == Protocol::Claude);
        let mut data = vec![0; size.unwrap()];
        reader.read_exact(&mut data).unwrap();
        assert!(!std::str::from_utf8(&data).unwrap().contains(KEY));
        let _ = stream.write_all(reply.as_bytes());
        let request: Value = serde_json::from_slice(&data).unwrap();
        if kind == Protocol::Openai && request["stream"] == true {
            assert!(accepts_stream);
            assert_eq!(request_id.unwrap().get_version_num(), 4);
        } else {
            assert!(request_id.is_none());
        }
        request
    });
    (addr, server)
}

#[test]
fn native_tools_preserve_one_durable_call_and_reject_replayed_ids() {
    let args = json!({"name":"笔记"});
    let verify = |history: &[Value]| {
        native_call(
            "create_child",
            "call_7",
            &args,
            &service(),
            &key(),
            history,
            false,
        )
    };
    let Turn::Call {
        output,
        call_id,
        action,
    } = verify(&input()).unwrap()
    else {
        panic!()
    };
    assert!(matches!(action, Action::CreateChild{name} if name=="笔记"));
    assert_eq!(call_id, "call_7");
    assert_eq!(
        output,
        vec![json!({"type":"function_call", "call_id":"call_7",
        "name":"create_child","arguments":args.to_string()})]
    );
    assert!(verify(&output).is_err());
    assert!(
        verify(&[json!({"type":"function_call_output","call_id":"call_7","output":"ok"})]).is_err()
    );
}

#[test]
fn native_calls_reject_unknown_tools_invalid_arguments_and_key_echoes() {
    let invoke = |name: &str, id: &str, args: Value, service: &Service| {
        native_call(name, id, &args, service, &key(), &input(), false)
    };
    let mut s = service();
    for id in ["", "id with spaces", "bad\nid", &"a".repeat(257), KEY] {
        assert!(invoke("list_children", id, json!({}), &s).is_err());
    }
    for (name, args) in [
        ("shell", json!({})),
        ("list_children", json!({"root":true})),
        ("create_child", json!(["助手"])),
        ("create_child", json!({"name":KEY})),
        ("suggest_memory", json!({"body":format!("秘密 {KEY}")})),
        (
            "delegate",
            json!({"assistant_id":"unknown","prompt":"test"}),
        ),
        (
            "delegate_batch",
            json!({"tasks":[{"assistant_id":Uuid::new_v4().to_string(),"prompt":KEY}]}),
        ),
        ("search_memory", json!({"query":"茶".repeat(129)})),
    ] {
        assert!(
            matches!(invoke(name,"call",args,&s),Err(TurnError::Failed(msg)) if !msg.contains(KEY))
        );
    }
    s.allow_delegation = false;
    assert!(invoke("list_children", "id", json!({}), &s).is_err());
    assert!(matches!(
        invoke("search_memory", "id", json!({"query":"茶"}), &s),
        Ok(Turn::Call {
            action: Action::SearchMemory { .. },
            ..
        })
    ));
    s.configured = false;
    assert!(invoke("search_memory", "id", json!({"query":"茶"}), &s).is_err());
    assert!(invoke("list_children", "id", json!({}), &chat_service()).is_err());
}

#[test]
fn responses_cannot_use_the_translation_gateway() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let svc = Service {
        url: format!("https://{addr}/v1/responses"),
        ..service()
    };
    assert!(agent_turn_local(&svc, &key(), &input(), false, &mut |_| panic!(), addr).is_err());
    assert!(agent_turn(&svc, &key(), &input(), false, &mut |_| panic!()).is_err());
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}

#[test]
fn capabilities_and_tool_arguments_are_checked_locally() {
    let key = key();
    let id = Uuid::new_v4().to_string();
    let limited = Service {
        allow_delegation: false,
        ..service()
    };
    for (name, args) in [
        ("create_child", json!({"name":"整理"})),
        ("list_children", json!({})),
        ("delete_child", json!({"assistant_id":id})),
        ("delegate", json!({"assistant_id":id,"prompt":"归类"})),
        (
            "delegate_batch",
            json!({"tasks":[{"assistant_id":id,"prompt":"归类"}]}),
        ),
        ("task_status", json!({"task_id":id})),
        ("suggest_memory", json!({"body":"保留此偏好"})),
        ("search_memory", json!({"query":"茶"})),
    ] {
        assert!(parse_action(name, &args.to_string(), true, &key).is_ok());
        assert!(matches!(
            native_call(name, "call", &args, &service(), &key, &input(), false),
            Ok(Turn::Call { .. })
        ));
        assert_eq!(
            native_call(name, "call", &args, &limited, &key, &input(), false).is_ok(),
            name.ends_with("_memory")
        );
        assert_eq!(
            parse_action(name, &args.to_string(), false, &key).is_ok(),
            name.ends_with("_memory")
        );
    }
    for (name, args) in [
        ("shell", "{}"),
        ("list_children", "[]"),
        ("list_children", r#"{"caller_id":null}"#),
        ("create_child", r#"{"name":"A","name":"B"}"#),
        ("create_child", r#"{"name":"A","deletable":false}"#),
        ("create_child", r#"{"name":"A\nB"}"#),
        ("create_child", r#"{"name":1}"#),
        ("delegate", r#"{"assistant_id":"x","prompt":"p"}"#),
        ("search_memory", r#"{"query":" "}"#),
        ("suggest_memory", r#"{"body":"fake-\u0073ecret-only"}"#),
        ("suggest_memory", r#"{"body":"A","role":"user"}"#),
    ] {
        assert!(parse_action(name, args, true, &key).is_err());
    }
    let too_long = json!({"query":"茶".repeat(129)}).to_string();
    assert!(parse_action("search_memory", &too_long, true, &key).is_err());
}

#[test]
fn errors_do_not_echo_secrets_or_follow_redirects() {
    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let redirect = format!(
        "307 Temporary Redirect\r\nLocation: http://{}/leak",
        trap.local_addr().unwrap()
    );
    for (status, reason) in [
        ("401 Unauthorized", "授权"),
        ("429 Too Many Requests", "受限"),
        ("502 Bad Gateway", "失败"),
        (&redirect, "重定向"),
    ] {
        let (addr, server) = gateway(status, KEY);
        assert!(matches!(turn_local(&chat_service(),&key(),&input(),addr),
            Err(TurnError::Failed(e)) if e.contains(reason) && !e.contains(KEY)));
        server.join().unwrap();
    }
    assert!(matches!(trap.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}

#[test]
fn limits_and_uncertain_transport_are_distinguished() {
    let (addr, server) = gateway("200 OK", &"x".repeat(MAX_RESPONSE + 1));
    assert!(
        matches!(turn_local(&chat_service(),&key(),&input(),addr),Err(TurnError::Failed(e)) if e.contains("限制"))
    );
    server.join().unwrap();
    let (addr, server) = gateway("200 OK", r#"{"choices":["#);
    assert!(matches!(
        turn_local(&chat_service(), &key(), &input(), addr),
        Err(TurnError::Interrupted(_))
    ));
    server.join().unwrap();
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    assert!(matches!(
        turn_local_with_timeout(
            &chat_service(),
            &key(),
            &input(),
            silent.local_addr().unwrap(),
            Duration::from_millis(150)
        ),
        Err(TurnError::Interrupted(_))
    ));
    let absent = TcpListener::bind("127.0.0.1:0").unwrap();
    absent.set_nonblocking(true).unwrap();
    let addr = absent.local_addr().unwrap();
    let oversized = [json!({"role":"user","content":"a".repeat(MAX_REQUEST)})];
    let leaked = [json!({"content":KEY})];
    assert!(
        matches!(turn_local(&chat_service(),&key(),&oversized,addr),Err(TurnError::Failed(e)) if e.contains("限制"))
    );
    assert!(
        matches!(turn_local(&chat_service(),&key(),&leaked,addr),Err(TurnError::Failed(e)) if !e.contains(KEY))
    );
    let insecure = Service {
        url: format!("http://{addr}/"),
        ..chat_service()
    };
    assert!(agent_turn(&insecure, &key(), &input(), false, &mut |_| panic!()).is_err());
    assert!(matches!(absent.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}

#[test]
fn reject_insecure_or_ambiguous_configuration() {
    for url in [
        "http://example.invalid/",
        "https://",
        "https:///host",
        "https:host://user",
        "https://@host",
        "https://user:secret@host/",
        "https://host/path?key=secret",
        "https://host/fragment#secret",
        "https://host/\npath",
        "https:\\bad",
    ] {
        assert!(matches!(validate_service(url,"model"),Err(e) if !e.contains("secret")));
    }
    for model in ["", "m\n", "model name", &"m".repeat(129)] {
        assert!(validate_service(URL, model).is_err());
    }
    assert_eq!(
        validate_service("https://API.EXAMPLE.invalid:443/custom/responses", "ok").unwrap(),
        URL
    );
    let forbidden = "192.0.2.1:1234".parse().unwrap();
    assert!(turn_local(&service(), &key(), &input(), forbidden).is_err());
}

fn claude(stop: &str, content: Value) -> Value {
    json!({"type":"message","role":"assistant","stop_reason":stop,"content":content})
}

fn chat(stop: &str, text: Option<&str>, calls: Value) -> Value {
    json!({"choices":[{"finish_reason":stop,"message":{
        "role":"assistant","content":text,"tool_calls":calls
    }}]})
}

#[test]
fn message_protocols_round_trip_memory_calls_and_text_over_http() {
    for kind in [Protocol::OpenaiChat, Protocol::Claude] {
        let anthropic = kind == Protocol::Claude;
        let service = Service {
            protocol: kind,
            allow_delegation: false,
            url: if anthropic {
                "https://api.example.invalid/v1/messages"
            } else {
                "https://api.example.invalid/v1/chat/completions"
            }
            .into(),
            ..service()
        };
        let args = json!({"query":"笔记"});
        let (first, last) = if anthropic {
            (
                claude(
                    "tool_use",
                    json!([
                        {"type":"text","text":"我先查一下"},
                        {"type":"tool_use","id":"call_1","name":"search_memory","input":args}
                    ]),
                ),
                claude("end_turn", json!([{"type":"text","text":"完成"}])),
            )
        } else {
            (
                chat(
                    "tool_calls",
                    None,
                    json!([
                        {"id":"call_1","type":"function","function":{
                            "name":"search_memory","arguments":args.to_string()
                        }}
                    ]),
                ),
                chat("stop", Some("完成"), Value::Null),
            )
        };
        let mut history = input();
        let (addr, server) = provider_gateway(kind, "200 OK", &first.to_string());
        let Turn::Call {
            output,
            call_id,
            action,
        } = turn_local(&service, &key(), &history, addr).unwrap()
        else {
            panic!()
        };
        assert!(matches!(action,Action::SearchMemory{query} if query=="笔记"));
        assert_eq!(call_id, "call_1");
        assert_eq!(output[0]["type"], "function_call");
        let request = server.join().unwrap();
        assert_eq!(request["model"], "fixture");
        assert_eq!(request["tools"].as_array().unwrap().len(), 3);
        let tool = &request["tools"][0];
        if anthropic {
            assert_eq!(request["system"], INSTRUCTIONS);
            assert_eq!(request["tool_choice"]["disable_parallel_tool_use"], true);
            assert_eq!(request["messages"][0], history[0]);
            assert_eq!(
                tool["input_schema"]["properties"]["query"]["type"],
                "string"
            );
        } else {
            assert_eq!(
                request["messages"][0],
                json!({"role":"system","content":INSTRUCTIONS})
            );
            assert_eq!(request["messages"][1], history[0]);
            assert_eq!(request["parallel_tool_calls"], false);
            assert_eq!(tool["type"], "function");
            assert_eq!(
                tool["function"]["parameters"]["properties"]["query"]["type"],
                "string"
            );
        }
        history.extend(output);
        history.push(json!({"type":"function_call_output","call_id":call_id,"output":"result"}));
        assert!(parse_response(first.to_string().as_bytes(), &service, &key(), &history).is_err());
        let (addr, server) = provider_gateway(kind, "200 OK", &last.to_string());
        assert!(
            matches!(turn_local(&service,&key(),&history,addr),Ok(Turn::Final(s)) if s=="完成")
        );
        let request = server.join().unwrap();
        let messages = &request["messages"];
        if anthropic {
            assert_eq!(messages[1]["content"][0]["input"], args);
            assert_eq!(messages[1]["content"][0]["id"], call_id);
            assert_eq!(
                messages[2],
                json!({"role":"user","content":[
                    {"type":"tool_result","tool_use_id":call_id,"content":"result"}
                ]})
            );
        } else {
            assert_eq!(
                messages[2]["tool_calls"][0]["function"]["arguments"],
                args.to_string()
            );
            assert_eq!(messages[2]["tool_calls"][0]["id"], call_id);
            assert_eq!(
                messages[3],
                json!({"role":"tool","tool_call_id":call_id,"content":"result"})
            );
        }
    }
}

#[test]
fn message_protocols_reject_unauthorized_duplicate_and_incomplete_actions() {
    let c = json!({"type":"tool_use","id":"call_1","name":"list_children","input":{}});
    let f = json!({"id":"call_1","type":"function","function":{"name":"list_children","arguments":"{}"}});
    for (kind, valid, invalid) in [
        (
            Protocol::Claude,
            claude("tool_use", json!([c])),
            vec![
                claude("tool_use", json!([c, c])),
                claude("tool_use", json!([{"type":"text","text":KEY}, c])),
                claude("max_tokens", json!([c])),
                claude("end_turn", json!([c])),
                claude("end_turn", json!([{"type":"text","text":KEY}])),
                claude(
                    "end_turn",
                    json!([
                        {"type":"text","text":"fake-"}, {"type":"text","text":"secret-only"}
                    ]),
                ),
                claude("end_turn", json!([{"type":"text","text":"   "}])),
            ],
        ),
        (
            Protocol::OpenaiChat,
            chat("tool_calls", None, json!([f])),
            vec![
                chat("tool_calls", None, json!([f, f])),
                chat("tool_calls", Some(KEY), json!([f])),
                chat("length", Some("partial"), json!([f])),
                chat("stop", Some("ok"), json!([f])),
                chat("stop", Some(KEY), Value::Null),
                chat("stop", Some(""), Value::Null),
                chat("stop", Some(&"a".repeat(MAX_RESULT + 1)), Value::Null),
            ],
        ),
    ] {
        let mut service = Service {
            protocol: kind,
            ..service()
        };
        for bad in invalid {
            assert!(
                matches!(parse_response(bad.to_string().as_bytes(),&service,&key(),&[]),
                Err(TurnError::Failed(e)) if !e.contains(KEY))
            );
        }
        let raw = valid.to_string();
        assert!(matches!(
            parse_response(raw.as_bytes(), &service, &key(), &[]),
            Ok(Turn::Call {
                action: Action::ListChildren,
                ..
            })
        ));
        service.allow_delegation = false;
        assert!(parse_response(raw.as_bytes(), &service, &key(), &[]).is_err());
    }
    let duplicate = br#"{"type":"message","role":"assistant","stop_reason":"tool_use","content":[
        {"type":"tool_use","id":"call","name":"create_child","input":{"name":"A","name":"B"}}]}"#;
    assert!(messages::claude_response(duplicate, &key()).is_err());
}

#[test]
fn batch_schema_and_authorization_are_identical_on_both_sides() {
    let tools = dynamic_tools(true, false);
    assert_eq!(tools.len(), 9);
    assert_eq!(dynamic_tools(false, false).len(), 3);
    for (tool, spec) in available(true).zip(tools) {
        assert_eq!(tool.name, spec["name"]);
        assert_eq!(spec["type"], "function");
        let chat = tool.schema(Protocol::OpenaiChat);
        assert_eq!(chat["function"]["strict"], true);
        let params = &spec["inputSchema"];
        assert_eq!(params, &chat["function"]["parameters"]);
        assert_eq!(params, &tool.schema(Protocol::Claude)["input_schema"]);
        assert_eq!(params["additionalProperties"], false);
        assert_eq!(
            params["required"].as_array().unwrap().len(),
            params["properties"].as_object().unwrap().len()
        );
    }
    let id = Uuid::new_v4().to_string();
    let task = json!({"assistant_id":id,"prompt":"测试"});
    let batch = |tasks: Value, allow| {
        parse_action(
            "delegate_batch",
            &json!({"tasks":tasks}).to_string(),
            allow,
            &key(),
        )
    };
    assert!(
        matches!(batch(json!([task,task]),true),Ok(Action::DelegateBatch {tasks}) if tasks.len() == 2)
    );
    assert!(batch(json!([task]), false).is_err());
    assert!(batch(json!([]), true).is_err());
    assert!(batch(json!([[id, "测试"]]), true).is_err());
    assert!(batch(json!(vec![task; MAX_BATCH_TASKS + 1]), true).is_err());
    assert!(batch(json!([{"assistant_id":id,"prompt":KEY}]), true).is_err());
    let duplicate = format!(r#"{{"tasks":[{{"assistant_id":"{id}","prompt":"x","prompt":"y"}}]}}"#);
    assert!(parse_action("delegate_batch", &duplicate, true, &key()).is_err());
}

#[test]
fn project_tools_require_scope_and_reject_extra_authority() {
    let leaf = Service {
        allow_delegation: false,
        ..service()
    };
    let tools = dynamic_tools(false, true);
    assert_eq!(tools.len(), 8);
    assert!(tools.iter().all(|tool| tool["name"] != "delegate"));
    assert!(
        !dynamic_tools(true, false)
            .iter()
            .any(|tool| tool["name"].as_str().unwrap().starts_with("project_"))
    );
    for (name, arguments) in [
        ("project_list", json!({"path":"."})),
        ("project_read", json!({"path":"app.js"})),
        (
            "project_write",
            json!({"path":"app.js","content":"export default 1;"}),
        ),
        ("project_run", json!({"command":"node_test"})),
        ("project_run", json!({"command":"@2/node_test"})),
        ("project_read", json!({"path":"@2/app.js"})),
        (
            "project_request",
            json!({"kind":"install","reason":"缺少测试依赖"}),
        ),
    ] {
        let invoke = |scope, history: &[Value]| {
            native_call(name, "p", &arguments, &leaf, &key(), history, scope)
        };
        assert!(matches!(invoke(true, &input()), Ok(Turn::Transient { .. })));
        assert!(invoke(false, &input()).is_err());
        assert!(invoke(true, &[json!({"call_id":"p"})]).is_err());
        assert!(
            invoke(
                true,
                &vec![json!({"type":"function_call_output"}); thousandponds_core::MAX_ROUNDS]
            )
            .is_err()
        );
    }
    for (name, args) in [
        (
            "delegate",
            json!({"assistant_id":Uuid::new_v4().to_string(),"prompt":"read file"}),
        ),
        ("project_read", json!({"path":"app.js","cwd":"elsewhere"})),
        ("project_read", json!(["app.js"])),
        ("project_read", json!({"path":KEY})),
        ("project_write", json!({"path":"app.js","content":KEY})),
        (
            "project_write",
            json!({"path":"app.js","content":"文".repeat(22000)}),
        ),
        (
            "project_run",
            json!({"command":"node_test","approved":true}),
        ),
        ("project_run", json!({"command":"node_test --help"})),
        ("project_run", json!({"command":"@2/node_test --help"})),
        ("project_run", json!({"command":"@0/node_test"})),
        ("project_run", json!({"command":"@2/../node_test"})),
        ("project_run", json!({"command":"@1/@2/node_test"})),
        ("project_request", json!({"kind":"shell","reason":"测试"})),
        (
            "project_request",
            json!({"kind":"network","reason":"测试","approved":true}),
        ),
        ("project_request", json!({"kind":"publish","reason":KEY})),
        ("project_request", json!({"kind":"install","reason":" "})),
        ("review_project", json!({"id":"a","approved":true})),
    ] {
        assert!(native_call(name, "p", &args, &leaf, &key(), &input(), true).is_err());
    }
    assert!(project_args("project_read", r#"{"path":"a","path":"b"}"#, &key()).is_err());
    assert!(
        project_args(
            "project_write",
            r#"{"path":"a","content":"fake-\u0073ecret-only"}"#,
            &key()
        )
        .is_err()
    );
}

#[test]
fn translated_streams_reject_project_calls_without_a_grant() {
    for (protocol, frames) in [
        (Protocol::OpenaiChat, vec![
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"type":"function","id":"p",
                "function":{"name":"project_run","arguments":"{\"command\":\"node_test\"}"}}]},
                "finish_reason":"tool_calls"}]}).to_string(),
            "[DONE]".into(),
        ]),
        (Protocol::Claude, vec![
            json!({"type":"message_start","message":{"type":"message","role":"assistant","content":[]}}).to_string(),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"p","name":"project_run","input":{}}}).to_string(),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"command\":\"node_test\"}"}}).to_string(),
            json!({"type":"content_block_stop","index":0}).to_string(),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}).to_string(),
            json!({"type":"message_stop"}).to_string(),
        ]),
    ] {
        let wire = frames.iter().map(|s| format!("data: {s}\n\n")).collect::<String>();
        let service = Service {protocol, ..service()};
        let parse = |project| stream::read_agent(wire.as_bytes(), &service, &key(), &input(), project, &mut |_| panic!());
        assert!(parse(false).is_err());
        assert!(matches!(parse(true), Ok(Turn::Transient {name,arguments,..})
            if name == "project_run" && arguments == json!({"command":"node_test"})));
    }
}

#[test]
fn preview_only_flushes_a_partial_key_prefix_on_success() {
    let key = key();
    for complete in [false, true] {
        let mut chunks = Vec::new();
        let mut show = |part: &str| chunks.push(part.to_owned());
        let mut preview = Preview::new(&key, &mut show);
        preview.push("查看fa").unwrap();
        preview.push("ke-").unwrap();
        preview.push("资料fake-").unwrap();
        if complete {
            preview.finish();
            assert_eq!(chunks, ["查看", "fake-资料", "fake-"]);
        } else {
            drop(preview);
            assert_eq!(chunks, ["查看", "fake-资料"]);
        }
    }
    let mut discard = |_: &str| {};
    let mut preview = Preview::new(&key, &mut discard);
    assert!(preview.push("\0").is_err());
    assert!(preview.push(&"a".repeat(MAX_RESULT + 1)).is_err());
}

#[test]
fn agent_stream_rejects_cross_event_key_echoes_and_truncated_frames() {
    for split in 1..KEY.len() {
        let mut wire = String::new();
        for part in ["安全", &KEY[..split], &KEY[split..]] {
            let frame = json!({"choices":[{"delta":{"content":part}}]});
            wire.push_str(&format!("data: {frame}\n\n"));
        }
        let mut shown = String::new();
        let result = stream::read(
            wire.as_bytes(),
            &chat_service(),
            &key(),
            &input(),
            &mut |s| shown.push_str(s),
        );
        assert!(matches!(result, Err(TurnError::Failed(_))));
        assert_eq!(shown, "安全");
    }
    let end = json!({"choices":[{"delta":{"content":"done"},"finish_reason":"stop"}]});
    for raw in [
        format!("data: {end}\n\ndata: [DONE]\n"),
        "data: {\"error\":{\"message\":\"failed\"}}\n\n".into(),
        format!("data: {}\n\n", "x".repeat(MAX_RESPONSE + 1)),
    ] {
        assert!(
            stream::read(
                raw.as_bytes(),
                &chat_service(),
                &key(),
                &input(),
                &mut |_| {}
            )
            .is_err()
        );
    }
}

#[test]
fn agent_streams_chat_and_messages_and_accepts_json_from_the_same_request() {
    for (kind, url, frames, fallback) in [
        (Protocol::OpenaiChat,"https://api.example.invalid/v1/chat/completions",vec![
            json!({"choices":[{"delta":{"role":"assistant","content":"已"},"index":0}]}).to_string(),
            json!({"choices":[{"delta":{"content":"完成"},"finish_reason":"stop","index":0}]}).to_string(),
            "[DONE]".into(),
        ],chat("stop",Some("已完成"),Value::Null)),
        (Protocol::Claude,"https://api.example.invalid/v1/messages",vec![
            json!({"type":"message_start","message":{"role":"assistant","type":"message","content":[]}}).to_string(),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":"已"}}).to_string(),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"完成"}}).to_string(),
            json!({"type":"content_block_stop","index":0}).to_string(),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}).to_string(),
            json!({"type":"message_stop"}).to_string(),
        ],claude("end_turn",json!([{"type":"text","text":"已完成"}]))),
    ] {
        let service = Service { protocol:kind, url:url.into(), ..service() };
        let wire = frames.iter().map(|s| format!("data: {s}\n\n")).collect::<String>();
        assert_coordination(&service, &wire, &fallback);
        let (addr, server) = gateway_reply(kind, "200 OK","text/event-stream",&wire);
        let mut shown = Vec::new();
        let result = agent_turn_local(&service, &key(), &input(), false, &mut |s| shown.push(s.to_owned()),addr);
        assert!(matches!(result,Ok(Turn::Final(s)) if s=="已完成"));
        assert_eq!(shown,["已","完成"]);
        assert_eq!(server.join().unwrap()["stream"],true);

        let (addr, server) = provider_gateway(kind,"200 OK",&fallback.to_string());
        let result=agent_turn_local(&service,&key(),&input(),false,&mut |_|{},addr);
        assert!(matches!(result,Ok(Turn::Final(s)) if s=="已完成"));
        assert_eq!(server.join().unwrap()["stream"],true);
    }
}

fn assert_coordination(service: &Service, stream: &str, json: &Value) {
    for (mime, body) in [
        ("text/event-stream", stream),
        ("application/json", &json.to_string()),
    ] {
        let (addr, server) = gateway_reply(service.protocol, "200 OK", mime, body);
        let input = r#"{"prompt":"检查"}"#;
        let result = coordinate_local(service, &key(), "分派", input, addr);
        let request = server.join().unwrap();
        assert_eq!(result.unwrap(), "已完成");
        assert!(request.get("tools").is_none());
        assert!(request.get("tool_choice").is_none());
        assert_eq!(request["stream"], true);
        assert_eq!(request["model"], service.model);
        let user = json!({"role":"user","content":input});
        match service.protocol {
            Protocol::Openai => {
                assert_eq!(request["instructions"], "分派");
                assert_eq!(request["input"], json!([user]));
                assert_eq!(request["store"], false);
            }
            Protocol::OpenaiChat => {
                assert_eq!(
                    request["messages"],
                    json!([{"role":"system","content":"分派"},user])
                );
                assert_eq!(request["store"], false);
            }
            Protocol::Claude => {
                assert_eq!(request["system"], "分派");
                assert_eq!(request["messages"], json!([user]));
            }
        }
    }
}

fn message(text: &str) -> Value {
    json!({"type":"message","role":"assistant","status":"completed",
        "content":[{"type":"output_text","text":text}]})
}

#[test]
fn task_guidance_does_not_grant_delegation_or_model_tools() {
    let svc = Service {
        url: "https://api.example.invalid/v1".into(),
        allow_delegation: false,
        ..service()
    };
    let input = r#"{"kind":"question","prompt":"检查格式"}"#;
    let answer = r#"{"decision":"answer","advice":"使用 UTF-8"}"#;
    let body = json!({"status":"completed","output":[message(answer)]});
    let (addr, server) = provider_gateway(svc.protocol, "200 OK", &body.to_string());
    // Even identical prompt text cannot select the task-only path.
    assert!(coordinate_local(&svc, &key(), crate::review::GUIDANCE, input, addr).is_err());
    assert!(task_guidance_local(&svc, &key(), KEY, addr).is_err());
    assert_eq!(
        task_guidance_local(&svc, &key(), input, addr).unwrap(),
        answer
    );
    let request = server.join().unwrap();
    assert_eq!(request["instructions"], crate::review::GUIDANCE);
    assert_eq!(request["input"], json!([{"role":"user","content":input}]));
    assert_eq!(request["store"], false);
    assert!(request.get("tools").is_none());
    assert!(request.get("tool_choice").is_none());
}

#[test]
fn coordinator_accepts_responses_json_and_completed_streams_at_the_bound_endpoint() {
    let item = message("已完成");
    let json = json!({"status":"completed","output":[{"type":"reasoning"},item]});
    let done = json!({"type":"response.output_item.done","item":item});
    for (suffix, response) in [
        ("/v1", json!({"status":"completed"})),
        ("/v1/responses", json.clone()),
    ] {
        let service = Service {
            url: format!("https://api.example.invalid{suffix}"),
            ..service()
        };
        let end = json!({"type":"response.completed","response":response});
        assert_coordination(&service, &format!("data: {done}\n\ndata: {end}\n\n"), &json);
    }
}

#[test]
fn coordinator_uses_only_final_responses_messages_for_plans() {
    let svc = Service {
        url: "https://api.example.invalid/v1".into(),
        ..service()
    };
    let draft = r#"{"kind":"leaf","reason":"单项检查"}"#;
    let plan = r#"{"kind":"split","tasks":[{"name":"成本","prompt":"汇总成本"},{"name":"风险","prompt":"列出风险"}]}"#;
    let mut progress = message(draft);
    progress["phase"] = json!("commentary");
    let mut answer = message(plan);
    answer["phase"] = json!("final_answer");
    let mut unknown = message(draft);
    unknown["phase"] = json!("preview");
    let reasoning = json!({"type":"reasoning","status":null});
    let progress_done = json!({"type":"response.output_item.done","item":progress});
    let dropped_phase = json!({"type":"response.completed","response":{
        "status":"completed","output":[message(draft)]}});
    let wire = format!("data: {progress_done}\n\ndata: {dropped_phase}\n\n");
    let (addr, server) = gateway_reply(Protocol::Openai, "200 OK", "text/event-stream", &wire);
    assert!(coordinate_local(&svc, &key(), "分派", "检查", addr).is_err());
    server.join().unwrap();

    for (items, expected) in [
        (vec![progress.clone()], None),
        (vec![unknown], None),
        (vec![reasoning, progress.clone(), answer], Some(plan)),
        (vec![progress, message(plan)], Some(plan)),
    ] {
        let json = json!({"status":"completed","output":items});
        let mut stream = String::new();
        for item in &items {
            let done = json!({"type":"response.output_item.done","item":item});
            stream.push_str(&format!("data: {done}\n\n"));
        }
        let end = json!({"type":"response.completed","response":{"status":"completed"}});
        stream.push_str(&format!("data: {end}\n\n"));
        for (mime, body) in [
            ("application/json", json.to_string()),
            ("text/event-stream", stream),
        ] {
            let (addr, server) = gateway_reply(Protocol::Openai, "200 OK", mime, &body);
            let result = coordinate_local(&svc, &key(), "分派", "检查", addr);
            server.join().unwrap();
            assert_eq!(result.ok().as_deref(), expected);
        }
    }
}

#[test]
fn coordinator_rejects_incomplete_conflicting_and_unsafe_responses() {
    let svc = Service {
        url: "https://api.example.invalid/v1".into(),
        ..service()
    };
    let done = json!({"type":"response.output_item.done","item":message("已完成")});
    let other = json!({"type":"response.completed","response":{
        "status":"completed","output":[message("已改写")]}});
    let tool = json!({"type":"function_call","name":"create_child"});
    for (mime, body) in [
        ("text/event-stream", format!("data: {done}\n\n")),
        (
            "text/event-stream",
            format!("data: {done}\n\ndata: {other}\n\n"),
        ),
        (
            "text/event-stream",
            format!(
                "data: {}\n\ndata: {other}\n\n",
                json!({"type":"response.output_item.added","item":tool})
            ),
        ),
        (
            "application/json",
            json!({"status":"completed","output":[tool]}).to_string(),
        ),
        (
            "application/json",
            json!({"status":"incomplete","output":[message("半句")]}).to_string(),
        ),
        (
            "application/json",
            json!({"status":"completed","output":[message(KEY)]}).to_string(),
        ),
        (
            "application/json",
            json!({"status":"completed","output":[message(r#"{"name":"fake-\u0073ecret-only"}"#)]})
                .to_string(),
        ),
    ] {
        let (addr, server) = gateway_reply(Protocol::Openai, "200 OK", mime, &body);
        let result = coordinate_local(&svc, &key(), "分派", "检查", addr);
        assert!(
            matches!(result, Err(TurnError::Failed(e) | TurnError::Interrupted(e)) if !e.contains(KEY))
        );
        server.join().unwrap();
    }
}

#[test]
fn coordinator_rejects_even_well_formed_tool_calls_and_requires_authorization() {
    let claude_service = Service {
        protocol: Protocol::Claude,
        url: "https://api.example.invalid/v1/messages".into(),
        ..service()
    };
    for (svc, response) in [
        (
            claude_service,
            claude(
                "tool_use",
                json!([{"type":"tool_use","id":"call","name":"list_children","input":{}}]),
            ),
        ),
        (
            chat_service(),
            chat(
                "tool_calls",
                None,
                json!([{"id":"call","type":"function",
            "function":{"name":"list_children","arguments":"{}"}}]),
            ),
        ),
    ] {
        let (addr, server) = provider_gateway(svc.protocol, "200 OK", &response.to_string());
        assert!(matches!(
            coordinate_local(&svc, &key(), "分派", "检查", addr),
            Err(TurnError::Failed(_))
        ));
        server.join().unwrap();
    }

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let addr = listener.local_addr().unwrap();
    let mut denied = Service {
        url: format!("https://{addr}/v1/responses"),
        allow_delegation: false,
        ..service()
    };
    assert!(coordinate(&denied, &key(), "分派", "检查").is_err());
    denied.allow_delegation = true;
    assert!(coordinate_local(&denied, &key(), "分派", KEY, addr).is_err());
    denied.url = "https://api.example.invalid/v1/messages".into();
    assert!(coordinate_local(&denied, &key(), "分派", "检查", addr).is_err());
    assert!(matches!(listener.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}

fn responses_coordinator(mime: &str, body: &str) -> Result<String, TurnError> {
    let svc = Service {
        url: "https://api.example.invalid/v1".into(),
        ..service()
    };
    let (addr, server) = gateway_reply(Protocol::Openai, "200 OK", mime, body);
    let result = coordinate_local(&svc, &key(), "分派", "检查", addr);
    let request = server.join().unwrap();
    assert_eq!(request["stream"], true);
    assert!(request.get("tools").is_none());
    result
}

fn responses_stream(events: &[Value]) -> Result<String, TurnError> {
    let wire = events
        .iter()
        .map(|e| format!("data: {e}\n\n"))
        .collect::<String>();
    responses_coordinator("text/event-stream; charset=utf-8", &wire)
}

#[test]
fn coordinator_accepts_interleaved_codex_notifications_but_only_uses_the_final_message() {
    // Codex rust-v0.178.0, codex-api/src/sse/responses.rs, and the
    // passthrough sequence reported in yetone/magpie#4482.
    let plan = r#"{"kind":"leaf","reason":"独立检查"}"#;
    let mut item = message(plan);
    item["phase"] = json!("final_answer");
    item["id"] = json!("msg_1");
    let start =
        json!({"type":"response.created","response":{"id":"resp-1","status":"in_progress"}});
    let done = json!({"type":"response.output_item.done","output_index":1,"item":item});
    let metadata = json!({"type":"response.metadata","response_id":"resp-1",
        "metadata":{"openai_chatgpt_moderation_metadata":{"presentation":"inline"},"note":KEY}});
    for response in [
        json!({"id":"resp-1"}),
        json!({"id":"resp-1","status":"completed","output":[item]}),
    ] {
        let end = json!({"type":"response.completed","response":response});
        let events = [
            json!({"type":"codex.rate_limits","rate_limits":{"allowed":true}}),
            json!({"type":"codex.response.metadata","headers":{"x-models-etag":KEY}}),
            start.clone(),
            json!({"type":"response.in_progress","response":{"id":"resp-1","status":"in_progress"}}),
            metadata.clone(),
            json!({"type":"response.output_item.done","output_index":0,"item":{"type":"reasoning"}}),
            json!({"type":"keepalive"}),
            done.clone(),
            metadata.clone(),
            json!({"type":"responsesapi.websocket_timing","timing_metrics":{}}),
            end,
        ];
        assert_eq!(responses_stream(&events), Ok(plan.into()));
    }
}

#[test]
fn coordinator_requires_consistent_response_identity_and_one_complete_message() {
    let done = |item: Value| json!({"type":"response.output_item.done","item":item});
    let end = json!({"type":"response.completed","response":{"id":"resp-1","status":"completed"}});
    let metadata =
        json!({"type":"response.metadata","response_id":"resp-1","metadata":{"note":KEY}});
    let mut answer = message("");
    answer["content"] = json!([
        {"type":"output_text","text":"已"},
        {"type":"output_text","text":"完成"}
    ]);
    assert_eq!(
        responses_stream(&[metadata.clone(), done(answer.clone()), end.clone()]),
        Ok("已完成".into())
    );
    for bad in [
        json!({"type":"response.metadata","response_id":"resp-2"}),
        json!({"type":"response.metadata","response_id":"resp-1","response":{"id":"resp-2"}}),
        json!({"type":"response.metadata","error":{"message":KEY}}),
        json!({"type":"codex.response.metadata","response":{"status":"failed"}}),
        json!({"type":"keepalive","item":{"type":"function_call","arguments":KEY}}),
        json!({"type":"response.function_call_arguments.done","arguments":KEY}),
        json!({"type":"response.reasoning_unknown.failed","message":KEY}),
        json!({"type":"response.custom_tool_call_input.done","input":KEY}),
        json!({"type":format!("codex.unknown.{KEY}")}),
        json!({"type":"response.refusal.done","refusal":KEY}),
        json!({"type":"response.incomplete"}),
        json!({"type":"error","code":"server_is_overloaded","message":KEY}),
    ] {
        let result = responses_stream(&[metadata.clone(), done(answer.clone()), bad, end.clone()]);
        assert!(
            matches!(result, Err(TurnError::Failed(e)) if !e.contains(KEY) && e.contains("客户端请求 ID"))
        );
    }
    assert!(responses_stream(&[metadata, end.clone()]).is_err());
    let left = message(r#"{"kind":"leaf","#);
    let right = message(r#""reason":"独立"}"#);
    assert!(responses_stream(&[done(left.clone()), done(right.clone()), end]).is_err());
    let json = json!({"status":"completed","output":[left,right]});
    assert!(responses_coordinator("application/json", &json.to_string()).is_err());
}

#[test]
fn coordinator_accepts_codex_terminal_event_with_only_an_id_after_a_final_item() {
    let plan = r#"{"kind":"leaf","reason":"独立检查"}"#;
    let item = json!({"type":"message","role":"assistant",
        "content":[{"type":"output_text","text":plan}]});
    let done = json!({"type":"response.output_item.done","item":item});
    let start = json!({"type":"response.created","response":{"id":"resp1","status":"in_progress"}});
    for response in [
        json!({"id":"resp1"}),
        json!({"id":"resp1","output":[]}),
        json!({"id":"resp1","output":[item]}),
        json!({"status":"completed","output":[]}),
    ] {
        let end = json!({"type":"response.completed","response":response});
        assert_eq!(
            responses_stream(&[start.clone(), done.clone(), end]),
            Ok(plan.into())
        );
    }
}

#[test]
fn coordinator_still_requires_unambiguous_finality_even_after_an_item() {
    let item = message("已完成");
    let done = json!({"type":"response.output_item.done","item":item});
    let start = json!({"type":"response.created","response":{"id":"resp1"}});
    for response in [
        json!({}),
        json!(null),
        json!({"id":" "}),
        json!({"id":"resp2"}),
        json!({"id":"resp1","status":null}),
        json!({"id":"resp1","status":"failed"}),
        json!({"id":"resp1","status":"in_progress"}),
        json!({"id":"resp1","end_turn":false}),
        json!({"id":"resp1","error":{"message":KEY}}),
        json!({"id":"resp1","incomplete_details":{"reason":"content_filter"}}),
        json!({"id":"resp1","output":[message("改写")]}),
        json!({"id":"resp1","output":[{"type":"function_call"}]}),
    ] {
        let end = json!({"type":"response.completed","response":response});
        assert!(responses_stream(&[start.clone(), done.clone(), end]).is_err());
    }
    let minimal = json!({"type":"response.completed","response":{"id":"resp1"}});
    for event in [
        json!({"type":"response.output_text.delta","delta":"已完成"}),
        json!({"type":"response.output_text.done","text":"已完成"}),
        json!({"type":"response.content_part.done","part":item["content"][0]}),
        json!({"type":"response.output_item.done","item":{"type":"reasoning"}}),
    ] {
        assert!(responses_stream(&[event, minimal.clone()]).is_err());
    }
    let json = json!({"id":"resp1","output":[item]});
    assert!(responses_coordinator("application/json", &json.to_string()).is_err());
    assert!(responses_stream(&[done]).is_err());
}

#[test]
fn coordinator_diagnoses_responses_without_echoing_service_data() {
    let refused = json!({"type":"refusal","refusal":KEY});
    for (response, reason) in [
        (
            json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"}}),
            "截断",
        ),
        (
            json!({"status":"incomplete","incomplete_details":{"reason":"content_filter"}}),
            "拒绝",
        ),
        (
            json!({"status":"failed","error":{"message":KEY}}),
            "生成失败",
        ),
        (
            json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[refused]}]}),
            "拒绝",
        ),
        (
            json!({"status":"completed","output":[message("  ")]}),
            "正文",
        ),
    ] {
        for result in [
            responses_coordinator("application/json", &response.to_string()),
            responses_stream(&[json!({"type":"response.completed","response":response})]),
        ] {
            assert!(
                matches!(result, Err(TurnError::Failed(e)) if e.contains(reason) && !e.contains(KEY))
            );
        }
    }
    let done = json!({"type":"response.output_item.done","item":message("已完成")});
    let end = json!({"type":"response.completed","response":{"id":"resp1"}});
    let refusal = json!({"type":"response.content_part.done","part":refused});
    assert!(matches!(responses_stream(&[done.clone(), refusal, end]),
        Err(TurnError::Failed(e)) if e.contains("拒绝") && !e.contains(KEY)));
    let wire = format!("data: {done}\n\ndata: [DONE]\n\n");
    assert!(matches!(responses_coordinator("text/event-stream", &wire),
        Err(TurnError::Failed(e)) if e.contains("response.completed")));
    assert!(matches!(responses_coordinator("application/json", &wire),
        Err(TurnError::Failed(e)) if e.contains("JSON")));
    assert!(matches!(
        responses_stream(&[done]),
        Err(TurnError::Interrupted(_))
    ));
}

#[test]
fn an_unfinished_second_message_cannot_reuse_a_previous_decision() {
    let mut item = message(r#"{"kind":"leaf","reason":"单项检查"}"#);
    item["id"] = json!("m1");
    let done = json!({"type":"response.output_item.done","output_index":0,"item":item});
    let added = json!({"type":"response.output_item.added","output_index":1,
        "item":{"id":"m2","type":"message","role":"assistant","status":"in_progress","content":[]}});
    for output in [json!([]), json!([item])] {
        let end =
            json!({"type":"response.completed","response":{"status":"completed","output":output}});
        assert!(responses_stream(&[done.clone(), added.clone(), end]).is_err());
    }
    // A single message may still be supplied in full by the terminal event.
    let first = json!({"type":"response.output_item.added","output_index":0,
        "item":{"id":"m1","type":"message","role":"assistant","status":"in_progress","content":[]}});
    let end =
        json!({"type":"response.completed","response":{"status":"completed","output":[item]}});
    assert!(responses_stream(&[first.clone(), added, end.clone()]).is_err());
    assert_eq!(
        responses_stream(&[first, end]).unwrap(),
        item["content"][0]["text"]
    );
}

#[test]
fn compact_terminal_event_cannot_clear_a_draft_refusal_or_incomplete_message() {
    let mut item = message(r#"{"kind":"leaf","reason":"单项检查"}"#);
    item["id"] = json!("m");
    let mut start = json!({"type":"response.output_item.added","output_index":0,
        "item":{"id":"m","type":"message","role":"assistant","status":"in_progress","content":[]}});
    let done = json!({"type":"response.output_item.done","output_index":0,"item":item});
    let end = json!({"type":"response.completed","response":{"id":"resp1"}});
    for change in [
        json!({"phase":"commentary"}),
        json!({"phase":"preview"}),
        json!({"status":"incomplete"}),
        json!({"content":[{"type":"refusal","refusal":KEY}]}),
        json!({"id":"different"}),
    ] {
        let mut added = start.clone();
        added["item"]
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert!(responses_stream(&[added, done.clone(), end.clone()]).is_err());
    }
    for response in [
        json!({"status":"failed"}),
        json!({"status":"cancelled"}),
        json!({"incomplete_details":{"reason":"max_output_tokens"}}),
    ] {
        let invalid = json!({"type":"response.in_progress","response":response});
        assert!(responses_stream(&[invalid, done.clone(), end.clone()]).is_err());
    }
    start["item"]["id"] = json!("next");
    assert!(responses_stream(&[done.clone(), start.clone(), end.clone()]).is_err());
    start["item"]["phase"] = json!("commentary");
    let mut progress = done.clone();
    progress["item"]["id"] = json!("next");
    progress["item"]["phase"] = json!("commentary");
    assert_eq!(
        responses_stream(&[start, progress, done, end]).unwrap(),
        item["content"][0]["text"]
    );
}

#[test]
fn guidance_accepts_one_bounded_question_and_no_authority_or_routing_fields() {
    let leaf = Service {
        allow_delegation: false,
        ..service()
    };
    let args = json!({"question":"兼容哪个版本？"});
    let invoke = |args: &Value, history: &[Value], project| {
        native_call(
            "ask_guidance",
            "ask-1",
            args,
            &leaf,
            &key(),
            history,
            project,
        )
    };
    for project in [false, true] {
        assert!(
            matches!(invoke(&args, &input(), project), Ok(Turn::Transient { name, call_id, arguments })
            if name == "ask_guidance" && call_id == "ask-1" && arguments == args)
        );
        assert!(invoke(&args, &[json!({"call_id":"ask-1"})], project).is_err());
        let full = vec![json!({"type":"function_call_output"}); thousandponds_core::MAX_ROUNDS];
        assert!(invoke(&args, &full, project).is_err());
        for invalid in [
            json!({"question": " "}),
            json!({"question": "x\0y"}),
            json!({"question": KEY}),
            json!({"question": "文".repeat(QUESTION_LIMIT+1)}),
            json!({"question": "?", "approved":true}),
            json!({"question": "?", "assistant_id":"root"}),
            json!({"question": "?", "autonomous":true}),
            json!({"question": "?", "answer":"!"}),
            json!({"question": ["x"]}),
            json!({"reason": "?", "kind":"install"}),
        ] {
            assert!(invoke(&invalid, &input(), project).is_err());
        }
    }
    let key = key();
    for raw in [
        r#"{"question":"one","question":"two"}"#,
        r#"{"question":"fake-\u0073ecret-only"}"#,
        r#"["x"]"#,
    ] {
        assert!(
            validated_call(
                "ask_guidance",
                "a",
                raw,
                &chat_service(),
                &key,
                &input(),
                false
            )
            .is_err()
        );
    }
    assert!(parse_action("ask_guidance", &args.to_string(), true, &key).is_err());
    let raw = json!({"name":"ask_guidance","arguments":args}).to_string();
    assert!(
        matches!(Item::Message(raw.clone()).validate(&leaf, &key, &input(), true), Ok(Turn::Final(plain)) if plain == raw)
    );
}
