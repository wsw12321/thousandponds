//! The GUI's dedicated --native-tui process owns one new Windows console.
//! The CLI inherits the console directly. Only setup fields are read here.
use std::{
    io::{self, Write},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::{ChildExt, CommandExt},
    },
    path::Path,
    process::{Child, Command},
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use thousandponds_core::Backend;
use windows_sys::{
    Win32::{
        Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE},
        Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
        System::{
            Console::*,
            JobObjects::*,
            Threading::{CREATE_SUSPENDED, ResumeThread, Sleep},
        },
    },
    core::w,
};
use zeroize::Zeroizing;

const CANCEL: &str = "已取消本次启动。";
const TTY: &str = "无法安全读取前台终端。";
const STOPPED: &str = "原版 CLI 已中断，请核对本次服务用量。";
const JOB: &str = "无法跟踪本次终端子进程。";
const CLEANUP: &str = "未能确认本次终端子进程已结束，请检查后再运行。";
static STOP: AtomicBool = AtomicBool::new(false);

pub(crate) fn allocate_console() -> Result<(), String> {
    // A GUI process can inherit redirected standard handles with STARTF_USESTDHANDLES.
    // Detach from any caller's console and explicitly bind all three to the new one.
    // SAFETY: Called only at startup of the single-purpose terminal helper. Both
    // device names are fixed NUL-terminated UTF-16. Successful standard handles
    // are owned by the process for the remainder of its lifetime.
    unsafe {
        if (GetConsoleCP() != 0 && FreeConsole() == 0)
            || AllocConsole() == 0
            || SetConsoleCP(65001) == 0
            || SetConsoleOutputCP(65001) == 0
        {
            return Err(TTY.into());
        }
        for (stream, device) in [
            (STD_INPUT_HANDLE, w!("CONIN$")),
            (STD_OUTPUT_HANDLE, w!("CONOUT$")),
            (STD_ERROR_HANDLE, w!("CONOUT$")),
        ] {
            let handle = CreateFileW(
                device,
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            );
            if handle == INVALID_HANDLE_VALUE || SetStdHandle(stream, handle) == 0 {
                return Err(TTY.into());
            }
        }
    }
    Ok(())
}

unsafe extern "system" fn control(event: u32) -> i32 {
    STOP.store(true, Ordering::Relaxed);
    if matches!(
        event,
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT
    ) {
        // Windows terminates the process as soon as a close handler returns.
        // Give the main thread a bounded chance to revoke the relay, terminate
        // descendants and remove the profile. No console or allocator calls here.
        unsafe { Sleep(4000) };
    }
    1
}

fn mode(handle: HANDLE) -> Result<u32, String> {
    let mut flags = 0;
    if unsafe { GetConsoleMode(handle, &mut flags) } == 0 {
        return Err(TTY.into());
    }
    Ok(flags)
}

fn decode_line(raw: &[u16]) -> Result<Zeroizing<String>, String> {
    // Processed, cooked Windows input ends in CRLF. Never use a truncated field.
    let line = raw.strip_suffix(&[13, 10]).ok_or(CANCEL)?;
    let value = Zeroizing::new(String::from_utf16(line).map_err(|_| TTY)?);
    if value.len() > 4096 || !super::safe_text(&value) {
        return Err(TTY.into());
    }
    Ok(value)
}

pub(super) struct Terminal {
    input: HANDLE,
    original: u32,
}

impl Terminal {
    pub(super) fn open() -> Result<Self, String> {
        // GetConsoleMode rejects pipes and redirected files, including NUL.
        let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let original = mode(input)?;
        mode(unsafe { GetStdHandle(STD_OUTPUT_HANDLE) })?;
        mode(unsafe { GetStdHandle(STD_ERROR_HANDLE) })?;
        if unsafe {
            SetConsoleCtrlHandler(None, 0) == 0 || SetConsoleCtrlHandler(Some(control), 1) == 0
        } {
            return Err(TTY.into());
        }
        Ok(Self { input, original })
    }

    fn reset(&self, flags: u32) -> Result<(), String> {
        if unsafe {
            SetConsoleMode(self.input, flags) == 0 || FlushConsoleInputBuffer(self.input) == 0
        } {
            return Err(TTY.into());
        }
        Ok(())
    }

