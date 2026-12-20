//! Local v1 entry points. Only the executor constructs a Desktop or owns files.
mod executor;
pub use executor::{NoLogin, run_executor};

use std::{
    io::{self, BufRead},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

// Exactly Tauri 2's app_local_data_dir and the .12 suffix, including XDG.
pub fn data_dir(override_dir: Option<PathBuf>) -> Result<PathBuf, String> {
    override_dir
        .or_else(|| dirs::data_local_dir().map(|p| p.join("com.water555.thousandponds/local-v1")))
        .filter(|dir| dir.is_absolute())
        .ok_or_else(|| "无法确定应用数据目录，请检查用户配置，或指定绝对路径 --data-dir。".into())
}

// Stdin EOF is normal under a service manager. Keep running until shutdown is
// requested. Don't use tokio stdin, which can block runtime shutdown on a read.
pub fn console(stop: Arc<AtomicBool>, command: impl Fn(&str) + Send + 'static) {
    #[cfg(unix)]
    {
        // A background job reading its controlling terminal would be suspended
        // by SIGTTIN. Descriptors redirected to stdin pipes remain supported.
        // SAFETY: neither call requires a pointer or any caller-owned storage.
        let (foreground, group) = unsafe { (libc::tcgetpgrp(libc::STDIN_FILENO), libc::getpgrp()) };
        if foreground > 0 && foreground != group {
            return;
        }
    }
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            if line == "quit" {
                stop.store(true, Ordering::Release);
                break;
            }
            command(&line);
        }
    });
}

pub fn signals(stop: Arc<AtomicBool>) -> Result<(), String> {
    #[cfg(unix)]
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|_| "无法监听进程终止信号。")?;
    tokio::spawn(async move {
        #[cfg(unix)]
        tokio::select! {
            _ = tokio::signal::ctrl_c() => (),
            _ = term.recv() => (),
        }
        #[cfg(windows)]
        if tokio::signal::ctrl_c().await.is_err() {
            eprintln!("无法监听 Ctrl+C，请通过 quit 停止。");
            return;
        }
        stop.store(true, Ordering::Release);
    });
    Ok(())
}

pub fn run(task: impl Future<Output = Result<(), String>>) -> Result<(), String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| "无法启动本地服务。")?
        .block_on(task)
}
