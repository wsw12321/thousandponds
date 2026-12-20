//! Offline UI harness. The production executable has no fixture switch or stdin bridge.
//! Each invocation owns an empty temporary database. Only synthetic input belongs here.
use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use thousandponds_core::{Action, Backend, Lease, Store};
use thousandponds_runtime::{
    app::{Autostart, CliSubmission, Desktop},
    credentials::{ApiKey, Vault},
    responses::{Turn, TurnError},
    worker::{Job, Runtime},
};
use uuid::Uuid;
use zeroize::Zeroize;

#[derive(Default)]
struct Login(AtomicBool);

impl Autostart for Login {
    fn enabled(&self) -> Option<bool> {
        Some(self.0.load(Ordering::Relaxed))
    }
    fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        self.0.store(enabled, Ordering::Relaxed);
        Ok(())
    }
}

#[derive(Default)]
struct FixtureVault {
    ids: Mutex<HashMap<String, (String, String)>>,
    locked: AtomicBool,
}

impl Vault for FixtureVault {
    fn supported(&self) -> bool {
        true
    }
    fn save(&self, url: &str, scope: &str, _: ApiKey) -> Result<String, String> {
        if self.locked.load(Ordering::Relaxed) {
            return Err("测试凭证库已锁定".into());
        }
        let id = Uuid::new_v4().to_string();
        self.ids
            .lock()
            .unwrap()
            .insert(id.clone(), (url.into(), scope.into()));
        Ok(id)
    }
    fn read(&self, reference: &str, url: &str, scope: &str) -> Result<ApiKey, String> {
        if self.locked.load(Ordering::Relaxed)
            || !self
                .ids
                .lock()
                .unwrap()
                .get(reference)
                .is_some_and(|(dest, grant)| dest == url && grant == scope)
        {
            return Err("缺少测试凭证".into());
        }
        ApiKey::new("fixture-only".into())
    }
    fn delete(&self, reference: &str) -> Result<(), String> {
        if self.locked.load(Ordering::Relaxed) {
            return Err("测试凭证库已锁定".into());
        }
        self.ids.lock().unwrap().remove(reference);
        Ok(())
    }
}

struct FixtureCli;

impl CliSubmission for FixtureCli {
    fn submit(
        &self,
        store: &Store,
        assistant: &str,
        backend: Backend,
        _: &str,
        prompt: &str,
        mut key: String,
    ) -> Result<String, String> {
        key.zeroize();
        store
            .submit_cli(assistant, backend, prompt)
            .map(|task| task.id)
            .map_err(|e| e.to_string())
    }
    fn revoke(&self, _: &str) {}
}

fn call(name: &str, args: Value, action: Action) -> Turn {
    let id = Uuid::new_v4().to_string();
    let output = vec![json!({
        "type":"function_call", "name":name, "arguments":args.to_string(), "call_id":id
    })];
    Turn::Call {
        output,
        call_id: id,
        action,
    }
}

#[derive(Default)]
struct Fixture {
    interrupted: AtomicBool,
    stopping: AtomicBool,
}

#[path = "support/turns.rs"]
mod turns;

impl Runtime for Fixture {
    fn coordinate(
        &self,
        _: &thousandponds_core::Service,
        _: &ApiKey,
        _: &str,
        input: &str,
    ) -> Result<String, TurnError> {
        let data: Value = serde_json::from_str(input).unwrap();
        let prompt = data["prompt"].as_str().unwrap();
        if data["kind"] == "question" || data["kind"] == "project" {
            let decision = if data["kind"] == "project" {
                json!({"decision":"endorse","advice":"已核对导出值，建议按授权处理。"})
            } else if data["autonomous"] == true && data["isRoot"] == true {
                json!({"decision":"answer","advice":"保持现有名称"})
            } else {
                json!({"decision":"escalate","advice":"建议保持现有名称，请上级核对。"})
            };
            return Ok(decision.to_string());
        }
        if data["children"].is_array() {
            return Ok(format!("汇总完成：{prompt}"));
        }
        let plan = match prompt {
            "递归询问" => json!({"kind":"split","tasks":[
                {"name":"研发组","prompt":"确定命名"},{"name":"排版组","prompt":"检查排版"}]}),
            "确定命名" => json!({"kind":"split","tasks":[
                {"name":"实现组","prompt":"询问命名"},{"name":"文档组","prompt":"核实文档"}]}),
            "递归改项目" => json!({"kind":"split","tasks":[
                {"name":"开发组","prompt":"实现项目修改"},{"name":"文档组","prompt":"阅读说明"}]}),
            "实现项目修改" => json!({"kind":"split","tasks":[
                {"name":"代码组","prompt":"修改项目"},{"name":"检查组","prompt":"检查结果"}]}),
            "递归协作" => json!({"kind":"split","tasks":[
                {"name":"资料组","prompt":"核对资料"},{"name":"排版组","prompt":"整理排版"}]}),
            "核对资料" => json!({"kind":"split","tasks":[
                {"name":"索引员","prompt":"等待取消"},{"name":"校对员","prompt":"校对目录"}]}),
            _ => json!({"kind":"leaf","reason":"只有一项独立交付"}),
        };
        Ok(plan.to_string())
    }

