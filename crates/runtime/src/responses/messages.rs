//! Translate message-based APIs at the HTTP boundary. All protocols use the
//! same call IDs, action checks and redacted function_call history in storage.
use super::{ApiKey, Args, Block, INSTRUCTIONS, Item, TurnError, bounded, decode, protocol};
use serde::Deserialize;
use serde_json::{Value, json};
use thousandponds_core::{MAX_RESULT, Protocol, Service};

pub(super) fn request(
    service: &Service,
    input: &[Value],
    tools: Vec<Value>,
) -> Result<Value, TurnError> {
    let claude = service.protocol == Protocol::Claude;
    let mut messages = Vec::with_capacity(input.len() + 1);
    if !claude {
        messages.push(json!({"role":"system","content":INSTRUCTIONS}));
    }
    for item in input {
        let field = |name: &str| item[name].as_str().ok_or_else(protocol);
        messages.push(match item.get("type").and_then(Value::as_str) {
            Some("function_call") => {
                let id = field("call_id")?;
                let name = field("name")?;
                let arguments = field("arguments")?;
                if claude {
                    let args: Args = serde_json::from_str(arguments).map_err(|_| protocol())?;
                    json!({"role":"assistant","content":[
                        {"type":"tool_use","id":id,"name":name,"input":args}
                    ]})
                } else {
                    json!({"role":"assistant","tool_calls":[
                        {"type":"function","id":id,"function":{"name":name,"arguments":arguments}}
                    ]})
                }
            }
            Some("function_call_output") => {
                let id = field("call_id")?;
                let output = field("output")?;
                if claude {
                    json!({"role":"user","content":[
                        {"type":"tool_result","tool_use_id":id,"content":output}
                    ]})
                } else {
                    json!({"role":"tool","tool_call_id":id,"content":output})
                }
            }
            None if matches!(field("role")?, "user" | "assistant") => {
                json!({"role":item["role"],"content":field("content")?})
            }
            _ => return Err(protocol()),
        });
    }
    let mut body = json!({"model":service.model,"messages":messages,"tools":tools,"stream":false});
    if claude {
        body["system"] = json!(INSTRUCTIONS);
        body["max_tokens"] = json!(4096);
        body["tool_choice"] = json!({"type":"auto","disable_parallel_tool_use":true});
    } else {
        body["parallel_tool_calls"] = json!(false);
        body["store"] = json!(false);
    }
    Ok(body)
}

fn answer(text: String) -> Item {
    Item::Message {
        id: None,
        status: None,
        role: "assistant".into(),
        phase: None,
        content: vec![Block::OutputText { text }],
    }
}

fn call(call_id: String, name: String, arguments: String) -> Item {
    Item::FunctionCall {
        id: None,
        status: None,
        call_id,
        name,
        arguments,
    }
}

#[derive(Deserialize)]
struct ChatResponse {
    choices: [Choice; 1],
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Choice {
    finish_reason: String,
    message: ChatMessage,
}

#[derive(Deserialize)]
struct ChatMessage {
    role: String,
    content: Option<String>,
    refusal: Option<String>,
    function_call: Option<Value>,
    tool_calls: Option<Vec<ChatCall>>,
}

#[derive(Deserialize)]
struct ChatCall {
    id: String,
    r#type: String,
    function: ChatFunction,
}

#[derive(Deserialize)]
struct ChatFunction {
    name: String,
    arguments: String,
}

pub(super) fn chat_response(bytes: &[u8], key: &ApiKey) -> Result<Item, TurnError> {
    let reply: ChatResponse = decode(bytes)?;
    let [
        Choice {
            finish_reason,
            message,
        },
    ] = reply.choices;
    if reply.error.is_some()
        || message.role != "assistant"
        || message.refusal.is_some()
        || message.function_call.is_some()
    {
        return Err(protocol());
    }
    let mut calls = message.tool_calls.unwrap_or_default();
    match finish_reason.as_str() {
        "stop" if calls.is_empty() => Ok(answer(message.content.ok_or_else(protocol)?)),
        "tool_calls" if calls.len() == 1 => {
            let tool = calls.pop().ok_or_else(protocol)?;
            if tool.r#type != "function"
                || message
                    .content
                    .is_some_and(|text| !text.is_empty() && !bounded(&text, MAX_RESULT, key))
            {
                return Err(protocol());
            }
            Ok(call(tool.id, tool.function.name, tool.function.arguments))
        }
        _ => Err(protocol()),
    }
}

#[derive(Deserialize)]
struct ClaudeResponse {
    r#type: String,
    role: String,
    stop_reason: String,
    content: Vec<ClaudeBlock>,
    error: Option<Value>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ClaudeBlock {
    Text {
        text: String,
    },
    // Deserialize directly to the typed argument set to reject duplicate keys.
    ToolUse {
        id: String,
        name: String,
        input: Args,
    },
}

pub(super) fn claude_response(bytes: &[u8], key: &ApiKey) -> Result<Item, TurnError> {
    let reply: ClaudeResponse = decode(bytes)?;
    if reply.error.is_some() || reply.r#type != "message" || reply.role != "assistant" {
        return Err(protocol());
    }
    let mut text = String::new();
    let mut tool = None;
    for block in reply.content {
        if tool.is_some() {
            return Err(protocol());
        }
        match block {
            ClaudeBlock::Text { text: part } => text.push_str(&part),
            ClaudeBlock::ToolUse { id, name, input } => {
                let arguments = serde_json::to_string(&input).map_err(|_| protocol())?;
                tool = Some(call(id, name, arguments));
            }
        }
    }
    match (reply.stop_reason.as_str(), tool) {
        ("end_turn", None) => Ok(answer(text)),
        // A text preamble is optional. Only the validated tool call is replayed.
        ("tool_use", Some(call)) if text.is_empty() || bounded(&text, MAX_RESULT, key) => Ok(call),
        _ => Err(protocol()),
    }
}
