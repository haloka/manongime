//! Lightweight Win32 `HWND_MESSAGE` clipboard watcher for opt-in E2E encrypted clipboard sync.
//!
//! Security & privacy invariants (spec `05-next-features-design.md` §2):
//! - Never writes any clipboard plaintext to disk; RAM-only recent cache expires after 5 minutes
//!   and is explicitly zeroized on expiry, disable, or stop.
//! - Checks all 4 Windows sensitive-content exclusion formats before reading `CF_UNICODETEXT`:
//!   `ExcludeClipboardContentFromMonitorProcessing`, `CanIncludeInClipboardHistory`,
//!   `CanUploadToCloudClipboard`, and `Clipboard Viewer Ignore`.
//! - Hard-caps synced UTF-8 text at `MAX_CLIPBOARD_TEXT_BYTES` (`64 KiB`).
//! - Prevents ping-pong loops via `(win32_seq, sha384_hex, 2s window)` recorded before releasing
//!   the clipboard lock on inbound writes from a paired phone.

use std::io;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ime_p2p_quic::{
    CLIPBOARD_RECENT_TTL, ClipboardSyncItemV1, MAX_CLIPBOARD_TEXT_BYTES, encode_hex, sha384_bytes,
};
use windows::Win32::Foundation::{
    GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    GetClipboardSequenceNumber, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWLP_USERDATA, GetMessageW, HWND_MESSAGE, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    SetWindowLongPtrW, TranslateMessage, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY, WM_NCCREATE,
    WM_NCDESTROY, WNDCLASSW, WINDOW_EX_STYLE, WINDOW_STYLE, GetWindowLongPtrW,
};
use windows::core::{PCWSTR, w};

const CF_UNICODETEXT_ID: u32 = 13;
const CLIPBOARD_ANTI_LOOP_WINDOW: Duration = Duration::from_secs(2);
const WATCHER_CLASS: PCWSTR = w!("MaNongIme.ClipboardWatcher.v1");

static WATCHER_CLASS_ONCE: Once = Once::new();
static NEXT_CLIP_ITEM_SEQ: AtomicU64 = AtomicU64::new(1);

pub(crate) type LocalClipboardCallback = Arc<dyn Fn(ClipboardSyncItemV1) + Send + Sync>;

struct LastRemoteWrite {
    sha384_hex: String,
    win32_seq: u32,
    written_at: Instant,
}

/// Shared clipboard sync runtime state owned by `HostBridgeContext` (RAM-only, zero disk I/O).
pub(crate) struct ClipboardSyncState {
    enabled: AtomicBool,
    recent: Mutex<Option<(Instant, ClipboardSyncItemV1)>>,
    last_remote: Mutex<Option<LastRemoteWrite>>,
}

impl Default for ClipboardSyncState {
    fn default() -> Self {
        Self::new(false)
    }
}

