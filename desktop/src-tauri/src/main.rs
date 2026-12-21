#![cfg_attr(windows, windows_subsystem = "windows")]

use serde_json::{Value, json};
use std::sync::Arc;
use tauri::{
    AppHandle, Manager, RunEvent, WebviewWindowBuilder, WindowEvent,
    menu::{Menu, MenuItem},
    tray::TrayIconBuilder,
    webview::NewWindowResponse,
};
#[cfg(not(windows))]
use tauri_plugin_autostart::ManagerExt;
#[cfg(any(not(windows), test))]
use thousandponds_runtime::app::Autostart;
use thousandponds_runtime::app::Desktop;

mod browser;
#[cfg(target_os = "linux")]
mod linux_credentials;
mod terminal;
mod update;
#[cfg(any(windows, target_os = "linux", test))]
mod update_manifest;
#[cfg(target_os = "linux")]
#[path = "update_linux.rs"]
mod update_platform;
#[cfg(windows)]
#[path = "update_windows.rs"]
mod update_platform;
#[cfg(any(windows, target_os = "linux", test))]
mod update_transport;
#[cfg(windows)]
mod windows_login;

#[cfg(not(windows))]
struct Login(AppHandle);

#[cfg(not(windows))]
impl Autostart for Login {
    fn enabled(&self) -> Option<bool> {
        self.0.autolaunch().is_enabled().ok()
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        let manager = self.0.autolaunch();
        let result = if enabled {
            manager.enable()
        } else {
            manager.disable()
        };
        if result.is_err() || self.enabled() != Some(enabled) {
            return Err("无法更改登录启动，请检查系统登录项设置。".into());
        }
        Ok(())
    }
}

#[tauri::command]
async fn dispatch<R: tauri::Runtime>(
    app: AppHandle<R>,
    request: Value,
    desktop: tauri::State<'_, Arc<Desktop>>,
) -> Result<Value, ()> {
    let host = desktop.inner().clone();
    Ok(tauri::async_runtime::spawn_blocking(move || {
        #[cfg(target_os = "linux")]
        if let Some(reply) = linux_credentials::dispatch(&app, &request) {
            return reply;
        }
        if update::handles(&request) {
            return update::dispatch(&app, &host, request);
        }
        if request == json!({"op":"start_connect"}) {
            #[cfg(target_os = "linux")]
            if !linux_credentials::can_start_connect() {
                return json!({"ok":false,"error":"无法确认系统凭证库可用。请先前往「全局设置」→「运行设置」检查凭证库，再接入百川阁。"});
            }
            return host
                .start_connect(|url| {
                    app.get_webview_window("main")
                        .is_some_and(|w| w.is_visible().unwrap_or(false))
                        && browser::open(url)
                })
                .unwrap_or_else(|error| json!({"ok":false,"error":error}));
        }
        if request["op"] == "pick_project" {
            // Only an opaque prior selection can be supplied by the webview.
            // Every additional path must come from another native picker.
            let previous = request["previousProjectId"].as_str();
            let expected = match previous {
                Some(id) => json!({"op":"pick_project","previousProjectId":id}),
                None => json!({"op":"pick_project"}),
            };
            if request != expected {
                return json!({"ok":false,"error":"请选择本机项目目录。"});
            }
            let selection = terminal::pick_project(&app)
                .and_then(|dirs| dirs.map(|paths| match previous {
                    Some(id) => host.append_projects(id, &paths),
                    None => host.select_projects(&paths),
                }).transpose());
            return match selection {
                Ok(project) => json!({"ok": true, "project": project}),
                Err(error) => json!({"ok": false, "error": error}),
            };
        }
        if request["op"] == "open_interactive" {
            return match terminal::open(&app, &host, request) {
                Ok(()) => json!({"ok": true, "id": null}),
                Err(error) => json!({"ok": false, "error": error}),
            };
        }
        #[cfg(target_os = "linux")]
        if request["op"] == "snapshot" {
            let mut reply = host.dispatch(request);
            if let Some(snapshot) = reply.get_mut("snapshot") {
                snapshot["linuxCredentials"] = json!(true);
            }
            return reply;
        }
        host.dispatch(request)
    })
    .await
    .unwrap_or_else(|_| json!({"ok": false, "error": "本地服务未能完成操作，请刷新检查。"})))
}

