use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use ime_ipc_protocol::{
    CandidateUiActionKind, CandidateUiActionPayload, CandidateUiActionWaitPayload,
    CandidateUiPhase, CandidateUiUpdatePayload, CandidateUiWaitingHint, RerankPreviewPayload,
};
use ime_preferences_windows::skins::WindowCorner;
use ime_types::{CANDIDATE_PAGE_SIZE, ContextPreview, ContextPreviewEntry, ContextPreviewState};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWCP_ROUNDSMALL, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateRoundRectRgn, DEVMODEW, DeleteObject, ENUM_CURRENT_SETTINGS, EndPaint,
    EnumDisplaySettingsW, GetMonitorInfoW, HDC, HGDIOBJ, HMONITOR, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MonitorFromRect,
    MonitorFromWindow, PAINTSTRUCT, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleHandleExW,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DROPSHADOW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    EVENT_OBJECT_LOCATIONCHANGE, GA_ROOT, GUITHREADINFO, GWLP_USERDATA, GetAncestor, GetClientRect,
    GetForegroundWindow, GetGUIThreadInfo, GetMessageW, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, IsWindow, KillTimer, MA_NOACTIVATE,
    MSG, OBJID_WINDOW, PostMessageW, RegisterClassW, SW_HIDE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetTimer, SetWindowLongPtrW,
    SetWindowPos, ShowWindow, TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE,
    WINEVENT_OUTOFCONTEXT, WM_APP, WM_CANCELMODE, WM_CAPTURECHANGED, WM_DPICHANGED, WM_ERASEBKGND,
    WM_FONTCHANGE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCCREATE, WM_NCDESTROY,
    WM_PAINT, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WM_TIMER, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Error, HSTRING, PCWSTR, Result};

use crate::candidate_render::{self, FontSet, PaintRow, PaintView};
use crate::candidate_skin::{CandidateSkin, DecorationPreset};
use crate::input_config_store::InputConfigStore;

const CLASS_NAME_PREFIX: &str = "MaNongIme.HostedCandidateWindow.v1";
const WM_HOSTED_CANDIDATE_SYNC: u32 = WM_APP + 0x41;
const WM_HOSTED_CANDIDATE_STOP: u32 = WM_APP + 0x42;
const WM_CANDIDATE_HOST_LOCATION_IMMEDIATE: u32 = WM_APP + 0x43;
const WM_CANDIDATE_HOST_LOCATION_TRAILING: u32 = WM_APP + 0x44;
const WM_HOSTED_CANDIDATE_REFRESH_SKIN: u32 = WM_APP + 0x45;
const HOST_LOCATION_TIMER_ID: usize = 0x434E_494D;
const FOREGROUND_WATCH_TIMER_ID: usize = 0x434E_494E;
const FOREGROUND_WATCH_MS: u32 = 150;
const FOREGROUND_GRACE: Duration = Duration::from_millis(250);
const DEFAULT_REFRESH_RATE_HZ: u32 = 60;
const COMPARISON_COLUMN_WIDTH: i32 = 260;
const MAX_QUEUED_ACTIONS: usize = 8;

#[cfg(test)]
static TEST_RENDER_GUARD: Mutex<()> = Mutex::new(());

#[cfg(test)]
pub(crate) fn test_render_guard() -> std::sync::MutexGuard<'static, ()> {
    TEST_RENDER_GUARD
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

struct HostedSession {
    connection_id: u64,
    update: CandidateUiUpdatePayload,
    updated_at: Instant,
    actions: VecDeque<CandidateUiActionPayload>,
}

struct HubInner {
    engine_current_path: Option<PathBuf>,
    cached_base_skin: Option<(Option<SystemTime>, CandidateSkin)>,
    input_config: Option<Arc<Mutex<InputConfigStore>>>,
    sessions: BTreeMap<(u32, u64), HostedSession>,
    active_key: Option<(u32, u64)>,
    shutting_down: bool,
}

impl HubInner {
    fn check_active_visible(&mut self, host_pid: u32) -> Option<(u32, u64)> {
        if self.shutting_down {
            return None;
        }
        let key = self.active_key?;
        let Some(session) = self.sessions.get(&key) else {
            self.active_key = None;
            return None;
        };
        if session.update.phase == CandidateUiPhase::Hide
            || (session.update.anchor_rect[0] == session.update.anchor_rect[2]
                && session.update.anchor_rect[1] == session.update.anchor_rect[3])
        {
            return None;
        }
        if let Some(fg) = current_foreground_context()
            && !session_matches_foreground(key.0, session.update.host_hwnd, host_pid, &fg)
            && session.updated_at.elapsed() > FOREGROUND_GRACE
        {
            self.active_key = None;
            return None;
        }
        Some(key)
    }

    fn base_skin(&mut self) -> CandidateSkin {
        let mtime = self
            .engine_current_path
            .as_deref()
            .and_then(|path| std::fs::metadata(path).and_then(|m| m.modified()).ok());
        if let Some((cached_mtime, cached_skin)) = self.cached_base_skin.as_ref()
            && *cached_mtime == mtime
        {
            return cached_skin.clone();
        }
        let skin = CandidateSkin::load_base_for_host(self.engine_current_path.as_deref());
        self.cached_base_skin = Some((mtime, skin.clone()));
        skin
    }
}

pub(crate) struct HostedCandidateHub {
    inner: Arc<(Mutex<HubInner>, Condvar)>,
    ui_hwnd: Arc<AtomicIsize>,
}

impl Clone for HostedCandidateHub {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            ui_hwnd: Arc::clone(&self.ui_hwnd),
        }
    }
}

