//! The plugin's Windows backend can modify HKLM even when disabling an entry.
//! Restrict both operations to our own HKCU registration. Task Manager and
//! administrator policies can still prevent the registered program starting.
use std::{env, path::Path};
use thousandponds_runtime::app::Autostart;
use windows_registry::{CURRENT_USER, Value};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
// Tauri's stock NSIS uninstaller removes this PRODUCTNAME value except on updates.
const NAME: &str = "千潭阁";
const ERROR: &str = "无法更改当前用户的登录启动，请检查 Windows 启动应用设置。";
const FILE_NOT_FOUND: i32 = 0x80070002_u32 as i32;

pub(super) struct Login;

fn registration(exe: &Path) -> Option<String> {
    let path = exe.to_str()?;
    if !exe.is_absolute()
        || !matches!(exe.components().next(), Some(std::path::Component::Prefix(p))
            if matches!(p.kind(), std::path::Prefix::Disk(_)))
        || !exe.extension()?.eq_ignore_ascii_case("exe")
        || path.contains('"')
        || path.contains(char::is_control)
    {
        return None;
    }
    // HKCU Run takes a REG_SZ command line of at most 260 characters.
    let value = format!(r#""{path}" --background"#);
    (value.encode_utf16().count() <= 260).then_some(value)
}

fn registered(expected: &str) -> Option<bool> {
    match CURRENT_USER.open(RUN).and_then(|key| key.get_value(NAME)) {
        Ok(entry) if entry == Value::from(expected) => Some(true),
        Err(e) if e.code().0 == FILE_NOT_FOUND => Some(false),
        // Refuse to replace an unfamiliar value, even one with the same name.
        _ => None,
    }
}

impl Autostart for Login {
    fn enabled(&self) -> Option<bool> {
        registered(&registration(&env::current_exe().ok()?)?)
    }

    fn set_enabled(&self, enabled: bool) -> Result<(), String> {
        let value = registration(&env::current_exe().map_err(|_| ERROR)?).ok_or(ERROR)?;
        if registered(&value).ok_or(ERROR)? != enabled {
            let key = CURRENT_USER.create(RUN).map_err(|_| ERROR)?;
            if enabled {
                key.set_string(NAME, &value)
            } else {
                key.remove_value(NAME)
            }
            .map_err(|_| ERROR)?;
        }
        if registered(&value) != Some(enabled) {
            return Err(ERROR.into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_nsis_product_name_and_quotes_only_the_native_executable() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(config["productName"], NAME);
        let exe = r"C:\我的 应用 & 文件\thousandponds.exe";
        assert_eq!(
            registration(Path::new(exe)),
            Some(format!(r#""{exe}" --background"#))
        );
        for bad in [
            r"program.exe",
            r"\\host\path\app.exe",
            r"C:\fake.cmd",
            r#"C:\a"b.exe"#,
        ] {
            assert!(registration(Path::new(bad)).is_none());
        }
        let long = format!(r"C:\{}\app.exe", "🌊".repeat(125));
        assert!(registration(Path::new(&long)).is_none());
    }
}
