//! Windows data and foreground project paths. Never resolve a user-supplied
//! path through a junction, a network share or a Win32 device alias.
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::ErrorKind,
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_sys::{
    Win32::{
        Foundation::{GENERIC_ALL, GENERIC_WRITE, HLOCAL, LocalFree},
        Security::{
            ACCESS_ALLOWED_ACE, ACE_HEADER,
            Authorization::{
                ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
                ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
                SDDL_REVISION_1, SE_FILE_OBJECT,
            },
            CheckTokenMembership, DACL_SECURITY_INFORMATION, EqualSid, GROUP_SECURITY_INFORMATION,
            GetAce, GetTokenInformation, IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSID,
            SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER, TokenUser,
            WinBuiltinAdministratorsSid, WinCreatorOwnerRightsSid, WinCreatorOwnerSid,
            WinLocalSystemSid,
        },
        Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, DELETE, FILE_APPEND_DATA,
            FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DELETE_CHILD,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
            FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA, GetDriveTypeW,
            GetFileInformationByHandle, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
        },
        System::{
            Com::CoTaskMemFree,
            SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
            Threading::{GetCurrentProcess, OpenProcessToken},
            WindowsProgramming::DRIVE_FIXED,
        },
        UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath},
    },
    core::GUID,
};

const STORAGE: &str = "需要当前用户专属的本机数据目录，请检查文件权限和目录链接。";
const PROJECT: &str = "请选择本机固定磁盘上的普通项目目录，不支持网络路径或目录链接。";
const ACCESS: &str = "无法核对项目目录的所有者和访问权限，请检查目录权限。";
const OWNER: &str = "无法确认当前用户拥有此目录，请选择本人拥有的本机项目目录。";
const SHARED: &str =
    "此目录向其他用户授予了写入权限，可能继承自上级目录。请选择非共享可写的项目目录。";
const SCOPE: &str = "无法确认项目与千潭阁私有数据目录彼此独立，请检查上级目录权限。";
const FILE_SECURITY: &str = "无法核对项目文件的所有者、所属组或访问权限，已停止写入。";

fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain([0]).collect()
}

// SAFETY: the caller owns a live NUL-terminated buffer returned by Windows.
unsafe fn copy_string(value: *const u16) -> Option<String> {
    if value.is_null() {
        return None;
    }
    let mut len = 0;
    unsafe {
        while *value.add(len) != 0 {
            len += 1;
        }
        String::from_utf16(std::slice::from_raw_parts(value, len)).ok()
    }
}

pub(crate) fn known_folder(id: &GUID) -> Result<PathBuf, String> {
    let mut path = null_mut();
    // SAFETY: obtain the current user's path without touching a redirected
    // location. SHGetKnownFolderPath requires CoTaskMemFree even on failure.
    let value = unsafe {
        let hr = SHGetKnownFolderPath(id, KF_FLAG_DONT_VERIFY as u32, null_mut(), &mut path);
        let result = if hr >= 0 { copy_string(path) } else { None };
        CoTaskMemFree(path.cast());
        result
    };
    checked_path(Path::new(&value.ok_or(STORAGE)?)).ok_or_else(|| STORAGE.into())
}

pub(crate) fn local_app_data() -> Result<PathBuf, String> {
    known_folder(&FOLDERID_LocalAppData)
}

fn safe_component(part: &str) -> bool {
    if part.is_empty()
        || part.ends_with(['.', ' '])
        || part.contains([':', '*', '?', '"', '<', '>', '|'])
    {
        return false;
    }
    let stem = part
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "NUL" | "AUX" | "PRN" | "CONIN$" | "CONOUT$"
    ) && !["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| {
            ["¹", "²", "³"].contains(&n) || n.len() == 1 && n.as_bytes()[0].is_ascii_digit()
        })
    })
}

