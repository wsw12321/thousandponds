use super::{
    Backend,
    CliError::*,
    Grant, Result,
    protocol::{self, Reply},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use std::{
    cell::{Cell, RefCell},
    convert::Infallible,
    time::Duration,
};
use tokio::net::TcpListener;

const MAX_BODY: usize = 1_048_576;

pub(super) struct Relay<'a> {
    pub grant: &'a Grant,
    pub prompt: &'a str,
    pub directory: &'a str,
    pub token: &'a str,
    pub active: &'a dyn Fn() -> bool,
    #[cfg(test)]
    pub state: &'a super::State,
}

impl Relay<'_> {
    fn route(&self) -> (&'static str, &'static str) {
        match self.grant.backend {
            Backend::Codex => ("https://api.openai.com", "/v1/responses"),
            Backend::Claude => ("https://api.anthropic.com", "/v1/messages?beta=true"),
            Backend::Opencode => ("https://api.openai.com", "/v1/chat/completions"),
            Backend::Responses => unreachable!("only CLI jobs reach the relay"),
        }
    }

    async fn send(&self, req: Request<Incoming>, host: &str) -> Result<Reply> {
        let (authority, path) = self.route();
        let (key, expected) = if self.grant.backend == Backend::Claude {
            ("x-api-key", self.token.to_owned())
        } else {
            ("authorization", format!("Bearer {}", self.token))
        };
        let headers = req.headers();
        if req.method() != "POST"
            || req.uri() != path
            || headers.contains_key("origin")
            || headers.contains_key("content-encoding")
            || headers.contains_key("transfer-encoding")
            || headers.get_all("host").iter().count() != 1
            || headers["host"] != host
            || headers.get_all(key).iter().count() != 1
            || headers[key] != expected
        {
            return Err(Policy);
        }
        let bytes = Limited::new(req.into_body(), MAX_BODY)
            .collect()
            .await
            .map_err(|_| Limit)?
            .to_bytes();
        let raw = std::str::from_utf8(&bytes).map_err(|_| Protocol)?;
        if raw.contains(self.token) || raw.contains(self.grant.key.as_str()) {
            return Err(Policy);
        }
        let data = serde_json::from_str(raw).map_err(|_| Protocol)?;
        let json = protocol::upstream(
            self.grant.backend,
            &self.grant.model,
            self.prompt,
            data,
            self.directory,
        )?;
        // This destination is never supplied by the CLI or by an IPC caller.
        #[cfg(test)]
        let authority = if let Some(f) = &self.state.fixture {
            &f.origin
        } else {
            authority
        };
        let tls = !cfg!(test) || !authority.starts_with("http://127.0.0.1:");
        let request_timeout = Duration::from_secs(60);
        #[cfg(test)]
        let request_timeout = self
            .state
            .fixture
            .as_ref()
            .map(|f| f.request_timeout)
            .unwrap_or(request_timeout);
        let client = reqwest::Client::builder()
            .no_proxy()
            .https_only(tls)
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(8))
            .timeout(request_timeout)
            .build()
            .map_err(|_| Provider)?;
        let request = client.post(format!("{authority}{path}")).json(&json);
        let request = if self.grant.backend == Backend::Claude {
            let mut key =
                reqwest::header::HeaderValue::from_str(&self.grant.key).map_err(|_| Credentials)?;
            key.set_sensitive(true);
            request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01")
        } else {
            request.bearer_auth(self.grant.key.as_str())
        };
        if !(self.active)() {
            return Err(Interrupted);
        }
        let mut response = request.send().await.map_err(|_| Interrupted)?;
        match response.status().as_u16() {
            200 => {}
            401 | 403 => return Err(Credentials),
            _ => return Err(Provider),
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Interrupted)? {
            if body.len() + chunk.len() > MAX_BODY {
                return Err(Limit);
            }
            body.extend_from_slice(&chunk);
        }
        let value = serde_json::from_slice(&body).map_err(|_| Protocol)?;
        protocol::reply(self.grant, self.token, value)
    }

    /// The listener is local to one task. Disable keep-alive, consume at most one POST,
    /// then close the listener even if the upstream fails.
    pub async fn serve(self, listener: TcpListener) -> Result<String> {
        let host = listener.local_addr().map_err(|_| Sandbox)?.to_string();
        let taken = Cell::new(false);
        let answer = RefCell::new(None);
        for _ in 0..8 {
            let (stream, _) = listener.accept().await.map_err(|_| Process)?;
            let service = service_fn(|req: Request<Incoming>| async {
                let (status, body) = if self.grant.backend == Backend::Opencode
                    && req.method() == "GET"
                    && matches!(
                        req.uri().path(),
                        "/ollama/api/tags" | "/vllm/health" | "/lmstudio/api/v1/models"
                    ) {
                    (404, String::new())
                } else if taken.replace(true) {
                    (403, String::new())
                } else {
                    match self.send(req, &host).await {
                        Ok(reply) => {
                            answer.replace(Some(Ok(reply.text)));
                            (200, reply.stream)
                        }
                        Err(e) => {
                            answer.replace(Some(Err(e)));
                            (400, String::new())
                        }
                    }
                };
                let response = Response::builder()
                    .status(status)
                    .header("cache-control", "no-store")
                    .header("content-type", "text/event-stream")
                    .body(Full::new(Bytes::from(body)))
                    .expect("fixed HTTP response");
                Ok::<_, Infallible>(response)
            });
            let result = http1::Builder::new()
                .keep_alive(false)
                .max_headers(64)
                .max_buf_size(32768)
                .serve_connection(TokioIo::new(stream), service)
                .await;
            if let Some(answer) = answer.take() {
                return answer;
            }
            result.map_err(|_| Protocol)?;
        }
        Err(Policy)
    }
}
