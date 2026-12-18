//! One user-driven terminal session, one inference route and one billing identity.
//! Never proxy user-supplied headers, forward raw errors or persist traffic.
use aws_lc_rs::constant_time::verify_slices_are_equal;
use http_body_util::{BodyExt, Channel, Either, Full, Limited, channel::Sender};
use hyper::{
    HeaderMap, Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::{TokioIo, TokioTimer};
use reqwest::{Client, Url, header::HeaderValue};
use serde_json::Value;
use std::{
    convert::Infallible,
    io,
    net::{IpAddr, Ipv4Addr, TcpListener},
    sync::Arc,
    thread,
    time::Duration,
};
use thousandponds_core::Backend;
use tokio::{
    sync::{Semaphore, oneshot},
    task::JoinSet,
    time::timeout,
};
use zeroize::Zeroizing;

const REQUEST_LIMIT: usize = 8 << 20;
const REPLY_LIMIT: usize = 32 << 20;
const EVENT_LIMIT: usize = 2 << 20;
const CONNECTIONS: usize = 6;
const DEADLINE: Duration = Duration::from_secs(600);
const INVALID_URL: &str = "请输入对应工具的完整 HTTPS 推理地址，使用规范的小写 ASCII 主机名和未编码的路径，不含账号、查询或片段";
const START_ERROR: &str = "无法启用本次终端的本机凭证隔离";
type Body = Either<Full<Bytes>, Channel<Bytes, io::Error>>;

fn path(backend: Backend) -> Result<&'static str, String> {
    match backend {
        Backend::Codex => Ok("/v1/responses"),
        Backend::Claude => Ok("/v1/messages"),
        Backend::Opencode => Ok("/v1/chat/completions"),
        Backend::Responses => Err(INVALID_URL.into()),
    }
}

fn valid_host(host: &str) -> bool {
    // A private HTTPS gateway may be an intentional destination. Do not
    // interpret these literal-address checks as DNS or egress filtering.
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        let ip = ip.to_canonical();
        return !ip.is_loopback()
            && !ip.is_unspecified()
            && !ip.is_multicast()
            && match ip {
                IpAddr::V4(v4) => !v4.is_link_local() && !v4.is_broadcast(),
                IpAddr::V6(v6) => !v6.is_unicast_link_local(),
            };
    }
    host.len() <= 253
        && host != "localhost"
        && !host.ends_with(".localhost")
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with("xn--")
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

pub(super) fn validate_url(backend: Backend, url: &str) -> Result<(), String> {
    let suffix = path(backend)?;
    // The exact URL the user confirms must be the URL sent to the server.
    // In particular, reject dot segments, numeric host aliases and IDN rewrites.
    if url.len() > 2048 || !url.is_ascii() || !url.ends_with(suffix) {
        return Err(INVALID_URL.into());
    }
    let parsed = Url::parse(url).map_err(|_| INVALID_URL)?;
    if parsed.scheme() != "https"
        || parsed.as_str() != url
        || !parsed.host_str().is_some_and(valid_host)
        || parsed.port() == Some(0)
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.path().ends_with(suffix)
        || !parsed.path().split('/').skip(1).all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-._~".contains(&c))
        })
    {
        return Err(INVALID_URL.into());
    }
    Ok(())
}

pub(super) struct Guard {
    pub(super) origin: String,
    pub(super) token: Zeroizing<String>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

struct Session {
    backend: Backend,
    route: &'static str,
    host: String,
    token: Zeroizing<String>,
    model: String,
    url: Zeroizing<String>,
    key: Zeroizing<String>,
    client: Client,
    slots: Arc<Semaphore>,
}

impl Guard {
    pub(super) fn start(
        backend: Backend,
        url: Zeroizing<String>,
        model: &str,
        key: Zeroizing<String>,
    ) -> Result<Self, String> {
        validate_url(backend, &url)?;
        Self::launch(backend, url, model, key)
    }

