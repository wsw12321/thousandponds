//! The model supplies relative names, never a working directory. Reopen and
//! compare the complete selected directory chain and Git marker on each use.
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const SCOPE: &str = "请选择本人拥有的本机 Git 项目根目录，不支持链接、系统目录或已失效的项目。";
const DENIED: &str = "项目路径或文件不受支持，请检查目录、权限、链接及敏感文件。";
const TEXT: &str = "仅支持不含凭据的 UTF-8 源文件，每个文件最多 64 KiB。";
const CHANGED: &str = "审批期间文件已变更，未写入。";
const LARGE: &str = "项目过大，无法安全复制或列出。";
const LIMIT: u64 = 64 * 1024;
type Result<T> = std::result::Result<T, String>;

fn printable(text: &str) -> bool {
    !text.chars().any(|c| {
        c.is_control()
            || matches!(c,
        '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

// One syntax on all platforms. Never reinterpret Win32 device paths, alternate
// streams, short-name aliases, or names whose displayed form is ambiguous.
fn allowed(name: &str) -> bool {
    if name.is_empty()
        || name.len() > 255
        || !printable(name)
        || name.starts_with(['.', ' '])
        || name.ends_with(['.', ' '])
        || name.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|', '~'])
    {
        return false;
    }
    let name = name.to_ascii_lowercase();
    let stem = name.split('.').next().unwrap().trim_end();
    ![
        "con",
        "prn",
        "aux",
        "nul",
        "conin$",
        "conout$",
        "id_rsa",
        "id_ed25519",
        "id_ecdsa",
        "id_dsa",
        "auth",
        "env",
        "token",
        "tokens",
        "oauth",
        "cookies",
        "key",
        "node_modules",
        "target",
        "dist",
        "vendor",
        "venv",
        "__pycache__",
    ]
    .contains(&stem)
        && !["com", "lpt"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|n| {
                matches!(n, "¹" | "²" | "³") || n.len() == 1 && n.as_bytes()[0].is_ascii_digit()
            })
        })
        && ![
            "credential",
            "password",
            "secret",
            "private_key",
            "private-key",
            "access_token",
            "access-token",
            "apikey",
            "api_key",
            "api-key",
            "kubeconfig",
            "service-account",
            "service_account",
            "keystore",
        ]
        .iter()
        .any(|word| name.contains(word))
}

fn source(name: &str) -> bool {
    const EXTENSIONS: &[&str] = &[
        "rs", "c", "cc", "cpp", "h", "hpp", "cs", "go", "java", "kt", "swift", "py", "pyi", "rb",
        "php", "js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "vue", "svelte", "html",
        "css", "scss", "sql", "sh", "toml", "json", "jsonc", "yml", "yaml", "xml", "md", "txt",
    ];
    let name = name.to_ascii_lowercase();
    [
        "makefile",
        "license",
        "readme",
        "cargo.lock",
        "yarn.lock",
        "go.mod",
        "go.sum",
        "dockerfile",
    ]
    .contains(&name.as_str())
        || name
            .rsplit_once('.')
            .is_some_and(|(_, ext)| EXTENSIONS.contains(&ext))
}

// Defense in depth for common embedded tokens. Source names and content
// checks cannot establish that arbitrary user code contains no secrets.
fn text_ok(text: &str) -> Result<()> {
    if text.len() as u64 > LIMIT || text.contains('\0') {
        return Err(TEXT.into());
    }
    let lower = text.to_ascii_lowercase();
    if [
        "private key-----",
        "authorization: bearer ",
        "github_pat_",
        "ghp_",
        "sk-proj-",
        "aws_secret_access_key",
        "_authtoken=",
        "://oauth2:",
    ]
    .iter()
    .any(|s| lower.contains(s))
        || lower.lines().any(|line| {
            let Some((key, value)) = line.split_once(['=', ':']) else {
                return false;
            };
            let key = key
                .split_ascii_whitespace()
                .next_back()
                .unwrap_or_default()
                .trim_matches(['"', '\'', '{', '['])
                .replace(['_', '-'], "");
            matches!(
                key.as_str(),
                "password"
                    | "secret"
                    | "token"
                    | "apikey"
                    | "accesstoken"
                    | "refreshtoken"
                    | "clientsecret"
                    | "privatekey"
            ) && !value.trim().is_empty()
        })
    {
        return Err(TEXT.into());
    }
    Ok(())
}

struct Node {
    file: File,
    path: PathBuf,
    id: (u64, u64),
    directory: bool,
}

impl Node {
    fn child(&self, name: &str) -> Result<Option<Node>> {
        if !self.directory || !allowed(name) {
            return Err(DENIED.into());
        }
        match os::open(Some(self), &self.path.join(name), false, true) {
            Ok(node) if self.id.0 == node.id.0 => Ok(Some(node)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            _ => Err(DENIED.into()),
        }
    }

    fn read(self) -> Result<String> {
        if self.directory {
            return Err(DENIED.into());
        }
        let mut text = String::new();
        self.file
            .take(LIMIT + 1)
            .read_to_string(&mut text)
            .map_err(|_| TEXT)?;
        text_ok(&text)?;
        Ok(text)
    }

    fn previous(&self, name: &str) -> Result<Option<String>> {
        if !source(name) {
            return Err(DENIED.into());
        }
        self.child(name)?.map(Node::read).transpose()
    }
}

pub(super) struct Root {
    // Keeping the handles alive also prevents file-id reuse after removal.
    ancestors: Vec<Node>,
    git: Node,
}

impl Root {
    pub(super) fn open(path: &Path) -> Result<Self> {
        Self::acquire(path, false)
    }

    fn acquire(path: &Path, locked: bool) -> Result<Self> {
        let path = os::project(path)?;
        if path.parent().is_none()
            || path.ancestors().count() > 64
            || !path.to_str().is_some_and(printable)
            || std::env::home_dir().is_some_and(|home| home.starts_with(&path))
            || path.iter().any(|c| {
                c.eq_ignore_ascii_case("com.water555.thousandponds")
                    || c.eq_ignore_ascii_case(".git")
                    || c.eq_ignore_ascii_case(".codex")
                    || c.eq_ignore_ascii_case(".ssh")
            })
        {
            return Err(SCOPE.into());
        }
        let mut ancestors = Vec::new();
        for parent in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let node = os::open(ancestors.last(), parent, true, locked).map_err(|_| SCOPE)?;
            if !node.directory {
                return Err(SCOPE.into());
            }
            ancestors.push(node);
        }
        let root = ancestors.last().ok_or(SCOPE)?;
        let git = os::open(Some(root), &path.join(".git"), true, locked).map_err(|_| SCOPE)?;
        if !git.directory || git.id.0 != root.id.0 {
            return Err(SCOPE.into());
        }
        Ok(Self { ancestors, git })
    }

    pub(super) fn path(&self) -> &Path {
        &self.ancestors.last().unwrap().path
    }

    pub(super) fn check(&self) -> Result<()> {
        self.pin().map(drop)
    }

    fn pin(&self) -> Result<Self> {
        let fresh = Self::acquire(self.path(), true)?;
        if self.git.id != fresh.git.id
            || !self
                .ancestors
                .iter()
                .map(|n| n.id)
                .eq(fresh.ancestors.iter().map(|n| n.id))
        {
            return Err(SCOPE.into());
        }
        Ok(fresh)
    }

    fn directory<T>(&self, path: &str, operation: impl FnOnce(&Node) -> Result<T>) -> Result<T> {
        let pinned = self.pin()?;
        let mut parents = vec![];
        let mut dir = pinned.ancestors.last().unwrap();
        if path != "." {
            if path.len() > 1024 || path.split('/').count() > 32 {
                return Err(DENIED.into());
            }
            for name in path.split('/') {
                parents.push(dir.child(name)?.filter(|n| n.directory).ok_or(DENIED)?);
                dir = parents.last().unwrap();
            }
        }
        operation(dir)
    }

    pub(super) fn list(&self, path: &str) -> Result<String> {
        self.directory(path, |dir| {
            let mut entries = vec![];
            let mut size = 0;
            for name in os::names(dir)? {
                if !allowed(&name) {
                    continue;
                }
                // Do not advertise an inaccessible entry, even as a file name.
                let Ok(Some(node)) = dir.child(&name) else {
                    continue;
                };
                if node.directory || source(&name) {
                    size += name.len() + 2;
                    if size > 16 * 1024 {
                        return Err(LARGE.into());
                    }
                    entries.push(if node.directory {
                        format!("{name}/")
                    } else {
                        name
                    });
                }
            }
            entries.sort();
            Ok(entries.join("\n"))
        })
    }

    pub(super) fn previous(&self, path: &str) -> Result<Option<String>> {
        let (parent, name) = split(path)?;
        self.directory(parent, |dir| dir.previous(name))
    }

    pub(super) fn read(&self, path: &str) -> Result<String> {
        self.previous(path)?.ok_or_else(|| DENIED.into())
    }

    pub(super) fn write(&self, path: &str, content: &str, expected: Option<&str>) -> Result<()> {
        let (parent, name) = split(path)?;
        text_ok(content)?;
        self.directory(parent, |dir| {
            if dir.previous(name)?.as_deref() != expected {
                return Err(CHANGED.into());
            }
            // Stage the replacement in this directory. Never open the target
            // with truncation, even when the owner approved an existing file.
            os::replace(dir, name, content, expected.is_some()).map_err(|_| DENIED.to_string())
        })
    }

    /// Destination is a new, private, empty directory owned by the runner.
    pub(super) fn snapshot(&self, dest: &Path) -> Result<usize> {
        let pinned = self.pin()?;
        if !dest.symlink_metadata().is_ok_and(|m| m.is_dir())
            || dest.read_dir().map_err(|_| DENIED)?.next().is_some()
        {
            return Err(DENIED.into());
        }
        let mut budget = Budget::default();
        budget.copy(pinned.ancestors.last().unwrap(), dest, 0)?;
        self.check()?;
        Ok(budget.files)
    }
}

fn split(path: &str) -> Result<(&str, &str)> {
    let pair = path.rsplit_once('/').unwrap_or((".", path));
    if path.len() > 1024 || path.starts_with("./") || !allowed(pair.1) {
        return Err(DENIED.into());
    }
    Ok(pair)
}

#[derive(Default)]
struct Budget {
    files: usize,
    entries: usize,
    bytes: usize,
}

impl Budget {
    fn copy(&mut self, dir: &Node, dest: &Path, depth: usize) -> Result<()> {
        if depth > 32 {
            return Err(LARGE.into());
        }
        for name in os::names(dir)? {
            if !allowed(&name) {
                continue;
            }
            self.entries += 1;
            if self.entries > 4096 {
                return Err(LARGE.into());
            }
            let node = dir.child(&name)?.ok_or(DENIED)?;
            let next = dest.join(&name);
            if node.directory {
                fs::create_dir(&next).map_err(|_| DENIED)?;
                self.copy(&node, &next, depth + 1)?;
            } else if source(&name) {
                let content = node.read()?;
                self.bytes += content.len();
                self.files += 1;
                if self.files > 2048 || self.bytes > 16 * 1024 * 1024 {
                    return Err(LARGE.into());
                }
                File::create_new(next)
                    .and_then(|mut f| f.write_all(content.as_bytes()))
                    .map_err(|_| DENIED)?;
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
mod os {
    use super::*;
    use std::{
        ffi::{CStr, CString},
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::MetadataExt,
        },
    };

    pub(super) fn project(path: &Path) -> Result<PathBuf> {
        if !path.is_absolute()
            || !path.to_str().is_some_and(printable)
            || [
                "/bin",
                "/sbin",
                "/boot",
                "/etc",
                "/usr",
                "/sys",
                "/dev",
                "/proc",
                "/private/etc",
                "/System",
                "/Library",
                "/Applications",
            ]
            .iter()
            .any(|p| path.starts_with(p))
            || path.canonicalize().map_err(|_| SCOPE)? != path
        {
            return Err(SCOPE.into());
        }
        let meta = path.symlink_metadata().map_err(|_| SCOPE)?;
        // SAFETY: geteuid has no arguments or caller obligations.
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o002 != 0 {
            return Err(SCOPE.into());
        }
        Ok(path.to_owned())
    }

    pub(super) fn open(
        parent: Option<&Node>,
        path: &Path,
        dir: bool,
        _locked: bool,
    ) -> io::Result<Node> {
        let file = if let Some(parent) = parent {
            let name = CString::new(
                path.file_name()
                    .ok_or(io::ErrorKind::InvalidInput)?
                    .as_encoded_bytes(),
            )?;
            // Never open FIFOs, sockets or devices as candidate source.
            // Still check the opened fd below in case this entry changes.
            if !dir {
                let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
                // SAFETY: one component, valid parent and output buffer;
                // successful fstatat initializes all fields read here.
                let kind = unsafe {
                    if libc::fstatat(
                        parent.file.as_raw_fd(),
                        name.as_ptr(),
                        stat.as_mut_ptr(),
                        libc::AT_SYMLINK_NOFOLLOW,
                    ) != 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    stat.assume_init().st_mode & libc::S_IFMT
                };
                if !matches!(kind, libc::S_IFREG | libc::S_IFDIR) {
                    return Err(io::ErrorKind::PermissionDenied.into());
                }
            }
            let flags = libc::O_RDONLY
                | libc::O_CLOEXEC
                | libc::O_NOFOLLOW
                | libc::O_NONBLOCK
                | libc::O_NOCTTY
                | if dir { libc::O_DIRECTORY } else { 0 };
            // SAFETY: a single NUL-terminated component relative to a live
            // directory handle. A non-negative fd is transferred to File once.
            unsafe {
                let fd = libc::openat(parent.file.as_raw_fd(), name.as_ptr(), flags);
                if fd < 0 {
                    return Err(io::Error::last_os_error());
                }
                File::from_raw_fd(fd)
            }
        } else {
            File::open("/")?
        };
        let meta = file.metadata()?;
        if !meta.is_dir() && (!meta.is_file() || meta.nlink() != 1) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Node {
            path: path.to_owned(),
            file,
            id: (meta.dev(), meta.ino()),
            directory: meta.is_dir(),
        })
    }

    pub(super) fn names(dir: &Node) -> Result<Vec<String>> {
        struct Stream(*mut libc::DIR);
        impl Drop for Stream {
            fn drop(&mut self) {
                // SAFETY: sole owner of the directory stream and its fd.
                unsafe {
                    libc::closedir(self.0);
                }
            }
        }
        let mut names = vec![];
        // SAFETY: open a new description, so repeated listings do not share
        // the pinned handle's seek offset. The stream remains local and each
        // returned name is copied before the next readdir.
        unsafe {
            let fd = libc::openat(
                dir.file.as_raw_fd(),
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC | libc::O_DIRECTORY,
            );
            if fd < 0 {
                return Err(DENIED.into());
            }
            let stream = libc::fdopendir(fd);
            if stream.is_null() {
                libc::close(fd);
                return Err(DENIED.into());
            }
            let stream = Stream(stream);
            loop {
                #[cfg(target_os = "linux")]
                let errno = libc::__errno_location();
                #[cfg(target_os = "macos")]
                let errno = libc::__error();
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                {
                    *errno = 0;
                }
                let entry = libc::readdir(stream.0);
                if entry.is_null() {
                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                    if *errno != 0 {
                        return Err(DENIED.into());
                    }
                    break;
                }
                if names.len() >= 4096 {
                    return Err(LARGE.into());
                }
                names.push(
                    CStr::from_ptr((*entry).d_name.as_ptr())
                        .to_str()
                        .map_err(|_| DENIED)?
                        .to_owned(),
                );
            }
        }
        Ok(names)
    }

    pub(super) fn replace(dir: &Node, name: &str, content: &str, existing: bool) -> io::Result<()> {
        let parent = dir.file.as_raw_fd();
        let temp = CString::new(format!(".ponds-{}", uuid::Uuid::new_v4()))?;
        let target = CString::new(name)?;
        // SAFETY: both arguments are single components, the open directory
        // lives for this operation, and creation never follows a link.
        let fd = unsafe {
            libc::openat(
                parent,
                temp.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fd is newly opened and owned by this File.
        let mut staged = unsafe { File::from_raw_fd(fd) };
        let result = staged.write_all(content.as_bytes()).and_then(|()| {
            if existing {
                use std::os::unix::fs::PermissionsExt;
                let previous = open(Some(dir), &dir.path.join(name), false, true)?;
                let mode = previous.file.metadata()?.mode() & 0o777;
                staged.set_permissions(fs::Permissions::from_mode(mode))?;
            }
            // SAFETY: paths and parent live throughout. linkat is an atomic
            // create-only publication, renameat replaces the directory entry.
            let status = unsafe {
                if existing {
                    libc::renameat(parent, temp.as_ptr(), parent, target.as_ptr())
                } else {
                    libc::linkat(parent, temp.as_ptr(), parent, target.as_ptr(), 0)
                }
            };
            if status == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        });
        if !existing || result.is_err() {
            // SAFETY: clean up only the generated temporary entry.
            unsafe {
                libc::unlinkat(parent, temp.as_ptr(), 0);
            }
        }
        result
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::*;

    pub(super) fn project(path: &Path) -> Result<PathBuf> {
        let (path, id) = crate::windows_storage::directory(path)?;
        crate::windows_storage::check_project_scope(&path, id)?;
        let canonical = path.canonicalize().map_err(|_| SCOPE)?;
        let (path, canonical_id) = crate::windows_storage::directory(&canonical)?;
        if id != canonical_id
            || path.iter().nth(2).is_some_and(|part| {
                [
                    "Windows",
                    "Program Files",
                    "Program Files (x86)",
                    "ProgramData",
                ]
                .iter()
                .any(|p| part.eq_ignore_ascii_case(p))
            })
        {
            return Err(SCOPE.into());
        }
        Ok(path)
    }

    pub(super) fn open(_: Option<&Node>, path: &Path, dir: bool, locked: bool) -> io::Result<Node> {
        let mut options = File::options();
        if dir {
            options.access_mode(FILE_READ_ATTRIBUTES);
        } else {
            options.read(true);
        }
        // Retain every parent handle without FILE_SHARE_DELETE during the
        // walk. Each new component is inspected before any child is opened.
        let share = if locked {
            FILE_SHARE_READ
        } else {
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        };
        let file = options
            .share_mode(share)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: valid borrowed handle and a live, writable output buffer.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let directory = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        let index = u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow);
        if index == 0
            || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || !dir && info.dwFileAttributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
            || !directory && info.nNumberOfLinks != 1
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Node {
            file,
            path: path.to_owned(),
            id: (u64::from(info.dwVolumeSerialNumber), index),
            directory,
        })
    }

    pub(super) fn names(dir: &Node) -> Result<Vec<String>> {
        let mut names = vec![];
        for entry in fs::read_dir(&dir.path).map_err(|_| DENIED)? {
            if names.len() >= 4096 {
                return Err(LARGE.into());
            }
            names.push(
                entry
                    .map_err(|_| DENIED)?
                    .file_name()
                    .into_string()
                    .map_err(|_| DENIED)?,
            );
        }
        Ok(names)
    }

    pub(super) fn replace(dir: &Node, name: &str, content: &str, existing: bool) -> io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(&dir.path)?;
        temp.write_all(content.as_bytes())?;
        if existing {
            temp.persist(dir.path.join(name))?;
        } else {
            temp.persist_noclobber(dir.path.join(name))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, PathBuf, Root) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("例子 #1");
        #[cfg(windows)]
        crate::windows_storage::ensure_private(&path).unwrap();
        fs::create_dir_all(path.join(".git")).unwrap();
        fs::create_dir(path.join("src")).unwrap();
        fs::write(path.join("src/main.js"), "const answer = 41;").unwrap();
        let root = Root::open(&path).unwrap();
        (temp, path, root)
    }

    #[test]
    fn create_and_replace_only_the_approved_version() {
        let (_temp, path, root) = project();
        let file = "src/main.js";
        let old = root.read(file).unwrap();
        assert_eq!(root.list(".").unwrap(), "src/");
        assert_eq!(root.list(".").unwrap(), "src/");
        assert_eq!(root.list("src").unwrap(), "main.js");
        assert!(root.write(file, "oops", None).is_err());
        fs::write(path.join(file), "owner edit").unwrap();
        assert!(root.write(file, "oops", Some(&old)).is_err());
        assert_eq!(root.read(file).unwrap(), "owner edit");
        root.write(file, "const answer = 42;", Some("owner edit"))
            .unwrap();
        assert_eq!(root.read(file).unwrap(), "const answer = 42;");
        root.write("test.js", "test()", None).unwrap();
        assert_eq!(root.read("test.js").unwrap(), "test()");
    }

    #[test]
    fn anchored_paths_only_and_no_secrets_or_aliases() {
        let (temp, path, root) = project();
        assert!(Root::open(temp.path()).is_err());
        for name in [
            "../outside.js",
            "/outside.js",
            "./main.js",
            "src/../main.js",
            "src//main.js",
            "src/./main.js",
            "src\\main.js",
            "C:outside.js",
            "src/main.js:stream.js",
            "NUL.js",
            "aux.js",
            "com¹.txt",
            "SECRET~1.JS",
            "main.\u{202e}js",
            "src/.env",
            ".git/config",
            ".codex/config.toml",
            "credentials.json",
            "id_rsa.txt",
            "service-account.json",
            "secrets.yml",
            "key.pem",
            "node_modules/pkg/index.js",
        ] {
            assert!(root.previous(name).is_err(), "{name}");
            assert!(root.write(name, "x", None).is_err(), "{name}");
        }
        let file = "src/main.js";
        for content in [
            "binary\0data",
            "-----BEGIN PRIVATE KEY-----",
            "api_key = 'value'",
            &"x".repeat(65537),
        ] {
            fs::write(path.join(file), content).unwrap();
            assert!(root.read(file).is_err());
        }
    }

    #[test]
    fn pin_both_project_and_git_marker_while_allowing_renames_between_calls() {
        let (temp, path, root) = project();
        fs::rename(path.join(".git"), path.join("old-git")).unwrap();
        fs::create_dir(path.join(".git")).unwrap();
        assert!(root.check().is_err());
        let root = Root::open(&path).unwrap();
        fs::rename(&path, temp.path().join("old")).unwrap();
        fs::create_dir_all(path.join(".git")).unwrap();
        assert!(root.check().is_err());
        assert!(root.write("new.js", "x", None).is_err());
        assert!(!path.join("new.js").exists());
    }

    #[test]
    fn snapshot_is_a_private_copy_and_hardlinks_stop_it() {
        let (temp, path, root) = project();
        fs::write(path.join(".env"), "private").unwrap();
        fs::write(path.join("package.json"), "{}").unwrap();
        fs::write(path.join("test.js"), "test()").unwrap();
        fs::create_dir(path.join("node_modules")).unwrap();
        let dest = tempfile::tempdir().unwrap();
        assert_eq!(root.snapshot(dest.path()).unwrap(), 3);
        for name in [".env", ".git", "node_modules"] {
            assert!(!dest.path().join(name).exists());
        }
        fs::write(dest.path().join("src/main.js"), "built").unwrap();
        assert_eq!(root.read("src/main.js").unwrap(), "const answer = 41;");
        let outside = temp.path().join("outside.js");
        fs::write(&outside, "private").unwrap();
        fs::hard_link(&outside, path.join("alias.js")).unwrap();
        assert!(root.read("alias.js").is_err());
        assert!(root.write("alias.js", "edit", Some("private")).is_err());
        assert!(root.snapshot(tempfile::tempdir().unwrap().path()).is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), "private");
    }

    #[cfg(windows)]
    #[test]
    fn reject_hidden_windows_entries() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
        let (_temp, path, root) = project();
        let name: Vec<_> = path
            .join("src/main.js")
            .as_os_str()
            .encode_wide()
            .chain([0])
            .collect();
        // SAFETY: a live, NUL-terminated path within this test fixture.
        assert_ne!(
            unsafe { SetFileAttributesW(name.as_ptr(), FILE_ATTRIBUTE_HIDDEN) },
            0
        );
        assert!(root.read("src/main.js").is_err());
        assert!(root.list("src").unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn reject_directory_and_leaf_symlinks_at_any_depth() {
        use std::os::unix::fs::symlink;
        let (temp, path, root) = project();
        let alias = temp.path().join("alias");
        symlink(&path, &alias).unwrap();
        assert!(Root::open(&alias).is_err());
        let outside = temp.path().join("outside.js");
        fs::write(&outside, "private").unwrap();
        symlink(&outside, path.join("src/link.js")).unwrap();
        symlink(temp.path(), path.join("redirect")).unwrap();
        for name in ["src/link.js", "redirect/outside.js"] {
            assert!(root.read(name).is_err());
            assert!(root.write(name, "edit", Some("private")).is_err());
        }
        assert!(root.list("redirect").is_err());
        assert!(root.snapshot(tempfile::tempdir().unwrap().path()).is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), "private");
    }
}
