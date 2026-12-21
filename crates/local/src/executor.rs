use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::AtomicBool},
};
use thousandponds_runtime::{
    app::{Autostart, Desktop, PreparedProjects, browser_command_allowed},
    local_ipc,
};

pub struct NoLogin;

impl Autostart for NoLogin {
    fn enabled(&self) -> Option<bool> {
        None
    }
    fn set_enabled(&self, _: bool) -> Result<(), String> {
        Err("执行端不更改桌面登录项。".into())
    }
}

struct Executor {
    host: Desktop,
    // Only the local console supplies paths. Resolve them now, revalidate
    // the targets and check trust when the browser claims them once.
    selection: Mutex<Option<PreparedProjects>>,
}

impl Executor {
    fn select(&self, paths: &[PathBuf]) -> Result<(), String> {
        let mut selected = self.selection.lock().map_err(|_| "无法选择项目。")?;
        // A failed replacement must not leave the old offer waiting for pickup.
        *selected = None;
        *selected = Some(PreparedProjects::new(paths)?);
        Ok(())
    }

    fn dispatch(&self, request: Value) -> Value {
        if !browser_command_allowed(&request) {
            return json!({"ok": false, "error": "网页端不支持此操作或参数。"});
        }
        if request["op"] == "pick_project" {
            return match self.selection.lock().ok().and_then(|mut s| s.take()) {
                Some(paths) => match self.host.claim_projects(paths) {
                    Ok(project) => json!({"ok": true, "project": project}),
                    Err(error) => json!({"ok": false, "error": error}),
                },
                None => {
                    json!({"ok": false, "error": "请在本机执行端输入 project 加目录绝对路径，或用 --project 指定目录，再重新选择。"})
                }
            };
        }
        let mut reply = self.host.dispatch(request);
        if let Some(snapshot) = reply.get_mut("snapshot") {
            snapshot["cliTextSupported"] = json!(false);
            snapshot["autostart"] = Value::Null;
        }
        reply
    }
}

// Shared with the isolated offline example. No production fixture selector.
pub fn run_executor(host: Desktop, dir: &Path, projects: &[PathBuf]) -> Result<(), String> {
    let owner = Arc::new(Executor {
        host,
        selection: Mutex::new(None),
    });
    if !projects.is_empty() {
        owner.select(projects)?;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let admin = Arc::downgrade(&owner);
    crate::console(stop.clone(), move |line| {
        if let Some(path) = line.strip_prefix("project ")
            && Path::new(path).is_absolute()
            && let Some(exec) = admin.upgrade()
        {
            match exec.select(&[PathBuf::from(path)]) {
                Ok(()) => {
                    eprintln!("已选择目录，请在网页核对实际路径和信任状态。发送任务时需另行授权。")
                }
                Err(message) => eprintln!("{message}"),
            }
        } else {
            eprintln!("输入 project 加目录绝对路径选择一次项目，输入 quit 停止执行端。");
        }
    });
    let service = Arc::clone(&owner);
    let result = crate::run(async {
        crate::signals(stop.clone())?;
        local_ipc::serve(dir, stop, move |request| service.dispatch(request)).await
    });
    owner.host.shutdown();
    result
}
