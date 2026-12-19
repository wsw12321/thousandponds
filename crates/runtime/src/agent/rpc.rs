//! Narrow stdio client for the reviewed Codex 0.178.0 app-server protocol.
use super::{Job, Result, TurnError, invalid, native, stopped};
use crate::responses::{dynamic_tools, instructions};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
};

pub(super) enum Event {
    Call { id: Value, params: Value },
    Final(String),
}

pub(super) struct Session {
    writer: ChildStdin,
    reader: BufReader<ChildStdout>,
    thread: String,
    turn: String,
}

impl Session {
    pub fn attach(child: &mut Child) -> Result<Self> {
        Ok(Self {
            writer: child.stdin.take().ok_or_else(stopped)?,
            reader: BufReader::new(child.stdout.take().ok_or_else(stopped)?),
            thread: String::new(),
            turn: String::new(),
        })
    }

    async fn send(&mut self, msg: Value) -> Result<()> {
        let mut data = serde_json::to_vec(&msg).map_err(|_| invalid())?;
        data.push(b'\n');
        self.writer.write_all(&data).await.map_err(|_| stopped())
    }

    async fn next(&mut self) -> Result<Value> {
        let mut line = Vec::new();
        (&mut self.reader)
            .take(2 * 1024 * 1024)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| stopped())?;
        if !line.ends_with(b"\n") {
            return Err(stopped());
        }
        let item: Value = serde_json::from_slice(&line).map_err(|_| invalid())?;
        if item.get("error").is_some() {
            return Err(invalid());
        }
        if item["method"] == "error" {
            return Err(provider_error(&item["params"]["error"]));
        }
        Ok(item)
    }

    async fn request(&mut self, id: u32, method: &str, params: Value) -> Result<Value> {
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        for _ in 0..64 {
            let mut event = self.next().await?;
            if event.get("id").is_some() {
                if event["id"] != id || event.get("method").is_some() {
                    return Err(invalid());
                }
                return Ok(event["result"].take());
            }
        }
        Err(invalid())
    }

    pub async fn begin(&mut self, job: &Job<'_>, history: Option<&[Value]>) -> Result<()> {
        let service = &job.bound.service;
        self.request(
            1,
            "initialize",
            json!({"clientInfo":{"name":"thousandponds","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true}}),
        )
        .await?;
        self.send(json!({"method":"initialized","params":{}}))
            .await?;
        let thread = self
            .request(
                2,
                "thread/start",
                json!({
                    "model":service.model,"modelProvider":"ponds","approvalPolicy":"never",
                    "sandbox":"read-only","ephemeral":true,
                    "allowProviderModelFallback":false,
                    "baseInstructions":instructions(job.lease.task.project),
                    "dynamicTools":dynamic_tools(service.allow_delegation, job.lease.task.project)
                }),
            )
            .await?;
        if thread["sandbox"] != json!({"type":"readOnly","networkAccess":false})
            || thread["approvalPolicy"] != "never"
            || thread["thread"]["ephemeral"] != true
            || thread["model"] != service.model
            || thread["modelProvider"] != "ponds"
        {
            return Err(invalid());
        }
        self.thread = thread["thread"]["id"]
            .as_str()
            .ok_or_else(invalid)?
            .to_owned();
        let prompt = if let Some(history) = history {
            let (items, prompt) = native::replay(history)?;
            if !items.is_empty() {
                self.request(
                    3,
                    "thread/inject_items",
                    json!({
                        "threadId": self.thread, "items": items
                    }),
                )
                .await?;
            }
            prompt
        } else {
            job.lease.task.prompt.as_str()
        };
        job.check()?;
        let turn = self
            .request(
                4,
                "turn/start",
                json!({"threadId":self.thread,
            "input":[{"type":"text","text":prompt}]}),
            )
            .await?;
        self.turn = turn["turn"]["id"].as_str().ok_or_else(invalid)?.to_owned();
        Ok(())
    }

    pub async fn action(&mut self, mut delta: impl FnMut(&str) -> Result<()>) -> Result<Event> {
        let mut answer = None;
        // A real stream can produce one notification per character. Time and
        // displayed text have independent bounds; also cap non-text events.
        for _ in 0..(thousandponds_core::MAX_RESULT * 2 + 256) {
            let mut msg = self.next().await?;
            let params = &msg["params"];
            if msg.get("id").is_some() {
                if msg["method"] != "item/tool/call"
                    || params["threadId"] != self.thread
                    || params["turnId"] != self.turn
                    || !params["namespace"].is_null()
                    || !(msg["id"].is_number() || msg["id"].is_string())
                {
                    return Err(invalid());
                }
                return Ok(Event::Call {
                    id: msg["id"].take(),
                    params: msg["params"].take(),
                });
            }
            match msg["method"].as_str() {
                Some("item/agentMessage/delta") => {
                    if params["threadId"] != self.thread || params["turnId"] != self.turn {
                        return Err(invalid());
                    }
                    delta(params["delta"].as_str().ok_or_else(invalid)?)?;
                }
                Some("item/completed") if params["item"]["type"] == "agentMessage" => {
                    if params["threadId"] != self.thread || params["turnId"] != self.turn {
                        return Err(invalid());
                    }
                    // Commentary may precede a tool or the actual final message.
                    // Never promote a delta or a progress message to the answer.
                    if params["item"]["phase"] != "commentary" {
                        answer = Some(
                            params["item"]["text"]
                                .as_str()
                                .ok_or_else(invalid)?
                                .to_owned(),
                        );
                    }
                }
                Some("turn/completed") => {
                    if params["threadId"] != self.thread || params["turn"]["id"] != self.turn {
                        return Err(invalid());
                    }
                    if params["turn"]["status"] != "completed" {
                        return Err(provider_error(&params["turn"]["error"]));
                    }
                    return Ok(Event::Final(answer.ok_or_else(|| {
                        TurnError::Interrupted(
                            "Codex 未收到最终消息，请检查供应商的 Responses 流式支持".into(),
                        )
                    })?));
                }
                _ => (),
            }
        }
        Err(invalid())
    }

    pub async fn respond(&mut self, id: Value, text: &str) -> Result<()> {
        self.send(json!({"id":id,"result":{"success":true,
            "contentItems":[{"type":"inputText","text":text}]}}))
            .await
    }

    pub async fn interrupt(&mut self) -> Result<()> {
        if self.turn.is_empty() {
            return Ok(());
        }
        self.send(json!({"id":5,"method":"turn/interrupt",
            "params":{"threadId":self.thread,"turnId":self.turn}}))
            .await
    }
}

// Only map structured categories and known conditions. Codex error text may
// include a server's response body, local paths and the actual bearer token.
fn provider_error(error: &Value) -> TurnError {
    let info = &error["codexErrorInfo"];
    let status = info
        .as_object()
        .and_then(|map| map.values().find_map(|v| v["httpStatusCode"].as_u64()));
    let reason = match (status, info.as_str()) {
        (Some(401 | 403), _) | (_, Some("unauthorized")) => "服务拒绝授权，请检查凭证和模型权限",
        (Some(429), _) | (_, Some("rateLimitExceeded" | "usageLimitExceeded")) => {
            "服务请求受限，请检查配额或稍后再试"
        }
        (Some(400 | 404 | 422), _) | (_, Some("badRequest" | "modelNotFound")) => {
            "请检查供应商地址、模型及 Responses 工具调用支持"
        }
        (_, Some("contextWindowExceeded")) => "会话内容超出模型上下文限制，请开启新会话",
        _ if error["message"]
            .as_str()
            .is_some_and(|s| s.contains("stream closed before response.completed")) =>
        {
            return TurnError::Interrupted("Responses 流缺少 response.completed 结束事件，请检查供应商的流式支持，已发出的请求可能计费".into());
        }
        _ => return stopped(),
    };
    TurnError::Failed(reason.into())
}