// Accept Rust's canonical verbatim drive prefix only after re-validating all
// components as ordinary DOS names. Check syntax before any filesystem probe.
fn drive_path(path: &Path) -> Option<PathBuf> {
    let raw = path.to_str()?;
    if raw.chars().any(|c| {
        c.is_control()
            || matches!(c,
        '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    }) {
        return None;
    }
    if raw.starts_with(r"\\?\") && raw.contains('/') {
        return None;
    }
    let text = raw.strip_prefix(r"\\?\").unwrap_or(raw).replace('/', "\\");
    let bytes = text.as_bytes();
    if !bytes.first()?.is_ascii_alphabetic() || bytes.get(1..3)? != b":\\" {
        return None;
    }
    let tail = text[3..].strip_suffix('\\').unwrap_or(&text[3..]);
    if !tail.is_empty() && !tail.split('\\').all(safe_component) {
        return None;
    }
    Some(text.into())
}

fn checked_path(path: &Path) -> Option<PathBuf> {
    let path = drive_path(path)?;
    let mut ancestors: Vec<_> = path.ancestors().collect();
    let root = wide(ancestors.pop()?.as_os_str());
    // SAFETY: root is an absolute, NUL-terminated drive root.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
        return None;
    }
    for part in ancestors.into_iter().rev() {
        match part.symlink_metadata() {
            Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => (),
            Err(e) if e.kind() == ErrorKind::NotFound => break,
            _ => return None,
        }
    }
    Some(path)
}

pub(crate) fn local_path(path: &Path) -> bool {
    checked_path(path).is_some()
}

struct LocalBuffer(HLOCAL);
impl Drop for LocalBuffer {
    fn drop(&mut self) {
        // SAFETY: each instance owns one LocalAlloc-compatible Win32 output.
        unsafe {
            LocalFree(self.0);
        }
    }
}

// Compare the original and staged files by handle. Keep the SDDL in memory
// only, since it includes account identifiers and the access rules.
pub(crate) fn file_security(file: &File) -> Result<String, String> {
    let flags = OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
    let (mut owner, mut group, mut acl, mut sd) = (null_mut(), null_mut(), null_mut(), null_mut());
    // SAFETY: the handle is borrowed for the call. The pointers to the owner,
    // group and DACL are part of sd. Both returned allocations live through
    // conversion and the copy of the NUL-terminated string.
    unsafe {
        if GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            flags,
            &mut owner,
            &mut group,
            &mut acl,
            null_mut(),
            &mut sd,
        ) != 0
            || sd.is_null()
        {
            return Err(FILE_SECURITY.into());
        }
        let _descriptor = LocalBuffer(sd);
        if owner.is_null() || group.is_null() || acl.is_null() {
            return Err(FILE_SECURITY.into());
        }
        let mut text = null_mut();
        if ConvertSecurityDescriptorToStringSecurityDescriptorW(
            sd,
            SDDL_REVISION_1,
            flags,
            &mut text,
            null_mut(),
        ) == 0
            || text.is_null()
        {
            return Err(FILE_SECURITY.into());
        }
        let _text = LocalBuffer(text.cast());
        copy_string(text)
            .filter(|value| value.contains("O:") && value.contains("G:") && value.contains("D:"))
            .ok_or_else(|| FILE_SECURITY.into())
    }
}

// Keep TOKEN_USER and its pointed-to SID in one aligned, stable allocation.
struct User(Vec<usize>);
impl User {
    fn current() -> Result<Self, String> {
        let mut handle = null_mut();
        let bytes = size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize;
        let mut buf = vec![0usize; bytes.div_ceil(size_of::<usize>())];
        // SAFETY: OpenProcessToken yields an owned handle. The aligned buffer
        // is long enough for TOKEN_USER and a maximum-sized SID.
        unsafe {
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut handle) == 0 {
                return Err(STORAGE.into());
            }
            let token = OwnedHandle::from_raw_handle(handle);
            let mut used = 0;
            if GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                buf.as_mut_ptr().cast(),
                bytes as u32,
                &mut used,
            ) == 0
            {
                return Err(STORAGE.into());
            }
        }
        Ok(Self(buf))
    }

    fn sid(&self) -> PSID {
        // SAFETY: current() obtained a TOKEN_USER in this retained buffer.
        unsafe { (*self.0.as_ptr().cast::<TOKEN_USER>()).User.Sid }
    }

    fn descriptor(&self) -> Result<LocalBuffer, String> {
        // SAFETY: the SID is valid for self's lifetime. Both Win32 results
        // are owned allocations and the SDDL string lives through conversion.
        unsafe {
            let mut sid = null_mut();
            if ConvertSidToStringSidW(self.sid(), &mut sid) == 0 {
                return Err(STORAGE.into());
            }
            let _name = LocalBuffer(sid.cast());
            let sid = copy_string(sid).ok_or(STORAGE)?;
            // Protected, inheritable DACL set atomically at creation. This
            // cannot inherit broad access from a shared temporary directory.
            let sddl = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})");
            let mut descriptor = null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(OsStr::new(&sddl)).as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ) == 0
            {
                return Err(STORAGE.into());
            }
            Ok(LocalBuffer(descriptor))
        }
    }

    fn check_access(&self, file: &File, private: bool) -> Result<(), &'static str> {
        const WRITE: u32 = GENERIC_WRITE
            | GENERIC_ALL
            | FILE_WRITE_DATA
            | FILE_APPEND_DATA
            | FILE_WRITE_ATTRIBUTES
            | FILE_WRITE_EA
            | FILE_DELETE_CHILD
            | DELETE
            | WRITE_DAC
            | WRITE_OWNER;
        let (mut owner, mut acl, mut sd) = (null_mut(), null_mut(), null_mut());
        // SAFETY: Win32 supplies a self-contained security descriptor and
        // valid owner/DACL pointers. Keep it alive through the last SID check.
        unsafe {
            if GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut acl,
                null_mut(),
                &mut sd,
            ) != 0
            {
                return Err(ACCESS);
            }
            let _buffer = LocalBuffer(sd);
            if owner.is_null() || acl.is_null() {
                return Err(ACCESS);
            }
            // An elevated process may create files owned by Administrators.
            let mut member = 0;
            if EqualSid(owner, self.sid()) == 0
                && (IsWellKnownSid(owner, WinBuiltinAdministratorsSid) == 0
                    || CheckTokenMembership(null_mut(), owner, &mut member) == 0
                    || member == 0)
            {
                return Err(OWNER);
            }
            // Reject unknown ACE formats and any excessive grant, even if a
            // separate deny entry could mask it. Also check inheritable grants.
            for i in 0..(*acl).AceCount {
                let mut raw = null_mut();
                if GetAce(acl, i.into(), &mut raw) == 0 {
                    return Err(ACCESS);
                }
                let header = &*raw.cast::<ACE_HEADER>();
                match u32::from(header.AceType) {
                    ACCESS_DENIED_ACE_TYPE => continue,
                    ACCESS_ALLOWED_ACE_TYPE
                        if usize::from(header.AceSize) >= size_of::<ACCESS_ALLOWED_ACE>() => {}
                    _ => return Err(ACCESS),
                }
                let ace = raw.cast::<ACCESS_ALLOWED_ACE>();
                let sid = (&raw mut (*ace).SidStart).cast();
                if (private || (*ace).Mask & WRITE != 0)
                    && EqualSid(sid, self.sid()) == 0
                    && ![
                        WinLocalSystemSid,
                        WinBuiltinAdministratorsSid,
                        WinCreatorOwnerSid,
                        WinCreatorOwnerRightsSid,
                    ]
                    .iter()
                    .any(|&kind| IsWellKnownSid(sid, kind) != 0)
                {
                    return Err(SHARED);
                }
            }
        }
        Ok(())
    }
}

