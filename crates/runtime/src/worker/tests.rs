use super::*;
use crate::responses::{self, Turn};
#[path = "../../examples/support/turns.rs"]
mod turns;
use crate::app::{Autostart, CliSubmission, Desktop};
use std::{net::SocketAddr, path::Path, process::Command, time::Instant};
use uuid::Uuid;

mod gateway;
use gateway::Gateway;

const KEY: &str = "fixture-test-key";
const URL: &str = "https://api.example.com/v1/responses";
const MODEL: &str = "fixture";

struct Isolated;

impl Vault for Isolated {
    fn supported(&self) -> bool {
        true
    }
    fn save(&self, url: &str, model: &str, key: ApiKey) -> Result<String, String> {
        assert_eq!((url, model, key.expose()), (URL, MODEL, KEY));
        Ok(Uuid::new_v4().to_string())
    }
    fn read(&self, reference: &str, url: &str, model: &str) -> Result<ApiKey, String> {
        assert!(Uuid::parse_str(reference).is_ok());
        assert_eq!((url, model), (URL, MODEL));
        ApiKey::new(KEY.into())
    }
    fn delete(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
}

impl Autostart for Isolated {
    fn enabled(&self) -> Option<bool> {
        None
    }
    fn set_enabled(&self, _: bool) -> Result<(), String> {
        unreachable!()
    }
}

impl CliSubmission for Isolated {
    fn submit(
        &self,
        _: &Store,
        _: &str,
        _: Backend,
        _: &str,
        _: &str,
        _: String,
    ) -> Result<String, String> {
        unreachable!()
    }
    fn revoke(&self, _: &str) {}
}

struct Loopback(SocketAddr, Option<Duration>);
impl Runtime for Loopback {
    fn agent(&self, job: &Job<'_>) -> Result<Option<String>, TurnError> {
        let service = &job.bound.service;
        let key = job.key;
        turns::drive(job, |input| match self.1 {
            Some(timeout) => {
                responses::turn_local_with_timeout(service, key, input, self.0, timeout)
            }
            None => responses::turn_local(service, key, input, self.0),
        })
    }
    fn cli(&self, _: &Store, _: &Lease) -> Result<String, TurnError> {
        unreachable!()
    }
}

fn desktop(dir: &Path, addr: SocketAddr) -> Desktop {
    desktop_with_timeout(dir, addr, None)
}

fn desktop_with_timeout(dir: &Path, addr: SocketAddr, timeout: Option<Duration>) -> Desktop {
    assert!(addr.ip().is_loopback());
    Desktop::with_runtime(
        &dir.join("state"),
        Isolated,
        Arc::new(Isolated),
        Arc::new(Loopback(addr, timeout)),
        Isolated,
    )
    .unwrap()
}

fn send(app: &Desktop, request: Value) -> Value {
    let result = app.dispatch(request);
    assert_eq!(result["ok"], true, "{result}");
    assert!(!result.to_string().contains(KEY));
    result["id"].clone()
}

fn snapshot(app: &Desktop) -> Value {
    let mut result = app.dispatch(json!({"op":"snapshot"}));
    assert_eq!(result["snapshot"]["workerRunning"], true);
    assert!(!result.to_string().contains(KEY));
    result["snapshot"].take()
}

fn wait(app: &Desktop, id: &Value, status: &str) -> Value {
    let start = Instant::now();
    loop {
        let state = snapshot(app);
        let task = state["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["id"] == *id)
            .unwrap();
        if task["status"] == status {
            return task.clone();
        }
        assert!(start.elapsed() < Duration::from_secs(5), "{task}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn create(app: &Desktop, name: &str, parent: Value) -> Value {
    send(
        app,
        json!({"op":"create_assistant", "name":name, "parentId":parent, "deletable":true}),
    )
}

fn configure(app: &Desktop, root: &Value) -> Value {
    send(
        app,
        json!({"op":"configure","assistantId":root,"model":MODEL,"url":URL,
                     "apiKey":KEY,"allowDelegation":true}),
    )
}

fn submit(app: &Desktop, id: &Value, service: &Value, prompt: &str) -> Value {
    send(
        app,
        json!({"op":"submit","assistantId":id,"serviceId":service,"authorized":true,"sessionId":null,"prompt":prompt}),
    )
}

#[test]
fn update_gate_rejects_writes_and_recovers_after_failed_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop(dir.path(), api.addr);
    assert_eq!(app.update_channel().unwrap(), "stable");
    app.set_update_channel("preview").unwrap();
    let result: Result<(), String> = app.install_if_idle(|| {
        assert_eq!(app.update_channel().unwrap(), "preview");
        assert!(app.set_update_channel("stable").is_err());
        assert!(app.install_if_idle(|| Ok(())).is_err());
        let reply = app.dispatch(json!({
            "op":"create_assistant", "name":"不应创建", "parentId":null, "deletable":false
        }));
        assert_eq!(reply["ok"], false);
        Err("模拟安装程序启动失败".into())
    });
    assert_eq!(result.unwrap_err(), "模拟安装程序启动失败");
    assert!(app.install_if_idle::<()>(|| panic!("fixture")).is_err());
    app.install_if_idle(|| Ok(())).unwrap();
    assert_eq!(snapshot(&app)["assistants"], json!([]));
    let root = create(&app, "继续工作", Value::Null);
    let service = configure(&app, &root);
    let task = submit(&app, &root, &service, "安装失败后仍可发起请求");
    api.next().text("已完成");
    wait(&app, &task, "succeeded");
    drop(app);
    let reopened = desktop(dir.path(), api.addr);
    assert_eq!(reopened.update_channel().unwrap(), "preview");
    reopened.set_update_channel("stable").unwrap();
    assert_eq!(reopened.update_channel().unwrap(), "stable");
}

#[test]
fn update_gate_waits_for_cancelled_transport_to_really_finish() {
    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop(dir.path(), api.addr);
    let root = create(&app, "更新检查", Value::Null);
    let service = configure(&app, &root);
    let task = submit(&app, &root, &service, "取消前已发送");
    let pending = api.next();
    assert!(app.install_if_idle(|| Ok(())).is_err());
    send(&app, json!({"op":"cancel","taskId":task}));
    wait(&app, &task, "cancelled");
    assert!(app.install_if_idle(|| Ok(())).is_err());
    pending.text("不应恢复已取消的任务");
    let start = Instant::now();
    while app.install_if_idle(|| Ok(())).is_err() {
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(snapshot(&app)["tasks"][0]["status"], "cancelled");
}

#[test]
fn three_levels_survive_a_process_crash_without_replaying_external_work() {
    // The subprocess owns the desktop lock, queue and in-flight leaf request. Kill it
    // only when the parent listener confirms that the leaf request has arrived.
    const CHILD: &str = "THOUSANDPONDS_TEST_WORKER_PORT";
    if let Ok(port) = std::env::var(CHILD) {
        let app = desktop(
            &std::env::current_dir().unwrap(),
            ([127, 0, 0, 1], port.parse::<u16>().unwrap()).into(),
        );
        let root = snapshot(&app)["assistants"][0].clone();
        submit(&app, &root["id"], &root["serviceId"], "整合本周计划");
        thread::sleep(Duration::from_secs(24));
        panic!("child process should have been stopped by the parent");
    }

    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop(dir.path(), api.addr);
    let root = create(&app, "总览", Value::Null);
    let service = configure(&app, &root);
    let mid = create(&app, "分组", root.clone());
    let leaf = create(&app, "整理", mid.clone());
    for id in [&mid, &leaf] {
        send(
            &app,
            json!({"op":"bind_service","assistantId":id,"serviceId":service}),
        );
    }
    drop(app);

    struct TestProcess(std::process::Child);
    impl Drop for TestProcess {
        fn drop(&mut self) {
            if matches!(self.0.try_wait(), Ok(None)) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", thread::current().name().unwrap()])
        .current_dir(dir.path())
        .env_clear()
        .env(CHILD, api.addr.port().to_string());
    #[cfg(windows)]
    command.env("SystemRoot", std::env::var_os("SystemRoot").unwrap());
    let mut child = TestProcess(command.spawn().unwrap());
    api.next().call(
        "call_1",
        "delegate",
        json!({"assistant_id":mid,"prompt":"汇总日程"}),
    );
    api.next().call(
        "call_2",
        "delegate",
        json!({"assistant_id":leaf,"prompt":"整理会议"}),
    );
    let in_flight = api.next();
    assert!(in_flight.input.to_string().contains("整理会议"));
    child.0.kill().unwrap();
    assert!(!child.0.wait().unwrap().success());
    drop(in_flight);

    let app = desktop(dir.path(), api.addr);
    let state = snapshot(&app);
    let tasks = state["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0]["status"], "waiting");
    assert_eq!(tasks[1]["status"], "waiting");
    assert_eq!(tasks[2]["status"], "interrupted");
    assert_eq!(tasks[2]["assistantId"], leaf);
    for i in 1..3 {
        assert_eq!(tasks[i]["parentId"], tasks[i - 1]["id"]);
        assert_eq!(tasks[i]["initiatorId"], tasks[i - 1]["assistantId"]);
    }
    api.idle();
    send(&app, json!({"op":"retry", "taskId":tasks[2]["id"]}));
    api.next().text("周三开会");
    let next = api.next();
    assert_eq!(next.output("call_2")["result"], "周三开会");
    next.text("周三日程已录入");
    let last = api.next();
    assert_eq!(last.output("call_1")["result"], "周三日程已录入");
    last.text("计划汇总完成");
    assert_eq!(
        wait(&app, &tasks[0]["id"], "succeeded")["result"],
        "计划汇总完成"
    );
    assert_eq!(snapshot(&app)["tasks"].as_array().unwrap().len(), 3);
}

#[test]
fn retained_memory_is_fresh_and_conversation_history_is_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop(dir.path(), api.addr);
    let root = create(&app, "茶单", Value::Null);
    let service = configure(&app, &root);
    let other = create(&app, "另一水系", Value::Null);
    let preference = send(
        &app,
        json!({"op":"add_memory","assistantId":root,"body":"早茶偏好茉莉花茶"}),
    );
    send(
        &app,
        json!({"op":"add_memory","assistantId":other,"body":"私人玫瑰花茶"}),
    );

    let task = submit(&app, &root, &service, "推荐花茶");
    let first = api.next();
    assert!(first.input.to_string().contains("茉莉花茶"));
    assert!(!first.input.to_string().contains("玫瑰花茶"));
    first.call("call_1", "search_memory", json!({"query":"花茶"}));
    let second = api.next();
    assert!(second.output("call_1").to_string().contains("茉莉花茶"));
    send(
        &app,
        json!({"op":"review_memory","id":preference,"state":"retired"}),
    );
    second.call("call_2", "suggest_memory", json!({"body":"花茶备选金银花"}));
    let third = api.next();
    assert!(!third.input.to_string().contains("茉莉花茶"));
    third.text("第一轮建议");
    let complete = wait(&app, &task, "succeeded");
    let next = send(
        &app,
        json!({"op":"submit","assistantId":root,"serviceId":service,"authorized":true,
                                 "sessionId":complete["sessionId"],"prompt":"继续推荐花茶"}),
    );
    let response = api.next();
    assert!(response.input.to_string().contains("第一轮建议"));
    assert!(!response.input.to_string().contains("金银花"));
    response.text("第二轮建议");
    wait(&app, &next, "succeeded");
    send(
        &app,
        json!({"op":"review_memory","id":preference,"state":"retained"}),
    );
    let last = submit(&app, &root, &service, "花茶");
    let fresh = api.next();
    assert!(fresh.input.to_string().contains("茉莉花茶"));
    assert!(!fresh.input.to_string().contains("第一轮建议"));
    assert!(!fresh.input.to_string().contains("金银花"));
    fresh.text("另一次对话");
    wait(&app, &last, "succeeded");
    send(&app, json!({"op":"delete_memory","id":preference}));
    let after = submit(&app, &root, &service, "花茶");
    let deleted = api.next();
    assert!(!deleted.input.to_string().contains("茉莉花茶"));
    assert!(!deleted.input.to_string().contains("玫瑰花茶"));
    deleted.text("请确认偏好");
    wait(&app, &after, "succeeded");
}

#[test]
fn per_root_limit_leaves_room_for_other_roots_and_cancellation_fences_late_tools() {
    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop(dir.path(), api.addr);
    let first = create(&app, "甲", Value::Null);
    let second = create(&app, "乙", Value::Null);
    let first_service = configure(&app, &first);
    let second_service = configure(&app, &second);
    let active: Vec<_> = (1..=3)
        .map(|n| submit(&app, &first, &first_service, &format!("甲{n}")))
        .collect();
    let other = submit(&app, &second, &second_service, "乙1");
    let mut pending = vec![api.next(), api.next(), api.next()];
    let index = pending
        .iter()
        .position(|p| p.input.to_string().contains("乙1"))
        .unwrap();
    let late = pending.remove(index);
    api.idle();
    send(&app, json!({"op":"cancel","taskId":other}));
    late.call("call_late", "create_child", json!({"name":"不应创建"}));
    for p in pending {
        p.text("完成");
    }
    api.next().text("完成");
    wait(&app, &other, "cancelled");
    for id in active {
        wait(&app, &id, "succeeded");
    }
    api.idle();
    app.shutdown();
    let state = app.dispatch(json!({"op":"snapshot"}));
    assert_eq!(state["snapshot"]["workerRunning"], false);
    assert_eq!(state["snapshot"]["assistants"].as_array().unwrap().len(), 2);
}

#[test]
fn model_cannot_cross_roots_or_loop_forever() {
    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop(dir.path(), api.addr);
    let root = create(&app, "甲", Value::Null);
    let other = create(&app, "乙", Value::Null);
    let service = configure(&app, &root);
    configure(&app, &other);
    let task = submit(&app, &root, &service, "整理");
    api.next().call(
        "call_0",
        "delegate",
        json!({"assistant_id":other,"prompt":"违规分派"}),
    );
    for round in 1..=MAX_ROUNDS {
        let prompt = api.next();
        if round == 1 {
            assert!(prompt.output("call_0")["error"].is_string());
        }
        prompt.call(&format!("call_{round}"), "list_children", json!({}));
    }
    let failed = wait(&app, &task, "failed");
    assert!(failed["result"].as_str().unwrap().contains("上限"));
    assert_eq!(snapshot(&app)["tasks"].as_array().unwrap().len(), 1);
    api.idle();
}

#[test]
fn timed_out_requests_stay_interrupted_until_the_owner_retries() {
    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop_with_timeout(dir.path(), api.addr, Some(Duration::from_millis(600)));
    let root = create(&app, "日程", Value::Null);
    let service = configure(&app, &root);
    let task = submit(&app, &root, &service, "回顾");
    let first = api.next();
    wait(&app, &task, "interrupted");
    drop(first);
    api.idle();
    send(&app, json!({"op":"retry","taskId":task}));
    api.next().text("用户确认后重试");
    assert_eq!(wait(&app, &task, "succeeded")["result"], "用户确认后重试");
}

#[test]
fn cancelling_the_parent_fences_late_results_from_its_running_child() {
    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop(dir.path(), api.addr);
    let root = create(&app, "源泉", Value::Null);
    let service = configure(&app, &root);
    let child = create(&app, "支流", root.clone());
    send(
        &app,
        json!({"op":"bind_service","assistantId":child,"serviceId":service}),
    );
    let task = submit(&app, &root, &service, "准备日程");
    api.next().call(
        "call_1",
        "delegate",
        json!({"assistant_id":child,"prompt":"核对日程"}),
    );
    let pending = api.next();
    send(&app, json!({"op":"cancel","taskId":task}));
    pending.text("此结果不应写入任何历史");
    api.idle();
    let state = snapshot(&app);
    assert_eq!(state["tasks"].as_array().unwrap().len(), 2);
    assert!(
        state["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["status"] == "cancelled")
    );
    assert!(!state.to_string().contains("此结果不应写入任何历史"));
}

#[test]
fn manager_can_act_on_a_child_failure_but_not_remove_a_protected_assistant() {
    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop(dir.path(), api.addr);
    let root = create(&app, "项目", Value::Null);
    let service = configure(&app, &root);
    let protected = send(
        &app,
        json!({"op":"create_assistant","name":"用户助手",
                                     "parentId":root,"deletable":false}),
    );
    send(
        &app,
        json!({"op":"bind_service","assistantId":protected,"serviceId":service}),
    );
    let task = submit(&app, &root, &service, "整理会议计划");
    api.next()
        .call("new", "create_child", json!({"name":"临时助手"}));
    let next = api.next();
    let child = next.output("new")["id"].clone();
    let state = snapshot(&app);
    let created = state["assistants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == child)
        .unwrap();
    assert_eq!(created["creatorId"], root);
    assert_eq!(created["deletable"], true);
    next.call(
        "protected",
        "delete_child",
        json!({"assistant_id":protected}),
    );
    let next = api.next();
    assert!(next.output("protected")["error"].is_string());
    next.call(
        "delegate",
        "delegate",
        json!({"assistant_id":child,"prompt":"核对周会"}),
    );
    // The real transport must reject a provider echo of the synthetic API key.
    api.next().text(KEY);
    let next = api.next();
    let report = next.output("delegate");
    assert_eq!(report["status"], "failed");
    assert!(!report.to_string().contains(KEY));
    next.call("status", "task_status", json!({"task_id":report["taskId"]}));
    let next = api.next();
    assert_eq!(next.output("status")["status"], "failed");
    next.call("delete", "delete_child", json!({"assistant_id":child}));
    let next = api.next();
    assert_eq!(next.output("delete")["deleted"], child);
    next.text("子任务失败，已停止整理");
    wait(&app, &task, "succeeded");
    let state = snapshot(&app);
    let assistants = state["assistants"].as_array().unwrap();
    assert!(
        assistants
            .iter()
            .any(|a| a["id"] == protected && a["deletedAt"].is_null())
    );
    assert!(
        assistants
            .iter()
            .any(|a| a["id"] == child && a["deletedAt"].is_number())
    );
    assert_eq!(state["tasks"].as_array().unwrap().len(), 2);
}

#[test]
fn stale_or_missing_approval_never_enqueues_or_sends_a_request() {
    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop(dir.path(), api.addr);
    let root = create(&app, "项目", Value::Null);
    let previous = configure(&app, &root);
    let current = configure(&app, &root);
    for (version, authorized) in [(previous, true), (current, false)] {
        let reply = app.dispatch(json!({"op":"submit","assistantId":root,"sessionId":null,
            "serviceId":version,"authorized":authorized,"prompt":"未确认的请求"}));
        assert_eq!(reply["ok"], false);
    }
    api.idle();
    assert_eq!(snapshot(&app)["tasks"], json!([]));
}

#[test]
fn a_cli_database_row_cannot_replace_a_one_use_authorization() {
    use thousandponds_core::Status;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("store.db")).unwrap();
    let owner = store.create_assistant(None, "本机", false).unwrap();
    let runs = dir.path().join("runs");
    // Simulate both a queued record from a previous process and a new record
    // that has no corresponding in-memory grant. Neither can launch a CLI.
    store
        .submit_cli(&owner.id, Backend::Codex, "重启前")
        .unwrap();
    let worker = Worker::start(
        store.clone(),
        Arc::new(Isolated),
        CliGrants::new(&runs, dir.path().join("missing")).unwrap(),
        dir.path().join("missing"),
    )
    .unwrap();
    store
        .submit_cli(&owner.id, Backend::Opencode, "无授权")
        .unwrap();
    let start = Instant::now();
    loop {
        let data = store.snapshot().unwrap();
        assert_eq!(data.tasks[0].status, Status::Interrupted);
        if data.tasks[1].status == Status::Failed {
            assert!(
                data.events
                    .iter()
                    .all(|e| e.kind != "model" && e.kind != "cli_end")
            );
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(20));
    }
    worker.stop();
    assert!(!worker.running());
    assert_eq!(std::fs::read_dir(runs).unwrap().count(), 0);
}

#[test]
fn codex_source_is_owner_only_persistent_and_rejects_paths() {
    let dir = tempfile::tempdir().unwrap();
    let api = Gateway::new();
    let app = desktop(dir.path(), api.addr);
    assert_eq!(snapshot(&app)["codexSource"], "bundled");
    for req in [
        json!({"op":"set_codex_source","source":"some/program"}),
        json!({"op":"set_codex_source","source":"local","args":[]}),
    ] {
        assert_eq!(app.dispatch(req)["ok"], false);
    }
    assert_eq!(snapshot(&app)["codexSource"], "bundled");
    send(&app, json!({"op":"set_codex_source","source":"local"}));
    drop(app);
    let app = desktop(dir.path(), api.addr);
    assert_eq!(snapshot(&app)["codexSource"], "local");
    send(&app, json!({"op":"set_codex_source","source":"bundled"}));
    assert_eq!(snapshot(&app)["codexSource"], "bundled");
}
