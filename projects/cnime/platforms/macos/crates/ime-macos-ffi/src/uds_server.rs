use std::sync::Weak;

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
struct OwnedFd(std::os::fd::RawFd);

#[cfg(unix)]
impl Drop for OwnedFd {
    fn drop(&mut self) {
        if self.0 >= 0 {
            // SAFETY: `OwnedFd` exclusively owns this open file descriptor.
            unsafe {
                libc::close(self.0);
            }
        }
    }
}

#[cfg(unix)]
fn create_wake_pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1_i32; 2];
    // SAFETY: `fds` is a valid 2-int array passed to POSIX `pipe`.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let read_fd = OwnedFd(fds[0]);
    let write_fd = OwnedFd(fds[1]);
    for fd in [read_fd.0, write_fd.0] {
        // SAFETY: `fd` is a valid open descriptor from `pipe`.
        unsafe {
            let cur_fd = libc::fcntl(fd, libc::F_GETFD);
            if cur_fd >= 0 {
                libc::fcntl(fd, libc::F_SETFD, cur_fd | libc::FD_CLOEXEC);
            }
            let cur_fl = libc::fcntl(fd, libc::F_GETFL);
            if cur_fl >= 0 {
                libc::fcntl(fd, libc::F_SETFL, cur_fl | libc::O_NONBLOCK);
            }
        }
    }
    Ok((read_fd, write_fd))
}

#[cfg(unix)]
pub struct UdsControlServer {
    socket_path: std::path::PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    wake_write: OwnedFd,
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
        dispatcher: Weak<dyn ControlDispatcher>,
    ) -> std::io::Result<Self> {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
        use std::os::unix::net::UnixListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        // SAFETY: `libc::geteuid()` is always safe to call.
        let self_uid = unsafe { libc::geteuid() };
        if let Some(parent) = socket_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
            let parent_meta = std::fs::symlink_metadata(parent)?;
            if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "control socket parent must be a real directory",
                ));
            }
            if parent_meta.uid() != self_uid {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "control socket parent directory not owned by current user",
                ));
            }
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
        match std::fs::symlink_metadata(&socket_path) {
            Ok(meta) => {
                if meta.uid() != self_uid || !meta.file_type().is_socket() {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "refusing to remove non-socket or foreign control socket path",
                    ));
                }
                std::fs::remove_file(&socket_path)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let listener = UnixListener::bind(&socket_path)?;
        std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;

        let (wake_read, wake_write) = create_wake_pipe()?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let sock_bg = socket_path.clone();

        let join = std::thread::Builder::new()
            .name("cnime-macos-uds".to_owned())
            .spawn(move || {
                'outer: while !stop_bg.load(Ordering::Acquire) {
                    let mut pfds = [
                        libc::pollfd {
                            fd: listener.as_raw_fd(),
                            events: libc::POLLIN,
                            revents: 0,
                        },
                        libc::pollfd {
                            fd: wake_read.0,
                            events: libc::POLLIN,
                            revents: 0,
                        },
                    ];
                    // SAFETY: `pfds` contains two valid open fds (`listener` and `wake_read`) for this call.
                    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
                    if rc < 0 {
                        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                            continue;
                        }
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    if (pfds[1].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0
                        || stop_bg.load(Ordering::Acquire)
                    {
                        break;
                    }
                    if (pfds[0].revents & libc::POLLIN) == 0 {
                        continue;
                    }
                    loop {
                        if stop_bg.load(Ordering::Acquire) {
                            break 'outer;
                        }
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                let Some(disp) = dispatcher.upgrade() else {
                                    break 'outer;
                                };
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
                                    let reply = dispatch_control_line(disp.as_ref(), &line);
                                    let _ = stream.write_all(reply.as_bytes());
                                    let _ = stream.write_all(b"\n");
                                    let _ = stream.flush();
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => {
                                std::thread::sleep(Duration::from_millis(50));
                                break;
                            }
                        }
                    }
                }
                let _ = std::fs::remove_file(sock_bg);
            })?;

        Ok(Self {
            socket_path,
            stop,
            wake_write,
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
        let byte: u8 = 1;
        // SAFETY: `wake_write.0` is an open non-blocking pipe write fd owned by `self`.
        unsafe {
            libc::write(self.wake_write.0, (&raw const byte).cast(), 1);
        }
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
        _dispatcher: Weak<dyn ControlDispatcher>,
    ) -> std::io::Result<Self> {
        Ok(Self)
    }
}