impl ClipboardSyncState {
    pub(crate) fn new(enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(enabled),
            recent: Mutex::new(None),
            last_remote: Mutex::new(None),
        }
    }

    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.clear_recent_zeroized();
        }
    }

    pub(crate) fn clear_recent_zeroized(&self) {
        let mut slot = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, ref mut item)) = *slot {
            item.zeroize_text();
        }
        *slot = None;
    }

    pub(crate) fn record_local_item(&self, item: ClipboardSyncItemV1) {
        if !self.is_enabled() {
            return;
        }
        let mut slot = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, ref mut prev)) = *slot {
            prev.zeroize_text();
        }
        *slot = Some((Instant::now(), item));
    }

    /// Returns true if `sha384_hex` matches the non-expired local item already cached.
    pub(crate) fn matches_recent_hash(&self, sha384_hex: &str) -> bool {
        let mut slot = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((recorded_at, ref mut item)) = *slot {
            if recorded_at.elapsed() >= CLIPBOARD_RECENT_TTL {
                item.zeroize_text();
                *slot = None;
                return false;
            }
            return item.sha384_hex.eq_ignore_ascii_case(sha384_hex);
        }
        false
    }

    /// Returns the cached item for `sync.clipboard.latest.v1` cold-wake pull if enabled, within
    /// the 5-minute TTL, and different from `last_seen_sha384_hex`.
    pub(crate) fn latest_within_ttl(
        &self,
        last_seen_sha384_hex: &str,
    ) -> Option<ClipboardSyncItemV1> {
        if !self.is_enabled() {
            return None;
        }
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
        if !last_seen_sha384_hex.trim().is_empty()
            && item
                .sha384_hex
                .eq_ignore_ascii_case(last_seen_sha384_hex.trim())
        {
            return None;
        }
        Some(item.clone())
    }

    pub(crate) fn record_remote_written(&self, sha384_hex: String, win32_seq: u32) {
        let mut slot = self
            .last_remote
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(LastRemoteWrite {
            sha384_hex,
            win32_seq,
            written_at: Instant::now(),
        });
    }

    /// Anti-loop check: ignores `WM_CLIPBOARDUPDATE` caused by our own inbound remote write.
    pub(crate) fn is_remote_echo(&self, seq: u32, sha384_hex: Option<&str>) -> bool {
        let slot = self
            .last_remote
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(last) = slot.as_ref() else {
            return false;
        };
        if last.win32_seq != 0 && last.win32_seq == seq {
            return true;
        }
        if last.written_at.elapsed() < CLIPBOARD_ANTI_LOOP_WINDOW {
            if let Some(hash) = sha384_hex {
                if last.sha384_hex.eq_ignore_ascii_case(hash) {
                    return true;
                }
            }
        }
        false
    }

    /// Writes remote UTF-8 text into the Windows clipboard and records `(sha384, seq)` before
    /// closing the clipboard lock so our own `WM_CLIPBOARDUPDATE` is guaranteed to be ignored.
    pub(crate) fn write_remote_text_to_windows_clipboard(
        &self,
        text: &str,
        sha384_hex: &str,
    ) -> io::Result<()> {
        if !self.is_enabled() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "clipboard sync disabled",
            ));
        }
        if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "clipboard text out of bounds",
            ));
        }
        let utf16: Vec<u16> = text.encode_utf16().chain([0]).collect();
        let utf16_bytes: &[u8] =
            unsafe { std::slice::from_raw_parts(utf16.as_ptr().cast::<u8>(), utf16.len() * 2) };

        let mut opened = false;
        for attempt in 0..5 {
            if unsafe { OpenClipboard(None) }.is_ok() {
                opened = true;
                break;
            }
            if attempt < 4 {
                thread::sleep(Duration::from_millis(12));
            }
        }
        if !opened {
            return Err(io::Error::other("OpenClipboard busy"));
        }

        let write_res = (|| -> io::Result<()> {
            unsafe { EmptyClipboard() }.map_err(io::Error::other)?;
            let mem = unsafe { GlobalAlloc(GMEM_MOVEABLE, utf16_bytes.len()) }
                .map_err(io::Error::other)?;
            let dst = unsafe { GlobalLock(mem) } as *mut u8;
            if dst.is_null() {
                let _ = unsafe { GlobalFree(Some(mem)) };
                return Err(io::Error::other("GlobalLock failed"));
            }
            unsafe {
                ptr::copy_nonoverlapping(utf16_bytes.as_ptr(), dst, utf16_bytes.len());
                let _ = GlobalUnlock(mem);
            }
            let handle = HANDLE(mem.0);
            if unsafe { SetClipboardData(CF_UNICODETEXT_ID, Some(handle)) }.is_err() {
                let _ = unsafe { GlobalFree(Some(HGLOBAL(handle.0))) };
                return Err(io::Error::other("SetClipboardData CF_UNICODETEXT failed"));
            }
            let seq = unsafe { GetClipboardSequenceNumber() };
            self.record_remote_written(sha384_hex.to_owned(), seq);
            Ok(())
        })();
        let _ = unsafe { CloseClipboard() };
        // Also refresh seq immediately after CloseClipboard in case the OS increments on close.
        if write_res.is_ok() {
            let post_seq = unsafe { GetClipboardSequenceNumber() };
            self.record_remote_written(sha384_hex.to_owned(), post_seq);
        }
        write_res
    }
}

