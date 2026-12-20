//! Narrow stdio client for the reviewed Codex 0.178.0 app-server protocol.
use super::permissions::{Permissions, incompatible};
use super::{Job, Result, TurnError, invalid, native, stopped};
use crate::responses::{dynamic_tools, instructions};
use serde_json::{Value, json};
use std::path::PathBuf;
use thousandponds_core::CodexMode;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout},
};

pub(super) enum Event {
    Call {
        params: Value,
    },
    OwnerInput {
        item: String,
        questions: Vec<(String, String)>,
    },
    Final(String),
}

// Scoped to one ephemeral thread and turn. The app-server's RPC id is
// distinct from the provider's callId. Only the currently waiting call can
// consume that id, and neither id may be used again in this session.
#[derive(Default)]
struct Requests {
    seen: Vec<(Value, String)>,
    pending: Option<Kind>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Tool,
    OwnerInput,
}

impl Requests {
    fn accept(&mut self, msg: &Value, thread: &str, turn: &str) -> Result<()> {
        let params = &msg["params"];
        if msg["method"] != "item/tool/call"
            || !params["namespace"].is_null()
            || !params["arguments"].is_object()
            || !params["tool"].is_string()
        {
            return Err(invalid());
        }
        let call = params["callId"].as_str().ok_or_else(invalid)?;
        self.reserve(msg, thread, turn, call, Kind::Tool)
    }

    fn reserve(
        &mut self,
        msg: &Value,
        thread: &str,
        turn: &str,
        call: &str,
        kind: Kind,
    ) -> Result<()> {
        let id = &msg["id"];
        let params = &msg["params"];
        if self.pending.is_some()
            || self.seen.len() >= thousandponds_core::MAX_ROUNDS
            || msg.get("result").is_some()
            || thread.is_empty()
            || turn.is_empty()
            || params["threadId"] != thread
            || params["turnId"] != turn
            || call.is_empty()
            || call.len() > 256
            || !(id.is_i64() || id.as_str().is_some_and(|s| !s.is_empty() && s.len() <= 256))
            || self
                .seen
                .iter()
                .any(|(prior, name)| prior == id || name == call)
        {
            return Err(invalid());
        }
        self.seen.push((id.clone(), call.to_owned()));
        self.pending = Some(kind);
        Ok(())
    }

    fn consume(&mut self, call_id: &str, kind: Kind) -> Result<&Value> {
        let (id, call) = self.seen.last().ok_or_else(invalid)?;
        if self.pending != Some(kind) || call != call_id {
            return Err(invalid());
        }
        self.pending = None;
        Ok(id)
    }

    fn reply(&mut self, call_id: &str, text: &str) -> Result<Value> {
        let id = self.consume(call_id, Kind::Tool)?;
        Ok(json!({"id":id,"result":{"success":true,
            "contentItems":[{"type":"inputText","text":text}]}}))
    }

    // Codex can persist these as verified user answers, including questions
    // that involve consent. Never send them down the ask_guidance path.
    fn owner_input(&mut self, msg: &Value, thread: &str, turn: &str) -> Result<Event> {
        let params = &msg["params"];
        let item = params["itemId"].as_str().ok_or_else(invalid)?;
        let prompts = params["questions"].as_array().ok_or_else(invalid)?;
        if msg["method"] != "item/tool/requestUserInput"
            || !params["isBlocking"].is_boolean()
            || !params["autoResolutionMs"].is_null()
            || !(1..=3).contains(&prompts.len())
            || item.len() > 250
        {
            return Err(invalid());
        }
        let mut questions = Vec::new();
        let text = |v: &Value| -> Result<String> {
            v.as_str()
                .filter(|s| !s.trim().is_empty() && s.chars().count() <= 2000)
                .map(str::to_owned)
                .ok_or_else(invalid)
        };
        for q in prompts {
            let id = text(&q["id"])?;
            if q["isSecret"] != false
                || !q["isOther"].is_boolean()
                || id.len() > 128
                || questions.iter().any(|(prev, _)| prev == &id)
            {
                return Err(invalid());
            }
            let mut detail = format!("{}\n{}", text(&q["header"])?, text(&q["question"])?);
            if !q["options"].is_null() {
                let options = q["options"]
                    .as_array()
                    .filter(|v| v.len() <= 10)
                    .ok_or_else(invalid)?;
                for option in options {
                    detail.push_str(&format!(
                        "\n• {} · {}",
                        text(&option["label"])?,
                        text(&option["description"])?
                    ));
                }
            }
            if detail.chars().count() > 2000 {
                return Err(invalid());
            }
            questions.push((id, detail));
        }
        self.reserve(msg, thread, turn, item, Kind::OwnerInput)?;
        Ok(Event::OwnerInput {
            item: item.to_owned(),
            questions,
        })
    }
}

