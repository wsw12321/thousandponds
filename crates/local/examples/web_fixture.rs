//! Network-free executor for the browser test. The real web service, local IPC,
//! dispatcher, approvals, SQLite and worker are exercised end to end. Only the
//! vault and the model are synthetic. Never open an existing profile or project.
use std::{fs, path::PathBuf, sync::Arc};

use serde_json::json;
use thousandponds_core::{Lease, Store};
use thousandponds_local::{NoLogin, run_executor};
use thousandponds_runtime::{
    app::Desktop,
    cli::CliGrants,
    credentials::{ApiKey, Vault},
    responses::TurnError,
    worker::{Job, Runtime},
};

const REFERENCE: &str = "457afde6-796b-48b9-b225-2940af2fbccb";
const SECRET: &str = "web-fixture-only-credential";
const URL: &str = "https://web.example.invalid/v1/responses";

struct Offline;

impl Vault for Offline {
    fn supported(&self) -> bool {
        true
    }
    fn save(&self, url: &str, _: &str, _: ApiKey) -> Result<String, String> {
        if url != URL {
            return Err("测试地址错误".into());
        }
        Ok(REFERENCE.into())
    }
    fn read(&self, reference: &str, url: &str, _: &str) -> Result<ApiKey, String> {
        if reference != REFERENCE || url != URL {
            return Err("测试凭证不匹配".into());
        }
        ApiKey::new(SECRET.into())
    }
    fn delete(&self, _: &str) -> Result<(), String> {
        Err("测试凭证只读".into())
    }
}

impl Runtime for Offline {
    fn agent(&self, job: &Job<'_>) -> Result<Option<String>, TurnError> {
        let input = job.input()?;
        let prompt = input
            .iter()
            .rev()
            .find(|v| v["role"] == "user")
            .and_then(|v| v["content"].as_str())
            .ok_or_else(|| TurnError::Failed("测试未收到任务".into()))?;
        if prompt == "修改项目" {
            job.project_call(
                "web-write",
                "project_write",
                &json!({"path":"main.js","content":"export default 42;\n"}),
            )?;
        }
        Ok(Some(format!("离线应答：{prompt}")))
    }

    fn cli(&self, _: &Store, _: &Lease) -> Result<String, TurnError> {
        Err(TurnError::Failed("测试禁用 CLI".into()))
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(std::env::args_os().nth(1).ok_or("需要新的临时目录")?);
    fs::create_dir(&root)?;
    let dir = root.join("local-v1");
    let project = root.join("web-project");
    fs::create_dir(&project)?;
    fs::write(project.join("main.js"), "export default 17;\n")?;
    #[cfg(unix)]
    let project = project.canonicalize()?;
    let host = Desktop::with_runtime(
        &dir,
        NoLogin,
        Arc::new(Offline),
        Arc::new(Offline),
        CliGrants::unavailable(),
    )?;
    let reply = host.dispatch(json!({
        "op":"save_provider","id":null,"name":"离线服务","protocol":"openai",
        "url":URL,"apiKey":SECRET,"models":["test-model"],"customModels":[],
        "defaultModel":"test-model","isDefault":true
    }));
    if reply["ok"] != true {
        return Err("不能准备离线供应商".into());
    }
    run_executor(host, &dir, &[project])?;
    Ok(())
}