impl Drop for ClipboardSyncState {
    fn drop(&mut self) {
        self.clear_recent_zeroized();
    }
}

/// Pure exclusion decision over the 4 standard Windows sensitive clipboard formats:
/// - `ExcludeClipboardContentFromMonitorProcessing`: presence excludes
/// - `Clipboard Viewer Ignore`: presence excludes (KeePass, legacy password managers)
/// - `CanIncludeInClipboardHistory`: DWORD == 0 excludes
/// - `CanUploadToCloudClipboard`: DWORD == 0 excludes
#[must_use]
pub(crate) fn should_exclude_clipboard_formats(
    has_exclude_monitor: bool,
    has_viewer_ignore: bool,
    can_include_history: Option<u32>,
    can_upload_cloud: Option<u32>,
) -> bool {
    has_exclude_monitor
        || has_viewer_ignore
        || can_include_history == Some(0)
        || can_upload_cloud == Some(0)
}

struct WatcherFormats {
    exclude_monitor: u32,
    can_include_history: u32,
    can_upload_cloud: u32,
    viewer_ignore: u32,
}

impl WatcherFormats {
    fn register() -> Self {
        unsafe {
            Self {
                exclude_monitor: RegisterClipboardFormatW(w!(
                    "ExcludeClipboardContentFromMonitorProcessing"
                )),
                can_include_history: RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory")),
                can_upload_cloud: RegisterClipboardFormatW(w!("CanUploadToCloudClipboard")),
                viewer_ignore: RegisterClipboardFormatW(w!("Clipboard Viewer Ignore")),
            }
        }
    }
}

unsafe fn read_clipboard_dword(format: u32) -> Option<u32> {
    if format == 0 || unsafe { IsClipboardFormatAvailable(format) }.is_err() {
        return None;
    }
    let handle = unsafe { GetClipboardData(format) }.ok()?;
    let size = unsafe { GlobalSize(HGLOBAL(handle.0)) };
    if size < 4 {
        return None;
    }
    let ptr_src = unsafe { GlobalLock(HGLOBAL(handle.0)) } as *const u8;
    if ptr_src.is_null() {
        return None;
    }
    let mut bytes = [0_u8; 4];
    unsafe {
        ptr::copy_nonoverlapping(ptr_src, bytes.as_mut_ptr(), 4);
        let _ = GlobalUnlock(HGLOBAL(handle.0));
    }
    Some(u32::from_le_bytes(bytes))
}

