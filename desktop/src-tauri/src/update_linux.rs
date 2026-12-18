//! The updater plugin authenticates a raw AppImage. Its Linux install method
//! moves the live image away before writing the new file, so do the handoff
//! here, under both desktop gates, with a same-directory atomic exchange.
use super::update_manifest::{MAX_APPIMAGE_SIZE, appimage_header};
use std::{
    env,
    ffi::{CString, OsStr},
    fs::{self, File, Metadata, Permissions},
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        },
    },
    path::{Path, PathBuf},
};
use tauri::utils::{config::BundleType, platform::bundle_type};

const PATH: &str = "无法确认当前 AppImage 或安装目录权限。请使用原用户安装的官方文件，或手动更新。";
const SPACE: &str = "写入更新失败，请检查安装目录权限和磁盘空间。";
const BUSY: &str = "请先结束前台终端和目录选择，等待其他更新完成后再试。";
const SESSION: &str = "无法保护本地终端会话，请检查应用数据目录。";
const RESTART: &str = "无法启动新版，已恢复原文件。请检查执行权限或手动更新。";
const RECOVER: &str =
    "无法确认恢复结果。请检查安装目录中的 .ThousandPonds-backup- 备份并手动恢复。";

fn uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

fn session(dir: &Path, exclusive: bool) -> Result<File, String> {
    if !exclusive {
        // --native-tui can be launched before the first GUI session.
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|_| SESSION)?;
    }
    let info = dir.symlink_metadata().map_err(|_| SESSION)?;
    if !info.is_dir() || info.uid() != uid() || info.mode() & 0o077 != 0 {
        return Err(SESSION.into());
    }
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join("terminal-update.lock"))
        .map_err(|_| SESSION)?;
    let info = lock.metadata().map_err(|_| SESSION)?;
    if !info.is_file() || info.uid() != uid() || info.nlink() != 1 || info.mode() & 0o077 != 0 {
        return Err(SESSION.into());
    }
    if exclusive {
        lock.try_lock()
    } else {
        lock.try_lock_shared()
    }
    .map_err(|_| BUSY)?;
    Ok(lock)
}

fn session_guard(exclusive: bool) -> Result<File, String> {
    let base = dirs::data_local_dir().ok_or(SESSION)?;
    session(&base.join("com.water555.thousandponds/local-v1"), exclusive)
}

pub(super) fn shared() -> Result<File, String> {
    session_guard(false)
}

pub(super) fn exclusive() -> Result<File, String> {
    session_guard(true)
}

pub(super) fn is_appimage() -> bool {
    cfg!(target_arch = "x86_64")
        && matches!(bundle_type(), Some(BundleType::AppImage))
        && !Path::new("/.flatpak-info").exists()
        && env::var_os("FLATPAK_ID").is_none()
        && env::var_os("SNAP").is_none()
}

// A versioned filename denotes the original download. In-place updates
// deliberately preserve that path, even across multiple upgrades.
fn product_name(name: &str) -> bool {
    if name == "ThousandPonds.AppImage" {
        return true;
    }
    let Some(version) = name
        .strip_prefix("ThousandPonds_")
        .and_then(|v| v.strip_suffix("_amd64.AppImage"))
    else {
        return false;
    };
    ["stable", "preview"]
        .iter()
        .any(|channel| super::update_manifest::valid_version(version, channel))
}

fn trusted_directory(dir: &Path) -> bool {
    // Check from the root down before following any component. Even an
    // owner-only directory under a replaceable parent isn't a safe target.
    let mut chain: Vec<_> = dir.ancestors().collect();
    chain.reverse();
    dir.is_absolute()
        && dir
            .components()
            .all(|c| !matches!(c, std::path::Component::ParentDir))
        && chain.iter().all(|&p| {
            p.symlink_metadata().is_ok_and(|m| {
                m.is_dir()
                    && m.mode() & 0o022 == 0
                    && (p.parent().is_none() || m.uid() == 0 || m.uid() == uid())
                    && (p != dir || (m.uid() == uid() && m.mode() & 0o700 == 0o700))
            })
        })
}

fn regular(m: &Metadata) -> bool {
    m.is_file()
        && m.uid() == uid()
        && m.nlink() == 1
        && m.mode() & 0o7722 == 0o700
        && (64..=MAX_APPIMAGE_SIZE).contains(&m.len())
}

fn cstr(s: &OsStr) -> Result<CString, String> {
    CString::new(s.as_bytes()).map_err(|_| PATH.to_owned())
}

