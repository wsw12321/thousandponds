use super::{Backend, CliError::*, Grant, Path, Result, State, command, protocol, relay::Relay};
#[cfg(unix)]
use std::io;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
#[cfg(unix)]
use tokio::time::Instant;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    process::Child,
    time::{Duration, sleep, timeout},
};
use zeroize::Zeroizing;

async fn drain(mut reader: impl AsyncRead + Unpin, capture: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut chunk = [0; 8192];
    let (mut total, mut frame) = (0, 0);
    loop {
        let n = reader.read(&mut chunk).await.map_err(|_| Process)?;
        if n == 0 {
            return Ok(out);
        }
        total += n;
        if total > 1_048_576 {
            return Err(Limit);
        }
        if capture {
            for &byte in &chunk[..n] {
                frame = if byte == b'\n' { 0 } else { frame + 1 };
                if frame > 262144 {
                    return Err(Limit);
                }
            }
            out.extend_from_slice(&chunk[..n]);
        }
    }
}

// Only identify OpenCode's direct private service. Never signal a process by name.
pub(crate) struct Service {
    #[cfg(unix)]
    pid: i32,
    #[cfg(target_os = "linux")]
    fd: std::os::fd::OwnedFd,
}

#[cfg(target_os = "linux")]
pub(crate) fn private_service(parent: i32, executable: &Path) -> Option<Service> {
    use std::os::fd::{FromRawFd, OwnedFd};
    let query = || {
        std::process::Command::new("/usr/bin/ps")
            .env_clear()
            .args(["--ppid", &parent.to_string(), "-o", "pid="])
            .output()
            .ok()
            .and_then(|r| String::from_utf8(r.stdout).ok())
    };
    for pid in query()?
        .split_whitespace()
        .filter_map(|s| s.parse::<i32>().ok())
    {
        let dir = PathBuf::from(format!("/proc/{pid}"));
        // SAFETY: pidfd_open returns a new independent file descriptor on success.
        let raw = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0u32) } as i32;
        if raw < 0 {
            continue;
        }
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        if std::fs::read_link(dir.join("exe")).ok().as_deref() != Some(executable) {
            continue;
        }
        if let Ok(args) = std::fs::read(dir.join("cmdline"))
            && args.split(|&c| c == 0).skip(1).take(4).eq([
                b"serve".as_slice(),
                b"--stdio",
                b"--port",
                b"0",
            ])
            && query()?
                .split_whitespace()
                .any(|s| s.parse::<i32>() == Ok(pid))
        {
            return Some(Service { pid, fd });
        }
    }
    None
}