    fn launch(
        backend: Backend,
        url: Zeroizing<String>,
        model: &str,
        key: Zeroizing<String>,
    ) -> Result<Self, String> {
        let route = path(backend)?;
        if !crate::cli::valid_model(model)
            || !(8..=4096).contains(&key.len())
            || !key.bytes().all(|b| b.is_ascii_graphic())
            || url.contains(key.as_str())
            || model.contains(key.as_str())
        {
            return Err("请检查本次终端的模型和 API Key".into());
        }
        let mut nonce = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *nonce).map_err(|_| START_ERROR)?;
        let token = Zeroizing::new(nonce.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|_| START_ERROR)?;
        listener.set_nonblocking(true).map_err(|_| START_ERROR)?;
        let host = listener.local_addr().map_err(|_| START_ERROR)?.to_string();
        let origin = format!("http://{host}");
        // Unit tests use an isolated loopback fixture. The public constructor
        // always validates HTTPS and a provider-specific path, including in tests.
        let tls = !(cfg!(test) && url.starts_with("http://127.0.0.1:"));
        let client = Client::builder()
            .https_only(tls)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(120))
            .timeout(DEADLINE)
            .build()
            .map_err(|_| START_ERROR)?;
        let session = Arc::new(Session {
            backend,
            route,
            host,
            token: token.clone(),
            model: model.into(),
            url,
            key,
            client,
            slots: Arc::new(Semaphore::new(CONNECTIONS)),
        });
        let (stop, rx) = oneshot::channel();
        let (started, ready) = std::sync::mpsc::sync_channel(1);
        let thread = thread::Builder::new()
            .name("terminal-guard".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                runtime.block_on(async move {
                    let Ok(listener) = tokio::net::TcpListener::from_std(listener) else {
                        return;
                    };
                    if started.send(()).is_ok() {
                        session.serve(listener, rx).await;
                    }
                });
                // The runtime belongs only to this guard. Cancel in-flight HTTP,
                // including producers still reading SSE when the TUI exits.
                runtime.shutdown_timeout(Duration::from_millis(250));
            })
            .map_err(|_| START_ERROR)?;
        ready.recv().map_err(|_| START_ERROR)?;
        Ok(Self {
            origin,
            token,
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(worker) = self.thread.take() {
            let _ = worker.join();
        }
    }
}

fn one<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut all = headers.get_all(name).iter();
    let first = all.next()?.to_str().ok()?;
    all.next().is_none().then_some(first)
}

fn media_type(headers: &HeaderMap, expected: &str) -> bool {
    one(headers, "content-type").is_some_and(|s| {
        s.split(';')
            .next()
            .is_some_and(|v| v.trim().eq_ignore_ascii_case(expected))
    })
}

fn reply(status: u16, kind: &'static str, body: Body) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", kind)
        .header("cache-control", "no-store")
        .body(body)
        .expect("fixed headers")
}

fn deny(status: u16) -> Response<Body> {
    reply(
        status,
        "application/json",
        Either::Left(Full::new(Bytes::from_static(
            br#"{"error":{"message":"Terminal request refused"}}"#,
        ))),
    )
}