impl HostedCandidateHub {
    pub(crate) fn new(
        engine_current_path: Option<PathBuf>,
        input_config: Option<Arc<Mutex<InputConfigStore>>>,
    ) -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(HubInner {
                    engine_current_path,
                    cached_base_skin: None,
                    input_config,
                    sessions: BTreeMap::new(),
                    active_key: None,
                    shutting_down: false,
                }),
                Condvar::new(),
            )),
            ui_hwnd: Arc::new(AtomicIsize::new(0)),
        }
    }

    #[cfg(test)]
    pub(crate) fn apply_update(&self, client_pid: u32, update: CandidateUiUpdatePayload) {
        self.apply_update_for_connection(client_pid, 0, update);
    }

    pub(crate) fn apply_update_for_connection(
        &self,
        client_pid: u32,
        connection_id: u64,
        mut update: CandidateUiUpdatePayload,
    ) {
        if update.host_hwnd != 0 {
            let hwnd = HWND(update.host_hwnd as *mut c_void);
            let mut hwnd_pid = 0_u32;
            // SAFETY: GetWindowThreadProcessId validates the HWND handle safely.
            let thread_id = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut hwnd_pid)) };
            if thread_id == 0 || hwnd_pid != client_pid {
                update.host_hwnd = 0;
            }
        }
        let key = (client_pid, update.frontend_session_id);
        let now = Instant::now();
        {
            let mut inner = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.shutting_down {
                return;
            }
            if update.phase == CandidateUiPhase::Hide {
                if inner
                    .sessions
                    .get(&key)
                    .is_some_and(|session| connection_id < session.connection_id)
                {
                    return;
                }
                if inner.active_key == Some(key) {
                    inner.active_key = None;
                }
                if let Some(session) = inner.sessions.get_mut(&key) {
                    if session.actions.is_empty() {
                        inner.sessions.remove(&key);
                    } else {
                        session.connection_id = connection_id;
                        session.update = update;
                        session.updated_at = now;
                    }
                }
                self.inner.1.notify_all();
            } else {
                if inner
                    .sessions
                    .get(&key)
                    .is_some_and(|session| connection_id < session.connection_id)
                {
                    return;
                }
                // SAFETY: GetCurrentProcessId has no preconditions.
                let host_pid = unsafe { GetCurrentProcessId() };
                let fg = current_foreground_context();
                let matches_fg = fg.is_some_and(|ctx| {
                    session_matches_foreground(client_pid, update.host_hwnd, host_pid, &ctx)
                });
                let entry = inner.sessions.entry(key).or_insert_with(|| HostedSession {
                    connection_id,
                    update: update.clone(),
                    updated_at: now,
                    actions: VecDeque::new(),
                });
                entry.connection_id = connection_id;
                entry.update = update;
                entry.updated_at = now;
                let should_take_active = inner.active_key.is_none()
                    || inner.active_key == Some(key)
                    || matches_fg
                    || inner
                        .active_key
                        .and_then(|active| inner.sessions.get(&active))
                        .is_none_or(|active| {
                            active.update.phase == CandidateUiPhase::Hide
                                || now.duration_since(active.updated_at) > FOREGROUND_GRACE
                        });
                if should_take_active {
                    inner.active_key = Some(key);
                }
            }
        }
        self.wake_ui(WM_HOSTED_CANDIDATE_SYNC);
    }

    pub(crate) fn client_disconnected(&self, client_pid: u32, connection_id: u64) {
        let changed = {
            let mut inner = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
            let before = inner.sessions.len();
            // Only remove sessions owned by this specific pipe connection so a late disconnect
            // from a replaced connection cannot dismiss a freshly reconnected session of the
            // same client PID.
            inner.sessions.retain(|(pid, _), session| {
                *pid != client_pid || session.connection_id != connection_id
            });
            let removed = inner.sessions.len() != before;
            if let Some(active) = inner.active_key
                && !inner.sessions.contains_key(&active)
            {
                inner.active_key = None;
            }
            if removed {
                self.inner.1.notify_all();
            }
            removed
        };
        if changed {
            self.wake_ui(WM_HOSTED_CANDIDATE_SYNC);
        }
    }

    pub(crate) fn wait_action(
        &self,
        client_pid: u32,
        req: CandidateUiActionWaitPayload,
        global_shutting_down: &AtomicBool,
    ) -> CandidateUiActionPayload {
        let key = (client_pid, req.frontend_session_id);
        let timeout = Duration::from_millis(u64::from(req.wait_timeout_ms.min(5_000)));
        let deadline = Instant::now() + timeout;
        let mut inner = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
        let mut saw_session = inner.sessions.contains_key(&key);
        loop {
            if let Some(session) = inner.sessions.get_mut(&key) {
                saw_session = true;
                if let Some(action) = session.actions.pop_front() {
                    if session.update.phase == CandidateUiPhase::Hide && session.actions.is_empty()
                    {
                        inner.sessions.remove(&key);
                    }
                    return action;
                }
                if session.update.phase == CandidateUiPhase::Hide {
                    inner.sessions.remove(&key);
                    return CandidateUiActionPayload::none(req.frontend_session_id);
                }
            } else if saw_session {
                return CandidateUiActionPayload::none(req.frontend_session_id);
            }
            if inner.shutting_down || global_shutting_down.load(Ordering::Acquire) {
                return CandidateUiActionPayload::none(req.frontend_session_id);
            }
            let now = Instant::now();
            if now >= deadline {
                return CandidateUiActionPayload::none(req.frontend_session_id);
            }
            let wait_slice = (deadline - now).min(Duration::from_millis(100));
            let (guard, _) = self
                .inner
                .1
                .wait_timeout(inner, wait_slice)
                .unwrap_or_else(PoisonError::into_inner);
            inner = guard;
        }
    }

    pub(crate) fn notify_shutdown(&self) {
        {
            let mut inner = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
            inner.shutting_down = true;
            inner.active_key = None;
            self.inner.1.notify_all();
        }
        self.wake_ui(WM_HOSTED_CANDIDATE_STOP);
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shutting_down
    }

    #[cfg(test)]
    pub(crate) fn active_session_for_test(&self) -> Option<(u32, u64)> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .active_key
    }

    #[cfg(test)]
    pub(crate) fn host_hwnd_for_test(&self, client_pid: u32, frontend_session_id: u64) -> Option<u64> {
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sessions
            .get(&(client_pid, frontend_session_id))
            .map(|session| session.update.host_hwnd)
    }

    pub(crate) fn push_action(&self, key: (u32, u64), action: CandidateUiActionPayload) {
        let mut inner = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(session) = inner.sessions.get_mut(&key) else {
            return;
        };
        if session.actions.len() >= MAX_QUEUED_ACTIONS {
            session.actions.pop_front();
        }
        session.actions.push_back(action);
        self.inner.1.notify_all();
    }

    fn clear_active_if(&self, key: (u32, u64)) {
        let mut inner = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
        if inner.active_key == Some(key) {
            inner.active_key = None;
        }
    }

    fn has_visible_session(&self) -> bool {
        // SAFETY: GetCurrentProcessId has no preconditions.
        let host_pid = unsafe { GetCurrentProcessId() };
        self.inner
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .check_active_visible(host_pid)
            .is_some()
    }

    pub(crate) fn refresh_skin(&self) {
        self.wake_ui(WM_HOSTED_CANDIDATE_REFRESH_SKIN);
    }

    fn resolve_current_skin(&self) -> (CandidateSkin, Option<(u8, u8)>) {
        let (base_skin, store) = {
            let mut inner = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
            (inner.base_skin(), inner.input_config.clone())
        };
        let config = store.map(|store| {
            store
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .document()
                .clone()
        });
        let pref_pair = config
            .as_ref()
            .map(|c| (c.preferences.appearance.skin, c.preferences.appearance.theme));
        let skin = CandidateSkin::resolve_from_base(&base_skin, config.as_ref());
        (skin, pref_pair)
    }

    fn snapshot_for_ui(
        &self,
    ) -> Option<((u32, u64), CandidateUiUpdatePayload, CandidateSkin, Option<(u8, u8)>)> {
        // SAFETY: GetCurrentProcessId has no preconditions.
        let host_pid = unsafe { GetCurrentProcessId() };
        let (key, update, base_skin, store) = {
            let mut inner = self.inner.0.lock().unwrap_or_else(PoisonError::into_inner);
            let key = inner.check_active_visible(host_pid)?;
            let update = inner.sessions.get(&key)?.update.clone();
            let base_skin = inner.base_skin();
            (key, update, base_skin, inner.input_config.clone())
        };
        let config = store.map(|store| {
            store
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .document()
                .clone()
        });
        let pref_pair = config
            .as_ref()
            .map(|c| (c.preferences.appearance.skin, c.preferences.appearance.theme));
        let skin = CandidateSkin::resolve_from_base(&base_skin, config.as_ref());
        Some((key, update, skin, pref_pair))
    }

    fn set_ui_hwnd(&self, hwnd: isize) {
        self.ui_hwnd.store(hwnd, Ordering::Release);
    }

    fn wake_ui(&self, message: u32) {
        let raw = self.ui_hwnd.load(Ordering::Acquire);
        if raw == 0 {
            return;
        }
        let hwnd = HWND(raw as *mut c_void);
        // SAFETY: PostMessageW safely queues to the UI thread or fails harmlessly if gone.
        let _ = unsafe { PostMessageW(Some(hwnd), message, WPARAM(0), LPARAM(0)) };
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ForegroundContext {
    root_hwnd: isize,
    root_pid: u32,
    focus_pid: Option<u32>,
}

fn current_foreground_context() -> Option<ForegroundContext> {
    // SAFETY: GetForegroundWindow has no preconditions.
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        return None;
    }
    let mut root_pid = 0_u32;
    // SAFETY: root_pid output is writable.
    let tid = unsafe { GetWindowThreadProcessId(fg, Some(&mut root_pid)) };
    if tid == 0 || root_pid == 0 {
        return None;
    }
    let mut focus_pid = None;
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: gui is initialized with cbSize and writable.
    if unsafe { GetGUIThreadInfo(tid, &raw mut gui) }.is_ok() && !gui.hwndFocus.is_invalid() {
        let mut fp = 0_u32;
        // SAFETY: fp is writable and hwndFocus is a window handle reported by GetGUIThreadInfo.
        let ftid = unsafe { GetWindowThreadProcessId(gui.hwndFocus, Some(&mut fp)) };
        if ftid != 0 && fp != 0 {
            focus_pid = Some(fp);
        }
    }
    Some(ForegroundContext {
        root_hwnd: fg.0 as isize,
        root_pid,
        focus_pid,
    })
}

fn session_matches_foreground(
    client_pid: u32,
    session_host_hwnd: u64,
    host_pid: u32,
    fg: &ForegroundContext,
) -> bool {
    if fg.root_pid == client_pid || fg.root_pid == host_pid || fg.focus_pid == Some(client_pid) {
        return true;
    }
    if session_host_hwnd != 0 && fg.root_hwnd != 0 {
        // SAFETY: GetAncestor validates the HWND safely and returns null/invalid if gone.
        let root = unsafe { GetAncestor(HWND(session_host_hwnd as usize as *mut c_void), GA_ROOT) };
        if !root.is_invalid() && (root.0 as isize) == fg.root_hwnd {
            return true;
        }
    }
    false
}

pub(crate) struct HostedCandidateHandle {
    hub: HostedCandidateHub,
    thread: Option<JoinHandle<()>>,
}

impl HostedCandidateHandle {
    pub(crate) fn start(hub: HostedCandidateHub) -> std::result::Result<Self, String> {
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<std::result::Result<(), String>>(1);
        let thread_hub = hub.clone();
        let thread = thread::Builder::new()
            .name("cnime-host-candidate-ui".to_owned())
            .spawn(move || run_ui_thread(thread_hub, ready_tx))
            .map_err(|error| format!("cannot start hosted candidate UI thread: {error}"))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                hub,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                let _ = thread.join();
                Err("hosted candidate UI thread exited before initialization".to_owned())
            }
        }
    }

    pub(crate) fn stop(&mut self) {
        self.hub.notify_shutdown();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for HostedCandidateHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_ui_thread(
    hub: HostedCandidateHub,
    ready_tx: std::sync::mpsc::SyncSender<std::result::Result<(), String>>,
) {
    // SAFETY: sets Per-Monitor v2 DPI awareness on this dedicated UI thread only.
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let mut window = match HostedCandidateWindow::create(hub.clone()) {
        Ok(window) => {
            hub.set_ui_hwnd(window.hwnd.0 as isize);
            let _ = ready_tx.send(Ok(()));
            window
        }
        Err(error) => {
            let _ = ready_tx.send(Err(format!("hosted candidate window creation failed: {error}")));
            return;
        }
    };
    let active_guard = WindowPtrReset::set(&raw mut window);
    let mut msg = MSG::default();
    loop {
        // SAFETY: msg is writable and owned by this UI thread.
        let status = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0;
        if status <= 0 {
            break;
        }
        // SAFETY: msg came from GetMessageW on this thread.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    hub.set_ui_hwnd(0);
    drop(active_guard);
    drop(window);
}

struct HostHookTarget {
    hook: usize,
    root: usize,
    candidate: usize,
    pending: Arc<AtomicBool>,
    frame_period: Duration,
    last_refresh_request: Instant,
}

static HOST_HOOK_TARGETS: LazyLock<Mutex<Vec<HostHookTarget>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

struct HostLocationHook {
    hook: HWINEVENTHOOK,
    root: HWND,
}

impl HostLocationHook {
    fn install(root: HWND, candidate: HWND, pending: Arc<AtomicBool>) -> Option<Self> {
        let mut process_id = 0;
        // SAFETY: root is a live context-view ancestor; the process-id output is writable.
        let thread_id = unsafe { GetWindowThreadProcessId(root, Some(&mut process_id)) };
        if thread_id == 0 || process_id == 0 {
            return None;
        }
        // SAFETY: OUTOFCONTEXT posts to the installing GUI thread.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(host_location_event_proc),
                process_id,
                thread_id,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        if hook.is_invalid() {
            return None;
        }
        let Ok(mut targets) = HOST_HOOK_TARGETS.lock() else {
            let _ = unsafe { UnhookWinEvent(hook) };
            return None;
        };
        targets.push(HostHookTarget {
            hook: hook.0 as usize,
            root: root.0 as usize,
            candidate: candidate.0 as usize,
            pending,
            frame_period: refresh_period(DEFAULT_REFRESH_RATE_HZ),
            last_refresh_request: Instant::now()
                .checked_sub(refresh_period(DEFAULT_REFRESH_RATE_HZ))
                .unwrap_or_else(Instant::now),
        });
        Some(Self { hook, root })
    }

    fn set_refresh_rate(&self, refresh_rate_hz: u32) {
        if let Ok(mut targets) = HOST_HOOK_TARGETS.lock()
            && let Some(target) = targets
                .iter_mut()
                .find(|target| target.hook == self.hook.0 as usize)
        {
            target.frame_period = refresh_period(refresh_rate_hz);
        }
    }
}

impl Drop for HostLocationHook {
    fn drop(&mut self) {
        if let Ok(mut targets) = HOST_HOOK_TARGETS.lock() {
            targets.retain(|target| target.hook != self.hook.0 as usize);
        }
        let _ = unsafe { UnhookWinEvent(self.hook) };
    }
}

unsafe extern "system" fn host_location_event_proc(
    hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object_id: i32,
    _child_id: i32,
    _event_thread: u32,
    _event_time: u32,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        host_location_event_proc_inner(hook, event, hwnd, object_id);
    }));
}

