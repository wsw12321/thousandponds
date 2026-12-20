//! Wire fixtures for the actual Codex Responses client. In particular the
//! provider can finish an output item before sending the response envelope.
use serde_json::{Value, json};
use std::{fmt::Write as _, io::Write as _, net::TcpStream};
use uuid::Uuid;

pub(super) fn has_tool(request: &Value, name: &str) -> bool {
    request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tool| tool["type"] == "function" && tool["name"] == name)
}

pub(super) fn assert_request(request: &Value) {
    assert_tools(request, false);
}

pub(super) fn assert_owner_input_request(request: &Value) {
    assert_tools(request, true);
}

fn assert_tools(request: &Value, owner_input: bool) {
    let input = request["input"].as_array().unwrap();
    assert!(
        input
            .iter()
            .any(|item| { item["role"] == "user" && item["content"][0]["type"] == "input_text" })
    );
    // The native model catalog must keep even known model IDs on the
    // top-level function tools supplied by the application.
    assert!(input.iter().all(|item| item["type"] != "additional_tools"));
    assert!(request["reasoning"]["summary"].is_null());
    assert!(has_tool(request, "search_memory"));
    assert!(has_tool(request, "ask_guidance"));
    // Legacy threads must expose only top-level dynamic functions. New
    // threads add exactly the owner's native question namespace.
    let mut extra = request["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| tool["type"] != "function");
    if owner_input {
        let ns = extra.next().expect("missing native question tool");
        assert_eq!(ns["type"], "namespace");
        assert_eq!(ns["name"], "message_user");
        let tools = ns["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["name"], "request_user_input");
    }
    assert!(extra.next().is_none(), "unexpected additional tools");
}

pub(super) enum End {
    Normal,
    IdOnly,
    MissingOutput,
    EmptyOutput,
    DifferentOutput,
    Disconnected,
}

struct Stream {
    socket: TcpStream,
    response: Value,
    pending: String,
    sequence: u32,
}

impl Stream {
    fn new(socket: TcpStream, model: &str) -> Self {
        let response = json!({"id":format!("resp_{}",Uuid::new_v4().simple()),"object":"response",
            "created_at":1,"model":model,"status":"in_progress","output":[]});
        let mut stream = Self {
            socket,
            response,
            pending:
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
                    .into(),
            sequence: 0,
        };
        stream.event(json!({"type":"response.created","response":stream.response}));
        stream
    }

    fn event(&mut self, mut data: Value) {
        data["sequence_number"] = json!(self.sequence);
        self.sequence += 1;
        let kind = data["type"].as_str().unwrap();
        write!(self.pending, "event: {kind}\ndata: {data}\n\n").unwrap();
    }

    fn flush(&mut self) {
        self.socket.write_all(self.pending.as_bytes()).unwrap();
        self.pending.clear();
    }

    fn finish(mut self, mut item: Value, end: End) {
        item["status"] = json!("completed");
        self.event(json!({"type":"response.output_item.done","output_index":0,"item":item}));
        if matches!(end, End::IdOnly) {
            // Passthrough gateways can send moderation metadata even after
            // output. Both the coordinator and the pinned CLI see this frame.
            self.event(
                json!({"type":"response.metadata","response_id":self.response["id"],
                "metadata":{"openai_chatgpt_moderation_metadata":{"prompt":{}}}}),
            );
        }
        self.response["status"] = json!("completed");
        self.response["usage"] = json!({"input_tokens":1,"output_tokens":1,"total_tokens":2});
        match end {
            End::Disconnected => return self.flush(),
            End::Normal => self.response["output"] = json!([item]),
            End::IdOnly => self.response = json!({"id":self.response["id"]}),
            End::MissingOutput => {
                self.response.as_object_mut().unwrap().remove("output");
            }
            End::EmptyOutput => (),
            End::DifferentOutput => {
                item["id"] = json!("msg_gateway_rewrite");
                item["content"][0]["text"] = json!("上游摘要");
                self.response["output"] = json!([item]);
            }
        }
        self.event(json!({"type":"response.completed","response":self.response}));
        self.flush();
    }
}

pub(super) fn call(socket: TcpStream, model: &str, id: &str, name: &str, args: Value) {
    call_ending(socket, model, id, name, args, End::Normal)
}

pub(super) fn call_ending(
    socket: TcpStream,
    model: &str,
    id: &str,
    name: &str,
    args: Value,
    end: End,
) {
    let mut s = Stream::new(socket, model);
    let item_id = format!("fc_{id}");
    let mut item = json!({"type":"function_call","status":"in_progress","id":item_id,
        "name":name,"arguments":"","call_id":id});
    if name == "request_user_input" {
        item["namespace"] = json!("message_user");
    }
    s.event(json!({"type":"response.output_item.added","output_index":0,"item":item}));
    item["arguments"] = json!(args.to_string());
    s.event(
        json!({"type":"response.function_call_arguments.delta","output_index":0,
        "item_id":item_id,"delta":item["arguments"]}),
    );
    s.event(
        json!({"type":"response.function_call_arguments.done","output_index":0,
        "item_id":item_id,"name":name,"arguments":item["arguments"]}),
    );
    s.finish(item, end);
}

pub(super) fn text(socket: TcpStream, text: &str) {
    split_text(socket, super::MODEL, text, "", || {}, End::Normal)
}

pub(super) fn split_text(
    socket: TcpStream,
    model: &str,
    first: &str,
    last: &str,
    on_first: impl FnOnce(),
    end: End,
) {
    let mut s = Stream::new(socket, model);
    let id = format!("msg_{}", Uuid::new_v4().simple());
    let mut item =
        json!({"type":"message","id":id,"role":"assistant","status":"in_progress","content":[]});
    let mut part = json!({"type":"output_text","text":"","annotations":[]});
    s.event(json!({"type":"response.output_item.added","output_index":0,"item":item}));
    s.event(
        json!({"type":"response.content_part.added","output_index":0,
        "content_index":0,"item_id":id,"part":part}),
    );
    let delta = |text: &str| {
        json!({"type":"response.output_text.delta","output_index":0,
        "content_index":0,"item_id":id,"delta":text})
    };
    s.event(delta(first));
    if !last.is_empty() {
        s.flush();
        on_first();
        s.event(delta(last));
    }
    part["text"] = json!(format!("{first}{last}"));
    s.event(json!({"type":"response.output_text.done","output_index":0,
        "content_index":0,"item_id":id,"text":part["text"]}));
    s.event(json!({"type":"response.content_part.done","output_index":0,
        "content_index":0,"item_id":id,"part":part}));
    item["content"] = json!([part]);
    s.finish(item, end);
}

// Additional thread context and an explicit continuation can follow a
// function_call_output. Match the call ID instead of assuming a last index.
pub(super) fn output<'a>(request: &'a Value, call_id: &str) -> &'a str {
    let items = request["input"].as_array().unwrap();
    let mut matches = items.iter().filter(|i| i["call_id"] == call_id);
    let call = matches.next().expect("missing tool call");
    assert_eq!(call["type"], "function_call");
    let item = matches.next().expect("missing tool output");
    assert_eq!(item["type"], "function_call_output");
    assert!(matches.next().is_none(), "duplicate tool call or output");
    item["output"].as_str().unwrap()
}

pub(super) fn has_message(request: &Value, role: &str, expected: &str) -> bool {
    request["input"].as_array().unwrap().iter().any(|item| {
        item["role"] == role
            && item["content"]
                .as_array()
                .is_some_and(|parts| parts.iter().any(|part| part["text"] == expected))
    })
}