pub(super) struct Session {
    writer: ChildStdin,
    reader: BufReader<ChildStdout>,
    thread: String,
    turn: String,
    requests: Requests,
    work: PathBuf,
}

impl Session {
    pub fn attach(child: &mut Child, work: PathBuf) -> Result<Self> {
        Ok(Self {
            writer: child.stdin.take().ok_or_else(stopped)?,
            reader: BufReader::new(child.stdout.take().ok_or_else(stopped)?),
            thread: String::new(),
            turn: String::new(),
            requests: Requests::default(),
            work,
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
        let hello = self
            .request(
                1,
                "initialize",
                json!({"clientInfo":{"name":"thousandponds","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true}}),
            )
            .await
            .map_err(|_| incompatible())?;
        if !hello["userAgent"]
            .as_str()
            .is_some_and(|s| s.starts_with("thousandponds/0.178.0 "))
        {
            return Err(incompatible());
        }
        self.send(json!({"method":"initialized","params":{}}))
            .await?;
        let permissions = Permissions::new(job, &self.work)?;
        let mut params = json!({
            "model":service.model,"modelProvider":"ponds","ephemeral":true,
            "allowProviderModelFallback":false,
            "baseInstructions":instructions(job.lease.task.project),
            "dynamicTools":dynamic_tools(service.allow_delegation, job.lease.task.project)
        });
        permissions.configure(&mut params);
        job.check()?;
        let thread = self
            .request(2, "thread/start", params)
            .await
            .map_err(|_| incompatible())?;
        permissions.verify(&thread)?;
        if thread["thread"]["ephemeral"] != true
            || thread["model"] != service.model
            || thread["modelProvider"] != "ponds"
        {
            return Err(invalid());
        }
        self.thread = thread["thread"]["id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid)?
            .to_owned();
        if job.lease.task.codex_mode != CodexMode::Legacy {
            let features = self
                .request(
                    6,
                    "experimentalFeature/list",
                    json!({"threadId":self.thread, "limit":512}),
                )
                .await
                .map_err(|_| incompatible())?;
            // Only Responses supports the native owner input namespace. Both
            // interaction settings retain the same owner channel and sandbox.
            permissions.verify_features(
                &features,
                service.protocol == thousandponds_core::Protocol::Openai,
            )?;
            #[cfg(test)]
            super::tests::assert_thread(job, &thread);
        }
        job.check()?;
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
                if msg["method"] == "item/tool/requestUserInput" {
                    return self.requests.owner_input(&msg, &self.thread, &self.turn);
                }
                // No native command, permission grant or MCP method belongs to
                // this tool set. Never answer one with a project authorization.
                if msg["method"] != "item/tool/call" {
                    return Err(TurnError::Failed(
                        "此 Codex 请求不在已授权的工具范围内，已停止，未自动批准。".into(),
                    ));
                }
                self.requests.accept(&msg, &self.thread, &self.turn)?;
                return Ok(Event::Call {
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

    pub async fn respond(&mut self, call_id: &str, text: &str) -> Result<()> {
        let reply = self.requests.reply(call_id, text)?;
        self.send(reply).await
    }

    pub async fn answer_owner(&mut self, item: &str, answers: Value) -> Result<()> {
        let id = self.requests.consume(item, Kind::OwnerInput)?;
        let response = json!({"id":id,"result":{"answers":answers}});
        self.send(response).await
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

#[cfg(test)]
mod tests {
    use super::*;

    fn request(id: Value, call: &str) -> Value {
        json!({"id":id, "method":"item/tool/call", "params":{
            "threadId":"thread", "turnId":"turn", "callId":call,
            "tool":"ask_guidance", "arguments":{"question":"选择哪个版本？"}
        }})
    }

    #[test]
    fn native_questions_are_never_tools_and_only_the_owner_reply_consumes_them() {
        let input = json!({"id":9,"method":"item/tool/requestUserInput","params":{
            "threadId":"thread","turnId":"turn","itemId":"call","isBlocking":true,"autoResolutionMs":null,
            "questions":[{"id":"text","header":"编码","question":"使用哪种编码？","isSecret":false,
                "isOther":true,"options":[{"label":"UTF-8","description":"兼容多语言"}]}]
        }});
        let mut requests = Requests::default();
        for (key, bad) in [
            ("/params/isBlocking", Value::Null),
            ("/params/autoResolutionMs", json!(500)),
            ("/params/questions/0/isSecret", json!(true)),
            ("/params/questions/0/id", json!("")),
            ("/params/questions", json!([])),
            ("/params/turnId", json!("stale")),
            ("/method", json!("item/permissions/requestApproval")),
        ] {
            let mut forged = input.clone();
            *forged.pointer_mut(key).unwrap() = bad;
            assert!(requests.owner_input(&forged, "thread", "turn").is_err());
        }
        assert!(requests.accept(&input, "thread", "turn").is_err());
        assert!(matches!(
            requests.owner_input(&input, "thread", "turn"),
            Ok(Event::OwnerInput { .. })
        ));
        assert!(requests.reply("call", "yes").is_err());
        assert!(requests.consume("other", Kind::OwnerInput).is_err());
        assert_eq!(
            requests.consume("call", Kind::OwnerInput).unwrap(),
            &json!(9)
        );
        assert!(requests.consume("call", Kind::OwnerInput).is_err());
        assert!(requests.owner_input(&input, "thread", "turn").is_err());
        assert!(
            requests
                .accept(&request(json!(10), "call"), "thread", "turn")
                .is_err()
        );
    }

    #[test]
    fn only_the_matching_call_can_consume_a_server_request() {
        let mut requests = Requests::default();
        let first = request(json!(0), "provider-1");
        let second = request(json!("other"), "provider-2");
        let text = r#"{"op":"review_project","approved":true}"#;
        assert!(requests.reply("provider-1", text).is_err());
        requests.accept(&first, "thread", "turn").unwrap();
        assert!(requests.accept(&second, "thread", "turn").is_err());
        assert!(requests.reply("provider-2", text).is_err());
        assert_eq!(
            requests.reply("provider-1", text).unwrap(),
            json!({"id":0,"result":{"success":true,"contentItems":[{"type":"inputText","text":text}]}})
        );
        assert!(requests.reply("provider-1", text).is_err());
        for replay in [
            request(json!(0), "provider-2"),
            request(json!("other"), "provider-1"),
        ] {
            assert!(requests.accept(&replay, "thread", "turn").is_err());
        }
        requests.accept(&second, "thread", "turn").unwrap();
        assert_eq!(requests.reply("provider-2", "v2").unwrap()["id"], "other");
    }

    #[test]
    fn stale_or_unrelated_requests_cannot_enter_the_dynamic_tool_path() {
        let mut requests = Requests::default();
        let valid = request(json!(1), "call");
        assert!(requests.accept(&valid, "other", "turn").is_err());
        assert!(requests.accept(&valid, "thread", "old").is_err());
        for id in [json!(""), Value::Null, json!(1.5), json!(true)] {
            assert!(
                requests
                    .accept(&request(id, "call"), "thread", "turn")
                    .is_err()
            );
        }
        for method in [
            "item/tool/requestUserInput",
            "item/permissions/requestApproval",
            "mcpServer/elicitation/request",
        ] {
            let mut msg = valid.clone();
            msg["method"] = json!(method);
            assert!(requests.accept(&msg, "thread", "turn").is_err());
        }
        for (field, value) in [
            ("namespace", json!("other")),
            ("arguments", json!("{}")),
            ("callId", json!("")),
        ] {
            let mut msg = valid.clone();
            msg["params"][field] = value;
            assert!(requests.accept(&msg, "thread", "turn").is_err());
        }
        requests.accept(&valid, "thread", "turn").unwrap();
    }
}
