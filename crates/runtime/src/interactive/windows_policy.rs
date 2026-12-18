//! Native CLI policy locations are authoritative even for a private profile.
//! Test presence only; never fetch the value, follow a policy path from the
//! registry or try to disable a machine's administrative settings.
use crate::windows_storage::{known_folder, local_path};
use std::{io, os::windows::fs::MetadataExt, path::Path, ptr::null_mut};
use windows_sys::Win32::{
    Foundation::ERROR_FILE_NOT_FOUND,
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_NOEXPAND, RRF_RT_ANY,
        RRF_SUBKEY_WOW6464KEY, RegGetValueW,
    },
    UI::Shell::{FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_Windows},
};

fn missing_value(hive: HKEY, key: &str, value: &str) -> bool {
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<_>>();
    let key = wide(key);
    let value = wide(value);
    let mut bytes = 0;
    // SAFETY: hive is a predefined registry handle. Names are NUL-terminated
    // and live through the call. Only the buffer size is requested.
    let status = unsafe {
        RegGetValueW(
            hive,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_ANY | RRF_NOEXPAND | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            null_mut(),
            &mut bytes,
        )
    };
    // Access denied, unsupported types and unexpected errors all stop launch.
    status == ERROR_FILE_NOT_FOUND
}

// Reject reparse points in the policy directory chain, including dangling
// junctions. An absent directory has no files. An empty list of names means
// the CLI loads all files in that directory, so reject the directory itself.
pub(super) fn files_absent(root: &Path, dirs: &[&str], names: &[&str]) -> bool {
    let mut path = root.to_path_buf();
    for dir in dirs {
        path.push(dir);
        match path.symlink_metadata() {
            Err(e) => return e.kind() == io::ErrorKind::NotFound,
            Ok(m) if m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {}
            Ok(_) => return false,
        }
    }
    !names.is_empty()
        && names.iter().all(|name| {
            matches!(path.join(name).symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
        })
}

pub(super) fn codex() -> bool {
    // 0.178.0 uses the ProgramData known folder and an optional HKLM path.
    // It can fall back to C:\ProgramData if the relocated folder is missing.
    let files = ["config.toml", "requirements.toml", "managed_config.toml"];
    let dirs = ["OpenAI", "Codex"];
    let fallback = Path::new(r"C:\ProgramData");
    missing_value(
        HKEY_LOCAL_MACHINE,
        r"SOFTWARE\Policies\OpenAI\Codex",
        "RequirementsPath",
    ) && known_folder(&FOLDERID_ProgramData).is_ok_and(|root| files_absent(&root, &dirs, &files))
        && local_path(fallback)
        && files_absent(fallback, &dirs, &files)
}

pub(super) fn claude() -> bool {
    let fallback = Path::new(r"C:\Program Files");
    let files = [
        "managed-settings.json",
        "managed-settings.d",
        "managed-mcp.json",
    ];
    [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER]
        .into_iter()
        .all(|hive| missing_value(hive, r"SOFTWARE\Policies\ClaudeCode", "Settings"))
        && known_folder(&FOLDERID_ProgramFiles)
            .is_ok_and(|root| files_absent(&root, &["ClaudeCode"], &files))
        && local_path(fallback)
        && files_absent(fallback, &["ClaudeCode"], &files)
}

pub(super) fn opencode() -> bool {
    // 2.6.1 resolves ProgramData relative to the Windows drive rather than
    // consulting the process environment or a relocated known folder.
    missing_value(HKEY_LOCAL_MACHINE, r"SOFTWARE\Policies\opencode", "Config")
        && known_folder(&FOLDERID_Windows).is_ok_and(|windows| {
            windows
                .ancestors()
                .last()
                .is_some_and(|drive| files_absent(drive, &["ProgramData", "opencode"], &[]))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn absent_policy_is_distinct_from_a_present_or_invalid_location() {
        let root = tempfile::tempdir().unwrap();
        let dirs = ["OpenAI", "Codex"];
        let files = ["config.toml", "requirements.toml"];
        assert!(files_absent(root.path(), &dirs, &files));
        let dir = root.path().join(r"OpenAI\Codex");
        fs::create_dir_all(&dir).unwrap();
        assert!(files_absent(root.path(), &dirs, &files));
        assert!(!files_absent(root.path(), &dirs, &[]));
        fs::write(dir.join("requirements.toml"), b"").unwrap();
        assert!(!files_absent(root.path(), &dirs, &files));
        fs::write(root.path().join("ClaudeCode"), b"").unwrap();
        assert!(!files_absent(
            root.path(),
            &["ClaudeCode"],
            &["managed-settings.json"]
        ));
    }

    #[test]
    fn registry_probe_checks_presence_without_reading_policy_data() {
        let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        assert!(!missing_value(
            HKEY_LOCAL_MACHINE,
            key,
            "CurrentBuildNumber"
        ));
        assert!(missing_value(
            HKEY_LOCAL_MACHINE,
            key,
            "ThousandPondsMissingTestValue"
        ));
    }
}
