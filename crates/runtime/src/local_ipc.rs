//! Local-only executor transport. One authenticated request/reply per connection.
//! The same OS account is the trust boundary. The private endpoint record never
//! enters the web API. HMAC authenticates loopback traffic, it does not encrypt it.
//! A remote worker would require a separate secure transport and authorization.

use aws_lc_rs::{constant_time::verify_slices_are_equal, hmac};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::{JoinSet, spawn_blocking},
    time::timeout,
};
use zeroize::Zeroizing;

const RECORD: &str = "executor-v1.endpoint";
const VERSION: &[u8; 4] = b"TP01";
const MAX_CONNECTIONS: usize = 16;
const MAX_REQUEST: usize = 2 * 1024 * 1024;
const MAX_REPLY: usize = 64 * 1024 * 1024;
const HANDSHAKE: Duration = Duration::from_secs(3);
const TRANSFER: Duration = Duration::from_secs(10);
const REPLY: Duration = Duration::from_secs(60);

const START: &str = "无法建立执行端的本机连接，请检查私有数据目录权限和回环网络。";
const OFFLINE: &str = "无法连接或验证本机执行端，请确认执行端已启动并使用相同版本。";
const UNKNOWN: &str = "未收到执行端的有效回执，请先检查最新记录，避免重复提交。";
const LARGE_SNAPSHOT: &str = "本机数据快照超过网页服务的 64 MiB 上限，无法在网页显示。本机记录仍保留。使用默认数据目录时，可退出执行端后用桌面版查看。";

#[cfg(windows)]
use crate::windows_storage::{private_directory, private_file};

#[cfg(unix)]
fn private(info: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid has no preconditions.
    info.uid() == unsafe { libc::geteuid() } && info.mode() & 0o077 == 0
}

#[cfg(unix)]
fn private_directory(dir: &Path) -> bool {
    dir.symlink_metadata()
        .is_ok_and(|m| m.is_dir() && private(&m))
}

#[cfg(unix)]
fn private_file(file: &File) -> bool {
    use std::os::unix::fs::MetadataExt;
    file.metadata()
        .is_ok_and(|m| m.is_file() && m.nlink() == 1 && private(&m))
}

struct Endpoint(PathBuf);

impl Endpoint {
    fn publish(dir: &Path, port: u16) -> io::Result<(Self, hmac::Key)> {
        if !private_directory(dir) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        if !private_file(file.as_file()) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut secret = Zeroizing::new([0; 32]);
        getrandom::fill(&mut *secret).map_err(|_| io::ErrorKind::Other)?;
        file.write_all(&port.to_be_bytes())?;
        file.write_all(&*secret)?;
        let path = dir.join(RECORD);
        // Replace a stale record atomically under worker.lock. Never truncate
        // or follow an existing file, even after an unclean process exit.
        file.persist(&path)?;
        Ok((Self(path), hmac::Key::new(hmac::HMAC_SHA256, &*secret)))
    }

    fn read(dir: &Path) -> io::Result<(u16, hmac::Key)> {
        if !private_directory(dir) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut options = File::options();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(
                windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT,
            );
        }
        let mut file = options.open(dir.join(RECORD))?;
        if !private_file(&file) || file.metadata()?.len() != 34 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut port = [0; 2];
        let mut secret = Zeroizing::new([0; 32]);
        file.read_exact(&mut port)?;
        file.read_exact(&mut *secret)?;
        Ok((
            u16::from_be_bytes(port),
            hmac::Key::new(hmac::HMAC_SHA256, &*secret),
        ))
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

// The client and executor each supply a fresh challenge. Separate roles bind
// both proofs and both frames to exactly this version and this exchange.
struct Session {
    key: hmac::Key,
    challenges: [u8; 64],
}

impl Session {
    fn tag(&self, role: &[u8], data: &[u8]) -> hmac::Tag {
        let mut context = hmac::Context::with_key(&self.key);
        context.update(VERSION);
        context.update(&self.challenges);
        context.update(role);
        context.update(data);
        context.sign()
    }