unsafe fn read_clipboard_text_if_allowed(hwnd: HWND, formats: &WatcherFormats) -> Option<String> {
    let mut opened = false;
    for attempt in 0..3 {
        if unsafe { OpenClipboard(Some(hwnd)) }.is_ok() {
            opened = true;
            break;
        }
        if attempt < 2 {
            thread::sleep(Duration::from_millis(10));
        }
    }
    if !opened {
        return None;
    }
    let result = (|| -> Option<String> {
        let has_exclude_monitor = formats.exclude_monitor != 0
            && unsafe { IsClipboardFormatAvailable(formats.exclude_monitor) }.is_ok();
        let has_viewer_ignore = formats.viewer_ignore != 0
            && unsafe { IsClipboardFormatAvailable(formats.viewer_ignore) }.is_ok();
        let can_include_history = unsafe { read_clipboard_dword(formats.can_include_history) };
        let can_upload_cloud = unsafe { read_clipboard_dword(formats.can_upload_cloud) };
        if should_exclude_clipboard_formats(
            has_exclude_monitor,
            has_viewer_ignore,
            can_include_history,
            can_upload_cloud,
        ) {
            return None;
        }
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT_ID) }.is_err() {
            return None;
        }
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT_ID) }.ok()?;
        let size_bytes = unsafe { GlobalSize(HGLOBAL(handle.0)) };
        // UTF-16 can encode at most 3 UTF-8 bytes per BMP code unit; reject huge buffers early.
        if size_bytes < 2 || size_bytes > (MAX_CLIPBOARD_TEXT_BYTES * 2 + 16) {
            return None;
        }
        let max_u16 = size_bytes / 2;
        let ptr_src = unsafe { GlobalLock(HGLOBAL(handle.0)) } as *const u16;
        if ptr_src.is_null() {
            return None;
        }
        let mut len = 0_usize;
        unsafe {
            while len < max_u16 && *ptr_src.add(len) != 0 {
                len += 1;
            }
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr_src, len) };
        let text = String::from_utf16_lossy(slice);
        let _ = unsafe { GlobalUnlock(HGLOBAL(handle.0)) };
        if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return None;
        }
        Some(text)
    })();
    let _ = unsafe { CloseClipboard() };
    result
}

struct WatcherCtx {
    state: Arc<ClipboardSyncState>,
    device_id_hex: String,
    device_name: String,
    formats: WatcherFormats,
    on_local_copy: LocalClipboardCallback,
}

