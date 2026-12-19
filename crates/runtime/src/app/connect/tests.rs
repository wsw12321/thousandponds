use super::*;
use crate::{
    app::Autostart,
    cli::CliGrants,
    credentials::{ApiKey, Vault, provider_scope},
    worker::Worker,
};
use std::{
    collections::HashMap,
    net::TcpStream,
    sync::atomic::{AtomicBool, Ordering},
    thread,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const KEY: &str = "synthetic-opaque-connect-key";

fn config() -> Value {
    json!({"app_id":"thousandponds","app_name":"千潭阁","base_url":"https://ai.water555.com/v1","api_key":KEY,"expires_at":null})
}

#[test]
fn only_accept_the_pinned_identity_gateway_and_live_key() {
    let check = |value: Value| gateway::validate(value.to_string().as_bytes());
    assert!(check(config()).is_ok());
    let mut future = config();
    future["expires_at"] = json!("2999-04-23T01:23:45.123456Z");
    assert!(check(future).is_ok());
    for (field, value) in [
        ("app_id", "thirdparty_thousandponds"),
        ("app_name", "千潭阁 "),
        ("base_url", "https://codex.water555.com/v1"),
        ("base_url", "https://ai.water555.com.evil.invalid/v1"),
        ("base_url", "https://ai.water555.com@evil.invalid/v1"),
        ("base_url", "https://ai.water555.com:8443/v1"),
        ("base_url", "https://ai.water555.com/v1/"),
        ("base_url", "https://ai.water555.com/v1#fragment"),
        ("base_url", "https://ai.water555.com/v1?next=foo"),
        ("base_url", "http://ai.water555.com/v1"),
        ("api_key", ""),
        ("api_key", "secret\nvalue"),
        ("expires_at", "1970-01-01T00:00:00Z"),
        ("expires_at", "never"),
    ] {
        let mut bad = config();
        bad[field] = json!(value);
        assert!(matches!(check(bad), Err(e) if !e.contains(KEY)));
    }
    let mut missing = config();
    missing.as_object_mut().unwrap().remove("expires_at");
    assert!(check(missing).is_err());
}

#[tokio::test(flavor = "current_thread")]
async fn neither_exchange_nor_discovery_follows_redirects_retries_or_reflects_secrets() {
    use tokio::net::TcpListener;
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let gateway = Gateway::Fixture(addr.port());
    let redirect = format!("307 Temporary Redirect\r\nLocation: http://{addr}/another");
    let valid = config().to_string();
    let leak = json!({"data":[{"id":KEY}]}).to_string();
    for responses in [
        vec![(&redirect[..], KEY)],
        vec![("410 Gone", KEY)],
        vec![("200 OK", &valid), (&redirect, KEY)],
        vec![("200 OK", &valid), ("401 Unauthorized", KEY)],
        vec![("200 OK", &valid), ("200 OK", &leak)],
        vec![("200 OK", &valid), ("200 OK", r#"{"data":[]}"#)],
    ] {
        let exchange = gateway.exchange("fixture-code", "fixture-verifier");
        let serve = async {
            for (status, body) in responses {
                let (mut socket, _) = server.accept().await.unwrap();
                let mut buffer = [0; 4096];
                assert!(socket.read(&mut buffer).await.unwrap() > 0);
                let reply = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
            tokio::join!(exchange, serve)
        })
        .await
        .unwrap();
        assert!(matches!(result, Err(e) if !e.contains(KEY) && !e.contains("fixture-")));
    }
}

#[test]
fn failed_launch_concurrency_stale_cancel_and_expiry_release_the_listener() {
    let session = Connect::default();
    let start = |ttl| session.start(Gateway::Production, |_| true, ttl).unwrap();
    assert!(session.start(Gateway::Production, |_| false, TTL).is_err());
    let first = start(TTL);
    let old = first["connectionId"].as_str().unwrap();
    assert!(
        session
            .start(Gateway::Production, |_| panic!(), TTL)
            .is_err()
    );
    session.cancel(Some(old));
    assert!(session.status(old).is_err());
    let second = start(Duration::from_millis(150));
    let id = second["connectionId"].as_str().unwrap();
    session.cancel(Some(old));
    assert!(session.status(id).unwrap()["connectModels"].is_null());
    let url = Url::parse(second["redirectOrigin"].as_str().unwrap()).unwrap();
    let addr = url.socket_addrs(|| None).unwrap()[0];
    let start = Instant::now();
    // No polling by the WebView. The host timer must expire the attempt itself.
    while TcpStream::connect(addr).is_ok() {
        assert!(start.elapsed() < Duration::from_secs(3));
        thread::sleep(Duration::from_millis(20));
    }
    assert!(session.take(id).is_err());
}

#[derive(Default)]
struct VaultFixture {
    locked: AtomicBool,
    entries: Mutex<HashMap<String, (String, String)>>,
}

impl Vault for VaultFixture {
    fn supported(&self) -> bool {
        true
    }
    fn save(&self, url: &str, scope: &str, key: ApiKey) -> Result<String, String> {
        assert!(key.expose() == KEY);
        key.check_destination(url, scope)?;
        if self.locked.load(Ordering::Relaxed) {
            return Err("凭证库已锁定".into());
        }
        let id = Uuid::new_v4().to_string();
        self.entries
            .lock()
            .unwrap()
            .insert(id.clone(), (url.into(), scope.into()));
        Ok(id)
    }
    fn read(&self, reference: &str, url: &str, scope: &str) -> Result<ApiKey, String> {
        assert!(
            !self.locked.load(Ordering::Relaxed),
            "unexpected credential read"
        );
        assert_eq!(
            self.entries.lock().unwrap().get(reference),
            Some(&(url.into(), scope.into()))
        );
        ApiKey::new(KEY.into())
    }
    fn delete(&self, id: &str) -> Result<(), String> {
        self.entries.lock().unwrap().remove(id);
        Ok(())
    }
}

struct Login;
impl Autostart for Login {
    fn enabled(&self) -> Option<bool> {
        None
    }
    fn set_enabled(&self, _: bool) -> Result<(), String> {
        unreachable!()
    }
}

fn open_desktop(path: &std::path::Path, vault: &Arc<VaultFixture>) -> Desktop {
    Desktop::start(path, Login, vault.clone(), |store, vault| {
        let cli = CliGrants::unavailable();
        Ok((
            Worker::start(store, vault, cli.clone(), Default::default())?,
            Box::new(cli),
        ))
    })
    .unwrap()
}

#[test]
fn native_connect_pins_all_destinations_without_reusing_a_preview_9_key() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Arc::new(VaultFixture::default());
    let desktop = open_desktop(&dir.path().join("private"), &vault);
    let mut provider = json!({
        "op":"save_provider", "id":null, "name":"百川阁", "protocol":"openai",
        "url":"https://codex.water555.com/v1", "apiKey":KEY, "isDefault":true,
        "models":["model-a"], "customModels":[], "defaultModel":"model-a"
    });
    let saved = desktop.dispatch(provider.clone());
    assert_eq!(saved["ok"], true);
    let before = desktop.dispatch(json!({"op":"snapshot"}))["snapshot"]["providers"].clone();
    // Fail on any credential read, before a regression could send a request.
    vault.locked.store(true, Ordering::Relaxed);
    let mut opened = String::new();
    desktop
        .start_connect(|url| {
            opened.push_str(url);
            true
        })
        .unwrap();
    desktop.cancel_connect();
    assert_eq!(
        opened.split_once('?').unwrap().0,
        "https://ai.water555.com/connect/authorize"
    );
    let (exchange, models) = Gateway::Production.endpoints();
    assert_eq!(exchange, "https://ai.water555.com/api/connect/exchange");
    assert_eq!(models, "https://ai.water555.com/v1/models");

    provider["id"] = saved["id"].clone();
    provider["url"] = json!("https://ai.water555.com/v1");
    provider["apiKey"] = json!("");
    let fetch = json!({
        "op":"fetch_models", "id":saved["id"], "protocol":"openai",
        "url":provider["url"], "apiKey":""
    });
    for request in [fetch, provider] {
        let result = desktop.dispatch(request);
        assert_eq!(result["ok"], false);
        assert!(
            result["error"]
                .as_str()
                .unwrap()
                .contains("重新填写 API Key")
        );
    }
    assert_eq!(
        desktop.dispatch(json!({"op":"snapshot"}))["snapshot"]["providers"],
        before
    );
    assert_eq!(vault.entries.lock().unwrap().len(), 1);
    desktop.shutdown();
}

#[test]
fn owner_save_is_one_shot_validated_and_atomic_across_vault_and_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("private");
    let vault = Arc::new(VaultFixture::default());
    let desktop = open_desktop(&path, &vault);
    let prepare = || {
        let mut grant = gateway::validate(config().to_string().as_bytes()).unwrap();
        grant.models = vec!["model-a".into()];
        let id = Uuid::new_v4().to_string();
        *desktop.connect.0.lock().unwrap() = Some(Attempt {
            id: id.clone(),
            deadline: Instant::now() + TTL,
            result: Some(Ok(grant)),
            _cancel: oneshot::channel().0,
        });
        json!({"op":"save_connect","name":"百川阁","connectionId":id,"defaultModel":"model-a"})
    };
    let request = prepare();
    let saved = desktop.dispatch(request.clone());
    assert_eq!(saved["ok"], true);
    assert_eq!(desktop.dispatch(request)["ok"], false);
    let provider = desktop
        .store
        .runtime_provider(saved["id"].as_str().unwrap())
        .unwrap();
    assert!(provider.provider.is_default);
    assert_eq!(
        provider.provider.url,
        "https://ai.water555.com/v1/responses"
    );
    vault
        .read(
            &provider.credential_ref,
            &provider.provider.url,
            &provider_scope(&provider.provider),
        )
        .unwrap();
    let original = desktop.dispatch(json!({"op":"snapshot"}))["snapshot"]["providers"].clone();
    assert!(!original.to_string().contains(KEY));
    assert!(!original.to_string().contains(&provider.credential_ref));

    let mut forged = prepare();
    forged["defaultModel"] = json!("unlisted");
    assert_eq!(desktop.dispatch(forged)["ok"], false);
    vault.locked.store(true, Ordering::Relaxed);
    let locked = prepare();
    assert_eq!(desktop.dispatch(locked.clone())["ok"], false);
    vault.locked.store(false, Ordering::Relaxed);
    assert_eq!(desktop.dispatch(locked)["ok"], false);

    let db = rusqlite::Connection::open(path.join("thousandponds.sqlite3")).unwrap();
    db.execute_batch("CREATE TRIGGER reject_write BEFORE INSERT ON providers BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert_eq!(desktop.dispatch(prepare())["ok"], false);
    assert_eq!(vault.entries.lock().unwrap().len(), 1);
    assert_eq!(
        desktop.dispatch(json!({"op":"snapshot"}))["snapshot"]["providers"],
        original
    );
    let pending = prepare();
    desktop.shutdown();
    assert_eq!(desktop.dispatch(pending)["ok"], false);
    for entry in std::fs::read_dir(&path).unwrap().flatten().filter(|e| {
        e.file_name()
            .to_string_lossy()
            .starts_with("thousandponds.sqlite3")
    }) {
        let bytes = std::fs::read(entry.path()).unwrap();
        assert!(!bytes.windows(KEY.len()).any(|b| b == KEY.as_bytes()));
    }
}
