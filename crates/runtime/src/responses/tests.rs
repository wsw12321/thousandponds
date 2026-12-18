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

fn message(text: &str) -> Value {
    json!({"type":"message","role":"assistant","status":"completed",
           "content":[{"type":"output_text","text":text}]})
}

fn call(name: &str, args: &str) -> Value {
    json!({"type":"function_call","name":name,"arguments":args,
        "id":"fc_item","call_id":"call_7","status":"completed"})
}

fn response(output: Value) -> String {
    json!({"status":"completed","output":output}).to_string()
}

// Exercise the real transport, including auth headers, request path and limits.
// The mock never logs request details, even when a check fails.
fn gateway(status: &str, body: &str) -> (SocketAddr, JoinHandle<Value>) {
    provider_gateway(Protocol::Openai, status, body)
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
            Protocol::Openai => "/custom/responses",
            Protocol::Claude => "/v1/messages",
            Protocol::OpenaiChat => "/v1/chat/completions",
        };
        assert_eq!(request_line, format!("POST {path} HTTP/1.1\r\n"));
        let mut size = None;
        let mut auth = false;
        let mut anthropic_version = false;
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
        }
        assert!(auth);
        assert_eq!(anthropic_version, kind == Protocol::Claude);
        let mut data = vec![0; size.unwrap()];
        reader.read_exact(&mut data).unwrap();
        assert!(!std::str::from_utf8(&data).unwrap().contains(KEY));
        let _ = stream.write_all(reply.as_bytes());
        serde_json::from_slice(&data).unwrap()
    });
    (addr, server)
}

