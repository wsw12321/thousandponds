//! A coordinator can only exchange text with its existing service. Neither an
//! app-server process nor an action handler is available on this path.
use super::{
    ApiKey, DEADLINE, MAX_RESULT, Protocol, Service, Turn, TurnError, bounded, contains_key,
    decode, interrupted, is_stream, parse_response, post, protocol, read_json, stream,
};
use crate::discovery;
use reqwest::{Url, blocking::Response};
use serde_json::{Value, json};
use std::collections::HashMap;
use uuid::Uuid;

// Only the host can select the task-local, fixed-instruction question path.
// It cannot run planning or review prompts on a non-delegating service.
enum Purpose<'a> {
    Delegate(&'a str),
    TaskGuidance,
}

pub(crate) fn task_guidance(
    service: &Service,
    key: &ApiKey,
    input: &str,
) -> Result<String, TurnError> {
    request(
        service,
        key,
        Purpose::TaskGuidance,
        input,
        endpoint(service)?,
    )
}

pub(crate) fn coordinate(
    service: &Service,
    key: &ApiKey,
    instructions: &str,
    input: &str,
) -> Result<String, TurnError> {
    request(
        service,
        key,
        Purpose::Delegate(instructions),
        input,
        endpoint(service)?,
    )
}

// Route only after validating the same persisted URL as in production.
#[cfg(test)]
pub(crate) fn coordinate_local(
    service: &Service,
    key: &ApiKey,
    instructions: &str,
    input: &str,
    addr: std::net::SocketAddr,
) -> Result<String, TurnError> {
    request(
        service,
        key,
        Purpose::Delegate(instructions),
        input,
        local_url(service, addr)?,
    )
}

#[cfg(test)]
pub(crate) fn task_guidance_local(
    service: &Service,
    key: &ApiKey,
    input: &str,
    addr: std::net::SocketAddr,
) -> Result<String, TurnError> {
    request(
        service,
        key,
        Purpose::TaskGuidance,
        input,
        local_url(service, addr)?,
    )
}

#[cfg(test)]
fn local_url(service: &Service, addr: std::net::SocketAddr) -> Result<Url, TurnError> {
    if !addr.ip().is_loopback() {
        return Err(protocol());
    }
    let path = endpoint(service)?;
    Url::parse(&format!("http://{addr}{}", path.path())).map_err(|_| protocol())
}

fn endpoint(service: &Service) -> Result<Url, TurnError> {
    if service.protocol == Protocol::Openai {
        let base = discovery::codex_base_url(&service.url).map_err(TurnError::Failed)?;
        Url::parse(&format!("{base}/responses")).map_err(|_| protocol())
    } else {
        Url::parse(&service.url).map_err(|_| protocol())
    }
}

fn sensitive(text: &str, key: &ApiKey) -> bool {
    // A plan is itself JSON inside the model's text. Check its decoded fields
    // too, so JSON escapes cannot smuggle a key into an assignment.
    text.contains(key.expose())
        || serde_json::from_str::<Value>(text).is_ok_and(|v| contains_key(&v, key.expose()))
}

fn request(
    service: &Service,
    key: &ApiKey,
    purpose: Purpose<'_>,
    input: &str,
    url: Url,
) -> Result<String, TurnError> {
    let instructions = match purpose {
        Purpose::TaskGuidance => crate::review::GUIDANCE,
        Purpose::Delegate(prompt) if service.allow_delegation => prompt,
        Purpose::Delegate(_) => return Err(TurnError::Failed("当前服务未授权分派".into())),
    };
    if !service.configured
        || instructions.trim().is_empty()
        || input.trim().is_empty()
        || sensitive(input, key)
        || instructions.contains(key.expose())
    {
        return Err(TurnError::Failed(
            "请检查分派授权和请求内容，不要在消息中放入凭证".into(),
        ));
    }
    let user = json!({"role":"user","content":input});
    let mut payload = json!({"model":service.model,"stream":true});
    match service.protocol {
        Protocol::Openai => {
            payload["instructions"] = json!(instructions);
            payload["input"] = json!([user]);
            payload["store"] = json!(false);
        }
        Protocol::OpenaiChat => {
            payload["messages"] = json!([{"role":"system","content":instructions}, user]);
            payload["store"] = json!(false);
        }
        Protocol::Claude => {
            payload["system"] = json!(instructions);
            payload["messages"] = json!([user]);
            payload["max_tokens"] = json!(4096);
        }
    }
    // Use a fresh local correlation id, never a gateway-supplied header,
    // response id, model text or other arbitrary data in persistent errors.
    let id = (service.protocol == Protocol::Openai).then(Uuid::new_v4);
    post(service, key, url, DEADLINE, &payload, id)
        .and_then(|response| read_reply(response, service, key))
        .map_err(|err| match id {
            Some(id) => err.map_message(|message| format!("{message}（客户端请求 ID {id}）")),
            None => err,
        })
}

