//! Only the two channel pointers and signed, validated release assets are fetched.
//! Never follow a second redirect, forward credentials, or return a CDN URL in errors.
use super::update_manifest::{CURRENT, DOWNLOAD};
use std::io::Read;
use tauri::Url;

const NETWORK: &str = "更新服务连接失败或超时，请检查网络后重试。";
const BAD_CONTENT: &str = "更新文件大小或内容校验失败，已停止更新。";
const REDIRECT: &str = "更新下载地址不在受信任的发布位置，已停止更新。";
#[cfg(any(windows, target_os = "linux"))]
const MISSING: &str = "此渠道尚未提供当前平台的更新清单或安装包，请稍后再试或打开发布页。";

pub(super) fn endpoint(channel: &str) -> Result<Url, String> {
    if !matches!(channel, "stable" | "preview") {
        return Err(REDIRECT.into());
    }
    format!("{DOWNLOAD}/update-{channel}/{}", CURRENT.feed())
        .parse()
        .map_err(|_| REDIRECT.into())
}

#[cfg(any(test, not(feature = "updater-fixture")))]
fn signed_cdn(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| REDIRECT)?;
    if url.scheme() != "https"
        || url.host_str() != Some("release-assets.githubusercontent.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !url
            .path()
            .strip_prefix("/github-production-release-asset/1500988729/")
            .is_some_and(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
    {
        return Err(REDIRECT.into());
    }
    Ok(url)
}

fn read_bounded(
    mut body: impl Read,
    limit: u64,
    mut progress: impl FnMut(u64),
) -> Result<Vec<u8>, String> {
    let mut buf = [0; 32 * 1024];
    let mut bytes = Vec::new();
    loop {
        let n = body.read(&mut buf).map_err(|_| NETWORK)?;
        if n == 0 {
            break;
        }
        if bytes.len() as u64 + n as u64 > limit {
            return Err(BAD_CONTENT.into());
        }
        bytes.try_reserve(n).map_err(|_| BAD_CONTENT)?;
        bytes.extend_from_slice(&buf[..n]);
        progress(bytes.len() as u64);
    }
    if bytes.is_empty() {
        return Err(BAD_CONTENT.into());
    }
    Ok(bytes)
}

#[cfg(all(target_os = "linux", feature = "updater-fixture"))]
fn fixture_url(origin: &Url) -> Result<Url, String> {
    // Preserve only the already checked path. No address, trust anchor or
    // redirect can be supplied by the renderer, a response or a runtime env var.
    let mut local = Url::parse("https://127.0.0.1:38443").map_err(|_| REDIRECT)?;
    local.set_path(origin.path());
    Ok(local)
}

#[cfg(any(target_os = "linux", all(windows, not(feature = "updater-fixture"))))]
fn fetch(url: Url, _: &str, limit: u64, progress: impl FnMut(u64)) -> Result<Vec<u8>, String> {
    use reqwest::{StatusCode, blocking::Client};
    use std::time::Duration;

    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(if limit <= 65536 { 30 } else { 300 }));
    #[cfg(not(feature = "updater-fixture"))]
    let client = client.user_agent("ThousandPonds-Updater");
    #[cfg(feature = "updater-fixture")]
    let (client, url) = {
        let pem = option_env!("THOUSANDPONDS_FIXTURE_CA_PEM").ok_or(NETWORK)?;
        let cert = reqwest::Certificate::from_pem(pem.as_bytes()).map_err(|_| NETWORK)?;
        (
            client
                .tls_certs_only([cert])
                .user_agent("ThousandPonds-Fixture-HTTPS"),
            fixture_url(&url)?,
        )
    };
    let client = client.build().map_err(|_| NETWORK)?;
    let response = client
        .get(url)
        .header("Cache-Control", "no-cache")
        .send()
        .map_err(|_| NETWORK)?;
    #[cfg(not(feature = "updater-fixture"))]
    let response = if response.status().is_redirection() {
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|s| s.to_str().ok())
            .ok_or(REDIRECT)?;
        client
            .get(signed_cdn(location)?)
            .send()
            .map_err(|_| NETWORK)?
    } else {
        response
    };
    match response.status() {
        StatusCode::OK => (),
        StatusCode::NOT_FOUND => return Err(MISSING.into()),
        code if code.is_redirection() => return Err(REDIRECT.into()),
        _ => return Err(NETWORK.into()),
    }
    if response.content_length().is_some_and(|n| n > limit) {
        return Err(BAD_CONTENT.into());
    }
    read_bounded(response, limit, progress)
}

