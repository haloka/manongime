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
use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Once};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(crate) use ime_p2p_host::{ClipboardSyncState, LocalClipboardCallback};
use ime_p2p_quic::{ClipboardSyncItemV1, MAX_CLIPBOARD_TEXT_BYTES, encode_hex, sha384_bytes};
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
    GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, HWND_MESSAGE, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, SetWindowLongPtrW, TranslateMessage, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY,
    WM_NCCREATE, WM_NCDESTROY, WNDCLASSW, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::{PCWSTR, w};
use zeroize::Zeroizing;

const CF_UNICODETEXT_ID: u32 = 13;
const WATCHER_CLASS: PCWSTR = w!("MaNongIme.ClipboardWatcher.v1");

static WATCHER_CLASS_ONCE: Once = Once::new();
static NEXT_CLIP_ITEM_SEQ: AtomicU64 = AtomicU64::new(1);

/// Synchronous foreground-focus refresh hook invoked before reading/writing the Windows clipboard
/// so Alt-Tab transitions back to a sensitive window re-engage before any clipboard access.
pub(crate) type SensitiveRefreshHook = Arc<dyn Fn() + Send + Sync>;

#[derive(Default)]
pub(crate) struct Win32ClipboardAdapter {
    refresh_sensitive: Option<SensitiveRefreshHook>,
}

impl Win32ClipboardAdapter {
    pub(crate) fn with_sensitive_refresh(
        refresh_sensitive: Option<SensitiveRefreshHook>,
    ) -> Self {
        Self { refresh_sensitive }
    }
}

impl ime_p2p_host::ClipboardPlatformAdapter for Win32ClipboardAdapter {
    fn write_remote_text(
        &self,
        state: &ClipboardSyncState,
        text: &str,
        sha384_hex: &str,
    ) -> io::Result<()> {
        write_remote_text_to_windows_clipboard_with_refresh(
            state,
            text,
            sha384_hex,
            self.refresh_sensitive.as_deref(),
        )
    }

    fn start_watcher(
        &self,
        state: Arc<ClipboardSyncState>,
        device_id_hex: String,
        device_name: String,
        on_local_item: LocalClipboardCallback,
    ) -> io::Result<Option<Box<dyn Send>>> {
        let handle = ClipboardWatcherHandle::start_with_sensitive_refresh(
            state,
            device_id_hex,
            device_name,
            on_local_item,
            self.refresh_sensitive.clone(),
        )?;
        Ok(Some(Box::new(handle)))
    }
}

#[allow(dead_code)]
pub(crate) fn write_remote_text_to_windows_clipboard(
    state: &ClipboardSyncState,
    text: &str,
    sha384_hex: &str,
) -> io::Result<()> {
    write_remote_text_to_windows_clipboard_with_refresh(state, text, sha384_hex, None)
}

pub(crate) fn write_remote_text_to_windows_clipboard_with_refresh(
    state: &ClipboardSyncState,
    text: &str,
    sha384_hex: &str,
    refresh_sensitive: Option<&(dyn Fn() + Send + Sync)>,
) -> io::Result<()> {
    if let Some(refresh) = refresh_sensitive {
        refresh();
    }
    if !state.is_enabled() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "clipboard sync disabled",
        ));
    }
    if state.is_sensitive_field_active() {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "busy_retry_later",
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
        if state.is_sensitive_field_active() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "busy_retry_later",
            ));
        }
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
        state.record_remote_written(sha384_hex.to_owned(), seq);
        Ok(())
    })();
    let _ = unsafe { CloseClipboard() };
    write_res
}

/// Result of probing an optional Win32 clipboard DWORD flag such as
/// `CanIncludeInClipboardHistory` or `CanUploadToCloudClipboard`.
///
/// Strictly separates "format absent on clipboard (`IsClipboardFormatAvailable == 0`)"
/// from "format present (or unregistered) but unreadable/malformed" so sensitive-content
/// exclusion always fails closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClipboardDwordFlag {
    /// Format is genuinely absent on the clipboard (`IsClipboardFormatAvailable == 0`).
    Absent,
    /// Format is present and its 4-byte little-endian DWORD was read cleanly.
    Value(u32),
    /// Format could not be registered, or is present on the clipboard but `GetClipboardData`,
    /// `GlobalSize < 4`, or `GlobalLock` failed -> must fail closed (exclude from sync).
    Unreadable,
}