fn host_location_event_proc_inner(hook: HWINEVENTHOOK, event: u32, hwnd: HWND, object_id: i32) {
    if event != EVENT_OBJECT_LOCATIONCHANGE || object_id != OBJID_WINDOW.0 {
        return;
    }
    let target = HOST_HOOK_TARGETS.lock().ok().and_then(|mut targets| {
        let target = targets
            .iter_mut()
            .find(|target| target.hook == hook.0 as usize && target.root == hwnd.0 as usize)?;
        if target
            .pending
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        let now = Instant::now();
        let immediate = now.duration_since(target.last_refresh_request) >= target.frame_period;
        if immediate {
            target.last_refresh_request = now;
        }
        Some((
            target.candidate,
            target.pending.clone(),
            if immediate {
                WM_CANDIDATE_HOST_LOCATION_IMMEDIATE
            } else {
                WM_CANDIDATE_HOST_LOCATION_TRAILING
            },
        ))
    });
    let Some((candidate, pending, message)) = target else {
        return;
    };
    let candidate = HWND(candidate as *mut c_void);
    if unsafe { PostMessageW(Some(candidate), message, WPARAM(0), LPARAM(0)) }.is_err() {
        pending.store(false, Ordering::Release);
    }
}

fn normalized_refresh_rate(refresh_rate_hz: u32) -> u32 {
    if (24..=500).contains(&refresh_rate_hz) {
        refresh_rate_hz
    } else {
        DEFAULT_REFRESH_RATE_HZ
    }
}

fn refresh_period(refresh_rate_hz: u32) -> Duration {
    Duration::from_secs_f64(1.0 / f64::from(normalized_refresh_rate(refresh_rate_hz)))
}

fn trailing_refresh_timer_ms(refresh_rate_hz: u32) -> u32 {
    let refresh_rate_hz = normalized_refresh_rate(refresh_rate_hz);
    1000_u32
        .saturating_add(refresh_rate_hz - 1)
        .checked_div(refresh_rate_hz)
        .unwrap_or(17)
        .max(1)
}

fn monitor_refresh_rate(info: &MONITORINFOEXW) -> u32 {
    let mut mode = DEVMODEW {
        dmSize: u16::try_from(size_of::<DEVMODEW>()).unwrap_or(u16::MAX),
        ..Default::default()
    };
    if unsafe {
        EnumDisplaySettingsW(
            PCWSTR(info.szDevice.as_ptr()),
            ENUM_CURRENT_SETTINGS,
            &mut mode,
        )
    }
    .as_bool()
    {
        normalized_refresh_rate(mode.dmDisplayFrequency)
    } else {
        DEFAULT_REFRESH_RATE_HZ
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CandidateMetrics {
    pub(crate) client_width: i32,
    pub(crate) client_height: i32,
    pub(crate) row_height: i32,
    pub(crate) padding: i32,
    pub(crate) header_height: i32,
    pub(crate) content_top: i32,
    pub(crate) gap: i32,
}

impl CandidateMetrics {
    fn for_skin(row_count: usize, dpi: u32, skin: &CandidateSkin) -> Self {
        let eff_dpi = skin.effective_dpi(dpi);
        let rows = if skin.horizontal {
            i32::from(row_count > 0)
        } else {
            i32::try_from(row_count).unwrap_or(i32::MAX)
        };
        let row_height = scale_metric(skin.logical_row_height(), eff_dpi).max(1);
        let padding = scale_metric(skin.padding, eff_dpi);
        let header_height = if skin.show_header {
            scale_metric(skin.logical_header_height(), eff_dpi)
        } else {
            0
        };
        Self {
            client_width: scale_metric(skin.width, eff_dpi).max(1),
            client_height: padding
                .saturating_mul(2)
                .saturating_add(header_height)
                .saturating_add(row_height.saturating_mul(rows))
                .max(1),
            row_height,
            padding,
            header_height,
            content_top: padding.saturating_add(header_height),
            gap: scale_metric(skin.gap, eff_dpi),
        }
    }

    fn for_view(row_count: usize, dpi: u32, skin: &CandidateSkin, preedit: &str) -> Self {
        let eff_dpi = skin.effective_dpi(dpi);
        let mut metrics = Self::for_skin(row_count, dpi, skin);
        metrics.client_width = scale_metric(adaptive_logical_width(skin, preedit), eff_dpi).max(1);
        metrics
    }

    pub(crate) fn for_comparison(
        row_count: usize,
        dpi: u32,
        skin: &CandidateSkin,
        preedit: &str,
    ) -> Self {
        if !skin.show_diagnostics {
            return Self::for_view(row_count, dpi, skin, preedit);
        }
        let eff_dpi = skin.effective_dpi(dpi);
        let mut metrics = Self::for_view(row_count.max(5), dpi, skin, preedit);
        metrics.client_width = metrics
            .client_width
            .saturating_add(scale_metric(COMPARISON_COLUMN_WIDTH, eff_dpi));
        metrics
    }
}

pub(crate) fn primary_column_right(
    client: RECT,
    dpi: u32,
    skin: &CandidateSkin,
    preedit: &str,
) -> i32 {
    if !skin.show_diagnostics {
        return client.right;
    }
    let eff_dpi = skin.effective_dpi(dpi);
    let primary = CandidateMetrics::for_view(5, dpi, skin, preedit).client_width;
    let total = primary.saturating_add(scale_metric(COMPARISON_COLUMN_WIDTH, eff_dpi));
    client.left
        + ((i64::from(client.right - client.left) * i64::from(primary)) / i64::from(total.max(1)))
            as i32
}

pub(crate) fn scale_metric(value: i32, dpi: u32) -> i32 {
    let scaled = i64::from(value)
        .saturating_mul(i64::from(dpi.max(1)))
        .saturating_add(48)
        / 96;
    i32::try_from(scaled).unwrap_or(i32::MAX)
}

fn estimated_logical_text_width(text: &str, font_size: i32) -> i32 {
    text.chars().fold(0_i32, |width, character| {
        let character_width = if character.is_ascii() {
            font_size.saturating_mul(3).saturating_add(2) / 5
        } else {
            font_size
        };
        width.saturating_add(character_width.max(1))
    })
}

pub(crate) fn annotation_detail_font_size(skin: &CandidateSkin) -> i32 {
    skin.annotation_font_size.saturating_sub(3).max(10)
}

fn adaptive_logical_width(skin: &CandidateSkin, preedit: &str) -> i32 {
    let mut desired = skin.header_text_left().saturating_add(estimated_logical_text_width(
        preedit,
        skin.preedit_font_size,
    ));
    if skin.show_segmented_preview {
        desired = desired
            .saturating_add(12)
            .saturating_add(estimated_logical_text_width(
                &preedit_preview(preedit),
                skin.preview_font_size,
            ));
    }
    let reserve = if skin.decoration == DecorationPreset::Cosmic {
        skin.planet_reserve()
    } else {
        16
    };
    desired
        .saturating_add(reserve)
        .clamp(skin.width, skin.max_width)
}

fn waiting_hint_logical_width(skin: &CandidateSkin, preedit: &str, hint: &str) -> i32 {
    if !skin.show_header {
        return 0;
    }
    let reserve = if skin.decoration == DecorationPreset::Cosmic {
        skin.planet_reserve()
    } else {
        14
    };
    skin.header_text_left()
        .saturating_add(estimated_logical_text_width(
            preedit,
            skin.preedit_font_size,
        ))
        .saturating_add(24)
        .saturating_add(estimated_logical_text_width(
            hint,
            skin.annotation_font_size,
        ))
        .saturating_add(reserve)
        .min(skin.max_width)
}

fn should_place_above(
    anchor: RECT,
    work: RECT,
    flip_height: i32,
    gap: i32,
    unflip_margin: i32,
    was_above: bool,
) -> bool {
    let below_bottom = anchor
        .bottom
        .saturating_add(gap)
        .saturating_add(flip_height);
    let below_fits = below_bottom <= work.bottom;
    let above_fits = anchor
        .top
        .saturating_sub(gap)
        .saturating_sub(flip_height)
        >= work.top;
    if was_above {
        if below_bottom.saturating_add(unflip_margin.max(0)) <= work.bottom {
            return false;
        }
        if above_fits {
            return true;
        }
        if below_fits {
            return false;
        }
    } else {
        if below_fits {
            return false;
        }
        if above_fits {
            return true;
        }
    }
    anchor.top.saturating_sub(work.top) >= work.bottom.saturating_sub(anchor.bottom)
}

fn cap_vertical_rows_above(
    actual_rows: usize,
    target_rows: usize,
    available_above: i32,
    base_height: i32,
    row_height: i32,
) -> usize {
    if target_rows <= actual_rows {
        return actual_rows;
    }
    let avail_for_rows = available_above.saturating_sub(base_height);
    let max_fit_rows = if avail_for_rows <= 0 {
        0
    } else {
        usize::try_from(avail_for_rows / row_height.max(1)).unwrap_or(0)
    };
    actual_rows.max(target_rows.min(max_fit_rows))
}

fn vertical_display_rows(
    actual_rows: usize,
    page_size: usize,
    max_rows_seen: usize,
    prediction_mode: bool,
    placed_above: bool,
) -> usize {
    if !placed_above {
        actual_rows
    } else if prediction_mode {
        max_rows_seen.max(actual_rows)
    } else {
        page_size.max(actual_rows)
    }
}

fn place_candidate_directed(
    anchor: RECT,
    work: RECT,
    width: i32,
    height: i32,
    gap: i32,
    above: bool,
) -> Option<RECT> {
    if work.right <= work.left || work.bottom <= work.top || width <= 0 || height <= 0 {
        return None;
    }
    let preferred_y = if above {
        anchor.top.saturating_sub(gap).saturating_sub(height)
    } else {
        anchor.bottom.saturating_add(gap)
    };
    let max_x = work.right.saturating_sub(width).max(work.left);
    let max_y = work.bottom.saturating_sub(height).max(work.top);
    let left = anchor.left.clamp(work.left, max_x);
    let top = preferred_y.clamp(work.top, max_y);
    Some(RECT {
        left,
        top,
        right: left.saturating_add(width),
        bottom: top.saturating_add(height),
    })
}

fn candidate_outer_size(metrics: CandidateMetrics, dpi: u32) -> Option<(i32, i32)> {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: metrics.client_width,
        bottom: metrics.client_height,
    };
    unsafe {
        AdjustWindowRectExForDpi(
            &mut rect,
            WS_POPUP,
            false,
            WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            dpi,
        )
    }
    .ok()?;
    let width = rect.right.checked_sub(rect.left)?;
    let height = rect.bottom.checked_sub(rect.top)?;
    (width > 0 && height > 0).then_some((width, height))
}

struct ClassRegistry {
    instance: isize,
    leases: usize,
    class_name: Option<HSTRING>,
}

static CLASS_REGISTRY: Mutex<ClassRegistry> = Mutex::new(ClassRegistry {
    instance: 0,
    leases: 0,
    class_name: None,
});

struct WindowClassLease {
    class_name: HSTRING,
}

impl WindowClassLease {
    fn acquire() -> Result<Self> {
        let mut registry = CLASS_REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
        if registry.leases == 0 {
            let instance = module_instance()?;
            let class_name =
                HSTRING::from(format!("{CLASS_NAME_PREFIX}.{:X}", instance.0 as usize));
            let class = WNDCLASSW {
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(candidate_wnd_proc),
                hInstance: instance,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            if unsafe { RegisterClassW(&class) } == 0 {
                return Err(Error::from_thread());
            }
            registry.instance = instance.0 as isize;
            registry.class_name = Some(class_name);
        }
        registry.leases = registry.leases.saturating_add(1);
        let class_name = registry
            .class_name
            .clone()
            .ok_or_else(|| Error::from_hresult(windows::Win32::Foundation::E_UNEXPECTED))?;
        Ok(Self { class_name })
    }

    fn class_name(&self) -> PCWSTR {
        PCWSTR(self.class_name.as_ptr())
    }
}

impl Drop for WindowClassLease {
    fn drop(&mut self) {
        let mut registry = CLASS_REGISTRY.lock().unwrap_or_else(PoisonError::into_inner);
        registry.leases = registry.leases.saturating_sub(1);
        if registry.leases == 0 && registry.instance != 0 {
            let instance = HINSTANCE(registry.instance as *mut c_void);
            if let Some(class_name) = registry.class_name.as_ref() {
                let _ = unsafe { UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(instance)) };
            }
            registry.instance = 0;
            registry.class_name = None;
        }
    }
}

fn module_instance() -> Result<HINSTANCE> {
    let mut module = HMODULE::default();
    let address = candidate_wnd_proc as *const () as *const u16;
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address),
            &mut module,
        )?;
    }
    Ok(HINSTANCE(module.0))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PressedCandidate {
    session_key: (u32, u64),
    context_id: u64,
    context_epoch: u64,
    generation: u64,
    candidate_id: u64,
}

