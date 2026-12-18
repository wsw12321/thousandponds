use super::*;
pub(super) struct Fixture {
    pub binary: PathBuf,
    pub origin: String,
    pub limit: Duration,
    pub socat_dir: PathBuf,
    pub request_timeout: Duration,
}

use Backend::*;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
};

const TEXT: &str = "已整理清单。";
const INPUT: &str = "帮我整理清单。";
const KEY: &str = "synthetic-billing-credential-no-account";

fn response(kind: Backend) -> Value {
    let mut data = match kind {
        Codex => json!({"object":"response","created_at":1,"status":"completed","output":[{
            "type":"message","role":"assistant","status":"completed","id":"msg_1",
            "content":[{"type":"output_text","text":TEXT}]}],
            "usage":{"input_tokens":5,"output_tokens":3,"total_tokens":8}}),
        Claude => json!({"type":"message","role":"assistant","stop_reason":"end_turn",
            "content":[{"type":"text","text":TEXT}],"usage":{"input_tokens":5,"output_tokens":3}}),
        Opencode => json!({"object":"chat.completion","created":1,"choices":[{"index":0,
            "message":{"role":"assistant","content":TEXT},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}}),
        _ => unreachable!(),
    };
    data["model"] = json!("fixture");
    data["id"] = json!("msg_local");
    data
}

fn grant(backend: Backend) -> Grant {
    Grant {
        backend,
        owner: String::new(),
        model: "fixture".into(),
        key: Zeroizing::new(KEY.into()),
        executable: PathBuf::new(),
        source: None,
        prompt_hash: digest::digest(&SHA256, INPUT.as_bytes()),
        expires: Instant::now() + Duration::from_secs(5),
    }
}

#[test]
fn refuses_unknown_binaries_bad_models_and_stale_runs() {
    let root = tempfile::tempdir().unwrap();
    let stale = root.path().join(format!("run-{}", "a".repeat(24)));
    fs::create_dir(&stale).unwrap();
    let other = root.path().join("run-keep");
    fs::create_dir(&other).unwrap();
    CliGrants::new(root.path(), PathBuf::new()).unwrap();
    assert!(!stale.exists() && other.exists());
    for model in ["", "--flag", "bad/other", "x?key=oops", "a\nb", "x y"] {
        assert!(!valid_model(model));
    }
    assert!(valid_model("model-x.1"));
    let binary = root.path().join("fake.exe");
    for backend in [Codex, Claude, Opencode] {
        #[cfg(unix)]
        let verify = command::verify;
        #[cfg(windows)]
        let verify = |p: &Path, b| verify_native(p, b).map(drop);
        assert_eq!(verify(&binary, backend), Err(CliError::Missing));
        fs::write(&binary, b"untrusted").unwrap();
        assert_eq!(verify(&binary, backend), Err(CliError::Version));
        fs::remove_file(&binary).unwrap();
    }
}

#[test]
fn never_stream_tools_secrets_or_incomplete_responses() {
    for kind in [Codex, Claude, Opencode] {
        let g = grant(kind);
        let mut data = response(kind);
        assert_eq!(
            protocol::reply(&g, "ticket", data.clone()).unwrap().text,
            TEXT
        );
        for (key, value) in [
            ("model", json!("other")),
            ("usage", json!({})),
            ("error", json!("no")),
            ("id", json!(KEY)),
            ("tool_calls", json!([])),
        ] {
            let mut v = data.clone();
            v[key] = value;
            assert!(protocol::reply(&g, "ticket", v).is_err());
        }
        match kind {
            Codex => data["output"]
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"function_call"})),
            Claude => data["content"]
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"tool_use"})),
            Opencode => data["choices"][0]["message"]["tool_calls"] = json!([{}]),
            _ => unreachable!(),
        }
        assert!(protocol::reply(&g, "ticket", data).is_err());
        for bytes in [
            b"{}".as_slice(),
            b"{}\n",
            b"not json\n",
            b"{\"type\":\"tool_call\"}\n",
        ] {
            assert!(protocol::confirm(kind, "fixture", bytes, TEXT).is_err());
        }
    }
}

#[test]
fn invalid_or_lost_authorization_never_runs() {
    let root = tempfile::tempdir().unwrap();
    let db = Store::open(root.path().join("store")).unwrap();
    let id = db.create_assistant(None, "甲", true).unwrap().id;
    let grants = CliGrants::default();
    assert!(
        grants
            .submit(&db, &id, Codex, "fixture", KEY, KEY.into())
            .is_err()
    );
    assert!(
        grants
            .submit(&db, &id, Responses, "fixture", INPUT, KEY.into())
            .is_err()
    );
    #[cfg(windows)]
    for kind in [Codex, Claude, Opencode] {
        assert!(matches!(
            grants.submit(&db, &id, kind, "fixture", INPUT, KEY.into()),
            Err(CliError::Sandbox)
        ));
    }
    assert!(db.snapshot().unwrap().tasks.is_empty());
    db.submit_cli(&id, Codex, INPUT).unwrap();
    let lease = db.claim(1, 1).unwrap().unwrap();
    assert_eq!(grants.run(&db, &lease), Err(CliError::Denied));
}