fn runtime_matches(appdir: &Path, image: &Metadata) -> bool {
    if !appdir.is_absolute()
        || env::current_exe().ok().as_deref() != Some(&appdir.join("usr/bin/thousandponds"))
    {
        return false;
    }
    let Some(name) = appdir.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    if name.starts_with(".mount_") {
        // The type 2 runtime leaves its read-only FUSE mount open on fd 1023.
        let Ok(root) = File::open(appdir) else {
            return false;
        };
        let Ok(meta) = root.metadata() else {
            return false;
        };
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        let mut mount = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        // SAFETY: root is open and stat is writable. Read it only on success.
        let fuse = unsafe {
            libc::fstatfs(root.as_raw_fd(), stat.as_mut_ptr()) == 0
                && stat.assume_init().f_type == libc::FUSE_SUPER_MAGIC
                && libc::fstatvfs(root.as_raw_fd(), mount.as_mut_ptr()) == 0
                && mount.assume_init().f_flag & libc::ST_RDONLY != 0
        };
        return fuse && fs::metadata("/proc/self/fd/1023").is_ok_and(|m| same(&m, &meta));
    }
    // Extract-and-run forks the GUI from the outer AppImage process. Require
    // a private extraction root and the actual parent executable, not ARGV0.
    let Some(tmp) = appdir.parent() else {
        return false;
    };
    // SAFETY: getppid has no preconditions.
    let parent = unsafe { libc::getppid() };
    name.starts_with("appimage_extracted_")
        && env::var_os("APPIMAGE_EXTRACT_AND_RUN").is_some()
        && env::temp_dir() == tmp
        && trusted_directory(tmp)
        && tmp.metadata().is_ok_and(|m| m.mode() & 0o077 == 0)
        && fs::metadata(format!("/proc/{parent}/exe")).is_ok_and(|m| same(&m, image))
}

pub(super) struct Installation {
    path: PathBuf,
    dir: File,
    original: File,
    initial: Metadata,
}

impl Installation {
    pub(super) fn detect(version: &str) -> Result<Self, String> {
        // The release gate checks this exact marker without executing the package.
        const BUILD: &str = concat!(
            "ThousandPonds-AppImage-v1:",
            env!("THOUSANDPONDS_BUNDLE_VERSION"),
            "\0"
        );
        if !is_appimage()
            || uid() == 0
            || env::var_os("TARGET_APPIMAGE").is_some()
            || BUILD != format!("ThousandPonds-AppImage-v1:{version}\0")
        {
            return Err(PATH.into());
        }
        let appdir = PathBuf::from(env::var_os("APPDIR").ok_or(PATH)?);
        let image = Self::open(PathBuf::from(env::var_os("APPIMAGE").ok_or(PATH)?))?;
        if !runtime_matches(&appdir, &image.original.metadata().map_err(|_| PATH)?) {
            return Err(PATH.into());
        }
        Ok(image)
    }

