//! Local Responses endpoint for an individual app-server. Ignore Codex's own
//! environment context and built-in tool schemas. Only the authenticated next
//! request unlocks a provider call, reconstructed from the leased job so that
//! memory revocation, provider scope and durable tool history remain in force.
use super::{Exchange, Job, Request, Result, Turn, invalid, stopped};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Request as HttpRequest, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{cell::RefCell, convert::Infallible, sync::mpsc};
use tokio::{net::TcpListener, sync::oneshot};
use uuid::Uuid;

pub(super) struct Relay {
    pub listener: TcpListener,
    pub host: String,
    pub token: String,
    pub tx: mpsc::Sender<Request>,
}

impl Relay {
    async fn fetch(
        &self,
        req: HttpRequest<Incoming>,
        job: &Job<'_>,
        prior: Option<&str>,
        next: Option<Exchange>,
    ) -> Result<Turn> {
        let headers = req.headers();
        if req.method() != "POST"
            || req.uri() != "/v1/responses"
            || headers.contains_key("origin")
            || headers.contains_key("content-encoding")
            || headers.contains_key("transfer-encoding")
            || headers.get_all("host").iter().count() != 1
            || headers["host"] != self.host
            || headers.get_all("authorization").iter().count() != 1
            || headers["authorization"] != format!("Bearer {}", self.token)
        {
            return Err(invalid());
        }
        let bytes = Limited::new(req.into_body(), 4 * 1024 * 1024)
            .collect()
            .await
            .map_err(|_| invalid())?
            .to_bytes();
        let body: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        let last = body["input"]
            .as_array()
            .and_then(|items| items.last())
            .ok_or_else(invalid)?;
        let expected = match prior {
            Some(id) => last["type"] == "function_call_output" && last["call_id"] == id,
            None => last["role"] == "user" && last["content"][0]["text"] == job.lease.task.prompt,
        };
        if !expected || body["model"] != job.bound.service.model || body["stream"] != true {
            return Err(invalid());
        }
        let (tx, rx) = oneshot::channel();
        self.tx.send((tx, next)).map_err(|_| stopped())?;
        rx.await.map_err(|_| stopped())?
    }

    pub(super) async fn exchange(
        &self,
        job: &Job<'_>,
        prior: Option<&str>,
        next: Option<Exchange>,
    ) -> Result<Turn> {
        let socket = self.listener.accept().await.map_err(|_| stopped())?.0;
        let result = RefCell::new(None);
        let service = service_fn(|req| async {
            let turn = self.fetch(req, job, prior, next.clone()).await;
            let (status, body) = match &turn {
                Ok(value) => (200, stream(value, &job.bound.service.model)),
                Err(_) => (400, String::new()),
            };
            result.replace(Some(turn));
            let response = Response::builder()
                .status(status)
                .header("cache-control", "no-store")
                .header("content-type", "text/event-stream")
                .body(Full::new(Bytes::from(body)))
                .expect("fixed response");
            Ok::<_, Infallible>(response)
        });
        http1::Builder::new()
            .keep_alive(false)
            .serve_connection(TokioIo::new(socket), service)
            .await
            .map_err(|_| stopped())?;
        result.into_inner().ok_or_else(invalid)?
    }
}

// Forward only a validated final answer or one complete dynamic function call.
// Live display is fed directly by the upstream decoder, never by raw RPC/logs.
fn stream(turn: &Turn, model: &str) -> String {
    let id = Uuid::new_v4().simple().to_string();
    let item = match turn {
        Turn::Final(text) => json!({"type":"message","id":format!("msg_{id}"),"role":"assistant",
            "status":"completed","content":[{"type":"output_text","text":text,"annotations":[]}]}),
        Turn::Transient {
            name,
            call_id,
            arguments,
        } => json!({"type":"function_call","id":format!("fc_{id}"),"name":name,
                   "arguments":arguments.to_string(),"call_id":call_id,"status":"completed"}),
        Turn::Call {
            output, call_id, ..
        } => {
            let call = output.last().expect("validated function call");
            json!({"type":"function_call","id":format!("fc_{id}"),"name":call["name"],
                   "arguments":call["arguments"],"call_id":call_id,"status":"completed"})
        }
    };
    let mut response = json!({"id":format!("resp_{id}"),"object":"response","created_at":0,
        "model":model,"output":[],"status":"in_progress"});
    let created = json!({"type":"response.created","response":response});
    let done = json!({"type":"response.output_item.done","output_index":0,"item":item});
    response["status"] = json!("completed");
    response["output"] = json!([item]);
    let complete = json!({"type":"response.completed","response":response});
    format!(
        "event: response.created\ndata: {created}\n\nevent: response.output_item.done\ndata: {done}\n\nevent: response.completed\ndata: {complete}\n\n"
    )
}
