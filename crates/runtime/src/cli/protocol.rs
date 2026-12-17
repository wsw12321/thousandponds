//! Three narrow wire contracts. Never relay an arbitrary upstream event to an agent.
use super::{
    Backend,
    CliError::{Policy, Protocol},
    Grant, Result,
};
use serde_json::{Value, json};

fn array(v: &Value) -> Result<&[Value]> {
    v.as_array().map(Vec::as_slice).ok_or(Protocol)
}

fn field<'a>(v: &'a Value, name: &str) -> Result<&'a str> {
    v[name]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Protocol)
}

fn only_text<'a>(value: &'a Value, kind: &str) -> Result<&'a str> {
    let [block] = array(value)? else {
        return Err(Policy);
    };
    if block["type"] != kind {
        return Err(Policy);
    }
    field(block, "text")
}

fn empty(v: &Value) -> bool {
    v.as_array().is_some_and(Vec::is_empty)
}

/// Keep the CLI's textual instructions, discard host identifiers and all executable extensions.
pub(super) fn upstream(
    backend: Backend,
    model: &str,
    prompt: &str,
    body: Value,
    root: &str,
) -> Result<Value> {
    if body["model"] != model || body["stream"] != true {
        return Err(Policy);
    }
    let tools = &body["tools"];
    let mut instructions = Vec::new();
    let clean = |s: &str| s.replace(root, "<private>");
    let mut messages = if backend == Backend::Codex {
        if !empty(tools) {
            let [ns] = array(tools)? else {
                return Err(Policy);
            };
            let [item] = array(&ns["tools"])? else {
                return Err(Policy);
            };
            if ns["type"] != "namespace"
                || ns["name"] != "message_user"
                || item["type"] != "function"
                || item["name"] != "request_user_input"
            {
                return Err(Policy);
            }
        }
        array(&body["input"])?
    } else {
        if !(tools.is_null() || empty(tools)) {
            return Err(Policy);
        }
        array(&body["messages"])?
    };
    let last = messages.last().ok_or(Protocol)?;
    if last["role"] != "user" {
        return Err(Policy);
    }
    let user = match backend {
        Backend::Codex => only_text(&last["content"], "input_text")?,
        Backend::Claude => only_text(&last["content"], "text")?,
        Backend::Opencode => field(last, "content")?,
        _ => return Err(Policy),
    };
    if user != prompt {
        return Err(Policy);
    }
    messages = &messages[..messages.len() - 1];
    for m in messages {
        match (backend, field(m, "role")?) {
            (Backend::Codex, "developer" | "system") => {
                for b in array(&m["content"])? {
                    if b["type"] != "input_text" {
                        return Err(Policy);
                    }
                    instructions.push(clean(field(b, "text")?));
                }
            }
            (Backend::Codex, "user")
                if only_text(&m["content"], "input_text")?.starts_with("<environment_context>") => {
            }
            (Backend::Opencode, "system" | "developer") => {
                instructions.push(clean(field(m, "content")?))
            }
            _ => return Err(Policy),
        }
    }
    let mut question = vec![json!({"role":"user","content":user})];
    Ok(match backend {
        Backend::Codex => {
            json!({"model":model,"input":question,"instructions":instructions.join("\n\n"),
            "store":false,"stream":false,"max_output_tokens":4096,"parallel_tool_calls":false,"tools":[]})
        }
        Backend::Claude => {
            for block in array(&body["system"])? {
                if block["type"] != "text" {
                    return Err(Policy);
                }
                instructions.push(clean(field(block, "text")?));
            }
            json!({"model":model,"system":instructions.join("\n\n"),"messages":question,
                "stream":false,"max_tokens":4096})
        }
        Backend::Opencode => {
            if !instructions.is_empty() {
                question.insert(
                    0,
                    json!({"role":"system","content":instructions.join("\n\n")}),
                );
            }
            json!({"model":model,"messages":question,"stream":false,"store":false,
                "max_completion_tokens":4096})
        }
        _ => return Err(Policy),
    })
}

pub(super) struct Reply {
    pub text: String,
    pub stream: String,
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap_or_default()
            )
        })
        .collect()
}