    fn agent(&self, job: &Job<'_>) -> Result<Option<String>, TurnError> {
        turns::drive(job, |input| {
            let last = input
                .last()
                .ok_or_else(|| TurnError::Failed("测试输入为空".into()))?;
            let prompt = input
                .iter()
                .rev()
                .find(|v| v["role"] == "user")
                .and_then(|v| v["content"].as_str())
                .unwrap_or_default();

            if last["type"] == "function_call_output" {
                let data: Value = serde_json::from_str(last["output"].as_str().unwrap_or_default())
                    .unwrap_or(Value::Null);
                if let Some(children) = data["children"].as_array() {
                    let Some(id) = children.first().and_then(|v| v["id"].as_str()) else {
                        return Err(TurnError::Failed("测试需要绑定同一服务的下级助手".into()));
                    };
                    let next = if prompt == "三级协作" {
                        "二级协作"
                    } else {
                        "末级汇报"
                    };
                    return Ok(call(
                        "delegate",
                        json!({"assistant_id":id,"prompt":next}),
                        Action::Delegate {
                            assistant_id: id.to_owned(),
                            prompt: next.into(),
                        },
                    ));
                }
                return Ok(Turn::Final("测试工具已返回结果".into()));
            }

            Ok(match prompt {
                "询问命名" => {
                    Turn::Final(job.guidance_call("fixture-question", "导出函数叫什么？")?)
                }
                "修改项目" | "再次修改项目" | "修改第二目录" => {
                    let path = if prompt == "修改第二目录" {
                        "@2/new.js"
                    } else {
                        "main.js"
                    };
                    let content = if prompt == "再次修改项目" {
                        "module.exports = 43;\n"
                    } else {
                        "module.exports = 42;\n"
                    };
                    job.project_call(
                        "fixture-write",
                        "project_write",
                        &json!({"path":path,"content":content}),
                    )?;
                    Turn::Final("项目修改完成".into())
                }
                "越界读取" => Turn::Final(job.project_call(
                    "fixture-read",
                    "project_read",
                    &json!({"path":"../other.js"}),
                )?),
                "三级协作" | "二级协作" => {
                    call("list_children", json!({}), Action::ListChildren)
                }
                "创建支流" => call(
                    "create_child",
                    json!({"name":"新支流"}),
                    Action::CreateChild {
                        name: "新支流".into(),
                    },
                ),
                "建议记忆" => call(
                    "suggest_memory",
                    json!({"body":"喜欢茉莉花茶"}),
                    Action::SuggestMemory {
                        body: "喜欢茉莉花茶".into(),
                    },
                ),
                "模拟中断" if !self.interrupted.fetch_xor(true, Ordering::Relaxed) => {
                    return Err(TurnError::Interrupted("模拟中断，请手动重试".into()));
                }
                "等待取消" => {
                    for _ in 0..50 {
                        job.check()?;
                        if self.stopping.load(Ordering::Relaxed) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    Turn::Final("已结束等待".into())
                }
                _ => {
                    let memory = input
                        .iter()
                        .rev()
                        .nth(1)
                        .and_then(|item| {
                            serde_json::from_str::<Value>(item["content"].as_str()?).ok()
                        })
                        .filter(|item| item["type"] == "retained_memories");
                    let retained = memory
                        .as_ref()
                        .and_then(|item| item["items"].as_array())
                        .into_iter()
                        .flatten()
                        .filter_map(|item| item["body"].as_str())
                        .collect::<Vec<_>>();
                    Turn::Final(format!("本地测试应答：{prompt} {}", retained.join("、")))
                }
            })
        })
    }

    fn cli(&self, _: &Store, lease: &Lease) -> Result<String, TurnError> {
        Ok(format!("本机工具测试应答：{}", lease.task.backend.as_str()))
    }
    fn shutdown(&self) {
        self.stopping.store(true, Ordering::Relaxed);
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let desktop = Desktop::with_runtime(
        &dir.path().join("data"),
        Login::default(),
        Arc::new(FixtureVault::default()),
        Arc::new(Fixture::default()),
        FixtureCli,
    )?;
    let project = dir.path().join("demo");
    std::fs::create_dir(&project)?;
    let second = dir.path().join("second");
    std::fs::create_dir(&second)?;
    #[cfg(unix)]
    let second = second.canonicalize()?;
    std::fs::write(project.join("main.js"), "module.exports = 17;\n")?;
    #[cfg(unix)]
    let project = project.canonicalize()?;
    let mut output = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let request = serde_json::from_str(&line?).unwrap_or(Value::Null);
        // The offline bridge must never reach the real model directory.
        let reply = if request == json!({"op":"pick_project"}) {
            json!({"ok":true,"project":desktop.select_project(&project)?})
        } else if let Some(previous) = request["previousProjectId"].as_str()
            && request == json!({"op":"pick_project","previousProjectId":previous})
        {
            match desktop.append_projects(previous, std::slice::from_ref(&second)) {
                Ok(project) => json!({"ok":true,"project":project}),
                Err(error) => json!({"ok":false,"error":error}),
            }
        } else if request == json!({"op":"start_connect"}) {
            #[cfg(feature = "connect-fixture")]
            {
                let port = std::env::var("THOUSANDPONDS_CONNECT_FIXTURE_PORT")?.parse::<u16>()?;
                desktop
                    .start_connect_fixture(port)
                    .unwrap_or_else(|error| json!({"ok":false,"error":error}))
            }
            #[cfg(not(feature = "connect-fixture"))]
            json!({"ok":false,"error":"未启用本地接入测试"})
        } else if request["op"] == "fetch_models" {
            match request["url"].as_str() {
                Some(url) if url.starts_with("https://") && !url.contains("offline.invalid") => {
                    json!({"ok":true, "models":["listed-a","listed-b"]})
                }
                _ => json!({"ok":false,"error":"获取模型列表失败，请检查网络或手动添加自定义模型"}),
            }
        } else {
            desktop.dispatch(request)
        };
        writeln!(output, "{reply}")?;
        output.flush()?;
    }
    desktop.shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{path::Path, time::Instant};

    fn app(path: &Path, vault: &Arc<FixtureVault>) -> Desktop {
        Desktop::with_runtime(
            path,
            Login::default(),
            vault.clone(),
            Arc::new(Fixture::default()),
            FixtureCli,
        )
        .unwrap()
    }

    fn write(host: &Desktop, command: Value) -> Value {
        let reply = host.dispatch(command);
        assert_eq!(reply["ok"], true, "{reply}");
        reply["id"].clone()
    }

    fn snapshot(host: &Desktop) -> Value {
        host.dispatch(json!({"op":"snapshot"}))["snapshot"].take()
    }

    fn create(host: &Desktop, parent: Value) -> Value {
        write(
            host,
            json!({"op":"create_assistant","name":"测试助手","parentId":parent,"deletable":false}),
        )
    }

    fn configure(id: &Value) -> Value {
        json!({"op":"configure","assistantId":id, "model":"example", "allowDelegation":true,
               "url":"https://example.invalid/v1/responses","apiKey":"fixture-secret"})
    }

    #[test]
    fn key_rotation_and_failure_leave_only_needed_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        let vault = Arc::new(FixtureVault::default());
        let count = || vault.ids.lock().unwrap().len();
        let host = app(&path, &vault);
        let owner = create(&host, Value::Null);
        let child = create(&host, owner.clone());
        let first = write(&host, configure(&owner));
        write(
            &host,
            json!({"op":"bind_service","assistantId":child,"serviceId":first}),
        );
        vault.locked.store(true, Ordering::Relaxed);
        assert_eq!(host.dispatch(configure(&owner))["ok"], false);
        assert_eq!(snapshot(&host)["assistants"][0]["serviceId"], first);
        vault.locked.store(false, Ordering::Relaxed);
        assert_eq!(host.dispatch(configure(&json!("missing")))["ok"], false);
        assert_eq!(count(), 1);
        let second = write(&host, configure(&owner));
        assert_ne!(first, second);
        let mut request = json!({"op":"submit","assistantId":owner,"sessionId":null,
            "prompt":"计划","serviceId":first,"authorized":true});
        assert_eq!(host.dispatch(request.clone())["ok"], false);
        request["serviceId"] = second.clone();
        request["authorized"] = json!(false);
        assert_eq!(host.dispatch(request.clone())["ok"], false);
        request.as_object_mut().unwrap().remove("authorized");
        assert_eq!(host.dispatch(request)["ok"], false);
        assert_eq!(snapshot(&host)["tasks"], json!([]));
        assert_eq!(count(), 2);
        vault.locked.store(true, Ordering::Relaxed);
        write(
            &host,
            json!({"op":"bind_service","assistantId":child,"serviceId":null}),
        );
        assert_eq!(count(), 2);
        drop(host);
        vault.locked.store(false, Ordering::Relaxed);
        let host = app(&path, &vault);
        assert_eq!(count(), 1);
        assert_eq!(
            host.dispatch(json!({"op":"bind_service","assistantId":child,"serviceId":first}))["ok"],
            false
        );
        let view = snapshot(&host);
        assert_eq!(view["services"].as_array().unwrap().len(), 1);
        assert!(!view.to_string().contains("fixture-secret"));
        for id in vault.ids.lock().unwrap().keys() {
            assert!(!view.to_string().contains(id));
        }
        write(
            &host,
            json!({"op":"bind_service","assistantId":owner,"serviceId":null}),
        );
        assert_eq!(count(), 0);
    }

