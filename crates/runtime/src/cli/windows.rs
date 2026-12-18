//! Pinned x64 distributions only. No PATH/PATHEXT, npm shims or shell lookup.
//! See docs/v1/Windows实机清单.md for locations and reproducible digest checks.
use super::{Backend, CliError, Path, PathBuf, Result, digest, fs};
use crate::windows_storage::{known_folder, local_app_data, local_path};
use std::{io::Read, os::windows::fs::OpenOptionsExt};
use windows_sys::Win32::{
    Storage::FileSystem::FILE_SHARE_READ,
    UI::Shell::{FOLDERID_Profile, FOLDERID_RoamingAppData},
};

const CODEX: &str = "6eec5fe53d543a96e588e4c21810824b31154770dea9dac1ad2c1d9c8a177c42";
const CLAUDE: &str = "75202132ee12f652d018d711092243bbfce75c36b450b3d705ade897f6196f5a";
const OPEN: &str = "721a50a74930e6a51b15b149e53d610bf3e6f85bad5f7db87ad357852f30a463";
const BASELINE: &str = "7226cc2a3b2cc156233fe49dec70692f53328efb5fff924839d338c701203a4d";

fn supports_avx2() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::is_x86_feature_detected!("avx2")
    }
    #[cfg(not(target_arch = "x86_64"))]
    false
}

// The postinstall copy and the portable release use the same file name for
// both builds. Check the actual digest against the CPU, regardless of path.
fn opencode_digests(avx2: bool) -> &'static [&'static str] {
    if avx2 { &[OPEN, BASELINE] } else { &[BASELINE] }
}

fn candidates(backend: Backend) -> Result<Vec<PathBuf>> {
    let home = known_folder(&FOLDERID_Profile).map_err(|_| CliError::Sandbox)?;
    let local = local_app_data().map_err(|_| CliError::Sandbox)?;
    let mut paths = Vec::new();
    let (launcher, package) = match backend {
        Backend::Codex => {
            // Resolve only the installer's active release, never an arbitrary
            // symlink destination or a previously installed, inactive build.
            let root = home.join(r".codex\packages\standalone");
            if local_path(&root)
                && let Ok(target) = fs::read_link(root.join("current"))
            {
                let release = root.join(r"releases\0.178.0-x86_64-pc-windows-msvc");
                if target == release || target == Path::new(&format!(r"\\?\{}", release.display()))
                {
                    paths.push(release.join(r"bin\codex.exe"));
                }
            }
            paths.push(local.join(r"Programs\OpenAI\Codex\bin\codex.exe"));
            (
                "@openai/codex",
                "@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe",
            )
        }
        Backend::Claude => {
            paths.push(home.join(r".local\bin\claude.exe"));
            (
                "@anthropic-ai/claude-code",
                "@anthropic-ai/claude-code-win32-x64/claude.exe",
            )
        }
        Backend::Opencode => {
            paths.push(local.join(r"Programs\OpenCode\opencode.exe"));
            paths.push(home.join(r".opencode\bin\opencode.exe"));
            (
                "@opencode/cli",
                "@opencode/cli-windows-x64/bin/opencode.exe",
            )
        }
        _ => return Err(CliError::Invalid),
    };
    if let Ok(roaming) = known_folder(&FOLDERID_RoamingAppData) {
        let modules = roaming.join(r"npm\node_modules");
        let wrapper = modules.join(launcher);
        // Claude and OpenCode replace their npm placeholders with a native
        // hardlink or copy. Codex's launcher is JavaScript and never eligible.
        match backend {
            Backend::Claude => paths.push(wrapper.join("bin/claude.exe")),
            Backend::Opencode => paths.push(wrapper.join("bin/opencode.exe")),
            _ => {}
        }
        let mut add_package = |name: &str| {
            paths.push(modules.join(name));
            paths.push(wrapper.join("node_modules").join(name));
        };
        if backend != Backend::Opencode || supports_avx2() {
            add_package(package);
        }
        if backend == Backend::Opencode {
            add_package("@opencode/cli-windows-x64-baseline/bin/opencode.exe");
        }
    }
    Ok(paths)
}

