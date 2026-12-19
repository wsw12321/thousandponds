//! Owner-initiated Connect. A pending grant lives only in this process, and
//! expires even if the WebView stops polling. Only save_connect may commit it.
mod callback;
mod gateway;

use super::Desktop;
use crate::discovery;
use aws_lc_rs::digest::{SHA256, digest};
use base64::prelude::{BASE64_URL_SAFE_NO_PAD as URL64, Engine as _};
use gateway::{BASE, Gateway, Grant, ID, NAME, ORIGIN};
use reqwest::Url;
use serde_json::{Value, json};
use std::{
    net::TcpListener,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use thousandponds_core::{Protocol, Provider};
use tokio::sync::oneshot;
use uuid::Uuid;
use zeroize::Zeroizing;

const TTL: Duration = Duration::from_secs(10 * 60);
const FAILED: &str = "无法启动百川阁接入，请检查本机回环网络和系统浏览器。";
const EXPIRED: &str = "本次接入已取消或超时，请重新接入。";

fn token() -> Result<String, String> {
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut bytes[..]).map_err(|_| FAILED)?;
    Ok(URL64.encode(&bytes[..]))
}

struct Attempt {
    id: String,
    deadline: Instant,
    result: Option<Result<Grant, String>>,
    // Dropping this sender cancels the socket and any in-flight HTTP requests.
    _cancel: oneshot::Sender<()>,
}

#[derive(Default)]
pub(super) struct Connect(Arc<Mutex<Option<Attempt>>>);

impl Connect {
    fn start(
        &self,
        gateway: Gateway,
        open: impl FnOnce(&str) -> bool,
        ttl: Duration,
    ) -> Result<Value, String> {
        let mut slot = self.0.lock().map_err(|_| FAILED)?;
        if slot.as_ref().is_some_and(|a| a.deadline > Instant::now()) {
            return Err("已有接入正在进行，请先完成或取消。".into());
        }
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| FAILED)?;
        listener.set_nonblocking(true).map_err(|_| FAILED)?;
        let addr = listener.local_addr().map_err(|_| FAILED)?;
        let redirect =
            Url::parse(&format!("http://{addr}/connect/{}", token()?)).map_err(|_| FAILED)?;
        let state = token()?;
        let verifier = Zeroizing::new(token()?);
        let challenge = URL64.encode(digest(&SHA256, verifier.as_bytes()));
        let mut url = Url::parse(&format!("{ORIGIN}/connect/authorize")).map_err(|_| FAILED)?;
        url.query_pairs_mut().extend_pairs([
            ("id", ID),
            ("name", NAME),
            ("redirect_uri", redirect.as_str()),
            ("state", &state),
            ("code_challenge", &challenge),
        ]);
        let id = Uuid::new_v4().to_string();
        let reply = json!({"ok":true, "connectionId":id, "redirectOrigin":redirect.origin().ascii_serialization()});
        let deadline = Instant::now() + ttl;
        let (cancel, cancelled) = oneshot::channel();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| FAILED)?;
        let weak = Arc::downgrade(&self.0);
        let expected = id.clone();
        let run = async move {
            let listener = tokio::net::TcpListener::from_std(listener).map_err(|_| FAILED)?;
            let code = callback::receive(listener, redirect, state).await?;
            gateway.exchange(&code, &verifier).await
        };
        // Never hold a strong reference while waiting for the owner. Neither a
        // late callback nor a previous deadline can affect a new connection.
        let publish = move |result| {
            if let Some(slot) = weak.upgrade()
                && let Ok(mut slot) = slot.lock()
                && let Some(a) = slot.as_mut().filter(|a| a.id == expected)
            {
                a.result = Some(result);
            }
        };
        let session = async move {
            tokio::select! {
                biased;
                _ = cancelled => {}
                _ = tokio::time::sleep_until(deadline.into()) => publish(Err(EXPIRED.into())),
                _ = async {
                    let result = run.await;
                    let ready = result.is_ok();
                    publish(result);
                    // Keep the deadline armed while the owner selects a model.
                    if ready { std::future::pending::<()>().await; }
                } => {}
            }
        };
        std::thread::Builder::new()
            .name("baichuan-connect".into())
            .spawn(move || runtime.block_on(session))
            .map_err(|_| FAILED)?;
        *slot = Some(Attempt {
            id: id.clone(),
            deadline,
            result: None,
            _cancel: cancel,
        });
        drop(slot);
        if !open(url.as_str()) {
            self.cancel(Some(&id));
            return Err(FAILED.into());
        }
        Ok(reply)
    }

    pub(super) fn cancel(&self, id: Option<&str>) {
        if let Ok(mut slot) = self.0.lock() {
            slot.take_if(|a| id.is_none_or(|id| a.id == id));
        }
    }

    pub(super) fn status(&self, id: &str) -> Result<Value, String> {
        let mut slot = self.0.lock().map_err(|_| FAILED)?;
        let attempt = slot.as_ref().filter(|a| a.id == id).ok_or(EXPIRED)?;
        if attempt.deadline <= Instant::now() {
            slot.take();
            return Err(EXPIRED.into());
        }
        match &attempt.result {
            None => Ok(json!({"ok":true, "connectModels":null})),
            Some(Ok(grant)) => {
                grant.check_expiry()?;
                Ok(json!({"ok":true, "connectModels":grant.models}))
            }
            Some(Err(error)) => {
                let error = error.clone();
                slot.take();
                Err(error)
            }
        }
    }

    fn take(&self, id: &str) -> Result<Grant, String> {
        let attempt = self
            .0
            .lock()
            .map_err(|_| FAILED)?
            .take_if(|a| a.id == id)
            .ok_or(EXPIRED)?;
        if attempt.deadline <= Instant::now() {
            return Err(EXPIRED.into());
        }
        let grant = attempt.result.ok_or("尚未收到授权，请重新接入。")??;
        grant.check_expiry()?;
        Ok(grant)
    }
}

impl Desktop {
    /// Native-only launcher. The caller cannot supply a destination via IPC.
    pub fn start_connect(&self, open: impl FnOnce(&str) -> bool) -> Result<Value, String> {
        let _active = self.worker.begin_mutation()?;
        if !self.worker.running() {
            return Err("本机后台已停止，无法启动接入。".into());
        }
        if !self.vault.supported() {
            return Err("请先启用系统凭证库，再接入百川阁。".into());
        }
        self.connect.start(Gateway::Production, open, TTL)
    }

    #[cfg(feature = "connect-fixture")]
    pub fn start_connect_fixture(&self, port: u16) -> Result<Value, String> {
        let mut url = String::new();
        let mut reply = self.connect.start(
            Gateway::Fixture(port),
            |s| {
                url.push_str(s);
                true
            },
            TTL,
        )?;
        reply["fixtureAuthorization"] = Value::String(url);
        Ok(reply)
    }

    pub fn cancel_connect(&self) {
        self.connect.cancel(None);
    }

    pub(super) fn save_connect(
        &self,
        id: &str,
        name: String,
        default_model: String,
    ) -> Result<String, String> {
        let grant = self.connect.take(id)?;
        let provider = Provider {
            id: Uuid::new_v4().to_string(),
            name: name.trim().into(),
            protocol: Protocol::Openai,
            url: discovery::endpoints(Protocol::Openai, BASE)?.0,
            models: grant.models,
            custom_models: Vec::new(),
            default_model,
            is_default: false,
        };
        self.persist_provider(provider, grant.key, None, true)
    }
}

#[cfg(test)]
mod tests;
