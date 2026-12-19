//! The gateway and app identity are fixed by this build. Nothing from the
//! WebView, callback, exchange response or model catalog selects a destination.
use crate::{credentials::ApiKey, discovery};
use reqwest::{Client, RequestBuilder, StatusCode, redirect, retry};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use zeroize::Zeroizing;

pub(super) const ORIGIN: &str = "https://ai.water555.com";
pub(super) const ID: &str = "thousandponds";
pub(super) const NAME: &str = "千潭阁";
pub(super) const BASE: &str = "https://ai.water555.com/v1";

const MISMATCH: &str = "百川阁返回的应用或网关配置不匹配，未获取模型或保存供应商。请联系百川阁运营者核对应用和 API 地址。";
const FAILED: &str = "百川阁领取失败，领取码可能已失效。请检查网络与授权后重新接入。";
const MODELS: &str = "未能获取百川阁的可用模型，请检查网络和账户权限后重新接入。";

#[derive(Clone, Copy)]
pub(super) enum Gateway {
    Production,
    #[cfg(any(test, feature = "connect-fixture"))]
    Fixture(u16),
}

pub(super) struct Grant {
    pub key: ApiKey,
    pub models: Vec<String>,
    expires: Option<OffsetDateTime>,
}

impl Grant {
    pub(super) fn check_expiry(&self) -> Result<(), String> {
        if self
            .expires
            .is_some_and(|until| until <= OffsetDateTime::now_utc())
        {
            return Err("百川阁授权已过期，请重新接入并在浏览器重置有效期。".into());
        }
        Ok(())
    }
}

#[derive(Serialize)]
struct Exchange<'a> {
    code: &'a str,
    code_verifier: &'a str,
}

#[derive(Deserialize)]
struct Config<'a> {
    base_url: &'a str,
    app_id: &'a str,
    app_name: &'a str,
    api_key: &'a str,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    expires_at: Option<&'a str>,
}

pub(super) fn validate(bytes: &[u8]) -> Result<Grant, String> {
    // serde also accepts positional arrays for structs. Require a named object.
    if !bytes.trim_ascii_start().starts_with(b"{") {
        return Err(MISMATCH.into());
    }
    let config: Config = serde_json::from_slice(bytes).map_err(|_| MISMATCH)?;
    if config.app_id != ID || config.app_name != NAME || config.base_url != BASE {
        return Err(MISMATCH.into());
    }
    let grant = Grant {
        key: ApiKey::new(config.api_key.to_owned()).map_err(|_| MISMATCH)?,
        expires: config
            .expires_at
            .map(|s| OffsetDateTime::parse(s, &Rfc3339))
            .transpose()
            .map_err(|_| MISMATCH)?,
        models: Vec::new(),
    };
    grant.check_expiry()?;
    Ok(grant)
}

async fn read(
    request: RequestBuilder,
    limit: usize,
    error: &str,
) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut response = request.send().await.map_err(|_| error)?;
    if response.status() != StatusCode::OK {
        return Err(error.into());
    }
    let mut bytes = Zeroizing::new(Vec::new());
    while let Some(chunk) = response.chunk().await.map_err(|_| error)? {
        if chunk.len() > limit - bytes.len() {
            return Err(error.into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

impl Gateway {
    // Keep the model host pinned even when a gateway returns a different URL.
    // The fixture changes only the sockets, never the expected grant or stored URL.
    pub(super) fn endpoints(self) -> (String, String) {
        let (origin, base) = match self {
            Self::Production => (ORIGIN.to_owned(), BASE.to_owned()),
            #[cfg(any(test, feature = "connect-fixture"))]
            Self::Fixture(port) => {
                let local = format!("http://127.0.0.1:{port}");
                let base = format!("{local}/v1");
                (local, base)
            }
        };
        (
            format!("{origin}/api/connect/exchange"),
            format!("{base}/models"),
        )
    }

    pub(super) async fn exchange(self, code: &str, verifier: &str) -> Result<Grant, String> {
        let (exchange_url, models_url) = self.endpoints();
        let client = Client::builder()
            .https_only(matches!(self, Self::Production))
            .redirect(redirect::Policy::none())
            .retry(retry::never())
            .no_proxy()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|_| FAILED)?;
        let request = client
            .post(exchange_url)
            .header("Cache-Control", "no-store")
            .json(&Exchange {
                code,
                code_verifier: verifier,
            });
        let mut grant = validate(&read(request, 16 * 1024, FAILED).await?)?;
        let request = client.get(models_url).bearer_auth(grant.key.expose());
        let bytes = read(request, discovery::MAX_BYTES, MODELS).await?;
        let mut models = discovery::openai_catalog(&bytes, &grant.key).map_err(|_| MODELS)?;
        if models
            .iter()
            .any(|id| id.contains(code) || id.contains(verifier))
        {
            return Err(MODELS.into());
        }
        models.retain(|id| id != "codex-auto-review");
        if models.is_empty() {
            return Err(MODELS.into());
        }
        grant.models = models;
        grant.check_expiry()?;
        Ok(grant)
    }
}
