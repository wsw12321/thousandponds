//! Authenticate the exact signed bytes before forwarding the metadata to Tauri.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use minisign_verify::{PublicKey, Signature};
use semver::Version;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};

const INVALID: &str = "更新清单格式无效。";
const SIGNATURE: &str = "更新签名校验失败。";
const KEY: &str = "更新签名公钥无效。";

pub(super) const DOWNLOAD: &str = "https://github.com/wsw12321/thousandponds/releases/download";
pub(super) const MAX_APPIMAGE_SIZE: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Platform {
    Nsis,
    AppImage,
}

// Neither the response nor IPC gets to choose a target. Other OSes compile
// this module only in tests, where both sets of signed vectors are exercised.
pub(super) const CURRENT: Platform = if cfg!(target_os = "linux") {
    Platform::AppImage
} else {
    Platform::Nsis
};

impl Platform {
    pub(super) fn target(self) -> &'static str {
        match self {
            Self::Nsis => "windows-x86_64-nsis",
            Self::AppImage => "linux-x86_64-appimage",
        }
    }

    pub(super) fn feed(self) -> &'static str {
        match self {
            Self::Nsis => "windows-x86_64.json",
            Self::AppImage => "linux-x86_64.json",
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct Manifest {
    platform: Platform,
    pub(super) version: String,
    pub(super) notes: String,
    pub(super) size: u64,
    pub(super) url: String,
    pub(super) signature: String,
    pub(super) raw: Value,
    sha256: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    manifest: String,
    signature: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    version: String,
    channel: String,
    notes: String,
    platforms: Platforms,
}

#[derive(Deserialize, Serialize)]
enum Platforms {
    // Externally tagged enum: require exactly one key, including when a key
    // is repeated in the signed JSON. A map would silently drop duplicates.
    #[serde(rename = "windows-x86_64-nsis")]
    Nsis(Asset),
    #[serde(rename = "linux-x86_64-appimage")]
    AppImage(Asset),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    url: String,
    size: u64,
    sha256: String,
    signature: String,
}

fn strict_json<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<(T, Value), String> {
    // The struct decoder catches duplicate keys, but also accepts positional arrays.
    // Require the object representation at every level, including Tauri's raw input.
    let typed: T = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    let raw: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
    if serde_json::to_value(&typed).map_err(|_| INVALID)? != raw {
        return Err(INVALID.into());
    }
    Ok((typed, raw))
}

fn decode_key(encoded: &str) -> Result<(PublicKey, Vec<u8>), String> {
    let text = String::from_utf8(STANDARD.decode(encoded).map_err(|_| KEY)?).map_err(|_| KEY)?;
    if text.lines().count() != 2 || !text.starts_with("untrusted comment: minisign public key: ") {
        return Err(KEY.into());
    }
    let key = PublicKey::decode(&text).map_err(|_| KEY)?;
    let bytes = STANDARD
        .decode(text.lines().nth(1).ok_or(KEY)?)
        .map_err(|_| KEY)?;
    if bytes.len() != 42 || !bytes.starts_with(b"Ed") || bytes[10..].iter().all(|&b| b == 0) {
        return Err(KEY.into());
    }
    Ok((key, bytes))
}

pub(super) fn validate_keys(stable: &str, preview: &str) -> Result<(), String> {
    // Compare the Ed25519 keys separately, even if their Minisign key IDs differ.
    let (_, stable) = decode_key(stable)?;
    let (_, preview) = decode_key(preview)?;
    if stable[2..10] == preview[2..10] || stable[10..] == preview[10..] {
        return Err("稳定版和预览版必须使用不同的更新签名公钥。".into());
    }
    Ok(())
}

fn decode_signature(encoded: &str) -> Result<Signature, String> {
    let text = String::from_utf8(STANDARD.decode(encoded).map_err(|_| SIGNATURE)?)
        .map_err(|_| SIGNATURE)?;
    if text.lines().count() != 4 || !text.starts_with("untrusted comment: ") {
        return Err(SIGNATURE.into());
    }
    Signature::decode(&text).map_err(|_| SIGNATURE.into())
}

fn check_version_comment(signature: &Signature, version: &str) -> Result<(), String> {
    let mut versions = signature
        .trusted_comment()
        .split('\t')
        .filter_map(|s| s.strip_prefix("version:"));
    if versions.next() != Some(version) || versions.next().is_some() {
        return Err("更新签名中的版本与清单不符。".into());
    }
    Ok(())
}

pub(super) fn valid_version(version: &str, channel: &str) -> bool {
    let Ok(v) = Version::parse(version) else {
        return false;
    };
    if !v.build.is_empty() || v.major.max(v.minor).max(v.patch) > u16::MAX as u64 {
        return false;
    }
    match channel {
        "stable" => v.pre.is_empty(),
        "preview" => v
            .pre
            .as_str()
            .strip_prefix("preview.")
            .and_then(|n| n.parse::<u16>().ok())
            .is_some_and(|n| n > 0),
        _ => false,
    }
}

fn valid_notes(notes: &str) -> bool {
    notes.len() <= 16 * 1024
        && !notes.trim().is_empty()
        && !notes.chars().any(|c| {
            (c.is_control() && c != '\n')
                || matches!(c, '<' | '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

#[cfg(any(windows, target_os = "linux"))]
pub(super) fn parse(bytes: &[u8], channel: &str, key: &str) -> Result<Manifest, String> {
    parse_for(CURRENT, bytes, channel, key)
}

fn parse_for(
    platform: Platform,
    bytes: &[u8],
    channel: &str,
    key: &str,
) -> Result<Manifest, String> {
    if bytes.len() > 64 * 1024 {
        return Err(INVALID.into());
    }
    let (envelope, _) = strict_json::<Envelope>(bytes)?;
    let signed = STANDARD.decode(envelope.manifest).map_err(|_| INVALID)?;
    let signature = decode_signature(&envelope.signature)?;
    decode_key(key)?
        .0
        .verify(&signed, &signature, false)
        .map_err(|_| SIGNATURE)?;
    let (payload, raw) = strict_json::<Payload>(&signed)?;
    check_version_comment(&signature, &payload.version)?;
    validate_payload(platform, payload, raw, channel)
}

fn validate_payload(
    platform: Platform,
    payload: Payload,
    raw: Value,
    channel: &str,
) -> Result<Manifest, String> {
    let version = payload.version;
    if payload.channel != channel || !valid_version(&version, channel) {
        return Err("更新清单的通道或版本无效。".into());
    }
    let (asset, suffix, range) = match (platform, payload.platforms) {
        (Platform::Nsis, Platforms::Nsis(asset)) => (asset, "x64-setup.exe", 2..=128 * 1024 * 1024),
        (Platform::AppImage, Platforms::AppImage(asset)) => {
            (asset, "amd64.AppImage", 64..=MAX_APPIMAGE_SIZE)
        }
        _ => return Err("此渠道的更新清单不适用于当前平台，请打开发布页。".into()),
    };
    let filename = format!("ThousandPonds_{version}_{suffix}");
    let url = format!("{DOWNLOAD}/v{version}/{filename}");
    if !valid_notes(&payload.notes)
        || asset.url != url
        || !range.contains(&asset.size)
        || asset.sha256.len() != 64
        || !asset
            .sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(INVALID.into());
    }
    // The outer signature covers this claim. Verify the installer itself after download.
    let signature = decode_signature(&asset.signature)?;
    check_version_comment(&signature, &version)?;
    if platform == Platform::AppImage
        && !signature
            .trusted_comment()
            .split('\t')
            .filter_map(|field| field.strip_prefix("file:"))
            .eq([filename.as_str()])
    {
        return Err(INVALID.into());
    }
    Ok(Manifest {
        platform,
        version,
        notes: payload.notes,
        size: asset.size,
        url,
        signature: asset.signature,
        raw,
        sha256: asset.sha256,
    })
}

fn sha256(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for b in Sha256::digest(bytes) {
        write!(hex, "{b:02x}").expect("String writes are infallible");
    }
    hex
}

// Type 2 AppImage magic in an ELF64 little-endian executable (or PIE)
// for EM_X86_64. Reject archives, other architectures and raw ELF binaries.
pub(super) fn appimage_header(bytes: &[u8]) -> bool {
    bytes.len() >= 64
        && bytes.starts_with(b"\x7fELF\x02\x01\x01")
        && &bytes[8..11] == b"AI\x02"
        && matches!(bytes[16..18], [2 | 3, 0])
        && bytes[18..20] == [62, 0]
        && bytes[20..24] == [1, 0, 0, 0]
        && bytes[52..54] == [64, 0]
}

pub(super) fn verify_package(manifest: &Manifest, bytes: &[u8], key: &str) -> Result<(), String> {
    let header = match manifest.platform {
        Platform::Nsis => bytes.starts_with(b"MZ"),
        Platform::AppImage => appimage_header(bytes),
    };
    if bytes.len() as u64 != manifest.size || !header || sha256(bytes) != manifest.sha256 {
        return Err("安装包校验失败。".into());
    }
    let signature = decode_signature(&manifest.signature)?;
    decode_key(key)?
        .0
        .verify(bytes, &signature, false)
        .map_err(|_| SIGNATURE)?;
    check_version_comment(&signature, &manifest.version)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    // Offline test vectors from Tauri CLI 2.13.1 signer sign --app-version.
    // The private keys were disposable. The fake package contains no executable code.
    const PACKAGE: &[u8] = b"MZsynthetic test bytes";
    const STABLE_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDUzNUE0NjU2RjBEMEJBM0YKUldRL3V0RHdWa1phVTc4bU5RaHV2cXkzQTBWajd2dERENXRkK3pwa1ZlR3FSS1o0ZHdUVXBVSUgK";
    const STABLE_PAYLOAD: &str = r#"{"version":"1.2.3","channel":"stable","notes":"Upgrade\nNotes","platforms":{"windows-x86_64-nsis":{"url":"https://github.com/wsw12321/thousandponds/releases/download/v1.2.3/ThousandPonds_1.2.3_x64-setup.exe","size":22,"sha256":"feb406b479555cacd8f2ee4c9142e4b17637f56a050e941aeea71fb358febdde","signature":"dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRL3V0RHdWa1phVTZzMU5yTWg3VjdKRWgxai9wcDQxSFM5bzk1U3kyL2d0enBzOHRFRlBTRVBRWVdVR2dTT21ZajRoQmx2RGZ4UENHY2RKaGJnbE1KQzZjNzNZK2M0clFVPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NTc4MTc3CWZpbGU6VGhvdXNhbmRQb25kc18xLjIuM194NjQtc2V0dXAuZXhlCXZlcnNpb246MS4yLjMKQzE5T3lwcEptZ210NnRrTHJUcnA5aW41eFR4REFpSHVSNjI1QWd6VWFicEttMlFpalB6cGJPbEs1anlOMjVIMDFvUlhGZzBUbGI5bitwKy9ReEtDQ2c9PQo="}}}"#;
    const STABLE_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRL3V0RHdWa1phVTVkai9XeGRpMEdacDFDZmZNckc5cWlYVXdwcUNRS2o3bTJ3SmlENnBta3pFNUxrYi9FZXFoYWZmUGJQSHJ6U0s4SkFkRXNFZjJSNENudXpFWWk3aWc0PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NTc4MTc3CWZpbGU6cGF5bG9hZC5qc29uCXZlcnNpb246MS4yLjMKang2TlIyaFgxd3p5R2kzdmo3SDRkamJqK0R3MW1tVGp3YWRSMUI3Qm40UmdPS1gwZWJ3QjlVR2Y5RElmY3dCSjU1RVY0M1pKSjlPcmtEdjU0eVk3QkE9PQo=";
    const OTHER_VERSION_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRL3V0RHdWa1phVTV4Q3ZJdU8vNEgzU09uS3dyaURqVXFzRjhkMDFPRFN6RCtPeWdaMTFwWTI2M3EzRWVVa0NZd2tyRVBYK2c2UDBHSWxFOWlIbEczcXNzUnV0SkZaMEF3PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NTc4MTc3CWZpbGU6cGF5bG9hZC5qc29uCXZlcnNpb246MS4yLjQKN1dVUlhYTjJ1S3loenBWS2llMXoyeEVieEJ4ckVwQ0w2K2ZYRHhTdk1aL3Q1NFNQT1dMR0JndkRuTTBXNDZnSWdaS2N2M0JQME0vZERsdHFrQ0gxRHc9PQo=";
    const OTHER_PLATFORM_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRL3V0RHdWa1phVXpFeGt6YUVReFFjUUtabVVUb3hRU29kOVZYaFBqbWtvY2ozUHJrc3pldHcvL25sVDFUZ09PeHlISmpJcDBDcktpbklWR09rcXM2SjErOWNvNHF4dmdZPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NTc4MTc4CWZpbGU6cGF5bG9hZC5qc29uCXZlcnNpb246MS4yLjMKYnhjQmt2aGNOVUpRMk9ETTJxYXkxNy9DZnRlMzRVbjFaY1NMTkI0aURkUEpVRUFNQTE0dTFCdkJKN0EremhGMzZpOFNRaG83ZGF6ZStob05KT0ZOQWc9PQo=";
    const OTHER_INSTALLER_VERSION_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRL3V0RHdWa1phVStMTUNHVXN2aU9sbkZTSHhRNDUwOWQ3aGVJUW9LK2hLdFJzZmpHcmdTdUcvMlh0bTNPNmQ1dG83M0Y4L25QSmtVNGdwMTNzN3NYNU9Oay9kVmZieWcwPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NTc4MTc4CWZpbGU6VGhvdXNhbmRQb25kc18xLjIuM194NjQtc2V0dXAuZXhlCXZlcnNpb246MS4yLjQKL0NVNDRlZG0xUkhSbitoVDlidVRqRW5DWTU4NXBRcUpvL3AvZUVFYXNvUThRdEJPRm5IN1VUYmNtemxRUnpCK2FxazFTSkRjNUJTTEtDR3Rka1ZFQVE9PQo=";
    const PREVIEW_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDg5NTVBNjM2M0Q2NjBFNzAKUldSd0RtWTlOcVpWaVZGMnphOFRBZTEzT3FMOWhENm56NDlnNUFndEVxM0FpRUNUaWd2SmxLTE4K";
    const PREVIEW_PAYLOAD: &str = r#"{"version":"1.2.3-preview.1","channel":"preview","notes":"Upgrade\nNotes","platforms":{"windows-x86_64-nsis":{"url":"https://github.com/wsw12321/thousandponds/releases/download/v1.2.3-preview.1/ThousandPonds_1.2.3-preview.1_x64-setup.exe","size":22,"sha256":"feb406b479555cacd8f2ee4c9142e4b17637f56a050e941aeea71fb358febdde","signature":"dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVSd0RtWTlOcVpWaVk1V3JUNnY4TUxWdzdyTWFucnhOcXRRL0MxTnIxcUd5K1NoM2JvOVA1WjU3YTE3VkxQb0p3TWRtZFlvdXZaL2N2Qmg5RGNYOVE0eEhTaFFqVmF5L1FJPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NTc4MTc4CWZpbGU6VGhvdXNhbmRQb25kc18xLjIuMy1wcmV2aWV3LjFfeDY0LXNldHVwLmV4ZQl2ZXJzaW9uOjEuMi4zLXByZXZpZXcuMQpGajh1OTRBYjlaN25lcGFPbUxqM1puVUN2cjBQZXlTM2dJMHduNkp2NEQ3cG00THJxd1BxWEpVZ1BoaFEyUUhhK0lUb0daS1RPMzhVQlNhMkVtN2lCdz09Cg=="}}}"#;
    const PREVIEW_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVSd0RtWTlOcVpWaWR0ZmpjU1dHWXc0OXljWGlhRjB0Tkozb2dmcjY5T3FVMFhLNDhpVTZBQWpibFVuNU8zUkE3M0gvOXFIM0xjaDRPNWwxRTB1SG4yVGNmRkJvSnA1ZndnPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NTc4MTc5CWZpbGU6cGF5bG9hZC5qc29uCXZlcnNpb246MS4yLjMtcHJldmlldy4xCkdUL0JNZTY2Y01tUnVIQU1uaVJkWDZZU1hFQTNwdC82Y2pIK21mc2Vkei8xZGwxY1R5UjJhYlgxRmVpZitnbUk2RXA5NGd6aURBZmlGejVtd2lIR0RnPT0K";

    // The Linux test payload signs only a synthetic ELF header, with no code.
    const APPIMAGE_KEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDREQzVBOUIzRkRFMkQwQjYKUldTMjBPTDlzNm5GVGNoTkhCNmxYSWNqUDNvUDlBLzVCcEVKU3FSK1hlTVNlcER3bnJtNW9HTU8K";
    const APPIMAGE_PAYLOAD: &str = r#"{"version":"1.2.3-preview.1","channel":"preview","notes":"Upgrade\nNotes","platforms":{"linux-x86_64-appimage":{"url":"https://github.com/wsw12321/thousandponds/releases/download/v1.2.3-preview.1/ThousandPonds_1.2.3-preview.1_amd64.AppImage","size":64,"sha256":"ce8dfabefce9d8797ff382fae611279844286ce2350978293996d87f2d0dfd73","signature":"dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVTMjBPTDlzNm5GVFR2KzVLVWZrSE9sR3JCM3hrVXllQ0luU1BNRCs1emVIZVJUdzZHK1pGaERqZTRWK202YlV5cEp4WS91MnppODNDdDBTOCs5VzBsV3BRVXVZK1VsK3dZPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NTgwNjYzCWZpbGU6VGhvdXNhbmRQb25kc18xLjIuMy1wcmV2aWV3LjFfYW1kNjQuQXBwSW1hZ2UJdmVyc2lvbjoxLjIuMy1wcmV2aWV3LjEKWm81OWdNMGVhK2xOdXEzYzIwRDRWVU9RaWY2K1NKWXFnTUhFUlBLelUvd1ZGYStLbUhuektZeU5tUml4VGMybFYwRHNrUTY3SVJsQ2MwTUd1OTJIQ3c9PQo="}}}"#;
    const APPIMAGE_SIGNATURE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVTMjBPTDlzNm5GVGQyQ2QvTDJKeVg5ZG1uTENjQmdRUGxxRGdLcklVanEreGxCeTlLT0Nwckw1b0srbVFGdW1zdkRGY3RUYnhTd21XbFdQaVhNYVNVMGQvM0k2NUU4SGd3PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3NTgwNjYzCWZpbGU6cGF5bG9hZC5qc29uCXZlcnNpb246MS4yLjMtcHJldmlldy4xCmhyQ1E3TjJwbmNXcjlHL0IxNU8vOW11WFl2WWM3QXB5eU1vTmdlR3FIVHZtdlpSSlJqai9LRTRvT0RaemVXVWhzeFpsVDNuYUZBaDc5L1JJcGxTbENRPT0K";

    fn envelope(payload: &str, signature: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "manifest": STANDARD.encode(payload),
            "signature": signature
        }))
        .unwrap()
    }

    fn parse_windows(bytes: &[u8], channel: &str, key: &str) -> Result<Manifest, String> {
        parse_for(Platform::Nsis, bytes, channel, key)
    }

    #[cfg(any(windows, target_os = "linux"))]
    pub(crate) fn offer() -> Manifest {
        let (payload, signature, key) = match CURRENT {
            Platform::Nsis => (PREVIEW_PAYLOAD, PREVIEW_SIGNATURE, PREVIEW_KEY),
            Platform::AppImage => (APPIMAGE_PAYLOAD, APPIMAGE_SIGNATURE, APPIMAGE_KEY),
        };
        parse(&envelope(payload, signature), "preview", key).unwrap()
    }

    #[test]
    fn appimage_signatures_require_the_right_target_channel_and_package() {
        let signed = envelope(APPIMAGE_PAYLOAD, APPIMAGE_SIGNATURE);
        let manifest = parse_for(Platform::AppImage, &signed, "preview", APPIMAGE_KEY).unwrap();
        let mut header = [0u8; 64];
        header[..11].copy_from_slice(b"\x7fELF\x02\x01\x01\x00AI\x02");
        header[16..21].copy_from_slice(&[3, 0, 62, 0, 1]);
        header[52] = 64;
        verify_package(&manifest, &header, APPIMAGE_KEY).unwrap();
        assert_eq!(
            manifest.raw["platforms"][Platform::AppImage.target()]["url"],
            manifest.url
        );
        assert!(parse_windows(&signed, "preview", APPIMAGE_KEY).is_err());
        assert!(
            parse_for(
                Platform::AppImage,
                &envelope(PREVIEW_PAYLOAD, PREVIEW_SIGNATURE),
                "preview",
                PREVIEW_KEY
            )
            .is_err()
        );
        assert!(parse_for(Platform::AppImage, &signed, "stable", APPIMAGE_KEY).is_err());
        assert!(parse_for(Platform::AppImage, &signed, "preview", STABLE_KEY).is_err());
        assert!(verify_package(&manifest, &header, STABLE_KEY).is_err());
        assert!(!appimage_header(&header[..63]));
        for offset in [0, 4, 5, 8, 10, 18, 52] {
            let mut other = header;
            other[offset] ^= 1;
            assert!(!appimage_header(&other));
        }
        header[63] ^= 1;
        assert!(verify_package(&manifest, &header, APPIMAGE_KEY).is_err());
    }

    #[test]
    fn appimage_asset_is_unique_and_cannot_be_a_different_release_or_archive() {
        for invalid in [
            APPIMAGE_PAYLOAD.replace("amd64.AppImage", "arm64.AppImage"),
            APPIMAGE_PAYLOAD.replace(".AppImage", ".AppImage.tar.gz"),
            APPIMAGE_PAYLOAD.replace(".AppImage", ".AppImage?x"),
            APPIMAGE_PAYLOAD.replace("/v1.2.3-", "/v1.2.4-"),
            APPIMAGE_PAYLOAD.replace(r#""size":64"#, r#""size":63"#),
            APPIMAGE_PAYLOAD.replace(r#""size":64"#, r#""size":268435457"#),
        ] {
            let (payload, raw) = strict_json::<Payload>(invalid.as_bytes()).unwrap();
            assert!(validate_payload(Platform::AppImage, payload, raw, "preview").is_err());
        }
        for extra in [APPIMAGE_PAYLOAD, PREVIEW_PAYLOAD] {
            let (_, fields) = extra.split_once(r#""platforms":{"#).unwrap();
            let duplicate = format!(
                "{},{}",
                APPIMAGE_PAYLOAD.strip_suffix("}}").unwrap(),
                fields
            );
            assert!(strict_json::<Payload>(duplicate.as_bytes()).is_err());
        }
    }

    #[test]
    fn real_tauri_signatures_for_both_channels() {
        validate_keys(STABLE_KEY, PREVIEW_KEY).unwrap();
        for (channel, key, payload, signature, version) in [
            (
                "stable",
                STABLE_KEY,
                STABLE_PAYLOAD,
                STABLE_SIGNATURE,
                "1.2.3",
            ),
            (
                "preview",
                PREVIEW_KEY,
                PREVIEW_PAYLOAD,
                PREVIEW_SIGNATURE,
                "1.2.3-preview.1",
            ),
        ] {
            let manifest = parse_windows(&envelope(payload, signature), channel, key).unwrap();
            assert_eq!(manifest.version, version);
            assert_eq!(manifest.notes, "Upgrade\nNotes");
            assert_eq!(
                manifest.raw,
                serde_json::from_str::<Value>(payload).unwrap()
            );
            assert_eq!(
                manifest.url,
                manifest.raw["platforms"][Platform::Nsis.target()]["url"]
            );
            verify_package(&manifest, PACKAGE, key).unwrap();
        }
    }

    #[test]
    fn channel_key_isolation_requires_distinct_ids_and_ed25519_keys() {
        assert!(validate_keys("", PREVIEW_KEY).is_err());
        assert!(validate_keys(STABLE_KEY, STABLE_KEY).is_err());
        let encode_key = |bytes: &[u8]| {
            STANDARD.encode(format!(
                "untrusted comment: minisign public key: 1234\n{}\n",
                STANDARD.encode(bytes)
            ))
        };
        let mut bytes = decode_key(STABLE_KEY).unwrap().1;
        bytes[2] ^= 1;
        assert!(decode_key(&encode_key(&bytes)).is_ok());
        assert!(validate_keys(STABLE_KEY, &encode_key(&bytes)).is_err());
        bytes[2] ^= 1;
        bytes[10..].copy_from_slice(&decode_key(PREVIEW_KEY).unwrap().1[10..]);
        assert!(validate_keys(STABLE_KEY, &encode_key(&bytes)).is_err());
        bytes[10..].fill(0);
        assert!(validate_keys(&encode_key(&bytes), PREVIEW_KEY).is_err());
        let signed = envelope(STABLE_PAYLOAD, STABLE_SIGNATURE);
        assert!(parse_windows(&signed, "preview", STABLE_KEY).is_err());
        assert!(
            parse_windows(&signed, "stable", PREVIEW_KEY)
                .unwrap_err()
                .contains("签名")
        );
    }

    #[test]
    fn signed_wrong_platform_and_signed_version_mismatches_are_rejected() {
        let wrong_platform = STABLE_PAYLOAD.replace("windows-x86_64-nsis", "windows-x86_64-msi");
        let signed = envelope(&wrong_platform, OTHER_PLATFORM_SIGNATURE);
        assert_eq!(
            parse_windows(&signed, "stable", STABLE_KEY).unwrap_err(),
            INVALID
        );
        let signed = envelope(STABLE_PAYLOAD, OTHER_VERSION_SIGNATURE);
        assert!(
            parse_windows(&signed, "stable", STABLE_KEY)
                .unwrap_err()
                .contains("版本")
        );
        let mut manifest = parse_windows(
            &envelope(STABLE_PAYLOAD, STABLE_SIGNATURE),
            "stable",
            STABLE_KEY,
        )
        .unwrap();
        manifest.signature = OTHER_INSTALLER_VERSION_SIGNATURE.into();
        assert!(
            verify_package(&manifest, PACKAGE, STABLE_KEY)
                .unwrap_err()
                .contains("版本")
        );
    }

    fn tampered_signature(encoded: &str) -> String {
        let text = String::from_utf8(STANDARD.decode(encoded).unwrap()).unwrap();
        let mut lines: Vec<_> = text.lines().map(str::to_owned).collect();
        let mut global = STANDARD.decode(&lines[3]).unwrap();
        global[0] ^= 1;
        lines[3] = STANDARD.encode(global);
        STANDARD.encode(lines.join("\n"))
    }

    #[test]
    fn altered_payload_and_signatures_fail_authentication() {
        for signed in [
            envelope(
                &STABLE_PAYLOAD.replace("Upgrade", "Something"),
                STABLE_SIGNATURE,
            ),
            envelope(STABLE_PAYLOAD, &tampered_signature(STABLE_SIGNATURE)),
        ] {
            assert_eq!(
                parse_windows(&signed, "stable", STABLE_KEY).unwrap_err(),
                SIGNATURE
            );
        }
        let mut manifest = parse_windows(
            &envelope(STABLE_PAYLOAD, STABLE_SIGNATURE),
            "stable",
            STABLE_KEY,
        )
        .unwrap();
        manifest.signature = tampered_signature(&manifest.signature);
        assert_eq!(
            verify_package(&manifest, PACKAGE, STABLE_KEY).unwrap_err(),
            SIGNATURE
        );
    }

    #[test]
    fn installer_requires_length_header_digest_and_signature() {
        let mut manifest = parse_windows(
            &envelope(STABLE_PAYLOAD, STABLE_SIGNATURE),
            "stable",
            STABLE_KEY,
        )
        .unwrap();
        let mut changed = PACKAGE.to_vec();
        changed[2] ^= 1;
        for corrupt in [&PACKAGE[1..], &changed] {
            assert_eq!(
                verify_package(&manifest, corrupt, STABLE_KEY).unwrap_err(),
                "安装包校验失败。"
            );
        }
        manifest.sha256 = sha256(&changed);
        assert_eq!(
            verify_package(&manifest, &changed, STABLE_KEY).unwrap_err(),
            SIGNATURE
        );
        changed[0] = b'X';
        manifest.sha256 = sha256(&changed);
        assert_eq!(
            verify_package(&manifest, &changed, STABLE_KEY).unwrap_err(),
            "安装包校验失败。"
        );
    }

    #[test]
    fn only_supported_versions_and_matching_channels() {
        assert!(valid_version("65535.65535.65535", "stable"));
        assert!(valid_version("0.0.0-preview.65535", "preview"));
        for v in [
            "1.2.3+build",
            "v1.2.3",
            "1.2",
            "1.2.03",
            "1.2.3-preview.0",
            "1.2.3-preview.01",
            "1.2.3-preview.1.rc",
            "1.2.3-preview.65536",
            "1.2.3-preview.2+build",
            "65536.0.1",
            "0.65536.1",
            "1.2.65536",
        ] {
            assert!(
                !valid_version(v, "stable") && !valid_version(v, "preview"),
                "{v}"
            );
        }
        assert!(!valid_version("1.2.3", "preview"));
        assert!(!valid_version("1.2.3-preview.1", "stable"));
        assert!(!valid_version("1.2.3", "beta"));
    }

    #[test]
    fn notes_are_plain_text_bounded_by_bytes() {
        assert!(valid_notes("说明\n> 提醒"));
        assert!(valid_notes(&"a".repeat(16384)));
        assert!(!valid_notes(&"中".repeat(5462)));
        for notes in [
            "",
            " \n",
            "<b>",
            "x\r\n",
            "x\0",
            "a\u{202e}b",
            "a\u{2069}b",
            "\t",
        ] {
            assert!(!valid_notes(notes));
        }
    }

    #[test]
    fn deny_ambiguous_schema_and_unexpected_release_assets() {
        let duplicate = STABLE_PAYLOAD.replacen('{', r#"{"version":"1.2.3","#, 1);
        let extra = STABLE_PAYLOAD.replacen('{', r#"{"new":0,"#, 1);
        for invalid in [duplicate, extra] {
            assert!(strict_json::<Payload>(invalid.as_bytes()).is_err());
        }
        assert!(strict_json::<Envelope>(br#"["manifest","signature"]"#).is_err());
        assert!(parse_windows(&vec![b' '; 65537], "stable", STABLE_KEY).is_err());
        for invalid in [
            STABLE_PAYLOAD.replace("github.com", "github.com.invalid"),
            STABLE_PAYLOAD.replace("https://", "http://"),
            STABLE_PAYLOAD.replace("setup.exe", "setup.exe?download=1"),
            STABLE_PAYLOAD.replace("/v1.2.3/", "/v1.2.4/"),
            STABLE_PAYLOAD.replace(r#""size":22"#, r#""size":134217729"#),
            STABLE_PAYLOAD.replace(r#""size":22"#, r#""size":0"#),
            STABLE_PAYLOAD.replace(r#""sha256":""#, r#""sha256":"Z"#),
        ] {
            let (payload, raw) = strict_json::<Payload>(invalid.as_bytes()).unwrap();
            assert!(validate_payload(Platform::Nsis, payload, raw, "stable").is_err());
        }
    }
}