fn open_metadata(path: &Path) -> std::io::Result<File> {
    open_attributes(path, READ_CONTROL)
}

fn open_attributes(path: &Path, extra_access: u32) -> std::io::Result<File> {
    File::options()
        .access_mode(FILE_READ_ATTRIBUTES | extra_access)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
}

fn inspect(file: &File, dir: bool) -> Option<BY_HANDLE_FILE_INFORMATION> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: borrowed handle with attributes access and valid output buffer.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0) != dir
        || (!dir && info.nNumberOfLinks != 1)
    {
        return None;
    }
    Some(info)
}

fn file_identity(info: &BY_HANDLE_FILE_INFORMATION) -> (u64, u64) {
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    (u64::from(info.dwVolumeSerialNumber), index)
}

pub(crate) fn directory(dir: &Path) -> Result<(PathBuf, (u64, u64)), String> {
    let path = checked_path(dir)
        .filter(|p| p.parent().is_some())
        .ok_or(PROJECT)?;
    let file = open_metadata(&path).map_err(|_| ACCESS)?;
    let info = inspect(&file, true).ok_or(PROJECT)?;
    let identity = file_identity(&info);
    if identity.1 == 0 {
        return Err(PROJECT.into());
    }
    User::current()
        .map_err(|_| ACCESS)?
        .check_access(&file, false)?;
    Ok((path, identity))
}