    fn open(path: PathBuf) -> Result<Self, String> {
        let parent = path.parent().ok_or(PATH)?;
        if !path
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(product_name)
            || !path.to_str().is_some_and(|s| !s.contains(char::is_control))
            || !trusted_directory(parent)
            || path.canonicalize().map_err(|_| PATH)? != path
        {
            return Err(PATH.into());
        }
        let dir = File::open(parent).map_err(|_| PATH)?;
        let mut original = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|_| PATH)?;
        let mut header = [0; 64];
        original.read_exact(&mut header).map_err(|_| PATH)?;
        if !appimage_header(&header) {
            return Err(PATH.into());
        }
        let image = Self {
            path,
            dir,
            initial: original.metadata().map_err(|_| PATH)?,
            original,
        };
        image.recheck()?;
        Ok(image)
    }

    pub(super) fn recheck(&self) -> Result<(), String> {
        let parent = self.path.parent().ok_or(PATH)?;
        let old = self.original.metadata().map_err(|_| PATH)?;
        let path = cstr(self.path.as_os_str())?;
        let dir = cstr(parent.as_os_str())?;
        if !trusted_directory(parent) || !regular(&old)
            || old.len() != self.initial.len()
            || old.modified().map_err(|_| PATH)? != self.initial.modified().map_err(|_| PATH)?
            || !same(&old, &self.path.symlink_metadata().map_err(|_| PATH)?)
            || !same(&self.dir.metadata().map_err(|_| PATH)?, &parent.metadata().map_err(|_| PATH)?)
            // SAFETY: both paths are live nul-terminated strings for these calls.
            || unsafe { libc::access(path.as_ptr(), libc::R_OK | libc::W_OK | libc::X_OK) != 0
                      || libc::access(dir.as_ptr(), libc::W_OK | libc::X_OK) != 0 }
        {
            return Err(PATH.into());
        }
        Ok(())
    }

    pub(super) fn lock(&self) -> Result<File, String> {
        self.recheck()?;
        let file = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
            .map_err(|_| PATH)?;
        file.try_lock().map_err(|_| BUSY)?;
        if !same(
            &file.metadata().map_err(|_| PATH)?,
            &self.original.metadata().map_err(|_| PATH)?,
        ) {
            return Err(PATH.into());
        }
        Ok(file)
    }

    pub(super) fn install(&self, bytes: &[u8]) -> Result<(), String> {
        let argv0 = cstr(self.path.as_os_str())?;
        let env = restart_environment()?;
        self.replace(bytes, |new| {
            let argv = [argv0.as_ptr(), std::ptr::null()];
            let vars: Vec<_> = env
                .iter()
                .map(|v| v.as_ptr())
                .chain([std::ptr::null()])
                .collect();
            // SAFETY: arrays and nul-terminated strings live through fexecve.
            // No shell, original arguments or path lookup. Successful exec
            // atomically replaces this process and releases the CLOEXEC gates.
            unsafe { libc::fexecve(new.as_raw_fd(), argv.as_ptr(), vars.as_ptr()) };
        })
    }

    fn replace(&self, bytes: &[u8], restart: impl FnOnce(&File)) -> Result<(), String> {
        // Create in the pinned directory, owner-only and subject to umask.
        // Refuse unsupported permissions/filesystems; never chmod or elevate.
        let pinned = format!("/proc/self/fd/{}", self.dir.as_raw_fd());
        let mut stage = tempfile::Builder::new()
            .prefix(".ThousandPonds-backup-")
            .permissions(Permissions::from_mode(0o700))
            .tempfile_in(pinned)
            .map_err(|_| SPACE)?;
        stage
            .write_all(bytes)
            .and_then(|_| stage.as_file().sync_all())
            .map_err(|_| SPACE)?;
        let mut staged = stage.into_temp_path(); // close writer before exec
        let mut new = File::options()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&staged)
            .map_err(|_| SPACE)?;
        let meta = new.metadata().map_err(|_| SPACE)?;
        if !regular(&meta) || meta.len() != bytes.len() as u64 {
            return Err(SPACE.into());
        }
        let mut buf = [0; 32768];
        for chunk in bytes.chunks(buf.len()) {
            new.read_exact(&mut buf[..chunk.len()]).map_err(|_| SPACE)?;
            if &buf[..chunk.len()] != chunk {
                return Err(SPACE.into());
            }
        }
        let file = cstr(self.path.file_name().ok_or(PATH)?)?;
        let backup = cstr(staged.file_name().ok_or(PATH)?)?;
        let exchange = || {
            let fd = self.dir.as_raw_fd();
            // SAFETY: both basenames are nul-terminated; fd pins their directory.
            unsafe {
                libc::renameat2(
                    fd,
                    backup.as_ptr(),
                    fd,
                    file.as_ptr(),
                    libc::RENAME_EXCHANGE,
                ) == 0
            }
        };
        self.recheck()?;
        let old = self.original.metadata().map_err(|_| PATH)?;
        if !same(&meta, &staged.symlink_metadata().map_err(|_| PATH)?) || !exchange() {
            return Err(SPACE.into());
        }
        // After the swap this is the backup, including if rollback itself fails.
        staged.disable_cleanup(true);
        let expected = || {
            staged.symlink_metadata().is_ok_and(|m| same(&m, &old))
                && self.path.symlink_metadata().is_ok_and(|m| same(&m, &meta))
        };
        if expected() && self.dir.sync_all().is_ok() {
            restart(&new); // returns only on exec failure
        }
        if !expected() || !exchange() {
            return Err(RECOVER.into());
        }
        staged.disable_cleanup(false);
        self.dir.sync_all().map_err(|_| RECOVER)?;
        Err(RESTART.into())
    }
}