    fn wait(host: &Desktop, id: &Value, status: &str) -> Value {
        let started = Instant::now();
        loop {
            let data = snapshot(host);
            let task = data["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["id"] == *id)
                .unwrap();
            if task["status"] == status {
                return data;
            }
            assert!(started.elapsed().as_secs() < 8, "{task}");
            std::thread::sleep(Duration::from_millis(40));
        }
    }

    #[test]
    fn provider_catalog_uses_one_scoped_key_and_never_redirects_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        let vault = Arc::new(FixtureVault::default());
        let host = app(&path, &vault);
        let mut form = json!({
            "op":"save_provider", "id":null, "name":"云服务", "protocol":"claude",
            "url":"https://claude.invalid", "apiKey":"fixture-only",
            "models":["listed"], "customModels":["manual"], "defaultModel":"listed",
            "isDefault":false
        });
        let mut leaked = form.clone();
        leaked["name"] = json!("bad-fixture-only");
        assert_eq!(host.dispatch(leaked)["ok"], false);
        let id = write(&host, form.clone());
        form["id"] = id.clone();
        form["apiKey"] = json!("");
        let first = create(&host, Value::Null);
        let second = create(&host, Value::Null);
        let before = snapshot(&host);
        let sid = &before["assistants"][0]["serviceId"];
        assert_eq!(
            before["providers"][0]["url"],
            "https://claude.invalid/v1/messages"
        );
        assert_ne!(sid, &before["assistants"][1]["serviceId"]);
        assert!(!before.to_string().contains("fixture-only"));
        assert_eq!(vault.ids.lock().unwrap().len(), 1);
        for (protocol, url) in [
            ("claude", "https://other.invalid"),
            ("openai", "https://claude.invalid"),
        ] {
            let mut edit = form.clone();
            edit["protocol"] = json!(protocol);
            edit["url"] = json!(url);
            let fetch =
                json!({"op":"fetch_models","url":url,"protocol":protocol,"id":id,"apiKey":""});
            for request in [edit, fetch] {
                let refused = host.dispatch(request);
                assert_eq!(refused["ok"], false);
                assert!(refused["error"].as_str().unwrap().contains("重新填写"));
            }
        }
        assert_eq!(snapshot(&host), before);

        // Expanding the approved list re-seals the key, but does not reroute an existing session.
        form["customModels"] = json!(["manual", "extra"]);
        form["defaultModel"] = json!("extra");
        write(&host, form.clone());
        assert_eq!(vault.ids.lock().unwrap().len(), 1);
        assert_eq!(snapshot(&host)["assistants"][0]["serviceId"], *sid);
        let task = write(
            &host,
            json!({"op":"submit","assistantId":first,"sessionId":null,
            "serviceId":sid,"authorized":true,"prompt":"验证模型配置"}),
        );
        wait(&host, &task, "succeeded");

        // A new API key changes all affected service versions in a single transaction.
        form["apiKey"] = json!("replacement-private");
        write(&host, form);
        let after = snapshot(&host);
        assert!(!after.to_string().contains("replacement-private"));
        assert_eq!(vault.ids.lock().unwrap().len(), 1);
        for n in 0..2 {
            assert_ne!(
                before["assistants"][n]["serviceId"],
                after["assistants"][n]["serviceId"]
            );
        }
        for owner in [first, second] {
            write(&host, json!({"op":"delete_assistant","id":owner}));
        }
        assert_eq!(vault.ids.lock().unwrap().len(), 1);
        write(&host, json!({"op":"delete_provider","id":id}));
        assert!(vault.ids.lock().unwrap().is_empty());
    }

