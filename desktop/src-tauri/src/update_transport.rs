//! Only the two channel pointers and signed, validated release assets are fetched.
//! Never follow a second redirect, forward credentials, or return a CDN URL in errors.
use std::io::Read;
use tauri::Url;

const NETWORK: &str = "更新服务连接失败或超时，请检查网络后重试。";
const BAD_CONTENT: &str = "更新文件大小或内容校验失败，已停止更新。";
const REDIRECT: &str = "更新下载地址不在受信任的发布位置，已停止更新。";
#[cfg(windows)]
const MISSING: &str = "此通道未发布更新清单或安装包，请稍后再试或打开发布页。";

pub(super) fn endpoint(channel: &str) -> Result<Url, String> {
    match channel {
        "stable" => "https://github.com/wsw12321/thousandponds/releases/download/update-stable/windows-x86_64.json",
        "preview" => "https://github.com/wsw12321/thousandponds/releases/download/update-preview/windows-x86_64.json",
        _ => return Err(REDIRECT.into()),
    }.parse().map_err(|_| REDIRECT.into())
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
            .starts_with("/github-production-release-asset/1500988729/")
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
        bytes.extend_from_slice(&buf[..n]);
        progress(bytes.len() as u64);
    }
    if bytes.is_empty() {
        return Err(BAD_CONTENT.into());
    }
    Ok(bytes)
}

#[cfg(all(windows, not(feature = "updater-fixture")))]
fn fetch(url: Url, _: &str, limit: u64, progress: impl FnMut(u64)) -> Result<Vec<u8>, String> {
    use reqwest::{StatusCode, blocking::Client, header::LOCATION};
    use std::time::Duration;

    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(if limit <= 65536 { 30 } else { 300 }))
        .user_agent("ThousandPonds-Updater")
        .build()
        .map_err(|_| NETWORK)?;
    let mut response = client
        .get(url)
        .header("Cache-Control", "no-cache")
        .send()
        .map_err(|_| NETWORK)?;
    if response.status().is_redirection() {
        let location = response
            .headers()
            .get(LOCATION)
            .and_then(|s| s.to_str().ok())
            .ok_or(REDIRECT)?;
        response = client
            .get(signed_cdn(location)?)
            .send()
            .map_err(|_| NETWORK)?;
    }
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

#[cfg(windows)]
pub(super) fn feed(channel: &str) -> Result<Vec<u8>, String> {
    fetch(endpoint(channel)?, channel, 64 * 1024, |_| {})
}

#[cfg(windows)]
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
        assert_ne!(endpoint("stable").unwrap(), endpoint("preview").unwrap());
        assert!(endpoint("../preview").is_err());
        let path = "/github-production-release-asset/1500988729/asset";
        let cdn = format!("https://release-assets.githubusercontent.com{path}?token=temporary");
        assert!(signed_cdn(&cdn).is_ok());
        for invalid in [
            cdn.replace("https:", "http:"),
            cdn.replace(".com/", ".com.evil/"),
            cdn.replace("1500988729", "1"),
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