/// Pure classifier for a clipboard DWORD flag read, decoupled from Win32 APIs for unit tests.
#[must_use]
fn classify_clipboard_dword_probe(
    format_registered: bool,
    format_available: bool,
    raw_bytes: Option<&[u8]>,
) -> ClipboardDwordFlag {
    if !format_registered {
        return ClipboardDwordFlag::Unreadable;
    }
    if !format_available {
        return ClipboardDwordFlag::Absent;
    }
    let Some(bytes) = raw_bytes else {
        return ClipboardDwordFlag::Unreadable;
    };
    if bytes.len() < 4 {
        return ClipboardDwordFlag::Unreadable;
    }
    ClipboardDwordFlag::Value(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

/// Pure exclusion decision over the 4 standard Windows sensitive clipboard formats:
/// - `ExcludeClipboardContentFromMonitorProcessing`: presence (or failed registration) excludes
/// - `Clipboard Viewer Ignore`: presence (or failed registration) excludes (KeePass, legacy password managers)
/// - `CanIncludeInClipboardHistory`: DWORD == 0 or unreadable excludes (fail-closed)
/// - `CanUploadToCloudClipboard`: DWORD == 0 or unreadable excludes (fail-closed)
#[must_use]
pub(crate) fn should_exclude_clipboard_formats(
    has_exclude_monitor: bool,
    has_viewer_ignore: bool,
    can_include_history: ClipboardDwordFlag,
    can_upload_cloud: ClipboardDwordFlag,
) -> bool {
    has_exclude_monitor
        || has_viewer_ignore
        || matches!(
            can_include_history,
            ClipboardDwordFlag::Value(0) | ClipboardDwordFlag::Unreadable
        )
        || matches!(
            can_upload_cloud,
            ClipboardDwordFlag::Value(0) | ClipboardDwordFlag::Unreadable
        )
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

unsafe fn read_clipboard_dword(format: u32) -> ClipboardDwordFlag {
    if format == 0 {
        return classify_clipboard_dword_probe(false, false, None);
    }
    if unsafe { IsClipboardFormatAvailable(format) }.is_err() {
        return classify_clipboard_dword_probe(true, false, None);
    }
    let Ok(handle) = (unsafe { GetClipboardData(format) }) else {
        return classify_clipboard_dword_probe(true, true, None);
    };
    if handle.0.is_null() {
        return classify_clipboard_dword_probe(true, true, None);
    }
    let size = unsafe { GlobalSize(HGLOBAL(handle.0)) };
    if size < 4 {
        return classify_clipboard_dword_probe(true, true, Some(&[]));
    }
    let ptr_src = unsafe { GlobalLock(HGLOBAL(handle.0)) } as *const u8;
    if ptr_src.is_null() {
        return classify_clipboard_dword_probe(true, true, None);
    }
    let mut bytes = [0_u8; 4];
    unsafe {
        ptr::copy_nonoverlapping(ptr_src, bytes.as_mut_ptr(), 4);
        let _ = GlobalUnlock(HGLOBAL(handle.0));
    }
    classify_clipboard_dword_probe(true, true, Some(&bytes))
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
        let has_exclude_monitor = formats.exclude_monitor == 0
            || unsafe { IsClipboardFormatAvailable(formats.exclude_monitor) }.is_ok();
        let has_viewer_ignore = formats.viewer_ignore == 0
            || unsafe { IsClipboardFormatAvailable(formats.viewer_ignore) }.is_ok();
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
    refresh_sensitive: Option<SensitiveRefreshHook>,
}

/// Processes a local clipboard copy with SAFE-001 sensitive-field tombstoning and
/// `#[must_use] record_local_item -> bool` broadcast gating. Returns `true` iff broadcast.
pub(crate) fn process_local_clipboard_text(
    state: &ClipboardSyncState,
    refresh_sensitive: Option<&(dyn Fn() + Send + Sync)>,
    device_id_hex: &str,
    device_name: &str,
    seq: u32,
    text: String,
    on_local_copy: &LocalClipboardCallback,
) -> bool {
    if let Some(refresh) = refresh_sensitive {
        refresh();
    }
    if state.is_sensitive_field_active() {
        let secret = Zeroizing::new(text);
        if !secret.is_empty() && !state.is_remote_echo(seq, None) {
            let sha = encode_hex(&sha384_bytes(secret.as_bytes()));
            if !state.is_remote_echo(seq, Some(&sha)) {
                state.tombstone_sensitive_bytes(secret.as_bytes());
            }
        }
        return false;
    }
    if !state.is_enabled() {
        let _zeroized = Zeroizing::new(text);
        return false;
    }
    let sha = encode_hex(&sha384_bytes(text.as_bytes()));
    if state.is_remote_echo(seq, Some(&sha)) || state.matches_recent_hash(&sha) {
        return false;
    }
    let created_unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
    let seq_id = NEXT_CLIP_ITEM_SEQ.fetch_add(1, Ordering::Relaxed);
    let item_id = format!("pc-{created_unix_ms}-{seq_id}");
    let Ok(item) = ClipboardSyncItemV1::new(
        item_id,
        device_id_hex.to_owned(),
        device_name.to_owned(),
        created_unix_ms,
        text,
    ) else {
        return false;
    };
    if state.record_local_item(item.clone()) {
        on_local_copy(item);
        true
    } else {
        false
    }
}

unsafe extern "system" fn watcher_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        watcher_wnd_proc_inner(hwnd, message, wparam, lparam)
    }))
    .unwrap_or(LRESULT(0))
}

