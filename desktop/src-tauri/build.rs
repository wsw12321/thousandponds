use std::path::{Path, PathBuf};

// AppImage uses usr/libexec to keep linuxdeploy from rewriting Codex. Cargo
// launches from the profile directory instead. Match tauri-build's OUT_DIR
// handling for both layouts, with and without a target triple.
fn copy_linux_agent() {
    println!("cargo:rerun-if-changed=codex-agent");
    let source = Path::new("codex-agent/codex");
    if !source.is_file() {
        return; // Offline cargo check/test does not need the native CLI.
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let profile = out
        .ancestors()
        .find(|p| p.ends_with("build"))
        .and_then(Path::parent)
        .expect("Cargo build directory");
    let destination = profile.join(source);
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    let staged = out.join("codex.tmp");
    std::fs::copy(source, &staged).expect("无法复制内置 Codex");
    std::fs::rename(staged, destination).expect("无法保存内置 Codex");
}

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        copy_linux_agent();
        // Bind the bundled program to the same version Tauri shows in Settings.
        let base: serde_json::Value =
            serde_json::from_str(include_str!("tauri.conf.json")).unwrap();
        let extra: serde_json::Value = std::env::var("TAURI_CONFIG")
            .map(|s| serde_json::from_str(&s).expect("invalid Tauri configuration"))
            .unwrap_or_default();
        let version = extra
            .get("version")
            .unwrap_or(&base["version"])
            .as_str()
            .unwrap();
        println!("cargo:rustc-env=THOUSANDPONDS_BUNDLE_VERSION={version}");
    }
    let manifest = tauri_build::AppManifest::new().commands(&["dispatch"]);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
        .expect("无法生成桌面命令权限");
}