// WebView2 initialization pumps the Windows message loop. A second launch
// can arrive after the HWND is created but before Tauri registers "main".
#[cfg(any(windows, test))]
#[derive(Default)]
struct Activation(std::sync::atomic::AtomicU8);

#[cfg(any(windows, test))]
impl Activation {
    const REQUESTED: u8 = 1;
    const READY: u8 = 2;

    fn request(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        self.0.fetch_or(Self::REQUESTED, SeqCst) & Self::READY != 0
    }

    fn ready(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        self.0.swap(Self::READY, SeqCst) == Self::REQUESTED
    }
}

fn activate(app: &AppHandle) {
    #[cfg(windows)]
    if !app.state::<Activation>().request() {
        return;
    }
    show(app);
}

fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

// WebView2 maps custom protocols to this exact HTTP origin. The HTTPS
// counterpart would reach the network and must not pass the navigation guard.
#[cfg(windows)]
const DOCUMENT: &str = "http://tauri.localhost/";
#[cfg(not(windows))]
const DOCUMENT: &str = "tauri://localhost/";

fn local_document(url: &tauri::Url) -> bool {
    matches!(url.as_str().strip_prefix(DOCUMENT), Some("" | "index.html"))
}

#[cfg(target_os = "linux")]
fn linux_agent_dir(
    resources: std::path::PathBuf,
    appimage: bool,
) -> Result<std::path::PathBuf, &'static str> {
    // linuxdeploy rewrites ELF runpaths under usr/lib. Keep the signed-off
    // executable in usr/libexec, alongside Tauri's usr/lib/<product> resources.
    if appimage {
        let usr = resources
            .parent()
            .and_then(std::path::Path::parent)
            .ok_or("无法定位 AppImage 内置程序目录")?;
        return Ok(usr.join("libexec/thousandponds"));
    }
    Ok(resources)
}

fn setup(app: &mut tauri::App) -> Result<(), Box<dyn std::error::Error>> {
    let data = app.path().app_local_data_dir()?.join("local-v1");
    #[cfg(not(windows))]
    let login = Login(app.handle().clone());
    #[cfg(windows)]
    let login = windows_login::Login;
    let resources = app.path().resource_dir()?;
    #[cfg(target_os = "linux")]
    let resources = linux_agent_dir(
        resources,
        matches!(
            tauri::utils::platform::bundle_type(),
            Some(tauri::utils::config::BundleType::AppImage)
        ),
    )?;
    let host = Desktop::open(&data, login, &resources)?;
    app.manage(update::Controller::new(
        &host,
        app.package_info().version.to_string(),
    )?);
    app.manage(Arc::new(host));

    let open = MenuItem::with_id(app, "open", "打开千潭阁", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出并停止待命", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;
    TrayIconBuilder::new()
        .icon(app.default_window_icon().ok_or("缺少应用图标")?.clone())
        .tooltip("千潭阁")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show(app),
            "quit" if app.state::<update::Controller>().quit() => app.exit(0),
            "quit" => show(app),
            _ => {}
        })
        .build(app)?;

    let config = &app.config().app.windows[0];
    let builder = WebviewWindowBuilder::from_config(app, config)?;
    #[cfg(windows)]
    let builder = builder.incognito(true).general_autofill_enabled(false);
    builder
        .on_navigation(local_document)
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .visible(!std::env::args_os().any(|arg| arg == "--background"))
        .build()?;
    Ok(())
}

