//! Opt-in local runtime diagnostic log for `ime-tip-windows`.
//!
//! Design invariants:
//! - **Off by default**: [`is_enabled`] is a single relaxed atomic load; no background thread or
//!   disk I/O is ever created when disabled (and [`refresh_from_preferences`] runs only off the
//!   keystroke hot path on the IPC worker or activation).
//! - **Privacy-safe (SAFE-001)**: only records structural metadata (UI routing transitions, IPC
//!   connection/capability state, process basename, PID/TID, error codes). Never logs user input,
//!   preedit, candidates, context, clipboard, or committed text.
//! - **Non-blocking & bounded**: callers enqueue via a bounded `sync_channel` using `try_send`
//!   (silently dropping when full) to a dedicated lazy background writer thread, guaranteeing zero
//!   synchronous disk I/O on the TSF UI/main thread.
//! - **Per-PID sharded & size-capped**: writes to `%LOCALAPPDATA%\MaNongIme\logs\tip-diag-<pid>.log`
//!   with 2 MiB single-level rotation to `tip-diag-<pid>.log.1` (4 MiB hard cap per process, zero
//!   cross-process file contention). Sandbox/I/O failures degrade silently so typing is never
//!   impacted.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Win32::System::Threading::GetCurrentThreadId;

pub(crate) const ENV_VAR: &str = "CNIME_DIAG_LOG";
pub(crate) const SENTINEL_FILE: &str = "enable-diag-log";
pub(crate) const TIP_LOG_PREFIX: &str = "tip-diag-";

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const CHANNEL_CAPACITY: usize = 512;
const MAX_THROTTLE_KEYS: usize = 64;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Level {
    Info,
    Warn,
    #[allow(dead_code)]
    Error,
}

impl Level {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

enum WriterCommand {
    Line(String),
    #[cfg(test)]
    Flush(mpsc::SyncSender<()>),
}

struct GlobalWriter {
    tx: SyncSender<WriterCommand>,
    handle: Option<JoinHandle<()>>,
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static ENV_OVERRIDE: OnceLock<bool> = OnceLock::new();
static THROTTLE: OnceLock<Mutex<HashMap<&'static str, (Instant, u64)>>> = OnceLock::new();
static WRITER: OnceLock<Mutex<Option<GlobalWriter>>> = OnceLock::new();

pub(crate) fn tip_log_file_name(pid: u32) -> String {
    format!("{TIP_LOG_PREFIX}{pid}.log")
}

pub(crate) fn tip_log_prev_file_name(pid: u32) -> String {
    format!("{TIP_LOG_PREFIX}{pid}.log.1")
}

fn writer_slot() -> &'static Mutex<Option<GlobalWriter>> {
    WRITER.get_or_init(|| Mutex::new(None))
}

fn parse_env_truthy(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn env_override() -> bool {
    *ENV_OVERRIDE.get_or_init(|| {
        std::env::var(ENV_VAR)
            .ok()
            .is_some_and(|v| parse_env_truthy(&v))
    })
}

fn base_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("MaNongIme"))
}

fn sentinel_present(dir: Option<&Path>) -> bool {
    dir.is_some_and(|d| d.join(SENTINEL_FILE).exists())
}

pub(crate) fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Refreshes the cached enable flag from the loaded preferences cache, environment variable, and
/// optional sentinel file. Must only be called off the keystroke hot path (e.g. IPC worker or
/// activation).
pub(crate) fn refresh_from_preferences() {
    let config_on = ime_preferences_windows::active()
        && ime_preferences_windows::current()
            .preferences
            .privacy
            .diagnostic_log;
    let env_on = env_override();
    let sentinel_on = sentinel_present(base_dir().as_deref());
    ENABLED.store(config_on || env_on || sentinel_on, Ordering::Release);
}

fn ensure_writer() -> Option<SyncSender<WriterCommand>> {
    let mut guard = writer_slot()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(writer) = guard.as_ref() {
        return Some(writer.tx.clone());
    }
    let logs_dir = base_dir()?.join("logs");
    let pid = std::process::id();
    let (tx, handle) = spawn_writer(logs_dir, pid, CHANNEL_CAPACITY, MAX_LOG_BYTES)?;
    *guard = Some(GlobalWriter {
        tx: tx.clone(),
        handle: Some(handle),
    });
    Some(tx)
}

