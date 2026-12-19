//! Only native callers choose the URL. AppRun sets library and GTK search
//! paths that can crash a newer system browser before it displays the page.
#[cfg(target_os = "linux")]
use gio::{AppLaunchContext, prelude::*};
#[cfg(target_os = "linux")]
use std::{env, ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

pub(super) fn open(url: &str) -> bool {
    #[cfg(target_os = "linux")]
    if matches!(
        tauri::utils::platform::bundle_type(),
        Some(tauri::utils::config::BundleType::AppImage)
    ) {
        let Some(dir) = env::var_os("APPDIR") else {
            return false;
        };
        let Some(context) = launch_context(Path::new(&dir), AppLaunchContext::new()) else {
            return false;
        };
        return gio::AppInfo::launch_default_for_uri(url, Some(&context)).is_ok();
    }
    tauri_plugin_opener::open_url(url, None::<&str>).is_ok()
}

// Let GIO use the desktop's default handler, including D-Bus activation.
// Never change this process's environment: WebKit and the IME need AppRun.
#[cfg(target_os = "linux")]
fn launch_context(appdir: &Path, context: AppLaunchContext) -> Option<AppLaunchContext> {
    if !appdir.is_absolute() || appdir.parent().is_none() {
        return None;
    }
    for entry in context.environment() {
        let bytes = entry.as_bytes();
        let i = bytes.iter().position(|&b| b == b'=')?;
        let name = OsStr::from_bytes(&bytes[..i]);
        let value = OsStr::from_bytes(&bytes[i + 1..]);
        if matches!(
            name.to_str(),
            Some(
                "APPDIR"
                    | "APPIMAGE"
                    | "TARGET_APPIMAGE"
                    | "OWD"
                    | "ARGV0"
                    | "LD_PRELOAD"
                    | "LD_AUDIT"
                    | "FUSERMOUNT_PROG"
            )
        ) {
            context.unsetenv(name);
        } else if env::split_paths(value).any(|p| p.starts_with(appdir)) {
            let host = env::split_paths(value)
                .filter(|p| !p.starts_with(appdir) && !p.as_os_str().is_empty());
            let clean = env::join_paths(host).ok()?;
            if clean.is_empty() {
                context.unsetenv(name);
            } else {
                context.setenv(name, clean);
            }
        }
    }
    Some(context)
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn browser_keeps_host_paths_and_drops_the_appimage_runtime() {
    let dir = Path::new("/tmp/pond mount");
    let vars = [
        ("APPDIR", "/tmp/pond mount"),
        ("APPIMAGE", "/home/user/ThousandPonds.AppImage"),
        (
            "LD_LIBRARY_PATH",
            "/tmp/pond mount/usr/lib:/tmp/pond mount//lib:",
        ),
        (
            "GDK_PIXBUF_MODULE_FILE",
            "/tmp/pond mount//usr/lib/loaders.cache",
        ),
        ("GTK_IM_MODULE_FILE", "/home/user/my cache"),
        ("PATH", "/tmp/pond mount/bin:/tmp/pond mount-other:/usr/bin"),
        ("XDG_DATA_DIRS", "/tmp/pond mount/usr/share:/usr/share:"),
    ];
    let input = AppLaunchContext::new();
    for (name, value) in vars {
        input.setenv(name, value);
    }
    let entries = launch_context(dir, input).unwrap().environment();
    for absent in [
        "APPDIR=",
        "APPIMAGE=",
        "LD_LIBRARY_PATH=",
        "GDK_PIXBUF_MODULE_FILE=",
    ] {
        assert!(
            !entries
                .iter()
                .any(|e| e.to_string_lossy().starts_with(absent))
        );
    }
    for expected in [
        "PATH=/tmp/pond mount-other:/usr/bin",
        "XDG_DATA_DIRS=/usr/share",
        "GTK_IM_MODULE_FILE=/home/user/my cache",
    ] {
        assert!(entries.iter().any(|e| e == expected));
    }
    assert!(launch_context(Path::new(""), AppLaunchContext::new()).is_none());
    assert!(launch_context(Path::new("/"), AppLaunchContext::new()).is_none());
}
