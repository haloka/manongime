use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ime_p2p_quic::{ClipboardSyncItemV1, ImeClipboardTombstoneGuard, MAX_CLIPBOARD_TEXT_BYTES};

pub const CLIPBOARD_RECENT_TTL: Duration = Duration::from_secs(5 * 60);
pub const CLIPBOARD_ANTI_LOOP_WINDOW: Duration = Duration::from_secs(10);

pub type LocalClipboardCallback = Arc<dyn Fn(ClipboardSyncItemV1) + Send + Sync>;

struct LastRemoteWrite {
    sha384_hex: String,
    platform_seq: u32,
    written_at: Instant,
}

/// Shared pure-Rust state for E2E encrypted clipboard synchronization, TTL expiry, echo suppression,
/// and SAFE-001 sensitive-field CRLF-normalized clipboard tombstoning (`190 §5.1`, `§9.1`).
pub struct ClipboardSyncState {
    enabled: AtomicBool,
    sensitive_active: AtomicBool,
    tombstone_guard: Mutex<ImeClipboardTombstoneGuard>,
    recent: Mutex<Option<(Instant, ClipboardSyncItemV1)>>,
    last_remote: Mutex<VecDeque<LastRemoteWrite>>,
}

impl Default for ClipboardSyncState {
    fn default() -> Self {
        Self::new(false)
    }
}

impl ClipboardSyncState {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            sensitive_active: AtomicBool::new(false),
            tombstone_guard: Mutex::new(ImeClipboardTombstoneGuard::new()),
            recent: Mutex::new(None),
            last_remote: Mutex::new(VecDeque::with_capacity(8)),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.clear_recent_zeroized();
        }
    }

    pub fn set_sensitive_field_active(&self, active: bool) {
        let mut guard = self
            .tombstone_guard
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.set_sensitive_active(active);
        self.sensitive_active.store(active, Ordering::Release);
    }

    #[must_use]
    pub fn is_sensitive_field_active(&self) -> bool {
        self.sensitive_active.load(Ordering::Acquire)
    }

    /// Unconditionally tombstones `utf8_bytes` (raw + CRLF-normalized SHA-384) regardless of
    /// whether `sensitive_active` has already flipped back to `false` (`190 §5.1(2)`).
    pub fn tombstone_sensitive_bytes(&self, utf8_bytes: &[u8]) {
        if utf8_bytes.is_empty() {
            return;
        }
        let is_tombstoned = {
            let mut guard = self
                .tombstone_guard
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.tombstone_sensitive_bytes(utf8_bytes);
            true
        };
        if is_tombstoned {
            let guard = self
                .tombstone_guard
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut slot = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, ref mut item)) = *slot
                && guard.is_tombstoned(item.text.as_bytes())
            {
                item.zeroize_text();
                *slot = None;
            }
        }
    }

    pub fn clear_recent_zeroized(&self) {
        let mut slot = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, ref mut item)) = *slot {
            item.zeroize_text();
        }
        *slot = None;
    }

    /// Records a local clipboard item if sync is enabled and the item is NOT suppressed by
    /// active sensitive mode or a CRLF-normalized tombstone (`190 §5.1(2)`, `§9.1`).
    /// Returns `true` iff recorded and permitted for peer broadcast.
    #[must_use]
    pub fn record_local_item(&self, mut item: ClipboardSyncItemV1) -> bool {
        if !self.is_enabled() {
            item.zeroize_text();
            return false;
        }
        let allowed = {
            let mut guard = self
                .tombstone_guard
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if self.is_sensitive_field_active() {
                guard.tombstone_sensitive_bytes(item.text.as_bytes());
                false
            } else {
                guard.should_sync_clipboard_bytes(item.text.as_bytes())
            }
        };
        if !allowed {
            item.zeroize_text();
            return false;
        }
        let mut slot = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, ref mut old)) = *slot {
            old.zeroize_text();
        }
        *slot = Some((Instant::now(), item));
        true
    }

    pub fn is_recent_duplicate(&self, sha384_hex: &str) -> bool {
        let mut slot = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((ts, ref mut item)) = *slot {
            if ts.elapsed() >= CLIPBOARD_RECENT_TTL {
                item.zeroize_text();
                *slot = None;
                return false;
            }
            return item.sha384_hex.eq_ignore_ascii_case(sha384_hex);
        }
        false
    }

    pub fn matches_recent_hash(&self, sha384_hex: &str) -> bool {
        self.is_recent_duplicate(sha384_hex)
    }

    /// Non-mutating pull query: during sensitive input returns `None` immediately WITHOUT touching
    /// `tombstone_guard` (preventing pre-password clipboard items from being falsely tombstoned).
    pub fn latest_within_ttl(&self, last_seen_sha384_hex: &str) -> Option<ClipboardSyncItemV1> {
        if !self.is_enabled() || self.is_sensitive_field_active() {
            return None;
        }
        let guard = self
            .tombstone_guard
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut slot = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = slot
            .as_ref()
            .is_some_and(|(ts, _)| ts.elapsed() >= CLIPBOARD_RECENT_TTL);
        if expired {
            if let Some((_, ref mut item)) = *slot {
                item.zeroize_text();
            }
            *slot = None;
            return None;
        }
        let (_, item) = slot.as_ref()?;
        if guard.is_tombstoned(item.text.as_bytes()) {
            return None;
        }
        if !last_seen_sha384_hex.trim().is_empty()
            && item
                .sha384_hex
                .eq_ignore_ascii_case(last_seen_sha384_hex.trim())
        {
            return None;
        }
        Some(item.clone())
    }

    pub fn record_remote_written(&self, sha384_hex: String, platform_seq: u32) {
        let mut slot = self
            .last_remote
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.len() >= 8 {
            slot.pop_front();
        }
        slot.push_back(LastRemoteWrite {
            sha384_hex,
            platform_seq,
            written_at: Instant::now(),
        });
    }

    /// Anti-loop check: ignores OS clipboard notifications caused by our own inbound remote write.
    pub fn is_remote_echo(&self, platform_seq: u32, sha384_hex: Option<&str>) -> bool {
        let mut slot = self
            .last_remote
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        slot.retain(|entry| entry.written_at.elapsed() < CLIPBOARD_ANTI_LOOP_WINDOW);
        slot.iter().any(|last| {
            (last.platform_seq != 0 && last.platform_seq == platform_seq)
                || sha384_hex.is_some_and(|hash| last.sha384_hex.eq_ignore_ascii_case(hash))
        })
    }
}