#[test]
fn stateless_round_trip_preserves_only_replayable_items_and_exact_call_id() {
    let mut history = input();
    let first = response(json!([
        {"type":"reasoning","id":"rs_1","encrypted_content":"ciphertext","summary":[],"extra":"drop"},
        {"type":"message","role":"assistant","phase":"commentary",
            "content":[{"type":"output_text","text":"正在整理"}]},
        call("create_child",r#"{"name":"笔记"}"#)
    ]));
    let (addr, server) = gateway("200 OK", &first);
    let Turn::Call {
        output,
        call_id,
        action,
    } = turn_local(&service(), &key(), &history, addr).unwrap()
    else {
        panic!()
    };
    assert!(matches!(action, Action::CreateChild{name} if name=="笔记"));
    assert_eq!(call_id, "call_7");
    assert_eq!(
        output[0],
        json!({"type":"reasoning","id":"rs_1","encrypted_content":"ciphertext","summary":[]})
    );
    assert_eq!(output[1]["phase"], "commentary");
    assert_eq!(output[2]["call_id"], call_id);
    let request = server.join().unwrap();
    assert_eq!(request["model"], "fixture");
    assert_eq!(request["input"], json!(history));
    for flag in ["stream", "store", "parallel_tool_calls"] {
        assert_eq!(request[flag], false);
    }
    let tools = request["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 8);
    for tool in tools {
        assert_eq!(tool["type"], "function");
        assert_eq!(tool["strict"], true);
        let params = &tool["parameters"];
        assert_eq!(params["additionalProperties"], false);
        assert_eq!(
            params["required"].as_array().unwrap().len(),
            params["properties"].as_object().unwrap().len()
        );
    }
    history.extend(output);
    history.push(json!({"type":"function_call_output","call_id":call_id,"output":"ok"}));
    let (next, server) = gateway("200 OK", &response(json!([message("完成")])));
    assert!(matches!(turn_local(&service(),&key(),&history,next), Ok(Turn::Final(s)) if s=="完成"));
    assert_eq!(server.join().unwrap()["input"], json!(history));
    assert!(parse_response(first.as_bytes(), &service(), &key(), &history).is_err());
}

#[test]
fn capabilities_and_tool_arguments_are_checked_locally() {
    let key = key();
    let id = Uuid::new_v4().to_string();
    for (name, args) in [
        ("create_child", json!({"name":"整理"})),
        ("list_children", json!({})),
        ("delete_child", json!({"assistant_id":id})),
        ("delegate", json!({"assistant_id":id,"prompt":"归类"})),
        ("task_status", json!({"task_id":id})),
        ("suggest_memory", json!({"body":"保留此偏好"})),
        ("search_memory", json!({"query":"茶"})),
    ] {
        assert!(parse_action(name, &args.to_string(), true, &key).is_ok());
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
    let limited = Service {
        allow_delegation: false,
        ..service()
    };
    let (addr, server) = gateway("200 OK", &response(json!([call("list_children", "{}")])));
    assert!(turn_local(&limited, &key, &input(), addr).is_err());
    let request = server.join().unwrap();
    assert_eq!(request["tools"].as_array().unwrap().len(), 2);
}

#[test]
fn reject_mixed_partial_malformed_or_secret_outputs_before_executing_anything() {
    let c = call("list_children", "{}");
    let split_secret = json!({"type":"message","role":"assistant","content":[
        {"type":"output_text","text":"fake-"},{"type":"output_text","text":"secret-only"}]});
    let mut bad_id = c.clone();
    bad_id["call_id"] = json!("bad\nid");
    let mut incomplete = c.clone();
    incomplete["status"] = json!("in_progress");
    for output in [
        json!([]),
        json!([c, c]),
        json!([c, message("ok")]),
        json!([message("ok"), c]),
        json!([c,{"type":"web_search_call"}]),
        json!([{"type":"unknown"},c]),
        json!([bad_id]),
        json!([incomplete]),
        json!([message(KEY)]),
        json!([split_secret]),
        json!([message(&"a".repeat(65_537))]),
        json!([message("")]),
        json!([{"type":"message","role":"assistant","content":[{"type":"refusal","refusal":"no"}]}]),
        json!([{"type":"reasoning","encrypted_content":KEY},c]),
    ] {
        assert!(
            matches!(parse_response(response(output).as_bytes(),&service(),&key(),&[]),Err(TurnError::Failed(e)) if !e.contains(KEY))
        );
    }
    for bad in [
        json!({"status":"failed","output":[c]}),
        json!({"status":"completed","output":[c],"error":{"message":KEY}}),
        json!({"status":"incomplete","output":[message("part")]}),
    ] {
        assert!(parse_response(bad.to_string().as_bytes(), &service(), &key(), &[]).is_err());
    }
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
        assert!(matches!(turn_local(&service(),&key(),&input(),addr),
            Err(TurnError::Failed(e)) if e.contains(reason) && !e.contains(KEY)));
        server.join().unwrap();
    }
    assert!(matches!(trap.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
}

#[test]
fn limits_and_uncertain_transport_are_distinguished() {
    let (addr, server) = gateway("200 OK", &"x".repeat(MAX_RESPONSE + 1));
    assert!(
        matches!(turn_local(&service(),&key(),&input(),addr),Err(TurnError::Failed(e)) if e.contains("限制"))
    );
    server.join().unwrap();
    let (addr, server) = gateway("200 OK", r#"{"status":"completed","output":["#);
    assert!(matches!(
        turn_local(&service(), &key(), &input(), addr),
        Err(TurnError::Interrupted(_))
    ));
    server.join().unwrap();
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    assert!(matches!(
        turn_local_with_timeout(
            &service(),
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
    let oversized = [json!("a".repeat(MAX_REQUEST))];
    let leaked = [json!({"content":KEY})];
    assert!(
        matches!(turn_local(&service(),&key(),&oversized,addr),Err(TurnError::Failed(e)) if e.contains("限制"))
    );
    assert!(
        matches!(turn_local(&service(),&key(),&leaked,addr),Err(TurnError::Failed(e)) if !e.contains(KEY))
    );
    let insecure = Service {
        url: format!("http://{addr}/"),
        ..service()
    };
    assert!(turn(&insecure, &key(), &input()).is_err());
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
        assert_eq!(request["tools"].as_array().unwrap().len(), 2);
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
    let tools = dynamic_tools(true);
    assert_eq!(tools.len(), 8);
    assert_eq!(dynamic_tools(false).len(), 2);
    for (tool, spec) in available(true).zip(tools) {
        assert_eq!(tool.name, spec["name"]);
        assert_eq!(spec["type"], "function");
        assert_eq!(
            spec["inputSchema"],
            tool.schema(Protocol::Openai)["parameters"]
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
fn agent_streams_only_visible_text_and_requires_the_complete_tool() {
    let mut preamble = message("查看下级");
    preamble["phase"] = json!("commentary");
    let action = call("list_children", "{}");
    let frames = [
        json!({"type":"response.reasoning_summary_text.delta","delta":"private"}),
        json!({"type":"response.output_text.delta","delta":"查看"}),
        json!({"type":"response.output_text.delta","delta":"下级"}),
        json!({"type":"response.output_item.done","item":preamble}),
        json!({"type":"response.function_call_arguments.delta","delta":"{}"}),
        json!({"type":"response.output_item.done","item":action}),
        json!({"type":"response.completed","response":{"status":"completed","output":[preamble,action]}}),
    ];
    let wire = |events: &[Value]| {
        events
            .iter()
            .map(|v| format!(": ping\r\ndata: {v}\r\n\r\n"))
            .collect::<String>()
    };
    let test_service = Service {
        model: "third-party/token-model".into(),
        ..service()
    };
    let (addr, server) = gateway_reply(
        Protocol::Openai,
        "200 OK",
        "text/event-stream; charset=utf-8",
        &wire(&frames),
    );
    let mut shown = Vec::new();
    let result = agent_turn_local(
        &test_service,
        &key(),
        &input(),
        &mut |s| shown.push(s.to_owned()),
        addr,
    );
    assert_eq!(shown, ["查看", "下级"]);
    assert!(matches!(
        result,
        Ok(Turn::Call {
            action: Action::ListChildren,
            ..
        })
    ));
    let request = server.join().unwrap();
    assert_eq!(request["stream"], true);
    assert_eq!(request["model"], test_service.model);
    assert_eq!(request["store"], false);
    assert_eq!(request["include"], json!(["reasoning.encrypted_content"]));
    let read = |frames: &[Value]| {
        stream::read(
            wire(frames).as_bytes(),
            &test_service,
            &key(),
            &input(),
            &mut |_| {},
        )
    };
    assert!(matches!(read(&frames[..6]), Err(TurnError::Interrupted(_))));
    let mut changed = frames;
    changed[6]["response"]["output"][1] = call("create_child", r#"{"name":"A"}"#);
    assert!(read(&changed).is_err());
}

#[test]
fn agent_stream_rejects_cross_event_key_echoes_and_truncated_frames() {
    for split in 1..KEY.len() {
        let mut wire = String::new();
        for part in ["安全", &KEY[..split], &KEY[split..]] {
            let frame = json!({"type":"response.output_text.delta","delta":part});
            wire.push_str(&format!("data: {frame}\n\n"));
        }
        let mut shown = String::new();
        let result = stream::read(wire.as_bytes(), &service(), &key(), &input(), &mut |s| {
            shown.push_str(s)
        });
        assert!(matches!(result, Err(TurnError::Failed(_))));
        assert_eq!(shown, "安全");
    }
    let end = json!({"type":"response.completed","response":{"status":"completed","output":[call("list_children","{}")]}});
    for raw in [
        format!("data: {end}\n"),
        "data: {\"type\":\"response.failed\"}\n\n".into(),
        format!("data: {}\n\n", "x".repeat(MAX_RESPONSE + 1)),
    ] {
        assert!(
            stream::read(
                raw.as_bytes(),
                &service(),
                &key(),
                &input(),
                &mut |_| panic!()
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
        let (addr, server) = gateway_reply(kind, "200 OK","text/event-stream",&wire);
        let mut shown = Vec::new();
        let result = agent_turn_local(&service, &key(), &input(), &mut |s| shown.push(s.to_owned()),addr);
        assert!(matches!(result,Ok(Turn::Final(s)) if s=="已完成"));
        assert_eq!(shown,["已","完成"]);
        assert_eq!(server.join().unwrap()["stream"],true);

        let (addr, server) = provider_gateway(kind,"200 OK",&fallback.to_string());
        let result=agent_turn_local(&service,&key(),&input(),&mut |_|{},addr);
        assert!(matches!(result,Ok(Turn::Final(s)) if s=="已完成"));
        assert_eq!(server.join().unwrap()["stream"],true);
    }
}
