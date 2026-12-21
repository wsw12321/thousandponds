//! Exercise both protocol adapters as well as direct Responses. Only ordinary
//! tools may reach the durable replay log, even when their calls are interleaved.
use super::{DEADLINE, MODEL, PROMPT, RESULT, desktop_fixture_for, json_reply, native, send};
use serde_json::{Value, json};
use std::{
    fs,
    net::TcpStream,
    thread,
    time::{Duration, Instant},
};
use thousandponds_core::Protocol;

fn call(protocol: Protocol, socket: TcpStream, id: &str, name: &str, args: Value) {
    match protocol {
        Protocol::Openai => native::call(socket, MODEL, id, name, args),
        Protocol::OpenaiChat => json_reply(
            socket,
            json!({"choices":[{
                "finish_reason":"tool_calls","message":{"role":"assistant","tool_calls":[{
                    "id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}
                }]}
            }]}),
        ),
        Protocol::Claude => json_reply(
            socket,
            json!({
                "type":"message","role":"assistant","stop_reason":"tool_use",
                "content":[{"type":"tool_use","id":id,"name":name,"input":args}]
            }),
        ),
    }
}

#[test]
#[ignore = "requires the packaged Codex executable"]
fn project_and_durable_tools_keep_order_without_storing_source() {
    for protocol in [Protocol::OpenaiChat, Protocol::Claude, Protocol::Openai] {
        let (dir, desktop, gateway, assistant, service) = desktop_fixture_for(protocol);
        let root = dir.path().join("example");
        #[cfg(windows)]
        crate::windows_storage::ensure_private(&root).unwrap();
        fs::create_dir_all(root.join(".git/refs/heads")).unwrap();
        fs::create_dir(root.join(".git/objects")).unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        #[cfg(unix)]
        let root = root.canonicalize().unwrap();
        let file = root.join("main.js");
        const BEFORE: &str = "const beforeExample = 17;";
        const AFTER: &str = "const afterExample = 42;";
        fs::write(&file, BEFORE).unwrap();
        let selection = desktop.select_project(&root).unwrap();
        super::confirm_project(&desktop, &selection);
        let mut submit = json!({
            "op":"submit","assistantId":assistant["id"],"sessionId":null,"serviceId":service,
            "prompt":PROMPT,"authorized":true,"projectId":selection["id"],"projectAuthorized":true
        });
        // Retain the legacy .11 request on Responses. Translated providers
        // must still use the negotiated app-server options and owner inbox.
        if protocol != Protocol::Openai {
            submit["codexMode"] = json!("manual");
            submit["assistantInteraction"] = json!(false);
        }
        let task = send(&desktop, submit);
        let wait = |field: &str, expected: &str| {
            let start = Instant::now();
            loop {
                let view = send(&desktop, json!({"op":"snapshot"}))["snapshot"].take();
                if view[field][0]["status"] == expected
                    || view[field][0]["action"] == expected
                    || view[field][0]["kind"] == expected
                {
                    return view;
                }
                assert!(
                    start.elapsed() < DEADLINE,
                    "unexpected {protocol:?} state {view}"
                );
                thread::sleep(Duration::from_millis(25));
            }
        };

        let (socket, initial) = gateway.next();
        assert!(initial["tools"].to_string().contains("project_write"));
        assert!(initial["tools"].to_string().contains("list_children"));
        assert!(!initial.to_string().contains(BEFORE));
        call(
            protocol,
            socket,
            "read-1",
            "project_read",
            json!({"path":"main.js"}),
        );
        let (socket, read) = gateway.next();
        assert!(read.to_string().contains(BEFORE));
        const QUESTION: &str = "是否保留原来的变量名？";
        const ANSWER: &str = "按示例替换名称。";
        call(
            protocol,
            socket,
            "guidance-1",
            "ask_guidance",
            json!({"question":QUESTION}),
        );
        let question = wait("projectApprovals", "question")["projectApprovals"][0].take();
        assert_eq!(question["detail"], QUESTION);
        assert_eq!(question["taskId"], task["id"]);
        send(
            &desktop,
            json!({"op":"answer_question","id":question["id"],"answer":ANSWER}),
        );
        let (socket, guided) = gateway.next();
        assert!(guided.to_string().contains(ANSWER));
        call(protocol, socket, "children-2", "list_children", json!({}));
        let (socket, listed) = gateway.next();
        assert!(listed.to_string().contains(BEFORE));
        call(
            protocol,
            socket,
            "write-3",
            "project_write",
            json!({"path":"main.js","content":AFTER}),
        );
        let approval = wait("projectApprovals", "写入 main.js")["projectApprovals"][0].take();
        assert_eq!(approval["taskId"], task["id"]);
        assert_eq!(fs::read_to_string(&file).unwrap(), BEFORE);
        send(
            &desktop,
            json!({"op":"review_project","id":approval["id"],"approved":true}),
        );
        let (socket, edited) = gateway.next();
        let wire = edited.to_string();
        assert!(wire.contains(BEFORE) && wire.contains(AFTER));
        assert!(wire.contains(QUESTION) && wire.contains(ANSWER));
        assert!(wire.find("read-1").unwrap() < wire.find("guidance-1").unwrap());
        assert!(wire.find("guidance-1").unwrap() < wire.find("children-2").unwrap());
        assert!(wire.find("children-2").unwrap() < wire.find("write-3").unwrap());
        assert_eq!(fs::read_to_string(&file).unwrap(), AFTER);
        match protocol {
            Protocol::Openai => native::text(socket, RESULT),
            Protocol::OpenaiChat => json_reply(
                socket,
                json!({"choices":[{
                    "finish_reason":"stop","message":{"role":"assistant","content":RESULT}
                }]}),
            ),
            Protocol::Claude => json_reply(
                socket,
                json!({
                    "type":"message","role":"assistant","stop_reason":"end_turn",
                    "content":[{"type":"text","text":RESULT}]
                }),
            ),
        }
        let view = wait("tasks", "succeeded");
        assert_eq!(view["tasks"][0]["result"], RESULT);
        for transient in [BEFORE, AFTER, QUESTION, ANSWER] {
            assert!(!view.to_string().contains(transient));
        }

        let db = rusqlite::Connection::open_with_flags(
            dir.path().join("state/thousandponds.sqlite3"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let ids: String = db
            .query_row("SELECT group_concat(call_id) FROM tool_calls", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(ids, "children-2");
    }
}