// This HTTP endpoint is owned by the test; only fixed synthetic results leave it.
fn provider(listener: TcpListener, kind: Backend, case: &str, cancel: impl FnOnce()) {
    listener.set_nonblocking(true).unwrap();
    let start = Instant::now();
    let mut stream = loop {
        if let Ok((stream, _)) = listener.accept() {
            break stream;
        }
        assert!(
            start.elapsed() < Duration::from_secs(25),
            "missing local POST"
        );
        thread::sleep(Duration::from_millis(10));
    };
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&mut stream);
    let mut headers = String::new();
    while !headers.ends_with("\r\n\r\n") {
        assert!(reader.read_line(&mut headers).unwrap() > 0);
    }
    let headers = headers.to_ascii_lowercase();
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!(length <= 1_048_576 && headers.contains(KEY));
    let mut payload = vec![0; length];
    reader.read_exact(&mut payload).unwrap();
    let data: Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(data["model"], "fixture");
    assert_eq!(data["stream"], false);
    assert!(data.to_string().contains(INPUT) && !data.to_string().contains(KEY));
    assert!(data["tools"].is_null() || data["tools"] == json!([]));
    let (status, body) = match case {
        "ok" => (200, response(kind).to_string()),
        "denied" => (401, json!({"error":KEY}).to_string()),
        "tool" => (200, {
            let mut v = response(kind);
            v["tool_calls"] = json!([{}]);
            v.to_string()
        }),
        "timeout" => {
            thread::sleep(Duration::from_secs(1));
            return;
        }
        "cancel" => {
            cancel();
            thread::sleep(Duration::from_millis(500));
            return;
        }
        _ => unreachable!(),
    };
    write!(stream,"HTTP/1.1 {status} Test\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
    thread::sleep(Duration::from_millis(150));
    assert!(listener.accept().is_err(), "repeated upstream request");
}

fn installed(kind: Backend, case: &'static str, source: CodexSource) {
    let root = tempfile::tempdir().unwrap();
    let db = Store::open(root.path().join("db")).unwrap();
    let id = db.create_assistant(None, "验收", true).unwrap().id;
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let binary = PathBuf::from(
        std::env::var(format!("PONDS_TEST_{}", kind.as_str().to_uppercase())).unwrap(),
    )
    .canonicalize()
    .unwrap();
    // Make the other source unusable so a silent fallback cannot pass.
    let unavailable = root.path().join("missing");
    let (bundle, binary) = if kind == Codex && source == CodexSource::Bundled {
        (binary, unavailable)
    } else {
        db.set_codex_source(source).unwrap();
        (unavailable, binary)
    };
    let mut grants = CliGrants::new(root.path().join("runs"), bundle).unwrap();
    let limit = Duration::from_secs(20);
    let request_timeout = if case == "timeout" {
        Duration::from_millis(500)
    } else {
        limit
    };
    Arc::get_mut(&mut grants.0).unwrap().fixture = Some(Fixture {
        binary,
        origin,
        limit,
        request_timeout,
        socat_dir: std::env::var_os("PONDS_TEST_SOCAT_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/usr/bin")),
    });
    let task = grants
        .submit(&db, &id, kind, "fixture", INPUT, KEY.into())
        .unwrap();
    db.set_codex_source(match source {
        CodexSource::Bundled => CodexSource::Local,
        CodexSource::Local => CodexSource::Bundled,
    })
    .unwrap();
    let lease = db.claim(1, 1).unwrap().unwrap();
    assert_eq!(task.id, lease.task.id);
    let other = db.clone();
    let upstream =
        thread::spawn(move || provider(listener, kind, case, || other.cancel(&task.id).unwrap()));
    let result = grants.run(&db, &lease);
    let expected = match case {
        "ok" => Ok(TEXT.into()),
        "tool" => Err(CliError::Policy),
        "denied" => Err(CliError::Credentials),
        "timeout" | "cancel" => Err(CliError::Interrupted),
        _ => unreachable!(),
    };
    assert_eq!(result, expected, "{kind:?} {case}");
    upstream.join().unwrap();
    let records = grants.processes().snapshot();
    if kind == Codex {
        let row = &records[0];
        assert_eq!(row["source"], source.as_str());
        assert!(row["pid"].is_number());
        assert!(row["startedAt"].is_number() && row["endedAt"].is_number());
        assert_eq!(
            row["status"],
            match case {
                "ok" => "succeeded",
                "timeout" => "interrupted",
                "cancel" => "cancelled",
                _ => "failed",
            }
        );
        if case == "ok" {
            assert_eq!(row["exitCode"], 0);
        }
        assert!(row["reason"].is_string());
        let raw = records.to_string();
        for private in [KEY, INPUT, TEXT, root.path().to_str().unwrap()] {
            assert!(!raw.contains(private));
        }
    } else {
        assert_eq!(records, json!([]));
    }
    assert_eq!(grants.run(&db, &lease), Err(CliError::Denied));
    assert_eq!(fs::read_dir(root.path().join("runs")).unwrap().count(), 0);
    let snapshot = serde_json::to_string(&db.snapshot().unwrap()).unwrap();
    assert!(!snapshot.contains(KEY));
    eprintln!("verified {kind:?} {case}");
}