    async fn verify(&self, io: &mut TcpStream, role: &[u8], data: &[u8]) -> io::Result<()> {
        let mut received = [0; 32];
        io.read_exact(&mut received).await?;
        verify_slices_are_equal(self.tag(role, data).as_ref(), &received)
            .map_err(|_| io::ErrorKind::InvalidData.into())
    }

    async fn client(io: &mut TcpStream, key: hmac::Key) -> io::Result<Self> {
        let mut challenges = [0; 64];
        getrandom::fill(&mut challenges[..32]).map_err(|_| io::ErrorKind::Other)?;
        io.write_all(VERSION).await?;
        io.write_all(&challenges[..32]).await?;
        io.read_exact(&mut challenges[32..]).await?;
        let session = Self { key, challenges };
        session.verify(io, b"executor", &[]).await?;
        io.write_all(session.tag(b"client", &[]).as_ref()).await?;
        Ok(session)
    }

    async fn server(io: &mut TcpStream, key: hmac::Key) -> io::Result<Self> {
        let mut version = [0; 4];
        io.read_exact(&mut version).await?;
        if &version != VERSION {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut challenges = [0; 64];
        io.read_exact(&mut challenges[..32]).await?;
        getrandom::fill(&mut challenges[32..]).map_err(|_| io::ErrorKind::Other)?;
        io.write_all(&challenges[32..]).await?;
        let session = Self { key, challenges };
        io.write_all(session.tag(b"executor", &[]).as_ref()).await?;
        session.verify(io, b"client", &[]).await?;
        Ok(session)
    }

    async fn send(
        &self,
        io: &mut TcpStream,
        role: &[u8],
        value: Value,
        limit: usize,
    ) -> io::Result<()> {
        let body = Zeroizing::new(serde_json::to_vec(&value)?);
        if body.len() > limit {
            return Err(io::ErrorKind::InvalidData.into());
        }
        io.write_u32(body.len() as u32).await?;
        io.write_all(&body).await?;
        io.write_all(self.tag(role, &body).as_ref()).await
    }

    async fn receive(&self, io: &mut TcpStream, role: &[u8], limit: usize) -> io::Result<Value> {
        let len = io.read_u32().await? as usize;
        if !(1..=limit).contains(&len) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut body = Zeroizing::new(vec![0; len]);
        io.read_exact(&mut body).await?;
        self.verify(io, role, &body).await?;
        Ok(serde_json::from_slice(&body)?)
    }
}

/// Re-read the endpoint on each call to support executor restarts. A failed
/// write may have completed and must not be automatically retried.
pub async fn call(dir: &Path, request: Value) -> Result<Value, String> {
    let (port, key) = Endpoint::read(dir).map_err(|_| OFFLINE)?;
    let (mut stream, session) = timeout(HANDSHAKE, async {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
        stream.set_nodelay(true)?;
        let session = Session::client(&mut stream, key).await?;
        Ok::<_, io::Error>((stream, session))
    })
    .await
    .map_err(|_| OFFLINE)?
    .map_err(|_| OFFLINE)?;
    timeout(
        TRANSFER,
        session.send(&mut stream, b"request", request, MAX_REQUEST),
    )
    .await
    .map_err(|_| UNKNOWN)?
    .map_err(|_| UNKNOWN)?;
    timeout(REPLY, session.receive(&mut stream, b"response", MAX_REPLY))
        .await
        .map_err(|_| UNKNOWN)?
        .map_err(|_| UNKNOWN.to_owned())
}

// Count the encoded size without allocating a second copy of a large history.
// Run this on the blocking dispatcher thread. Only the read-only snapshot is
// eligible for a substituted error: a missing write receipt remains ambiguous.
fn checked_reply(request: Value, dispatch: impl FnOnce(Value) -> Value, limit: usize) -> Value {
    struct Budget(usize);
    impl Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or(io::ErrorKind::FileTooLarge)?;
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let snapshot = request["op"] == "snapshot";
    let reply = dispatch(request);
    if snapshot
        && reply.get("snapshot").is_some()
        && serde_json::to_writer(Budget(limit), &reply)
            .is_err_and(|e| e.io_error_kind() == Some(io::ErrorKind::FileTooLarge))
    {
        return serde_json::json!({"ok": false, "error": LARGE_SNAPSHOT});
    }
    reply
}

async fn handle(
    mut stream: TcpStream,
    key: hmac::Key,
    stop: Arc<AtomicBool>,
    dispatch: Arc<impl Fn(Value) -> Value + Send + Sync + 'static>,
) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let session = timeout(HANDSHAKE, Session::server(&mut stream, key)).await??;
    let request = timeout(
        TRANSFER,
        session.receive(&mut stream, b"request", MAX_REQUEST),
    )
    .await??;
    let response = spawn_blocking(move || {
        if stop.load(Ordering::Acquire) {
            return Err(io::ErrorKind::Interrupted);
        }
        Ok(checked_reply(request, dispatch.as_ref(), MAX_REPLY))
    })
    .await??;
    timeout(
        TRANSFER,
        session.send(&mut stream, b"response", response, MAX_REPLY),
    )
    .await?
}

/// The caller must hold the exclusive worker lock throughout this future and
/// supply only its versioned allowlist dispatcher. Stop accepting connections
/// and drain outstanding calls before releasing the lock or stopping the worker.
pub async fn serve(
    dir: &Path,
    stop: Arc<AtomicBool>,
    dispatch: impl Fn(Value) -> Value + Send + Sync + 'static,
) -> Result<(), String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|_| START)?;
    let port = listener.local_addr().map_err(|_| START)?.port();
    let (endpoint, key) = Endpoint::publish(dir, port).map_err(|_| START)?;
    let dispatch = Arc::new(dispatch);
    let mut connections = JoinSet::new();
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut result = Ok(());
    while !stop.load(Ordering::Acquire) {
        tokio::select! {
            _ = tick.tick() => (),
            _ = connections.join_next(), if !connections.is_empty() => (),
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) if peer.ip().is_loopback() && connections.len() < MAX_CONNECTIONS => {
                    connections.spawn(handle(stream, key.clone(), stop.clone(), dispatch.clone()));
                }
                Ok(_) => (),
                Err(err) if err.kind() == io::ErrorKind::ConnectionAborted => (),
                Err(_) => {
                    result = Err(START.to_owned());
                    break;
                }
            }
        }
    }
    drop(endpoint);
    drop(listener);
    while connections.join_next().await.is_some() {}
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::atomic::AtomicUsize;

    fn storage() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        {
            // Simulate the private subdirectory made by Desktop::open.
            let private = dir.path().join("local-v1");
            crate::windows_storage::ensure_private(&private).unwrap();
            (dir, private)
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
            let path = dir.path().to_owned();
            (dir, path)
        }
    }

    #[test]
    fn discovery_requires_private_single_link_record() {
        let (_profile, dir) = storage();
        let dir = dir.as_path();
        let (_guard, _) = Endpoint::publish(dir, 12345).unwrap();
        assert_eq!(Endpoint::read(dir).unwrap().0, 12345);
        let path = dir.join(RECORD);
        let alias = dir.join("alias");
        fs::hard_link(&path, &alias).unwrap();
        assert!(Endpoint::read(dir).is_err());
        fs::remove_file(alias).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::{PermissionsExt, symlink};
            fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
            assert!(Endpoint::read(dir).is_err());
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let real = dir.join("real");
            fs::rename(&path, &real).unwrap();
            symlink(real, path).unwrap();
            assert!(Endpoint::read(dir).is_err());
            fs::set_permissions(dir, fs::Permissions::from_mode(0o750)).unwrap();
            assert!(Endpoint::publish(dir, 12345).is_err());
        }
    }

    #[test]
    fn stale_record_from_unclean_exit_is_replaced() {
        let (_profile, dir) = storage();
        fs::write(dir.join(RECORD), [0; 34]).unwrap();
        let (_guard, _) = Endpoint::publish(&dir, 12345).unwrap();
        assert_eq!(Endpoint::read(&dir).unwrap().0, 12345);
    }

    #[test]
    fn oversized_snapshot_has_an_explicit_error_without_replacing_write_receipts() {
        let snapshot = json!({"op":"snapshot"});
        let reply = json!({"ok":true,"snapshot":{"history":"会话\n".repeat(128)}});
        let size = serde_json::to_vec(&reply).unwrap().len();
        let read = |_| reply.clone();
        assert_eq!(checked_reply(snapshot.clone(), read, size), reply);
        let error = checked_reply(snapshot, read, size - 1);
        assert_eq!(error, json!({"ok":false,"error":LARGE_SNAPSHOT}));
        assert!(serde_json::to_vec(&error).unwrap().len() < size - 1);
        // A future mutating command could include updated data in its receipt.
        assert_eq!(checked_reply(json!({"op":"submit"}), read, size - 1), reply);
    }

    async fn closed(stream: &mut TcpStream) {
        match timeout(HANDSHAKE, stream.read(&mut [0; 1])).await.unwrap() {
            Ok(0) => (),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                ) => {}
            _ => panic!("peer did not close without further data"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn stale_port_cannot_receive_payload() {
        let (_profile, dir) = storage();
        let dir = dir.as_path();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let (_guard, _) = Endpoint::publish(dir, listener.local_addr().unwrap().port()).unwrap();
        let (result, ()) = tokio::join!(call(dir, json!({"op":"snapshot"})), async {
            let (mut peer, _) = timeout(HANDSHAKE, listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut hello = [0; 36];
            peer.read_exact(&mut hello).await.unwrap();
            assert_eq!(&hello[..4], VERSION);
            peer.write_all(&[0; 64]).await.unwrap();
            closed(&mut peer).await;
        });
        assert_eq!(result.unwrap_err(), OFFLINE);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn only_authenticated_v1_frames_reach_dispatch_and_restart_rotates_key() {
        let (_profile, dir) = storage();
        let dir = dir.as_path();
        let calls = Arc::new(AtomicUsize::new(0));
        let request = json!({"op":"snapshot"});
        let mut previous = None;
        for round in 1..=2 {
            let stop = Arc::new(AtomicBool::new(false));
            let worker_stop = stop.clone();
            let path = dir.to_owned();
            let count = calls.clone();
            let server = tokio::spawn(async move {
                serve(&path, worker_stop, move |request| {
                    count.fetch_add(1, Ordering::Relaxed);
                    request
                })
                .await
            });
            timeout(HANDSHAKE, async {
                while !dir.join(RECORD).exists() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
            let (port, key) = Endpoint::read(dir).unwrap();
            let addr = (Ipv4Addr::LOCALHOST, port);
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(b"TP02").await.unwrap();
            closed(&mut stream).await;

            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(VERSION).await.unwrap();
            stream.write_all(&[0; 32]).await.unwrap();
            stream.read_exact(&mut [0; 64]).await.unwrap();
            stream.write_all(&[0; 32]).await.unwrap();
            closed(&mut stream).await;

            let mut stream = TcpStream::connect(addr).await.unwrap();
            let session = Session::client(&mut stream, key.clone()).await.unwrap();
            session
                .send(&mut stream, b"response", request.clone(), MAX_REQUEST)
                .await
                .unwrap();
            closed(&mut stream).await;
            let mut stream = TcpStream::connect(addr).await.unwrap();
            Session::client(&mut stream, key.clone()).await.unwrap();
            stream.write_u32((MAX_REQUEST + 1) as u32).await.unwrap();
            closed(&mut stream).await;
            if let Some(old) = previous.replace(key) {
                let mut stream = TcpStream::connect(addr).await.unwrap();
                assert!(Session::client(&mut stream, old).await.is_err());
            }

            assert_eq!(call(dir, request.clone()).await.unwrap(), request);
            assert_eq!(calls.load(Ordering::Relaxed), round);
            stop.store(true, Ordering::Release);
            server.await.unwrap().unwrap();
            assert!(!dir.join(RECORD).exists());
            assert_eq!(call(dir, request.clone()).await.unwrap_err(), OFFLINE);
        }
    }
}
