//! The three client presets from Codex 0.178.0, plus the .11 protocol.
//! Dynamic project tools run in the host. They do not go through Codex's
//! native approval reviewer and must independently enforce the grant.
use super::{Job, Result, TurnError};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use thousandponds_core::CodexMode;

pub(super) fn incompatible() -> TurnError {
    TurnError::Failed(
        "无法核实 Codex 0.178.0 的审批策略、复核者、沙箱或项目目录。已停止，未切换权限或来源。"
            .into(),
    )
}

pub(super) struct Permissions {
    mode: CodexMode,
    work: PathBuf,
    roots: Vec<PathBuf>,
}

impl Permissions {
    pub fn new(job: &Job<'_>, work: &Path) -> Result<Self> {
        let task = &job.lease.task;
        let roots = if task.project && task.codex_mode != CodexMode::Legacy {
            let paths = job.projects.paths(job.store, job.lease)?;
            if paths.is_empty() || paths.iter().any(|root| root == work) {
                return Err(incompatible());
            }
            paths
        } else {
            if task.codex_mode == CodexMode::FullAccess {
                return Err(incompatible());
            }
            vec![]
        };
        Ok(Self {
            mode: task.codex_mode,
            work: work.to_owned(),
            roots,
        })
    }

    fn preset(&self) -> (&'static str, &'static str, &'static str) {
        match self.mode {
            CodexMode::Legacy => ("read-only", "never", "user"),
            CodexMode::AutoReview => ("workspace-write", "on-request", "auto_review"),
            CodexMode::Manual => ("workspace-write", "on-request", "user"),
            CodexMode::FullAccess => ("danger-full-access", "never", "user"),
        }
    }

    fn workspace(&self) -> &[PathBuf] {
        if self.roots.is_empty() {
            std::slice::from_ref(&self.work)
        } else {
            &self.roots
        }
    }

    pub fn configure(&self, params: &mut Value) {
        let (sandbox, approval, reviewer) = self.preset();
        params["sandbox"] = json!(sandbox);
        params["approvalPolicy"] = json!(approval);
        params["approvalsReviewer"] = json!(reviewer);
        // Never cd into an untrusted project. This keeps project-local
        // configuration, hooks, tools and auth out of the private profile.
        params["cwd"] = json!(self.work);
        params["runtimeWorkspaceRoots"] = json!(self.workspace());
    }

    pub fn verify(&self, result: &Value) -> Result<()> {
        let (_, approval, reviewer) = self.preset();
        let sandbox = match self.mode {
            CodexMode::Legacy => json!({"type":"readOnly","networkAccess":false}),
            CodexMode::AutoReview | CodexMode::Manual => json!({
                "type":"workspaceWrite","writableRoots":self.roots,"networkAccess":false,
                "excludeTmpdirEnvVar":true,"excludeSlashTmp":true
            }),
            CodexMode::FullAccess => json!({"type":"dangerFullAccess"}),
        };
        if result["cwd"] != json!(self.work)
            || result["thread"]["cwd"] != json!(self.work)
            || result["runtimeWorkspaceRoots"] != json!(self.workspace())
            || result["thread"]["environments"]
                != json!([{
                    "environmentId": "local", "cwd": self.work, "runtimeWorkspaceRoots":self.workspace()
                }])
            || result["approvalPolicy"] != approval
            || result["approvalsReviewer"] != reviewer
            || result["sandbox"] != sandbox
            || !result["activePermissionProfile"].is_null()
            || result["instructionSources"] != json!([])
        {
            return Err(incompatible());
        }
        Ok(())
    }

    pub fn verify_features(&self, result: &Value, native_input: bool) -> Result<()> {
        let features = result["data"].as_array().ok_or_else(incompatible)?;
        let matches = |key: &str, enabled: bool| {
            let mut values = features.iter().filter(|item| item["name"] == key);
            values.next().is_some_and(|item| item["enabled"] == enabled) && values.next().is_none()
        };
        // A thread can echo the reviewer even if the feature is unavailable.
        // In 0.178.0 unified_exec can stay enabled even when disabled
        // explicitly. It selects a shell implementation. Check the actual
        // shell capability here and independently pin shell_type=disabled.
        // Fail before a turn, without retrying as another preset.
        if !result["nextCursor"].is_null()
            || (self.mode == CodexMode::AutoReview && !matches("guardian_approval", true))
            || !matches("default_mode_request_user_input", native_input)
            || ![
                "shell_tool",
                "request_permissions_tool",
                "hooks",
                "plugins",
                "view_image",
            ]
            .iter()
            .all(|key| matches(key, false))
        {
            return Err(incompatible());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_accept_a_different_reviewer_policy_or_sandbox() {
        let p = Permissions {
            work: "/private/work".into(),
            roots: vec!["/one".into(), "/two".into()],
            mode: CodexMode::AutoReview,
        };
        let ok = json!({
            "cwd":p.work,"thread":{"cwd":p.work,"environments":[{"environmentId":"local",
                "cwd":p.work,"runtimeWorkspaceRoots":p.roots}]},"runtimeWorkspaceRoots":p.roots,
            "approvalPolicy":"on-request","approvalsReviewer":"auto_review","instructionSources":[],
            "sandbox":{"type":"workspaceWrite","writableRoots":p.roots,
                "networkAccess":false,"excludeSlashTmp":true,"excludeTmpdirEnvVar":true}
        });
        p.verify(&ok).unwrap();
        for (key, bad) in [
            ("/approvalPolicy", json!("never")),
            ("/approvalsReviewer", json!("user")),
            ("/approvalsReviewer", Value::Null),
            ("/cwd", json!("/")),
            ("/thread/cwd", json!("/one")),
            ("/thread/environments/0/environmentId", json!("remote")),
            ("/thread/environments/0/runtimeWorkspaceRoots", json!(["/"])),
            ("/instructionSources", json!(["untrusted"])),
            ("/runtimeWorkspaceRoots", json!(["/one"])),
            ("/sandbox", json!({"type":"dangerFullAccess"})),
            ("/sandbox", json!({"type":"readOnly","networkAccess":false})),
            ("/sandbox/networkAccess", json!(true)),
            ("/sandbox/excludeSlashTmp", json!(false)),
            ("/sandbox/excludeTmpdirEnvVar", json!(false)),
            ("/sandbox/writableRoots", json!(["/one", "/two", "/extra"])),
        ] {
            let mut changed = ok.clone();
            *changed.pointer_mut(key).unwrap() = bad;
            assert!(p.verify(&changed).is_err(), "{key}");
        }
        let mut features = json!({"data":[{"name":"guardian_approval","enabled":true}]});
        for name in [
            "shell_tool",
            "request_permissions_tool",
            "hooks",
            "plugins",
            "view_image",
        ] {
            features["data"]
                .as_array_mut()
                .unwrap()
                .push(json!({"name":name,"enabled":false}));
        }
        assert!(p.verify_features(&features, true).is_err());
        features["data"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"default_mode_request_user_input","enabled":true}));
        p.verify_features(&features, true).unwrap();
        assert!(p.verify_features(&features, false).is_err());
        features["data"].as_array_mut().unwrap().last_mut().unwrap()["enabled"] = json!(false);
        p.verify_features(&features, false).unwrap();
        assert!(p.verify_features(&features, true).is_err());
        features["data"][0]["enabled"] = json!(false);
        assert!(p.verify_features(&features, false).is_err());
    }
}
