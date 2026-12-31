//! Opt-in local P2P diagnostic logger for `ime-macos-ffi`.
//!
//! Design invariants:
//! - **Zero `unsafe`**: pure safe Rust using std filesystem primitives.
//! - **Off by default**: when disabled, [`P2pDiagLogger::is_enabled`] is a single relaxed atomic
//!   load and no directory or log file is created.
//! - **Privacy-safe (`SAFE-001`)**: only records redacted structural `cat=p2p` lifecycle metadata
//!   from `ime-p2p-host`. Never logs user plaintext, device tokens, passports, session IDs, or raw
//!   IPs; enforces single-line control-character stripping, 0o700/0o600 Unix permissions, symlink
//!   rejection, and single-level 4 MiB rotation (`runtime-diag.log` -> `runtime-diag.prev.log`).
#![forbid(unsafe_code)]

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use ime_p2p_host::{P2pDiagLevel, P2pDiagLogger};

pub const ENV_VAR: &str = "CNIME_DIAG_LOG";
pub const HOST_LOG_FILE: &str = "runtime-diag.log";
pub const HOST_LOG_PREV_FILE: &str = "runtime-diag.prev.log";
const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_DETAIL_CHARS: usize = 512;

fn parse_env_truthy(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn env_override_enabled() -> bool {
    std::env::var(ENV_VAR)
        .ok()
        .is_some_and(|v| parse_env_truthy(&v))
}

fn level_str(level: P2pDiagLevel) -> &'static str {
    match level {
        P2pDiagLevel::Info => "INFO",
        P2pDiagLevel::Warn => "WARN",
        P2pDiagLevel::Error => "ERROR",
    }
}

fn sanitize_single_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(MAX_DETAIL_CHARS));
    for ch in raw.chars().take(MAX_DETAIL_CHARS) {
        if ch == '\r' || ch == '\n' || ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn reject_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to follow symlink for diagnostic log path",
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn set_private_dir_perms(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if !meta.file_type().is_symlink() && meta.is_dir() {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
}

#[cfg(not(unix))]
fn set_private_dir_perms(_dir: &Path) {}

#[cfg(unix)]
fn open_append_private(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    reject_symlink(path)?;
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(not(unix))]
fn open_append_private(path: &Path) -> io::Result<File> {
    reject_symlink(path)?;
    OpenOptions::new().create(true).append(true).open(path)
}

/// Per-engine opt-in redacted P2P diagnostic sink for macOS (`<data_dir>/logs/runtime-diag.log`).
pub struct MacOsP2pDiagLogger {
    log_dir: Option<PathBuf>,
    config_enabled: AtomicBool,
    env_enabled: bool,
    writer_lock: Mutex<()>,
}

impl MacOsP2pDiagLogger {
    /// Creates a logger bound to `data_dir/logs`. Passing `None` (e.g. `PreviewOnly`) keeps the
    /// logger permanently disabled with zero disk side effects.
    #[must_use]
    pub fn new(data_dir: Option<&Path>, config_enabled: bool) -> Self {
        let log_dir = data_dir.map(|d| d.join("logs"));
        let env_enabled = log_dir.is_some() && env_override_enabled();
        Self {
            log_dir,
            config_enabled: AtomicBool::new(config_enabled),
            env_enabled,
            writer_lock: Mutex::new(()),
        }
    }

    pub fn set_config_enabled(&self, enabled: bool) {
        self.config_enabled.store(enabled, Ordering::Release);
    }

    #[must_use]
    pub fn log_path(&self) -> Option<PathBuf> {
        self.log_dir.as_ref().map(|d| d.join(HOST_LOG_FILE))
    }

    fn append_line(&self, line: &str) -> io::Result<()> {
        let Some(ref dir) = self.log_dir else {
            return Ok(());
        };
        let _guard = self.writer_lock.lock().unwrap_or_else(PoisonError::into_inner);
        reject_symlink(dir)?;
        fs::create_dir_all(dir)?;
        let dir_meta = fs::symlink_metadata(dir)?;
        if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "diagnostic log directory must be a real directory",
            ));
        }
        set_private_dir_perms(dir);

        let current = dir.join(HOST_LOG_FILE);
        reject_symlink(&current)?;
        if let Ok(meta) = fs::symlink_metadata(&current) {
            if meta.len().saturating_add(line.len() as u64 + 1) >= MAX_LOG_BYTES {
                let prev = dir.join(HOST_LOG_PREV_FILE);
                reject_symlink(&prev)?;
                let _ = fs::remove_file(&prev);
                let _ = fs::rename(&current, &prev);
            }
        }

        let mut file = open_append_private(&current)?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        Ok(())
    }
}

impl P2pDiagLogger for MacOsP2pDiagLogger {
    fn is_enabled(&self) -> bool {
        self.log_dir.is_some()
            && (self.config_enabled.load(Ordering::Relaxed) || self.env_enabled)
    }

    fn log_event(&self, level: P2pDiagLevel, event: &'static str, detail: &str) {
        if !self.is_enabled() {
            return;
        }
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        let pid = std::process::id();
        let clean_event = sanitize_single_line(event);
        let clean_detail = sanitize_single_line(detail);
        let line = if clean_detail.is_empty() {
            format!(
                "ts_ms={ts_ms} lvl={} proc=macos-host pid={pid} cat=p2p event={clean_event}",
                level_str(level)
            )
        } else {
            format!(
                "ts_ms={ts_ms} lvl={} proc=macos-host pid={pid} cat=p2p event={clean_event} {clean_detail}",
                level_str(level)
            )
        };
        let _ = self.append_line(&line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cnime-macos-diag-{tag}-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn disabled_logger_creates_no_files_and_enabled_logger_writes_sanitized_p2p_lines() {
        let dir = temp_dir("basic");
        let logger = MacOsP2pDiagLogger::new(Some(&dir), false);
        if !env_override_enabled() {
            assert!(!logger.is_enabled());
            logger.log_event(P2pDiagLevel::Info, "listen_started", "port=41890");
            assert!(
                !dir.join("logs").exists(),
                "disabled logger must not create logs directory"
            );
        }

        logger.set_config_enabled(true);
        assert!(logger.is_enabled());
        logger.log_event(
            P2pDiagLevel::Warn,
            "alpn_protocol_mismatch",
            "local=2\nreason=mismatch",
        );

        let log_file = logger.log_path().unwrap();
        let content = fs::read_to_string(&log_file).unwrap();
        assert!(content.contains("lvl=WARN proc=macos-host"));
        assert!(content.contains("cat=p2p event=alpn_protocol_mismatch local=2 reason=mismatch"));
        assert_eq!(content.lines().count(), 1);

        let preview_logger = MacOsP2pDiagLogger::new(None, true);
        assert!(!preview_logger.is_enabled());

        let _ = fs::remove_dir_all(&dir);
    }
}
