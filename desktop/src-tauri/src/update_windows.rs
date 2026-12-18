//! Current-user NSIS identity and the foreground-session/update interlock.
use std::{
    env,
    fs::File,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Component, Path, Prefix},
};
use tauri::utils::{config::BundleType, platform::bundle_type};
use windows_registry::{CURRENT_USER, LOCAL_MACHINE, Value};
use windows_sys::Win32::{
    Foundation::ERROR_SHARING_VIOLATION,
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDriveTypeW,
        GetFileInformationByHandle,
    },
    System::WindowsProgramming::DRIVE_FIXED,
};

const PRODUCT: &str = "千潭阁";
const PUBLISHER: &str = "water555";
const IDENTIFIER: &str = "com.water555.thousandponds";
const BINARY: &str = "thousandponds.exe";
const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
const LOCK: &str = "terminal-update.lock";
const UNREGISTERED: &str =
    "仅支持当前用户通过官方 Windows 安装包安装的版本，请检查安装位置和版本。";
const BUSY: &str = "请先结束前台终端和目录选择，等待其他更新完成后再试。";
const UNAVAILABLE: &str = "无法保护本地终端会话，请检查应用数据目录。";

// Reject network/device paths before filesystem access. Check from the root
// down so an existing junction cannot redirect the following metadata lookup.
fn local_directory(path: &Path) -> bool {
    if !path.is_absolute()
        || !matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_)))
    {
        return false;
    }
    let mut ancestors: Vec<_> = path.ancestors().collect();
    let root: Vec<_> = ancestors
        .pop()
        .unwrap()
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    // SAFETY: the input is a NUL-terminated drive root.
    (unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED })
        && ancestors.into_iter().rev().all(|dir| {
            dir.symlink_metadata().is_ok_and(|m| {
                m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            })
        })
}

fn single_file(file: &File) -> bool {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns a live handle and info is a writable output buffer.
    (unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } != 0)
        && info.dwFileAttributes & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) == 0
        && info.nNumberOfLinks == 1
}

fn regular_file(path: &Path) -> bool {
    File::options()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .is_ok_and(|file| single_file(&file))
}

