//! Linux Secret Service via libsecret-tools. Only the random reference and
//! application ID enter the attributes. The secret travels through pipes.
use super::{INVALID, UNAVAILABLE};
use std::{env, ffi::CString, fs, os::unix::fs::MetadataExt, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    runtime::Builder,
    time::timeout,
};
use zeroize::Zeroizing;

const TOOL: &str = "/usr/bin/secret-tool";
const MAX_HEX: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SecretTool {
    Ready,
    Missing,
    Unsafe,
}

/// Use the same trust check for the settings diagnosis and every vault operation.
pub fn secret_tool_status() -> SecretTool {
    match fs::metadata(TOOL) {
        Ok(f) if f.is_file() && f.uid() == 0 && f.mode() & 0o022 == 0 => {
            let tool = CString::new(TOOL).unwrap();
            // SAFETY: tool is a live, NUL-terminated constant path. Check the
            // caller's execution rights, including ACLs and noexec mounts.
            if unsafe { libc::access(tool.as_ptr(), libc::X_OK) } == 0 {
                SecretTool::Ready
            } else {
                SecretTool::Unsafe
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SecretTool::Missing,
        _ => SecretTool::Unsafe,
    }
}

pub(super) fn supported() -> bool {
    secret_tool_status() == SecretTool::Ready
}

fn command(action: &str, reference: &str) -> Command {
    let mut cmd = Command::new(TOOL);
    cmd.current_dir("/").env_clear().arg(action);
    if let Some(dir) = env::var_os("XDG_RUNTIME_DIR") {
        cmd.env("XDG_RUNTIME_DIR", dir);
    }
    if let Ok(bus) = env::var("DBUS_SESSION_BUS_ADDRESS")
        && bus.starts_with("unix:")
        && !bus.contains(';')
    {
        cmd.env("DBUS_SESSION_BUS_ADDRESS", bus);
    }
    if action == "store" {
        cmd.arg("--label=Thousand Ponds API");
    }
    cmd.args([
        "application",
        "com.water555.thousandponds",
        "reference",
        reference,
    ]);
    cmd
}

fn run(mut cmd: Command, input: &[u8], limit: Duration) -> Result<Zeroizing<Vec<u8>>, String> {
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| UNAVAILABLE)?;
    rt.block_on(async {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| UNAVAILABLE)?;
        let mut stdin = child.stdin.take().ok_or(UNAVAILABLE)?;
        let stdout = child.stdout.take().ok_or(UNAVAILABLE)?;
        let mut data = Zeroizing::new(Vec::with_capacity(MAX_HEX + 2));
        let transfer = async {
            let write = async move { stdin.write_all(input).await };
            let mut reader = stdout.take((MAX_HEX + 2) as u64);
            let (_, n, status) =
                tokio::try_join!(write, reader.read_to_end(&mut data), child.wait())?;
            Ok::<_, std::io::Error>(status.success() && n <= MAX_HEX + 1)
        };
        if !matches!(timeout(limit, transfer).await, Ok(Ok(true))) {
            let _ = child.kill().await;
            return Err(UNAVAILABLE.into());
        }
        Ok(data)
    })
}

fn invoke(action: &str, reference: &str, input: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    if !supported() {
        return Err(UNAVAILABLE.into());
    }
    run(command(action, reference), input, Duration::from_secs(30))
}

// libsecret's password interface is textual. The sealed payload contains NULs.
fn encode(value: &[u8]) -> Result<Zeroizing<Vec<u8>>, String> {
    const DIGITS: &[u8] = b"0123456789abcdef";
    if value.is_empty() || value.len() > MAX_HEX / 2 {
        return Err(INVALID.into());
    }
    let mut text = Zeroizing::new(Vec::with_capacity(value.len() * 2));
    for &byte in value {
        text.push(DIGITS[(byte >> 4) as usize]);
        text.push(DIGITS[(byte & 15) as usize]);
    }
    Ok(text)
}

fn decode(text: &[u8]) -> Result<Vec<u8>, String> {
    let text = text.strip_suffix(b"\n").unwrap_or(text);
    let (bytes, tail) = text.as_chunks::<2>();
    if text.is_empty()
        || text.len() > MAX_HEX
        || !tail.is_empty()
        || !text.iter().all(u8::is_ascii_hexdigit)
    {
        return Err(INVALID.into());
    }
    let nibble = |b: u8| (b as char).to_digit(16).unwrap() as u8;
    Ok(bytes
        .iter()
        .map(|&[hi, lo]| nibble(hi) << 4 | nibble(lo))
        .collect())
}

pub(super) fn set(reference: &str, value: &[u8]) -> Result<(), String> {
    invoke("store", reference, &encode(value)?).map(drop)
}

pub(super) fn get(reference: &str) -> Result<Vec<u8>, String> {
    decode(&invoke("lookup", reference, &[])?)
}

pub(super) fn delete(reference: &str) -> Result<(), String> {
    invoke("clear", reference, &[]).map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_binary_payload_through_pipes_without_a_keyring() {
        let data = [0, 1, 2, 10, 128, 254, 255].repeat(1024);
        let mut reply = run(
            Command::new("/usr/bin/cat"),
            &encode(&data).unwrap(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(decode(&reply).unwrap(), data);
        reply.push(b'\n');
        assert_eq!(decode(&reply).unwrap(), data);
        for bad in [
            &b""[..],
            b"a",
            b"ff ",
            b"\0e",
            b"gg",
            b"aa\n\n",
            &vec![b'a'; MAX_HEX + 2],
        ] {
            assert!(decode(bad).is_err());
        }
    }

    #[test]
    fn helper_errors_and_timeouts_never_return_output() {
        let mut wait = Command::new("/usr/bin/sleep");
        wait.arg("10");
        for cmd in [wait, Command::new("/usr/bin/false")] {
            assert_eq!(
                run(cmd, &[], Duration::from_millis(100)).unwrap_err(),
                UNAVAILABLE
            );
        }
        assert_eq!(
            run(
                Command::new("/usr/bin/cat"),
                &vec![b'f'; MAX_HEX + 2],
                Duration::from_secs(5)
            )
            .unwrap_err(),
            UNAVAILABLE
        );
    }
}