fn read_reply(response: Response, service: &Service, key: &ApiKey) -> Result<String, TurnError> {
    let text = if service.protocol == Protocol::Openai {
        if is_stream(&response) {
            read_stream(response)?
        } else {
            completed(&response_json(&read_json(response)?)?, None)?
        }
    } else {
        let turn = if is_stream(&response) {
            stream::read(response, service, key, &[], &mut |_| {})?
        } else {
            parse_response(&read_json(response)?, service, key, &[])?
        };
        let Turn::Final(text) = turn else {
            return Err(unexpected_tool());
        };
        text
    };
    if !bounded(&text, MAX_RESULT, key) || sensitive(&text, key) {
        return Err(TurnError::Failed(
            "协调回复包含敏感内容、无效字符或超出长度限制".into(),
        ));
    }
    Ok(text)
}

// Only display static diagnostics. Service messages, refusal text and even
// unknown event names may contain private input or credentials.
fn response_json(bytes: &[u8]) -> Result<Value, TurnError> {
    decode(bytes).map_err(|err| match err {
        TurnError::Failed(_) => {
            TurnError::Failed("Responses 返回的 JSON 无效，请检查服务协议和流式响应格式".into())
        }
        interrupted => interrupted,
    })
}

fn refused() -> TurnError {
    TurnError::Failed("Responses 服务拒绝回答或过滤了内容，请检查请求和服务限制".into())
}

fn incomplete(response: &Value) -> TurnError {
    match response["incomplete_details"]["reason"].as_str() {
        Some("content_filter") => refused(),
        Some("max_output_tokens") => {
            TurnError::Failed("Responses 输出达到上限，回答被截断，请检查输出长度和思考预算".into())
        }
        _ => TurnError::Failed("Responses 未确认回答已完成，已停止本轮协调".into()),
    }
}

fn failed() -> TurnError {
    TurnError::Failed("Responses 服务报告生成失败，请检查模型和服务状态".into())
}

fn conflict() -> TurnError {
    TurnError::Failed("Responses 前后返回的结果不一致，已停止本轮协调".into())
}

fn unexpected_tool() -> TurnError {
    TurnError::Failed("本轮只允许文本回复，模型却返回了工具调用，已停止协调".into())
}

fn invalid_item() -> TurnError {
    TurnError::Failed("Responses 输出项的类型、角色或正文格式不符合要求".into())
}

fn has_call(value: &Value) -> bool {
    !value["function_call"].is_null()
        || (!value["tool_calls"].is_null()
            && !value["tool_calls"].as_array().is_some_and(Vec::is_empty))
}

fn check_failure(response: &Value) -> Result<(), TurnError> {
    if has_call(response) {
        return Err(unexpected_tool());
    }
    if !response["error"].is_null() || response["status"] == "failed" {
        return Err(failed());
    }
    if matches!(
        response["status"].as_str(),
        Some("cancelled" | "canceled" | "incomplete")
    ) || !response["incomplete_details"].is_null()
    {
        return Err(incomplete(response));
    }
    Ok(())
}

fn check_item(item: &Value) -> Result<(), TurnError> {
    check_failure(item)?;
    if item["type"].as_str().is_some_and(|t| t.ends_with("_call")) {
        return Err(unexpected_tool());
    }
    if item["content"]
        .as_array()
        .is_some_and(|parts| parts.iter().any(|p| p["type"] == "refusal"))
    {
        return Err(refused());
    }
    if !matches!(item["type"].as_str(), Some("reasoning" | "message"))
        || (!item["phase"].is_null()
            && item["phase"] != "commentary"
            && item["phase"] != "final_answer")
        || (!item["role"].is_null() && item["role"] != "assistant")
    {
        return Err(invalid_item());
    }
    Ok(())
}

fn append(item: &Value, text: &mut Option<String>) -> Result<(), TurnError> {
    check_item(item)?;
    if item["type"] == "reasoning" {
        if !item["status"].is_null() && item["status"] != "completed" {
            return Err(incomplete(item));
        }
        return Ok(());
    }
    if item["role"] != "assistant" {
        return Err(invalid_item());
    }
    if item.get("status").is_some_and(|s| s != "completed") {
        return Err(incomplete(item));
    }
    // Distinguish a commentary-only message list from a missing output list.
    // A gateway dropping phase in the final envelope must not promote a draft.
    let text = text.get_or_insert_with(String::new);
    if item["phase"] == "commentary" {
        return Ok(());
    }
    // Parts may form a single message. Never assemble a valid decision
    // (including a project review) from two different partial messages.
    if !text.is_empty() {
        return Err(conflict());
    }
    for part in item["content"].as_array().ok_or_else(invalid_item)? {
        if part["type"] != "output_text" {
            return Err(invalid_item());
        }
        text.push_str(part["text"].as_str().ok_or_else(invalid_item)?);
        if text.len() > 4 * MAX_RESULT {
            return Err(TurnError::Failed("Responses 最终回答超出长度限制".into()));
        }
    }
    Ok(())
}

