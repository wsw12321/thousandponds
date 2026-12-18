//! Narrow stdio client for the reviewed Codex 0.178.0 app-server protocol.
use super::{Job, Result, invalid, stopped};
use crate::responses::dynamic_tools;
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
        if item.get("error").is_some() || item["method"] == "error" {
            return Err(stopped());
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

    pub async fn begin(&mut self, job: &Job<'_>) -> Result<()> {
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
                    "baseInstructions":"你是千潭阁助手，仅使用千潭阁提供的工具执行任务。",
                    "dynamicTools":dynamic_tools(service.allow_delegation)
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
        let turn = self
            .request(
                3,
                "turn/start",
                json!({"threadId":self.thread,
            "input":[{"type":"text","text":job.lease.task.prompt}]}),
            )
            .await?;
        self.turn = turn["turn"]["id"].as_str().ok_or_else(invalid)?.to_owned();
        Ok(())
    }

    pub async fn action(&mut self) -> Result<Event> {
        let mut answer = None;
        for _ in 0..256 {
            let mut msg = self.next().await?;
            let params = &msg["params"];
            if msg.get("id").is_some() {
                if msg["method"] != "item/tool/call"
                    || params["threadId"] != self.thread
                    || params["turnId"] != self.turn
                    || answer.is_some()
                {
                    return Err(invalid());
                }
                return Ok(Event::Call {
                    id: msg["id"].take(),
                    params: msg["params"].take(),
                });
            }
            match msg["method"].as_str() {
                Some("item/completed") if params["item"]["type"] == "agentMessage" => {
                    if params["threadId"] != self.thread
                        || params["turnId"] != self.turn
                        || answer.is_some()
                    {
                        return Err(invalid());
                    }
                    answer = Some(
                        params["item"]["text"]
                            .as_str()
                            .ok_or_else(invalid)?
                            .to_owned(),
                    );
                }
                Some("turn/completed") => {
                    if params["threadId"] != self.thread
                        || params["turn"]["id"] != self.turn
                        || params["turn"]["status"] != "completed"
                    {
                        return Err(stopped());
                    }
                    return Ok(Event::Final(answer.ok_or_else(invalid)?));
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
        self.send(json!({"id":4,"method":"turn/interrupt",
            "params":{"threadId":self.thread,"turnId":self.turn}}))
            .await
    }
}