struct WindowState {
    hub: HostedCandidateHub,
    session_key: Option<(u32, u64)>,
    rerank_preview: Option<ContextPreview>,
    skin: CandidateSkin,
    rows: Vec<PaintRow>,
    page_size: usize,
    max_rows_seen: usize,
    fonts: Option<Rc<FontSet>>,
    preedit: String,
    candidate_ids: Vec<u64>,
    selected_row: usize,
    highlight_selection: bool,
    prediction_mode: bool,
    has_prev_page: bool,
    has_next_page: bool,
    context_id: u64,
    context_epoch: u64,
    generation: u64,
    revision: u64,
    pending: bool,
    waiting_hint: Option<&'static str>,
    pressed: Option<PressedCandidate>,
    host_location_pending: Arc<AtomicBool>,
    host_refresh_rate_hz: u32,
    active_dpi: u32,
    last_logged_skin: Option<(String, u32, u32, u32, u8, bool)>,
    last_paint_fallback: Option<&'static str>,
}

impl WindowState {
    fn ensure_fonts(&mut self, dpi: u32) -> Option<Rc<FontSet>> {
        if let Some(fonts) = self.fonts.as_ref()
            && fonts.matches(&self.skin, dpi)
        {
            return Some(Rc::clone(fonts));
        }
        let fonts = Rc::new(FontSet::new(&self.skin, dpi)?);
        self.fonts = Some(Rc::clone(&fonts));
        Some(fonts)
    }

    fn candidate_at_point(&mut self, x: i32, y: i32, dpi: u32, client: RECT) -> Option<(usize, u64)> {
        if self.pending {
            return None;
        }
        if self.skin.horizontal {
            if x < client.left || x >= client.right || y < client.top || y >= client.bottom {
                return None;
            }
            let fonts = match self.fonts.as_ref() {
                Some(fonts) if fonts.matches(&self.skin, dpi) => Rc::clone(fonts),
                _ => Rc::new(FontSet::new(&self.skin, dpi)?),
            };
            let eff_dpi = self.skin.effective_dpi(dpi);
            let hlayout = candidate_render::layout_horizontal(
                &self.rows,
                &self.preedit,
                self.waiting_hint,
                self.has_prev_page || self.has_next_page,
                self.prediction_mode,
                eff_dpi,
                Some(client.right - client.left),
                &self.skin,
                &fonts,
            );
            let rel_y = y.saturating_sub(client.top);
            if rel_y < hlayout.content_top || rel_y >= hlayout.content_top + hlayout.row_height {
                return None;
            }
            let rel_x = x.saturating_sub(client.left);
            let row = hlayout
                .slots
                .iter()
                .position(|slot| rel_x >= slot.pill.left && rel_x < slot.pill.right)?;
            let id = *self.candidate_ids.get(row)?;
            return Some((row, id));
        }
        let mut primary = client;
        primary.right = primary_column_right(client, dpi, &self.skin, &self.preedit);
        let row =
            candidate_row_at_point_with_skin(x, y, dpi, self.rows.len(), primary, &self.skin)?;
        let id = *self.candidate_ids.get(row)?;
        Some((row, id))
    }

    fn matches(&self, pressed: PressedCandidate) -> bool {
        self.session_key == Some(pressed.session_key)
            && self.context_id == pressed.context_id
            && self.context_epoch == pressed.context_epoch
            && self.generation == pressed.generation
    }
}

struct HostedCandidateWindow {
    hwnd: HWND,
    state: Box<RefCell<WindowState>>,
    hub: HostedCandidateHub,
    _class_lease: WindowClassLease,
    host_location_hook: Option<HostLocationHook>,
    anchor_rect: Option<RECT>,
    anchor_root: Option<HWND>,
    anchor_root_rect: Option<RECT>,
    anchor_root_dpi: Option<u32>,
    shown: bool,
    positioned: bool,
    placed_above: bool,
    watch_timer_armed: bool,
    applied_shape: Option<(i32, i32, WindowCorner, i32, COLORREF)>,
}

