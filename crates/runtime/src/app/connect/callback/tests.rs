use super::*;
use reqwest::Client;
use serde_json::json;
use tokio::net::TcpStream;

const CODE: &str = "cgc_v1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

#[test]
fn accepts_only_one_matching_state_and_one_well_formed_outcome() {
    let payload = |fragment: &str| {
        parse(
            json!({ "fragment": fragment }).to_string().as_bytes(),
            "expected",
        )
    };
    for fragment in [
        format!("#state=expected&code={CODE}"),
        format!("#code={CODE}&state=expected"),
    ] {
        assert_eq!(payload(&fragment).unwrap().unwrap().as_str(), CODE);
    }
    assert_eq!(
        payload("#error=access_denied&state=expected")
            .unwrap()
            .unwrap_err(),
        CANCELLED
    );
    for invalid in [
        "state=expected&code=CODE",
        "#code=CODE&state=wrong",
        "#code=CODE&state=expected&state=expected",
        "#code=CODE&state=expected&code=CODE",
        "#state=expected&code=CODE&error=access_denied",
        "#error=access_denied&state=expected&error=access_denied",
        "#error=unknown&state=expected",
        "#error=access_denied&state=wrong",
        "#state=expected&code=",
        "#state=expected&code=not-a-connect-code",
        "#state=expected&code=CODE=",
        "#state=expected&code=cgc_v1_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA!",
    ] {
        assert!(payload(&invalid.replace("CODE", CODE)).is_none());
    }
    let duplicate = br##"{"fragment":"#error=access_denied&state=expected","fragment":"#error=access_denied&state=expected"}"##;
    assert!(parse(duplicate, "expected").is_none());
}

#[tokio::test(flavor = "current_thread")]
async fn speculative_socket_and_untrusted_requests_cannot_claim_an_attempt() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let target = format!("{origin}/connect/test");
    let url = Url::parse(&target).unwrap();
    let task = tokio::spawn(receive(listener, url, "expected".into()));
    let _idle = TcpStream::connect(addr).await.unwrap();
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let page = client.get(&target).send().await.unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(page.headers()["cache-control"], "no-store");
    assert!(
        page.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("script-src 'sha256-")
    );
    assert!(!page.headers().contains_key("access-control-allow-origin"));
    assert!(!page.text().await.unwrap().contains("expected"));

    let body = json!({ "fragment": "#error=access_denied&state=expected" });
    let submit = || client.post(&target).header("Origin", &origin).json(&body);
    for request in [
        client.get(format!("{target}?query=1")),
        client.get(format!("{target}/")),
        client.post(&target).json(&body),
        client.post(&target).header("Origin", "null").json(&body),
        client
            .post(&target)
            .header("Origin", "https://example.org")
            .json(&body),
        client
            .post(&target)
            .header("Origin", &origin)
            .body(body.to_string()),
        submit().header("Origin", &origin),
        submit().header("Host", "localhost"),
        submit().header("Sec-Fetch-Site", "cross-site"),
    ] {
        assert!(request.send().await.unwrap().status().is_client_error());
    }
    assert_eq!(submit().send().await.unwrap().status(), 200);
    assert_eq!(task.await.unwrap().unwrap_err(), CANCELLED);
    assert!(TcpStream::connect(addr).await.is_err());
}

async fn post_target() -> (reqwest::RequestBuilder, tokio::task::JoinHandle<Outcome>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let url = Url::parse(&format!("{origin}/connect/test")).unwrap();
    let post = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
        .post(url.clone())
        .header("Origin", origin);
    (
        post,
        tokio::spawn(receive(listener, url, "expected".into())),
    )
}

#[tokio::test(flavor = "current_thread")]
async fn simultaneous_submissions_receive_only_one_acknowledgement() {
    let (post, task) = post_target().await;
    let request = post.json(&json!({"fragment": format!("#code={CODE}&state=expected")}));
    let (a, b) = tokio::join!(request.try_clone().unwrap().send(), request.send());
    assert_eq!(
        [a, b]
            .into_iter()
            .flatten()
            .filter(|response| response.status() == 200)
            .count(),
        1
    );
    assert_eq!(task.await.unwrap().unwrap().as_str(), CODE);
}

#[tokio::test(flavor = "current_thread")]
async fn oversized_or_mismatched_results_end_the_attempt_without_echo() {
    for bytes in [
        format!(r##"{{"fragment":"#code={CODE}&state=wrong"}}"##),
        format!(
            r##"{{"fragment":"#code={CODE}&state=expected"}}{}"##,
            " ".repeat(2048)
        ),
    ] {
        let (post, task) = post_target().await;
        let response = post
            .header("Content-Type", "application/json")
            .body(bytes)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 400);
        assert!(response.bytes().await.unwrap().is_empty());
        assert_eq!(task.await.unwrap().unwrap_err(), INVALID);
    }
}