impl Session {
    async fn serve(
        self: Arc<Self>,
        listener: tokio::net::TcpListener,
        mut stop: oneshot::Receiver<()>,
    ) {
        let mut pending = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = &mut stop => break,
                Some(_) = pending.join_next(), if !pending.is_empty() => {},
                next = listener.accept(), if pending.len() < CONNECTIONS => {
                    let Ok((stream, peer)) = next else { break };
                    if peer.ip().is_loopback() {
                        pending.spawn(self.clone().connection(stream));
                    }
                }
            }
        }
    }

    async fn connection(self: Arc<Self>, stream: tokio::net::TcpStream) {
        let service = service_fn(move |req: Request<Incoming>| {
            let session = self.clone();
            async move { Ok::<_, Infallible>(session.handle(req).await.unwrap_or_else(deny)) }
        });
        let connection = http1::Builder::new()
            .max_headers(64)
            .max_buf_size(32768)
            .timer(TokioTimer::new())
            .header_read_timeout(Duration::from_secs(10))
            .keep_alive(false)
            .serve_connection(TokioIo::new(stream), service);
        let _ = timeout(DEADLINE, connection).await;
    }

    fn authorized(&self, h: &HeaderMap) -> bool {
        let credential = match self.backend {
            Backend::Claude if !h.contains_key("authorization") => one(h, "x-api-key"),
            Backend::Codex | Backend::Opencode if !h.contains_key("x-api-key") => {
                one(h, "authorization").and_then(|v| v.strip_prefix("Bearer "))
            }
            _ => None,
        };
        credential
            .is_some_and(|s| verify_slices_are_equal(s.as_bytes(), self.token.as_bytes()).is_ok())
    }

    fn sensitive(&self, s: &str) -> bool {
        s.contains(self.key.as_str())
            || s.contains(self.token.as_str())
            || s.contains(self.url.as_str())
    }

    // Inspect decoded strings, including escaped slashes and Unicode escapes.
    fn reflects(&self, v: &Value) -> bool {
        match v {
            Value::String(s) => self.sensitive(s),
            Value::Object(obj) => obj
                .iter()
                .any(|(k, v)| self.sensitive(k) || self.reflects(v)),
            Value::Array(list) => list.iter().any(|v| self.reflects(v)),
            _ => false,
        }
    }

    async fn handle(self: Arc<Self>, req: Request<Incoming>) -> Result<Response<Body>, u16> {
        let h = req.headers();
        if one(h, "host") != Some(&self.host)
            || req.uri().scheme().is_some()
            || req.uri().authority().is_some()
            || [
                "origin",
                "proxy-authorization",
                "content-encoding",
                "transfer-encoding",
                "expect",
            ]
            .iter()
            .any(|name| h.contains_key(*name))
        {
            return Err(403);
        }
        let target = req.uri().path_and_query().ok_or(403u16)?.as_str();
        if self.backend == Backend::Opencode
            && req.method() == "GET"
            && matches!(
                target,
                "/ollama/api/tags" | "/vllm/health" | "/lmstudio/api/v1/models"
            )
        {
            return Err(404);
        }
        if req.method() != "POST"
            || !self.authorized(h)
            || !(target == self.route
                || self.backend == Backend::Claude && target == "/v1/messages?beta=true")
            || !media_type(h, "application/json")
        {
            return Err(403);
        }
        let size = one(h, "content-length")
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|n| (1..=REQUEST_LIMIT).contains(n))
            .ok_or(413u16)?;
        let permit = self.slots.clone().try_acquire_owned().map_err(|_| 403u16)?;
        let mut upstream = self.client.post(self.url.as_str());
        if self.backend == Backend::Claude {
            let mut key = HeaderValue::from_str(&self.key).map_err(|_| 400u16)?;
            key.set_sensitive(true);
            upstream = upstream
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01");
            // Only forward the protocol feature list, never account, session or tracing headers.
            if h.contains_key("anthropic-beta") {
                let beta = one(h, "anthropic-beta").ok_or(403u16)?;
                if beta.len() > 1024
                    || self.sensitive(beta)
                    || beta.contains("oauth")
                    || !beta
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-, ".contains(&b))
                {
                    return Err(403);
                }
                upstream = upstream.header("anthropic-beta", beta);
            }
        } else {
            upstream = upstream.bearer_auth(self.key.as_str());
        }
        let bytes = timeout(
            Duration::from_secs(15),
            Limited::new(req.into_body(), REQUEST_LIMIT).collect(),
        )
        .await
        .map_err(|_| 400u16)?
        .map_err(|_| 400u16)?
        .to_bytes();
        let body: Value = serde_json::from_slice(&bytes).map_err(|_| 400u16)?;
        let stream = match body.get("stream") {
            Some(Value::Bool(s)) => *s,
            None => false,
            _ => return Err(400),
        };
        let input_ok = match self.backend {
            Backend::Codex => {
                body["input"].as_str().is_some_and(|s| !s.is_empty())
                    || body["input"].as_array().is_some_and(|a| !a.is_empty())
            }
            _ => body["messages"].as_array().is_some_and(|a| !a.is_empty()),
        };
        if size != bytes.len()
            || !input_ok
            || body["model"] != self.model
            || body.get("background").is_some_and(|b| b != false)
            || body.get("n").is_some_and(|n| n != 1)
            || ["models", "fallback_models", "fallback_model"]
                .iter()
                .any(|k| body.get(*k).is_some())
            || self.reflects(&body)
        {
            return Err(403);
        }
        // Reserialize the validated object so duplicate keys cannot acquire a
        // different interpretation at the selected service.
        let mime = if stream {
            "text/event-stream"
        } else {
            "application/json"
        };
        let mut response = upstream
            .header("accept", mime)
            .json(&body)
            .send()
            .await
            .map_err(|_| 400u16)?;
        if response.status() != 200
            || !media_type(response.headers(), mime)
            || response.headers().contains_key("content-encoding")
            || response
                .content_length()
                .is_some_and(|n| n > REPLY_LIMIT as u64)
        {
            return Err(400);
        }
        if stream {
            let (mut tx, rx) = Channel::new(2);
            tokio::spawn(async move {
                let _permit = permit;
                if !matches!(
                    timeout(DEADLINE, self.stream(&mut response, &mut tx)).await,
                    Ok(Ok(()))
                ) {
                    tx.abort(io::Error::other("invalid inference stream"));
                }
            });
            return Ok(reply(200, mime, Either::Right(rx)));
        }
        let mut raw = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| 400u16)? {
            if raw.len() + chunk.len() > REPLY_LIMIT {
                return Err(400);
            }
            raw.extend_from_slice(&chunk);
        }
        let body = self.decode(&raw).ok_or(400u16)?;
        Ok(reply(
            200,
            mime,
            Either::Left(Full::new(Bytes::from(body.to_string()))),
        ))
    }

    fn decode(&self, bytes: &[u8]) -> Option<Value> {
        if self.sensitive(std::str::from_utf8(bytes).ok()?) {
            return None;
        }
        let value: Value = serde_json::from_slice(bytes).ok()?;
        if !value.is_object()
            || ["/model", "/response/model", "/message/model"]
                .iter()
                .any(|path| value.pointer(path).is_some_and(|id| id != &self.model))
            || self.reflects(&value)
            || !value["error"].is_null()
            || !value["response"]["error"].is_null()
            || matches!(value["type"].as_str(), Some("error" | "response.failed"))
        {
            return None;
        }
        Some(value)
    }

    async fn stream(
        &self,
        response: &mut reqwest::Response,
        sink: &mut Sender<Bytes, io::Error>,
    ) -> Result<(), ()> {
        let mut total = 0;
        let mut frame = Vec::new();
        let mut line = 0;
        let mut filter = Filter::default();
        while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
            total += chunk.len();
            if total > REPLY_LIMIT {
                return Err(());
            }
            // Bytes, codepoints and lines may all straddle HTTP chunks.
            for piece in chunk.split_inclusive(|b| *b == b'\n') {
                if frame.len() + piece.len() > EVENT_LIMIT {
                    return Err(());
                }
                frame.extend_from_slice(piece);
                if !piece.ends_with(b"\n") {
                    continue;
                }
                if matches!(&frame[line..], b"\n" | b"\r\n") {
                    let event = std::str::from_utf8(&frame).map_err(|_| ())?;
                    if let Some(safe) = filter.event(self, event)? {
                        sink.send_data(safe).await.map_err(|_| ())?;
                    }
                    frame.clear();
                }
                line = frame.len();
            }
        }
        if !frame.is_empty() {
            return Err(());
        }
        if !filter.held.is_empty() {
            sink.send_data(filter.held.into()).await.map_err(|_| ())?;
        }
        Ok(())
    }
}

