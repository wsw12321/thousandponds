//! Owner-initiated model discovery. Both destinations are derived from one
//! validated URL. Pagination can supply a cursor, never a URL to follow.
use crate::{
    credentials::ApiKey,
    responses::{authorize, validate_url},
};
use reqwest::{Url, blocking::Client, redirect, retry};
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    io::Read,
    time::{Duration, Instant},
};
use thousandponds_core::Protocol;
use zeroize::Zeroizing;

const MAX_MODELS: usize = 2048;
pub(crate) const MAX_BYTES: usize = 4 * 1024 * 1024;
const INVALID: &str = "供应商返回的模型列表无效，请检查协议和地址，或手动添加自定义模型";
const NETWORK: &str = "获取模型列表失败，请检查网络、证书和供应商地址";
const LIMIT: &str = "模型列表过大，请手动添加需要的自定义模型";
const KNOWN_ENDPOINTS: [&str; 4] = ["/responses", "/messages", "/chat/completions", "/models"];

/// Accept an origin, an API base (including a gateway prefix), or the
/// protocol's full inference endpoint. Keep a custom base path intact.
pub(crate) fn endpoints(protocol: Protocol, url: &str) -> Result<(String, String), String> {
    let suffix = match protocol {
        Protocol::Openai => "/responses",
        Protocol::OpenaiChat => "/chat/completions",
        Protocol::Claude => "/messages",
    };
    let canonical = validate_url(url)?;
    let parsed = Url::parse(&canonical).map_err(|_| INVALID)?;
    let path = parsed.path().trim_end_matches('/');
    let base = canonical.trim_end_matches('/');
    let base = if path.is_empty() {
        format!("{base}/v1")
    } else if path.ends_with(suffix) {
        base[..base.len() - suffix.len()].to_owned()
    } else if KNOWN_ENDPOINTS.iter().any(|known| path.ends_with(known)) {
        return Err("请求端点与协议不匹配，请填写 API 基础地址或相应的完整请求端点".into());
    } else {
        base.to_owned()
    };
    let endpoint = validate_url(&format!("{base}{suffix}"))?;
    if protocol == Protocol::Openai {
        // Reject ambiguous routes before saving a provider or fetching its models.
        codex_base_url(&endpoint)?;
    }
    Ok((endpoint, validate_url(&format!("{base}/models"))?))
}

/// Codex appends /responses to base_url. Never infer a new route from an
/// arbitrary legacy HTTPS endpoint. Credentials stay bound to the stored URL.
pub(crate) fn codex_base_url(endpoint: &str) -> Result<String, String> {
    const BAD_PATH: &str = "请重新配置 OpenAI Responses 供应商，使用以 /v1 结尾的基础地址或以 /responses 结尾的完整端点";
    if validate_url(endpoint)? != endpoint {
        return Err(BAD_PATH.into());
    }
    let url = Url::parse(endpoint).map_err(|_| BAD_PATH)?;
    let path = url.path().trim_end_matches('/');
    let prefix = path
        .strip_suffix("/responses")
        .or_else(|| path.strip_suffix("/v1"))
        .ok_or(BAD_PATH)?;
    if path.contains("//")
        || KNOWN_ENDPOINTS
            .iter()
            .any(|suffix| prefix.ends_with(suffix))
    {
        return Err(BAD_PATH.into());
    }
    let full = endpoint.trim_end_matches('/');
    let base = full.strip_suffix("/responses").unwrap_or(full);
    validate_url(&format!("{base}/responses"))?;
    Ok(base.to_owned())
}

#[derive(Deserialize)]
struct Page {
    data: Vec<Model>,
    error: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    has_more: bool,
    last_id: Option<String>,
}

#[derive(Deserialize)]
struct Model {
    id: String,
}

fn valid_id(id: &str, key: &ApiKey) -> bool {
    !id.is_empty()
        && id.chars().count() <= 128
        && !id.chars().any(|c| c.is_control() || c.is_whitespace())
        && !id.contains(key.expose())
}

pub(crate) fn fetch(protocol: Protocol, url: &str, key: &ApiKey) -> Result<Vec<String>, String> {
    let (inference, models) = endpoints(protocol, url)?;
    if [url, &inference, &models]
        .iter()
        .any(|s| s.contains(key.expose()))
    {
        return Err("供应商地址不能包含凭证".into());
    }
    pages(protocol, Url::parse(&models).map_err(|_| INVALID)?, key)
}

pub(crate) fn openai_catalog(bytes: &[u8], key: &ApiKey) -> Result<Vec<String>, String> {
    let mut models = BTreeSet::new();
    if parse_page(bytes, key, &mut models)?.is_some() {
        return Err(INVALID.into());
    }
    Ok(models.into_iter().collect())
}

fn parse_page(
    bytes: &[u8],
    key: &ApiKey,
    models: &mut BTreeSet<String>,
) -> Result<Option<String>, String> {
    let page: Page = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if page.error.is_some() {
        return Err(INVALID.into());
    }
    for model in page.data {
        if !valid_id(&model.id, key) {
            return Err(INVALID.into());
        }
        models.insert(model.id);
        if models.len() > MAX_MODELS {
            return Err(LIMIT.into());
        }
    }
    if page.has_more {
        Ok(Some(page.last_id.ok_or(INVALID)?))
    } else {
        Ok(None)
    }
}

fn pages(protocol: Protocol, endpoint: Url, key: &ApiKey) -> Result<Vec<String>, String> {
    let client = Client::builder()
        .https_only(!cfg!(test))
        .redirect(redirect::Policy::none())
        .retry(retry::never())
        .no_proxy()
        .connect_timeout(Duration::from_secs(8))
        .build()
        .map_err(|_| NETWORK)?;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut remaining = MAX_BYTES;
    let mut models = BTreeSet::new();
    let mut cursors = BTreeSet::new();
    let mut url = endpoint;
    if protocol == Protocol::Claude {
        url.query_pairs_mut().append_pair("limit", "100");
    }
    let first = url.clone();
    for _ in 0..32 {
        let timeout = deadline
            .checked_duration_since(Instant::now())
            .ok_or(NETWORK)?;
        let response = authorize(client.get(url), protocol, key)
            .map_err(|_| INVALID)?
            .timeout(timeout)
            .send()
            .map_err(|_| NETWORK)?;
        match response.status().as_u16() {
            200 => (),
            300..=399 => return Err("供应商返回重定向，请填写最终服务地址".into()),
            401 | 403 => return Err("供应商拒绝授权，请检查 API Key 和模型列表权限".into()),
            429 => return Err("供应商请求受限，请稍后重试".into()),
            _ => return Err("无法获取模型列表，请检查协议和地址，或手动添加自定义模型".into()),
        }
        let mut bytes = Zeroizing::new(Vec::new());
        response
            .take((remaining + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| NETWORK)?;
        remaining = remaining.checked_sub(bytes.len()).ok_or(LIMIT)?;
        let Some(cursor) = parse_page(&bytes, key, &mut models)? else {
            return Ok(models.into_iter().collect());
        };
        if protocol != Protocol::Claude
            || !valid_id(&cursor, key)
            || !cursors.insert(cursor.clone())
        {
            return Err(INVALID.into());
        }
        url = first.clone();
        url.query_pairs_mut().append_pair("after_id", &cursor);
    }
    Err(LIMIT.into())
}

#[cfg(test)]
mod tests;
