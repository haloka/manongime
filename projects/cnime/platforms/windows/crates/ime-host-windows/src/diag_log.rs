//! Opt-in local runtime diagnostic log for `ime-host-windows`.
//!
//! Design invariants:
//! - **Off by default**: when disabled, [`is_enabled`] is a single relaxed atomic load and no
//!   background thread or log file is created.
//! - **Privacy-safe (SAFE-001)**: callers must only log structural metadata (skin IDs, RGB values,
//!   DPI, HWNDs, PIDs, error codes, enum states). Never log user pinyin, candidate text, committed
//!   text, or clipboard contents.
//! - **Non-blocking & bounded**: writes go through a bounded channel to a dedicated writer thread
//!   with single-level size rotation (`runtime-diag.log` -> `runtime-diag.prev.log`, 4 MiB each).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::System::Threading::GetCurrentThreadId;

pub(crate) const ENV_VAR: &str = "CNIME_DIAG_LOG";
pub(crate) const SENTINEL_FILE: &str = "enable-diag-log";
pub(crate) const HOST_LOG_FILE: &str = "runtime-diag.log";
pub(crate) const HOST_LOG_PREV_FILE: &str = "runtime-diag.prev.log";
pub(crate) const TIP_LOG_FILE: &str = "tip-diag.log";

const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;
const CHANNEL_CAPACITY: usize = 512;
const MAX_SUMMARY_READ_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Level {
    Info,
    Warn,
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
    Flush(mpsc::SyncSender<()>),
}

static ENABLED: AtomicBool = AtomicBool::new(false);
static CONFIG_ENABLED: AtomicBool = AtomicBool::new(false);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static ENV_OVERRIDE: OnceLock<bool> = OnceLock::new();
static DATA_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
static WRITER: OnceLock<Mutex<Option<SyncSender<WriterCommand>>>> = OnceLock::new();

fn data_dir_slot() -> &'static Mutex<Option<PathBuf>> {
    DATA_DIR.get_or_init(|| Mutex::new(None))
}

fn writer_slot() -> &'static Mutex<Option<SyncSender<WriterCommand>>> {
    WRITER.get_or_init(|| Mutex::new(None))
}

fn parse_env_truthy(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

pub(crate) fn env_override() -> bool {
    *ENV_OVERRIDE.get_or_init(|| {
        std::env::var(ENV_VAR)
            .ok()
            .is_some_and(|v| parse_env_truthy(&v))
    })
}

fn default_data_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("MaNongIme"))
}

pub(crate) fn resolved_data_dir() -> Option<PathBuf> {
    let stored = data_dir_slot()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    stored.or_else(default_data_dir)
}

pub(crate) fn log_dir() -> Option<PathBuf> {
    resolved_data_dir().map(|dir| dir.join("logs"))
}

pub(crate) fn log_dir_for(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

fn sentinel_present(data_dir: Option<&Path>) -> bool {
    data_dir.is_some_and(|dir| dir.join(SENTINEL_FILE).exists())
}

pub(crate) fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

pub(crate) fn init(data_dir: Option<&Path>, config_enabled: bool) {
    if let Some(dir) = data_dir {
        *data_dir_slot()
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(dir.to_path_buf());
    }
    CONFIG_ENABLED.store(config_enabled, Ordering::Release);
    recompute_enabled(false);
}

pub(crate) fn set_config_enabled(config_enabled: bool) {
    CONFIG_ENABLED.store(config_enabled, Ordering::Release);
    recompute_enabled(true);
}

pub(crate) fn refresh_override() {
    recompute_enabled(true);
}

fn recompute_enabled(log_transition: bool) {
    let dir = resolved_data_dir();
    let config_on = CONFIG_ENABLED.load(Ordering::Acquire);
    let env_on = env_override();
    let sentinel_on = sentinel_present(dir.as_deref());
    let next = config_on || env_on || sentinel_on;
    let prev = ENABLED.swap(next, Ordering::AcqRel);
    if log_transition && !prev && next {
        emit_line(
            Level::Info,
            "lifecycle",
            "diag_log_enabled",
            &format!(
                "config={config_on} env={env_on} sentinel={sentinel_on} log_dir={}",
                log_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "none".into())
            ),
        );
    } else if log_transition && prev && !next {
        // Emit one final marker line before going quiet.
        emit_line(
            Level::Info,
            "lifecycle",
            "diag_log_disabled",
            &format!("dropped={}", DROPPED.load(Ordering::Relaxed)),
        );
    }
}

pub(crate) fn log(level: Level, cat: &str, event: &str, detail: &str) {
    if !is_enabled() {
        return;
    }
    emit_line(level, cat, event, detail);
}

pub(crate) fn log_info(cat: &str, event: &str, detail: &str) {
    log(Level::Info, cat, event, detail);
}