pub(crate) fn ensure_private(dir: &Path) -> Result<(), String> {
    let path = checked_path(dir).ok_or(STORAGE)?;
    let user = User::current()?;
    fs::create_dir_all(path.parent().ok_or(STORAGE)?).map_err(|_| STORAGE)?;
    let descriptor = user.descriptor()?;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: path and the protected descriptor remain alive through creation.
    let name = wide(path.as_os_str());
    if unsafe { CreateDirectoryW(name.as_ptr(), &attrs) } == 0
        && std::io::Error::last_os_error().kind() != ErrorKind::AlreadyExists
    {
        return Err(STORAGE.into());
    }
    let dir = open_metadata(&path).map_err(|_| STORAGE)?;
    if inspect(&dir, true).is_none() || user.check_access(&dir, true).is_err() {
        return Err(STORAGE.into());
    }
    Ok(())
}

// A web client may inspect an existing endpoint, but must never create
// storage, open SQLite, or take the executor's lock during discovery.
#[cfg(feature = "local-ipc")]
pub(crate) fn private_directory(dir: &Path) -> bool {
    checked_path(dir)
        .and_then(|path| open_metadata(&path).ok())
        .is_some_and(|file| {
            inspect(&file, true).is_some()
                && User::current().is_ok_and(|u| u.check_access(&file, true).is_ok())
        })
}

#[cfg(feature = "local-ipc")]
pub(crate) fn private_file(file: &File) -> bool {
    inspect(file, false).is_some()
        && User::current().is_ok_and(|u| u.check_access(file, true).is_ok())
}

pub(crate) fn check_files(dir: &Path, lock: &File) -> Result<(), String> {
    let user = User::current()?;
    let valid =
        |file: &File| inspect(file, false).is_some() && user.check_access(file, true).is_ok();
    if !valid(lock) {
        return Err(STORAGE.into());
    }
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let path = dir.join(format!("thousandponds.sqlite3{suffix}"));
        match open_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Ok(file) if valid(&file) => (),
            _ => return Err(STORAGE.into()),
        }
    }
    Ok(())
}

// Do not put the app's private profile inside the chosen project or let
// an app-internal folder become the project. Compare file IDs, including
// short-name aliases, instead of case-sensitive path strings.
pub(crate) fn check_project_scope(dir: &Path, identity: (u64, u64)) -> Result<(), String> {
    let app = local_app_data()?.join("com.water555.thousandponds");
    check_scope(dir, identity, &app)
}

fn check_scope(dir: &Path, identity: (u64, u64), app: &Path) -> Result<(), String> {
    if !local_path(app) {
        return Err(SCOPE.into());
    }
    let id = |path: &Path| -> Result<(u64, u64), String> {
        // Only compare identities here. A user can own the project and read
        // ancestor attributes without permission to read an ancestor's DACL.
        // directory() still requires READ_CONTROL on the selected root.
        let file = open_attributes(path, 0).map_err(|_| SCOPE)?;
        let info = inspect(&file, true).ok_or(SCOPE)?;
        let id = file_identity(&info);
        if id.1 == 0 {
            return Err(SCOPE.into());
        }
        Ok(id)
    };
    for ancestor in app.ancestors() {
        if ancestor.try_exists().map_err(|_| SCOPE)? && id(ancestor)? == identity {
            return Err(SCOPE.into());
        }
    }
    if app.try_exists().map_err(|_| SCOPE)? {
        let app_id = id(app)?;
        for ancestor in dir.ancestors() {
            if id(ancestor)? == app_id {
                return Err(SCOPE.into());
            }
        }
    }
    Ok(())
}

pub(crate) fn private_temp() -> Result<tempfile::TempDir, String> {
    let base = local_app_data()?
        .join("com.water555.thousandponds")
        .join("terminal-v1");
    private_temp_in(&base)
}

