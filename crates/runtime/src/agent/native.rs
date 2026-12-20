//! Native Responses runs have no HTTP listener or adapter. The application
//! speaks only app-server RPC and owns durable history and tool authorization.
use super::{Destination, Job, Result, Turn, TurnError, invalid, rpc, stopped};
use crate::{discovery, responses};
use serde_json::{Value, json};
use std::{path::Path, process::Command, time::Duration};
use thousandponds_core::{MAX_RESULT, MAX_ROUNDS, Step};
use tokio::time::timeout;

pub(super) async fn launch(
    mut cmd: Command,
    job: &Job<'_>,
    target: Destination,
) -> Result<Option<String>> {
    let service = &job.bound.service;
    if !service.configured {
        return Err(TurnError::Failed("请先配置助手的模型服务".into()));
    }
    // Check the original, persisted credential scope before deriving the CLI
    // base. Codex itself appends the /responses suffix.
    job.key
        .check_destination(&service.url, &service.model)
        .map_err(TurnError::Failed)?;
    let base = discovery::codex_base_url(&service.url).map_err(TurnError::Failed)?;
    let base = match target {
        Destination::Bound => base,
        #[cfg(test)]
        Destination::Local(addr) => {
            if !addr.ip().is_loopback() {
                return Err(invalid());
            }
            let url = reqwest::Url::parse(&base).map_err(|_| invalid())?;
            format!("http://{addr}{}", url.path().trim_end_matches('/'))
        }
    };
    // Only the name of this private environment variable is passed through -c.
    cmd.env("PONDS_TOKEN", job.key.expose());
    super::launch(cmd, job, &base, None).await
}

// Pin tool capabilities independently of the model name. Otherwise the
// built-in catalog can re-enable execution or collaboration namespaces
// for some slugs, even when the corresponding features are disabled.
pub(super) fn configure_model(
    cmd: &mut Command,
    profile: &Path,
    model: &str,
    project: bool,
) -> Result<()> {
    let catalog = profile.join("models.json");
    let capabilities = json!({"models":[{
        "slug":model, "display_name":model, "supported_reasoning_levels":[],
        "shell_type":"disabled","visibility":"list","supported_in_api":true,
        "priority":1, "base_instructions":responses::instructions(project),
        "supports_reasoning_summary_parameter":false, "support_verbosity":false,
        "truncation_policy":{"mode":"tokens","limit":10000},
        "experimental_supported_tools":[]
    }]});
    std::fs::write(&catalog, capabilities.to_string()).map_err(|_| stopped())?;
    let path = catalog.to_str().ok_or_else(invalid)?;
    cmd.args(["-c", &format!("model_catalog_json={}", json!(path))]);
    Ok(())
}

fn sensitive() -> TurnError {
    TurnError::Failed("消息含有凭证或内容超出限制，已停止 Codex 任务".into())
}

fn input(job: &Job<'_>) -> Result<Vec<Value>> {
    let items = job.input()?;
    if items.is_empty()
        || items
            .iter()
            .any(|item| responses::contains_key(item, job.key.expose()))
        || serde_json::to_vec(&items).map_err(|_| invalid())?.len() > responses::MAX_REQUEST
    {
        return Err(sensitive());
    }
    Ok(items)
}

/// Supply the last prompt exactly once. On retry or resuming a delegation,
/// the prompt and completed tool pairs are already part of the durable history.
pub(super) fn replay(items: &[Value]) -> Result<(Vec<Value>, &str)> {
    let (last, preceding) = items.split_last().ok_or_else(invalid)?;
    let (history, prompt) = if last["type"] == "function_call_output" {
        (
            items,
            "根据已有工具结果继续处理原任务，不要重复执行已经完成的操作。",
        )
    } else if last["role"] == "user" {
        (preceding, last["content"].as_str().ok_or_else(invalid)?)
    } else {
        return Err(invalid());
    };
    let mut prior = Vec::with_capacity(history.len());
    for item in history {
        // Do not allow arbitrary database data to inject developer/system
        // instructions. User messages include untrusted retained memories.
        let value = match item["type"].as_str() {
            None => {
                let kind = match item["role"].as_str() {
                    Some("user") => "input_text",
                    Some("assistant") => "output_text",
                    _ => return Err(invalid()),
                };
                let text = item["content"].as_str().ok_or_else(invalid)?;
                json!({"type":"message","role":item["role"],"content":[{"type":kind,"text":text}]})
            }
            Some("function_call" | "function_call_output" | "reasoning") => item.clone(),
            Some("message") if item["role"] == "assistant" => item.clone(),
            _ => return Err(invalid()),
        };
        prior.push(value);
    }
    Ok((prior, prompt))
}

fn validate_text(job: &Job<'_>, text: &str) -> Result<()> {
    if text.is_empty()
        || text.contains('\0')
        || text.contains(job.key.expose())
        || text.chars().count() > MAX_RESULT
    {
        return Err(sensitive());
    }
    Ok(())
}

async fn next_action(job: &Job<'_>, rpc: &mut rpc::Session) -> Result<rpc::Event> {
    let mut display = super::display(job);
    let mut preview = responses::Preview::new(job.key, &mut display);
    let event = rpc
        .action(|text| preview.push(text).map_err(|_| sensitive()))
        .await?;
    preview.finish();
    Ok(event)
}