pub(crate) fn log_warn(cat: &str, event: &str, detail: &str) {
    log(Level::Warn, cat, event, detail);
}

pub(crate) fn log_error(cat: &str, event: &str, detail: &str) {
    log(Level::Error, cat, event, detail);
}

fn sanitize_single_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

fn format_record(proc_tag: &str, level: Level, cat: &str, event: &str, detail: &str) -> String {
    let ts_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    // SAFETY: GetCurrentThreadId has no preconditions.
    let tid = unsafe { GetCurrentThreadId() };
    let pid = std::process::id();
    let detail = sanitize_single_line(detail);
    if detail.is_empty() {
        format!(
            "ts_ms={ts_ms} lvl={} proc={proc_tag} pid={pid} tid={tid} cat={cat} event={event}",
            level.as_str()
        )
    } else {
        format!(
            "ts_ms={ts_ms} lvl={} proc={proc_tag} pid={pid} tid={tid} cat={cat} event={event} {detail}",
            level.as_str()
        )
    }
}

fn emit_line(level: Level, cat: &str, event: &str, detail: &str) {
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
        format_record("host", level, cat, event, &with_dropped)
    } else {
        format_record("host", level, cat, event, detail)
    };
    match sender.try_send(WriterCommand::Line(line)) {
        Ok(()) => {}
        Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
}

fn ensure_writer() -> Option<SyncSender<WriterCommand>> {
    let mut guard = writer_slot()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if let Some(sender) = guard.as_ref() {
        return Some(sender.clone());
    }
    let (tx, rx) = mpsc::sync_channel::<WriterCommand>(CHANNEL_CAPACITY);
    let spawn = thread::Builder::new()
        .name("cnime-host-diag-log".to_owned())
        .spawn(move || writer_loop(rx));
    if spawn.is_err() {
        return None;
    }
    *guard = Some(tx.clone());
    Some(tx)
}

fn writer_loop(rx: mpsc::Receiver<WriterCommand>) {
    while let Ok(cmd) = rx.recv() {
        match cmd {
            WriterCommand::Line(line) => {
                if let Some(dir) = log_dir() {
                    let _ = append_line_with_rotation(
                        &dir.join(HOST_LOG_FILE),
                        &dir.join(HOST_LOG_PREV_FILE),
                        MAX_LOG_BYTES,
                        &line,
                    );
                }
            }
            WriterCommand::Flush(done) => {
                let _ = done.send(());
            }
        }
    }
}

pub(crate) fn flush() {
    let sender = writer_slot()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    if let Some(tx) = sender {
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        if tx.send(WriterCommand::Flush(done_tx)).is_ok() {
            let _ = done_rx.recv();
        }
    }
}

/// Synchronous direct write for the supervisor process (which does not run the host UI/IPC runtime).
/// Checks `CNIME_DIAG_LOG`, the sentinel file, or `input-config.json` before writing.
pub(crate) fn write_supervisor_event(
    data_dir: Option<&Path>,
    level: Level,
    event: &str,
    detail: &str,
) {
    let dir = data_dir
        .map(Path::to_path_buf)
        .or_else(default_data_dir);
    let Some(dir) = dir else {
        return;
    };
    let enabled = env_override()
        || sentinel_present(Some(&dir))
        || ime_preferences_windows::read_tolerant(&dir.join("input-config.json"))
            .is_ok_and(|cfg| cfg.preferences.privacy.diagnostic_log);
    if !enabled {
        return;
    }
    let line = format_record("supervisor", level, "lifecycle", event, detail);
    let logs = dir.join("logs");
    let _ = append_line_with_rotation(
        &logs.join(HOST_LOG_FILE),
        &logs.join(HOST_LOG_PREV_FILE),
        MAX_LOG_BYTES,
        &line,
    );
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
    if let Ok(meta) = fs::metadata(path)
        && meta.len() >= max_bytes
    {
        let _ = fs::remove_file(prev_path);
        let _ = fs::rename(path, prev_path);
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{line}")
}

/// Reads the last `max_lines` lines from a log file, scanning at most `MAX_SUMMARY_READ_BYTES` from
/// the end so exporting a diagnostic summary stays fast and bounded.
fn read_tail_lines(path: &Path, max_lines: usize) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    if len == 0 {
        return Vec::new();
    }
    let start = len.saturating_sub(MAX_SUMMARY_READ_BYTES);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    // If we seeked into the middle of a line, drop the partial leading fragment.
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    let keep = lines.len().saturating_sub(max_lines);
    lines[keep..].iter().map(|s| (*s).to_owned()).collect()
}