/// Convert a *complete* non-streaming response to the local CLI's SSE transport.
/// Do not forward any provider-supplied tool objects, metadata, URLs or diagnostic bodies.
pub(super) fn reply(grant: &Grant, token: &str, data: Value) -> Result<Reply> {
    let model = &grant.model;
    if data["model"] != *model
        || !data["error"].is_null()
        || !data["tool_calls"].is_null()
        || !data["function_call"].is_null()
    {
        return Err(Policy);
    }
    let id = field(&data, "id")?;
    if !super::valid_model(id) {
        return Err(Protocol);
    }
    let usage = &data["usage"];
    let count = |name: &str| {
        usage[name]
            .as_u64()
            .filter(|n| *n <= 1_000_000_000)
            .ok_or(Protocol)
    };
    let chat = grant.backend == Backend::Opencode;
    let input = count(if chat {
        "prompt_tokens"
    } else {
        "input_tokens"
    })?;
    let output = count(if chat {
        "completion_tokens"
    } else {
        "output_tokens"
    })?;
    if output == 0 || (grant.backend != Backend::Claude && count("total_tokens")? != input + output)
    {
        return Err(Protocol);
    }
    // Keep token counts only. Other nested provider metadata must not reach the CLI.
    let usage = if chat {
        json!({"prompt_tokens":input,"completion_tokens":output,"total_tokens":input+output})
    } else {
        json!({"input_tokens":input,"output_tokens":output,"total_tokens":input+output})
    };
    let (text, stream) = match grant.backend {
        Backend::Codex => {
            if data["status"] != "completed"
                || data["object"] != "response"
                || !data["incomplete_details"].is_null()
            {
                return Err(Protocol);
            }
            let mut message = None;
            for item in array(&data["output"])? {
                match field(item, "type")? {
                    "reasoning" => continue,
                    "message"
                        if message.is_none()
                            && item["role"] == "assistant"
                            && item["status"] == "completed" =>
                    {
                        message = Some(item)
                    }
                    _ => return Err(Policy),
                }
            }
            let message = message.ok_or(Protocol)?;
            let text = only_text(&message["content"], "output_text")?;
            let message_id = field(message, "id")?;
            if !super::valid_model(message_id) {
                return Err(Protocol);
            }
            let item = json!({"type":"message","id":message_id,"status":"completed","role":"assistant",
                "content":[{"type":"output_text","text":text,"annotations":[]}]});
            let created = data["created_at"].as_u64().ok_or(Protocol)?;
            let stream = sse(&[
                json!({"type":"response.created","response":{"id":id,"object":"response","created_at":created,
                    "model":model,"output":[],"status":"in_progress"}}),
                json!({"type":"response.output_item.done","output_index":0,"item":item}),
                json!({"type":"response.completed","response":{"id":id,"object":"response","created_at":created,
                    "model":model,"output":[item],"status":"completed","usage":usage}}),
            ]);
            (text, stream)
        }
        Backend::Claude => {
            if data["type"] != "message"
                || data["role"] != "assistant"
                || data["stop_reason"] != "end_turn"
            {
                return Err(Policy);
            }
            let text = only_text(&data["content"], "text")?;
            let stream = sse(&[
                json!({"type":"message_start","message":{"type":"message","role":"assistant","id":id,
                    "content":[],"model":model,"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":input}}}),
                json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
                json!({"type":"content_block_stop","index":0}),
                json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},
                    "usage":{"output_tokens":output}}),
                json!({"type":"message_stop"}),
            ]);
            (text, stream)
        }
        Backend::Opencode => {
            let [choice] = array(&data["choices"])? else {
                return Err(Protocol);
            };
            let message = &choice["message"];
            if data["object"] != "chat.completion"
                || choice["finish_reason"] != "stop"
                || message["role"] != "assistant"
                || !message["tool_calls"].is_null()
                || !message["function_call"].is_null()
                || !message["refusal"].is_null()
            {
                return Err(Policy);
            }
            let text = field(message, "content")?;
            let created = data["created"].as_u64().ok_or(Protocol)?;
            let chunk = |delta: Value, reason: Value| {
                json!({"object":"chat.completion.chunk","model":model,"created":created,"id":id,
                "choices":[{"index":0,"delta":delta,"finish_reason":reason}]})
            };
            let first = chunk(json!({"role":"assistant","content":text}), Value::Null);
            let mut end = chunk(json!({}), json!("stop"));
            end["usage"] = usage.clone();
            (
                text,
                format!("data: {first}\n\ndata: {end}\n\ndata: [DONE]\n\n"),
            )
        }
        _ => return Err(Policy),
    };
    if text.len() > 65_536
        || text.contains('\0')
        || stream.contains(grant.key.as_str())
        || stream.contains(token)
        || text.contains(grant.key.as_str())
    {
        return Err(Policy);
    }
    Ok(Reply {
        text: text.into(),
        stream,
    })
}