pub(super) async fn drive(job: &Job<'_>, rpc: &mut rpc::Session) -> Result<Option<String>> {
    let mut transient = super::Transient::default();
    let mut history = input(job)?;
    timeout(Duration::from_secs(20), rpc.begin(job, Some(&history)))
        .await
        .map_err(|_| stopped())??;
    for _ in 0..=MAX_ROUNDS {
        let event = timeout(Duration::from_secs(85), next_action(job, rpc))
            .await
            .map_err(|_| stopped())??;
        job.check()?;
        match event {
            rpc::Event::Final(text) => {
                validate_text(job, &text)?;
                if text.trim().is_empty() {
                    return Err(invalid());
                }
                return Ok(Some(text));
            }
            rpc::Event::OwnerInput { item, questions } => {
                let mut answers = serde_json::Map::new();
                for (index, (id, question)) in questions.into_iter().enumerate() {
                    let call = if index == 0 {
                        item.clone()
                    } else {
                        format!("{item}:{index}")
                    };
                    let answer = job.owner_input_call(&call, &question)?;
                    answers.insert(id, json!({"answers":[answer]}));
                }
                // An owner reply is transient. Recheck the lease, credentials
                // and retained context before giving it to the live server.
                let mut updated = input(job)?;
                transient.merge(&mut updated, None)?;
                if updated != history {
                    return Err(stopped());
                }
                job.check()?;
                rpc.answer_owner(&item, Value::Object(answers)).await?;
            }
            rpc::Event::Call { params } => {
                let turn = responses::native_call(
                    params["tool"].as_str().ok_or_else(invalid)?,
                    params["callId"].as_str().ok_or_else(invalid)?,
                    &params["arguments"],
                    &job.bound.service,
                    job.key,
                    &history,
                    job.lease.task.project,
                )?;
                let (call_id, next) = match turn {
                    Turn::Call {
                        output,
                        call_id,
                        action,
                    } => {
                        if job.apply(&output, &call_id, action)? == Step::Waiting {
                            return Ok(None);
                        }
                        (call_id, None)
                    }
                    Turn::Transient {
                        name,
                        call_id,
                        arguments,
                    } => {
                        let pair = super::transient_exchange(job, &name, &call_id, &arguments)?;
                        (call_id, Some(pair))
                    }
                    _ => return Err(invalid()),
                };
                // A running Codex thread cannot forget previously sent data.
                // If any earlier recall was withdrawn, stop before passing back
                // the tool result. A manual retry starts a fresh thread.
                let mut updated = input(job)?;
                transient.merge(&mut updated, next)?;
                if !updated.starts_with(&history) {
                    return Err(TurnError::Interrupted(
                        "会话或记忆已变更，请确认后重试以使用最新上下文".into(),
                    ));
                }
                let result = updated
                    .last()
                    .filter(|item| {
                        item["type"] == "function_call_output" && item["call_id"] == call_id
                    })
                    .and_then(|item| item["output"].as_str())
                    .ok_or_else(invalid)?;
                job.check()?;
                rpc.respond(&call_id, result).await?;
                history = updated;
            }
        }
    }
    Err(TurnError::Failed("任务已达到工具调用次数上限".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_separates_the_current_prompt_and_preserves_untrusted_roles() {
        let input = [
            json!({"role":"user","content":"之前的问题"}),
            json!({"role":"assistant","content":"之前的回答"}),
            json!({"role":"user","content":"保留的记忆"}),
            json!({"role":"user","content":"这次的问题"}),
        ];
        let (items, prompt) = replay(&input).unwrap();
        assert_eq!(prompt, "这次的问题");
        assert_eq!(items.len(), 3);
        assert_eq!(items[1]["content"][0]["type"], "output_text");
        assert_eq!(items[2]["role"], "user");
        assert_eq!(items[2]["content"][0]["text"], "保留的记忆");
        for role in ["system", "developer"] {
            let forged = json!({"type":"message","role":role,"content":[]});
            assert!(replay(&[forged, input[3].clone()]).is_err());
        }
    }

    #[test]
    fn replay_resumes_legacy_tool_history_in_order_without_repeating_the_prompt() {
        let input = [
            json!({"role":"user","content":"请创建一个助手"}),
            json!({"type":"reasoning","encrypted_content":"opaque","summary":[]}),
            json!({"type":"message","role":"assistant","phase":"commentary",
                   "content":[{"type":"output_text","text":"正在处理"}]}),
            json!({"type":"function_call","name":"create_child","call_id":"c1",
                   "arguments":json!({"name":"支流"}).to_string()}),
            json!({"type":"function_call_output","call_id":"c1","output":"已创建"}),
        ];
        let (items, prompt) = replay(&input).unwrap();
        assert_eq!(&items[1..], &input[1..]);
        assert_eq!(items[0]["content"][0]["text"], input[0]["content"]);
        assert_ne!(prompt, input[0]["content"]);
        assert!(replay(&input[..4]).is_err());
        assert!(replay(&[]).is_err());
    }
}