impl HostedCandidateWindow {
    fn create(hub: HostedCandidateHub) -> Result<Self> {
        let class_lease = WindowClassLease::acquire()?;
        let state = Box::new(RefCell::new(WindowState {
            hub: hub.clone(),
            session_key: None,
            rerank_preview: None,
            skin: CandidateSkin::default(),
            rows: Vec::new(),
            page_size: CANDIDATE_PAGE_SIZE,
            max_rows_seen: 0,
            fonts: None,
            preedit: String::new(),
            candidate_ids: Vec::new(),
            selected_row: 0,
            highlight_selection: true,
            prediction_mode: false,
            has_prev_page: false,
            has_next_page: false,
            context_id: 0,
            context_epoch: 0,
            generation: 0,
            revision: 0,
            pending: false,
            waiting_hint: None,
            pressed: None,
            host_location_pending: Arc::new(AtomicBool::new(false)),
            host_refresh_rate_hz: DEFAULT_REFRESH_RATE_HZ,
            active_dpi: 96,
            last_logged_skin: None,
            last_paint_fallback: None,
        }));
        let state_ptr = (&raw const *state).cast::<c_void>();
        let ex_style: WINDOW_EX_STYLE = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class_lease.class_name(),
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(module_instance()?),
                Some(state_ptr),
            )
        }?;
        Ok(Self {
            hwnd,
            state,
            hub,
            _class_lease: class_lease,
            host_location_hook: None,
            anchor_rect: None,
            anchor_root: None,
            anchor_root_rect: None,
            anchor_root_dpi: None,
            shown: false,
            positioned: false,
            placed_above: false,
            watch_timer_armed: false,
            applied_shape: None,
        })
    }

    fn refresh_skin_from_hub(&mut self, trigger: &'static str) {
        crate::diag_log::refresh_override();
        let (skin, pref_pair) = self.hub.resolve_current_skin();
        {
            let mut state = self.state.borrow_mut();
            let fp = skin.diag_fingerprint();
            let changed = state.last_logged_skin.as_ref() != Some(&fp);
            if changed {
                state.last_logged_skin = Some(fp);
            }
            if changed || crate::diag_log::is_enabled() {
                let (pref_skin, pref_theme) = pref_pair.unwrap_or((u8::MAX, u8::MAX));
                crate::diag_log::log_info(
                    "skin",
                    "candidate_skin_refreshed",
                    &format!(
                        "trigger={trigger} changed={changed} pref_skin={pref_skin} pref_theme={pref_theme} sys_dark={} {}",
                        crate::candidate_skin::system_dark(),
                        skin.diag_summary()
                    ),
                );
            }
            state.skin = skin;
            state.fonts = None;
        }
        if self.shown
            && let Some(anchor) = self.anchor_rect
        {
            self.position(anchor);
        } else {
            self.positioned = false;
            self.applied_shape = None;
        }
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn sync_from_hub(&mut self) {
        let Some((key, update, skin, pref_pair)) = self.hub.snapshot_for_ui() else {
            self.hide();
            return;
        };
        let rows: Vec<PaintRow> = update
            .rows
            .iter()
            .map(|row| PaintRow {
                number: usize::from(row.number),
                text: row.text.clone(),
                partial: row.partial,
                annotation: row
                    .annotation
                    .as_deref()
                    .map(|ann| presentation_annotation(ann, &update.preedit)),
                subtitle: row.subtitle.clone(),
            })
            .collect();
        let candidate_ids: Vec<u64> = update.rows.iter().map(|r| r.candidate_id).collect();
        let rerank_preview = update.rerank_preview.as_ref().map(convert_rerank_preview);
        let waiting_hint = match update.waiting_hint {
            CandidateUiWaitingHint::None => None,
            CandidateUiWaitingHint::Waiting => Some("等候选…"),
            CandidateUiWaitingHint::WaitingHelp => {
                Some("等候选… 回车上屏拼音，Esc 取消")
            }
        };
        {
            let mut state = self.state.borrow_mut();
            let same_session = state.session_key == Some(key)
                && state.context_id == update.context_id
                && state.context_epoch == update.context_epoch;
            if !same_session {
                state.max_rows_seen = 0;
                state.pressed = None;
                self.placed_above = false;
            }
            if update.prediction_mode {
                state.max_rows_seen = state.max_rows_seen.max(rows.len());
            } else {
                state.max_rows_seen = 0;
            }
            state.session_key = Some(key);
            let skin_fp = skin.diag_fingerprint();
            if state.last_logged_skin.as_ref() != Some(&skin_fp) {
                let (pref_skin, pref_theme) = pref_pair.unwrap_or((u8::MAX, u8::MAX));
                crate::diag_log::log_info(
                    "skin",
                    "candidate_skin_applied",
                    &format!(
                        "pref_skin={pref_skin} pref_theme={pref_theme} sys_dark={} client_pid={} {}",
                        crate::candidate_skin::system_dark(),
                        key.0,
                        skin.diag_summary()
                    ),
                );
                state.last_logged_skin = Some(skin_fp);
            }
            state.skin = skin;
            state.rows = rows;
            state.candidate_ids = candidate_ids;
            state.selected_row = update.selected_row.map_or(0, usize::from);
            state.highlight_selection = update.highlight_selection;
            state.prediction_mode = update.prediction_mode;
            state.has_prev_page = update.has_prev_page;
            state.has_next_page = update.has_next_page;
            state.preedit = update.preedit;
            state.context_id = update.context_id;
            state.context_epoch = update.context_epoch;
            state.generation = update.generation;
            state.revision = update.revision;
            state.pending = update.phase == CandidateUiPhase::Pending;
            state.waiting_hint = waiting_hint;
            state.rerank_preview = rerank_preview;
            if !same_session {
                state.fonts = None;
            }
        }
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
        let anchor = RECT {
            left: update.anchor_rect[0],
            top: update.anchor_rect[1],
            right: update.anchor_rect[2],
            bottom: update.anchor_rect[3],
        };
        let host_window = if update.host_hwnd != 0 {
            let hwnd = HWND(update.host_hwnd as *mut c_void);
            unsafe { IsWindow(Some(hwnd)) }.as_bool().then_some(hwnd)
        } else {
            None
        };
        self.anchor_rect = Some(anchor);
        self.anchor_root_dpi = Some(crate::dpi_util::monitor_dpi(unsafe {
            MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST)
        }));
        self.track_host_window(host_window);
        self.position(anchor);
    }

    fn track_host_window(&mut self, host_window: Option<HWND>) {
        let root = host_window.and_then(|window| {
            if window.is_invalid() {
                return None;
            }
            let root = unsafe { GetAncestor(window, GA_ROOT) };
            (!root.is_invalid()).then_some(root)
        });
        self.anchor_root = root;
        self.anchor_root_rect = root.and_then(window_rect);
        if let Some(root) = root {
            self.anchor_root_dpi = Some(crate::dpi_util::monitor_dpi(unsafe {
                MonitorFromWindow(root, MONITOR_DEFAULTTONEAREST)
            }));
        }
        if self
            .host_location_hook
            .as_ref()
            .is_some_and(|hook| Some(hook.root) == root)
        {
            return;
        }
        self.host_location_hook = None;
        if let Some(root) = root {
            self.host_location_hook = HostLocationHook::install(
                root,
                self.hwnd,
                self.state.borrow().host_location_pending.clone(),
            );
        }
    }

    fn reposition_from_host_drag(&mut self) {
        let Some(base_anchor) = self.anchor_rect else {
            return;
        };
        let (Some(root), Some(base_root)) = (self.anchor_root, self.anchor_root_rect) else {
            return;
        };
        if !unsafe { IsWindow(Some(root)) }.as_bool() {
            if let Some(key) = self.state.borrow().session_key {
                self.hub.clear_active_if(key);
            }
            self.hide();
            return;
        }
        let Some(now_root) = window_rect(root) else {
            return;
        };
        let base_dpi = self
            .anchor_root_dpi
            .unwrap_or_else(|| crate::dpi_util::monitor_dpi(unsafe {
                MonitorFromRect(&base_anchor, MONITOR_DEFAULTTONEAREST)
            }));
        let now_dpi = crate::dpi_util::monitor_dpi(unsafe {
            MonitorFromWindow(root, MONITOR_DEFAULTTONEAREST)
        });
        let shifted = scale_host_drag_anchor(base_anchor, base_root, base_dpi, now_root, now_dpi);
        self.position(shifted);
    }

    fn dpi_for_target_monitor(&mut self, target: HMONITOR) -> u32 {
        let current = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONULL) };
        if current != target {
            self.placed_above = false;
        }
        crate::dpi_util::monitor_dpi(target)
    }

    fn position(&mut self, anchor: RECT) {
        self.position_with_dpi(anchor, None);
    }

    fn position_with_dpi(&mut self, anchor: RECT, forced_dpi: Option<u32>) {
        if anchor.left == anchor.right && anchor.top == anchor.bottom {
            self.hide();
            return;
        }
        let monitor = unsafe { MonitorFromRect(&anchor, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFOEXW {
            monitorInfo: MONITORINFO {
                cbSize: size_of::<MONITORINFOEXW>() as u32,
                ..Default::default()
            },
            ..Default::default()
        };
        if monitor.is_invalid()
            || !unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) }.as_bool()
        {
            self.hide();
            return;
        }
        let refresh_rate_hz = monitor_refresh_rate(&info);
        self.state.borrow_mut().host_refresh_rate_hz = refresh_rate_hz;
        if let Some(hook) = self.host_location_hook.as_ref() {
            hook.set_refresh_rate(refresh_rate_hz);
        }
        let work = info.monitorInfo.rcWork;
        let dpi = forced_dpi.unwrap_or_else(|| self.dpi_for_target_monitor(monitor));
        let dpi_changed = {
            let mut state = self.state.borrow_mut();
            let changed = state.active_dpi != dpi;
            state.active_dpi = dpi;
            if changed {
                state.fonts = None;
            }
            changed
        };
        let max_client_width = (work.right - work.left - scale_metric(8, dpi)).max(1);
        let (
            metrics,
            flip_metrics,
            actual_rows,
            target_display_rows,
            horizontal,
            corner,
            corner_radius,
            border_color,
        ) = {
            let mut state = self.state.borrow_mut();
            let eff_dpi = state.skin.effective_dpi(dpi);
            let actual_rows = state.rows.len();
            let full_rows = state.page_size.max(actual_rows).max(1);
            let mut metrics =
                CandidateMetrics::for_comparison(actual_rows, dpi, &state.skin, &state.preedit);
            let mut flip_metrics =
                CandidateMetrics::for_comparison(full_rows, dpi, &state.skin, &state.preedit);
            let target_display_rows = vertical_display_rows(
                actual_rows,
                state.page_size,
                state.max_rows_seen,
                state.prediction_mode,
                true,
            );
            if state.skin.horizontal {
                if let Some(fonts) = state.ensure_fonts(dpi) {
                    let hlayout = candidate_render::layout_horizontal(
                        &state.rows,
                        &state.preedit,
                        state.waiting_hint,
                        state.has_prev_page || state.has_next_page,
                        state.prediction_mode,
                        eff_dpi,
                        Some(max_client_width),
                        &state.skin,
                        &fonts,
                    );
                    metrics.client_width = hlayout.client_width;
                    metrics.client_height = hlayout.client_height;
                    metrics.header_height = hlayout.header_height;
                    metrics.content_top = hlayout.content_top;
                    metrics.row_height = hlayout.row_height;
                    metrics.gap = hlayout.gap;
                }
                metrics.client_width = metrics.client_width.min(max_client_width);
                flip_metrics = metrics;
            } else {
                if let Some(hint) = state.waiting_hint {
                    metrics.client_width = metrics.client_width.max(scale_metric(
                        waiting_hint_logical_width(&state.skin, &state.preedit, hint),
                        eff_dpi,
                    ));
                }
                metrics.client_width = metrics.client_width.min(max_client_width);
                flip_metrics.client_width = metrics.client_width;
            }
            let corner = state.skin.window_corner;
            let corner_radius = scale_metric(state.skin.corner_radius, eff_dpi);
            let border_color = state.skin.border;
            (
                metrics,
                flip_metrics,
                actual_rows,
                target_display_rows,
                state.skin.horizontal,
                corner,
                corner_radius,
                border_color,
            )
        };
        let Some((_, flip_height)) = candidate_outer_size(flip_metrics, dpi) else {
            self.hide();
            return;
        };
        let unflip_margin = metrics.row_height.saturating_mul(2);
        let above = should_place_above(
            anchor,
            work,
            flip_height,
            metrics.gap,
            unflip_margin,
            self.placed_above,
        );
        self.placed_above = above;
        let final_metrics = if above && !horizontal {
            let chrome_h = flip_height.saturating_sub(flip_metrics.client_height);
            let base_h = chrome_h
                .saturating_add(metrics.padding.saturating_mul(2))
                .saturating_add(metrics.header_height);
            let available_above = anchor
                .top
                .saturating_sub(metrics.gap)
                .saturating_sub(work.top);
            let capped_rows = cap_vertical_rows_above(
                actual_rows,
                target_display_rows,
                available_above,
                base_h,
                metrics.row_height,
            );
            let mut above_metrics = {
                let state = self.state.borrow();
                CandidateMetrics::for_comparison(capped_rows, dpi, &state.skin, &state.preedit)
            };
            above_metrics.client_width = metrics.client_width;
            above_metrics
        } else {
            metrics
        };
        let Some((width, height)) = candidate_outer_size(final_metrics, dpi) else {
            self.hide();
            return;
        };
        let Some(rect) = place_candidate_directed(anchor, work, width, height, final_metrics.gap, above) else {
            self.hide();
            return;
        };
        let mut current_rect = RECT::default();
        let geometry_unchanged = self.positioned
            && unsafe { GetWindowRect(self.hwnd, &mut current_rect) }.is_ok()
            && current_rect == rect;
        let desired_shape = (width, height, corner, corner_radius, border_color);
        let shape_changed = self.applied_shape != Some(desired_shape);
        if !geometry_unchanged {
            let _guard = PositionReentrancyGuard::enter();
            if unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    rect.left,
                    rect.top,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                )
            }
            .is_ok()
            {
                apply_window_shape(
                    self.hwnd,
                    width,
                    height,
                    corner,
                    corner_radius,
                    border_color,
                );
                self.applied_shape = Some(desired_shape);
                self.positioned = true;
            } else {
                self.hide();
                return;
            }
        } else if shape_changed {
            apply_window_shape(
                self.hwnd,
                width,
                height,
                corner,
                corner_radius,
                border_color,
            );
            self.applied_shape = Some(desired_shape);
        }
        if dpi_changed || !geometry_unchanged || shape_changed {
            let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
        }
        self.show_at_current_position();
    }

    fn on_external_dpi_changed(&mut self, new_dpi: u32, lparam: LPARAM) {
        {
            let mut state = self.state.borrow_mut();
            state.active_dpi = new_dpi;
            state.fonts = None;
        }
        if self.anchor_root.is_some() && self.anchor_root_rect.is_some() {
            self.reposition_from_host_drag();
        } else if let Some(anchor) = self.anchor_rect {
            self.position_with_dpi(anchor, Some(new_dpi));
        } else {
            apply_dpi_suggested_rect(self.hwnd, lparam);
        }
    }

    fn show_at_current_position(&mut self) {
        if !self.watch_timer_armed {
            let timer = unsafe {
                SetTimer(
                    Some(self.hwnd),
                    FOREGROUND_WATCH_TIMER_ID,
                    FOREGROUND_WATCH_MS,
                    None,
                )
            };
            self.watch_timer_armed = timer != 0;
        }
        if self.shown {
            return;
        }
        if unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            )
        }
        .is_ok()
        {
            self.shown = true;
        }
    }

    fn hide_only_window(&mut self) {
        self.state.borrow_mut().pressed = None;
        unsafe {
            release_capture_if_owned(self.hwnd);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
        self.shown = false;
    }

    fn hide(&mut self) {
        self.positioned = false;
        self.placed_above = false;
        self.applied_shape = None;
        self.anchor_rect = None;
        self.anchor_root = None;
        self.anchor_root_rect = None;
        self.anchor_root_dpi = None;
        self.host_location_hook = None;
        if self.watch_timer_armed {
            let _ = unsafe { KillTimer(Some(self.hwnd), FOREGROUND_WATCH_TIMER_ID) };
            self.watch_timer_armed = false;
        }
        self.hide_only_window();
    }
}

