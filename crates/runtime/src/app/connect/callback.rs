//! A single browser round trip. The fragment stays out of HTTP request targets.
use aws_lc_rs::digest::{SHA256, digest};
use base64::prelude::{BASE64_STANDARD, BASE64_URL_SAFE_NO_PAD, Engine as _};
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Request, Response,
    body::{Bytes, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use reqwest::Url;
use serde::Deserialize;
use std::{
    convert::Infallible,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{net::TcpListener, task::JoinSet, time::timeout};
use zeroize::Zeroizing;

const FAILED: &str = "无法接收浏览器授权结果，请重新接入。";
const INVALID: &str = "百川阁授权结果无效或不匹配，请重新接入。";
const CANCELLED: &str = "已在浏览器中取消百川阁授权。";
type Outcome = Result<Zeroizing<String>, String>;
type Reply = Response<Full<Bytes>>;

const SCRIPT: &str = r#"
(async () => {
  const fragment = location.hash;
  history.replaceState(null, '', location.pathname);
  if (!fragment || fragment.length > 1024) throw Error();
  const response = await fetch(location.pathname, {
    method: 'POST', mode: 'same-origin', credentials: 'omit',
    cache: 'no-store', redirect: 'error', headers: {'Content-Type': 'application/json'},
    body: JSON.stringify({fragment})
  });
  if (!response.ok) throw Error();
  document.body.textContent = '授权结果已送达。请返回千潭阁查看接入状态，可关闭此页。';
})().catch(() => {
  document.body.textContent = '未能提交授权结果。请返回千潭阁查看状态，必要时重新接入。';
});
"#;

fn reply(status: u16, body: impl Into<Bytes>) -> Reply {
    let hash = BASE64_STANDARD.encode(digest(&SHA256, SCRIPT.as_bytes()));
    Response::builder()
        .status(status)
        .header("Content-Type", "text/html; charset=utf-8")
        .header("Cache-Control", "no-store")
        .header("Referrer-Policy", "same-origin")
        .header("X-Content-Type-Options", "nosniff")
        .header("Cross-Origin-Opener-Policy", "same-origin")
        .header("Content-Security-Policy", format!(
            "default-src 'none'; script-src 'sha256-{hash}'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
        ))
        .body(Full::new(body.into()))
        .expect("fixed callback response")
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload<'a> {
    fragment: &'a str,
}

// Both tokens in the gateway's automatic flow use unreserved ASCII only.
// Accept exactly two fields, in either order, with no aliases or duplicates.
fn parse(bytes: &[u8], expected: &str) -> Option<Outcome> {
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return None;
    }
    let payload: Payload = serde_json::from_slice(bytes).ok()?;
    let (a, b) = payload.fragment.strip_prefix('#')?.split_once('&')?;
    let result = if a.strip_prefix("state=") == Some(expected) {
        b
    } else if b.strip_prefix("state=") == Some(expected) {
        a
    } else {
        return None;
    };
    if result == "error=access_denied" {
        return Some(Err(CANCELLED.into()));
    }
    let code = result.strip_prefix("code=")?;
    let token = code.strip_prefix("cgc_v1_")?;
    if token.len() != 43
        || BASE64_URL_SAFE_NO_PAD
            .decode_slice(token, &mut Zeroizing::new([0u8; 32])[..])
            .is_err()
    {
        return None;
    }
    Some(Ok(Zeroizing::new(code.into())))
}

struct Callback {
    host: String,
    path: String,
    state: Mutex<Option<String>>,
}

impl Callback {
    async fn respond(&self, req: Request<Incoming>, answer: &OnceLock<Outcome>) -> Reply {
        let headers = req.headers();
        let exact = |name: &str, value: &str| {
            headers.get_all(name).iter().count() == 1 && headers[name] == value
        };
        if !exact("host", &self.host)
            || req.uri().authority().is_some()
            || req.uri().path() != self.path
            || req.uri().query().is_some()
            || headers.contains_key("content-encoding")
            || headers.contains_key("transfer-encoding")
        {
            return reply(404, "");
        }
        if req.method() == "GET" {
            return reply(
                200,
                format!(
                    r#"<!doctype html><html lang="zh-CN"><meta charset="utf-8"><title>千潭阁 · 百川阁授权</title><body>正在返回千潭阁…<script>{SCRIPT}</script></body></html>"#
                ),
            );
        }
        if req.method() != "POST"
            || !exact("origin", &format!("http://{}", self.host))
            || !exact("content-type", "application/json")
            || (headers.contains_key("sec-fetch-site") && !exact("sec-fetch-site", "same-origin"))
        {
            return reply(403, "");
        }
        let bytes = Limited::new(req.into_body(), 2048).collect().await;
        let Some(state) = self.state.lock().expect("callback state").take() else {
            return reply(409, "");
        };
        let result = bytes.ok().and_then(|body| parse(&body.to_bytes(), &state));
        let status = if result.is_some() { 200 } else { 400 };
        let _ = answer.set(result.unwrap_or_else(|| Err(INVALID.into())));
        reply(status, "")
    }
}

pub(super) async fn receive(listener: TcpListener, redirect: Url, state: String) -> Outcome {
    let addr = listener.local_addr().map_err(|_| FAILED)?;
    if !addr.ip().is_loopback()
        || redirect.origin().ascii_serialization() != format!("http://{addr}")
    {
        return Err(FAILED.into());
    }
    let callback = Arc::new(Callback {
        host: addr.to_string(),
        path: redirect.path().to_owned(),
        state: Mutex::new(Some(state)),
    });
    // Browsers may preconnect and leave that socket idle. Bound the concurrent
    // work and keep it attached to this attempt, including on cancellation.
    let mut requests = JoinSet::new();
    loop {
        tokio::select! {
            result = requests.join_next(), if !requests.is_empty() => {
                if let Some(answer) = result.ok_or(FAILED)?.map_err(|_| FAILED)? {
                    return answer;
                }
            }
            next = listener.accept(), if requests.len() < 8 => {
                let (stream, peer) = next.map_err(|_| FAILED)?;
                if !peer.ip().is_loopback() {
                    continue;
                }
                let callback = callback.clone();
                requests.spawn(async move {
                    let answer = OnceLock::new();
                    let service = service_fn(|req| async {
                        Ok::<_, Infallible>(callback.respond(req, &answer).await)
                    });
                    let connection = http1::Builder::new()
                        .keep_alive(false)
                        .max_headers(64)
                        .max_buf_size(16384)
                        .serve_connection(TokioIo::new(stream), service);
                    let _ = timeout(Duration::from_secs(5), connection).await;
                    answer.into_inner()
                });
            }
        }
    }
}

#[cfg(test)]
mod tests;
