use super::*;
use Protocol::{Claude, Openai, OpenaiChat};
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
};

const KEY: &str = "synthetic-discovery-key";

#[test]
fn codex_reconstructs_the_persisted_responses_endpoint_once() {
    use thousandponds_core::{Provider, Store};
    use uuid::Uuid;

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("providers.sqlite3")).unwrap();
    let key = ApiKey::new(KEY.into()).unwrap();
    for (input, expected) in [
        ("HTTPS://EXAMPLE.invalid:443/", "https://example.invalid/v1"),
        ("https://example.invalid/v1/", "https://example.invalid/v1"),
        (
            "https://example.invalid/responses/",
            "https://example.invalid",
        ),
        (
            "https://example.invalid/v1/responses",
            "https://example.invalid/v1",
        ),
        (
            "https://example.invalid/custom/infer/",
            "https://example.invalid/custom/infer",
        ),
        (
            "https://example.invalid:8443/p%20x/v1/responses/",
            "https://example.invalid:8443/p%20x/v1",
        ),
    ] {
        let (url, models) = endpoints(Openai, input).unwrap();
        assert_eq!(models, format!("{expected}/models"));
        let provider = Provider {
            id: Uuid::new_v4().to_string(),
            name: "Fixture".into(),
            protocol: Openai,
            url,
            models: vec!["model".into()],
            custom_models: vec![],
            default_model: "model".into(),
            is_default: true,
        };
        store
            .save_provider(&provider, &Uuid::new_v4().to_string(), None, true)
            .unwrap();
        let owner = store
            .create_with_provider(None, "助手", false, None, None, true)
            .unwrap();
        let bound = store
            .runtime_service(owner.service_id.as_deref().unwrap())
            .unwrap();
        let service = bound.service;
        assert_eq!(service.url, provider.url);
        key.check_destination(&service.url, &service.model).unwrap();
        let base = codex_base_url(&service.url).unwrap();
        assert_eq!(base, expected);
        assert_eq!(format!("{base}/responses"), service.url);
        assert_eq!(
            store.runtime_provider(&provider.id).unwrap().provider.url,
            service.url
        );
    }
}

#[test]
fn codex_retains_explicit_legacy_bases_and_only_removes_the_endpoint_suffix() {
    for base in [
        "https://example.invalid/v1",
        "https://example.invalid:8443/tenant/v1",
        "https://[::1]:8443/fleet/tenant%2D1/v1",
    ] {
        for suffix in ["", "/", "/responses", "/responses/"] {
            assert_eq!(codex_base_url(&format!("{base}{suffix}")).unwrap(), base);
        }
    }
    assert_eq!(
        codex_base_url("https://example.invalid/responses/").unwrap(),
        "https://example.invalid"
    );
}

#[test]
fn codex_rejects_unknown_legacy_routes_and_conflicting_or_unsafe_endpoints() {
    for url in [
        "https://example.invalid/",
        "https://example.invalid/custom/infer",
        "https://example.invalid/v1/models",
        "https://example.invalid/v1/messages",
        "https://example.invalid/v1/chat/completions/",
        "https://example.invalid/v1/responses/responses/",
        "https://example.invalid/v1/messages/responses",
        "https://example.invalid/v1/chat/completions/responses/",
        "https://example.invalid/v1/models/responses",
        "https://example.invalid/v1//responses",
        "https://example.invalid/gateway/../responses",
        "https://example.invalid/responses/v1/",
        "https://example.invalid/v1/responses?key=hidden",
        "https://example.invalid/v1/responses#hidden",
        "https://user:hidden@example.invalid/responses",
        "http://example.invalid/v1/responses",
    ] {
        assert!(!codex_base_url(url).unwrap_err().contains("hidden"));
    }
}

#[test]
fn derives_same_origin_model_and_inference_endpoints() {
    for (protocol, suffix) in [
        (Openai, "/responses"),
        (OpenaiChat, "/chat/completions"),
        (Claude, "/messages"),
    ] {
        for (input, base) in [
            ("HTTPS://EXAMPLE.invalid:443/", "https://example.invalid/v1"),
            ("https://example.invalid", "https://example.invalid/v1"),
            (
                "https://example.invalid/p%20x/v1/",
                "https://example.invalid/p%20x/v1",
            ),
            (
                "https://example.invalid:8443/gateway",
                "https://example.invalid:8443/gateway",
            ),
        ] {
            let full = format!("{base}{suffix}");
            let expected = (full.clone(), format!("{base}/models"));
            for url in [input, &full, &format!("{full}/")] {
                assert_eq!(endpoints(protocol, url).unwrap(), expected);
            }
        }
    }
}

