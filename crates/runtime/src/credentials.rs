//! The host binds a vault entry to an endpoint and a model (legacy) or an
//! approved provider catalog. Only opaque credential references enter SQLite.
use crate::responses::validate_service;
use thousandponds_core::{Provider, RuntimeService, Store};
use uuid::Uuid;
use zeroize::Zeroizing;

#[cfg(target_os = "linux")]
const UNAVAILABLE: &str = "系统凭证库不可用，请在「全局设置」→「运行设置」检查凭证库和访问授权。";
#[cfg(not(target_os = "linux"))]
const UNAVAILABLE: &str = "系统凭证库不可用，请检查系统凭据与访问授权";
const INVALID: &str = "服务配置与凭证不匹配，请重新配置";

/// No Clone, Debug, Display or serialization: never put the key in an IPC reply.
pub struct ApiKey {
    secret: Zeroizing<String>,
    destination: Option<(String, String)>,
}

impl ApiKey {
    pub fn new(value: String) -> Result<Self, String> {
        let value = Zeroizing::new(value);
        if value.is_empty() || value.len() > 4096 || !value.bytes().all(|c| c.is_ascii_graphic()) {
            return Err("请输入有效的 API Key，不含空格或换行".into());
        }
        Ok(Self {
            secret: value,
            destination: None,
        })
    }

    pub(crate) fn expose(&self) -> &str {
        &self.secret
    }

    pub(crate) fn check_destination(&self, url: &str, model: &str) -> Result<(), String> {
        let canonical = validate_service(url, model)?;
        let mismatch = self
            .destination
            .as_ref()
            .is_some_and(|(saved_url, saved_model)| saved_url != url || saved_model != model);
        if mismatch
            || canonical != url
            || url.contains(self.expose())
            || model.contains(self.expose())
        {
            return Err(INVALID.into());
        }
        Ok(())
    }
}

pub trait Vault: Send + Sync {
    fn supported(&self) -> bool;
    fn save(&self, url: &str, model: &str, key: ApiKey) -> Result<String, String>;
    fn read(&self, credential_ref: &str, url: &str, model: &str) -> Result<ApiKey, String>;
    fn delete(&self, credential_ref: &str) -> Result<(), String>;
}

// Bind the key to the whole approved model set without exceeding the Windows
// credential size limit. Changing the display name or default needs no new key.
pub(crate) fn provider_scope(p: &Provider) -> String {
    use aws_lc_rs::digest::{Context, SHA256};
    use std::fmt::Write;
    let mut hash = Context::new(&SHA256);
    let mut models: Vec<_> = p
        .models
        .iter()
        .chain(&p.custom_models)
        .map(String::as_str)
        .collect();
    models.sort_unstable();
    for value in [p.id.as_str(), p.protocol.as_str()]
        .into_iter()
        .chain(models)
    {
        hash.update(value.as_bytes());
        hash.update(&[0]);
    }
    let mut scope = String::from("provider-v1-");
    for b in hash.finish().as_ref() {
        write!(&mut scope, "{b:02x}").unwrap();
    }
    scope
}

pub(crate) fn service_key(
    store: &Store,
    vault: &dyn Vault,
    bound: &RuntimeService,
) -> Result<ApiKey, String> {
    let service = &bound.service;
    let Some(id) = &service.provider_id else {
        return vault.read(&bound.credential_ref, &service.url, &service.model);
    };
    let current = store.runtime_provider(id).map_err(|_| INVALID)?;
    let p = current.provider;
    if bound.credential_ref != current.credential_ref
        || p.url != service.url
        || p.protocol != service.protocol
        || !p.has_model(&service.model)
    {
        return Err(INVALID.into());
    }
    let mut key = vault.read(&bound.credential_ref, &p.url, &provider_scope(&p))?;
    // Narrow this worker's copy to the selected model for the transport.
    key.destination = Some((service.url.clone(), service.model.clone()));
    key.check_destination(&service.url, &service.model)?;
    Ok(key)
}

pub struct Keychain;

fn check_reference(reference: &str) -> Result<(), String> {
    let id = Uuid::parse_str(reference).map_err(|_| INVALID.to_owned())?;
    if id.get_version_num() != 4 || id.to_string() != reference {
        return Err(INVALID.into());
    }
    Ok(())
}

