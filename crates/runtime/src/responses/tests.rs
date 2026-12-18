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
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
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
        assert_eq!(request_line, "POST /custom/responses HTTP/1.1\r\n");
        let mut size = None;
        let mut auth = false;
        for line in reader.by_ref().lines() {
            let line = line.unwrap();
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            if name.eq_ignore_ascii_case("authorization") {
                assert!(!auth && value.trim() == format!("Bearer {KEY}"));
                auth = true;
            }
            if name.eq_ignore_ascii_case("content-length") {
                size = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        assert!(auth);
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
    assert_eq!(tools.len(), 7);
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
