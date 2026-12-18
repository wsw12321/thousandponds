//! Assemble streamed deltas into the same wire format as a JSON response.
//! Only text reaches the live display. The normal parser validates complete
//! arguments, permissions and stop reasons before the caller can act.
use super::super::{Args, TurnError, decode, interrupted, protocol};
use serde::Deserialize;
use serde_json::{Value, json};
use thousandponds_core::Protocol;

type Events<'a> = dyn Iterator<Item = Result<String, TurnError>> + 'a;
type Text<'a> = dyn FnMut(&str) -> Result<(), TurnError> + 'a;

pub(super) fn read(
    kind: Protocol,
    events: &mut impl Iterator<Item = Result<String, TurnError>>,
    text: &mut Text<'_>,
) -> Result<Vec<u8>, TurnError> {
    let response = match kind {
        Protocol::OpenaiChat => chat(events, text)?,
        Protocol::Claude => claude(events, text)?,
        Protocol::Openai => return Err(protocol()),
    };
    serde_json::to_vec(&response).map_err(|_| protocol())
}

#[derive(Deserialize)]
struct Chunk {
    choices: Vec<Choice>,
    error: Option<Value>,
    usage: Option<Value>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    index: usize,
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct Delta {
    role: Option<String>,
    content: Option<String>,
    tool_calls: Option<Vec<Call>>,
    function_call: Option<Value>,
    refusal: Option<Value>,
}

#[derive(Deserialize)]
struct Call {
    index: usize,
    id: Option<String>,
    r#type: Option<String>,
    function: Function,
}

#[derive(Deserialize)]
struct Function {
    name: Option<String>,
    arguments: Option<String>,
}

fn chat(events: &mut Events<'_>, text: &mut Text<'_>) -> Result<Value, TurnError> {
    let mut content = String::new();
    let mut tool: Option<Call> = None;
    let mut args = String::new();
    let mut stop = None;
    for data in events {
        let data = data?;
        if data.trim() == "[DONE]" {
            let reason = stop.ok_or_else(interrupted)?;
            let calls = tool.map(|c| {
                json!([{"type":"function","id":c.id,
                "function":{"name":c.function.name,"arguments":args}}])
            });
            return Ok(json!({"choices":[{"finish_reason":reason,"message":{
                "role":"assistant","content":content,"tool_calls":calls
            }}]}));
        }
        let Chunk {
            choices,
            error,
            usage,
        } = decode(data.as_bytes())?;
        if error.is_some() {
            return Err(protocol());
        }
        // Some gateways send a separate usage-only chunk just before [DONE].
        if choices.is_empty() && usage.is_some() {
            continue;
        }
        let [choice]: [Choice; 1] = choices.try_into().map_err(|_| protocol())?;
        let delta = choice.delta;
        if stop.is_some()
            || choice.index != 0
            || delta.role.as_deref().is_some_and(|s| s != "assistant")
            || delta.refusal.is_some()
            || delta.function_call.is_some()
        {
            return Err(protocol());
        }
        if let Some(part) = delta.content.filter(|s| !s.is_empty()) {
            text(&part)?;
            content.push_str(&part);
        }
        for call in delta.tool_calls.unwrap_or_default() {
            if call.index != 0 || call.r#type.as_deref().is_some_and(|s| s != "function") {
                return Err(protocol());
            }
            args.push_str(call.function.arguments.as_deref().unwrap_or_default());
            if let Some(first) = &tool {
                // Compatible gateways may repeat the same metadata on every
                // fragment or send empty placeholders. Never switch calls.
                let changed = |part: &Option<String>, original: &Option<String>| {
                    part.as_ref().is_some_and(|s| !s.is_empty()) && part != original
                };
                if changed(&call.id, &first.id)
                    || changed(&call.function.name, &first.function.name)
                {
                    return Err(protocol());
                }
            } else {
                if call.r#type.is_none() || call.id.is_none() || call.function.name.is_none() {
                    return Err(protocol());
                }
                tool = Some(call);
            }
        }
        stop = choice.finish_reason;
    }
    Err(interrupted())
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    Ping,
    MessageStart { message: Value },
    ContentBlockStart { index: usize, content_block: Block },
    ContentBlockDelta { index: usize, delta: Part },
    ContentBlockStop { index: usize },
    MessageDelta { delta: Value },
    MessageStop,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Block {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Args,
    },
    Thinking,
    RedactedThinking,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Part {
    #[serde(rename = "text_delta")]
    Text { text: String },
    #[serde(rename = "input_json_delta")]
    InputJson { partial_json: String },
    #[serde(rename = "thinking_delta")]
    Thinking,
    #[serde(rename = "signature_delta")]
    Signature,
}