#[test]
fn rejects_unsafe_and_mismatched_urls_before_dispatch() {
    let key = ApiKey::new(KEY.into()).unwrap();
    for url in [
        "http://example.invalid",
        "https:///empty.invalid",
        "https://example.invalid/?bad",
        "https://example.invalid/#bad",
        "https://user:pass@example.invalid",
        "https://example.invalid/messages",
        "https://example.invalid/v1/responses/responses",
        "https://example.invalid/v1/messages/responses/",
        "https://example.invalid/v1/chat/completions/",
        "https://example.invalid/v1/models",
        &format!("https://example.invalid/{}", "p".repeat(2020)),
        &format!("https://example.invalid/{KEY}"),
    ] {
        let error = fetch(Openai, url, &key).unwrap_err();
        assert!(!error.contains(KEY));
    }
}

// Only the private, validated transport helper accepts HTTP in test builds.
fn fixture(protocol: Protocol, replies: Vec<(&str, String)>) -> Result<Vec<String>, String> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse(&format!(
        "http://{}/gateway/v1/models",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    thread::scope(|scope| {
        scope.spawn(|| {
            for (index, (status, body)) in replies.into_iter().enumerate() {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut lines = BufReader::new(&socket).lines().map(Result::unwrap);
                let path = match (protocol, index) {
                    (Claude, 0) => "?limit=100",
                    (Claude, 1) => "?limit=100&after_id=claude%26next%3D2",
                    _ => "",
                };
                assert_eq!(
                    lines.next().unwrap(),
                    format!("GET /gateway/v1/models{path} HTTP/1.1")
                );
                let headers = lines.take_while(|h| !h.is_empty()).collect::<Vec<_>>();
                let field = |name: &str| {
                    headers
                        .iter()
                        .filter_map(|s| s.split_once(':'))
                        .find_map(|(n, v)| n.eq_ignore_ascii_case(name).then_some(v.trim()))
                };
                if protocol == Claude {
                    assert!(field("authorization").is_none());
                    assert!(field("x-api-key") == Some(KEY));
                    assert_eq!(field("anthropic-version"), Some("2023-06-01"));
                } else {
                    assert!(field("authorization") == Some(format!("Bearer {KEY}").as_str()));
                    assert!(field("x-api-key").is_none());
                    assert!(field("anthropic-version").is_none());
                }
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        pages(protocol, url, &ApiKey::new(KEY.into()).unwrap())
    })
}

#[test]
fn lists_unique_openai_models_and_follows_only_encoded_claude_cursors() {
    for protocol in [Openai, OpenaiChat] {
        let data = json!({"data":[{"id":"b","owner":KEY},{"id":"a"},{"id":"b"}]});
        assert_eq!(
            fixture(protocol, vec![("200 OK", data.to_string())]).unwrap(),
            ["a", "b"]
        );
    }
    let first = json!({"data":[{"id":"b"}],"has_more":true,"last_id":"claude&next=2"}).to_string();
    let second = json!({"data":[{"id":"a"}],"has_more":false}).to_string();
    assert_eq!(
        fixture(Claude, vec![("200 OK", first.clone()), ("200 OK", second)]).unwrap(),
        ["a", "b"]
    );
    assert!(fixture(Claude, vec![("200 OK", first.clone()), ("200 OK", first)]).is_err());
}

#[test]
fn does_not_redirect_or_reflect_untrusted_errors_or_credentials() {
    let trap = TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let moved = format!(
        "302 Found\r\nLocation: http://{}/leak",
        trap.local_addr().unwrap()
    );
    let too_many = (0..=MAX_MODELS)
        .map(|n| json!({"id":n.to_string()}))
        .collect::<Vec<_>>();
    for (status, body) in [
        (moved.as_str(), KEY.to_owned()),
        ("403 Forbidden", KEY.to_owned()),
        ("429 Too Many Requests", KEY.to_owned()),
        ("200 OK", KEY.to_owned()),
        (
            "200 OK",
            json!({"data":[],"error":{"message":KEY}}).to_string(),
        ),
        ("200 OK", json!({"data":[{"id":KEY}]}).to_string()),
        ("200 OK", json!({"data":[{"id":"a b"}]}).to_string()),
        (
            "200 OK",
            json!({"data":[{"id":"x".repeat(129)}]}).to_string(),
        ),
        ("200 OK", json!({"data":too_many}).to_string()),
        (
            "200 OK",
            format!(r#"{{"data":[],"other":"{}"}}"#, "x".repeat(MAX_BYTES)),
        ),
    ] {
        let error = fixture(Openai, vec![(status, body)]).unwrap_err();
        assert!(!error.contains(KEY));
    }
    assert_eq!(
        trap.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}