pub(crate) fn verified_native(backend: Backend) -> Result<PathBuf> {
    if !cfg!(target_arch = "x86_64") {
        return Err(CliError::Version);
    }
    let mut error = CliError::Missing;
    for path in candidates(backend)? {
        if !local_path(&path) || !path.is_file() {
            continue;
        }
        match verify_native(&path, backend) {
            Ok(_) => return Ok(path),
            Err(e) => error = e,
        }
    }
    Err(error)
}

// Retain read-only handles denying replacement and writes across CreateProcess.
fn pinned(path: &Path, size: u64, hashes: &[&str]) -> Result<fs::File> {
    if !local_path(path) {
        return Err(CliError::Sandbox);
    }
    let mut file = fs::File::options()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(path)
        .map_err(|_| CliError::Missing)?;
    let meta = file.metadata().map_err(|_| CliError::Version)?;
    if !meta.is_file() || meta.len() != size {
        return Err(CliError::Version);
    }
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buf = vec![0; 128 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|_| CliError::Version)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    let actual = hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    if !hashes.contains(&actual.as_str()) {
        return Err(CliError::Version);
    }
    Ok(file)
}

pub(crate) fn verify_agent(path: &Path) -> Result<fs::File> {
    if !cfg!(target_arch = "x86_64") {
        return Err(CliError::Version);
    }
    pinned(path, 400_628_016, &[CODEX])
}

pub(crate) fn verify_native(path: &Path, backend: Backend) -> Result<Vec<fs::File>> {
    if !cfg!(target_arch = "x86_64") || path.extension().is_none_or(|ext| ext != "exe") {
        return Err(CliError::Version);
    }
    let executable = match backend {
        Backend::Codex => pinned(path, 400_628_016, &[CODEX])?,
        Backend::Claude => pinned(path, 319_077_536, &[CLAUDE])?,
        Backend::Opencode => pinned(path, 271_539_592, opencode_digests(supports_avx2()))?,
        Backend::Responses => return Err(CliError::Invalid),
    };
    let mut files = vec![executable];
    if backend == Backend::Codex {
        let root = path
            .parent()
            .and_then(Path::parent)
            .ok_or(CliError::Version)?;
        let package = root.join("codex-package.json");
        let companion = |name: &str, size, hash| {
            pinned(&root.join(name), size, &[hash]).map_err(|_| CliError::Version)
        };
        // The npm and standalone bundles have different manifests. The
        // standalone build also ships the native execution server.
        if local_path(&package) && package.metadata().is_ok_and(|m| m.len() == 206) {
            files.push(companion(
                "codex-package.json",
                206,
                "a6d5afb9d0f918387b7d2a1e67c47ffed6485beb1956872e47236b37f3fe2513",
            )?);
        } else {
            files.push(companion(
                "codex-package.json",
                261,
                "b31bbf244ad02a9094f07544e56caface300927d8e6d484308353d5721923095",
            )?);
            files.push(companion(
                "bin/codex-exec-server.exe",
                86_947_120,
                "d36f20d52ebd6ae96e0debc071f78912e717b85085581ab9ce0306562c84ac01",
            )?);
        }
        for line in include_str!("codex-windows-x64.sha256").lines() {
            let mut parts = line.split_ascii_whitespace();
            let hash = parts.next().ok_or(CliError::Version)?;
            let size = parts
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or(CliError::Version)?;
            files.push(companion(
                parts.next().ok_or(CliError::Version)?,
                size,
                hash,
            )?);
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opencode_requires_baseline_without_avx2_even_for_the_postinstall_copy() {
        assert_eq!(opencode_digests(false), &[BASELINE]);
        assert_eq!(opencode_digests(true), &[OPEN, BASELINE]);
    }

    #[test]
    fn pinned_handle_blocks_replacement_and_fails_on_changed_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("原版 检查.exe");
        fs::write(&path, b"abc").unwrap();
        let hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let lock = pinned(&path, 3, &[hash]).unwrap();
        assert!(fs::write(&path, b"xyz").is_err());
        assert!(fs::rename(&path, temp.path().join("other")).is_err());
        drop(lock);
        fs::write(&path, b"xyz").unwrap();
        assert!(pinned(&path, 3, &[hash]).is_err());
        for tool in [Backend::Codex, Backend::Claude, Backend::Opencode] {
            assert!(
                candidates(tool)
                    .unwrap()
                    .iter()
                    .all(|p| p.is_absolute() && p.extension().unwrap() == "exe")
            );
            assert!(verify_native(&path.with_extension("cmd"), tool).is_err());
        }
    }
}