impl Drop for HostedCandidateWindow {
    fn drop(&mut self) {
        self.hide();
        let _ = unsafe { KillTimer(Some(self.hwnd), HOST_LOCATION_TIMER_ID) };
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

fn convert_rerank_preview(preview: &RerankPreviewPayload) -> ContextPreview {
    let entries = preview
        .candidates
        .iter()
        .zip(preview.primary_ranks.iter())
        .map(|(candidate, &primary_rank)| ContextPreviewEntry {
            partial: false,
            text: candidate.text.clone(),
            score: candidate.score,
            original_rank: usize::from(primary_rank),
            consumed_input_bytes: candidate.consumed_input_bytes,
        })
        .collect();
    ContextPreview {
        state: ContextPreviewState::Ready,
        entries,
    }
}

fn presentation_annotation(annotation: &str, preedit: &str) -> String {
    if annotation == "补全" {
        return format!("补全: {preedit}");
    }
    annotation
        .strip_prefix("补全 ")
        .map_or_else(|| annotation.to_owned(), |value| format!("补全: {value}"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AnnotationLines<'a> {
    pub(crate) label: &'a str,
    pub(crate) detail: Option<&'a str>,
}

pub(crate) fn annotation_lines(annotation: &str) -> AnnotationLines<'_> {
    let annotation = annotation.trim();
    let split = annotation
        .char_indices()
        .find(|(_, character)| character.is_whitespace())
        .map(|(index, _)| index);
    let Some(split) = split else {
        return AnnotationLines {
            label: annotation,
            detail: None,
        };
    };
    let detail = annotation[split..].trim();
    AnnotationLines {
        label: &annotation[..split],
        detail: (!detail.is_empty()).then_some(detail),
    }
}

pub(crate) fn annotation_two_line_rects(row: RECT, dpi: u32, skin: &CandidateSkin) -> (RECT, RECT) {
    let vertical_inset = scale_metric(2, dpi);
    let top = row.top.saturating_add(vertical_inset);
    let bottom = row.bottom.saturating_sub(vertical_inset);
    let label_bottom = top
        .saturating_add(scale_metric(
            skin.annotation_font_size.saturating_add(2),
            dpi,
        ))
        .min(bottom);
    (
        RECT {
            left: row.left,
            top,
            right: row.right,
            bottom: label_bottom,
        },
        RECT {
            left: row.left,
            top: label_bottom,
            right: row.right,
            bottom,
        },
    )
}

pub(crate) fn preedit_preview(preedit: &str) -> String {
    let chars: Vec<char> = preedit.chars().collect();
    if chars.len() <= 2 {
        return preedit.to_owned();
    }
    let head: String = chars.iter().take(2).collect();
    let tail: String = chars.iter().skip(2).take(3).collect();
    format!("{head} · {tail}…")
}

fn candidate_row_at_y_with_skin(
    y: i32,
    dpi: u32,
    row_count: usize,
    skin: &CandidateSkin,
) -> Option<usize> {
    let metrics = CandidateMetrics::for_skin(row_count, dpi, skin);
    let relative = y.checked_sub(metrics.content_top)?;
    if relative < 0 {
        return None;
    }
    let row = usize::try_from(relative / metrics.row_height).ok()?;
    (row < row_count).then_some(row)
}

fn candidate_row_at_point_with_skin(
    x: i32,
    y: i32,
    dpi: u32,
    row_count: usize,
    client: RECT,
    skin: &CandidateSkin,
) -> Option<usize> {
    if x < client.left || x >= client.right || y < client.top || y >= client.bottom {
        return None;
    }
    candidate_row_at_y_with_skin(y.saturating_sub(client.top), dpi, row_count, skin)
}

pub(crate) const fn corner_preference(corner: WindowCorner) -> DWM_WINDOW_CORNER_PREFERENCE {
    match corner {
        WindowCorner::Round => DWMWCP_ROUND,
        WindowCorner::RoundSmall => DWMWCP_ROUNDSMALL,
        WindowCorner::Square => DWMWCP_DONOTROUND,
    }
}

fn apply_window_shape(
    hwnd: HWND,
    width: i32,
    height: i32,
    corner: WindowCorner,
    radius: i32,
    border_color: COLORREF,
) {
    let corner_preference = corner_preference(corner);
    let corner_result = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const corner_preference).cast(),
            u32::try_from(size_of::<DWM_WINDOW_CORNER_PREFERENCE>()).unwrap_or(u32::MAX),
        )
    };
    if corner_result.is_ok() {
        let border = border_color.0;
        let border_result = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&raw const border).cast(),
                u32::try_from(size_of::<u32>()).unwrap_or(u32::MAX),
            )
        };
        if let Err(error) = border_result {
            crate::diag_log::log_warn(
                "paint",
                "dwm_border_failed",
                &format!("hresult=0x{:08X}", error.code().0 as u32),
            );
        }
        unsafe { SetWindowRgn(hwnd, None, true) };
        return;
    }
    if let Err(error) = corner_result {
        crate::diag_log::log_warn(
            "paint",
            "dwm_corner_failed",
            &format!("hresult=0x{:08X}", error.code().0 as u32),
        );
    }
    if radius <= 0 {
        unsafe { SetWindowRgn(hwnd, None, true) };
        return;
    }
    let region = unsafe {
        CreateRoundRectRgn(
            0,
            0,
            width.saturating_add(1),
            height.saturating_add(1),
            radius.saturating_mul(2),
            radius.saturating_mul(2),
        )
    };
    if region.is_invalid() {
        return;
    }
    if unsafe { SetWindowRgn(hwnd, Some(region), true) } == 0 {
        let _ = unsafe { DeleteObject(HGDIOBJ(region.0)) };
    }
}

thread_local! {
    static ACTIVE_UI_WINDOW: RefCell<*mut HostedCandidateWindow> = const { RefCell::new(std::ptr::null_mut()) };
    static IN_CANDIDATE_POSITION: Cell<bool> = const { Cell::new(false) };
}

struct PositionReentrancyGuard {
    previous: bool,
}
impl PositionReentrancyGuard {
    fn enter() -> Self {
        let previous = IN_CANDIDATE_POSITION.with(|flag| flag.replace(true));
        Self { previous }
    }
}
impl Drop for PositionReentrancyGuard {
    fn drop(&mut self) {
        IN_CANDIDATE_POSITION.with(|flag| flag.set(self.previous));
    }
}

fn scale_host_drag_anchor(
    base_anchor: RECT,
    base_root: RECT,
    base_dpi: u32,
    now_root: RECT,
    now_dpi: u32,
) -> RECT {
    let base_dpi = base_dpi.max(1);
    let now_dpi = now_dpi.max(1);
    let scale_rel = |rel: i32| -> i32 {
        if now_dpi == base_dpi {
            rel
        } else {
            let num = i64::from(rel) * i64::from(now_dpi);
            let half = i64::from(base_dpi / 2);
            let scaled = if num >= 0 {
                (num + half) / i64::from(base_dpi)
            } else {
                (num - half) / i64::from(base_dpi)
            };
            i32::try_from(scaled).unwrap_or(rel)
        }
    };
    RECT {
        left: now_root
            .left
            .saturating_add(scale_rel(base_anchor.left.saturating_sub(base_root.left))),
        top: now_root
            .top
            .saturating_add(scale_rel(base_anchor.top.saturating_sub(base_root.top))),
        right: now_root
            .left
            .saturating_add(scale_rel(base_anchor.right.saturating_sub(base_root.left))),
        bottom: now_root
            .top
            .saturating_add(scale_rel(base_anchor.bottom.saturating_sub(base_root.top))),
    }
}
struct WindowPtrReset;
impl WindowPtrReset {
    fn set(ptr: *mut HostedCandidateWindow) -> Self {
        ACTIVE_UI_WINDOW.with(|slot| *slot.borrow_mut() = ptr);
        Self
    }
}
impl Drop for WindowPtrReset {
    fn drop(&mut self) {
        ACTIVE_UI_WINDOW.with(|slot| *slot.borrow_mut() = std::ptr::null_mut());
    }
}

thread_local! {
    static ACTIVE_UI_BORROWED: Cell<bool> = const { Cell::new(false) };
}

struct ActiveUiBorrowGuard;
impl Drop for ActiveUiBorrowGuard {
    fn drop(&mut self) {
        ACTIVE_UI_BORROWED.with(|flag| flag.set(false));
    }
}

fn with_active_window(call: impl FnOnce(&mut HostedCandidateWindow)) {
    let ptr = ACTIVE_UI_WINDOW.with(|slot| *slot.borrow());
    if ptr.is_null() {
        return;
    }
    let already_borrowed = ACTIVE_UI_BORROWED.with(|flag| flag.replace(true));
    if already_borrowed {
        return;
    }
    let _guard = ActiveUiBorrowGuard;
    // SAFETY: only accessed on the owning GUI thread while the window is live and not re-entered.
    call(unsafe { &mut *ptr });
}