    #[test]
    fn owner_request_uses_real_worker_and_storage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        let vault = Arc::new(FixtureVault::default());
        let host = app(&path, &vault);
        assert_eq!(snapshot(&host)["workerRunning"], true);
        write(&host, json!({"op":"set_autostart","enabled":true}));
        assert_eq!(snapshot(&host)["autostart"], true);
        let owner = create(&host, Value::Null);
        let child = create(&host, owner.clone());
        let leaf = create(&host, child.clone());
        let service = write(&host, configure(&owner));
        for id in [&child, &leaf] {
            write(
                &host,
                json!({"op":"bind_service","assistantId":id,"serviceId":service}),
            );
        }

        let submit = |prompt| {
            write(
                &host,
                json!({
                    "op":"submit","assistantId":owner,"sessionId":null,"prompt":prompt,
                    "serviceId":service,"authorized":true
                }),
            )
        };
        let chain = wait(&host, &submit("三级协作"), "succeeded");
        assert_eq!(chain["tasks"].as_array().unwrap().len(), 3);
        for (i, id) in [&owner, &child, &leaf].iter().enumerate() {
            assert_eq!(chain["tasks"][i]["assistantId"], **id);
            if i > 0 {
                assert_eq!(chain["tasks"][i]["parentId"], chain["tasks"][i - 1]["id"]);
            }
        }
        let suggestion = wait(&host, &submit("建议记忆"), "succeeded");
        let memory = &suggestion["memories"][0];
        assert_eq!(memory["state"], "pending");
        write(
            &host,
            json!({"op":"review_memory","id":memory["id"],"state":"retained"}),
        );
        let recalled = wait(&host, &submit("花茶"), "succeeded");
        assert!(
            recalled["tasks"].as_array().unwrap().last().unwrap()["result"]
                .as_str()
                .unwrap()
                .contains("喜欢茉莉花茶")
        );