impl Drop for ClipboardSyncState {
    fn drop(&mut self) {
        self.clear_recent_zeroized();
    }
}

/// Platform clipboard read/write adapter (`Win32 Clipboard` on Windows, `NSPasteboard` callback on macOS).
pub trait ClipboardPlatformAdapter: Send + Sync {
    fn write_remote_text(
        &self,
        state: &ClipboardSyncState,
        text: &str,
        sha384_hex: &str,
    ) -> io::Result<()>;

    fn start_watcher(
        &self,
        state: Arc<ClipboardSyncState>,
        device_id_hex: String,
        device_name: String,
        on_local_item: LocalClipboardCallback,
    ) -> io::Result<Option<Box<dyn Send>>>;
}

/// No-op clipboard adapter when platform UI/pasteboard hooks are detached (headless / unit tests).
#[derive(Default)]
pub struct NoopClipboardAdapter;

impl ClipboardPlatformAdapter for NoopClipboardAdapter {
    fn write_remote_text(
        &self,
        state: &ClipboardSyncState,
        text: &str,
        sha384_hex: &str,
    ) -> io::Result<()> {
        if !state.is_enabled() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "clipboard sync disabled",
            ));
        }
        if state.is_sensitive_field_active() {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "busy_retry_later"));
        }
        if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "clipboard text out of bounds",
            ));
        }
        state.record_remote_written(sha384_hex.to_owned(), 0);
        Ok(())
    }

    fn start_watcher(
        &self,
        _state: Arc<ClipboardSyncState>,
        _device_id_hex: String,
        _device_name: String,
        _on_local_item: LocalClipboardCallback,
    ) -> io::Result<Option<Box<dyn Send>>> {
        Ok(None)
    }
}

/// Callback-backed clipboard adapter for macOS (`NSPasteboard` write handler triggered from Swift).
pub struct CallbackClipboardAdapter {
    write_handler: Arc<dyn Fn(&str) -> io::Result<()> + Send + Sync>,
}

impl CallbackClipboardAdapter {
    pub fn new(write_handler: Arc<dyn Fn(&str) -> io::Result<()> + Send + Sync>) -> Self {
        Self { write_handler }
    }
}

impl ClipboardPlatformAdapter for CallbackClipboardAdapter {
    fn write_remote_text(
        &self,
        state: &ClipboardSyncState,
        text: &str,
        sha384_hex: &str,
    ) -> io::Result<()> {
        if !state.is_enabled() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "clipboard sync disabled",
            ));
        }
        if state.is_sensitive_field_active() {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "busy_retry_later"));
        }
        if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "clipboard text out of bounds",
            ));
        }
        (self.write_handler)(text)?;
        state.record_remote_written(sha384_hex.to_owned(), 0);
        Ok(())
    }

    fn start_watcher(
        &self,
        _state: Arc<ClipboardSyncState>,
        _device_id_hex: String,
        _device_name: String,
        _on_local_item: LocalClipboardCallback,
    ) -> io::Result<Option<Box<dyn Send>>> {
        // macOS NSPasteboard changeCount is polled in MaNongImeApp and pushed via push_local_clipboard_text.
        Ok(None)
    }
}