unsafe extern "system" fn candidate_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match catch_unwind(AssertUnwindSafe(|| {
        if message == WM_NCCREATE {
            let create = lparam.0 as *const CREATESTRUCTW;
            if create.is_null() {
                return LRESULT(0);
            }
            let state = unsafe { (*create).lpCreateParams } as isize;
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state) };
            return LRESULT(1);
        }
        if message == WM_NCDESTROY {
            clear_pressed(hwnd, false);
            clear_host_location_pending(hwnd);
            let _ = unsafe { KillTimer(Some(hwnd), HOST_LOCATION_TIMER_ID) };
            let _ = unsafe { KillTimer(Some(hwnd), FOREGROUND_WATCH_TIMER_ID) };
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        if message == WM_MOUSEACTIVATE {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        if message == WM_LBUTTONDOWN {
            mouse_down(hwnd, lparam);
            return LRESULT(0);
        }
        if message == WM_LBUTTONUP {
            mouse_up(hwnd, lparam);
            return LRESULT(0);
        }
        if message == WM_CAPTURECHANGED || message == WM_CANCELMODE {
            clear_pressed(hwnd, message == WM_CANCELMODE);
            return LRESULT(0);
        }
        if message == WM_DPICHANGED {
            if !IN_CANDIDATE_POSITION.with(Cell::get) {
                let new_dpi = crate::dpi_util::wparam_dpi(wparam, hwnd);
                with_active_window(|win| win.on_external_dpi_changed(new_dpi, lparam));
            }
            return LRESULT(0);
        }
        if message == WM_HOSTED_CANDIDATE_SYNC {
            with_active_window(|win| win.sync_from_hub());
            return LRESULT(0);
        }
        if message == WM_HOSTED_CANDIDATE_REFRESH_SKIN {
            with_active_window(|win| win.refresh_skin_from_hub("config_changed"));
            return LRESULT(0);
        }
        if message == WM_HOSTED_CANDIDATE_STOP {
            with_active_window(|win| win.hide());
            unsafe { windows::Win32::UI::WindowsAndMessaging::PostQuitMessage(0) };
            return LRESULT(0);
        }
        if message == WM_CANDIDATE_HOST_LOCATION_IMMEDIATE {
            clear_host_location_pending(hwnd);
            with_active_window(|win| win.reposition_from_host_drag());
            return LRESULT(0);
        }
        if message == WM_CANDIDATE_HOST_LOCATION_TRAILING {
            arm_host_location_refresh(hwnd);
            return LRESULT(0);
        }
        if message == WM_TIMER && wparam.0 == HOST_LOCATION_TIMER_ID {
            let _ = unsafe { KillTimer(Some(hwnd), HOST_LOCATION_TIMER_ID) };
            clear_host_location_pending(hwnd);
            mark_host_location_refresh(hwnd);
            with_active_window(|win| win.reposition_from_host_drag());
            return LRESULT(0);
        }
        if message == WM_TIMER && wparam.0 == FOREGROUND_WATCH_TIMER_ID {
            with_active_window(|win| {
                if !win.hub.has_visible_session() {
                    win.hide();
                }
            });
            return LRESULT(0);
        }
        if matches!(
            message,
            WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_SETTINGCHANGE | WM_FONTCHANGE
        ) {
            if message == WM_FONTCHANGE {
                crate::system_fonts::refresh_system_fonts();
                let state_ptr = window_state_ptr(hwnd);
                if !state_ptr.is_null()
                    && let Ok(mut state) = unsafe { (&*state_ptr).try_borrow_mut() }
                {
                    state.fonts = None;
                }
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            } else {
                let trigger = match message {
                    WM_THEMECHANGED => "wm_themechanged",
                    WM_SYSCOLORCHANGE => "wm_syscolorchange",
                    _ => "wm_settingchange",
                };
                with_active_window(|win| win.refresh_skin_from_hub(trigger));
            }
            return LRESULT(0);
        }
        if message == WM_ERASEBKGND {
            return LRESULT(1);
        }
        if message == WM_PAINT {
            paint_window(hwnd);
            return LRESULT(0);
        }
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    })) {
        Ok(result) => result,
        Err(_) => {
            crate::diag_log::log_error("paint", "wnd_proc_panic", &format!("msg=0x{message:x}"));
            let _ = catch_unwind(AssertUnwindSafe(|| clear_pressed(hwnd, true)));
            LRESULT(0)
        }
    }
}

fn mouse_down(hwnd: HWND, lparam: LPARAM) {
    let state_ptr = window_state_ptr(hwnd);
    if state_ptr.is_null() {
        return;
    }
    let Some(client) = client_rect(hwnd) else {
        return;
    };
    let (x, y) = mouse_point(lparam);
    let action = unsafe {
        let mut state = (&*state_ptr).borrow_mut();
        let dpi = if state.active_dpi >= 96 {
            state.active_dpi
        } else {
            crate::dpi_util::window_dpi(hwnd)
        };
        let hit = state.candidate_at_point(x, y, dpi, client);
        let Some((row_idx, candidate_id)) = hit else {
            return;
        };
        let Some(session_key) = state.session_key else {
            return;
        };
        state.selected_row = row_idx;
        state.highlight_selection = true;
        state.pressed = Some(PressedCandidate {
            session_key,
            context_id: state.context_id,
            context_epoch: state.context_epoch,
            generation: state.generation,
            candidate_id,
        });
        (
            state.hub.clone(),
            session_key,
            CandidateUiActionPayload {
                kind: CandidateUiActionKind::Select,
                frontend_session_id: session_key.1,
                context_id: state.context_id,
                context_epoch: state.context_epoch,
                generation: state.generation,
                candidate_id,
            },
        )
    };
    let _ = unsafe { SetCapture(hwnd) };
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
    action.0.push_action(action.1, action.2);
}

fn mouse_up(hwnd: HWND, lparam: LPARAM) {
    let state_ptr = window_state_ptr(hwnd);
    if state_ptr.is_null() {
        release_capture_if_owned(hwnd);
        return;
    }
    let Some(client) = client_rect(hwnd) else {
        release_capture_if_owned(hwnd);
        return;
    };
    let (x, y) = mouse_point(lparam);
    let action = unsafe {
        let mut state = (&*state_ptr).borrow_mut();
        let dpi = if state.active_dpi >= 96 {
            state.active_dpi
        } else {
            crate::dpi_util::window_dpi(hwnd)
        };
        let hit = state.candidate_at_point(x, y, dpi, client);
        let pressed = state.pressed.take();
        pressed.and_then(|pressed| {
            let same_hit = hit.is_some_and(|(_, id)| id == pressed.candidate_id);
            (same_hit && state.matches(pressed)).then(|| {
                (
                    state.hub.clone(),
                    pressed.session_key,
                    CandidateUiActionPayload {
                        kind: CandidateUiActionKind::SelectAndFinalize,
                        frontend_session_id: pressed.session_key.1,
                        context_id: pressed.context_id,
                        context_epoch: pressed.context_epoch,
                        generation: pressed.generation,
                        candidate_id: pressed.candidate_id,
                    },
                )
            })
        })
    };
    release_capture_if_owned(hwnd);
    if let Some((hub, key, payload)) = action {
        hub.push_action(key, payload);
    }
}

fn clear_pressed(hwnd: HWND, release_capture: bool) {
    let state_ptr = window_state_ptr(hwnd);
    if !state_ptr.is_null() {
        unsafe { (&*state_ptr).borrow_mut().pressed = None };
    }
    if release_capture {
        release_capture_if_owned(hwnd);
    }
}

fn release_capture_if_owned(hwnd: HWND) {
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
}

fn apply_dpi_suggested_rect(hwnd: HWND, lparam: LPARAM) {
    let suggested = lparam.0 as *const RECT;
    if suggested.is_null() {
        return;
    }
    clear_pressed(hwnd, true);
    let rect = unsafe { *suggested };
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            rect.left,
            rect.top,
            rect.right.saturating_sub(rect.left),
            rect.bottom.saturating_sub(rect.top),
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER,
        )
    };
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

fn arm_host_location_refresh(hwnd: HWND) {
    let interval = host_refresh_rate(hwnd)
        .map(trailing_refresh_timer_ms)
        .unwrap_or_else(|| trailing_refresh_timer_ms(DEFAULT_REFRESH_RATE_HZ));
    let timer = unsafe { SetTimer(Some(hwnd), HOST_LOCATION_TIMER_ID, interval, None) };
    if timer == 0 {
        clear_host_location_pending(hwnd);
        with_active_window(|win| win.reposition_from_host_drag());
    }
}

fn host_refresh_rate(hwnd: HWND) -> Option<u32> {
    let state_ptr = window_state_ptr(hwnd);
    if state_ptr.is_null() {
        return None;
    }
    Some(unsafe { (&*state_ptr).borrow().host_refresh_rate_hz })
}

fn mark_host_location_refresh(hwnd: HWND) {
    if let Ok(mut targets) = HOST_HOOK_TARGETS.lock()
        && let Some(target) = targets
            .iter_mut()
            .find(|target| target.candidate == hwnd.0 as usize)
    {
        target.last_refresh_request = Instant::now();
    }
}

fn clear_host_location_pending(hwnd: HWND) {
    let state_ptr = window_state_ptr(hwnd);
    if state_ptr.is_null() {
        return;
    }
    unsafe {
        (&*state_ptr)
            .borrow()
            .host_location_pending
            .store(false, Ordering::Release);
    }
}

fn window_state_ptr(hwnd: HWND) -> *const RefCell<WindowState> {
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<WindowState> }
}

fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }
        .is_ok()
        .then_some(rect)
}

fn client_rect(hwnd: HWND) -> Option<RECT> {
    let mut client = RECT::default();
    unsafe { GetClientRect(hwnd, &mut client) }
        .is_ok()
        .then_some(client)
}

fn mouse_point(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 as u16 as i16) as i32;
    let y = ((lparam.0 >> 16) as u16 as i16) as i32;
    (x, y)
}

struct PaintSession {
    hwnd: HWND,
    paint: PAINTSTRUCT,
    target: HDC,
}

impl PaintSession {
    fn begin(hwnd: HWND) -> Option<Self> {
        let mut paint = PAINTSTRUCT::default();
        let target = unsafe { BeginPaint(hwnd, &mut paint) };
        (!target.is_invalid()).then_some(Self {
            hwnd,
            paint,
            target,
        })
    }
}

impl Drop for PaintSession {
    fn drop(&mut self) {
        let _ = unsafe { EndPaint(self.hwnd, &self.paint) };
    }
}

fn paint_window(hwnd: HWND) {
    let Some(paint) = PaintSession::begin(hwnd) else {
        crate::diag_log::log_warn("paint", "begin_paint_failed", "");
        return;
    };
    let Some(client) = client_rect(hwnd) else {
        crate::diag_log::log_warn("paint", "client_rect_failed", "");
        return;
    };
    let fallback_dpi = crate::dpi_util::window_dpi(hwnd);
    let state_ptr = window_state_ptr(hwnd);
    let mut fallback_reason: Option<&'static str> = None;
    let prepared = if state_ptr.is_null() {
        fallback_reason = Some("null_state_ptr");
        None
    } else {
        match unsafe { (&*state_ptr).try_borrow_mut() } {
            Err(_) => {
                fallback_reason = Some("state_borrow_busy");
                None
            }
            Ok(mut state) => {
                let dpi = if state.active_dpi >= 96 {
                    state.active_dpi
                } else {
                    fallback_dpi
                };
                let fonts = match state.fonts.as_ref() {
                    Some(fonts) if fonts.matches(&state.skin, dpi) => Some(Rc::clone(fonts)),
                    _ => match FontSet::new(&state.skin, dpi) {
                        Some(created) => {
                            let fonts = Rc::new(created);
                            state.fonts = Some(Rc::clone(&fonts));
                            Some(fonts)
                        }
                        None => {
                            fallback_reason = Some("font_set_failed");
                            if state.last_paint_fallback != Some("font_set_failed") {
                                state.last_paint_fallback = Some("font_set_failed");
                                crate::diag_log::log_warn(
                                    "paint",
                                    "paint_blank_fallback",
                                    &format!("reason=font_set_failed dpi={dpi} {}", state.skin.diag_summary()),
                                );
                            }
                            None
                        }
                    },
                };
                if let Some(fonts) = fonts {
                    state.last_paint_fallback = None;
                    Some((
                        dpi,
                        state.rows.clone(),
                        state.highlight_selection.then_some(state.selected_row),
                        state.preedit.clone(),
                        state.skin.clone(),
                        state.rerank_preview.clone(),
                        state.waiting_hint,
                        state.prediction_mode,
                        state.has_prev_page,
                        state.has_next_page,
                        fonts,
                    ))
                } else {
                    None
                }
            }
        }
    };
    match prepared {
        Some((
            dpi,
            rows,
            selected_row,
            preedit,
            skin,
            rerank_preview,
            waiting_hint,
            prediction_mode,
            has_prev_page,
            has_next_page,
            fonts,
        )) => candidate_render::paint(
            paint.target,
            client,
            dpi,
            &PaintView {
                rows: &rows,
                selected_row,
                preedit: &preedit,
                skin: &skin,
                rerank_preview: rerank_preview.as_ref(),
                waiting_hint,
                prediction_mode,
                has_prev_page,
                has_next_page,
            },
            &fonts,
        ),
        None => {
            if let Some(reason) = fallback_reason
                && reason != "font_set_failed"
            {
                crate::diag_log::log_warn(
                    "paint",
                    "paint_blank_fallback",
                    &format!("reason={reason} dpi={fallback_dpi}"),
                );
            }
            candidate_render::paint_blank(paint.target, client, &CandidateSkin::default());
        }
    }
}