fn spawn_writer(
    logs_dir: PathBuf,
    pid: u32,
    capacity: usize,
    max_bytes: u64,
) -> Option<(SyncSender<WriterCommand>, JoinHandle<()>)> {
    let (tx, rx) = mpsc::sync_channel::<WriterCommand>(capacity);
    let handle = thread::Builder::new()
        .name("cnime-tip-diag-log".to_owned())
        .spawn(move || writer_loop(rx, &logs_dir, pid, max_bytes))
        .ok()?;
    Some((tx, handle))
}

fn writer_loop(rx: mpsc::Receiver<WriterCommand>, logs_dir: &Path, pid: u32, max_bytes: u64) {
    let active_path = logs_dir.join(tip_log_file_name(pid));
    let prev_path = logs_dir.join(tip_log_prev_file_name(pid));
    while let Ok(cmd) = rx.recv() {
        match cmd {
            WriterCommand::Line(line) => {
                let _ = append_line_with_rotation(&active_path, &prev_path, max_bytes, &line);
            }
            #[cfg(test)]
            WriterCommand::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

fn try_enqueue_line(
    sender: &SyncSender<WriterCommand>,
    dropped_counter: &AtomicU64,
    line: String,
) -> bool {
    match sender.try_send(WriterCommand::Line(line)) {
        Ok(()) => true,
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
            dropped_counter.fetch_add(1, Ordering::Relaxed);
            false
        }
    }
}

/// Drains and stops the lazy background writer thread before COM unloads `MaNongImeTip.dll`.
/// No-op when logging was never activated.
pub(crate) fn shutdown() {
    let Some(slot) = WRITER.get() else {
        return;
    };
    let writer = slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(GlobalWriter { tx, handle }) = writer {
        drop(tx);
        if let Some(handle) = handle
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

pub(crate) fn log(level: Level, cat: &str, event: &str, detail: &str) {
    if !is_enabled() {
        return;
    }
    let Some(sender) = ensure_writer() else {
        return;
    };
    let dropped = DROPPED.swap(0, Ordering::AcqRel);
    let line = if dropped > 0 {
        let with_dropped = if detail.is_empty() {
            format!("dropped={dropped}")
        } else {
            format!("dropped={dropped} {detail}")
        };
        format_record(level, cat, event, &with_dropped)
    } else {
        format_record(level, cat, event, detail)
    };
    let _ = try_enqueue_line(&sender, &DROPPED, line);
}

pub(crate) fn log_info(cat: &str, event: &str, detail: &str) {
    log(Level::Info, cat, event, detail);
}

pub(crate) fn log_warn(cat: &str, event: &str, detail: &str) {
    log(Level::Warn, cat, event, detail);
}

/// Logs an event at most once per `min_interval` for the given static `key`, folding suppressed
/// occurrences into `suppressed=N` on the next emitted line.
pub(crate) fn log_throttled(
    key: &'static str,
    min_interval: Duration,
    level: Level,
    cat: &str,
    event: &str,
    detail: &str,
) {
    if !is_enabled() {
        return;
    }
    let now = Instant::now();
    let map = THROTTLE.get_or_init(|| Mutex::new(HashMap::new()));
    let suppressed = {
        let mut guard = map.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((last, count)) = guard.get_mut(key) {
            if now.duration_since(*last) < min_interval {
                *count = count.saturating_add(1);
                return;
            }
            let prev = *count;
            *last = now;
            *count = 0;
            prev
        } else {
            if guard.len() >= MAX_THROTTLE_KEYS {
                guard.clear();
            }
            guard.insert(key, (now, 0));
            0
        }
    };
    if suppressed > 0 {
        let merged = if detail.is_empty() {
            format!("suppressed={suppressed}")
        } else {
            format!("suppressed={suppressed} {detail}")
        };
        log(level, cat, event, &merged);
    } else {
        log(level, cat, event, detail);
    }
}

fn sanitize_single_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

fn format_record(level: Level, cat: &str, event: &str, detail: &str) -> String {
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    // SAFETY: GetCurrentThreadId has no preconditions.
    let tid = unsafe { GetCurrentThreadId() };
    let pid = std::process::id();
    let app = ime_preferences_windows::application_name();
    let detail = sanitize_single_line(detail);
    if detail.is_empty() {
        format!(
            "ts_ms={ts_ms} lvl={} proc=tip app={app} pid={pid} tid={tid} cat={cat} event={event}",
            level.as_str()
        )
    } else {
        format!(
            "ts_ms={ts_ms} lvl={} proc=tip app={app} pid={pid} tid={tid} cat={cat} event={event} {detail}",
            level.as_str()
        )
    }
}

fn append_line_with_rotation(
    path: &Path,
    prev_path: &Path,
    max_bytes: u64,
    line: &str,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut truncate_active = false;
    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= max_bytes
    {
        let _ = fs::remove_file(prev_path);
        if fs::rename(path, prev_path).is_err() {
            // If another handle briefly blocks rotation, truncate in place so disk usage stays capped.
            truncate_active = true;
        }
    }
    let mut options = OpenOptions::new();
    options.create(true);
    if truncate_active {
        options.write(true).truncate(true);
    } else {
        options.append(true);
    }
    let mut file = options.open(path)?;
    writeln!(file, "{line}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "cnime-tip-diag-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn default_is_disabled_and_sanitizes_newlines() {
        assert!(!is_enabled());
        assert_eq!(sanitize_single_line("x\ny\r\nz"), "x y  z");
        assert!(parse_env_truthy("1"));
        assert!(parse_env_truthy("true"));
        assert!(!parse_env_truthy("0"));
        assert!(!parse_env_truthy("false"));
        let pid = std::process::id();
        assert_eq!(tip_log_file_name(pid), format!("tip-diag-{pid}.log"));
        assert_eq!(tip_log_prev_file_name(pid), format!("tip-diag-{pid}.log.1"));
        let record = format_record(Level::Info, "ui", "route_switch", "mode=hosted\ncode=0");
        assert!(record.contains("proc=tip"));
        assert!(record.contains(&format!("pid={pid}")));
        assert!(record.contains("cat=ui event=route_switch mode=hosted code=0"));
        assert!(!record.contains('\n'));
    }

    #[test]
    fn bounded_queue_drops_silently_without_blocking_when_full() {
        let (tx, _rx) = mpsc::sync_channel::<WriterCommand>(2);
        let dropped = AtomicU64::new(0);
        assert!(try_enqueue_line(&tx, &dropped, "line-1".into()));
        assert!(try_enqueue_line(&tx, &dropped, "line-2".into()));
        // Third enqueue on a full channel must return immediately and increment dropped count.
        let start = Instant::now();
        assert!(!try_enqueue_line(&tx, &dropped, "line-3".into()));
        assert!(!try_enqueue_line(&tx, &dropped, "line-4".into()));
        assert!(start.elapsed() < Duration::from_millis(50));
        assert_eq!(dropped.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn async_writer_shards_by_pid_rotates_with_cap_and_degrades_on_io_error() {
        let dir = temp_dir("async-rotate");
        let pid = 42_424;
        let (tx, handle) = spawn_writer(dir.clone(), pid, 16, 24).expect("spawn writer");
        let dropped = AtomicU64::new(0);
        assert!(try_enqueue_line(
            &tx,
            &dropped,
            "a line longer than twenty four bytes".into(),
        ));
        assert!(try_enqueue_line(&tx, &dropped, "next".into()));
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        tx.send(WriterCommand::Flush(done_tx)).unwrap();
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(tx);
        handle.join().unwrap();

        let cur = dir.join(tip_log_file_name(pid));
        let prev = dir.join(tip_log_prev_file_name(pid));
        assert!(cur.exists());
        assert!(prev.exists());
        assert_eq!(
            fs::read_to_string(&prev).unwrap().trim(),
            "a line longer than twenty four bytes"
        );
        assert_eq!(fs::read_to_string(&cur).unwrap().trim(), "next");

        // Unwritable parent (regular file used as directory) must degrade silently without panic.
        let blocker = dir.join("not-a-dir");
        fs::write(&blocker, b"x").unwrap();
        let (bad_tx, bad_handle) = spawn_writer(blocker, pid, 4, 24).expect("spawn bad writer");
        assert!(try_enqueue_line(&bad_tx, &dropped, "ignored".into()));
        drop(bad_tx);
        bad_handle.join().unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tip_log_rotates_at_size_limit() {
        let dir = temp_dir("rotate");
        let pid = std::process::id();
        let cur = dir.join(tip_log_file_name(pid));
        let prev = dir.join(tip_log_prev_file_name(pid));
        append_line_with_rotation(&cur, &prev, 24, "a line longer than twenty four bytes").unwrap();
        assert!(cur.exists());
        assert!(!prev.exists());
        append_line_with_rotation(&cur, &prev, 24, "next").unwrap();
        assert!(prev.exists());
        assert_eq!(fs::read_to_string(&cur).unwrap().trim(), "next");
        let _ = fs::remove_dir_all(&dir);
    }
}
