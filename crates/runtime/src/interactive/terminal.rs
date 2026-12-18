//! Foreground-only launcher. Keep the keyboard and screen attached to the CLI.
//! The helper reads its own setup fields only, never a byte of the CLI session.
use crate::cli::process::{clean, private_service};
use signal_hook::{SigId, flag};
use std::{
    io::{self, Write},
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use thousandponds_core::Backend;
use zeroize::Zeroizing;

const CANCEL: &str = "已取消本次启动。";
const TTY: &str = "无法安全读取前台终端。";
const STOPPED: &str = "原版 CLI 已中断，请核对本次服务用量。";

pub(super) struct Terminal {
    original: libc::termios,
    group: i32,
    stop: Arc<AtomicBool>,
    signals: Vec<SigId>,
}

impl Terminal {
    pub(super) fn open() -> Result<Self, String> {
        let mut attrs = std::mem::MaybeUninit::uninit();
        // SAFETY: descriptor 0 is our inherited tty, successful tcgetattr initializes attrs.
        let group = unsafe { libc::getpgrp() };
        if unsafe { libc::tcgetpgrp(0) } != group
            || unsafe { libc::tcgetattr(0, attrs.as_mut_ptr()) } != 0
        {
            return Err(TTY.into());
        }
        let original = unsafe { attrs.assume_init() };
        if original.c_lflag & (libc::ICANON | libc::ISIG) != libc::ICANON | libc::ISIG {
            return Err(TTY.into());
        }
        let mut result = Self {
            original,
            group,
            stop: Arc::new(AtomicBool::new(false)),
            signals: vec![],
        };
        for signal in [
            libc::SIGHUP,
            libc::SIGTERM,
            libc::SIGINT,
            libc::SIGQUIT,
            libc::SIGTSTP,
        ] {
            result
                .signals
                .push(flag::register(signal, result.stop.clone()).map_err(|_| TTY)?);
        }
        Ok(result)
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub(super) fn read(&self, prompt: &str, secret: bool) -> Result<Zeroizing<String>, String> {
        if self.stopped() || unsafe { libc::tcgetpgrp(0) } != self.group {
            return Err(CANCEL.into());
        }
        let mut attrs = self.original;
        if secret {
            attrs.c_lflag &= !(libc::ECHO | libc::ECHONL);
        }
        // Discard typeahead before *each* field. With ICANON a read returns at
        // most one line. Reject truncated inputs instead of charging a wrong key.
        set_attrs(&attrs)?;
        let result = (|| {
            write!(io::stderr(), "{prompt}").map_err(|_| TTY)?;
            io::stderr().flush().map_err(|_| TTY)?;
            let mut input = Zeroizing::new(vec![0u8; 4097]);
            loop {
                if self.stopped() {
                    return Err(CANCEL.into());
                }
                let mut poll = libc::pollfd {
                    fd: 0,
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one valid descriptor, bounded writable buffer.
                let ready = unsafe { libc::poll(&mut poll, 1, 100) };
                if ready == 0
                    || (ready < 0
                        && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted)
                {
                    continue;
                }
                if ready < 0 || poll.revents != libc::POLLIN {
                    return Err(CANCEL.into());
                }
                let n = unsafe { libc::read(0, input.as_mut_ptr().cast(), input.len()) };
                if n <= 0 || n >= 4096 || input[n as usize - 1] != b'\n' {
                    return Err(CANCEL.into());
                }
                let value = std::str::from_utf8(&input[..n as usize - 1]).map_err(|_| TTY)?;
                if !super::safe_text(value) {
                    return Err(TTY.into());
                }
                return Ok(Zeroizing::new(value.to_owned()));
            }
        })();
        set_attrs(&self.original)?;
        if secret {
            let _ = writeln!(io::stderr());
        }
        result
    }

    pub(super) fn confirm(&self) -> Result<(), String> {
        if self
            .read("本人确认并启动，请输入 yes 后回车，其他输入取消  ", false)?
            .as_str()
            != "yes"
        {
            return Err(CANCEL.into());
        }
        Ok(())
    }

    pub(super) fn run(
        &self,
        mut command: Command,
        backend: Backend,
        executable: &Path,
        guard: Option<super::guard::Guard>,
    ) -> Result<(), String> {
        use std::os::unix::process::CommandExt;
        if self.stopped() || unsafe { libc::tcgetpgrp(0) } != self.group {
            return Err(CANCEL.into());
        }
        #[cfg(target_os = "linux")]
        // The helper has no other jobs. Reap the private OpenCode server even
        // when its original parent exits before closing the server's pipe.
        if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
            return Err("无法跟踪本次终端子进程。".into());
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| TTY)?;
        command.process_group(0);
        // SAFETY: pre_exec uses only async-signal-safe system calls and errno.
        // Give the new process group the tty before it attempts its first read.
        unsafe {
            command.pre_exec(|| foreground(libc::getpgrp()));
        }
        let result = rt.block_on(async {
            let mut child = tokio::process::Command::from(command)
                .kill_on_drop(true)
                .spawn()
                .map_err(|_| "无法在前台启动已核验的 CLI。")?;
            let pid = child.id().ok_or(TTY)? as i32;
            let mut service = None;
            let mut check = Instant::now();
            let result = loop {
                // Closing the terminal may only signal the child foreground group.
                // Observe hangup without consuming keystrokes or capturing output.
                let mut tty = libc::pollfd {
                    fd: 0,
                    events: 0,
                    revents: 0,
                };
                if self.stopped() || unsafe { libc::poll(&mut tty, 1, 0) } > 0 {
                    break Err(STOPPED.into());
                }
                if backend == Backend::Opencode && service.is_none() && Instant::now() >= check {
                    service = private_service(pid, executable);
                    check = Instant::now() + Duration::from_millis(250);
                }
                // No background/suspended sessions. Ctrl-Z stops this invocation.
                let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
                // SAFETY: WSTOPPED observes only stop events, leaving exits to tokio.
                if unsafe {
                    libc::waitid(
                        libc::P_PID,
                        pid as libc::id_t,
                        info.as_mut_ptr(),
                        libc::WSTOPPED | libc::WNOHANG,
                    )
                } == 0
                    && unsafe { info.assume_init().si_signo } != 0
                {
                    unsafe {
                        libc::kill(-pid, libc::SIGCONT);
                    }
                    break Err(STOPPED.into());
                }
                match child.try_wait() {
                    Ok(Some(status)) if status.success() => break Ok(()),
                    Ok(None) => tokio::time::sleep(Duration::from_millis(80)).await,
                    _ => break Err(STOPPED.into()),
                }
            };
            // Revoke the local credential before waiting for any remaining subprocesses.
            drop(guard);
            clean(&mut child, pid, service)
                .await
                .map_err(|e| e.to_string())?;
            result
        });
        foreground(self.group).map_err(|_| TTY)?;
        set_attrs(&self.original)?;
        result
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = foreground(self.group);
        let _ = set_attrs(&self.original);
        for id in self.signals.drain(..) {
            signal_hook::low_level::unregister(id);
        }
    }
}

fn set_attrs(attrs: &libc::termios) -> Result<(), String> {
    if unsafe { libc::tcsetattr(0, libc::TCSAFLUSH, attrs) } != 0 {
        Err(TTY.into())
    } else {
        Ok(())
    }
}

fn foreground(group: libc::pid_t) -> io::Result<()> {
    // SAFETY: block SIGTTOU for the calling thread only during the foreground
    // transfer, then immediately restore the original mask, including on error.
    unsafe {
        let mut set = std::mem::MaybeUninit::uninit();
        let mut saved = std::mem::MaybeUninit::uninit();
        if libc::sigemptyset(set.as_mut_ptr()) != 0
            || libc::sigaddset(set.as_mut_ptr(), libc::SIGTTOU) != 0
        {
            return Err(io::Error::last_os_error());
        }
        let err = libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), saved.as_mut_ptr());
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err));
        }
        let rc = libc::tcsetpgrp(0, group);
        let last = io::Error::last_os_error();
        let err = libc::pthread_sigmask(libc::SIG_SETMASK, saved.as_ptr(), std::ptr::null_mut());
        if rc != 0 {
            return Err(last);
        }
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err));
        }
        Ok(())
    }
}