#[test]
#[ignore = "requires three pinned native binaries, bwrap and socat; loopback upstream only"]
fn installed_clis() {
    #[cfg(target_os = "linux")]
    // SAFETY: in this dedicated test process, reap adopted CLI helpers despite container PID 1.
    assert_eq!(
        unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) },
        0
    );
    for kind in [Codex, Claude, Opencode] {
        for case in ["ok", "denied", "tool", "timeout", "cancel"] {
            installed(kind, case, CodexSource::Local);
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn only_the_intended_local_request_can_consume_a_turn() {
    for case in [
        "ok",
        "bad_token",
        "bad_path",
        "altered_prompt",
        "browser_origin",
    ] {
        let upstream = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let local = format!("http://{}", listener.local_addr().unwrap());
        let origin = format!("http://{}", upstream.local_addr().unwrap());
        let fixture = Fixture {
            binary: PathBuf::new(),
            origin,
            limit: Duration::from_secs(2),
            request_timeout: Duration::from_secs(2),
            socat_dir: PathBuf::new(),
        };
        let state = State {
            fixture: Some(fixture),
            ..State::default()
        };
        let grant = grant(Opencode);
        let relay = relay::Relay {
            grant: &grant,
            prompt: INPUT,
            directory: "/private",
            token: "once",
            active: &|| true,
            state: &state,
        };
        let (mock, untouched) = if case == "ok" {
            (
                Some(thread::spawn(move || {
                    provider(upstream, Opencode, "ok", || {})
                })),
                None,
            )
        } else {
            (None, Some(upstream))
        };
        let path = if case == "bad_path" {
            "/v1/responses"
        } else {
            "/v1/chat/completions"
        };
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let post = || {
            let mut req = client
                .post(format!("{local}{path}"))
                .bearer_auth(if case == "bad_token" { "other" } else { "once" });
            if case == "browser_origin" {
                req = req.header("origin", "https://example.invalid");
            }
            req.json(
                &json!({"model":"fixture","stream":true,"messages":[{"role":"user",
                "content":if case=="altered_prompt"{"changed"}else{INPUT}}]}),
            )
            .send()
        };
        let (reply, http) = tokio::join!(relay.serve(listener), post());
        let status = http.unwrap().status();
        if let Some(handle) = mock {
            assert_eq!(reply.unwrap(), TEXT);
            assert!(status.is_success());
            handle.join().unwrap();
        } else {
            assert_eq!(reply, Err(CliError::Policy));
            assert!(status.is_client_error());
            let unused = untouched.unwrap();
            unused.set_nonblocking(true).unwrap();
            assert!(unused.accept().is_err());
        }
        assert!(
            post().await.is_err(),
            "ticket replay must not reach an open listener"
        );
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires PONDS_TEST_CODEX pointing at the pinned executable"]
fn codex_sources_and_one_time_authorization() {
    installed(Codex, "ok", CodexSource::Local);
    for case in ["ok", "denied", "tool", "timeout", "cancel"] {
        installed(Codex, case, CodexSource::Bundled);
    }
}

#[cfg(unix)]
#[test]
fn missing_bundle_does_not_redirect_a_grant() {
    let dir = tempfile::tempdir().unwrap();
    let db = Store::open(dir.path().join("db")).unwrap();
    let owner = db.create_assistant(None, "甲", true).unwrap();
    let grants = CliGrants::new(dir.path().join("runs"), dir.path().join("missing")).unwrap();
    let submit = || grants.submit(&db, &owner.id, Codex, "fixture", INPUT, KEY.into());
    assert!(matches!(submit(), Err(CliError::Bundled)));
    std::fs::write(dir.path().join("missing"), "wrong executable").unwrap();
    assert!(matches!(submit(), Err(CliError::Bundled)));
    assert!(db.snapshot().unwrap().tasks.is_empty());
}