fn restart_environment() -> Result<Vec<CString>, String> {
    let appdir = env::var_os("APPDIR").ok_or(PATH)?;
    let mut vars = Vec::new();
    for (k, v) in env::vars_os() {
        if matches!(
            k.to_str(),
            Some(
                "APPDIR"
                    | "APPIMAGE"
                    | "TARGET_APPIMAGE"
                    | "OWD"
                    | "ARGV0"
                    | "LD_PRELOAD"
                    | "FUSERMOUNT_PROG"
                    | "LD_AUDIT"
            )
        ) {
            continue;
        }
        // AppRun prefixes library/data paths with its mount point. Preserve
        // the user's original entries and never resolve against the old mount.
        let v = if v
            .as_bytes()
            .windows(appdir.len())
            .any(|w| w == appdir.as_bytes())
        {
            let paths = env::split_paths(&v)
                .filter(|p| !p.starts_with(&appdir) && !p.as_os_str().is_empty());
            env::join_paths(paths).map_err(|_| PATH)?
        } else {
            v
        };
        if !v.is_empty() {
            let mut entry = k;
            entry.push("=");
            entry.push(v);
            vars.push(cstr(&entry)?);
        }
    }
    Ok(vars)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{DirBuilderExt, symlink};

    fn fixture() -> (tempfile::TempDir, PathBuf, Vec<u8>) {
        // Do not relax ownership checks for tests, even when /tmp is shared.
        let temp = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(env::current_dir().unwrap())
            .unwrap();
        let path = temp.path().join("ThousandPonds.AppImage");
        let mut bytes = vec![0; 64];
        bytes[..11].copy_from_slice(b"\x7fELF\x02\x01\x01\x00AI\x02");
        bytes[16..21].copy_from_slice(&[3, 0, 62, 0, 1]);
        bytes[52] = 64;
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o700)
            .open(&path)
            .unwrap()
            .write_all(&bytes)
            .unwrap();
        (temp, path, bytes)
    }

    #[test]
    fn names_bind_the_product_and_architecture_not_the_current_version() {
        for good in [
            "ThousandPonds.AppImage",
            "ThousandPonds_0.1.0_amd64.AppImage",
            "ThousandPonds_1.2.3-preview.10_amd64.AppImage",
        ] {
            assert!(product_name(good));
        }
        for bad in [
            "other.AppImage",
            "ThousandPonds_x_amd64.AppImage",
            "ThousandPonds_1.2.3_arm64.AppImage",
            "ThousandPonds.AppImage.old",
            "ThousandPonds_0.1.0_amd64.deb",
        ] {
            assert!(!product_name(bad));
        }
        assert!(!is_appimage(), "an unbundled process must not self-update");
    }

    #[test]
    fn reject_links_relocated_files_and_unwritable_directories() {
        let (tmp, path, bytes) = fixture();
        let image = Installation::open(path.clone()).unwrap();
        let link = tmp.path().join("ThousandPonds_0.1.0_amd64.AppImage");
        symlink(&path, &link).unwrap();
        assert!(Installation::open(link).is_err());
        let alias = tmp.path().join("alias");
        symlink(tmp.path(), &alias).unwrap();
        assert!(!trusted_directory(&alias));
        let readonly = tmp.path().join("readonly");
        fs::DirBuilder::new().mode(0o500).create(&readonly).unwrap();
        assert!(!trusted_directory(&readonly));
        let moved = tmp.path().join("moved");
        fs::hard_link(&path, &moved).unwrap();
        assert!(image.lock().is_err());
        assert!(Installation::open(path.clone()).is_err());
        fs::remove_file(&path).unwrap();
        fs::copy(&moved, &path).unwrap();
        assert!(image.recheck().is_err());
        assert!(
            image
                .replace(&bytes, |_| panic!("must not restart"))
                .is_err()
        );
        assert_eq!(fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn sessions_and_independent_installers_block_handoff() {
        let (tmp, path, _) = fixture();
        let fresh = tmp.path().join("fresh/local-v1");
        assert!(session(&fresh, true).is_err());
        let _helper = session(&fresh, false).unwrap();
        assert_eq!(session(&fresh, true).unwrap_err(), BUSY);
        let first = session(tmp.path(), false).unwrap();
        let second = session(tmp.path(), false).unwrap();
        drop(first);
        assert_eq!(session(tmp.path(), true).unwrap_err(), BUSY);
        drop(second);
        let _gate = session(tmp.path(), true).unwrap();
        assert_eq!(session(tmp.path(), false).unwrap_err(), BUSY);
        let image = Installation::open(path).unwrap();
        let holder = image.lock().unwrap();
        assert_eq!(image.lock().unwrap_err(), BUSY);
        drop(holder);
        image.lock().unwrap();
        File::options()
            .append(true)
            .open(&image.path)
            .unwrap()
            .write_all(b"manual replacement")
            .unwrap();
        assert!(image.lock().is_err());
    }

    #[test]
    fn failed_staging_or_exec_leaves_original_and_no_partial_file() {
        let (tmp, path, original) = fixture();
        let image = Installation::open(path.clone()).unwrap();
        let _guard = image.lock().unwrap();
        assert_eq!(
            image
                .replace(&[], |_| panic!("empty staging file"))
                .unwrap_err(),
            SPACE
        );
        let mut new = original.clone();
        new.extend_from_slice(b"stage only");
        let error = image
            .replace(&new, |file| {
                assert_eq!(fs::read(&path).unwrap(), new);
                assert!(same(&file.metadata().unwrap(), &path.metadata().unwrap()));
                assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o700);
            })
            .unwrap_err();
        assert_eq!(error, RESTART);
        assert_eq!(fs::read(&path).unwrap(), original);
        assert_eq!(tmp.path().read_dir().unwrap().count(), 1);
        image.recheck().unwrap();
    }
}