fn completed(response: &Value, done: Option<String>) -> Result<String, TurnError> {
    check_failure(response)?;
    // Codex 0.178.0 also consumes response.completed with just a response ID.
    // Only a preceding complete assistant message can supply the text here.
    // Non-streaming JSON and streams without that item still require status.
    let compact = response.get("status").is_none()
        && response["id"]
            .as_str()
            .is_some_and(|id| !id.trim().is_empty())
        && done.as_ref().is_some_and(|s| !s.trim().is_empty());
    if (!compact && response["status"] != "completed")
        || (!response["end_turn"].is_null() && response["end_turn"] != true)
    {
        return Err(incomplete(response));
    }
    let mut text = None;
    if let Some(output) = response.get("output") {
        for item in output.as_array().ok_or_else(invalid_item)? {
            append(item, &mut text)?;
        }
    }
    // Some gateways omit the output in the final envelope. Never act on
    // conflicting assignments or on deltas without completed message items.
    if let (Some(first), Some(last)) = (&done, &text)
        && first != last
    {
        return Err(conflict());
    }
    done.or(text)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            TurnError::Failed(
                "Responses 没有返回最终回答正文，请检查模型是否只返回了思考内容".into(),
            )
        })
}

fn message_key(event: &Value) -> (Option<u64>, Option<String>) {
    (
        event["output_index"].as_u64(),
        event["item"]["id"].as_str().map(str::to_owned),
    )
}

fn read_stream(response: impl std::io::Read) -> Result<String, TurnError> {
    let mut done = None;
    let mut response_id = None;
    let mut pending = HashMap::new();
    for frame in stream::events(response) {
        let frame = frame?;
        if frame.trim() == "[DONE]" {
            return Err(TurnError::Failed(
                "Responses 事件流缺少 response.completed，无法确认最终结果".into(),
            ));
        }
        let event = response_json(frame.as_bytes())?;
        check_failure(&event)?;
        check_failure(&event["response"])?;
        // Codex metadata can precede response.created or arrive after the
        // final item. It names the response at the event level. Neither the
        // SSE id nor an item id is a response identifier.
        for id in [event.get("response_id"), event["response"].get("id")]
            .into_iter()
            .flatten()
        {
            let id = id
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(conflict)?;
            if response_id.get_or_insert_with(|| id.to_owned()) != id {
                return Err(conflict());
            }
        }
        let item = &event["item"];
        match event["type"].as_str() {
            Some("response.output_item.added") => {
                check_item(item)?;
                if item["type"] == "message"
                    && pending
                        .insert(message_key(&event), item["phase"] == "commentary")
                        .is_some()
                {
                    return Err(conflict());
                }
            }
            Some("response.output_item.done") => {
                if item["type"] == "message"
                    && pending.remove(&message_key(&event)) == Some(true)
                    && item["phase"] != "commentary"
                {
                    return Err(conflict());
                }
                append(item, &mut done)?;
            }
            Some("response.completed") => {
                // A full final envelope can supply a single message without
                // its done event. Never use an earlier decision while a
                // second message is unfinished, even with explicit status.
                if !pending.is_empty()
                    && (pending.len() > 1
                        || done.is_some()
                        || event["response"].get("status").is_none()
                        || pending.values().any(|&draft| draft))
                {
                    return Err(conflict());
                }
                return completed(&event["response"], done);
            }
            Some("response.incomplete") => return Err(incomplete(&event["response"])),
            Some("response.failed" | "error") => return Err(failed()),
            Some("response.cancelled" | "response.canceled") => {
                return Err(incomplete(&event["response"]));
            }
            Some("response.refusal.delta" | "response.refusal.done") => return Err(refused()),
            Some(
                "response.function_call_arguments.delta"
                | "response.function_call_arguments.done"
                | "response.custom_tool_call_input.delta"
                | "response.custom_tool_call_input.done",
            ) => return Err(unexpected_tool()),
            Some("response.content_part.added" | "response.content_part.done")
                if event["part"]["type"] == "refusal" =>
            {
                return Err(refused());
            }
            // Only these out-of-band Codex/gateway notifications are inert.
            // Their contents cannot provide an item, text or a terminal state.
            Some(
                "response.metadata"
                | "codex.response.metadata"
                | "codex.rate_limits"
                | "responsesapi.websocket_timing"
                | "keepalive",
            ) if item.is_null()
                && event["response"].is_null()
                && event["part"].is_null()
                && event["output"].is_null() =>
            {
                continue;
            }
            Some(
                "response.created"
                | "response.in_progress"
                | "response.queued"
                | "response.content_part.added"
                | "response.content_part.done"
                | "response.output_text.delta"
                | "response.output_text.done"
                | "response.output_text.annotation.added"
                | "response.reasoning_text.delta"
                | "response.reasoning_text.done"
                | "response.reasoning_summary_text.delta"
                | "response.reasoning_summary_text.done"
                | "response.reasoning_summary_part.added"
                | "response.reasoning_summary_part.done",
            ) => (),
            _ => {
                return Err(TurnError::Failed(
                    "Responses 事件流包含无法识别的事件，已停止协调，请核对供应商的流式协议".into(),
                ));
            }
        }
    }
    Err(interrupted())
}
