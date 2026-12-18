//! A coordinator can only exchange text with its existing service. Neither an
//! app-server process nor an action handler is available on this path.
use super::{
    ApiKey, DEADLINE, MAX_RESULT, Protocol, Service, Turn, TurnError, bounded, contains_key,
    decode, interrupted, is_stream, parse_response, post, protocol, read_json, stream,
};
use crate::discovery;
use reqwest::Url;
use serde_json::{Value, json};

pub(crate) fn coordinate(
    service: &Service,
    key: &ApiKey,
    instructions: &str,
    input: &str,
) -> Result<String, TurnError> {
    request(service, key, instructions, input, endpoint(service)?)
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
    if !addr.ip().is_loopback() {
        return Err(protocol());
    }
    let path = endpoint(service)?;
    let url = Url::parse(&format!("http://{addr}{}", path.path())).map_err(|_| protocol())?;
    request(service, key, instructions, input, url)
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
    instructions: &str,
    input: &str,
    url: Url,
) -> Result<String, TurnError> {
    if !service.configured
        || !service.allow_delegation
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
    let response = post(service, key, url, DEADLINE, &payload)?;
    let text = if service.protocol == Protocol::Openai {
        if is_stream(&response) {
            read_stream(response)?
        } else {
            completed(&decode(&read_json(response)?)?, None)?
        }
    } else {
        let turn = if is_stream(&response) {
            stream::read(response, service, key, &[], &mut |_| {})?
        } else {
            parse_response(&read_json(response)?, service, key, &[])?
        };
        let Turn::Final(text) = turn else {
            return Err(protocol());
        };
        text
    };
    if !bounded(&text, MAX_RESULT, key) || sensitive(&text, key) {
        return Err(protocol());
    }
    Ok(text)
}

fn append(item: &Value, text: &mut Option<String>) -> Result<(), TurnError> {
    if item["type"] == "reasoning" {
        if !item["status"].is_null() && item["status"] != "completed" {
            return Err(protocol());
        }
        return Ok(());
    }
    if item["type"] != "message"
        || item["role"] != "assistant"
        || item.get("status").is_some_and(|s| s != "completed")
    {
        return Err(protocol());
    }
    // Distinguish a commentary-only message list from a missing output list.
    // A gateway dropping phase in the final envelope must not promote a draft.
    let text = text.get_or_insert_with(String::new);
    match &item["phase"] {
        Value::Null => (),
        phase if phase == "final_answer" => (),
        phase if phase == "commentary" => return Ok(()),
        _ => return Err(protocol()),
    }
    for part in item["content"].as_array().ok_or_else(protocol)? {
        if part["type"] != "output_text" {
            return Err(protocol());
        }
        text.push_str(part["text"].as_str().ok_or_else(protocol)?);
        if text.len() > 4 * MAX_RESULT {
            return Err(protocol());
        }
    }
    Ok(())
}

fn completed(response: &Value, done: Option<String>) -> Result<String, TurnError> {
    if response["status"] != "completed"
        || !response["error"].is_null()
        || !response["incomplete_details"].is_null()
    {
        return Err(protocol());
    }
    let mut text = None;
    if let Some(output) = response.get("output") {
        for item in output.as_array().ok_or_else(protocol)? {
            append(item, &mut text)?;
        }
    }
    // Some gateways omit the output in the final envelope. Never act on
    // conflicting assignments or on deltas without completed message items.
    if let (Some(first), Some(last)) = (&done, &text)
        && first != last
    {
        return Err(protocol());
    }
    done.or(text).filter(|s| !s.is_empty()).ok_or_else(protocol)
}

fn read_stream(response: impl std::io::Read) -> Result<String, TurnError> {
    let mut done = None;
    for frame in stream::events(response) {
        let event: Value = decode(frame?.as_bytes())?;
        if !event["error"].is_null() || !event["response"]["error"].is_null() {
            return Err(protocol());
        }
        match event["type"].as_str() {
            Some("response.output_item.added") => {
                if !matches!(
                    event["item"]["type"].as_str(),
                    Some("reasoning" | "message")
                ) {
                    return Err(protocol());
                }
            }
            Some("response.output_item.done") => append(&event["item"], &mut done)?,
            Some("response.completed") => return completed(&event["response"], done),
            Some(
                "response.created"
                | "response.in_progress"
                | "response.queued"
                | "response.content_part.added"
                | "response.content_part.done"
                | "response.output_text.delta"
                | "response.output_text.done"
                | "response.output_text.annotation.added",
            ) => (),
            Some(name) if name.starts_with("response.reasoning_") => (),
            _ => return Err(protocol()),
        }
    }
    Err(interrupted())
}