// Do not publish a partial credential that an ordinary text delta could complete.
// Hold only the affected events and release them once the prefix no longer matches.
#[derive(Default)]
struct Filter {
    prefix: String,
    held: String,
}

impl Filter {
    fn event(&mut self, session: &Session, block: &str) -> Result<Option<Bytes>, ()> {
        let mut name = None;
        let mut data = String::new();
        for line in block.lines() {
            if line.is_empty() || line.starts_with(':') {
                continue;
            }
            let (field, value) = line.split_once(':').ok_or(())?;
            let value = value.strip_prefix(' ').unwrap_or(value);
            match field {
                "event"
                    if name.is_none()
                        && value.len() <= 128
                        && value
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                        && !matches!(value, "error" | "response.failed")
                        && !session.sensitive(value) =>
                {
                    name = Some(value)
                }
                "data" => {
                    if !data.is_empty() {
                        data.push('\n')
                    }
                    data.push_str(value);
                }
                "id" | "retry" => {}
                _ => return Err(()),
            }
        }
        if data.is_empty() {
            return Ok(None);
        }
        if let Some(name) = name {
            self.held.push_str("event: ");
            self.held.push_str(name);
            self.held.push('\n');
        }
        self.held.push_str("data: ");
        if data == "[DONE]" {
            self.held.push_str("[DONE]");
            self.prefix.clear();
        } else {
            let v = session.decode(data.as_bytes()).ok_or(())?;
            let delta = v["delta"].as_str().or_else(|| {
                [
                    "/delta/text",
                    "/delta/thinking",
                    "/delta/partial_json",
                    "/choices/0/delta/content",
                    "/choices/0/delta/reasoning_content",
                    "/choices/0/delta/tool_calls/0/function/arguments",
                ]
                .iter()
                .find_map(|path| v.pointer(path).and_then(Value::as_str))
            });
            if let Some(text) = delta {
                self.prefix.push_str(text);
                if session.sensitive(&self.prefix) {
                    return Err(());
                }
                let secrets = [
                    session.key.as_str(),
                    session.token.as_str(),
                    session.url.as_str(),
                ];
                let len = self.prefix.len();
                let max = secrets.iter().map(|s| s.len()).max().unwrap_or_default();
                let from = self.prefix.ceil_char_boundary(len.saturating_sub(max));
                let start = self.prefix[from..]
                    .char_indices()
                    .map(|(i, _)| i + from)
                    .find(|&i| secrets.iter().any(|s| s.starts_with(&self.prefix[i..])))
                    .unwrap_or(len);
                self.prefix.drain(..start);
            }
            self.held.push_str(&v.to_string());
        }
        self.held.push_str("\n\n");
        if self.held.len() > EVENT_LIMIT {
            return Err(());
        }
        Ok(self
            .prefix
            .is_empty()
            .then(|| std::mem::take(&mut self.held).into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::blocking::{Client, RequestBuilder};
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpStream,
        sync::mpsc,
    };

    const KEY: &str = "synthetic-private-value";
    const MODEL: &str = "chosen-model";
    const JSON: &str = "application/json";
    const SSE: &str = "text/event-stream";

    struct Fixture {
        listener: TcpListener,
        guard: Guard,
        url: String,
        backend: Backend,
        http: Client,
    }

    impl Fixture {
        fn new(backend: Backend) -> Self {
            Self::with_key(backend, KEY)
        }

        fn with_key(backend: Backend, key: &str) -> Self {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let url = format!(
                "http://{}/fixture{}",
                listener.local_addr().unwrap(),
                path(backend).unwrap()
            );
            let guard = Guard::launch(
                backend,
                Zeroizing::new(url.clone()),
                MODEL,
                Zeroizing::new(key.into()),
            )
            .unwrap();
            let http = Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(4))
                .build()
                .unwrap();
            Self {
                listener,
                guard,
                url,
                backend,
                http,
            }
        }
        fn request(&self, stream: bool) -> RequestBuilder {
            let suffix = if self.backend == Backend::Claude {
                "/v1/messages?beta=true"
            } else {
                path(self.backend).unwrap()
            };
            let mut req = self.http.post(format!("{}{suffix}", self.guard.origin));
            req = if self.backend == Backend::Claude {
                req.header("x-api-key", self.guard.token.as_str())
                    .header("anthropic-beta", "tools-2025-01-01")
            } else {
                req.bearer_auth(self.guard.token.as_str())
            };
            let field = if self.backend == Backend::Codex {
                "input"
            } else {
                "messages"
            };
            req.header("x-internal", "never-forward").json(&json!({
                "model":MODEL,"stream":stream,(field):[{"role":"user","content":"花茶"}]
            }))
        }

        // The request is made by the real async guard client. The fixture reads
        // it before replying rather than emulating any part of the guard.
        fn upstream(
            &self,
            f: impl FnOnce(TcpStream) + Send + 'static,
        ) -> thread::JoinHandle<String> {
            let listener = self.listener.try_clone().unwrap();
            thread::spawn(move || {
                let (socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(4)))
                    .unwrap();
                let mut reader = BufReader::new(socket);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(reader.read_line(&mut headers).unwrap(), 0);
                }
                let size: usize = headers
                    .lines()
                    .find_map(|s| s.strip_prefix("content-length: "))
                    .unwrap()
                    .parse()
                    .unwrap();
                let mut body = vec![0; size];
                reader.read_exact(&mut body).unwrap();
                f(reader.into_inner());
                headers + &String::from_utf8(body).unwrap()
            })
        }

