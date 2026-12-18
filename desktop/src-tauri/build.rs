fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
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