// All three fields reject NUL. Keep the destination inside Keychain so a changed
// SQLite URL cannot redirect a key, even if the credential reference is intact.
fn seal(url: &str, model: &str, key: &ApiKey) -> Result<Zeroizing<Vec<u8>>, String> {
    key.check_destination(url, model)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(
        url.len() + model.len() + key.expose().len() + 2,
    ));
    bytes.extend_from_slice(url.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(model.as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(key.expose().as_bytes());
    Ok(bytes)
}

fn unseal(bytes: &[u8], url: &str, model: &str) -> Result<ApiKey, String> {
    let mut fields = std::str::from_utf8(bytes)
        .map_err(|_| INVALID.to_owned())?
        .splitn(3, '\0');
    if fields.next() != Some(url) || fields.next() != Some(model) {
        return Err(INVALID.into());
    }
    let mut key = ApiKey::new(fields.next().ok_or(INVALID)?.to_owned())?;
    key.destination = Some((url.to_owned(), model.to_owned()));
    key.check_destination(url, model)?;
    Ok(key)
}

impl Vault for Keychain {
    fn supported(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            platform::supported()
        }
        #[cfg(not(target_os = "linux"))]
        {
            cfg!(any(target_os = "macos", windows))
        }
    }

    fn save(&self, url: &str, model: &str, key: ApiKey) -> Result<String, String> {
        let value = seal(url, model, &key)?;
        let reference = Uuid::new_v4().to_string();
        platform::set(&reference, &value)?;
        Ok(reference)
    }

    fn read(&self, reference: &str, url: &str, model: &str) -> Result<ApiKey, String> {
        check_reference(reference)?;
        let bytes = Zeroizing::new(platform::get(reference)?);
        unseal(&bytes, url, model)
    }

    fn delete(&self, reference: &str) -> Result<(), String> {
        check_reference(reference)?;
        platform::delete(reference)
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::UNAVAILABLE;
    use security_framework::passwords::{self, PasswordOptions};

    const SERVICE: &str = "thousandponds.responses.v1";
    const ERR_SEC_ITEM_NOT_FOUND: i32 = -25300;

    pub fn set(reference: &str, value: &[u8]) -> Result<(), String> {
        passwords::set_generic_password(SERVICE, reference, value).map_err(|_| UNAVAILABLE.into())
    }

    pub fn get(reference: &str) -> Result<Vec<u8>, String> {
        passwords::generic_password(PasswordOptions::new_generic_password(SERVICE, reference))
            .map_err(|_| UNAVAILABLE.into())
    }

    pub fn delete(reference: &str) -> Result<(), String> {
        match passwords::delete_generic_password(SERVICE, reference) {
            Ok(()) => Ok(()),
            // A previous cleanup may have finished before SQLite was updated.
            Err(e) if e.code() == ERR_SEC_ITEM_NOT_FOUND => Ok(()),
            Err(_) => Err(UNAVAILABLE.into()),
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{INVALID, UNAVAILABLE};
    use std::ptr::null_mut;
    use windows_sys::Win32::{
        Foundation::{ERROR_NOT_FOUND, GetLastError},
        Security::Credentials::{
            CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
            CREDENTIALW, CredDeleteW, CredFree, CredReadW, CredWriteW,
        },
    };
    use zeroize::Zeroize;

    // Only access our own randomly named entries. Never enumerate the user's vault.
    fn target(reference: &str) -> Vec<u16> {
        format!("thousandponds.responses.v1/{reference}\0")
            .encode_utf16()
            .collect()
    }

    pub fn set(reference: &str, value: &[u8]) -> Result<(), String> {
        if value.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
            return Err("地址、模型与密钥合计超过 Windows 凭据管理器的单项容量。".into());
        }
        let mut name = target(reference);
        let entry = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: name.as_mut_ptr(),
            CredentialBlobSize: value.len() as u32,
            CredentialBlob: value.as_ptr().cast_mut(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: CredWriteW copies the generic binary payload synchronously.
        // The name and sealed, endpoint-bound value outlive the call.
        if unsafe { CredWriteW(&entry, 0) } == 0 {
            return Err(UNAVAILABLE.into());
        }
        Ok(())
    }

    pub fn get(reference: &str) -> Result<Vec<u8>, String> {
        let mut entry = null_mut();
        // SAFETY: on success Win32 returns a single owned block including the blob.
        // Copy only its declared bytes, wipe the OS copy and free that block once.
        unsafe {
            if CredReadW(target(reference).as_ptr(), CRED_TYPE_GENERIC, 0, &mut entry) == 0 {
                return Err(UNAVAILABLE.into());
            }
            let size = (*entry).CredentialBlobSize;
            let data = (*entry).CredentialBlob;
            let result = if data.is_null() || !(1..=CRED_MAX_CREDENTIAL_BLOB_SIZE).contains(&size) {
                Err(INVALID.into())
            } else {
                let blob = std::slice::from_raw_parts_mut(data, size as usize);
                let saved = blob.to_vec();
                blob.zeroize();
                Ok(saved)
            };
            CredFree(entry.cast());
            result
        }
    }

    pub fn delete(reference: &str) -> Result<(), String> {
        let name = target(reference);
        // SAFETY: name remains live and NUL-terminated. Check the same thread's
        // error immediately so repeated cleanup of a missing entry is harmless.
        if unsafe {
            CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0) != 0
                || GetLastError() == ERROR_NOT_FOUND
        } {
            Ok(())
        } else {
            Err(UNAVAILABLE.into())
        }
    }
}

#[cfg(target_os = "linux")]
pub use platform::{SecretTool, secret_tool_status};

#[cfg(target_os = "linux")]
#[path = "credentials/linux.rs"]
mod platform;

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
mod platform {
    use super::UNAVAILABLE;

    pub fn set(_: &str, _: &[u8]) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }
    pub fn get(_: &str) -> Result<Vec<u8>, String> {
        Err(UNAVAILABLE.into())
    }
    pub fn delete(_: &str) -> Result<(), String> {
        Err(UNAVAILABLE.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const URL: &str = "https://example.invalid/v1/responses";
    const SECRET: &str = "fixture-private-value";

    #[test]
    fn key_is_bound_to_exact_endpoint_and_model() {
        let key = ApiKey::new(SECRET.into()).unwrap();
        let bytes = seal(URL, "model", &key).unwrap();
        let scoped = unseal(&bytes, URL, "model").unwrap();
        assert!(scoped.expose() == SECRET);
        assert!(scoped.check_destination(URL, "other").is_err());
        assert!(
            scoped
                .check_destination("https://other.invalid/", "model")
                .is_err()
        );
        for (url, model) in [
            (URL, "other"),
            ("https://other.invalid/v1/responses", "model"),
            ("https://example.invalid/v2/responses", "model"),
        ] {
            assert!(matches!(unseal(&bytes,url,model), Err(e) if !e.contains(SECRET)));
        }
        assert!(seal(&format!("{URL}/{SECRET}"), "model", &key).is_err());
        assert!(seal(URL, SECRET, &key).is_err());
        assert!(unseal(&bytes[..4], URL, "model").is_err());
        assert!(unseal(&[255], URL, "model").is_err());
    }

    #[test]
    fn provider_credentials_are_bound_to_identity_protocol_and_approved_models() {
        use thousandponds_core::Protocol;
        let mut provider = Provider {
            id: Uuid::new_v4().to_string(),
            name: "供应商".into(),
            protocol: Protocol::Openai,
            url: URL.into(),
            models: vec!["a".into(), "b".into()],
            custom_models: vec!["c".into()],
            default_model: "a".into(),
            is_default: true,
        };
        let key = ApiKey::new(SECRET.into()).unwrap();
        let bytes = seal(URL, &provider_scope(&provider), &key).unwrap();
        provider.models.reverse();
        provider.default_model = "c".into();
        assert!(unseal(&bytes, URL, &provider_scope(&provider)).is_ok());
        for modified in [
            Provider {
                id: Uuid::new_v4().to_string(),
                ..provider.clone()
            },
            Provider {
                protocol: Protocol::Claude,
                ..provider.clone()
            },
            Provider {
                custom_models: vec!["untrusted".into()],
                ..provider.clone()
            },
        ] {
            assert!(unseal(&bytes, URL, &provider_scope(&modified)).is_err());
        }
    }

    #[test]
    fn invalid_secrets_and_references_fail_without_reflection() {
        for s in ["", "a b", "a\rb", "a\nb", "a\0b", "密钥", &"a".repeat(4097)] {
            assert!(ApiKey::new(s.into()).is_err());
        }
        assert!(check_reference(&Uuid::new_v4().to_string()).is_ok());
        for reference in ["", "123", SECRET, "00000000-0000-0000-0000-000000000000"] {
            assert!(matches!(check_reference(reference),Err(e) if !e.contains(SECRET)));
        }
    }

    #[cfg(windows)]
    #[test]
    fn reject_oversize_sealed_credential_before_accessing_the_vault() {
        let key = ApiKey::new("x".repeat(2560)).unwrap();
        let error = Keychain.save(URL, "fixture", key).unwrap_err();
        assert!(error.contains("容量"));
        assert!(!error.contains("xxx"));
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    #[ignore = "creates and deletes a synthetic system credential"]
    fn native_keychain_round_trip() {
        struct Entry(String);
        impl Drop for Entry {
            fn drop(&mut self) {
                let _ = Keychain.delete(&self.0);
            }
        }
        let key = ApiKey::new(SECRET.into()).unwrap();
        let entry = Entry(Keychain.save(URL, "fixture", key).unwrap());
        assert!(matches!(Keychain.read(&entry.0,URL,"fixture"),Ok(k) if k.expose()==SECRET));
        assert!(Keychain.read(&entry.0, URL, "different").is_err());
        Keychain.delete(&entry.0).unwrap();
        assert!(Keychain.read(&entry.0, URL, "fixture").is_err());
        // secret-tool clear returns a nonzero exit code for an absent entry.
        #[cfg(not(target_os = "linux"))]
        Keychain.delete(&entry.0).unwrap();
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    #[test]
    fn unsupported_platform_never_uses_a_plaintext_or_mock_fallback() {
        #[cfg(target_os = "linux")]
        if platform::supported() {
            return;
        }
        assert!(!Keychain.supported());
        let key = ApiKey::new(SECRET.into()).unwrap();
        assert_eq!(Keychain.save(URL, "model", key).unwrap_err(), UNAVAILABLE);
        let reference = Uuid::new_v4().to_string();
        assert!(matches!(Keychain.read(&reference,URL,"model"),Err(e) if e==UNAVAILABLE));
        assert_eq!(Keychain.delete(&reference).unwrap_err(), UNAVAILABLE);
    }
}