// Match the exact REG_SZ values written by Tauri's x64 NSIS template. In
// particular, it derives the update directory from UninstallString and may
// delete a previous MainBinaryName when it differs from the current name.
fn registration_matches(exe: &Path, version: &str, read: impl Fn(&str) -> Option<Value>) -> bool {
    let Some(dir) = exe.parent().and_then(Path::to_str) else {
        return false;
    };
    let expected = |key: &str, value: &str| read(key) == Some(Value::from(value));
    exe.file_name().is_some_and(|name| name == BINARY)
        && expected("DisplayName", PRODUCT)
        && expected("Publisher", PUBLISHER)
        && expected("DisplayVersion", version)
        && expected("MainBinaryName", BINARY)
        && expected("DisplayIcon", &format!(r#""{dir}\{BINARY}""#))
        && expected("InstallLocation", &format!(r#""{dir}""#))
        && expected("UninstallString", &format!(r#""{dir}\uninstall.exe""#))
}

// FindWixInstall concatenates registry fields without a separator. Missing
// fields are empty strings, so a boundary inside the product is significant.
fn matches_machine_install(display: &str, publisher: &str) -> bool {
    format!("{display}{publisher}").eq_ignore_ascii_case(&format!("{PRODUCT}{PUBLISHER}"))
}

// The stock reinstall page prefers a matching machine-wide WiX installation
// to HKCU even in /UPDATE mode. Do not enter that migration path.
fn no_machine_install() -> windows_registry::Result<bool> {
    let apps = LOCAL_MACHINE.open(UNINSTALL)?;
    for name in apps.keys()? {
        let app = apps.open(name)?;
        if matches_machine_install(
            &app.get_string("DisplayName").unwrap_or_default(),
            &app.get_string("Publisher").unwrap_or_default(),
        ) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn installed(version: &str) -> Result<(), String> {
    if !matches!(bundle_type(), Some(BundleType::Nsis)) {
        return Err(UNREGISTERED.into());
    }
    let exe = env::current_exe().map_err(|_| UNREGISTERED)?;
    let dir = exe.parent().ok_or(UNREGISTERED)?;
    let key = CURRENT_USER
        .open(format!(r"{UNINSTALL}\{PRODUCT}"))
        .map_err(|_| UNREGISTERED)?;
    if !registration_matches(&exe, version, |k| key.get_value(k).ok())
        || !local_directory(dir)
        // The plugin stages verified bytes under the system temporary path.
        || !local_directory(&env::temp_dir())
        || !regular_file(&exe)
        || !regular_file(&dir.join("uninstall.exe"))
        || !no_machine_install().unwrap_or(false)
    {
        return Err(UNREGISTERED.into());
    }
    Ok(())
}

// Share read/write between pickers and consoles, never share delete. An
// exclusive open conflicts atomically with every holder, including the
// installer's own handle after process exit (see update-hooks.nsh).
fn guard(dir: &Path, exclusive: bool) -> Result<File, String> {
    if !local_directory(dir) {
        return Err(UNAVAILABLE.into());
    }
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .share_mode(if exclusive {
            0
        } else {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        })
        .open(dir.join(LOCK))
        .map_err(|err| {
            if err.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) {
                BUSY
            } else {
                UNAVAILABLE
            }
        })?;
    if !single_file(&file) {
        return Err(UNAVAILABLE.into());
    }
    Ok(file)
}

fn session_guard(exclusive: bool) -> Result<File, String> {
    // Desktop::open creates and checks this private directory before any UI
    // action. A stand-alone helper must never create its own fallback root.
    let dir = dirs::data_local_dir()
        .ok_or(UNAVAILABLE)?
        .join(IDENTIFIER)
        .join("local-v1");
    guard(&dir, exclusive)
}

pub(super) fn shared() -> Result<File, String> {
    session_guard(false)
}

pub(super) fn exclusive() -> Result<File, String> {
    session_guard(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_every_field_split_the_installer_would_consider_for_migration() {
        let target = format!("{PRODUCT}{PUBLISHER}");
        for offset in (0..=target.len()).filter(|&i| target.is_char_boundary(i)) {
            assert!(matches_machine_install(
                &target[..offset],
                &target[offset..]
            ));
        }
        assert!(matches_machine_install(PRODUCT, "WATER555"));
        assert!(!matches_machine_install(PRODUCT, ""));
        assert!(!matches_machine_install("无关程序", PUBLISHER));
    }

    #[test]
    fn requires_exact_nsis_registration_for_the_running_installation() {
        let exe = Path::new(r"C:\测试 目录\thousandponds.exe");
        let values = [
            ("DisplayName", "千潭阁"),
            ("Publisher", "water555"),
            ("DisplayVersion", "0.1.0"),
            ("MainBinaryName", "thousandponds.exe"),
            ("DisplayIcon", r#""C:\测试 目录\thousandponds.exe""#),
            ("InstallLocation", r#""C:\测试 目录""#),
            ("UninstallString", r#""C:\测试 目录\uninstall.exe""#),
        ];
        let read = |key: &str| {
            values
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| Value::from(*v))
        };
        assert!(registration_matches(exe, "0.1.0", read));
        assert!(!registration_matches(exe, "0.1.1", read));
        assert!(!registration_matches(
            Path::new(r"C:\other\thousandponds.exe"),
            "0.1.0",
            read
        ));
        assert!(!registration_matches(
            Path::new(r"C:\测试 目录\copy.exe"),
            "0.1.0",
            read
        ));
        for (name, value) in values {
            assert!(!registration_matches(exe, "0.1.0", |key| {
                if key == name {
                    Some(Value::from(format!("{value} /S").as_str()))
                } else {
                    read(key)
                }
            }));
        }
    }

    #[test]
    fn controls_match_installer_and_app_identity() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(config["productName"], PRODUCT);
        assert_eq!(config["identifier"], IDENTIFIER);
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.windows.conf.json")).unwrap();
        let windows = &config["bundle"]["windows"];
        let updater = &config["plugins"]["updater"];
        assert_eq!(updater["requireSignedVersion"], true);
        assert_eq!(updater["allowDowngrades"], false);
        assert_eq!(updater["windows"]["installMode"], "passive");
        assert_eq!(windows["allowDowngrades"], false);
        assert_eq!(windows["nsis"]["installMode"], "currentUser");
        assert_eq!(windows["nsis"]["installerHooks"], "./update-hooks.nsh");
        assert!(include_str!("../update-hooks.nsh").contains(LOCK));
    }

    #[test]
    fn independent_sessions_survive_the_parent_and_exclude_installation() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let picker = guard(dir, false).unwrap();
        let helper = guard(dir, false).unwrap();
        assert!(std::fs::rename(dir.join(LOCK), dir.join("other")).is_err());
        assert_eq!(guard(dir, true).unwrap_err(), BUSY);
        drop(picker);
        assert_eq!(guard(dir, true).unwrap_err(), BUSY);
        drop(helper);
        let updater = guard(dir, true).unwrap();
        assert_eq!(guard(dir, false).unwrap_err(), BUSY);
        assert_eq!(guard(dir, true).unwrap_err(), BUSY);
        drop(updater);
        assert!(guard(dir, false).is_ok());
        std::fs::hard_link(dir.join(LOCK), dir.join("link")).unwrap();
        assert_eq!(guard(dir, false).unwrap_err(), UNAVAILABLE);
    }
}