// Compiled *instead* of HTTP only for the disposable Windows integration build.
// No IPC or runtime configuration can turn a production app into this build.
#[cfg(all(windows, feature = "updater-fixture"))]
fn fetch(
    url: Url,
    channel: &str,
    limit: u64,
    progress: impl FnMut(u64),
) -> Result<Vec<u8>, String> {
    let file = url
        .path_segments()
        .and_then(|mut parts| parts.next_back())
        .ok_or(REDIRECT)?;
    let path = dirs::data_local_dir()
        .ok_or(MISSING)?
        .join("com.water555.thousandponds")
        .join("update-fixture")
        .join(channel)
        .join(file);
    read_bounded(
        std::fs::File::open(path).map_err(|_| MISSING)?,
        limit,
        progress,
    )
}

#[cfg(any(windows, target_os = "linux"))]
pub(super) fn feed(channel: &str) -> Result<Vec<u8>, String> {
    fetch(endpoint(channel)?, channel, 64 * 1024, |_| {})
}

#[cfg(any(windows, target_os = "linux"))]
pub(super) fn package(
    channel: &str,
    manifest: &super::update_manifest::Manifest,
    progress: impl FnMut(u64),
) -> Result<Vec<u8>, String> {
    // parse() has already enforced the repository, version and exact asset name.
    let url = Url::parse(&manifest.url).map_err(|_| REDIRECT)?;
    let bytes = fetch(url, channel, manifest.size, progress)?;
    if bytes.len() as u64 != manifest.size {
        return Err(BAD_CONTENT.into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_and_one_repository_specific_cdn_are_closed_sets() {
        let expected = if cfg!(target_os = "linux") {
            "linux-x86_64.json"
        } else {
            "windows-x86_64.json"
        };
        for channel in ["stable", "preview"] {
            let url = endpoint(channel).unwrap();
            assert_eq!(
                url.as_str(),
                format!(
                    "https://github.com/wsw12321/thousandponds/releases/download/update-{channel}/{expected}"
                )
            );
            #[cfg(all(target_os = "linux", feature = "updater-fixture"))]
            assert_eq!(
                fixture_url(&url).unwrap().as_str(),
                format!("https://127.0.0.1:38443{}", url.path())
            );
        }
        assert!(endpoint("../preview").is_err());
        let path = "/github-production-release-asset/1500988729/asset";
        let cdn = format!("https://release-assets.githubusercontent.com{path}?token=temporary");
        assert!(signed_cdn(&cdn).is_ok());
        for invalid in [
            cdn.replace("https:", "http:"),
            cdn.replace(".com/", ".com.evil/"),
            cdn.replace("1500988729", "1"),
            cdn.replace("/asset?", "/asset/sub?"),
            cdn.replace("/asset?", "/asset%2fsub?"),
            cdn.replace("/asset?", "/?"),
            cdn.replace("https://", "https://user@"),
            cdn.replace(".com/", ".com:8443/"),
            format!("{cdn}#anchor"),
            "https://github.com/anywhere".into(),
        ] {
            assert_eq!(signed_cdn(&invalid).unwrap_err(), REDIRECT);
        }
    }

    #[test]
    fn actual_stream_size_is_bounded_and_failures_do_not_echo_contents() {
        let mut total = 0;
        assert_eq!(read_bounded(&b"abc"[..], 3, |n| total = n).unwrap(), b"abc");
        assert_eq!(total, 3);
        assert_eq!(
            read_bounded(&b"abcd"[..], 3, |_| {}).unwrap_err(),
            BAD_CONTENT
        );
        assert!(read_bounded(&b""[..], 3, |_| {}).is_err());
        struct Offline;
        impl Read for Offline {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("private-network-details"))
            }
        }
        assert_eq!(read_bounded(Offline, 4, |_| {}).unwrap_err(), NETWORK);
    }
}