fn main() {
    // Child terminals never initialize the GUI, single-instance plugin, database or worker.
    if let Some(status) = terminal::run_helper(std::env::args_os().skip(1).collect()) {
        std::process::exit(status);
    }
    let builder = tauri::Builder::default();
    #[cfg(windows)]
    let builder = builder.manage(Activation::default());
    let builder = builder
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            activate(app)
        }))
        .plugin(tauri_plugin_dialog::init());
    #[cfg(any(windows, target_os = "linux"))]
    let builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    #[cfg(not(windows))]
    let builder = builder.plugin(
        tauri_plugin_autostart::Builder::new()
            .app_name("com.water555.thousandponds")
            .arg("--background")
            .build(),
    );
    let app = builder
        .invoke_handler(tauri::generate_handler![dispatch])
        .setup(setup)
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
                window.state::<Arc<Desktop>>().cancel_connect();
            }
        })
        .build(tauri::generate_context!())
        .unwrap_or_else(|err| {
            eprintln!("千潭阁启动失败，{err}");
            std::process::exit(1);
        });

    app.run(|handle, event| match event {
        #[cfg(windows)]
        RunEvent::Ready if handle.state::<Activation>().ready() => show(handle),
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => show(handle),
        RunEvent::ExitRequested { api, .. } => {
            if !handle.state::<update::Controller>().quit() {
                api.prevent_exit();
            }
        }
        RunEvent::Exit => {
            if let Some(host) = handle.try_state::<Arc<Desktop>>() {
                host.shutdown();
            }
        }
        _ => {}
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::{
        ipc::{CallbackFn, InvokeBody},
        test::{INVOKE_KEY, MockRuntime, get_ipc_response, mock_builder},
        webview::InvokeRequest,
    };

    #[cfg(target_os = "linux")]
    #[test]
    fn agent_uses_unmodified_appimage_executable_and_local_cargo_resources() {
        use std::path::Path;
        let mounted = Path::new("/tmp/.mount_demo/usr/lib/千潭阁");
        assert_eq!(
            linux_agent_dir(mounted.into(), true).unwrap(),
            Path::new("/tmp/.mount_demo/usr/libexec/thousandponds")
        );
        let local = Path::new("/workspace/target/debug");
        assert_eq!(linux_agent_dir(local.into(), false).unwrap(), local);
        assert!(linux_agent_dir("/".into(), true).is_err());
    }

    struct NoLogin;

    impl Autostart for NoLogin {
        fn enabled(&self) -> Option<bool> {
            None
        }
        fn set_enabled(&self, _: bool) -> Result<(), String> {
            Err("测试不更改登录项".into())
        }
    }

    #[test]
    fn activation_during_webview_setup_is_delivered_once_on_ready() {
        let startup = Activation::default();
        assert!(!startup.request());
        assert!(!startup.request());
        assert!(startup.ready());
        assert!(!startup.ready());
        assert!(startup.request());
        let background = Activation::default();
        assert!(!background.ready());
        assert!(background.request());
    }

    #[test]
    fn allow_only_packaged_main_document() {
        for suffix in ["", "index.html"] {
            assert!(local_document(
                &format!("{DOCUMENT}{suffix}").parse().unwrap()
            ));
        }
        for suffix in ["index.html?remote", "#extra", "other.html", "index.html/"] {
            assert!(!local_document(
                &format!("{DOCUMENT}{suffix}").parse().unwrap()
            ));
        }
        for url in [
            #[cfg(windows)]
            "tauri://localhost/",
            #[cfg(not(windows))]
            "http://tauri.localhost/",
            "https://tauri.localhost/",
            "http://tauri.localhost:4200/",
            "http://tauri.localhost.example.org/",
            "http://user@tauri.localhost/",
            "https://example.org",
            "http://127.0.0.1:1420/",
            "tauri://localhost:1234/",
            "tauri://localhost.example.org/",
            "tauri://localhost/other.html",
            "file:///tmp/local.html",
            "data:text/html,hello",
        ] {
            assert!(!local_document(&url.parse().unwrap()), "{url}");
        }
    }

    fn invoke(
        view: &tauri::WebviewWindow<MockRuntime>,
        url: &str,
        cmd: &str,
        request: Value,
    ) -> Result<Value, Value> {
        get_ipc_response(
            view,
            InvokeRequest {
                cmd: cmd.into(),
                callback: CallbackFn(0),
                error: CallbackFn(1),
                url: url.parse().unwrap(),
                body: InvokeBody::Json(json!({"request": request})),
                headers: Default::default(),
                invoke_key: INVOKE_KEY.into(),
            },
        )
        .map(|body| body.deserialize().unwrap())
    }

    #[test]
    fn terminal_and_task_picker_share_only_confirmed_directory_trust() {
        let data = tempfile::tempdir().unwrap();
        let host = Desktop::open(&data.path().join("private"), NoLogin, data.path()).unwrap();
        let project = data.path().join("project");
        let child = project.join("child");
        std::fs::create_dir(&project).unwrap();
        let trusted =
            || host.dispatch(json!({"op":"snapshot"}))["snapshot"]["trustedProjects"].clone();

        assert!(host.trust_interactive(&project, |_| false).is_err());
        assert_eq!(trusted(), json!([]));
        // A directory swapped while the native confirmation is visible
        // cannot inherit the user's answer.
        let switched = host.trust_interactive(&project, |_| {
            std::fs::rename(&project, data.path().join("original")).unwrap();
            std::fs::create_dir_all(&child).unwrap();
            true
        });
        assert!(switched.is_err());
        assert_eq!(trusted(), json!([]));

        let (target, identity) = host
            .trust_interactive(&project, |path| {
                assert_eq!(
                    path.canonicalize().unwrap(),
                    project.canonicalize().unwrap()
                );
                true
            })
            .unwrap();
        assert!(!identity.is_empty());
        let records = trusted();
        assert_eq!(records.as_array().unwrap().len(), 1);
        assert_eq!(records[0]["path"], json!(target));
        assert!(records[0].get("identity").is_none());
        assert_eq!(
            host.select_project(&child).unwrap()["pendingTrust"],
            json!([])
        );
        let inherited = host
            .trust_interactive(&child, |_| panic!("unexpected prompt"))
            .unwrap();
        assert_eq!(inherited.0, target.join("child"));
        assert_eq!(trusted(), records);

        let revoked = host.dispatch(json!({"op":"revoke_project_trust","id":records[0]["id"]}));
        assert_eq!(revoked["ok"], true);
        assert!(host.trust_interactive(&child, |_| false).is_err());
        assert_eq!(trusted(), json!([]));
        host.shutdown();
    }

    #[test]
    fn packaged_capability_allows_only_the_main_window_to_dispatch() {
        let data = tempfile::tempdir().unwrap();
        let host =
            Arc::new(Desktop::open(&data.path().join("private"), NoLogin, data.path()).unwrap());
        let builder = mock_builder()
            .manage(update::Controller::new(&host, "0.1.0".into()).unwrap())
            .manage(host.clone())
            .plugin(tauri_plugin_dialog::init());
        #[cfg(not(windows))]
        let builder = builder.plugin(
            tauri_plugin_autostart::Builder::new()
                .app_name("com.water555.test")
                .build(),
        );
        let app = builder
            .invoke_handler(tauri::generate_handler![dispatch])
            .build(tauri::generate_context!())
            .unwrap();
        let window = |label| {
            WebviewWindowBuilder::new(&app, label, Default::default())
                .data_directory(data.path().join("webview"))
                .build()
                .unwrap()
        };
        let main = window("main");
        let other = window("other");
        let create =
            json!({"op":"create_assistant","name":"源泉","parentId":null,"deletable":false});
        let local = DOCUMENT;
        assert!(invoke(&other, local, "dispatch", create.clone()).is_err());
        assert!(invoke(&main, "https://example.org/", "dispatch", create.clone()).is_err());
        assert!(
            invoke(
                &main,
                "https://tauri.localhost/",
                "dispatch",
                create.clone()
            )
            .is_err()
        );
        assert!(invoke(&main, local, "plugin:autostart|is_enabled", Value::Null).is_err());
        let denied = invoke(&main, local, "plugin:dialog|open", Value::Null).unwrap_err();
        assert!(denied.to_string().contains("not allowed"), "{denied}");
        let connect = json!({"op":"start_connect"});
        assert!(invoke(&other, local, "dispatch", connect.clone()).is_err());
        for origin in ["https://ai.water555.com/", "https://codex.water555.com/"] {
            assert!(invoke(&main, origin, "dispatch", connect.clone()).is_err());
        }
        let pick = json!({"op":"pick_project"});
        assert!(invoke(&other, local, "dispatch", pick.clone()).is_err());
        assert!(invoke(&main, "https://example.org/", "dispatch", pick).is_err());
        for op in [
            "confirm_project_trust",
            "cancel_project_trust",
            "revoke_project_trust",
        ] {
            let request = if op == "revoke_project_trust" {
                json!({"op": op, "id":"record"})
            } else {
                json!({"op": op, "projectId":"selection"})
            };
            assert!(invoke(&other, local, "dispatch", request.clone()).is_err());
            assert!(invoke(&main, "https://example.org/", "dispatch", request).is_err());
        }
        for forged in [
            json!({"op":"confirm_project_trust","projectId":"stale","path":data.path()}),
            json!({"op":"trust_interactive","path":data.path()}),
            json!({"op":"pick_project","path":data.path()}),
            json!({"op":"pick_project","paths":[data.path()]}),
            json!({"op":"pick_project","previousProjectId":null}),
            json!({"op":"pick_project","previousProjectId":"stale","paths":[data.path()]}),
        ] {
            assert_eq!(
                invoke(&main, local, "dispatch", forged).unwrap()["ok"],
                false
            );
        }
        let unauthorized =
            json!({"op":"open_interactive","backend":"codex","mode":"api","authorized":false});
        assert!(invoke(&other, local, "dispatch", unauthorized.clone()).is_err());
        assert!(
            invoke(
                &main,
                "https://example.org/",
                "dispatch",
                unauthorized.clone()
            )
            .is_err()
        );
        let refused = invoke(&main, local, "dispatch", unauthorized).unwrap();
        assert_eq!(refused["ok"], false);
        assert!(refused["error"].is_string());
        for op in [
            "linux_credential_status",
            "install_linux_credentials",
            "activate_linux_credentials",
        ] {
            let request = json!({"op":op});
            assert!(invoke(&other, local, "dispatch", request.clone()).is_err());
            assert!(invoke(&main, "https://example.org/", "dispatch", request.clone()).is_err());
            #[cfg(not(target_os = "linux"))]
            assert_eq!(
                invoke(&main, local, "dispatch", request).unwrap()["ok"],
                false
            );
            for field in ["path", "shell", "command", "packages", "args", "authorized"] {
                let bad = json!({"op":op, (field):"/tmp/fake;echo injected"});
                let reply = invoke(&main, local, "dispatch", bad).unwrap();
                assert_eq!(reply["ok"], false);
                assert!(!reply.to_string().contains("injected"));
            }
        }
        let channel = json!({"op":"set_update_channel","channel":"preview"});
        assert!(invoke(&other, local, "dispatch", channel.clone()).is_err());
        assert!(invoke(&main, "https://example.org/", "dispatch", channel.clone()).is_err());
        assert!(invoke(&main, local, "plugin:updater|install", Value::Null).is_err());
        assert!(invoke(&main, local, "plugin:opener|open_url", Value::Null).is_err());
        let initial = invoke(&main, local, "dispatch", json!({"op":"update_status"})).unwrap();
        assert_eq!(initial["update"]["channel"], "stable");
        assert_eq!(initial["update"]["currentVersion"], "0.1.0");
        let changed = invoke(&main, local, "dispatch", channel).unwrap();
        assert_eq!(changed["update"]["channel"], "preview");
        assert_eq!(host.update_channel().unwrap(), "preview");
        for bad in [
            json!({"op":"start_connect","url":"https://example.org"}),
            json!({"op":"start_connect","id":"thirdparty_app"}),
            json!({"op":"save_connect","connectionId":"x","name":"a","defaultModel":"b","url":"https://example.org"}),
            json!({"op":"open_releases","url":"file:///anything"}),
            json!({"op":"check_update","endpoint":"https://example.org"}),
            json!({"op":"install_update","channel":"preview","version":"0.1.1-preview.1","authorized":true}),
            json!({"op":"check_update"}),
        ] {
            let denied = invoke(&main, local, "dispatch", bad).unwrap();
            assert_eq!(denied["ok"], false);
        }
        let saved = invoke(&main, local, "dispatch", create).unwrap();
        assert_eq!(saved["ok"], true);
        let response = invoke(&main, local, "dispatch", json!({"op":"snapshot"})).unwrap();
        let snapshot = &response["snapshot"];
        assert_eq!(snapshot["assistants"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["assistants"][0]["id"], saved["id"]);
        assert_eq!(snapshot["workerRunning"], true);
        assert_eq!(
            snapshot.get("linuxCredentials").is_some(),
            cfg!(target_os = "linux")
        );
        host.shutdown();
    }
}