/// The child must independently finish the same turn. No partial text is published.
pub(super) fn confirm(backend: Backend, model: &str, stdout: &[u8], answer: &str) -> Result<()> {
    let Some(bytes) = stdout.strip_suffix(b"\n") else {
        return Err(Protocol);
    };
    let events = bytes
        .split(|b| *b == b'\n')
        .map(|line| serde_json::from_slice::<Value>(line).map_err(|_| Protocol))
        .collect::<Result<Vec<_>>>()?;
    let first = events.first().ok_or(Protocol)?;
    match backend {
        Backend::Codex => {
            uuid::Uuid::parse_str(field(first, "thread_id")?).map_err(|_| Protocol)?;
            let mut step = 0;
            for e in &events {
                match (step, field(e, "type")?) {
                    (0, "thread.started") => step = 1,
                    (1 | 2, "item.completed")
                        if e["item"]["type"] == "error" && e["item"]["severity"] == "warning" => {}
                    (1, "turn.started") => step = 2,
                    (2, "item.completed")
                        if e["item"]["type"] == "agent_message" && e["item"]["text"] == answer =>
                    {
                        step = 3
                    }
                    (3, "turn.completed") if e["usage"]["output_tokens"].is_u64() => step = 4,
                    _ => return Err(Policy),
                }
            }
            if step != 4 {
                return Err(Protocol);
            }
        }
        Backend::Claude => {
            let id = field(first, "session_id")?;
            uuid::Uuid::parse_str(id).map_err(|_| Protocol)?;
            let mut step = 0;
            for e in &events {
                if e["session_id"] != id {
                    return Err(Policy);
                }
                match (step, field(e, "type")?) {
                    (_, "system")
                        if matches!(e["subtype"].as_str(), Some("status" | "ui_invalidate")) => {}
                    (0, "system")
                        if e["subtype"] == "init"
                            && e["model"] == model
                            && e["sandbox_enabled"] == true
                            && e["permissionMode"] == "dontAsk"
                            && e["apiKeySource"] == "ANTHROPIC_API_KEY"
                            && [
                                "tools",
                                "mcp_servers",
                                "skills",
                                "slash_commands",
                                "additional_directories",
                            ]
                            .iter()
                            .all(|&k| empty(&e[k])) =>
                    {
                        step = 1
                    }
                    (1, "assistant") if only_text(&e["message"]["content"], "text")? == answer => {
                        step = 2
                    }
                    (2, "result")
                        if e["subtype"] == "success"
                            && e["is_error"] == false
                            && e["terminal_reason"] == "completed"
                            && e["stop_reason"] == "end_turn"
                            && e["num_turns"] == 1
                            && empty(&e["permission_denials"])
                            && e["result"] == answer =>
                    {
                        step = 3
                    }
                    _ => return Err(Policy),
                }
            }
            if step != 3 {
                return Err(Protocol);
            }
        }
        Backend::Opencode => {
            let [start, body, stop] = events.as_slice() else {
                return Err(Policy);
            };
            let id = field(start, "sessionID")?;
            let mid = field(&start["part"], "messageID")?;
            if !id.starts_with("ses_")
                || start["type"] != "step_start"
                || body["type"] != "text"
                || body["part"]["text"] != answer
                || stop["type"] != "step_finish"
                || stop["part"]["reason"] != "stop"
                || events.iter().any(|e| {
                    e["sessionID"] != id
                        || e["part"]["sessionID"] != id
                        || e["part"]["messageID"] != mid
                })
            {
                return Err(Policy);
            }
        }
        _ => return Err(Policy),
    }
    Ok(())
}
