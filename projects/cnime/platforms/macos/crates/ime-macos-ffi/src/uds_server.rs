use std::sync::Arc;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ControlRequest {
    GetSnapshot,
    SaveConfig {
        config_json: String,
    },
    ApplyDataAction {
        action_json: String,
    },
    GetSpeedSummary,
    GetP2pState,
    P2pAction {
        action_json: String,
    },
    SetStatusField {
        field: String,
        value: bool,
        int_value: Option<u8>,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ControlResponse {
    pub ok: bool,
    pub payload_json: String,
    pub error: Option<String>,
}

impl ControlResponse {
    pub fn success(payload_json: String) -> Self {
        Self {
            ok: true,
            payload_json,
            error: None,
        }
    }

    pub fn failure(err: impl ToString) -> Self {
        Self {
            ok: false,
            payload_json: "{}".to_owned(),
            error: Some(err.to_string()),
        }
    }
}

/// Dispatcher implemented by `MacImeEngine` so UDS requests and unit tests share one JSON contract.
pub trait ControlDispatcher: Send + Sync {
    fn handle_control(&self, req: ControlRequest) -> ControlResponse;
}

pub fn dispatch_control_line(dispatcher: &dyn ControlDispatcher, line: &str) -> String {
    let resp = match serde_json::from_str::<ControlRequest>(line.trim()) {
        Ok(req) => dispatcher.handle_control(req),
        Err(err) => ControlResponse::failure(format!("invalid control request JSON: {err}")),
    };
    serde_json::to_string(&resp).unwrap_or_else(|_| {
        r#"{"ok":false,"payload_json":"{}","error":"response serialize error"}"#.to_owned()
    })
}

#[cfg(unix)]
pub struct UdsControlServer {
    socket_path: std::path::PathBuf,
    stop: Arc<std::sync::atomic::AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
fn peer_uid_matches(stream: &std::os::unix::net::UnixStream, self_uid: libc::uid_t) -> bool {
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "ios"
    ))]
    {
        use std::os::fd::AsRawFd;
        let mut peer_uid: libc::uid_t = u32::MAX;
        let mut peer_gid: libc::gid_t = u32::MAX;
        // SAFETY: `getpeereid` writes two integer stack locals for a connected AF_UNIX fd.
        let rc = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut peer_uid, &mut peer_gid) };
        rc == 0 && peer_uid == self_uid
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `getsockopt(SO_PEERCRED)` writes `ucred` sized by `len`.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast(),
                &mut len,
            )
        };
        rc == 0 && cred.uid == self_uid
    }
    #[cfg(not(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "ios",
        target_os = "linux"
    )))]
    {
        let _ = (stream, self_uid);
        false
    }
}

#[cfg(unix)]
impl UdsControlServer {
    pub fn start(
        socket_path: std::path::PathBuf,
        dispatcher: Arc<dyn ControlDispatcher>,
    ) -> std::io::Result<Self> {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        if let Some(parent) = socket_path.parent() {
            std::fs::create_dir_all(parent)?;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let _ = std::fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)?;
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let sock_bg = socket_path.clone();

        let join = std::thread::Builder::new()
            .name("cnime-macos-uds".to_owned())
            .spawn(move || {
                // SAFETY: `libc::geteuid()` is always safe to call.
                let self_uid = unsafe { libc::geteuid() };
                while !stop_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            if !peer_uid_matches(&stream, self_uid) {
                                continue;
                            }
                            // BSD/macOS inherits O_NONBLOCK from the listening socket; restore blocking I/O.
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                            let reader_stream = match stream.try_clone() {
                                Ok(s) => s,
                                Err(_) => continue,
                            };
                            let mut reader = BufReader::new(reader_stream.take(4 * 1024 * 1024));
                            let mut line = String::new();
                            if reader.read_line(&mut line).is_ok() && !line.is_empty() {
                                let reply = dispatch_control_line(dispatcher.as_ref(), &line);
                                let _ = stream.write_all(reply.as_bytes());
                                let _ = stream.write_all(b"\n");
                                let _ = stream.flush();
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(40));
                        }
                        Err(_) => {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
                let _ = std::fs::remove_file(sock_bg);
            })?;

        Ok(Self {
            socket_path,
            stop,
            join: Some(join),
        })
    }

    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket_path
    }
}

#[cfg(unix)]
impl Drop for UdsControlServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(not(unix))]
pub struct UdsControlServer;

#[cfg(not(unix))]
impl UdsControlServer {
    pub fn start(
        _socket_path: std::path::PathBuf,
        _dispatcher: Arc<dyn ControlDispatcher>,
    ) -> std::io::Result<Self> {
        Ok(Self)
    }
}