    fn prompt_mode(&self, secret: bool) -> Result<(), String> {
        let mut flags =
            (self.original | ENABLE_LINE_INPUT | ENABLE_PROCESSED_INPUT | ENABLE_ECHO_INPUT)
                & !ENABLE_VIRTUAL_TERMINAL_INPUT;
        if secret {
            flags &= !ENABLE_ECHO_INPUT;
        }
        self.reset(flags)?;
        if secret && mode(self.input)? & ENABLE_ECHO_INPUT != 0 {
            return Err(TTY.into());
        }
        Ok(())
    }

    pub(super) fn read(&self, prompt: &str, secret: bool) -> Result<Zeroizing<String>, String> {
        if STOP.load(Ordering::Relaxed) {
            return Err(CANCEL.into());
        }
        self.prompt_mode(secret)?;
        let result = (|| {
            let mut err = io::stderr().lock();
            write!(err, "{prompt}")
                .and_then(|_| err.flush())
                .map_err(|_| TTY)?;
            let mut input = Zeroizing::new(vec![0u16; 4096 + 2]);
            let mut n = 0;
            // SAFETY: a real console input handle and a writable buffer whose
            // capacity is measured in UTF-16 code units. No buffered stdin.
            let ok = unsafe {
                ReadConsoleW(
                    self.input,
                    input.as_mut_ptr().cast(),
                    input.len() as u32,
                    &mut n,
                    null(),
                )
            };
            if ok == 0 || STOP.load(Ordering::Relaxed) {
                return Err(CANCEL.into());
            }
            decode_line(&input[..n as usize])
        })();
        self.reset(self.original)?;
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
        _backend: Backend,
        _executable: &Path,
        guard: Option<super::guard::Guard>,
    ) -> Result<(), String> {
        let job = Job::new()?;
        self.reset(self.original)?;
        if STOP.load(Ordering::Relaxed) {
            return Err(CANCEL.into());
        }
        let mut child = job.spawn(&mut command)?;
        let result = loop {
            if STOP.load(Ordering::Relaxed) || mode(self.input).is_err() {
                break Err(STOPPED.into());
            }
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break Ok(()),
                Ok(None) => thread::sleep(Duration::from_millis(80)),
                _ => break Err(STOPPED.into()),
            }
        };
        drop(guard);
        job.finish()?;
        self.reset(self.original)?;
        result
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.reset(self.original);
        unsafe { SetConsoleCtrlHandler(Some(control), 0) };
    }
}

pub(crate) struct Job(OwnedHandle);