        fn answer(
            &self,
            code: u16,
            kind: &'static str,
            body: String,
        ) -> thread::JoinHandle<String> {
            let url = self.url.clone();
            self.upstream(move |mut socket|{
                write!(socket,"HTTP/1.1 {code} Reply\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nLocation: {url}\r\nX-Leak: {KEY}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            })
        }
    }

    #[test]
    fn next_terminal_is_independent_of_the_previous_account() {
        let old = Fixture::new(Backend::Codex);
        let token = old.guard.token.clone();
        let provider = old.answer(200, JSON, "{}".into());
        assert_eq!(old.request(false).send().unwrap().status(), 200);
        assert!(provider.join().unwrap().contains(KEY));
        drop(old);

        let current = Fixture::with_key(Backend::Codex, "other-synthetic-account");
        let provider = current.answer(200, JSON, "{}".into());
        let denied = current
            .http
            .post(format!("{}/v1/responses", current.guard.origin))
            .bearer_auth(token.as_str())
            .json(&json!({"model":MODEL,"input":"hello"}))
            .send()
            .unwrap();
        assert_eq!(denied.status(), 403);
        assert_eq!(current.request(false).send().unwrap().status(), 200);
        let seen = provider.join().unwrap();
        assert!(seen.contains("authorization: Bearer other-synthetic-account\r\n"));
        assert!(!seen.contains(KEY));
    }

    #[test]
    fn rejects_oversized_messages_before_buffering_them() {
        let f = Fixture::new(Backend::Codex);
        let host = f.guard.origin.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(host).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        write!(
            stream,
            concat!(
                "POST /v1/responses HTTP/1.1\r\nHost: {}\r\n",
                "Content-Length: {}\r\nContent-Type: application/json\r\nAuthorization: Bearer {}\r\n\r\n"
            ),
            host,
            REQUEST_LIMIT + 1,
            f.guard.token.as_str()
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        assert!(line.starts_with("HTTP/1.1 413"));

        let provider = f.upstream(|mut socket| {
            write!(
                socket,
                concat!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n",
                    "Content-Length: {}\r\n\r\n"
                ),
                REPLY_LIMIT + 1
            )
            .unwrap();
        });
        assert_eq!(f.request(false).send().unwrap().status(), 400);
        provider.join().unwrap();
    }

    #[test]
    fn inference_endpoint_is_backend_specific_and_never_reflected() {
        for backend in [Backend::Claude, Backend::Opencode, Backend::Codex] {
            let good = format!("https://gateway.invalid/team{}", path(backend).unwrap());
            assert!(validate_url(backend, &good).is_ok());
            for bad in [
                good.replace("team", "../tenant"),
                good.replace("team", "./tenant"),
                good.replace("team", "%2e%2e"),
                good.replace("team", "another%2ftenant"),
                good.replace("team", "tenant//other"),
                good.replace("gateway", "中转"),
                good.replace("gateway", "xn--fsq"),
                good.replace("gateway.invalid", "gateway.invalid:0"),
                good.replace("gateway.invalid", "2130706433"),
                good.replace("gateway.invalid", "127.0.0.1"),
                good.replace("gateway.invalid", "[::1]"),
                good.replace("gateway.invalid", "local.localhost"),
                good.replace("gateway.invalid", "169.254.1.1"),
                good.replace("https:", "http:"),
                good.replace("gateway", "user:secret@gateway"),
                good.replace("gateway", "gate\\way"),
                format!("{good}?beta=true"),
                format!("{good}/other"),
                format!("{good}#fragment"),
                "https://example.invalid/chat".into(),
            ] {
                let error = validate_url(backend, &bad).unwrap_err();
                assert!(!error.contains(&bad));
            }
        }
        assert!(validate_url(Backend::Responses, "https://example.invalid/v1/responses").is_err());
        assert!(
            Guard::start(
                Backend::Claude,
                Zeroizing::new("https://x.invalid/v1/responses".into()),
                MODEL,
                Zeroizing::new(KEY.into())
            )
            .is_err()
        );
    }

    #[test]
    fn exchanges_only_the_expected_identity_headers_and_route() {
        for backend in [Backend::Claude, Backend::Opencode, Backend::Codex] {
            let f = Fixture::new(backend);
            let upstream = f.answer(
                200,
                JSON,
                r#"{"id":"fixture","model":"chosen-model"}"#.into(),
            );
            let response = f.request(false).send().unwrap();
            assert_eq!(response.status(), 200);
            assert!(!response.headers().contains_key("x-leak"));
            assert!(!response.headers().contains_key("location"));
            assert_eq!(response.json::<Value>().unwrap()["id"], "fixture");
            let seen = upstream.join().unwrap();
            assert!(seen.starts_with(&format!("POST /fixture{} HTTP/1.1", path(backend).unwrap())));
            assert!(!seen.contains("never-forward"));
            assert!(!seen.contains(f.guard.token.as_str()));
            assert!(seen.contains(MODEL));
            if backend == Backend::Claude {
                assert!(seen.contains(&format!("x-api-key: {KEY}\r\n")));
                assert!(seen.contains("anthropic-version: 2023-06-01\r\n"));
                assert!(seen.contains("anthropic-beta: tools-2025-01-01\r\n"));
                assert!(!seen.contains("authorization:"));
            } else {
                assert!(seen.contains(&format!("authorization: Bearer {KEY}\r\n")));
                assert!(!seen.contains("x-api-key:"));
            }
        }
    }

    #[test]
    fn rejects_wrong_host_auth_content_and_model_without_contacting_provider() {
        let f = Fixture::new(Backend::Opencode);
        let other = Fixture::new(Backend::Opencode);
        assert_ne!(f.guard.token.as_str(), other.guard.token.as_str());
        for path in [
            "/ollama/api/tags",
            "/vllm/health",
            "/lmstudio/api/v1/models",
        ] {
            let probe = f
                .http
                .get(format!("{}{path}", f.guard.origin))
                .send()
                .unwrap();
            assert_eq!(probe.status(), 404);
        }
        let endpoint = format!("{}/v1/chat/completions", f.guard.origin);
        for bad in [
            f.request(false).header("host", "not-loopback"),
            f.request(false).header("origin", "https://other.invalid"),
            f.request(false).header("authorization", "Bearer second"),
            f.request(false).header("x-api-key", "other"),
            f.request(false).header("content-encoding", "gzip"),
            f.request(false)
                .json(&json!({"model":"unapproved","messages":[{}]})),
            f.request(false)
                .json(&json!({"model":MODEL,"messages":[KEY]})),
            f.request(false)
                .json(&json!({"model":MODEL,"messages":[f.guard.token.as_str()]})),
            f.http
                .post(&endpoint)
                .bearer_auth(other.guard.token.as_str())
                .json(&json!({"model":MODEL,"messages":[{}]})),
            f.http
                .post(format!("{endpoint}?extra=1"))
                .bearer_auth(f.guard.token.as_str())
                .json(&json!({"model":MODEL,"messages":[{}]})),
        ] {
            let response = bad.send().unwrap();
            assert_eq!(response.status(), 403);
            assert!(!response.text().unwrap().contains(KEY));
        }
        f.listener.set_nonblocking(true).unwrap();
        assert_eq!(
            f.listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn reject_a_provider_reporting_a_different_billing_model() {
        for (backend, data) in [
            (Backend::Codex, json!({"response":{"model":"other"}})),
            (Backend::Claude, json!({"message":{"model":"other"}})),
            (Backend::Opencode, json!({"model":"other"})),
        ] {
            let f = Fixture::new(backend);
            let provider = f.answer(200, JSON, data.to_string());
            let response = f.request(false).send().unwrap();
            assert_eq!(response.status(), 400);
            provider.join().unwrap();
        }
    }

    #[test]
    fn no_redirect_retry_raw_errors_or_decoded_secret_reflection() {
        let f = Fixture::new(Backend::Claude);
        for (code, data) in [
            (307, json!({"detail":KEY}).to_string()),
            (429, json!({"detail":KEY}).to_string()),
            (
                200,
                json!({"error":{"message":"private error"}}).to_string(),
            ),
            (200, json!({"nested":[f.url]}).to_string()),
            (200, r#"{"echo":"synthetic\u002dprivate-value"}"#.into()),
        ] {
            let provider = f.answer(code, JSON, data);
            let response = f.request(false).send().unwrap();
            assert_eq!(response.status(), 400);
            let error = response.text().unwrap();
            assert!(
                !error.contains(KEY) && !error.contains(&f.url) && !error.contains("private error")
            );
            provider.join().unwrap();
        }
        f.listener.set_nonblocking(true).unwrap();
        assert_eq!(
            f.listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn streams_complete_events_before_eof_across_chunk_and_utf8_boundaries() {
        let f = Fixture::new(Backend::Codex);
        let (release, wait) = mpsc::channel();
        let provider = f.upstream(move |mut socket| {
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nTransfer-Encoding: chunked\r\n\r\n"
            )
            .unwrap();
            for byte in ": ignore me\r\nevent: response.output_text.delta\r\ndata: {\"delta\":\"花茶\"}\r\n\r\n".as_bytes() {
                socket.write_all(&[b'1', 13, 10, *byte, 13, 10]).unwrap();
            }
            wait.recv_timeout(Duration::from_secs(4)).unwrap();
            let stop = "data: [DONE]\n\n";
            write!(socket, "{:x}\r\n{stop}\r\n0\r\n\r\n", stop.len()).unwrap();
        });
        let mut response = BufReader::new(f.request(true).send().unwrap());
        let mut line = String::new();
        response.read_line(&mut line).unwrap();
        assert_eq!(line, "event: response.output_text.delta\n");
        response.read_line(&mut line).unwrap();
        assert!(line.contains("花茶"));
        release.send(()).unwrap();
        response.read_to_string(&mut line).unwrap();
        assert!(line.ends_with("data: [DONE]\n\n"));
        provider.join().unwrap();
    }

    #[test]
    fn rejects_reflections_split_across_delta_events() {
        let f = Fixture::new(Backend::Opencode);
        for secret in [KEY, &f.url, f.guard.token.as_str()] {
            let (a, b) = secret.split_at(secret.len() / 2);
            let stream = [a, b]
                .map(|piece| {
                    format!(
                        "data: {}\n\n",
                        json!({"choices":[{"delta":{"content":piece}}]})
                    )
                })
                .concat();
            let provider = f.answer(200, SSE, stream);
            // Abort may arrive before headers or while the CLI reads the body.
            if let Ok(mut response) = f.request(true).send() {
                let mut text = String::new();
                assert!(response.read_to_string(&mut text).is_err());
                assert!(!text.contains(a));
            }
            provider.join().unwrap();
        }
    }

    #[test]
    fn drop_ends_listener_and_an_inflight_stream() {
        let f = Fixture::new(Backend::Codex);
        let provider = f.upstream(move |mut socket| {
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\ndata: {{\"delta\":\"花\"}}\n\n"
            )
            .unwrap();
            let mut buf = [0];
            assert!(matches!(socket.read(&mut buf), Ok(0)));
        });
        let mut response = BufReader::new(f.request(true).send().unwrap());
        let mut line = String::new();
        response.read_line(&mut line).unwrap();
        assert!(line.contains("花"));
        let origin = f.guard.origin.clone();
        drop(f.guard);
        provider.join().unwrap();
        assert!(f.http.get(origin).send().is_err());
    }
}