#[cfg(target_os = "macos")]
pub(crate) fn private_service(parent: i32, executable: &Path) -> Option<Service> {
    use std::os::unix::ffi::OsStrExt;
    let mut children = [0_i32; 64];
    // SAFETY: libproc is given the exact byte size of each output buffer.
    let count = unsafe {
        libc::proc_listchildpids(
            parent,
            children.as_mut_ptr().cast(),
            size_of_val(&children) as i32,
        )
    };
    if count < 1 {
        return None;
    }
    for pid in children.into_iter().filter(|p| *p > 0) {
        let mut path = [0u8; 4096];
        let n = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
        if n > 0 && path[..n as usize] == *executable.as_os_str().as_bytes() {
            return Some(Service { pid });
        }
    }
    None
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn private_service(_: i32, _: &Path) -> Option<Service> {
    None
}

#[cfg(unix)]
fn signal(pid: i32, sig: i32) -> bool {
    // SAFETY: pid is either a positive direct-child PID or our private negative process group.
    (unsafe { libc::kill(pid, sig) == 0 })
        || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(unix)]
pub(crate) async fn clean(child: &mut Child, group: i32, service: Option<Service>) -> Result<()> {
    if child.try_wait().map_err(|_| Cleanup)?.is_none() {
        signal(-group, libc::SIGTERM);
        if timeout(Duration::from_secs(2), child.wait()).await.is_err() {
            signal(-group, libc::SIGKILL);
            timeout(Duration::from_secs(2), child.wait())
                .await
                .map_err(|_| Cleanup)?
                .map_err(|_| Cleanup)?;
        }
    }
    // OpenCode watches the parent pipe even when it has its own process group.
    // Never signal an unverified PID after reparenting or PID reuse.
    let start = Instant::now();
    loop {
        // SAFETY: wait only for adopted descendants of this invocation.
        while unsafe { libc::waitpid(-group, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
        if let Some(s) = &service {
            unsafe {
                libc::waitpid(s.pid, std::ptr::null_mut(), libc::WNOHANG);
            }
        }
        let group_live = signal(-group, 0);
        #[cfg(target_os = "linux")]
        let detached = service.as_ref().is_some_and(|s| {
            use std::os::fd::AsRawFd;
            let fd = s.fd.as_raw_fd();
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll one owned pidfd. Signal the verified instance only, never a reused PID.
            if unsafe { libc::poll(&mut pfd, 1, 0) } > 0 {
                return false;
            }
            if start.elapsed() > Duration::from_secs(4) {
                unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        fd,
                        libc::SIGKILL,
                        std::ptr::null::<libc::siginfo_t>(),
                        0u32,
                    );
                }
            }
            true
        });
        #[cfg(not(target_os = "linux"))]
        let detached = service.as_ref().is_some_and(|s| signal(s.pid, 0));
        if !group_live && !detached {
            return Ok(());
        }
        if group_live {
            signal(
                -group,
                if start.elapsed().as_secs() < 2 {
                    libc::SIGTERM
                } else {
                    libc::SIGKILL
                },
            );
        }
        if start.elapsed() > Duration::from_secs(6) {
            return Err(Cleanup);
        }
        sleep(Duration::from_millis(25)).await;
    }
}

#[cfg(not(unix))]
pub(crate) async fn clean(child: &mut Child, _: i32, _: Option<Service>) -> Result<()> {
    child.kill().await.map_err(|_| Cleanup)
}

pub(super) async fn invoke(
    state: &State,
    grant: &Grant,
    root: &Path,
    prompt: &str,
    active: &dyn Fn() -> bool,
    attempt: Option<&super::Attempt<'_>>,
) -> Result<String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|_| Sandbox)?;
    let origin = format!("http://{}", listener.local_addr().map_err(|_| Sandbox)?);
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| Sandbox)?;
    let token = Zeroizing::new(bytes.iter().map(|b| format!("{b:02x}")).collect::<String>());
    let mut cmd = timeout(
        Duration::from_secs(8),
        command::build(grant, root, &origin, &token, state),
    )
    .await
    .map_err(|_| Sandbox)??;
    if !active() {
        return Err(Interrupted);
    }
    let mut child = cmd.spawn().map_err(|_| Process)?;
    let pid = child.id().ok_or(Process)? as i32;
    if let Some(run) = attempt {
        run.spawned(child.id());
    }
    let service = std::cell::RefCell::new(None);
    let observe = || {
        if grant.backend != Backend::Opencode {
            return true;
        }
        let mut child_service = service.borrow_mut();
        if child_service.is_none() {
            *child_service = private_service(pid, &grant.executable);
        }
        child_service.is_some()
    };
    let permitted = || observe() && active();
    let result = async {
        let mut stdin = child.stdin.take().ok_or(Process)?;
        let stdout = child.stdout.take().ok_or(Process)?;
        let stderr = child.stderr.take().ok_or(Process)?;
        let relay = Relay {
            grant,
            prompt,
            directory: root.to_str().ok_or(Sandbox)?,
            token: &token,
            active: &permitted,
            #[cfg(test)]
            state,
        };
        let io = async {
            let send = async move {
                stdin
                    .write_all(prompt.as_bytes())
                    .await
                    .map_err(|_| Process)
            };
            let exit = async {
                let status = child.wait().await.map_err(|_| Process)?;
                if let Some(run) = attempt {
                    run.exited(status.code());
                }
                if status.success() {
                    Ok(())
                } else {
                    Err(Process)
                }
            };
            let (text, (), output, _, ()) = tokio::try_join!(
                relay.serve(listener),
                send,
                drain(stdout, true),
                drain(stderr, false),
                exit
            )?;
            protocol::confirm(grant.backend, &grant.model, &output, &text)?;
            Ok(text)
        };
        let cancelled = async {
            loop {
                observe();
                if !active() {
                    return Err(Interrupted);
                }
                sleep(Duration::from_millis(50)).await;
            }
        };
        #[cfg(test)]
        let limit = state
            .fixture
            .as_ref()
            .map(|f| f.limit)
            .unwrap_or(Duration::from_secs(90));
        #[cfg(not(test))]
        let limit = Duration::from_secs(90);
        tokio::select! {
            r=io=>r,
            r=cancelled=>r,
            _=sleep(limit)=>Err(Interrupted),
        }
    }
    .await;
    let service = service.into_inner();
    let tracked = service.is_some();
    clean(&mut child, pid, service).await?;
    if grant.backend == Backend::Opencode && !tracked && result.is_ok() {
        return Err(Cleanup);
    }
    result
}