#[cfg(test)]
#[path = "candidate_gallery_tests.rs"]
mod gallery_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use ime_ipc_protocol::CandidateUiRowPayload;

    fn sample_update(session_id: u64, phase: CandidateUiPhase, host_hwnd: u64) -> CandidateUiUpdatePayload {
        CandidateUiUpdatePayload {
            frontend_session_id: session_id,
            thread_id: 1,
            context_id: 2,
            context_epoch: 3,
            generation: 4,
            revision: 5,
            phase,
            host_hwnd,
            anchor_rect: [100, 100, 102, 120],
            prediction_mode: false,
            highlight_selection: true,
            has_prev_page: false,
            has_next_page: false,
            selected_row: Some(0),
            waiting_hint: CandidateUiWaitingHint::None,
            preedit: "ni'hao".to_owned(),
            rows: vec![CandidateUiRowPayload {
                number: 1,
                candidate_id: 77,
                partial: false,
                text: "你好".to_owned(),
                annotation: None,
                subtitle: None,
            }],
            rerank_preview: None,
        }
    }

    #[test]
    fn hub_rejects_spoofed_host_hwnd_wakes_click_waiter_and_clears_on_disconnect() {
        let hub = HostedCandidateHub::new(None, None);
        // Use an HWND value that cannot belong to pid 999999.
        hub.apply_update(999_999, sample_update(10, CandidateUiPhase::Show, 0xFFFF_1234));
        assert_eq!(hub.active_session_for_test(), Some((999_999, 10)));
        assert_eq!(hub.host_hwnd_for_test(999_999, 10), Some(0));

        let wait_hub = hub.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let waiter = thread::spawn(move || {
            wait_hub.wait_action(
                999_999,
                CandidateUiActionWaitPayload {
                    frontend_session_id: 10,
                    thread_id: 1,
                    wait_timeout_ms: 2_000,
                },
                &stop_flag,
            )
        });
        thread::sleep(Duration::from_millis(20));
        let expected = CandidateUiActionPayload {
            kind: CandidateUiActionKind::SelectAndFinalize,
            frontend_session_id: 10,
            context_id: 2,
            context_epoch: 3,
            generation: 4,
            candidate_id: 77,
        };
        hub.push_action((999_999, 10), expected);
        assert_eq!(waiter.join().unwrap(), expected);

        hub.client_disconnected(999_999, 0);
        assert_eq!(hub.active_session_for_test(), None);
        assert_eq!(hub.host_hwnd_for_test(999_999, 10), None);
    }

    #[test]
    fn hide_clears_session_and_wakes_blocked_waiter_promptly() {
        let hub = HostedCandidateHub::new(None, None);
        hub.apply_update(888_888, sample_update(20, CandidateUiPhase::Show, 0));
        let wait_hub = hub.clone();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let waiter = thread::spawn(move || {
            wait_hub.wait_action(
                888_888,
                CandidateUiActionWaitPayload {
                    frontend_session_id: 20,
                    thread_id: 1,
                    wait_timeout_ms: 5_000,
                },
                &stop_flag,
            )
        });
        thread::sleep(Duration::from_millis(25));
        let start = Instant::now();
        hub.apply_update(888_888, sample_update(20, CandidateUiPhase::Hide, 0));
        let reply = waiter.join().unwrap();
        assert_eq!(reply.kind, CandidateUiActionKind::None);
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "Hide must wake wait_action immediately instead of waiting for timeout"
        );
        assert_eq!(hub.active_session_for_test(), None);
        assert_eq!(hub.host_hwnd_for_test(888_888, 20), None);
    }

    #[test]
    fn uwp_focus_pid_matches_foreground_application_frame() {
        let uwp_frame_fg = ForegroundContext {
            root_hwnd: 0x1234,
            root_pid: 100, // ApplicationFrameHost
            focus_pid: Some(200), // Embedded Settings / Store UWP process
        };
        assert!(session_matches_foreground(200, 0, 999, &uwp_frame_fg));
        assert!(!session_matches_foreground(300, 0, 999, &uwp_frame_fg));
    }

    #[test]
    fn host_drag_anchor_scales_relative_offset_across_mixed_dpi_monitors() {
        let base_root = RECT {
            left: 100,
            top: 100,
            right: 1700,
            bottom: 1100,
        };
        let base_anchor = RECT {
            left: 500,
            top: 400,
            right: 504,
            bottom: 440,
        };
        let now_root = RECT {
            left: 2560,
            top: 0,
            right: 3360,
            bottom: 500,
        };
        let scaled = scale_host_drag_anchor(base_anchor, base_root, 192, now_root, 96);
        assert_eq!(
            scaled,
            RECT {
                left: 2760,
                top: 150,
                right: 2762,
                bottom: 170,
            }
        );
    }

    #[test]
    fn old_connection_disconnect_does_not_clear_reconnected_session() {
        let hub = HostedCandidateHub::new(None, None);
        let pid = 777_777;
        hub.apply_update_for_connection(pid, 1, sample_update(10, CandidateUiPhase::Show, 0));
        assert_eq!(hub.active_session_for_test(), Some((pid, 10)));

        // Reconnect from the same client process on connection 2 takes over the session.
        hub.apply_update_for_connection(pid, 2, sample_update(10, CandidateUiPhase::Show, 0));
        assert_eq!(hub.active_session_for_test(), Some((pid, 10)));

        // A late Hide or Show frame still queued on old connection 1 must not clobber connection 2.
        hub.apply_update_for_connection(pid, 1, sample_update(10, CandidateUiPhase::Hide, 0));
        assert_eq!(hub.active_session_for_test(), Some((pid, 10)));
        hub.apply_update_for_connection(pid, 1, sample_update(10, CandidateUiPhase::Show, 0));
        assert_eq!(hub.active_session_for_test(), Some((pid, 10)));

        // Late cleanup of old connection 1 must not tear down connection 2's active window.
        hub.client_disconnected(pid, 1);
        assert_eq!(hub.active_session_for_test(), Some((pid, 10)));

        // Disconnecting the current owner connection 2 clears the session cleanly.
        hub.client_disconnected(pid, 2);
        assert_eq!(hub.active_session_for_test(), None);
    }

    #[test]
    fn refresh_skin_from_hub_resizes_visible_window_and_keeps_hidden_window_closed() {
        let _guard = test_render_guard();
        let temp_dir = std::env::temp_dir().join(format!(
            "cnime-skin-refresh-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&temp_dir).expect("create temp dir");
        let cfg_path = temp_dir.join("input-config.json");
        let mut raw_store = InputConfigStore::open(&cfg_path).expect("open config store");
        let mut initial_doc = raw_store.document();
        initial_doc.preferences.appearance.orientation = 0;
        raw_store
            .replace_document(initial_doc)
            .expect("persist vertical orientation");
        let store = Arc::new(Mutex::new(raw_store));

        let hub = HostedCandidateHub::new(None, Some(Arc::clone(&store)));
        let mut win = HostedCandidateWindow::create(hub).expect("create hosted candidate window");
        {
            let (skin, _) = win.hub.resolve_current_skin();
            let mut state = win.state.borrow_mut();
            state.skin = skin;
            state.preedit = "nihao".to_owned();
            state.rows = ["你好", "你", "拟", "泥", "逆"]
                .into_iter()
                .enumerate()
                .map(|(i, text)| PaintRow {
                    number: i + 1,
                    text: text.to_owned(),
                    partial: i > 0,
                    annotation: None,
                    subtitle: None,
                })
                .collect();
        }
        let anchor = RECT {
            left: 160,
            top: 160,
            right: 162,
            bottom: 180,
        };
        win.anchor_rect = Some(anchor);
        win.position(anchor);
        assert!(win.shown);
        let vert_rect = window_rect(win.hwnd).expect("vertical window rect");
        let vert_w = vert_rect.right - vert_rect.left;
        let vert_h = vert_rect.bottom - vert_rect.top;

        // Live toggle to horizontal orientation must resize the visible HWND immediately.
        {
            let mut s = store.lock().unwrap_or_else(PoisonError::into_inner);
            let mut doc = s.document();
            doc.preferences.appearance.orientation = 1;
            s.replace_document(doc)
                .expect("persist horizontal orientation");
        }
        win.refresh_skin_from_hub("test_toggle_horizontal");
        assert!(win.shown);
        assert!(win.state.borrow().skin.horizontal);
        let horiz_rect = window_rect(win.hwnd).expect("horizontal window rect");
        let horiz_w = horiz_rect.right - horiz_rect.left;
        let horiz_h = horiz_rect.bottom - horiz_rect.top;
        assert!(
            horiz_h < vert_h && horiz_w > vert_w,
            "live orientation refresh must resize HWND from vertical ({vert_w}x{vert_h}) to horizontal ({horiz_w}x{horiz_h})"
        );

        // Refreshing while hidden must not pop the hidden window back open.
        win.hide_only_window();
        assert!(!win.shown);
        {
            let mut s = store.lock().unwrap_or_else(PoisonError::into_inner);
            let mut doc = s.document();
            doc.preferences.appearance.orientation = 0;
            s.replace_document(doc)
                .expect("restore vertical orientation");
        }
        win.refresh_skin_from_hub("test_hidden_refresh");
        assert!(!win.shown);
        assert!(!win.positioned);
        assert!(win.applied_shape.is_none());

        drop(win);
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