pub(crate) fn private_temp_in(base: &Path) -> Result<tempfile::TempDir, String> {
    ensure_private(base)?;
    let temp = tempfile::Builder::new()
        .prefix("session-")
        .rand_bytes(24)
        .tempdir_in(base)
        .map_err(|_| STORAGE)?;
    ensure_private(temp.path())?;
    Ok(temp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_remote_device_ambiguous_and_spoofed_names_before_io() {
        for path in [
            "",
            "relative",
            r"\\server\share",
            r"\\?\UNC\server\share",
            r"\\.\C:\demo",
            r"\\?\GLOBALROOT\Device\HarddiskVolume1",
            r"C:folder",
            r"C:\demo:stream",
            r"C:\folder\..\somewhere",
            r"C:\folder.",
            r"C:\folder ",
            r"C:\folder\NUL.txt",
            r"C:\project\Com¹",
            r"C:\AUX",
            "C:\\folder\n",
            "C:\\ab\u{202e}cd",
        ] {
            assert!(drive_path(Path::new(path)).is_none(), "{path}");
        }
        assert_eq!(
            drive_path(Path::new(r"\\?\C:\项目 #1 & (test)")),
            Some(PathBuf::from(r"C:\项目 #1 & (test)"))
        );
    }

    #[test]
    fn private_directory_supports_unicode_and_detects_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("项目 & 100% (a)");
        ensure_private(&project).unwrap();
        let (path, identity) = directory(&project).unwrap();
        assert!(local_path(&project.join(r"future\missing.json")));
        assert_eq!(
            directory(&path.canonicalize().unwrap()).unwrap().1,
            identity
        );
        fs::rename(&path, temp.path().join("old")).unwrap();
        ensure_private(&project).unwrap();
        assert_ne!(directory(&project).unwrap().1, identity);
        assert!(directory(path.ancestors().last().unwrap()).is_err());
    }

    #[test]
    fn staged_security_matches_inherited_but_not_protected_file_rules() {
        use windows_sys::Win32::{
            Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE},
            Storage::FileSystem::{CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL},
        };

        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        ensure_private(&project).unwrap();
        let inherited = File::create_new(project.join("main.js")).unwrap();
        let staged = tempfile::NamedTempFile::new_in(&project).unwrap();
        let expected = file_security(staged.as_file()).unwrap();
        assert!(file_security(&inherited).unwrap() == expected);

        // Explicitly protect the second file from inheriting the directory's
        // rules, even though both files remain writable by this user.
        let descriptor = User::current().unwrap().descriptor().unwrap();
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: 0,
        };
        let path = wide(project.join("protected.js").as_os_str());
        // SAFETY: path and the descriptor remain valid through creation.
        // A successful call transfers one owned handle to File.
        let protected = unsafe {
            let handle = CreateFileW(
                path.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                &attrs,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            );
            assert_ne!(handle, INVALID_HANDLE_VALUE);
            File::from_raw_handle(handle)
        };
        assert!(file_security(&protected).unwrap() != expected);
    }

    #[test]
    fn reject_projects_above_or_inside_the_private_profile() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("data");
        let app = parent.join("app");
        let child = app.join("terminal-v1");
        let other = temp.path().join("sibling");
        for path in [&parent, &app, &child, &other] {
            ensure_private(path).unwrap();
        }
        for path in [&parent, &app, &child] {
            assert!(check_scope(path, directory(path).unwrap().1, &app).is_err());
        }
        check_scope(&other, directory(&other).unwrap().1, &app).unwrap();
    }

    #[test]
    fn sqlite_and_lock_file_cannot_have_other_names() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("storage");
        ensure_private(&dir).unwrap();
        let lock_path = dir.join("worker.lock");
        let lock = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .unwrap();
        check_files(&dir, &lock).unwrap();
        let outside = temp.path().join("unrelated");
        fs::write(&outside, b"fixture").unwrap();
        let wal = dir.join("thousandponds.sqlite3-wal");
        fs::hard_link(&outside, &wal).unwrap();
        assert!(check_files(&dir, &lock).is_err());
        fs::remove_file(wal).unwrap();
        fs::hard_link(lock_path, temp.path().join("second")).unwrap();
        assert!(check_files(&dir, &lock).is_err());
    }
}