        let interrupted = submit("模拟中断");
        wait(&host, &interrupted, "interrupted");
        write(&host, json!({"op":"retry","taskId":interrupted}));
        wait(&host, &interrupted, "succeeded");

        let pending = submit("等待取消");
        wait(&host, &pending, "running");
        write(&host, json!({"op":"cancel","taskId":pending}));
        wait(&host, &pending, "cancelled");
        host.shutdown();
        assert_eq!(snapshot(&host)["workerRunning"], false);
        drop(host);
        let reopened = app(&path, &vault);
        assert_eq!(snapshot(&reopened)["memories"][0]["state"], "retained");
        wait(&reopened, &pending, "cancelled");
    }

    #[test]
    fn reject_unapproved_cli_without_echo_or_task() {
        let dir = tempfile::tempdir().unwrap();
        let host = app(&dir.path().join("data"), &Arc::new(FixtureVault::default()));
        let owner = create(&host, Value::Null);
        let request = json!({"op":"submit_cli","assistantId":owner,"prompt":"归纳本段文本",
            "backend":"codex","model":"example","apiKey":"hidden-key","authorized":true});
        for (field, invalid) in [
            ("apiKey", json!({"unexpected":"hidden-key"})),
            ("backend", json!("responses")),
            ("authorized", json!(false)),
            ("prompt", json!("hidden-key")),
            ("cwd", json!("/")),
        ] {
            let mut command = request.clone();
            command[field] = invalid;
            let result = host.dispatch(command);
            assert_eq!(result["ok"], false);
            assert!(!result.to_string().contains("hidden-key"));
        }
        assert_eq!(snapshot(&host)["tasks"], json!([]));
        let task = write(&host, request);
        let saved = wait(&host, &task, "succeeded");
        assert!(!saved.to_string().contains("hidden-key"));
        assert_eq!(saved["tasks"][0]["assistantId"], owner);
    }
}
