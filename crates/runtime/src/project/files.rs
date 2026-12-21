//! The model supplies relative names, never a working directory. Reopen and
//! compare the complete directory chain on each use.
use aws_lc_rs::digest::{Context, SHA256};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

const SCOPE: &str = "项目目录已变更或无法访问，请重新选择。";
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
    // An owner can select a whole drive or home directory. Don't let
    // model-supplied relative names traverse the application's profile.
    if name == "com.water555.thousandponds" {
        return false;
    }
    #[cfg(unix)]
    if name.starts_with(crate::interactive::PROFILE_PREFIX) {
        return false;
    }
    let stem = name.split('.').next().unwrap().trim_end();
    ![
        "con",
        "prn",
        "aux",
        "nul",
        "conin$",
        "conout$",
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
        && !sensitive_component(&name)
}

fn sensitive_component(name: &str) -> bool {
    let name = name.trim_start_matches('.').to_ascii_lowercase();
    let stem = name.split('.').next().unwrap().trim_end();
    [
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
    ]
    .contains(&stem)
        || [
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

fn sensitive(key: &str) -> bool {
    let key = key
        .trim_matches(['"', '\'', '{', '['])
        .replace(['_', '-', '.'], "")
        .to_ascii_lowercase();
    [
        "password",
        "passwd",
        "secret",
        "token",
        "apikey",
        "accesskeyid",
        "privatekey",
        "secretkey",
        "authorization",
        "credential",
        "credentials",
    ]
    .iter()
    .any(|suffix| key.ends_with(suffix))
}

fn sensitive_json(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => {
            map.iter().any(|(k, v)| sensitive(k) || sensitive_json(v))
        }
        serde_json::Value::Array(values) => values.iter().any(sensitive_json),
        _ => false,
    }
}

// Defense in depth for common embedded tokens. Source names and content
// checks cannot establish that arbitrary user code contains no secrets.
pub(super) fn text_ok(text: &str) -> Result<()> {
    if text.len() as u64 > LIMIT || text.contains('\0') {
        return Err(TEXT.into());
    }
    let lower = text.to_ascii_lowercase();
    if [
        "private key-----",
        "authorization: bearer ",
        "github_pat_",
        "ghp_",
        "gho_",
        "ghs_",
        "sk-proj-",
        "sk-ant-",
        "sk_live_",
        "xoxb-",
        "aws_secret_access_key",
        "_authtoken=",
        "://oauth2:",
    ]
    .iter()
    .any(|s| lower.contains(s))
        || lower.split("://").skip(1).any(|url| {
            url.split(['/', '?', '#', ' ', '\n'])
                .next()
                .is_some_and(|h| h.contains('@') && h.contains(':'))
        })
        || lower.split([',', ';', '\n', '{']).any(|field| {
            let Some((key, value)) = field.split_once(['=', ':']) else {
                return false;
            };
            key.split_ascii_whitespace()
                .next_back()
                .is_some_and(sensitive)
                && !value.trim().is_empty()
        })
        || (lower.trim_start().starts_with(['[', '{'])
            && serde_json::from_str(&lower).is_ok_and(|value| sensitive_json(&value)))
    {
        return Err(TEXT.into());
    }
    Ok(())
}

// Device or volume, file number, and creation time where available.
// Unlike modification time, creation time survives changes to directory contents.
pub(super) type Identity = (u64, u64, u64);

/// Selection checks only the resolved directory. Pinning the execution
/// handles and checking access to individual files happen separately.
pub(super) fn directory_identity(path: &Path) -> Result<Identity> {
    os::directory_identity(path).map_err(|e| format!("无法访问项目目录：{e}"))
}

struct Node {
    file: File,
    path: PathBuf,
    id: Identity,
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

    // Unix keeps a descriptor to prevent inode reuse. Windows refuses
    // ancestor renames while *any* child is open, even with delete sharing.
    // Bind the volume, file index and creation time across approvals instead.
    fn hold(&self) -> Result<Held> {
        Ok(Held {
            id: self.id,
            #[cfg(unix)]
            _handle: self.file.try_clone().map_err(|_| DENIED)?,
        })
    }
}

struct Held {
    id: Identity,
    #[cfg(unix)]
    _handle: File,
}

// These values stay in memory. A temporary file may inherit a different
// group or access list even if it lives alongside the original.
#[derive(PartialEq)]
struct WriteAccess {
    permissions: fs::Permissions,
    security: os::Security,
}

impl WriteAccess {
    fn check_stage(&self, staged: &File) -> io::Result<()> {
        if os::security(staged)? != self.security {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

pub(super) struct Before {
    path: PathBuf,
    chain: Vec<Held>,
    permissions: Option<WriteAccess>,
    text: Option<String>,
}

impl Before {
    pub(super) fn text(&self) -> Option<&str> {
        self.text.as_deref()
    }

    fn capture(parents: &[Node], name: &str) -> Result<Self> {
        if !source(name) {
            return Err(DENIED.into());
        }
        let dir = parents.last().ok_or(DENIED)?;
        let file = dir.child(name)?;
        // Atomic rename can otherwise replace a read-only file using only
        // permission to write its directory. Recheck on every capture.
        let permissions = if let Some(target) = &file {
            let metadata = target.file.metadata().map_err(|_| DENIED)?;
            if metadata.permissions().readonly() {
                return Err(DENIED.into());
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                // SAFETY: geteuid takes no arguments and has no preconditions.
                if metadata.uid() != unsafe { libc::geteuid() }
                    || metadata.mode() & 0o200 == 0
                    || metadata.mode() & 0o7000 != 0
                {
                    return Err(DENIED.into());
                }
            }
            #[cfg(windows)]
            os::check_write_access(target).map_err(|_| DENIED)?;
            Some(WriteAccess {
                permissions: metadata.permissions(),
                security: os::security(&target.file).map_err(|_| DENIED)?,
            })
        } else {
            None
        };
        let chain = parents
            .iter()
            .chain(file.iter())
            .map(Node::hold)
            .collect::<Result<_>>()?;
        let text = file.map(Node::read).transpose()?;
        Ok(Self {
            path: dir.path.join(name),
            chain,
            permissions,
            text,
        })
    }

    fn same(&self, other: &Self) -> bool {
        self.path == other.path
            && self.permissions == other.permissions
            && self.text == other.text
            && self
                .chain
                .iter()
                .map(|n| n.id)
                .eq(other.chain.iter().map(|n| n.id))
    }
}

pub(super) struct Root {
    // Keeping the handles alive also prevents file-id reuse after removal.
    ancestors: Vec<Node>,
}

impl Root {
    pub(super) fn open(path: &Path) -> Result<Self> {
        Self::acquire(path, false)
    }

    fn acquire(path: &Path, locked: bool) -> Result<Self> {
        // The picker resolves links before confirmation. Never follow a new
        // link in that resolved path when reopening the grant.
        if !path.is_absolute() {
            return Err(SCOPE.into());
        }
        let mut ancestors = Vec::new();
        for parent in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let node = os::open(ancestors.last(), parent, true, locked)
                .map_err(|e| format!("无法为任务打开项目目录：{e}"))?;
            if !node.directory {
                return Err(SCOPE.into());
            }
            ancestors.push(node);
        }
        Ok(Self { ancestors })
    }

    pub(super) fn identity(&self) -> Identity {
        self.ancestors.last().unwrap().id
    }

    pub(super) fn path(&self) -> &Path {
        &self.ancestors.last().unwrap().path
    }

    // Compare directory identities, including the leaf, so aliases and
    // case-insensitive spellings cannot defeat duplicate/ancestor checks.
    pub(super) fn overlaps(&self, other: &Self) -> bool {
        let contains = |a: &Self, b: &Self| {
            let id = a.identity();
            b.ancestors.iter().any(|node| node.id == id)
        };
        contains(self, other) || contains(other, self)
    }

    pub(super) fn label(&self) -> Option<&str> {
        self.path()
            .file_name()?
            .to_str()
            .filter(|name| allowed(name))
    }

    pub(super) fn check(&self) -> Result<()> {
        self.pin().map(drop)
    }

    fn pin(&self) -> Result<Self> {
        let fresh = Self::acquire(self.path(), true)?;
        if !self
            .ancestors
            .iter()
            .map(|n| n.id)
            .eq(fresh.ancestors.iter().map(|n| n.id))
        {
            return Err(SCOPE.into());
        }
        Ok(fresh)
    }

    fn directory<T>(&self, path: &str, operation: impl FnOnce(&[Node]) -> Result<T>) -> Result<T> {
        let mut pinned = self.pin()?;
        let parents = &mut pinned.ancestors;
        if path != "." {
            if path.len() > 1024 || path.split('/').count() > 32 {
                return Err(DENIED.into());
            }
            for name in path.split('/') {
                let dir = parents.last().ok_or(DENIED)?;
                parents.push(dir.child(name)?.filter(|n| n.directory).ok_or(DENIED)?);
            }
        }
        operation(parents)
    }

    pub(super) fn list(&self, path: &str) -> Result<String> {
        self.directory(path, |parents| {
            let dir = parents.last().ok_or(DENIED)?;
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

    // Freeze the kind of each owner-selected path. A new file name never
    // becomes authorization for a directory with the same name.
    pub(super) fn directory_scope(&self, path: &str) -> Result<bool> {
        if self.directory(path, |_| Ok(())).is_ok() {
            return Ok(true);
        }
        self.previous(path).map(|_| false)
    }

    pub(super) fn previous(&self, path: &str) -> Result<Before> {
        let (parent, name) = split(path)?;
        self.directory(parent, |parents| Before::capture(parents, name))
    }

    pub(super) fn read(&self, path: &str) -> Result<String> {
        let (parent, name) = split(path)?;
        if !source(name) {
            return Err(DENIED.into());
        }
        self.directory(parent, |parents| {
            parents
                .last()
                .ok_or(DENIED)?
                .child(name)?
                .ok_or(DENIED)?
                .read()
        })
    }

    #[cfg(test)]
    fn write(&self, path: &str, content: &str, expected: &Before) -> Result<()> {
        self.write_checked(path, content, expected, || true, || true)
    }

    pub(super) fn write_checked(
        &self,
        path: &str,
        content: &str,
        expected: &Before,
        revalidate: impl FnOnce() -> bool,
        permitted: impl FnOnce() -> bool,
    ) -> Result<()> {
        let (parent, name) = split(path)?;
        text_ok(content)?;
        self.directory(parent, |parents| {
            if !expected.same(&Before::capture(parents, name)?) {
                return Err(CHANGED.into());
            }
            let dir = parents.last().ok_or(DENIED)?;
            // Rewalk from the root after staging, immediately before publishing.
            // This also covers replacement of a parent of a proposed new file.
            os::replace(dir, name, content, expected.permissions.as_ref(), || {
                // Do the expensive lease and all-root checks first. An editor
                // may change the target during this walk. Only the final
                // liveness / expiry check belongs after our last comparison.
                if !revalidate() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                if !self.previous(path).is_ok_and(|now| expected.same(&now)) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                if !permitted() {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                Ok(())
            })
            .map_err(|e| {
                match e.kind() {
                    io::ErrorKind::InvalidData => CHANGED,
                    io::ErrorKind::TimedOut => super::policy::REVOKED,
                    _ => DENIED,
                }
                .to_owned()
            })
        })
    }

    /// Destination is a new, private, empty directory owned by the runner.
    pub(super) fn snapshot(&self, dest: &Path) -> Result<(usize, [u8; 32])> {
        if !dest.symlink_metadata().is_ok_and(|m| m.is_dir())
            || dest.read_dir().map_err(|_| DENIED)?.next().is_some()
        {
            return Err(DENIED.into());
        }
        self.scan(Some(dest))
    }

    pub(super) fn fingerprint(&self) -> Result<[u8; 32]> {
        self.scan(None).map(|(_, fingerprint)| fingerprint)
    }

    fn scan(&self, dest: Option<&Path>) -> Result<(usize, [u8; 32])> {
        let pinned = self.pin()?;
        let mut budget = Budget {
            files: 0,
            entries: 0,
            bytes: 0,
            hash: Context::new(&SHA256),
        };
        budget.copy(pinned.ancestors.last().unwrap(), dest, "", 0)?;
        self.check()?;
        let fingerprint = budget
            .hash
            .finish()
            .as_ref()
            .try_into()
            .map_err(|_| DENIED)?;
        Ok((budget.files, fingerprint))
    }
}

// Even a whole-project preapproval is limited to well-formed source names.
// Filesystem checks still run before review and at the actual commit.
pub(super) fn supported_write_path(path: &str) -> bool {
    path.len() <= 512
        && path.split('/').count() <= 33
        && path.split('/').all(allowed)
        && path.rsplit('/').next().is_some_and(source)
}

fn split(path: &str) -> Result<(&str, &str)> {
    let pair = path.rsplit_once('/').unwrap_or((".", path));
    if path.len() > 1024 || path.starts_with("./") || !allowed(pair.1) {
        return Err(DENIED.into());
    }
    Ok(pair)
}

struct Budget {
    files: usize,
    entries: usize,
    bytes: usize,
    hash: Context,
}

impl Budget {
    fn feed(&mut self, bytes: &[u8]) {
        self.hash.update(&(bytes.len() as u64).to_be_bytes());
        self.hash.update(bytes);
    }

    // Copy and verification share the same sorted, length-framed tree walk.
    // Hash only the exact files and directories visible to the sandbox.
    fn copy(&mut self, dir: &Node, dest: Option<&Path>, prefix: &str, depth: usize) -> Result<()> {
        if depth > 32 {
            return Err(LARGE.into());
        }
        let mut names = os::names(dir)?;
        names.sort_unstable();
        for name in names {
            if !allowed(&name) {
                continue;
            }
            self.entries += 1;
            if self.entries > 4096 {
                return Err(LARGE.into());
            }
            let node = dir.child(&name)?.ok_or(DENIED)?;
            if !node.directory && !source(&name) {
                continue;
            }
            let next = dest.map(|d| d.join(&name));
            let path = format!("{prefix}{name}");
            self.feed(path.as_bytes());
            self.feed(if node.directory { b"dir" } else { b"file" });
            if node.directory {
                if let Some(next) = &next {
                    fs::create_dir(next).map_err(|_| DENIED)?;
                }
                self.copy(&node, next.as_deref(), &format!("{path}/"), depth + 1)?;
            } else {
                let content = node.read()?;
                self.bytes += content.len();
                self.files += 1;
                if self.files > 2048 || self.bytes > 16 * 1024 * 1024 {
                    return Err(LARGE.into());
                }
                self.feed(content.as_bytes());
                if let Some(next) = next {
                    File::create_new(next)
                        .and_then(|mut f| f.write_all(content.as_bytes()))
                        .map_err(|_| DENIED)?;
                }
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

    fn identity(metadata: &fs::Metadata) -> Identity {
        let birth = metadata
            .created()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|time| u64::try_from(time.as_nanos()).ok())
            .unwrap_or(0);
        (metadata.dev(), metadata.ino(), birth)
    }

    pub(super) fn directory_identity(path: &Path) -> io::Result<Identity> {
        let meta = fs::metadata(path)?;
        if !meta.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(identity(&meta))
    }

    // Traversing an ancestor need not grant permission to list its contents.
    // names() separately requests read access when a listing is needed.
    #[cfg(target_os = "linux")]
    const DIRECTORY: libc::c_int = libc::O_DIRECTORY | libc::O_PATH;
    #[cfg(target_os = "macos")]
    const DIRECTORY: libc::c_int = libc::O_SEARCH;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const DIRECTORY: libc::c_int = libc::O_DIRECTORY | libc::O_RDONLY;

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
            let access = if dir {
                DIRECTORY
            } else {
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY
            };
            let flags = access | libc::O_CLOEXEC | libc::O_NOFOLLOW;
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
            use std::os::unix::fs::OpenOptionsExt;
            File::options()
                .read(true)
                .custom_flags(DIRECTORY)
                .open("/")?
        };
        let meta = file.metadata()?;
        if !meta.is_dir() && (!meta.is_file() || meta.nlink() != 1) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Node {
            path: path.to_owned(),
            file,
            id: identity(&meta),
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

    pub(super) type Security = (u32, u32);

    // An atomic replacement cannot preserve an extended ACL by copying
    // the ordinary permission bits. Refuse both a protected target and an
    // incompatible inherited ACL on the still-empty staging file.
    pub(super) fn security(file: &File) -> io::Result<Security> {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: the file descriptor is borrowed, and zero size asks
            // only for the attribute length. No data is copied.
            let length = unsafe {
                libc::fgetxattr(
                    file.as_raw_fd(),
                    c"system.posix_acl_access".as_ptr(),
                    std::ptr::null_mut(),
                    0,
                )
            };
            if length >= 0
                || !matches!(
                    io::Error::last_os_error().raw_os_error(),
                    Some(libc::ENODATA | libc::ENOTSUP)
                )
            {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        #[cfg(target_os = "macos")]
        {
            unsafe extern "C" {
                fn acl_get_fd(fd: libc::c_int) -> *mut libc::c_void;
                fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
            }
            // SAFETY: a successful call allocates one ACL, released exactly
            // once here. Darwin reports ENOENT for a file without an ACL.
            let acl = unsafe { acl_get_fd(file.as_raw_fd()) };
            if !acl.is_null() {
                // SAFETY: this is the ACL just returned by acl_get_fd.
                unsafe { acl_free(acl) };
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            if io::Error::last_os_error().raw_os_error() != Some(libc::ENOENT) {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        let metadata = file.metadata()?;
        Ok((metadata.uid(), metadata.gid()))
    }

    pub(super) fn replace(
        dir: &Node,
        name: &str,
        content: &str,
        existing: Option<&WriteAccess>,
        verify: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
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
        let result = (|| -> io::Result<()> {
            if let Some(previous) = existing {
                previous.check_stage(&staged)?;
            }
            staged.write_all(content.as_bytes())?;
            if let Some(previous) = existing {
                use std::os::unix::fs::PermissionsExt;
                // Never take staged permissions from an unverified replacement.
                staged.set_permissions(fs::Permissions::from_mode(
                    previous.permissions.mode() & 0o777,
                ))?;
            }
            verify()?;
            // SAFETY: paths and parent live throughout. linkat is an atomic
            // create-only publication, renameat replaces the directory entry.
            let status = unsafe {
                if existing.is_some() {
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
        })();
        if existing.is_none() || result.is_err() {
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

    fn information(file: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: valid borrowed handle and a live, writable output buffer.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    fn identity(info: &BY_HANDLE_FILE_INFORMATION) -> Identity {
        (
            u64::from(info.dwVolumeSerialNumber),
            u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
            u64::from(info.ftCreationTime.dwHighDateTime) << 32
                | u64::from(info.ftCreationTime.dwLowDateTime),
        )
    }

    pub(super) fn directory_identity(path: &Path) -> io::Result<Identity> {
        // Follow the selected link or junction without requesting READ_CONTROL.
        let file = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let info = information(&file)?;
        if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        Ok(identity(&info))
    }

    pub(super) type Security = String;

    pub(super) fn security(file: &File) -> io::Result<Security> {
        crate::windows_storage::file_security(file)
            .map_err(|_| io::ErrorKind::PermissionDenied.into())
    }

    // The held handle denies deletion, so this probes the same file. Request
    // data-write access without creating, truncating or following a link.
    // Having permission to rename in a parent isn't file write permission.
    pub(super) fn check_write_access(target: &Node) -> io::Result<()> {
        File::options()
            .access_mode(FILE_WRITE_DATA)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&target.path)
            .map(drop)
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
        // MoveFileEx needs write sharing on the destination directory.
        // No operation allows deleting or renaming a pinned ancestor.
        let share = if locked {
            FILE_SHARE_READ | FILE_SHARE_WRITE
        } else {
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        };
        let file = options
            .share_mode(share)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let info = information(&file)?;
        let directory = info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0;
        let id = identity(&info);
        if id.1 == 0
            || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || !dir && info.dwFileAttributes & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
            || !directory && info.nNumberOfLinks != 1
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Node {
            file,
            path: path.to_owned(),
            id,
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

    pub(super) fn replace(
        dir: &Node,
        name: &str,
        content: &str,
        existing: Option<&WriteAccess>,
        verify: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<()> {
        let report = |_stage: &str, _error: &io::Error| {
            #[cfg(test)]
            eprintln!(
                "Windows project write {}: {:?} {:?}",
                _stage,
                _error.kind(),
                _error.raw_os_error()
            );
        };
        let mut temp =
            tempfile::NamedTempFile::new_in(&dir.path).inspect_err(|e| report("create", e))?;
        if let Some(previous) = existing {
            previous.check_stage(temp.as_file())?;
        }
        temp.write_all(content.as_bytes())
            .inspect_err(|e| report("stage", e))?;
        verify().inspect_err(|e| report("recheck", e))?;
        let temp = temp.into_temp_path();
        if existing.is_some() {
            temp.persist(dir.path.join(name))
                .inspect_err(|e| report("replace", &e.error))?;
        } else {
            temp.persist_noclobber(dir.path.join(name))
                .inspect_err(|e| report("publish", &e.error))?;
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
    fn selection_and_grant_identify_the_same_directory() {
        let (_temp, path, root) = project();
        let identity = directory_identity(&path).unwrap();
        assert_eq!(identity, root.identity());
        assert!(directory_identity(&path.join("missing")).is_err());
        assert!(directory_identity(&path.join("src/main.js")).is_err());
        fs::write(path.join("new.js"), "hello").unwrap();
        assert_eq!(identity, directory_identity(&path).unwrap());
        root.check().unwrap();
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn shared_project_below_search_only_parent() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().canonicalize().unwrap().join("ancestor");
        let path = parent.join("public");
        fs::create_dir_all(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o100)).unwrap();
        let root = Root::open(&path).unwrap();
        assert_eq!(directory_identity(&path).unwrap(), root.identity());
        root.write("test.js", "test()", &root.previous("test.js").unwrap())
            .unwrap();
        assert_eq!(root.read("test.js").unwrap(), "test()");
        assert_eq!(root.list(".").unwrap(), "test.js");
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn create_and_replace_only_the_approved_version() {
        let (_temp, path, root) = project();
        let file = "src/main.js";
        let old = root.previous(file).unwrap();
        let new = root.previous("test.js").unwrap();
        assert_eq!(root.list(".").unwrap(), "src/");
        assert_eq!(root.list(".").unwrap(), "src/");
        assert_eq!(root.list("src").unwrap(), "main.js");
        assert!(root.write(file, "oops", &new).is_err());
        fs::write(path.join(file), "owner edit").unwrap();
        assert!(root.write(file, "oops", &old).is_err());
        assert_eq!(root.read(file).unwrap(), "owner edit");
        root.write(file, "const answer = 42;", &root.previous(file).unwrap())
            .unwrap();
        assert_eq!(root.read(file).unwrap(), "const answer = 42;");
        root.write("test.js", "test()", &new).unwrap();
        assert_eq!(root.read("test.js").unwrap(), "test()");
    }

    #[test]
    fn a_read_only_file_cannot_be_replaced_using_directory_permissions() {
        let (_temp, path, root) = project();
        let file = "src/main.js";
        let before = root.previous(file).unwrap();
        let original = fs::metadata(path.join(file)).unwrap().permissions();
        let mut protected = original.clone();
        protected.set_readonly(true);
        fs::set_permissions(path.join(file), protected).unwrap();
        assert!(root.previous(file).is_err());
        assert!(root.write(file, "unapproved", &before).is_err());
        assert_eq!(root.read(file).unwrap(), before.text().unwrap());
        fs::set_permissions(path.join(file), original).unwrap();
    }

    #[test]
    fn concurrent_edits_during_grant_revalidation_are_preserved() {
        let (_temp, path, root) = project();
        let file = "src/main.js";
        let before = root.previous(file).unwrap();
        let result = root.write_checked(
            file,
            "stale",
            &before,
            || {
                fs::write(path.join(file), "editor").unwrap();
                true
            },
            || true,
        );
        assert_eq!(result.unwrap_err(), CHANGED);
        assert_eq!(root.read(file).unwrap(), "editor");
    }

    #[cfg(unix)]
    #[test]
    fn a_staged_file_cannot_redirect_group_permissions() {
        let (_temp, path, root) = project();
        let mut before = root.previous("src/main.js").unwrap();
        let access = before.permissions.as_mut().unwrap();
        let staged = File::create_new(path.join("staged")).unwrap();
        access.check_stage(&staged).unwrap();
        access.security.1 ^= 1;
        assert!(access.check_stage(&staged).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_extended_acl_cannot_be_dropped_by_an_automatic_write() {
        let (_temp, path, root) = project();
        let name = "src/main.js";
        let approved = root.previous(name).unwrap();
        // The ACL mask creates a real extended ACL without another user ID
        // (which may not exist inside a test runner's user namespace).
        if !Path::new("/usr/bin/setfacl").is_file() {
            eprintln!("setfacl unavailable, skipping the Linux ACL fixture");
            return;
        }
        assert!(
            std::process::Command::new("/usr/bin/setfacl")
                .args(["-m", "m::---"])
                .arg(path.join(name))
                .status()
                .unwrap()
                .success()
        );
        assert!(root.previous(name).is_err());
        assert!(root.write(name, "unapproved", &approved).is_err());
        assert_eq!(root.read(name).unwrap(), approved.text().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_permissions_only_change_invalidates_an_existing_write() {
        use std::os::unix::fs::PermissionsExt;
        let (_temp, path, root) = project();
        let file = "src/main.js";
        fs::set_permissions(path.join(file), fs::Permissions::from_mode(0o700)).unwrap();
        let before = root.previous(file).unwrap();
        fs::set_permissions(path.join(file), fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(root.write(file, "stale", &before).unwrap_err(), CHANGED);
        assert_eq!(root.read(file).unwrap(), before.text().unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn hidden_or_system_attributes_do_not_change_the_project_identity() {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_SYSTEM, SetFileAttributesW,
        };
        let (_temp, path, root) = project();
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let set = |attributes| {
            // SAFETY: name is NUL-terminated and belongs to the test fixture.
            assert_ne!(unsafe { SetFileAttributesW(name.as_ptr(), attributes) }, 0);
        };
        let file = "src/main.js";
        let before = root.previous(file).unwrap();
        for attribute in [FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM] {
            set(attribute);
            assert_eq!(Root::open(&path).unwrap().identity(), root.identity());
            assert_eq!(directory_identity(&path).unwrap(), root.identity());
            root.check().unwrap();
        }
        set(FILE_ATTRIBUTE_NORMAL);
        assert_eq!(root.read(file).unwrap(), before.text().unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn rename_rights_alone_do_not_authorize_writes() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_DELETE, FILE_SHARE_READ};
        let (_temp, path, root) = project();
        let file = "src/main.js";
        let before = root.previous(file).unwrap();
        let _reader = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .open(path.join(file))
            .unwrap();
        assert!(root.previous(file).is_err());
        assert!(root.write(file, "stale", &before).is_err());
        assert_eq!(root.read(file).unwrap(), before.text().unwrap());
    }

    #[test]
    fn approval_does_not_follow_replaced_files_or_parents() {
        let (_temp, path, root) = project();
        let file = "src/main.js";
        let old = root.previous(file).unwrap();
        fs::rename(path.join(file), path.join("moved.js")).unwrap();
        fs::write(path.join(file), old.text().unwrap()).unwrap();
        assert!(root.write(file, "unapproved", &old).is_err());

        // Put exactly the same file back inside a different directory.
        let old = root.previous(file).unwrap();
        let new = root.previous("src/new.js").unwrap();
        fs::rename(path.join("src"), path.join("moved")).unwrap();
        fs::create_dir(path.join("src")).unwrap();
        fs::rename(path.join("moved/main.js"), path.join(file)).unwrap();
        assert!(root.write(file, "unapproved", &old).is_err());
        assert!(root.write("src/new.js", "unapproved", &new).is_err());
        assert_eq!(root.read(file).unwrap(), old.text().unwrap());
        assert!(!path.join("src/new.js").exists());

        let new = root.previous("src/new.js").unwrap();
        fs::write(path.join("src/new.js"), "created by owner").unwrap();
        assert!(root.write("src/new.js", "unapproved", &new).is_err());
        assert_eq!(root.read("src/new.js").unwrap(), "created by owner");
    }

    #[test]
    fn source_fingerprint_covers_names_bytes_and_empty_directories() {
        let (_temp, path, root) = project();
        let dest = tempfile::tempdir().unwrap();
        let (_, hash) = root.snapshot(dest.path()).unwrap();
        fs::write(path.join(".env"), "ignored").unwrap();
        assert_eq!(root.fingerprint().unwrap(), hash);
        fs::create_dir(path.join("empty")).unwrap();
        let with_empty = root.fingerprint().unwrap();
        assert_ne!(with_empty, hash);
        fs::rename(path.join("src/main.js"), path.join("src/index.js")).unwrap();
        let renamed = root.fingerprint().unwrap();
        assert_ne!(renamed, with_empty);
        fs::write(path.join("src/index.js"), "const answer = 42;").unwrap();
        assert_ne!(root.fingerprint().unwrap(), renamed);
    }

    #[test]
    fn anchored_paths_only_and_no_secrets_or_aliases() {
        let (temp, path, root) = project();
        assert!(Root::open(&temp.path().join("missing")).is_err());
        let new = root.previous("test.js").unwrap();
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
            assert!(root.write(name, "x", &new).is_err(), "{name}");
        }
        let file = "src/main.js";
        for content in [
            "binary\0data",
            "-----BEGIN PRIVATE KEY-----",
            "api_key = 'value'",
            "export OPENAI_API_KEY='example'",
            "x=1; SERVICE_BEARER_TOKEN=example",
            r#"{"name":"example","settings":{"apiKey":"value"}}"#,
            r#"{"name":"example","settings":{"pass\u0077ord":"value"}}"#,
            "url = 'https://name:example@example.invalid/'",
            &"x".repeat(65537),
        ] {
            fs::write(path.join(file), content).unwrap();
            assert!(root.read(file).is_err());
        }
    }

    #[test]
    fn pin_project_identity_independently_of_git_structure() {
        let (temp, path, root) = project();
        fs::rename(path.join(".git"), path.join("old-git")).unwrap();
        fs::write(path.join(".git"), "gitdir: ../worktree").unwrap();
        root.check().unwrap();
        assert!(root.read(".git").is_err());
        assert!(!root.list(".").unwrap().contains(".git"));
        let new = root.previous("new.js").unwrap();
        fs::rename(&path, temp.path().join("old")).unwrap();
        fs::create_dir_all(path.join(".git")).unwrap();
        assert!(root.check().is_err());
        assert!(root.write("new.js", "x", &new).is_err());
        assert!(!path.join("new.js").exists());
    }

    #[test]
    fn selecting_a_parent_does_not_expose_runtime_profiles_to_project_tools() {
        let (_temp, path, root) = project();
        for name in [
            "com.water555.thousandponds",
            #[cfg(unix)]
            "thousandponds-tui-example",
        ] {
            let profile = path.join(name);
            fs::create_dir(&profile).unwrap();
            let file = format!("{name}/config.json");
            fs::write(path.join(&file), "{}").unwrap();
            assert!(!root.list(".").unwrap().contains(name));
            assert!(root.previous(&file).is_err());
            assert!(root.read(&file).is_err());
            let dest = tempfile::tempdir().unwrap();
            root.snapshot(dest.path()).unwrap();
            assert!(!dest.path().join(name).exists());
        }
    }

    #[test]
    fn snapshot_is_a_private_copy_and_hardlinks_stop_it() {
        let (temp, path, root) = project();
        fs::write(path.join(".env"), "private").unwrap();
        fs::write(path.join("package.json"), "{}").unwrap();
        fs::write(path.join("test.js"), "test()").unwrap();
        fs::create_dir(path.join("node_modules")).unwrap();
        let dest = tempfile::tempdir().unwrap();
        let (count, hash) = root.snapshot(dest.path()).unwrap();
        assert_eq!(count, 3);
        assert_eq!(hash, root.fingerprint().unwrap());
        for name in [".env", ".git", "node_modules"] {
            assert!(!dest.path().join(name).exists());
        }
        fs::write(dest.path().join("src/main.js"), "built").unwrap();
        assert_eq!(root.read("src/main.js").unwrap(), "const answer = 41;");
        let outside = temp.path().join("outside.js");
        fs::write(&outside, "private").unwrap();
        let new = root.previous("alias.js").unwrap();
        fs::hard_link(&outside, path.join("alias.js")).unwrap();
        assert!(root.read("alias.js").is_err());
        assert!(root.write("alias.js", "edit", &new).is_err());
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
    fn selection_resolves_links_but_task_file_operations_never_follow_them() {
        use std::os::unix::fs::symlink;
        let (temp, path, root) = project();
        let alias = temp.path().join("alias");
        symlink(&path, &alias).unwrap();
        // Only the owner selection resolves links. An alias appearing at
        // the canonical path of a running task must never redirect it.
        assert_eq!(directory_identity(&alias).unwrap(), root.identity());
        let actual = Root::open(&alias.canonicalize().unwrap()).unwrap();
        assert_eq!(actual.identity(), root.identity());
        assert!(Root::open(&alias).is_err());
        let outside = temp.path().join("outside.js");
        fs::write(&outside, "private").unwrap();
        let new = root.previous("src/link.js").unwrap();
        symlink(&outside, path.join("src/link.js")).unwrap();
        symlink(temp.path(), path.join("redirect")).unwrap();
        for name in ["src/link.js", "redirect/outside.js"] {
            assert!(root.read(name).is_err());
            assert!(root.write(name, "edit", &new).is_err());
        }
        assert!(root.list("redirect").is_err());
        assert!(root.snapshot(tempfile::tempdir().unwrap().path()).is_err());
        assert_eq!(fs::read_to_string(outside).unwrap(), "private");
    }
}