impl Job {
    pub(crate) fn new() -> Result<Self, String> {
        // SAFETY: unnamed and non-inheritable. The helper alone holds the job
        // handle, so even forced helper exit terminates any remaining processes.
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(JOB.into());
        }
        let job = Self(unsafe { OwnedHandle::from_raw_handle(handle) });
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if unsafe {
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(JOB.into());
        }
        Ok(job)
    }

    fn spawn(&self, command: &mut Command) -> Result<Child, String> {
        self.spawn_with_flags(command, 0)
    }

    pub(crate) fn spawn_with_flags(
        &self,
        command: &mut Command,
        flags: u32,
    ) -> Result<Child, String> {
        let mut child = command
            .creation_flags(CREATE_SUSPENDED | flags)
            .spawn()
            .map_err(|_| "无法在前台启动已核验的 CLI。")?;
        // SAFETY: the Child owns both handles. No application code can run
        // before successful job assignment. Never retry outside the job.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) } == 0
            || STOP.load(Ordering::Relaxed)
            || unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) } != 1
        {
            if child.kill().and_then(|_| child.wait()).is_err() {
                return Err(CLEANUP.into());
            }
            return Err(JOB.into());
        }
        Ok(child)
    }

    pub(crate) fn finish(&self) -> Result<(), String> {
        // Terminate any surviving descendants (including a private CLI server)
        // and wait for their handles to release the session directory.
        let handle = self.0.as_raw_handle();
        if unsafe { TerminateJobObject(handle, 1) } == 0 {
            return Err(CLEANUP.into());
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: structure and size match the requested information class.
            if unsafe {
                QueryInformationJobObject(
                    handle,
                    JobObjectBasicAccountingInformation,
                    (&raw mut info).cast(),
                    size_of_val(&info) as u32,
                    null_mut(),
                )
            } == 0
            {
                return Err(CLEANUP.into());
            }
            if info.ActiveProcesses == 0 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(CLEANUP.into());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, io::IsTerminal, process::Stdio};

    #[test]
    fn require_one_complete_bounded_utf16_line() {
        let parse = |s: &str| decode_line(&s.encode_utf16().collect::<Vec<_>>());
        assert_eq!(parse("项目 🐟\r\n").unwrap().as_str(), "项目 🐟");
        assert!(parse(&format!("{}\r\n", "a".repeat(4096))).is_ok());
        assert!(parse(&format!("{}\r\n", "a".repeat(4097))).is_err());
        for invalid in [
            "",
            "yes",
            "yes\r",
            "yes\r\nyes\r\n",
            "a\u{202e}\r\n",
            "x\0\r\n",
        ] {
            assert!(parse(invalid).is_err());
        }
        assert!(decode_line(&[0xd800, 13, 10]).is_err());
    }

    // Run inside a separate, disposable test process. No vendor CLI or simulated
    // user keystrokes are involved, and the test runner keeps its own console.
    const PROBE: &str = "THOUSANDPONDS_TEST_CONSOLE";
    #[test]
    fn console_fixture() {
        match env::var(PROBE).as_deref() {
            Ok("console") => {
                assert!(Terminal::open().is_err());
                allocate_console().unwrap();
                assert!(
                    io::stdin().is_terminal()
                        && io::stdout().is_terminal()
                        && io::stderr().is_terminal()
                );
                let tty = Terminal::open().unwrap();
                tty.prompt_mode(true).unwrap();
                assert_eq!(mode(tty.input).unwrap() & ENABLE_ECHO_INPUT, 0);
                tty.prompt_mode(false).unwrap();
                assert_ne!(mode(tty.input).unwrap() & ENABLE_ECHO_INPUT, 0);
                let mut child = fixture("inherited");
                child
                    .stdin(Stdio::inherit())
                    .stdout(Stdio::inherit())
                    .stderr(Stdio::inherit());
                tty.run(child, Backend::Codex, &env::current_exe().unwrap(), None)
                    .unwrap();
                drop(tty);
                // Distinguish running this fixture from an unmatched test filter.
                std::process::exit(73);
            }
            Ok("inherited") => {
                assert!(
                    io::stdin().is_terminal()
                        && io::stdout().is_terminal()
                        && io::stderr().is_terminal()
                );
            }
            Ok("wait") => thread::sleep(Duration::from_secs(15)),
            _ => {}
        }
    }

    fn fixture(kind: &str) -> Command {
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args([
            "--exact",
            concat!(module_path!(), "::console_fixture")
                .split_once("::")
                .unwrap()
                .1,
        ])
        .env(PROBE, kind)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        cmd
    }

    #[test]
    fn replace_redirection_and_close_the_job_after_normal_exit() {
        let job = Job::new().unwrap();
        let mut child = job.spawn(&mut fixture("console")).unwrap();
        assert_eq!(child.wait().unwrap().code(), Some(73));
        job.finish().unwrap();
    }

    #[test]
    fn job_exit_terminates_a_live_member() {
        for orderly in [true, false] {
            let job = Job::new().unwrap();
            let mut child = job.spawn(&mut fixture("wait")).unwrap();
            let mut member = 0;
            assert_ne!(
                unsafe {
                    IsProcessInJob(child.as_raw_handle(), job.0.as_raw_handle(), &mut member)
                },
                0
            );
            assert_ne!(member, 0);
            if orderly {
                job.finish().unwrap();
            }
            drop(job);
            // Closing the last job handle can report exit code zero. Check
            // termination before the sleeper could exit on its own instead.
            let deadline = Instant::now() + Duration::from_secs(5);
            while child.try_wait().unwrap().is_none() {
                assert!(Instant::now() < deadline, "job member is still alive");
                thread::sleep(Duration::from_millis(20));
            }
            if orderly {
                assert_eq!(child.wait().unwrap().code(), Some(1));
            }
        }
    }
}