fn claude(events: &mut Events<'_>, text: &mut Text<'_>) -> Result<Value, TurnError> {
    let mut started = false;
    let mut index = 0;
    let mut open = None;
    let mut args = String::new();
    let mut content = Vec::new();
    let mut stop = None;
    let mut has_tool = false;
    for data in events {
        let frame: Event = decode(data?.as_bytes())?;
        match frame {
            Event::Ping => (),
            Event::MessageStart { message }
                if !started
                    && message["type"] == "message"
                    && message["role"] == "assistant"
                    && message["content"].as_array().is_some_and(Vec::is_empty) =>
            {
                started = true
            }
            Event::ContentBlockStart {
                index: i,
                content_block,
            } if started && i == index && open.is_none() && stop.is_none() && !has_tool => {
                if let Block::Text { text: initial } = &content_block
                    && !initial.is_empty()
                {
                    text(initial)?;
                }
                open = Some(content_block);
            }
            Event::ContentBlockDelta { index: i, delta } if i == index => {
                match (open.as_mut(), delta) {
                    (Some(Block::Text { text: body }), Part::Text { text: part }) => {
                        text(&part)?;
                        body.push_str(&part);
                    }
                    (
                        Some(Block::ToolUse {
                            input: Args::Empty {},
                            ..
                        }),
                        Part::InputJson { partial_json },
                    ) => {
                        args.push_str(&partial_json);
                    }
                    (Some(Block::Thinking), Part::Thinking | Part::Signature) => (),
                    _ => return Err(protocol()),
                }
            }
            Event::ContentBlockStop { index: i } if i == index => {
                index += 1;
                match open.take().ok_or_else(protocol)? {
                    Block::Text { text } => content.push(json!({"type":"text","text":text})),
                    Block::ToolUse {
                        id,
                        name,
                        mut input,
                    } => {
                        if !args.is_empty() {
                            // Decode before converting to Value so duplicate keys fail.
                            input = decode(args.as_bytes())?;
                        }
                        content.push(json!({"type":"tool_use","id":id,"name":name,"input":input}));
                        has_tool = true;
                    }
                    Block::Thinking | Block::RedactedThinking => (),
                }
            }
            Event::MessageDelta { delta } if started && open.is_none() && stop.is_none() => {
                stop = Some(
                    delta["stop_reason"]
                        .as_str()
                        .ok_or_else(protocol)?
                        .to_owned(),
                );
            }
            Event::MessageStop if stop.is_some() => {
                return Ok(
                    json!({"type":"message","role":"assistant","stop_reason":stop,"content":content}),
                );
            }
            _ => return Err(protocol()),
        }
    }
    Err(interrupted())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Protocol::{Claude, OpenaiChat};

    fn collect(kind: Protocol, frames: &[&str]) -> Result<(String, Value), TurnError> {
        let mut live = String::new();
        let mut events = frames.iter().map(|s| Ok((*s).to_owned()));
        let result = read(kind, &mut events, &mut |delta| {
            live.push_str(delta);
            Ok(())
        })?;
        Ok((live, decode(&result)?))
    }

    #[test]
    fn chat_joins_raw_arguments_and_displays_only_content() {
        let frames = [
            r#"{"choices":[{"delta":{"role":"assistant","reasoning_content":"private"}}]}"#,
            r#"{"choices":[{"delta":{"content":"查询"}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","type":"function","function":{"name":"search_memory","arguments":"{\"query\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"茶\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            r#"{"choices":[],"usage":{"completion_tokens":5}}"#,
            "[DONE]",
        ];
        let (live, value) = collect(OpenaiChat, &frames).unwrap();
        assert_eq!(live, "查询");
        let call = &value["choices"][0]["message"]["tool_calls"][0];
        assert_eq!(call["id"], "a");
        assert_eq!(call["function"]["arguments"], r#"{"query":"茶"}"#);
        assert!(matches!(
            collect(OpenaiChat, &frames[..5]),
            Err(TurnError::Interrupted(_))
        ));
        let mut bad = frames;
        bad[3] = bad[2];
        assert!(collect(OpenaiChat, &bad).is_err());
    }

    #[test]
    fn chat_allows_repeated_metadata_but_rejects_changes_between_fragments() {
        let start = r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","type":"function","function":{"name":"list_children","arguments":"{"}}]}}]}"#;
        for (id, name, valid) in [
            ("a", "list_children", true),
            ("", "", true),
            ("b", "list_children", false),
            ("a", "search_memory", false),
        ] {
            let end =
                json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":id,"type":"function",
                "function":{"name":name,"arguments":"}"}}]},"finish_reason":"tool_calls"}]})
                .to_string();
            let result = collect(OpenaiChat, &[start, &end, "[DONE]"]);
            assert_eq!(result.is_ok(), valid);
            if let Ok((_, v)) = result {
                let tool = &v["choices"][0]["message"]["tool_calls"][0];
                assert_eq!(tool["id"], "a");
                assert_eq!(tool["function"]["name"], "list_children");
                assert_eq!(tool["function"]["arguments"], "{}");
            }
        }
    }

    #[test]
    fn claude_requires_ordered_blocks_and_complete_tool_input() {
        let mut frames = [
            r#"{"type":"message_start","message":{"type":"message","role":"assistant","content":[]}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"private"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"查询"}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"a","name":"search_memory","input":{}}}"#,
            r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"query\":"}}"#,
            r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"茶\"}"}}"#,
            r#"{"type":"content_block_stop","index":2}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
            r#"{"type":"message_stop"}"#,
        ];
        let (live, value) = collect(Claude, &frames).unwrap();
        assert_eq!(live, "查询");
        assert_eq!(value["content"][1]["input"], json!({"query":"茶"}));
        assert!(matches!(
            collect(Claude, &frames[..12]),
            Err(TurnError::Interrupted(_))
        ));
        frames[9] = r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"茶\",\"query\":\"A\"}"}}"#;
        assert!(collect(Claude, &frames).is_err());
        frames[9] = frames[3];
        assert!(collect(Claude, &frames).is_err());
    }
}