unsafe extern "system" fn watcher_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_NCCREATE => {
            let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
            }
            LRESULT(1)
        }
        WM_CLIPBOARDUPDATE => {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WatcherCtx;
            if let Some(ctx) = unsafe { ptr.as_ref() } {
                if ctx.state.is_enabled() {
                    let seq = unsafe { GetClipboardSequenceNumber() };
                    if !ctx.state.is_remote_echo(seq, None) {
                        if let Some(text) =
                            unsafe { read_clipboard_text_if_allowed(hwnd, &ctx.formats) }
                        {
                            let sha = encode_hex(&sha384_bytes(text.as_bytes()));
                            if !ctx.state.is_remote_echo(seq, Some(&sha))
                                && !ctx.state.matches_recent_hash(&sha)
                            {
                                let created_unix_ms = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
                                let seq_id = NEXT_CLIP_ITEM_SEQ.fetch_add(1, Ordering::Relaxed);
                                let item_id = format!("pc-{created_unix_ms}-{seq_id}");
                                if let Ok(item) = ClipboardSyncItemV1::new(
                                    item_id,
                                    ctx.device_id_hex.clone(),
                                    ctx.device_name.clone(),
                                    created_unix_ms,
                                    text,
                                ) {
                                    ctx.state.record_local_item(item.clone());
                                    (ctx.on_local_copy)(item);
                                }
                            }
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = unsafe { RemoveClipboardFormatListener(hwnd) };
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_NCDESTROY => {
            let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *mut WatcherCtx;
            if !ptr.is_null() {
                unsafe { drop(Box::from_raw(ptr)) };
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// Running Win32 `HWND_MESSAGE` clipboard watcher thread. Dropping stops it synchronously.
pub(crate) struct ClipboardWatcherHandle {
    hwnd: Arc<AtomicIsize>,
    state: Arc<ClipboardSyncState>,
    join: Option<JoinHandle<()>>,
}

impl ClipboardWatcherHandle {
    pub(crate) fn start(
        state: Arc<ClipboardSyncState>,
        device_id_hex: String,
        device_name: String,
        on_local_copy: LocalClipboardCallback,
    ) -> io::Result<Self> {
        let hwnd_slot = Arc::new(AtomicIsize::new(0));
        let hwnd_bg = Arc::clone(&hwnd_slot);
        let state_bg = Arc::clone(&state);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<io::Result<()>>(1);

        let join = thread::Builder::new()
            .name("cnime-clipboard-watcher".to_owned())
            .spawn(move || {
                let instance = unsafe { GetModuleHandleW(None) }
                    .map(|m| HINSTANCE(m.0))
                    .unwrap_or_default();
                WATCHER_CLASS_ONCE.call_once(|| {
                    let cls = WNDCLASSW {
                        lpfnWndProc: Some(watcher_wnd_proc),
                        hInstance: instance,
                        lpszClassName: WATCHER_CLASS,
                        ..Default::default()
                    };
                    unsafe {
                        let _ = RegisterClassW(&cls);
                    }
                });

                let ctx = Box::new(WatcherCtx {
                    state: state_bg,
                    device_id_hex,
                    device_name,
                    formats: WatcherFormats::register(),
                    on_local_copy,
                });
                let ctx_ptr = Box::into_raw(ctx);
                let hwnd = match unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE(0),
                        WATCHER_CLASS,
                        w!(""),
                        WINDOW_STYLE(0),
                        0,
                        0,
                        0,
                        0,
                        Some(HWND_MESSAGE),
                        None,
                        Some(instance),
                        Some(ctx_ptr.cast()),
                    )
                } {
                    Ok(h) => h,
                    Err(e) => {
                        unsafe { drop(Box::from_raw(ctx_ptr)) };
                        let _ = ready_tx.send(Err(io::Error::other(e.to_string())));
                        return;
                    }
                };
                if let Err(e) = unsafe { AddClipboardFormatListener(hwnd) } {
                    let _ = unsafe { DestroyWindow(hwnd) };
                    let _ = ready_tx.send(Err(io::Error::other(e.to_string())));
                    return;
                }
                hwnd_bg.store(hwnd.0 as isize, Ordering::Release);
                let _ = ready_tx.send(Ok(()));

                let mut msg = MSG::default();
                while unsafe { GetMessageW(&raw mut msg, None, 0, 0) }.as_bool() {
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
                hwnd_bg.store(0, Ordering::Release);
            })?;

        ready_rx
            .recv()
            .map_err(|_| io::Error::other("clipboard watcher failed to start"))??;

        Ok(Self {
            hwnd: hwnd_slot,
            state,
            join: Some(join),
        })
    }
}

impl Drop for ClipboardWatcherHandle {
    fn drop(&mut self) {
        self.state.clear_recent_zeroized();
        let raw = self.hwnd.swap(0, Ordering::AcqRel);
        if raw != 0 {
            let hwnd = HWND(raw as *mut _);
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sensitive_format_exclusion_blocks_all_four_windows_flags() {
        assert!(!should_exclude_clipboard_formats(false, false, None, None));
        assert!(!should_exclude_clipboard_formats(false, false, Some(1), Some(1)));
        assert!(should_exclude_clipboard_formats(true, false, Some(1), Some(1)));
        assert!(should_exclude_clipboard_formats(false, true, Some(1), Some(1)));
        assert!(should_exclude_clipboard_formats(false, false, Some(0), Some(1)));
        assert!(should_exclude_clipboard_formats(false, false, Some(1), Some(0)));
    }

    #[test]
    fn clipboard_state_anti_loop_and_zeroize_on_disable() {
        let state = ClipboardSyncState::new(true);
        let item = ClipboardSyncItemV1::new(
            "pc-1".to_owned(),
            "00".to_owned(),
            "PC".to_owned(),
            100,
            "secret clip".to_owned(),
        )
        .unwrap();
        let hash = item.sha384_hex.clone();
        state.record_local_item(item);
        assert!(state.matches_recent_hash(&hash));
        assert!(state.latest_within_ttl("other-hash").is_some());
        assert!(state.latest_within_ttl(&hash).is_none());

        state.record_remote_written(hash.clone(), 42);
        assert!(state.is_remote_echo(42, None));
        assert!(state.is_remote_echo(99, Some(&hash)));
        assert!(!state.is_remote_echo(99, Some("different")));

        state.set_enabled(false);
        assert!(state.latest_within_ttl("").is_none());
        assert!(!state.matches_recent_hash(&hash));
    }
}