unsafe fn watcher_wnd_proc_inner(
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
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        WM_CLIPBOARDUPDATE => {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const WatcherCtx;
            if let Some(ctx) = unsafe { ptr.as_ref() } {
                if let Some(refresh) = ctx.refresh_sensitive.as_deref() {
                    refresh();
                }
                if ctx.state.is_enabled() || ctx.state.is_sensitive_field_active() {
                    let seq = unsafe { GetClipboardSequenceNumber() };
                    if !ctx.state.is_remote_echo(seq, None) {
                        if let Some(text) =
                            unsafe { read_clipboard_text_if_allowed(hwnd, &ctx.formats) }
                        {
                            let _ = process_local_clipboard_text(
                                &ctx.state,
                                ctx.refresh_sensitive.as_deref(),
                                &ctx.device_id_hex,
                                &ctx.device_name,
                                seq,
                                text,
                                &ctx.on_local_copy,
                            );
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
    #[allow(dead_code)]
    pub(crate) fn start(
        state: Arc<ClipboardSyncState>,
        device_id_hex: String,
        device_name: String,
        on_local_copy: LocalClipboardCallback,
    ) -> io::Result<Self> {
        Self::start_with_sensitive_refresh(state, device_id_hex, device_name, on_local_copy, None)
    }

    pub(crate) fn start_with_sensitive_refresh(
        state: Arc<ClipboardSyncState>,
        device_id_hex: String,
        device_name: String,
        on_local_copy: LocalClipboardCallback,
        refresh_sensitive: Option<SensitiveRefreshHook>,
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
                    refresh_sensitive,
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
        assert!(!should_exclude_clipboard_formats(
            false,
            false,
            ClipboardDwordFlag::Absent,
            ClipboardDwordFlag::Absent,
        ));
        assert!(!should_exclude_clipboard_formats(
            false,
            false,
            ClipboardDwordFlag::Value(1),
            ClipboardDwordFlag::Value(1),
        ));
        assert!(should_exclude_clipboard_formats(
            true,
            false,
            ClipboardDwordFlag::Value(1),
            ClipboardDwordFlag::Value(1),
        ));
        assert!(should_exclude_clipboard_formats(
            false,
            true,
            ClipboardDwordFlag::Value(1),
            ClipboardDwordFlag::Value(1),
        ));
        assert!(should_exclude_clipboard_formats(
            false,
            false,
            ClipboardDwordFlag::Value(0),
            ClipboardDwordFlag::Value(1),
        ));
        assert!(should_exclude_clipboard_formats(
            false,
            false,
            ClipboardDwordFlag::Value(1),
            ClipboardDwordFlag::Value(0),
        ));
    }

    #[test]
    fn sensitive_format_exclusion_fails_closed_when_present_dword_is_unreadable() {
        // Unregistered format fails closed.
        assert_eq!(
            classify_clipboard_dword_probe(false, false, None),
            ClipboardDwordFlag::Unreadable
        );
        // Format genuinely absent on clipboard is allowed.
        assert_eq!(
            classify_clipboard_dword_probe(true, false, None),
            ClipboardDwordFlag::Absent
        );
        // Format present but GetClipboardData / GlobalLock failed -> Unreadable (fail-closed).
        assert_eq!(
            classify_clipboard_dword_probe(true, true, None),
            ClipboardDwordFlag::Unreadable
        );
        // Format present but GlobalSize < 4 -> Unreadable (fail-closed).
        assert_eq!(
            classify_clipboard_dword_probe(true, true, Some(&[1, 0, 0])),
            ClipboardDwordFlag::Unreadable
        );
        // Valid 4-byte LE DWORD payloads.
        assert_eq!(
            classify_clipboard_dword_probe(true, true, Some(&0_u32.to_le_bytes())),
            ClipboardDwordFlag::Value(0)
        );
        assert_eq!(
            classify_clipboard_dword_probe(true, true, Some(&1_u32.to_le_bytes())),
            ClipboardDwordFlag::Value(1)
        );

        // Unreadable history or cloud exclusion flag must always exclude from sync.
        assert!(should_exclude_clipboard_formats(
            false,
            false,
            ClipboardDwordFlag::Unreadable,
            ClipboardDwordFlag::Absent,
        ));
        assert!(should_exclude_clipboard_formats(
            false,
            false,
            ClipboardDwordFlag::Absent,
            ClipboardDwordFlag::Unreadable,
        ));
        assert!(should_exclude_clipboard_formats(
            false,
            false,
            ClipboardDwordFlag::Unreadable,
            ClipboardDwordFlag::Value(1),
        ));
        assert!(should_exclude_clipboard_formats(
            false,
            false,
            ClipboardDwordFlag::Value(1),
            ClipboardDwordFlag::Unreadable,
        ));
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
        assert!(state.record_local_item(item));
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