/// Returns up to `max_files` most recently modified TIP diagnostic logs (`tip-diag-<pid>.log` and
/// legacy `tip-diag.log`), newest first.
fn recent_tip_log_files(logs_dir: &Path, max_files: usize) -> Vec<PathBuf> {
    let mut found: Vec<(SystemTime, PathBuf)> = Vec::new();
    if let Ok(entries) = fs::read_dir(logs_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let is_sharded = name.starts_with("tip-diag-") && name.ends_with(".log");
            let is_legacy = name == TIP_LOG_FILE;
            if (is_sharded || is_legacy) && path.is_file() {
                let modified = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .unwrap_or(UNIX_EPOCH);
                found.push((modified, path));
            }
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    found.into_iter().take(max_files).map(|(_, p)| p).collect()
}

/// Returns a bounded summary block of recent host + TIP diagnostic log lines for "导出诊断摘要".
pub(crate) fn recent_logs_for_summary(data_dir: &Path, max_lines_per_file: usize) -> String {
    flush();
    let logs = log_dir_for(data_dir);
    let host_lines = read_tail_lines(&logs.join(HOST_LOG_FILE), max_lines_per_file);
    let tip_files = recent_tip_log_files(&logs, 4);
    let mut out = String::new();
    out.push_str(&format!("日志目录：{}\n", logs.display()));
    out.push_str(&format!("当前诊断日志状态：{}\n", if is_enabled() { "已开启" } else { "已关闭" }));
    if !host_lines.is_empty() {
        out.push_str("\n--- 最近宿主诊断日志 (runtime-diag.log) ---\n");
        for line in host_lines {
            out.push_str(&line);
            out.push('\n');
        }
    }
    for tip_path in tip_files {
        let tip_lines = read_tail_lines(&tip_path, max_lines_per_file);
        if !tip_lines.is_empty() {
            let name = tip_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(TIP_LOG_FILE);
            out.push_str(&format!("\n--- 最近应用侧诊断日志 ({name}) ---\n"));
            for line in tip_lines {
                out.push_str(&line);
                out.push('\n');
            }
        }
    }
    out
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
            "cnime-host-diag-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parse_env_truthy_accepts_expected_values_and_rejects_others() {
        for v in ["1", "true", "TRUE", " yes ", "On"] {
            assert!(parse_env_truthy(v), "expected truthy for {v:?}");
        }
        for v in ["", "0", "false", "no", "off", "random"] {
            assert!(!parse_env_truthy(v), "expected falsy for {v:?}");
        }
    }

    #[test]
    fn sanitize_single_line_strips_newlines() {
        assert_eq!(sanitize_single_line("a=1\nb=2\r\nc=3"), "a=1 b=2  c=3");
    }

    #[test]
    fn append_line_with_rotation_rotates_when_exceeding_limit() {
        let dir = temp_dir("rotate");
        let cur = dir.join(HOST_LOG_FILE);
        let prev = dir.join(HOST_LOG_PREV_FILE);
        append_line_with_rotation(&cur, &prev, 32, "first line that exceeds 32 bytes easily!")
            .unwrap();
        assert!(cur.exists());
        assert!(!prev.exists());

        append_line_with_rotation(&cur, &prev, 32, "second line").unwrap();
        assert!(prev.exists());
        assert_eq!(
            fs::read_to_string(&prev).unwrap().trim(),
            "first line that exceeds 32 bytes easily!"
        );
        assert_eq!(fs::read_to_string(&cur).unwrap().trim(), "second line");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_tail_lines_returns_newest_lines_only() {
        let dir = temp_dir("tail");
        let cur = dir.join(HOST_LOG_FILE);
        let mut content = String::new();
        for i in 1..=20 {
            content.push_str(&format!("line-{i}\n"));
        }
        fs::write(&cur, content).unwrap();
        let tail = read_tail_lines(&cur, 3);
        assert_eq!(tail, vec!["line-18", "line-19", "line-20"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sentinel_file_detection_works() {
        let dir = temp_dir("sentinel");
        assert!(!sentinel_present(Some(&dir)));
        fs::write(dir.join(SENTINEL_FILE), b"").unwrap();
        assert!(sentinel_present(Some(&dir)));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recent_logs_for_summary_collects_pid_sharded_tip_logs() {
        let dir = temp_dir("tip-shards");
        let logs = log_dir_for(&dir);
        fs::create_dir_all(&logs).unwrap();
        fs::write(logs.join("tip-diag-1234.log"), "ts_ms=1 lvl=INFO proc=tip pid=1234 cat=ui event=ok\n").unwrap();
        fs::write(logs.join("tip-diag-1234.log.1"), "old-backup-ignored\n").unwrap();
        let files = recent_tip_log_files(&logs, 4);
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_name().and_then(|n| n.to_str()), Some("tip-diag-1234.log"));
        let summary = recent_logs_for_summary(&dir, 5);
        assert!(summary.contains("tip-diag-1234.log"));
        assert!(summary.contains("event=ok"));
        let _ = fs::remove_dir_all(&dir);
    }
}
