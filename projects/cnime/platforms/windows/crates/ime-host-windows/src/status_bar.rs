use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicIsize, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ime_ipc_protocol::{
    FrontendCommandKind, FrontendCommandPayload, FrontendStatusPayload, TypingCounters,
};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_CLOAKED,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWCP_ROUNDSMALL,
    DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, ClientToScreen, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW,
    CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DRAW_TEXT_FORMAT,
    DT_CENTER, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint,
    FF_DONTCARE, FW_BOLD, FW_NORMAL, FW_SEMIBOLD, FillRect, GetMonitorInfoW, GetTextFaceW,
    HBITMAP, HDC, HFONT, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, MonitorFromRect, MonitorFromWindow, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    PS_SOLID, RoundRect,
    SRCCOPY, SelectObject, SetBkMode, SetDIBitsToDevice, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, RRF_RT_REG_DWORD,
    RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CREATESTRUCTW, CheckMenuRadioItem, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, DrawIconEx, GA_ROOT,
    GUITHREADINFO, GW_HWNDPREV, GWL_EXSTYLE, GWLP_USERDATA, GetAncestor, GetClientRect,
    GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetMessageW, GetSystemMetrics, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HICON, HMENU, HWND_TOPMOST,
    IDC_ARROW, IDOK, IMAGE_ICON, IsWindow, IsWindowVisible, KillTimer, LR_DEFAULTCOLOR,
    LoadCursorW, LoadImageW, MA_NOACTIVATE, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_OKCANCEL,
    MF_BYCOMMAND, MF_CHECKED, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, MessageBoxW, PostMessageW,
    PostQuitMessage, RegisterClassW, SM_MENUDROPALIGNMENT, SPI_SETWORKAREA, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetForegroundWindow, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON, TPM_TOPALIGN,
    TPM_WORKAREA, TPMPARAMS, TrackPopupMenuEx, TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE,
    WM_CANCELMODE, WM_CAPTURECHANGED, WM_CLOSE, WM_CONTEXTMENU, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_ERASEBKGND, WM_FONTCHANGE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_NCCREATE, WM_NCDESTROY, WM_NULL, WM_PAINT, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE,
    WM_THEMECHANGED, WM_TIMER, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Error, PCWSTR, Result, w};

use ime_preferences_windows::skins::{self, WindowCorner};

use crate::speed_readout::{self, PanelLook, ReadoutGeometry};
use crate::typing_speed::{
    DayStats, HISTORY_COLUMNS, SessionKey, SpeedPhase, SpeedSummary, TypingSpeed,
};

const CLASS_NAME: PCWSTR = w!("MaNongIme.HostedStatusBar.v1");
const IDI_PRODUCT: u16 = 101;
const IDI_MODE_CHINESE: u16 = 102;
const IDI_MODE_DIRECT: u16 = 103;
const MENU_CHINESE: u32 = 1;
const MENU_DIRECT: u32 = 2;
const MENU_PUNCTUATION: u32 = 3;
const MENU_SHIFT: u32 = 4;
const MENU_COLLAPSE: u32 = 5;
const MENU_THEME_SYSTEM: u32 = 6;
const MENU_THEME_LIGHT: u32 = 7;
const MENU_THEME_DARK: u32 = 8;
const MENU_EXIT_PREVIEW: u32 = 9;
const MENU_TRADITIONAL: u32 = 10;
const MENU_MORE_SETTINGS: u32 = 11;
const MENU_SHOW_PUNCTUATION: u32 = 12;
const MENU_SHOW_SPEED: u32 = 13;
const MENU_SPEED_SUMMARY: u32 = 14;
const MENU_CLEAR_SPEED: u32 = 15;
const MENU_SHOW_MODE_ICON: u32 = 16;
const MENU_SHOW_MODE_TEXT: u32 = 17;
const MENU_SHOW_SETTINGS: u32 = 18;
const MENU_HORIZONTAL_CANDIDATES: u32 = 19;
const APPEARANCE_KEY: PCWSTR = w!("Software\\MaNongIme\\Appearance");
const THEME_VALUE: PCWSTR = w!("StatusBarTheme");
const LIVE_REFRESH_TIMER_ID: usize = 0x4441_4E47;
const LIVE_REFRESH_MS: u32 = 100;
const FRONTEND_STATUS_TTL: Duration = Duration::from_millis(1_500);
const FRONTEND_COMMAND_TTL: Duration = Duration::from_millis(1_500);
const MAX_FRONTEND_COMMANDS: usize = 8;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct FrontendSessionKey {
    process_id: u32,
    thread_id: u32,
    session_id: u64,
}

#[derive(Clone, Debug)]
struct FrontendSession {
    status: FrontendStatusPayload,
    updated_at: Instant,
    pending: VecDeque<PendingFrontendCommand>,
}

#[derive(Clone, Copy, Debug)]
enum PendingValue {
    Mode(PreviewMode),
    Punctuation(bool),
    Shift(bool),
    Traditional(bool),
}

impl PendingValue {
    fn apply(self, view: &mut FrontendView) {
        match self {
            Self::Mode(mode) => view.mode = mode,
            Self::Punctuation(enabled) => view.full_width_punctuation = enabled,
            Self::Shift(enabled) => view.shift_toggle = enabled,
            Self::Traditional(enabled) => view.traditional = enabled,
        }
    }

    fn matches(self, status: FrontendStatusPayload) -> bool {
        match self {
            Self::Mode(mode) => status.chinese_mode() == (mode == PreviewMode::Chinese),
            Self::Punctuation(enabled) => status.full_width_punctuation() == enabled,
            Self::Shift(enabled) => status.shift_toggle() == enabled,
            Self::Traditional(enabled) => status.traditional() == enabled,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingFrontendCommand {
    payload: FrontendCommandPayload,
    desired: PendingValue,
    queued_at: Instant,
    delivered_revision: Option<u64>,
}

impl FrontendSession {
    fn view(&self) -> FrontendView {
        let mut view = FrontendView {
            mode: if self.status.chinese_mode() {
                PreviewMode::Chinese
            } else {
                PreviewMode::Direct
            },
            full_width_punctuation: self.status.full_width_punctuation(),
            shift_toggle: self.status.shift_toggle(),
            traditional: self.status.traditional(),
            supports_script_switch: self.status.supports_script_switch(),
        };
        for pending in &self.pending {
            pending.desired.apply(&mut view);
        }
        view
    }

    fn expire_commands(&mut self, now: Instant) {
        if self.pending.front().is_some_and(|pending| {
            now.saturating_duration_since(pending.queued_at) >= FRONTEND_COMMAND_TTL
        }) {
            // No confirmation is a failure, not permission to replay a toggle.
            // Restore the authoritative view and discard dependent queued actions.
            self.pending.clear();
        }
    }
}

#[derive(Default)]
struct RegistryState {
    sessions: BTreeMap<FrontendSessionKey, FrontendSession>,
    next_command_id: u64,
}

#[derive(Clone, Default)]
pub(crate) struct FrontendRegistry {
    inner: Arc<Mutex<RegistryState>>,
    settings: Option<Arc<Mutex<crate::input_config_store::InputConfigStore>>>,
    settings_launcher: Option<Arc<dyn Fn() + Send + Sync>>,
    settings_closer: Option<Arc<dyn Fn() + Send + Sync>>,
    settings_keys: Option<Arc<dyn Fn(&MSG) -> bool + Send + Sync>>,
    appearance_refresh: Option<Arc<dyn Fn() + Send + Sync>>,
    typing_speed: Option<TypingSpeed>,
}

#[derive(Clone, Copy, Debug)]
struct FrontendView {
    mode: PreviewMode,
    full_width_punctuation: bool,
    shift_toggle: bool,
    traditional: bool,
    supports_script_switch: bool,
}

impl FrontendRegistry {
    pub(crate) fn attach_settings(
        &mut self,
        store: Arc<Mutex<crate::input_config_store::InputConfigStore>>,
        launch: Arc<dyn Fn() + Send + Sync>,
        close: Arc<dyn Fn() + Send + Sync>,
        keys: Arc<dyn Fn(&MSG) -> bool + Send + Sync>,
    ) {
        self.settings = Some(store);
        self.settings_launcher = Some(launch);
        self.settings_closer = Some(close);
        self.settings_keys = Some(keys);
    }
    pub(crate) fn attach_typing_speed(&mut self, speed: TypingSpeed) {
        self.typing_speed = Some(speed);
    }
    pub(crate) fn attach_appearance_refresh(&mut self, refresh: Arc<dyn Fn() + Send + Sync>) {
        self.appearance_refresh = Some(refresh);
    }
    fn notify_appearance_changed(&self) {
        if let Some(refresh) = &self.appearance_refresh {
            refresh();
        }
    }
    /// Whether the control pipe should accept typing counters with status updates.
    pub(crate) fn counts_typing(&self) -> bool {
        self.typing_speed.is_some()
    }
    #[cfg(test)]
    pub(crate) fn apply_status(
        &self,
        authenticated_process_id: u32,
        status: FrontendStatusPayload,
    ) -> std::result::Result<FrontendCommandPayload, &'static str> {
        self.apply_status_with_typing(authenticated_process_id, status, None)
    }
    pub(crate) fn apply_status_with_typing(
        &self,
        authenticated_process_id: u32,
        status: FrontendStatusPayload,
        typing: Option<TypingCounters>,
    ) -> std::result::Result<FrontendCommandPayload, &'static str> {
        if status.process_id != authenticated_process_id {
            return Err("frontend status process does not match pipe identity");
        }
        if status.host_window != 0 {
            let window = HWND(status.host_window as usize as *mut core::ffi::c_void);
            let mut window_process_id = 0;
            if !unsafe { IsWindow(Some(window)) }.as_bool()
                || unsafe { GetWindowThreadProcessId(window, Some(&mut window_process_id)) } == 0
                || window_process_id != authenticated_process_id
            {
                return Err("frontend status window does not belong to pipe process");
            }
        }
        status
            .validate()
            .map_err(|_| "invalid frontend status payload")?;
        // Counters are cumulative, so even a stale or final status may carry the last commit.
        if let (Some(speed), Some(typing)) = (&self.typing_speed, typing) {
            speed.apply(
                SessionKey {
                    process_id: status.process_id,
                    thread_id: status.thread_id,
                    session_id: status.session_id,
                },
                status.revision,
                typing,
            );
        }
        let key = FrontendSessionKey {
            process_id: status.process_id,
            thread_id: status.thread_id,
            session_id: status.session_id,
        };
        let now = Instant::now();
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_sessions(&mut state.sessions, now);
        if state
            .sessions
            .get(&key)
            .is_some_and(|session| status.revision < session.status.revision)
        {
            return Ok(FrontendCommandPayload::none(status.session_id));
        }
        if !status.active() {
            state.sessions.remove(&key);
            return Ok(FrontendCommandPayload::none(status.session_id));
        }
        let entry = state.sessions.entry(key).or_insert(FrontendSession {
            status,
            updated_at: now,
            pending: VecDeque::new(),
        });
        if status.revision >= entry.status.revision {
            entry.status = status;
        }
        entry.updated_at = now;
        if entry.pending.front().is_some_and(|pending| {
            pending.delivered_revision.is_some_and(|revision| {
                status.revision > revision && pending.desired.matches(status)
            })
        }) {
            entry.pending.pop_front();
        }
        // Delivery and application are different events. Keep the visual projection
        // until a newer TIP report confirms the requested field, or the bound expires.
        if let Some(pending) = entry.pending.front_mut()
            && pending.delivered_revision.is_none()
        {
            pending.delivered_revision = Some(status.revision);
            return Ok(pending.payload);
        }
        Ok(FrontendCommandPayload::none(status.session_id))
    }

    fn view_for_foreground(&self) -> Option<FrontendView> {
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.is_invalid() {
            return None;
        }
        let target = input_target(foreground)?;
        if foreground_is_fullscreen(foreground) {
            return None;
        }
        self.view_for_target(target, Some(foreground))
    }

    #[cfg(test)]
    fn view_for(&self, process_id: u32, thread_id: u32) -> Option<FrontendView> {
        self.view_for_target(InputTarget::thread(process_id, thread_id), None)
    }

    fn view_for_target(
        &self,
        target: InputTarget,
        foreground: Option<HWND>,
    ) -> Option<FrontendView> {
        let now = Instant::now();
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_sessions(&mut state.sessions, now);
        let session = select_frontend_session(&state.sessions, target, foreground)?;
        Some(session.view())
    }

    fn queue_for_foreground(&self, kind: FrontendCommandKind) -> bool {
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.is_invalid() {
            return false;
        }
        self.queue_for_window(foreground, None, kind)
    }

    /// Queues a command for the TIP in use in `window`. `known` is its input target when the
    /// caller noted it earlier, while the window still had the keyboard.
    fn queue_for_window(
        &self,
        window: HWND,
        known: Option<InputTarget>,
        kind: FrontendCommandKind,
    ) -> bool {
        let Some(target) = known.or_else(|| input_target(window)) else {
            return false;
        };
        self.queue_for_target(target, Some(window), kind)
    }

    #[cfg(test)]
    fn queue_for(&self, process_id: u32, thread_id: u32, kind: FrontendCommandKind) -> bool {
        self.queue_for_target(InputTarget::thread(process_id, thread_id), None, kind)
    }

    fn queue_for_target(
        &self,
        target: InputTarget,
        foreground: Option<HWND>,
        kind: FrontendCommandKind,
    ) -> bool {
        let now = Instant::now();
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        prune_sessions(&mut state.sessions, now);
        let Some(key) = select_frontend_key(&state.sessions, target, foreground) else {
            return false;
        };
        if kind == FrontendCommandKind::None
            || state.sessions[&key].pending.len() >= MAX_FRONTEND_COMMANDS
        {
            return false;
        }
        state.next_command_id = state.next_command_id.saturating_add(1).max(1);
        let command_id = state.next_command_id;
        let Some(session) = state.sessions.get_mut(&key) else {
            return false;
        };
        let current = session.view();
        let desired = match kind {
            FrontendCommandKind::SetChinese => PendingValue::Mode(PreviewMode::Chinese),
            FrontendCommandKind::SetDirect => PendingValue::Mode(PreviewMode::Direct),
            FrontendCommandKind::TogglePunctuation => {
                PendingValue::Punctuation(!current.full_width_punctuation)
            }
            FrontendCommandKind::ToggleShift => PendingValue::Shift(!current.shift_toggle),
            FrontendCommandKind::ToggleTraditional => {
                if !current.supports_script_switch {
                    return false;
                }
                PendingValue::Traditional(!current.traditional)
            }
            FrontendCommandKind::None => return false,
        };
        session.pending.push_back(PendingFrontendCommand {
            payload: FrontendCommandPayload {
                kind,
                session_id: key.session_id,
                command_id,
            },
            desired,
            queued_at: now,
            delivered_revision: None,
        });
        true
    }
}

fn prune_sessions(sessions: &mut BTreeMap<FrontendSessionKey, FrontendSession>, now: Instant) {
    sessions.retain(|_, session| {
        session.expire_commands(now);
        session.status.active()
            && now.saturating_duration_since(session.updated_at) <= FRONTEND_STATUS_TTL
    });
}

/// Where the keyboard input of a window goes: the process and thread whose TIP is in use there.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct InputTarget {
    process_id: u32,
    thread_id: u32,
    /// Set when the keyboard focus is in a window of another process than the window itself: a
    /// Store app's CoreWindow inside ApplicationFrameHost's frame, a WebView2 inside its host
    /// application. This is the frame's process. Its own TIP stays active on the frame's thread
    /// without ever taking a key, so it is not the one in use: left in, it kept the status bar up
    /// after the app had switched to another input method, and showed its own mode (docs/158).
    frame_process_id: Option<u32>,
}

impl InputTarget {
    const fn thread(process_id: u32, thread_id: u32) -> Self {
        Self {
            process_id,
            thread_id,
            frame_process_id: None,
        }
    }
}

/// The input target of `window`. When the window that has the keyboard focus in the input queue
/// of `window`'s thread belongs to another process, it is that window's thread; otherwise it is
/// `window`'s own thread, as it has always been.
fn input_target(window: HWND) -> Option<InputTarget> {
    let mut process_id = 0;
    // SAFETY: the output is writable; a window that is gone yields thread id 0.
    let thread_id = unsafe { GetWindowThreadProcessId(window, Some(&mut process_id)) };
    if process_id == 0 || thread_id == 0 {
        return None;
    }
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure is writable and carries its size.
    if unsafe { GetGUIThreadInfo(thread_id, &raw mut gui) }.is_ok() && !gui.hwndFocus.is_invalid() {
        let mut focus_process_id = 0;
        // SAFETY: the output is writable; a window that is gone yields thread id 0.
        let focus_thread_id =
            unsafe { GetWindowThreadProcessId(gui.hwndFocus, Some(&mut focus_process_id)) };
        if focus_thread_id != 0 && focus_process_id != 0 && focus_process_id != process_id {
            return Some(InputTarget {
                process_id: focus_process_id,
                thread_id: focus_thread_id,
                frame_process_id: Some(process_id),
            });
        }
    }
    Some(InputTarget::thread(process_id, thread_id))
}

fn select_frontend_key(
    sessions: &BTreeMap<FrontendSessionKey, FrontendSession>,
    target: InputTarget,
    foreground: Option<HWND>,
) -> Option<FrontendSessionKey> {
    let InputTarget {
        process_id,
        thread_id,
        frame_process_id,
    } = target;
    sessions
        .iter()
        .filter(|(key, session)| {
            if frame_process_id == Some(key.process_id) {
                return false;
            }
            let same_process = key.process_id == process_id;
            let same_root = foreground.is_some_and(|foreground| {
                session.status.host_window != 0
                    && unsafe {
                        GetAncestor(
                            HWND(session.status.host_window as usize as *mut core::ffi::c_void),
                            GA_ROOT,
                        )
                    } == foreground
            });
            (same_process || same_root)
                && (key.thread_id == thread_id || session.status.focused() || same_root)
        })
        .max_by_key(|(key, session)| {
            (
                key.thread_id == thread_id,
                foreground.is_some_and(|foreground| {
                    session.status.host_window != 0
                        && unsafe {
                            GetAncestor(
                                HWND(session.status.host_window as usize as *mut core::ffi::c_void),
                                GA_ROOT,
                            )
                        } == foreground
                }),
                session.status.focused(),
                session.updated_at,
            )
        })
        .map(|(key, _)| *key)
}

fn select_frontend_session(
    sessions: &BTreeMap<FrontendSessionKey, FrontendSession>,
    target: InputTarget,
    foreground: Option<HWND>,
) -> Option<FrontendSession> {
    let key = select_frontend_key(sessions, target, foreground)?;
    sessions.get(&key).cloned()
}

fn foreground_is_fullscreen(foreground: HWND) -> bool {
    let monitor = unsafe { MonitorFromWindow(foreground, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
        ..Default::default()
    };
    let mut window = RECT::default();
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool()
        || unsafe { GetWindowRect(foreground, &mut window) }.is_err()
    {
        return false;
    }
    window.left <= info.rcMonitor.left
        && window.top <= info.rcMonitor.top
        && window.right >= info.rcMonitor.right
        && window.bottom >= info.rcMonitor.bottom
}

pub(crate) struct StatusBarHandle {
    hwnd: Arc<AtomicIsize>,
    join: Option<JoinHandle<()>>,
}

impl StatusBarHandle {
    pub(crate) fn start(registry: FrontendRegistry) -> std::io::Result<Self> {
        let hwnd = Arc::new(AtomicIsize::new(0));
        let thread_hwnd = Arc::clone(&hwnd);
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let join = thread::Builder::new()
            .name("dang-ime-status-bar".to_owned())
            .spawn(move || {
                let result = run_live_window(registry, thread_hwnd, &ready_tx);
                if let Err(error) = result {
                    let _ = ready_tx.send(Err(error.to_string()));
                    eprintln!("status bar stopped: {error}");
                }
            })?;
        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(())) => Ok(Self {
                hwnd,
                join: Some(join),
            }),
            Ok(Err(error)) => {
                let _ = join.join();
                Err(std::io::Error::other(error))
            }
            Err(error) => Err(std::io::Error::new(std::io::ErrorKind::TimedOut, error)),
        }
    }

    pub(crate) fn stop(&mut self) {
        let raw = self.hwnd.load(Ordering::Acquire);
        if raw != 0 {
            let hwnd = HWND(raw as *mut core::ffi::c_void);
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

impl Drop for StatusBarHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PreviewMode {
    Chinese,
    Direct,
}

enum UiSource {
    Preview,
    Live(FrontendRegistry),
}

#[derive(Clone, Copy, Debug)]
enum MenuAnchor {
    SettingsButton,
    ContextPoint(POINT),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct MenuPlacement {
    point: POINT,
    alignment: u32,
}

/// Which items the toolbar shows (docs/121, docs/123); the product icon always shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ToolbarItems {
    mode_icon: bool,
    mode_text: bool,
    speed: bool,
    punctuation: bool,
    settings: bool,
}

impl ToolbarItems {
    const ALL: Self = Self {
        mode_icon: true,
        mode_text: true,
        speed: true,
        punctuation: true,
        settings: true,
    };

    fn from_preferences(p: &ime_preferences_windows::Toolbar) -> Self {
        Self {
            mode_icon: p.mode_icon,
            mode_text: p.mode_text,
            speed: p.speedometer,
            punctuation: p.punctuation,
            settings: p.settings_button,
        }
    }
}

const NO_RECT: RECT = rect(0, 0, 0, 0);

#[derive(Clone, Copy, Debug)]
struct LogicalLayout {
    width: i32,
    height: i32,
    app: RECT,
    mode: RECT,
    label: RECT,
    /// What a click on the mode icon or name hits: both, with a little room around them.
    mode_area: RECT,
    /// The typing-speed panel (docs/120), empty when the readout is off.
    speed: RECT,
    punctuation: RECT,
    settings: RECT,
    /// Separator lines after the mode group and after the speed panel, when something follows.
    separators: [Option<i32>; 2],
}

const fn shown(rect: RECT) -> bool {
    rect.right > rect.left
}

impl LogicalLayout {
    /// Items run left to right; a hidden item takes no room and everything to its right moves
    /// left (docs/121, docs/123). Groups (mode, speed) end with a separator 12 px before the next
    /// item; the tools sit 4 px apart; the last item keeps 8 px to the right edge.
    #[cfg(test)]
    fn expanded(items: ToolbarItems) -> Self {
        Self::expanded_with(items, STANDARD_SPEED.width(false))
    }

    /// `speed_width` is the speed panel's width: the dot matrix is wider than the readout
    /// (docs/154), and everything after the panel moves with it.
    fn expanded_with(items: ToolbarItems, speed_width: i32) -> Self {
        let mode = if items.mode_icon {
            rect(40, 8, 64, 32)
        } else {
            NO_RECT
        };
        let label_left = if items.mode_icon { 72 } else { 40 };
        let label = if items.mode_text {
            rect(label_left, 4, label_left + 44, 36)
        } else {
            NO_RECT
        };
        let mode_area = match (items.mode_icon, items.mode_text) {
            (false, false) => NO_RECT,
            (true, false) => rect(36, 4, 68, 36),
            (_, true) => rect(36, 4, label.right, 36),
        };
        let mode_end = if items.mode_text {
            label.right
        } else {
            mode.right
        };
        let after_mode = items.speed || items.punctuation || items.settings;
        let mut separators = [None, None];
        let (mut x, mut end) = if shown(mode_area) {
            if after_mode {
                separators[0] = Some(mode_end + 5);
            }
            (mode_end + 12, mode_end)
        } else {
            (40, 32)
        };
        let speed = if items.speed {
            let panel = rect(x, 6, x + speed_width, 34);
            if items.punctuation || items.settings {
                separators[1] = Some(panel.right + 7);
            }
            (x, end) = (panel.right + 12, panel.right);
            panel
        } else {
            NO_RECT
        };
        let punctuation = if items.punctuation {
            let button = rect(x, 4, x + 44, 36);
            (x, end) = (button.right + 4, button.right);
            button
        } else {
            NO_RECT
        };
        let settings = if items.settings {
            let button = rect(x, 4, x + 32, 36);
            end = button.right;
            button
        } else {
            NO_RECT
        };
        Self {
            width: end + 8,
            height: 40,
            app: rect(8, 8, 32, 32),
            mode,
            label,
            mode_area,
            speed,
            punctuation,
            settings,
            separators,
        }
    }

    /// The product icon, the small mode icon and the small speed panel, each when shown.
    #[cfg(test)]
    fn collapsed(items: ToolbarItems) -> Self {
        Self::collapsed_with(items, STANDARD_SPEED.width(true))
    }

    fn collapsed_with(items: ToolbarItems, speed_width: i32) -> Self {
        let mode = if items.mode_icon {
            rect(40, 12, 56, 28)
        } else {
            NO_RECT
        };
        let after = if items.mode_icon { 56 } else { 32 };
        let speed = if items.speed {
            rect(after + 4, 8, after + 4 + speed_width, 32)
        } else {
            NO_RECT
        };
        Self {
            width: if items.speed { speed.right } else { after } + 8,
            height: 40,
            app: rect(8, 8, 32, 32),
            mode,
            label: NO_RECT,
            mode_area: NO_RECT,
            speed,
            punctuation: NO_RECT,
            settings: NO_RECT,
            separators: [None, None],
        }
    }
}

/// What the speed panel currently paints; `value` eases toward the meter's reading.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SpeedView {
    phase: SpeedPhase,
    value: f32,
    today_best: u32,
    /// Lit dots (0 to 4) of each dot-matrix column, oldest first (docs/154).
    history: [u8; HISTORY_COLUMNS],
}

/// The readout's size, for layouts that do not depend on the chosen look.
#[cfg(test)]
const STANDARD_SPEED: PanelLook = PanelLook::Readout(speed_readout::LIGHT);

/// The shape of a made-up minute for previews and captures, as shares of the current speed.
const SAMPLE_WAVE: [f32; HISTORY_COLUMNS] = [
    0.5, 0.66, 0.6, 0.82, 0.97, 1.08, 0.9, 0.7, 0.58, 0.76, 0.93, 1.04, 0.86, 0.95, 1.0,
];

impl SpeedView {
    const OFF: Self = Self {
        phase: SpeedPhase::Off,
        value: 0.0,
        today_best: 0,
        history: [0; HISTORY_COLUMNS],
    };

    /// A view with no meter behind it: the given reading and a sample minute leading up to it.
    fn sample(phase: SpeedPhase, value: f32, today_best: u32) -> Self {
        let speeds = SAMPLE_WAVE.map(|share| (share * value).round() as u32);
        Self {
            phase,
            value,
            today_best,
            history: [0; HISTORY_COLUMNS],
        }
        .with_history(speeds)
    }

    /// Takes the meter's speeds per column as lit dots against today's best.
    fn with_history(mut self, speeds: [u32; HISTORY_COLUMNS]) -> Self {
        self.history = if self.phase == SpeedPhase::Off {
            [0; HISTORY_COLUMNS]
        } else {
            speeds.map(|speed| speed_readout::matrix_rows(speed as f32, self.today_best))
        };
        self
    }

    fn shown(&self) -> u32 {
        (self.value.round() as u32).min(999)
    }

    /// Full bar means today's best one-minute average (at least 60 units per minute).
    fn lit_bars(&self) -> usize {
        if self.phase == SpeedPhase::Off {
            return 0;
        }
        let full = self.today_best.max(60) as f32;
        ((self.value / full * speed_readout::BAR_STEPS as f32).round() as usize)
            .min(speed_readout::BAR_STEPS)
    }

    fn eased_toward(self, phase: SpeedPhase, target: u32, today_best: u32) -> Self {
        let target = target as f32;
        // A new phase shows its own number at once; within a phase the digits glide.
        let mut value = if phase == self.phase {
            self.value + (target - self.value) * 0.45
        } else {
            target
        };
        if (target - value).abs() < 0.5 {
            value = target;
        }
        Self {
            phase,
            value,
            today_best,
            history: self.history,
        }
    }

    fn paints_differently(&self, other: &Self) -> bool {
        self.phase != other.phase
            || self.shown() != other.shown()
            || self.lit_bars() != other.lit_bars()
    }
}

const fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Theme {
    Light,
    Dark,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    fn from_value(value: u32) -> Self {
        match value {
            1 => Self::Light,
            2 => Self::Dark,
            _ => Self::System,
        }
    }

    fn value(self) -> u32 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }

    fn menu_id(self) -> u32 {
        match self {
            Self::System => MENU_THEME_SYSTEM,
            Self::Light => MENU_THEME_LIGHT,
            Self::Dark => MENU_THEME_DARK,
        }
    }

    fn from_menu_id(id: u32) -> Option<Self> {
        match id {
            MENU_THEME_SYSTEM => Some(Self::System),
            MENU_THEME_LIGHT => Some(Self::Light),
            MENU_THEME_DARK => Some(Self::Dark),
            _ => None,
        }
    }

    fn resolve(self, system: Theme) -> Theme {
        match self {
            Self::System => system,
            Self::Light => Theme::Light,
            Self::Dark => Theme::Dark,
        }
    }

    fn load_from(key: PCWSTR) -> Self {
        let mut value = 0_u32;
        let mut bytes = size_of::<u32>() as u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key,
                THEME_VALUE,
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut value).cast()),
                Some(&raw mut bytes),
            )
        };
        if result.is_ok() {
            Self::from_value(value)
        } else {
            Self::System
        }
    }

    fn save_to(self, path: PCWSTR) -> Result<()> {
        let mut key = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path,
                None,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &raw mut key,
                None,
            )
            .ok()?;
            let saved = RegSetValueExW(
                key,
                THEME_VALUE,
                None,
                REG_DWORD,
                Some(&self.value().to_le_bytes()),
            );
            let _ = RegCloseKey(key);
            saved.ok()
        }
    }
}

#[derive(Clone, Copy)]
struct Palette {
    surface: COLORREF,
    border: COLORREF,
    /// A one-pixel highlight under the top border.
    gloss: Option<COLORREF>,
    text: COLORREF,
    tools: COLORREF,
    separator: COLORREF,
    hover: COLORREF,
    pressed: COLORREF,
    /// Fill and text of a drawn 中/英 badge; `None` shows the orange and blue icons.
    badge: Option<(COLORREF, COLORREF)>,
}

impl Palette {
    /// The toolbar colours of a skin in one theme (docs/154).
    fn of(skin: u8, theme: Theme) -> Self {
        let colors = &skins::skin(skin).tone(theme == Theme::Dark).toolbar;
        Self {
            surface: color_ref(colors.surface),
            border: color_ref(colors.border),
            gloss: colors.gloss.map(color_ref),
            text: color_ref(colors.text),
            tools: color_ref(colors.tools),
            separator: color_ref(colors.separator),
            hover: color_ref(colors.hover),
            pressed: color_ref(colors.pressed),
            badge: colors
                .badge
                .map(|(fill, text)| (color_ref(fill), color_ref(text))),
        }
    }
}

impl Theme {
    fn system() -> Self {
        use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
        let mut light = 1_u32;
        let mut bytes = size_of::<u32>() as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut light).cast()),
                Some(&raw mut bytes),
            )
        };
        if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
            crate::diag_log::log_warn(
                "skin",
                "toolbar_system_dark_reg_err",
                &format!("win32_error={}", status.0),
            );
        }
        if light == 0 { Self::Dark } else { Self::Light }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HoverTarget {
    Mode,
    Punctuation,
    Settings,
    Expand,
}

fn hover_target(layout: &LogicalLayout, expanded: bool, point: POINT) -> Option<HoverTarget> {
    if !contains(rect(0, 0, layout.width, layout.height), point) {
        return None;
    }
    if !expanded {
        return Some(HoverTarget::Expand);
    }
    if contains(layout.mode_area, point) {
        Some(HoverTarget::Mode)
    } else if contains(layout.punctuation, point) {
        Some(HoverTarget::Punctuation)
    } else if contains(layout.settings, point) {
        Some(HoverTarget::Settings)
    } else {
        None
    }
}

struct OwnedIcon(HICON);

impl OwnedIcon {
    fn load(instance: HINSTANCE, resource: u16, size: i32) -> Self {
        Self(
            unsafe {
                LoadImageW(
                    Some(instance),
                    PCWSTR(resource as usize as *const u16),
                    IMAGE_ICON,
                    size,
                    size,
                    LR_DEFAULTCOLOR,
                )
            }
            .map(|handle| HICON(handle.0))
            .unwrap_or_default(),
        )
    }
}

impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DestroyIcon(self.0) };
        }
    }
}

struct IconSet {
    dpi: u32,
    product: OwnedIcon,
    chinese: OwnedIcon,
    direct: OwnedIcon,
    chinese_small: OwnedIcon,
    direct_small: OwnedIcon,
}

impl IconSet {
    fn load(instance: HINSTANCE, dpi: u32) -> Self {
        Self {
            dpi,
            product: OwnedIcon::load(instance, IDI_PRODUCT, scale(24, dpi)),
            chinese: OwnedIcon::load(instance, IDI_MODE_CHINESE, scale(24, dpi)),
            direct: OwnedIcon::load(instance, IDI_MODE_DIRECT, scale(24, dpi)),
            chinese_small: OwnedIcon::load(instance, IDI_MODE_CHINESE, scale(16, dpi)),
            direct_small: OwnedIcon::load(instance, IDI_MODE_DIRECT, scale(16, dpi)),
        }
    }

    fn mode(&self, mode: PreviewMode, small: bool) -> HICON {
        match (mode, small) {
            (PreviewMode::Chinese, false) => self.chinese.0,
            (PreviewMode::Direct, false) => self.direct.0,
            (PreviewMode::Chinese, true) => self.chinese_small.0,
            (PreviewMode::Direct, true) => self.direct_small.0,
        }
    }
}

struct WindowState {
    source: UiSource,
    expanded: bool,
    mode: PreviewMode,
    full_width_punctuation: bool,
    shift_toggle: bool,
    traditional: bool,
    supports_script_switch: bool,
    menu_open: bool,
    /// Where the keyboard input went when the menu opened. The menu takes the foreground, and the
    /// focus inside a frame may not be back yet when the chosen entry is applied.
    menu_input: Option<InputTarget>,
    pressed_at: Option<POINT>,
    window_at_press: POINT,
    grab_ratio: (i32, i32),
    press_eff_dpi: u32,
    dragged: bool,
    instance: HINSTANCE,
    icons: IconSet,
    theme: Theme,
    theme_preference: ThemePreference,
    /// The skin (docs/154): toolbar colours, corners, and whether the mode badge is drawn.
    skin: u8,
    /// User-selected font family for Chinese/English labels on the toolbar.
    font: String,
    /// User scale percentage for toolbar and candidate windows (75..=200).
    ui_scale: u8,
    /// Optional high-DPI monitor scale percentage (0 follows `ui_scale`).
    high_dpi_ui_scale: u8,
    /// Whether the candidate window displays horizontally (orientation == 1).
    horizontal_candidates: bool,
    hovered: Option<HoverTarget>,
    preferences_revision: u64,
    preferences_visible: bool,
    preferences_auto_hide: bool,
    saved_position: Option<[i32; 2]>,
    saved_work_area: Option<[i32; 4]>,
    saved_dpi: Option<u16>,
    remember_position: bool,
    /// When the live toolbar last checked that no ordinary window sits above it.
    z_order_checked_at: Option<Instant>,
    /// The user preference; the panel also needs a meter (or the preview's sample reading).
    speedometer: bool,
    /// Whether the punctuation toggle shows (docs/121); hiding it keeps the punctuation mode.
    punctuation_button: bool,
    /// The mode icon, the mode name and the settings button (docs/123).
    mode_icon: bool,
    mode_text: bool,
    settings_button: bool,
    speed: SpeedView,
    /// The speed panel's look on a light and on a dark toolbar (docs/122, docs/154).
    speed_looks: [PanelLook; 2],
}

impl Drop for WindowState {
    fn drop(&mut self) {
        if let UiSource::Live(registry) = &self.source {
            if let Some(speed) = &registry.typing_speed {
                speed.save(true);
            }
            if let Some(close) = &registry.settings_closer {
                close();
            }
        }
    }
}

impl WindowState {
    fn new(instance: HINSTANCE, source: UiSource) -> Self {
        // Preview/automated captures never read or overwrite the user's preference.
        let theme_preference = if matches!(&source, UiSource::Live(_)) {
            ThemePreference::load_from(APPEARANCE_KEY)
        } else {
            ThemePreference::System
        };
        // Preview captures show a fixed sample so the panel can be checked without typing.
        let speed = if matches!(&source, UiSource::Preview) {
            SpeedView::sample(SpeedPhase::Running, 86.0, 132)
        } else {
            SpeedView::OFF
        };
        // Previews keep every item visible; live windows start from the default toolbar
        // preferences so hidden-by-default items do not flash before preferences load.
        let shown = if matches!(&source, UiSource::Preview) {
            ToolbarItems::ALL
        } else {
            ToolbarItems::from_preferences(&ime_preferences_windows::Toolbar::default())
        };
        Self {
            supports_script_switch: matches!(&source, UiSource::Preview),
            speedometer: shown.speed,
            punctuation_button: shown.punctuation,
            mode_icon: shown.mode_icon,
            mode_text: shown.mode_text,
            settings_button: shown.settings,
            speed,
            speed_looks: [
                PanelLook::Readout(speed_readout::LIGHT),
                PanelLook::Readout(speed_readout::DARK),
            ],
            skin: ime_preferences_windows::SKIN_COSMIC,
            font: ime_preferences_windows::DEFAULT_FONT_FAMILY.to_owned(),
            ui_scale: 100,
            high_dpi_ui_scale: 0,
            horizontal_candidates: false,
            source,
            expanded: true,
            mode: PreviewMode::Chinese,
            full_width_punctuation: true,
            shift_toggle: true,
            traditional: false,
            menu_open: false,
            menu_input: None,
            pressed_at: None,
            window_at_press: POINT::default(),
            grab_ratio: (5000, 5000),
            press_eff_dpi: 96,
            dragged: false,
            instance,
            icons: IconSet::load(instance, 96),
            theme: theme_preference.resolve(Theme::system()),
            theme_preference,
            hovered: None,
            preferences_revision: 0,
            preferences_visible: true,
            preferences_auto_hide: true,
            saved_position: None,
            saved_work_area: None,
            saved_dpi: None,
            remember_position: true,
            z_order_checked_at: None,
        }
    }

    /// The preview stands in a sample meter; a live host without a stats directory has none.
    fn has_meter(&self) -> bool {
        match &self.source {
            UiSource::Preview => true,
            UiSource::Live(registry) => registry.typing_speed.is_some(),
        }
    }

    /// What opens the settings window, where a live host has one.
    fn settings_launcher(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        match &self.source {
            UiSource::Preview => None,
            UiSource::Live(registry) => registry.settings_launcher.clone(),
        }
    }

    /// Today's totals for the menu; the preview shows a fixed sample, a live host without a meter
    /// shows nothing recorded.
    fn speed_summary(&self) -> SpeedSummary {
        match &self.source {
            UiSource::Preview => SpeedSummary {
                today: DayStats {
                    units: 1_284,
                    active_ms: 21 * 60_000,
                    best_cpm: 96,
                    segments: 9,
                },
                best_cpm: 132,
                recorded: true,
            },
            UiSource::Live(registry) => registry
                .typing_speed
                .as_ref()
                .map(|speed| speed.summary())
                .unwrap_or_default(),
        }
    }

    fn speed_look(&self) -> PanelLook {
        match self.theme {
            Theme::Light => self.speed_looks[0],
            Theme::Dark => self.speed_looks[1],
        }
    }

    fn palette(&self) -> Palette {
        Palette::of(self.skin, self.theme)
    }

    fn shape(&self) -> skins::Shape {
        skins::skin(self.skin).shape
    }

    /// The display choices as the user set them; `speed` is the speedometer preference.
    fn chosen_items(&self) -> ToolbarItems {
        ToolbarItems {
            mode_icon: self.mode_icon,
            mode_text: self.mode_text,
            speed: self.speedometer,
            punctuation: self.punctuation_button,
            settings: self.settings_button,
        }
    }

    fn set_chosen_items(&mut self, items: ToolbarItems) {
        self.mode_icon = items.mode_icon;
        self.mode_text = items.mode_text;
        self.speedometer = items.speed;
        self.punctuation_button = items.punctuation;
        self.settings_button = items.settings;
    }

    fn layout(&self) -> LogicalLayout {
        let items = ToolbarItems {
            speed: self.speedometer && self.has_meter(),
            ..self.chosen_items()
        };
        let speed_width = self.speed_look().width(!self.expanded);
        if self.expanded {
            LogicalLayout::expanded_with(items, speed_width)
        } else {
            LogicalLayout::collapsed_with(items, speed_width)
        }
    }

    fn prepare_dpi(&mut self, dpi: u32) {
        if self.icons.dpi != dpi {
            self.icons = IconSet::load(self.instance, dpi);
        }
    }
}

/// What the window owns: the toolbar's state, and what arrived for it while a handler held it.
///
/// The window procedure is entered again while a handler is still running: `ReleaseCapture`,
/// `SetWindowPos` and the like send messages before they return, and a menu or a message box
/// dispatches the thread's messages until it closes. So nothing keeps a reference to the state
/// across such a call. A handler borrows the state, and lets go of it around a menu or a message
/// box, so the toolbar goes on painting and refreshing underneath. A message that still finds the
/// state held is noted in `pending` and done once the handler lets go.
///
/// The window holds one reference to this, from `WM_NCCREATE` to `WM_NCDESTROY`, and each handler
/// takes its own while it runs, so destroying the window under a handler leaves that handler's
/// state in place.
struct ToolbarWindow {
    state: RefCell<WindowState>,
    pending: Cell<u8>,
}

/// The capture went away: the press is over.
const PENDING_RELEASE_PRESS: u8 = 1 << 0;
/// The display or its work area changed.
const PENDING_RETURN_HOME: u8 = 1 << 1;
/// A system setting changed, the light or dark theme perhaps.
const PENDING_SYSTEM_THEME: u8 = 1 << 2;
/// The window moved to another DPI and took the suggested rectangle for the time being.
const PENDING_RELAYOUT: u8 = 1 << 3;
const PENDING_REPAINT: u8 = 1 << 4;

impl ToolbarWindow {
    fn new(state: WindowState) -> Rc<Self> {
        Rc::new(Self {
            state: RefCell::new(state),
            pending: Cell::new(0),
        })
    }

    /// The `lpParam` to create the window with; `WM_NCCREATE` takes the window's reference.
    fn create_param(self: &Rc<Self>) -> *const core::ffi::c_void {
        Rc::as_ptr(self).cast()
    }

    fn note(&self, pending: u8) {
        self.pending.set(self.pending.get() | pending);
    }
}

pub(crate) fn run_preview() -> std::result::Result<(), Box<dyn std::error::Error>> {
    // SAFETY: this changes only the dedicated preview thread and is restored automatically when it exits.
    let _previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let instance = module_instance()?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(status_bar_wnd_proc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // SAFETY: all pointers in the class are static or remain valid for the message loop.
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(Box::new(Error::from_thread()));
    }

    let window = ToolbarWindow::new(WindowState::new(instance, UiSource::Preview));
    let create = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0),
            CLASS_NAME,
            w!("当码农想要个输入法 - 状态栏预览"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            Some(window.create_param()),
        )
    };
    let hwnd = match create {
        Ok(hwnd) => hwnd,
        Err(error) => {
            let _ = unsafe { UnregisterClassW(CLASS_NAME, Some(instance)) };
            return Err(Box::new(error));
        }
    };

    let (ui_scale, high_dpi_ui_scale, layout) = {
        let st = window.state.borrow();
        (st.ui_scale, st.high_dpi_ui_scale, st.layout())
    };
    apply_size(hwnd, &layout, ui_scale, high_dpi_ui_scale);
    place_initial(hwnd);
    apply_frame(hwnd, &window.state.borrow());
    // From here the state is the window's alone and goes with it.
    drop(window);
    // SAFETY: the popup is configured NOACTIVATE and is shown at a fully initialized position.
    let _ = unsafe {
        ShowWindow(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE,
        )
    };

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    let _ = unsafe { UnregisterClassW(CLASS_NAME, Some(instance)) };
    Ok(())
}

fn run_live_window(
    registry: FrontendRegistry,
    hwnd_slot: Arc<AtomicIsize>,
    ready: &mpsc::SyncSender<std::result::Result<(), String>>,
) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let settings_keys = registry.settings_keys.clone();
    let _previous =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let instance = module_instance()?;
    let class = WNDCLASSW {
        lpfnWndProc: Some(status_bar_wnd_proc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? },
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(Box::new(Error::from_thread()));
    }

    let window = ToolbarWindow::new(WindowState::new(instance, UiSource::Live(registry)));
    let create = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0),
            CLASS_NAME,
            w!("当码农想要个输入法 - 状态栏"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            Some(window.create_param()),
        )
    };
    let hwnd = match create {
        Ok(hwnd) => hwnd,
        Err(error) => {
            let _ = unsafe { UnregisterClassW(CLASS_NAME, Some(instance)) };
            return Err(Box::new(error));
        }
    };
    hwnd_slot.store(hwnd.0 as isize, Ordering::Release);
    let (ui_scale, high_dpi_ui_scale, layout) = {
        let st = window.state.borrow();
        (st.ui_scale, st.high_dpi_ui_scale, st.layout())
    };
    apply_size(hwnd, &layout, ui_scale, high_dpi_ui_scale);
    place_initial(hwnd);
    apply_frame(hwnd, &window.state.borrow());
    // From here the state is the window's alone and goes with it.
    drop(window);
    if unsafe { SetTimer(Some(hwnd), LIVE_REFRESH_TIMER_ID, LIVE_REFRESH_MS, None) } == 0 {
        let _ = unsafe { DestroyWindow(hwnd) };
        hwnd_slot.store(0, Ordering::Release);
        let _ = unsafe { UnregisterClassW(CLASS_NAME, Some(instance)) };
        return Err(Box::new(Error::from_thread()));
    }
    let _ = ready.send(Ok(()));

    let mut message = MSG::default();
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
        if settings_keys
            .as_ref()
            .is_some_and(|handle| handle(&message))
        {
            continue;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    hwnd_slot.store(0, Ordering::Release);
    let _ = unsafe { UnregisterClassW(CLASS_NAME, Some(instance)) };
    Ok(())
}

unsafe extern "system" fn status_bar_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        status_bar_wnd_proc_inner(hwnd, message, wparam, lparam)
    })) {
        Ok(result) => result,
        Err(_) => LRESULT(0),
    }
}

unsafe fn status_bar_wnd_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let window = create.lpCreateParams.cast::<ToolbarWindow>().cast_const();
        if !window.is_null() {
            // SAFETY: the creator passes `ToolbarWindow::create_param` of a live `Rc`. The
            // window takes a reference of its own here and gives it back in `WM_NCDESTROY`.
            unsafe { Rc::increment_strong_count(window) };
        }
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, window as isize) };
        return LRESULT(1);
    }
    if message == WM_NCDESTROY {
        let _ = unsafe { KillTimer(Some(hwnd), LIVE_REFRESH_TIMER_ID) };
        let window = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const ToolbarWindow;
        if !window.is_null() {
            // SAFETY: this is the reference `WM_NCCREATE` took. A handler still running for
            // this window holds its own, so the state stays until that handler returns.
            drop(unsafe { Rc::from_raw(window) });
        }
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    // These need no state, and they arrive in the middle of handlers: painting, for one, sends
    // `WM_ERASEBKGND` before it returns.
    match message {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => return LRESULT(1),
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            return LRESULT(0);
        }
        _ => {}
    }

    let Some(window) = toolbar_window(hwnd) else {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    };
    let result = unsafe { handle_message(hwnd, &window, message, wparam, lparam) };
    finish_pending(hwnd, &window);
    result
}

/// A reference of the caller's own to what the window holds, or `None` outside the window's
/// life: before `WM_NCCREATE`, after `WM_NCDESTROY`.
fn toolbar_window(hwnd: HWND) -> Option<Rc<ToolbarWindow>> {
    let window = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const ToolbarWindow;
    if window.is_null() {
        return None;
    }
    // SAFETY: a non-null value is the reference `WM_NCCREATE` took, and the window still holds
    // it: `WM_NCDESTROY` clears the value on this same thread before dropping that reference.
    unsafe {
        Rc::increment_strong_count(window);
        Some(Rc::from_raw(window))
    }
}

/// One message for a window whose state is in place.
///
/// # Safety
///
/// `lparam` must be what the system sent with `message`; `WM_DPICHANGED` reads a rectangle
/// through it.
unsafe fn handle_message(
    hwnd: HWND,
    window: &ToolbarWindow,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let Ok(mut state) = window.state.try_borrow_mut() else {
        return unsafe { handle_while_busy(hwnd, window, message, wparam, lparam) };
    };
    if message == open_settings_message() {
        let open = state.settings_launcher();
        drop(state);
        if let Some(open) = open {
            open();
        }
        return LRESULT(0);
    }
    if message == reset_position_message() {
        drop(state);
        place_initial(hwnd);
        return LRESULT(0);
    }
    match message {
        WM_PAINT => {
            paint(hwnd, &mut state);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == LIVE_REFRESH_TIMER_ID => {
            refresh_live_state(hwnd, &mut state);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let mut cursor = client_point(lparam);
            if !unsafe { ClientToScreen(hwnd, &raw mut cursor) }.as_bool() {
                return LRESULT(0);
            }
            state.pressed_at = Some(cursor);
            state.dragged = false;
            let mut bounds = RECT::default();
            let _ = unsafe { GetWindowRect(hwnd, &raw mut bounds) };
            state.window_at_press = POINT {
                x: bounds.left,
                y: bounds.top,
            };
            let w = (bounds.right - bounds.left).max(1);
            let h = (bounds.bottom - bounds.top).max(1);
            state.grab_ratio = (
                (((cursor.x - bounds.left) as i64 * 10_000) / w as i64).clamp(0, 10_000) as i32,
                (((cursor.y - bounds.top) as i64 * 10_000) / h as i64).clamp(0, 10_000) as i32,
            );
            state.press_eff_dpi = effective_dpi(hwnd, state.ui_scale, state.high_dpi_ui_scale);
            let _ = unsafe { SetCapture(hwnd) };
            repaint(hwnd);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let point = client_point(lparam);
            let window_dpi = effective_dpi(hwnd, state.ui_scale, state.high_dpi_ui_scale);
            let hovered = hover_target(
                &state.layout(),
                state.expanded,
                POINT {
                    x: unscale(point.x, window_dpi),
                    y: unscale(point.y, window_dpi),
                },
            );
            if state.hovered != hovered {
                state.hovered = hovered;
                repaint(hwnd);
            }
            let mut tracking = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = unsafe { TrackMouseEvent(&raw mut tracking) };
            if let Some(start) = state.pressed_at {
                let mut cursor = client_point(lparam);
                if !unsafe { ClientToScreen(hwnd, &raw mut cursor) }.as_bool() {
                    return LRESULT(0);
                }
                let dx = cursor.x.saturating_sub(start.x);
                let dy = cursor.y.saturating_sub(start.y);
                if state.dragged || dx.unsigned_abs() > 3 || dy.unsigned_abs() > 3 {
                    state.dragged = true;
                    let target_monitor =
                        unsafe { MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST) };
                    let mut info = MONITORINFO {
                        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
                        ..Default::default()
                    };
                    let has_work =
                        unsafe { GetMonitorInfoW(target_monitor, &raw mut info) }.as_bool();
                    let target_base_dpi = crate::dpi_util::monitor_dpi(target_monitor);
                    let target_eff_dpi = crate::dpi_util::effective_dpi(
                        target_base_dpi,
                        state.ui_scale,
                        state.high_dpi_ui_scale,
                    );
                    let layout = state.layout();
                    let target_w = scale(layout.width, target_eff_dpi);
                    let target_h = scale(layout.height, target_eff_dpi);
                    let mut current_bounds = RECT::default();
                    let size_differs = unsafe { GetWindowRect(hwnd, &raw mut current_bounds) }
                        .is_err()
                        || current_bounds.right.saturating_sub(current_bounds.left) != target_w
                        || current_bounds.bottom.saturating_sub(current_bounds.top) != target_h;
                    let origin = if target_eff_dpi != state.press_eff_dpi && has_work {
                        let next = cross_dpi_drag_origin(
                            cursor,
                            state.grab_ratio,
                            target_w,
                            target_h,
                            info.rcWork,
                        );
                        state.pressed_at = Some(cursor);
                        state.window_at_press = next;
                        state.press_eff_dpi = target_eff_dpi;
                        next
                    } else {
                        let proposed = POINT {
                            x: state.window_at_press.x.saturating_add(dx),
                            y: state.window_at_press.y.saturating_add(dy),
                        };
                        if has_work {
                            clamp_window_origin_to_work_area(
                                proposed,
                                target_w,
                                target_h,
                                info.rcWork,
                            )
                        } else {
                            clamped_drag_origin(hwnd, proposed)
                        }
                    };
                    let resize = size_differs || target_eff_dpi != window_dpi;
                    drop(state);
                    let flags = SWP_NOACTIVATE
                        | SWP_NOOWNERZORDER
                        | if resize {
                            windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0)
                        } else {
                            windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE
                        };
                    let _ = unsafe {
                        SetWindowPos(
                            hwnd,
                            Some(HWND_TOPMOST),
                            origin.x,
                            origin.y,
                            target_w,
                            target_h,
                            flags,
                        )
                    };
                    return LRESULT(0);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.hovered = None;
            repaint(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let point = client_point(lparam);
            let clicked = state.pressed_at.take().is_some() && !state.dragged;
            let was_dragged = state.dragged;
            drop(state);
            // Sends `WM_CAPTURECHANGED`, which ends the press.
            let _ = unsafe { ReleaseCapture() };
            if clicked {
                handle_click(hwnd, window, point);
            }
            if was_dragged {
                save_toolbar_state(hwnd, &window.state.borrow(), true);
            }
            repaint(hwnd);
            LRESULT(0)
        }
        WM_CANCELMODE | WM_CAPTURECHANGED => {
            release_press(hwnd, &mut state);
            LRESULT(0)
        }
        WM_CONTEXTMENU => {
            drop(state);
            let point = context_point(hwnd, lparam);
            show_context_menu(hwnd, window, MenuAnchor::ContextPoint(point));
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if state.pressed_at.is_some() && state.dragged {
                // `WM_MOUSEMOVE` already placed and sized the toolbar for the cursor's target
                // monitor before releasing `state`; applying Windows's suggested rect here would
                // double-scale or shift the toolbar away from the grab anchor.
                repaint(hwnd);
            } else {
                // SAFETY: for this message `lparam` points at the suggested window rectangle.
                unsafe { apply_suggested_rect(hwnd, lparam) };
                relayout(hwnd, &state);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
            // The taskbar settles the work area after the display change itself.
            if message == WM_SETTINGCHANGE && is_work_area_change(wparam) {
                return_home(hwnd, &state);
            }
            follow_system_theme(hwnd, &mut state);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            return_home(hwnd, &state);
            LRESULT(0)
        }
        WM_FONTCHANGE => {
            crate::system_fonts::refresh_system_fonts();
            repaint(hwnd);
            LRESULT(0)
        }
        _ => {
            drop(state);
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

/// A message that found the state held by a handler further up the stack (see
/// [`ToolbarWindow`]). What it asks for is noted, and `finish_pending` does it.
///
/// # Safety
///
/// As for [`handle_message`].
unsafe fn handle_while_busy(
    hwnd: HWND,
    window: &ToolbarWindow,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CANCELMODE | WM_CAPTURECHANGED => {
            window.note(PENDING_RELEASE_PRESS);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // The rectangle is good only for this call; the layout's own size follows.
            unsafe { apply_suggested_rect(hwnd, lparam) };
            window.note(PENDING_RELAYOUT);
            LRESULT(0)
        }
        WM_SETTINGCHANGE | WM_THEMECHANGED | WM_SYSCOLORCHANGE => {
            if message == WM_SETTINGCHANGE && is_work_area_change(wparam) {
                window.note(PENDING_RETURN_HOME);
            }
            window.note(PENDING_SYSTEM_THEME);
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            window.note(PENDING_RETURN_HOME);
            LRESULT(0)
        }
        WM_FONTCHANGE => {
            window.note(PENDING_REPAINT);
            LRESULT(0)
        }
        WM_PAINT => {
            // The default validates the update region without drawing; the toolbar is drawn
            // once the handler lets go.
            window.note(PENDING_REPAINT);
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// Does what arrived while a handler held the state, if the state is free by now.
fn finish_pending(hwnd: HWND, window: &ToolbarWindow) {
    while window.pending.get() != 0 {
        let Ok(mut state) = window.state.try_borrow_mut() else {
            // Still held further up the stack: that handler's return comes back through here.
            return;
        };
        let pending = window.pending.replace(0);
        if pending & PENDING_RELEASE_PRESS != 0 {
            release_press(hwnd, &mut state);
        }
        if pending & PENDING_RETURN_HOME != 0 {
            return_home(hwnd, &state);
        }
        if pending & PENDING_SYSTEM_THEME != 0 {
            follow_system_theme(hwnd, &mut state);
        }
        if pending & PENDING_RELAYOUT != 0 {
            relayout(hwnd, &state);
        }
        if pending & PENDING_REPAINT != 0 {
            repaint(hwnd);
        }
    }
}

fn release_press(hwnd: HWND, state: &mut WindowState) {
    state.pressed_at = None;
    state.dragged = false;
    repaint(hwnd);
}

/// Sizes the window to its layout at the DPI it now has.
fn relayout(hwnd: HWND, state: &WindowState) {
    apply_size(hwnd, &state.layout(), state.ui_scale, state.high_dpi_ui_scale);
    repaint(hwnd);
}

fn follow_system_theme(hwnd: HWND, state: &mut WindowState) {
    let prev = state.theme;
    let theme = state.theme_preference.resolve(Theme::system());
    if prev != theme {
        crate::diag_log::log_info(
            "skin",
            "toolbar_system_theme_changed",
            &format!("skin={} prev={prev:?} next={theme:?}", state.skin),
        );
    }
    set_theme(hwnd, state, theme);
    repaint(hwnd);
}

fn is_work_area_change(wparam: WPARAM) -> bool {
    u32::try_from(wparam.0).is_ok_and(|action| action == SPI_SETWORKAREA.0)
}

/// Moves the window to the rectangle a `WM_DPICHANGED` suggests.
///
/// # Safety
///
/// `lparam` must be that message's: a pointer to a `RECT`.
unsafe fn apply_suggested_rect(hwnd: HWND, lparam: LPARAM) {
    // SAFETY: the caller passes the `lparam` the system sent with `WM_DPICHANGED`.
    let suggested = unsafe { &*(lparam.0 as *const RECT) };
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            None,
            suggested.left,
            suggested.top,
            suggested.right.saturating_sub(suggested.left),
            suggested.bottom.saturating_sub(suggested.top),
            SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER,
        )
    };
}

fn handle_click(hwnd: HWND, window: &ToolbarWindow, point: POINT) {
    let (ui_scale, high_dpi_ui_scale) = {
        let state = window.state.borrow();
        (state.ui_scale, state.high_dpi_ui_scale)
    };
    let dpi = effective_dpi(hwnd, ui_scale, high_dpi_ui_scale);
    let logical = POINT {
        x: unscale(point.x, dpi),
        y: unscale(point.y, dpi),
    };
    let target = {
        let mut state = window.state.borrow_mut();
        if !state.expanded {
            state.expanded = true;
            resize_and_save(hwnd, &state);
            repaint(hwnd);
            return;
        }
        let target = hover_target(&state.layout(), state.expanded, logical);
        if target == Some(HoverTarget::Mode) {
            let (mode, command) = match state.mode {
                PreviewMode::Chinese => (PreviewMode::Direct, FrontendCommandKind::SetDirect),
                PreviewMode::Direct => (PreviewMode::Chinese, FrontendCommandKind::SetChinese),
            };
            if apply_frontend_command(&state, command) {
                state.mode = mode;
            }
        } else if target == Some(HoverTarget::Punctuation)
            && apply_frontend_command(&state, FrontendCommandKind::TogglePunctuation)
        {
            state.full_width_punctuation = !state.full_width_punctuation;
        }
        target
    };
    if target == Some(HoverTarget::Settings) {
        show_context_menu(hwnd, window, MenuAnchor::SettingsButton);
    }
    repaint(hwnd);
}

fn menu_placement(hwnd: HWND, state: &WindowState, anchor: MenuAnchor) -> MenuPlacement {
    let prefer_right = unsafe { GetSystemMetrics(SM_MENUDROPALIGNMENT) } != 0;
    match anchor {
        MenuAnchor::ContextPoint(point) => MenuPlacement {
            point,
            alignment: if prefer_right {
                TPM_RIGHTALIGN.0
            } else {
                TPM_LEFTALIGN.0
            } | TPM_TOPALIGN.0,
        },
        MenuAnchor::SettingsButton => {
            let mut window = RECT::default();
            let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut monitor_info = MONITORINFO {
                cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
                ..Default::default()
            };
            if unsafe { GetWindowRect(hwnd, &mut window) }.is_err()
                || !unsafe { GetMonitorInfoW(monitor, &mut monitor_info) }.as_bool()
            {
                let mut point = POINT::default();
                let _ = unsafe { GetCursorPos(&mut point) };
                return MenuPlacement {
                    point,
                    alignment: if prefer_right {
                        TPM_RIGHTALIGN.0
                    } else {
                        TPM_LEFTALIGN.0
                    } | TPM_TOPALIGN.0,
                };
            }
            let logical = state.layout().settings;
            let dpi = effective_dpi(hwnd, state.ui_scale, state.high_dpi_ui_scale);
            let button = RECT {
                left: window.left.saturating_add(scale(logical.left, dpi)),
                top: window.top.saturating_add(scale(logical.top, dpi)),
                right: window.left.saturating_add(scale(logical.right, dpi)),
                bottom: window.top.saturating_add(scale(logical.bottom, dpi)),
            };
            settings_menu_placement(window, monitor_info.rcWork, button, prefer_right)
        }
    }
}

fn settings_menu_placement(
    window: RECT,
    work_area: RECT,
    button: RECT,
    prefer_right: bool,
) -> MenuPlacement {
    let work_mid_x = work_area.left.saturating_add(
        work_area
            .right
            .saturating_sub(work_area.left)
            .saturating_div(2),
    );
    let work_mid_y = work_area.top.saturating_add(
        work_area
            .bottom
            .saturating_sub(work_area.top)
            .saturating_div(2),
    );
    let button_mid_x = button
        .left
        .saturating_add(button.right.saturating_sub(button.left).saturating_div(2));
    let window_mid_y = window
        .top
        .saturating_add(window.bottom.saturating_sub(window.top).saturating_div(2));
    let align_right = prefer_right || button_mid_x >= work_mid_x;
    let open_above = window_mid_y >= work_mid_y;
    MenuPlacement {
        point: POINT {
            x: if align_right {
                button.right
            } else {
                button.left
            },
            y: if open_above {
                window.top
            } else {
                window.bottom
            },
        },
        alignment: if align_right {
            TPM_RIGHTALIGN.0
        } else {
            TPM_LEFTALIGN.0
        } | if open_above {
            TPM_BOTTOMALIGN.0
        } else {
            TPM_TOPALIGN.0
        },
    }
}

fn create_appearance_menu(
    preference: ThemePreference,
    horizontal_candidates: bool,
    can_save_orientation: bool,
) -> Result<HMENU> {
    use windows::Win32::UI::WindowsAndMessaging::MF_GRAYED;

    let menu = unsafe { CreatePopupMenu()? };
    let result = (|| unsafe {
        AppendMenuW(menu, MF_STRING, MENU_THEME_SYSTEM as usize, w!("跟随系统"))?;
        AppendMenuW(menu, MF_STRING, MENU_THEME_LIGHT as usize, w!("浅色模式"))?;
        AppendMenuW(menu, MF_STRING, MENU_THEME_DARK as usize, w!("深色模式"))?;
        CheckMenuRadioItem(
            menu,
            MENU_THEME_SYSTEM,
            MENU_THEME_DARK,
            preference.menu_id(),
            MF_BYCOMMAND.0,
        )?;
        AppendMenuW(menu, MF_SEPARATOR, 0, w!(""))?;
        let mut flags = if can_save_orientation {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        if horizontal_candidates {
            flags |= MF_CHECKED;
        }
        AppendMenuW(
            menu,
            flags,
            MENU_HORIZONTAL_CANDIDATES as usize,
            w!("横排候选列表"),
        )
    })();
    if let Err(error) = result {
        let _ = unsafe { DestroyMenu(menu) };
        return Err(error);
    }
    Ok(menu)
}

/// "工具条显示" (docs/121, docs/123): which items the toolbar shows, in toolbar order, then
/// today's totals and the reset.
fn create_toolbar_items_menu(state: &WindowState) -> Result<HMENU> {
    use windows::Win32::UI::WindowsAndMessaging::MF_GRAYED;

    let menu = unsafe { CreatePopupMenu()? };
    // A live host without its settings store cannot persist the choice, so it offers none.
    let editable = match &state.source {
        UiSource::Preview => MF_STRING,
        UiSource::Live(registry) if registry.settings.is_some() => MF_STRING,
        UiSource::Live(_) => MF_STRING | MF_GRAYED,
    };
    let checked = |on: bool| if on { editable | MF_CHECKED } else { editable };
    let summary = state.speed_summary();
    let line: Vec<u16> = summary
        .menu_line()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let clear = if summary.recorded {
        MF_STRING
    } else {
        MF_STRING | MF_GRAYED
    };
    let result = (|| unsafe {
        AppendMenuW(
            menu,
            checked(state.mode_icon),
            MENU_SHOW_MODE_ICON as usize,
            w!("中/英图标"),
        )?;
        AppendMenuW(
            menu,
            checked(state.mode_text),
            MENU_SHOW_MODE_TEXT as usize,
            w!("模式文字（拼音/英文）"),
        )?;
        AppendMenuW(
            menu,
            checked(state.speedometer)
                | if state.has_meter() {
                    MF_STRING
                } else {
                    MF_GRAYED
                },
            MENU_SHOW_SPEED as usize,
            w!("输入测速"),
        )?;
        AppendMenuW(
            menu,
            checked(state.punctuation_button),
            MENU_SHOW_PUNCTUATION as usize,
            w!("标点按钮"),
        )?;
        AppendMenuW(
            menu,
            checked(state.settings_button),
            MENU_SHOW_SETTINGS as usize,
            w!("齿轮按钮"),
        )?;
        AppendMenuW(menu, MF_SEPARATOR, 0, w!(""))?;
        AppendMenuW(
            menu,
            MF_STRING | MF_GRAYED,
            MENU_SPEED_SUMMARY as usize,
            PCWSTR(line.as_ptr()),
        )?;
        AppendMenuW(menu, clear, MENU_CLEAR_SPEED as usize, w!("清空测速记录…"))
    })();
    if let Err(error) = result {
        let _ = unsafe { DestroyMenu(menu) };
        return Err(error);
    }
    Ok(menu)
}

fn create_settings_menu(state: &WindowState) -> Result<HMENU> {
    let menu = unsafe { CreatePopupMenu()? };
    let mode_chinese = if state.mode == PreviewMode::Chinese {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let mode_direct = if state.mode == PreviewMode::Direct {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let punctuation = if state.full_width_punctuation {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let shift = if state.shift_toggle {
        MF_STRING | MF_CHECKED
    } else {
        MF_STRING
    };
    let traditional = MF_STRING
        | if state.traditional {
            MF_CHECKED
        } else {
            MF_STRING
        }
        | if state.supports_script_switch {
            MF_STRING
        } else {
            windows::Win32::UI::WindowsAndMessaging::MF_GRAYED
        };
    unsafe {
        let _ = AppendMenuW(menu, mode_chinese, MENU_CHINESE as usize, w!("中文模式"));
        let _ = AppendMenuW(menu, mode_direct, MENU_DIRECT as usize, w!("英文模式"));
        let _ = AppendMenuW(
            menu,
            punctuation,
            MENU_PUNCTUATION as usize,
            w!("中文全角标点"),
        );
        let _ = AppendMenuW(menu, shift, MENU_SHIFT as usize, w!("Shift 切换中英文"));
        let _ = AppendMenuW(menu, traditional, MENU_TRADITIONAL as usize, w!("繁体输出"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, w!(""));
        match create_toolbar_items_menu(state) {
            Ok(items) => {
                if let Err(error) = AppendMenuW(menu, MF_POPUP, items.0 as usize, w!("工具条显示"))
                {
                    let _ = DestroyMenu(items);
                    let _ = DestroyMenu(menu);
                    return Err(error);
                }
            }
            Err(error) => {
                let _ = DestroyMenu(menu);
                return Err(error);
            }
        }
        let can_save_orientation = match &state.source {
            UiSource::Preview => true,
            UiSource::Live(registry) => registry.settings.is_some(),
        };
        match create_appearance_menu(
            state.theme_preference,
            state.horizontal_candidates,
            can_save_orientation,
        ) {
            Ok(appearance) => {
                if let Err(error) = AppendMenuW(menu, MF_POPUP, appearance.0 as usize, w!("外观"))
                {
                    let _ = DestroyMenu(appearance);
                    let _ = DestroyMenu(menu);
                    return Err(error);
                }
            }
            Err(error) => {
                let _ = DestroyMenu(menu);
                return Err(error);
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, w!(""));
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            MENU_COLLAPSE as usize,
            if state.expanded {
                w!("折叠状态栏")
            } else {
                w!("展开状态栏")
            },
        );
        let settings_flags = if matches!(&state.source, UiSource::Live(registry) if registry.settings_launcher.is_some())
        {
            MF_STRING
        } else {
            MF_STRING | windows::Win32::UI::WindowsAndMessaging::MF_GRAYED
        };
        let _ = AppendMenuW(
            menu,
            settings_flags,
            MENU_MORE_SETTINGS as usize,
            w!("更多设置…"),
        );
        if matches!(&state.source, UiSource::Preview) {
            let _ = AppendMenuW(menu, MF_STRING, MENU_EXIT_PREVIEW as usize, w!("退出预览"));
        }
    }
    Ok(menu)
}

/// Called with the state free: it is borrowed here piece by piece, and not at all while the menu
/// is up.
fn show_context_menu(hwnd: HWND, window: &ToolbarWindow, anchor: MenuAnchor) {
    let Ok(menu) = create_settings_menu(&window.state.borrow()) else {
        return;
    };
    let previous_foreground = unsafe { GetForegroundWindow() };
    {
        let mut state = window.state.borrow_mut();
        state.menu_open = true;
        state.menu_input = (!previous_foreground.is_invalid())
            .then(|| input_target(previous_foreground))
            .flatten();
    }
    if previous_foreground != hwnd && !unsafe { SetForegroundWindow(hwnd) }.as_bool() {
        let mut state = window.state.borrow_mut();
        state.menu_open = false;
        state.menu_input = None;
        drop(state);
        let _ = unsafe { DestroyMenu(menu) };
        return;
    }
    let mut exclude = TPMPARAMS {
        cbSize: u32::try_from(size_of::<TPMPARAMS>()).unwrap_or(20),
        ..Default::default()
    };
    let _ = unsafe { GetWindowRect(hwnd, &mut exclude.rcExclude) };
    let placement = menu_placement(hwnd, &window.state.borrow(), anchor);
    // The menu dispatches this thread's messages until it closes; the toolbar's own painting
    // and timer are among them.
    let selection = unsafe {
        TrackPopupMenuEx(
            menu,
            (TPM_NONOTIFY | TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_WORKAREA).0 | placement.alignment,
            placement.point.x,
            placement.point.y,
            hwnd,
            Some(&raw const exclude),
        )
    }
    .0 as u32;
    window.state.borrow_mut().menu_open = false;
    let _ = unsafe { PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
    restore_foreground_after_menu(hwnd, previous_foreground);
    let _ = unsafe { DestroyMenu(menu) };
    apply_menu_selection(hwnd, window, selection, previous_foreground);
    window.state.borrow_mut().menu_input = None;
}

/// Called with the state free, like [`show_context_menu`]: some entries end in a message box, or
/// open the settings window.
fn apply_menu_selection(
    hwnd: HWND,
    window: &ToolbarWindow,
    selection: u32,
    previous_foreground: HWND,
) {
    if let Some(preference) = ThemePreference::from_menu_id(selection) {
        let saved = apply_theme_preference(hwnd, &mut window.state.borrow_mut(), preference);
        if let Err(error) = saved {
            eprintln!("could not save status-bar appearance: {error}");
            let _ = unsafe {
                MessageBoxW(
                    Some(hwnd),
                    w!("无法保存外观设置，请稍后重试。当前设置没有更改。"),
                    w!("输入法设置"),
                    MB_OK | MB_ICONWARNING,
                )
            };
        }
        return;
    }
    match selection {
        MENU_MORE_SETTINGS => {
            let open = window.state.borrow().settings_launcher();
            if let Some(open) = open {
                open();
            }
        }
        MENU_HORIZONTAL_CANDIDATES => toggle_horizontal_candidates(hwnd, window),
        MENU_SHOW_MODE_ICON
        | MENU_SHOW_MODE_TEXT
        | MENU_SHOW_SPEED
        | MENU_SHOW_PUNCTUATION
        | MENU_SHOW_SETTINGS => {
            let mut items = window.state.borrow().chosen_items();
            let item = match selection {
                MENU_SHOW_MODE_ICON => &mut items.mode_icon,
                MENU_SHOW_MODE_TEXT => &mut items.mode_text,
                MENU_SHOW_SPEED => &mut items.speed,
                MENU_SHOW_PUNCTUATION => &mut items.punctuation,
                _ => &mut items.settings,
            };
            *item = !*item;
            set_toolbar_items(hwnd, window, items);
        }
        MENU_CLEAR_SPEED => clear_speed_records(hwnd, window),
        MENU_EXIT_PREVIEW => {
            let preview = matches!(&window.state.borrow().source, UiSource::Preview);
            if preview {
                let _ = unsafe { DestroyWindow(hwnd) };
            }
        }
        _ => apply_state_selection(
            hwnd,
            &mut window.state.borrow_mut(),
            selection,
            previous_foreground,
        ),
    }
    repaint(hwnd);
}

/// The menu entries that only change the state: nothing they do opens another window.
fn apply_state_selection(
    hwnd: HWND,
    state: &mut WindowState,
    selection: u32,
    previous_foreground: HWND,
) {
    match selection {
        MENU_CHINESE => {
            if apply_frontend_command_to(
                state,
                Some(previous_foreground),
                FrontendCommandKind::SetChinese,
            ) {
                state.mode = PreviewMode::Chinese;
            }
        }
        MENU_DIRECT => {
            if apply_frontend_command_to(
                state,
                Some(previous_foreground),
                FrontendCommandKind::SetDirect,
            ) {
                state.mode = PreviewMode::Direct;
            }
        }
        MENU_PUNCTUATION => {
            if apply_frontend_command_to(
                state,
                Some(previous_foreground),
                FrontendCommandKind::TogglePunctuation,
            ) {
                state.full_width_punctuation = !state.full_width_punctuation;
            }
        }
        MENU_SHIFT => {
            if apply_frontend_command_to(
                state,
                Some(previous_foreground),
                FrontendCommandKind::ToggleShift,
            ) {
                state.shift_toggle = !state.shift_toggle;
            }
        }
        MENU_TRADITIONAL => {
            if state.supports_script_switch
                && apply_frontend_command_to(
                    state,
                    Some(previous_foreground),
                    FrontendCommandKind::ToggleTraditional,
                )
            {
                state.traditional = !state.traditional;
            }
        }
        MENU_COLLAPSE => {
            state.expanded = !state.expanded;
            resize_and_save(hwnd, state);
        }
        _ => {}
    }
}

fn apply_theme_preference(
    hwnd: HWND,
    state: &mut WindowState,
    preference: ThemePreference,
) -> Result<()> {
    // Only publish a new preference after durable storage succeeds. Older hosts
    // ignore this host-local value, so changing themes does not alter the IPC schema.
    if let UiSource::Live(registry) = &state.source {
        if let Some(store) = &registry.settings {
            let mut store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut doc = store.document();
            doc.preferences.appearance.theme = preference.value() as u8;
            store.replace_document(doc).map_err(|error| {
                Error::new(windows::Win32::Foundation::E_FAIL, error.to_string())
            })?;
            drop(store);
            registry.notify_appearance_changed();
        } else {
            preference.save_to(APPEARANCE_KEY)?;
            registry.notify_appearance_changed();
        }
    }
    state.theme_preference = preference;
    set_theme(hwnd, state, preference.resolve(Theme::system()));
    repaint(hwnd);
    Ok(())
}

/// Switches between the light and the dark tone. The two may use speed panels of different
/// widths (docs/154), so the window is resized when the layout changed.
fn set_theme(hwnd: HWND, state: &mut WindowState, theme: Theme) {
    let width = state.layout().width;
    state.theme = theme;
    apply_frame(hwnd, state);
    if state.layout().width != width {
        apply_size(hwnd, &state.layout(), state.ui_scale, state.high_dpi_ui_scale);
    }
}

/// Shows or hides toolbar items (docs/121, docs/123). A live host writes the preference and
/// re-lays out through `apply_runtime_preferences`, so the settings window shows the same value;
/// the preview only changes itself.
///
/// Called with the state free: a failed save ends in a message box.
fn set_toolbar_items(hwnd: HWND, window: &ToolbarWindow, items: ToolbarItems) {
    let saved = {
        let mut state = window.state.borrow_mut();
        let state = &mut *state;
        let UiSource::Live(registry) = &state.source else {
            state.set_chosen_items(items);
            apply_size(hwnd, &state.layout(), state.ui_scale, state.high_dpi_ui_scale);
            return;
        };
        let Some(store) = &registry.settings else {
            return;
        };
        let saved = {
            let mut store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut doc = store.document();
            let toolbar = &mut doc.preferences.toolbar;
            toolbar.mode_icon = items.mode_icon;
            toolbar.mode_text = items.mode_text;
            toolbar.speedometer = items.speed;
            toolbar.punctuation = items.punctuation;
            toolbar.settings_button = items.settings;
            store.replace_document(doc)
        };
        if saved.is_ok() {
            apply_runtime_preferences(hwnd, state);
        }
        saved
    };
    if let Err(error) = saved {
        eprintln!("toolbar preference save failed: {error}");
        let _ = unsafe {
            MessageBoxW(
                Some(hwnd),
                w!("无法保存工具条设置，请稍后重试。当前设置没有更改。"),
                w!("输入法设置"),
                MB_OK | MB_ICONWARNING,
            )
        };
    }
}

/// Same confirmation as the settings window's button; the preview's sample is left alone.
/// Called with the state free: it asks in a message box first.
fn clear_speed_records(hwnd: HWND, window: &ToolbarWindow) {
    let confirmed = unsafe {
        MessageBoxW(
            Some(hwnd),
            w!("清空测速记录？今日里程和最高纪录都会清零。"),
            w!("输入法设置"),
            MB_OKCANCEL | MB_ICONQUESTION,
        )
    } == IDOK;
    if !confirmed {
        return;
    }
    let cleared = {
        let state = window.state.borrow();
        let UiSource::Live(registry) = &state.source else {
            return;
        };
        let Some(speed) = &registry.typing_speed else {
            return;
        };
        speed.clear()
    };
    if let Err(error) = cleared {
        eprintln!("typing-speed clear failed: {error}");
        let _ = unsafe {
            MessageBoxW(
                Some(hwnd),
                w!("无法清空测速记录，请稍后重试。"),
                w!("输入法设置"),
                MB_OK | MB_ICONWARNING,
            )
        };
        return;
    }
    // The next refresh reads the emptied meter instead of easing down from the old reading.
    window.state.borrow_mut().speed = SpeedView::OFF;
}

/// Collapsing or expanding re-anchors the toolbar; a saved position follows it so the next start
/// puts it back where it now is.
fn resize_and_save(hwnd: HWND, state: &WindowState) {
    let moved = apply_size(hwnd, &state.layout(), state.ui_scale, state.high_dpi_ui_scale);
    save_toolbar_state(hwnd, state, moved && state.saved_position.is_some());
}

fn toggle_horizontal_candidates(hwnd: HWND, window: &ToolbarWindow) {
    let saved = {
        let mut state = window.state.borrow_mut();
        let state = &mut *state;
        let UiSource::Live(registry) = &state.source else {
            state.horizontal_candidates = !state.horizontal_candidates;
            return;
        };
        let Some(store) = &registry.settings else {
            return;
        };
        let saved = {
            let mut store = store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut doc = store.document();
            doc.preferences.appearance.orientation =
                u8::from(doc.preferences.appearance.orientation != 1);
            store.replace_document(doc)
        };
        if saved.is_ok() {
            registry.notify_appearance_changed();
            apply_runtime_preferences(hwnd, state);
        }
        saved
    };
    if let Err(error) = saved {
        eprintln!("orientation preference save failed: {error}");
        let _ = unsafe {
            MessageBoxW(
                Some(hwnd),
                w!("无法保存候选排列设置，请稍后重试。当前设置没有更改。"),
                w!("输入法设置"),
                MB_OK | MB_ICONWARNING,
            )
        };
    }
}

fn apply_frontend_command(state: &WindowState, command: FrontendCommandKind) -> bool {
    apply_frontend_command_to(state, None, command)
}

fn apply_frontend_command_to(
    state: &WindowState,
    target: Option<HWND>,
    command: FrontendCommandKind,
) -> bool {
    if let UiSource::Live(registry) = &state.source {
        target.map_or_else(
            || registry.queue_for_foreground(command),
            |window| registry.queue_for_window(window, state.menu_input, command),
        )
    } else {
        true
    }
}

fn restore_foreground_after_menu(menu_owner: HWND, previous: HWND) {
    let current = unsafe { GetForegroundWindow() };
    if should_restore_foreground(menu_owner, previous, current)
        && unsafe { IsWindow(Some(previous)) }.as_bool()
    {
        let _ = unsafe { SetForegroundWindow(previous) };
    }
}

fn should_restore_foreground(menu_owner: HWND, previous: HWND, current: HWND) -> bool {
    !previous.is_invalid() && previous != menu_owner && current == menu_owner
}

fn refresh_live_state(hwnd: HWND, state: &mut WindowState) {
    apply_runtime_preferences(hwnd, state);
    refresh_speed(hwnd, state);
    if state.menu_open {
        return;
    }
    let UiSource::Live(registry) = &state.source else {
        return;
    };
    let view = registry.view_for_foreground();
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    if !state.preferences_visible {
        if visible {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        return;
    }
    match view {
        Some(view) => {
            let changed = state.mode != view.mode
                || state.full_width_punctuation != view.full_width_punctuation
                || state.shift_toggle != view.shift_toggle
                || state.traditional != view.traditional
                || state.supports_script_switch != view.supports_script_switch;
            state.mode = view.mode;
            state.full_width_punctuation = view.full_width_punctuation;
            state.shift_toggle = view.shift_toggle;
            state.traditional = view.traditional;
            state.supports_script_switch = view.supports_script_switch;
            if changed {
                repaint(hwnd);
            }
            if visible {
                keep_above_ordinary_windows(hwnd, state);
            } else {
                show_on_top(hwnd, state);
            }
        }
        None if visible && state.preferences_auto_hide => {
            let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
        }
        None => {
            if visible {
                keep_above_ordinary_windows(hwnd, state);
            } else if !state.preferences_auto_hide {
                show_on_top(hwnd, state);
            }
        }
    }
}

/// Shows the toolbar at its home and re-enters the topmost band. `ShowWindow` alone keeps
/// whatever z-order the hidden window had, so a toolbar Windows had pushed beneath ordinary
/// windows came back "visible" yet fully covered (2026-11-11).
fn show_on_top(hwnd: HWND, state: &mut WindowState) {
    return_home(hwnd, state);
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
        )
    };
    state.z_order_checked_at = Some(Instant::now());
}

/// A toolbar can keep `WS_EX_TOPMOST` yet be ordered beneath ordinary windows (seen after the
/// display dropped to 1024×768 and came back), so while it stays up it checks once a second.
fn keep_above_ordinary_windows(hwnd: HWND, state: &mut WindowState) {
    let now = Instant::now();
    if state
        .z_order_checked_at
        .is_some_and(|at| now.saturating_duration_since(at) < Z_ORDER_CHECK_INTERVAL)
    {
        return;
    }
    state.z_order_checked_at = Some(now);
    if covered_by_ordinary_window(windows_above(hwnd)) {
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            )
        };
    }
}

const Z_ORDER_CHECK_INTERVAL: Duration = Duration::from_secs(1);
/// Hidden topmost helpers (tooltips and the like) can stack up above the toolbar; the walk stops
/// at the first visible ordinary window anyway.
const Z_ORDER_WALK_LIMIT: usize = 2_048;

#[derive(Clone, Copy, Debug)]
struct WindowAbove {
    visible: bool,
    topmost: bool,
    /// Cloaked windows (other virtual desktops, suspended apps) report visible but draw nothing.
    cloaked: bool,
}

/// In a healthy z-order every window above a topmost toolbar is itself topmost (or belongs to a
/// shell band above it); a visible, uncloaked ordinary window above means the toolbar fell out
/// of the topmost band.
fn covered_by_ordinary_window(above: impl IntoIterator<Item = WindowAbove>) -> bool {
    above
        .into_iter()
        .any(|window| window.visible && !window.topmost && !window.cloaked)
}

fn windows_above(hwnd: HWND) -> impl Iterator<Item = WindowAbove> {
    let mut current = hwnd;
    std::iter::from_fn(move || {
        current = unsafe { GetWindow(current, GW_HWNDPREV) }.ok()?;
        (!current.is_invalid()).then_some(current)
    })
    .take(Z_ORDER_WALK_LIMIT)
    .map(|window| {
        let visible = unsafe { IsWindowVisible(window) }.as_bool();
        let topmost =
            unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0;
        WindowAbove {
            visible,
            topmost,
            cloaked: visible && !topmost && is_cloaked(window),
        }
    })
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            u32::try_from(size_of::<u32>()).unwrap_or(4),
        )
    }
    .is_ok_and(|()| cloaked != 0)
}

/// Back to the saved position when one is remembered, otherwise wherever it is; either way kept
/// inside the work area. A smaller display clamps the toolbar without saving that spot, so once
/// the display is back the toolbar returns to where the user put it.
fn return_home(hwnd: HWND, state: &WindowState) {
    let mut window = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut window) }.is_err() {
        return;
    }
    let (saved_x, saved_y) = match (state.remember_position, state.saved_position) {
        (true, Some([x, y])) => (x, y),
        _ => {
            clamp_to_visible_work_area(hwnd);
            return;
        }
    };
    let monitor = unsafe { MonitorFromPoint(POINT { x: saved_x, y: saved_y }, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return;
    }
    let target_base_dpi = crate::dpi_util::monitor_dpi(monitor);
    let target_eff_dpi =
        crate::dpi_util::effective_dpi(target_base_dpi, state.ui_scale, state.high_dpi_ui_scale);
    let layout = state.layout();
    let target_w = scale(layout.width, target_eff_dpi);
    let target_h = scale(layout.height, target_eff_dpi);
    let target = resolve_saved_toolbar_rect(
        [saved_x, saved_y],
        state.saved_work_area,
        state.saved_dpi,
        info.rcWork,
        target_base_dpi,
        layout.width,
        layout.height,
        state.ui_scale,
        state.high_dpi_ui_scale,
    );
    let size_differs = window.right.saturating_sub(window.left) != target_w
        || window.bottom.saturating_sub(window.top) != target_h;
    if target.x != window.left || target.y != window.top || size_differs {
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                target.x,
                target.y,
                target_w,
                target_h,
                SWP_NOACTIVATE
                    | SWP_NOOWNERZORDER
                    | SWP_NOZORDER
                    | if size_differs {
                        windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0)
                    } else {
                        SWP_NOSIZE
                    },
            )
        };
    }
}

/// Runs on the existing 100 ms refresh; no extra timer is needed while the digits are idle.
fn refresh_speed(hwnd: HWND, state: &mut WindowState) {
    let UiSource::Live(registry) = &state.source else {
        return;
    };
    let Some(speed) = &registry.typing_speed else {
        return;
    };
    speed.save(false);
    if !state.speedometer {
        return;
    }
    let reading = speed.reading();
    let next = state
        .speed
        .eased_toward(reading.phase, reading.cpm, reading.today_best)
        .with_history(reading.history);
    let changed = next.paints_differently(&state.speed)
        || (state.speed_look() == PanelLook::Matrix && next.history != state.speed.history);
    state.speed = next;
    if changed && unsafe { IsWindowVisible(hwnd) }.as_bool() {
        repaint(hwnd);
    }
}

fn open_settings_message() -> u32 {
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe {
        windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(w!(
            "MaNongIme.OpenSettings.v1"
        ))
    })
}
fn reset_position_message() -> u32 {
    static MESSAGE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MESSAGE.get_or_init(|| unsafe {
        windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(w!(
            "MaNongIme.ResetPosition.v1"
        ))
    })
}
fn save_toolbar_state(hwnd: HWND, state: &WindowState, position: bool) {
    let UiSource::Live(registry) = &state.source else {
        return;
    };
    let Some(store) = &registry.settings else {
        return;
    };
    let mut store = store
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut doc = store.document();
    doc.preferences.toolbar.collapsed = !state.expanded;
    if position && doc.preferences.toolbar.remember_position {
        let mut r = RECT::default();
        if unsafe { GetWindowRect(hwnd, &raw mut r) }.is_ok() {
            doc.preferences.toolbar.position = Some([r.left, r.top]);
            let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
            let mut info = MONITORINFO {
                cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
                doc.preferences.toolbar.position_work_area = Some([
                    info.rcWork.left,
                    info.rcWork.top,
                    info.rcWork.right,
                    info.rcWork.bottom,
                ]);
            }
            doc.preferences.toolbar.position_dpi =
                u16::try_from(crate::dpi_util::monitor_dpi(monitor)).ok();
        }
    }
    if let Err(error) = store.replace_document(doc) {
        eprintln!("toolbar preference save failed: {error}");
    }
}
fn apply_runtime_preferences(hwnd: HWND, state: &mut WindowState) {
    if !matches!(&state.source,UiSource::Live(registry) if registry.settings.is_some()) {
        return;
    }
    let doc = ime_preferences_windows::current();
    if state.preferences_revision == doc.revision {
        return;
    }
    let first = state.preferences_revision == 0;
    state.preferences_revision = doc.revision;
    let width_before = state.layout().width;
    let scale_before = state.ui_scale;
    let high_scale_before = state.high_dpi_ui_scale;
    let p = &doc.preferences.toolbar;
    state.preferences_visible = p.visible;
    state.preferences_auto_hide = p.auto_hide;
    state.theme_preference =
        ThemePreference::from_value(u32::from(doc.preferences.appearance.theme));
    // Keep the previous release's theme store in sync for rollback; the JSON
    // document remains authoritative for this release.
    let _ = state.theme_preference.save_to(APPEARANCE_KEY);
    let prev_skin = state.skin;
    let prev_theme = state.theme;
    state.theme = state.theme_preference.resolve(Theme::system());
    let appearance = &doc.preferences.appearance;
    state.skin = appearance.skin;
    if prev_skin != state.skin || prev_theme != state.theme {
        crate::diag_log::log_info(
            "skin",
            "toolbar_skin_applied",
            &format!(
                "skin={} theme_pref={} effective_theme={:?}",
                state.skin, doc.preferences.appearance.theme, state.theme
            ),
        );
    }
    state.font = appearance.font.clone();
    state.ui_scale = appearance.ui_scale.clamp(
        ime_preferences_windows::UI_SCALE_MIN,
        ime_preferences_windows::UI_SCALE_MAX,
    );
    state.high_dpi_ui_scale = if appearance.high_dpi_ui_scale == 0 {
        0
    } else {
        appearance.high_dpi_ui_scale.clamp(
            ime_preferences_windows::UI_SCALE_MIN,
            ime_preferences_windows::UI_SCALE_MAX,
        )
    };
    state.horizontal_candidates = appearance.orientation == 1;
    apply_frame(hwnd, state);
    state.speed_looks = [
        speed_readout::look_for(&appearance.speed_light, false, appearance.skin),
        speed_readout::look_for(&appearance.speed_dark, true, appearance.skin),
    ];
    let items = ToolbarItems::from_preferences(p);
    let items_changed = state.expanded == p.collapsed || state.chosen_items() != items;
    if items_changed {
        state.expanded = !p.collapsed;
        state.set_chosen_items(items);
        state.hovered = None;
        if !state.speedometer {
            state.speed = SpeedView::OFF;
        }
    }
    let restoring_saved_pos = p.remember_position && (first || state.saved_position != p.position);
    if restoring_saved_pos {
        if let Some([x, y]) = p.position {
            let monitor =
                unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
            let mut info = MONITORINFO {
                cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
                ..Default::default()
            };
            let target_base_dpi = crate::dpi_util::monitor_dpi(monitor);
            let target_eff_dpi = crate::dpi_util::effective_dpi(
                target_base_dpi,
                state.ui_scale,
                state.high_dpi_ui_scale,
            );
            let layout = state.layout();
            let target_w = scale(layout.width, target_eff_dpi);
            let target_h = scale(layout.height, target_eff_dpi);
            let origin = if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
                resolve_saved_toolbar_rect(
                    [x, y],
                    p.position_work_area,
                    p.position_dpi,
                    info.rcWork,
                    target_base_dpi,
                    layout.width,
                    layout.height,
                    state.ui_scale,
                    state.high_dpi_ui_scale,
                )
            } else {
                clamped_drag_origin(hwnd, POINT { x, y })
            };
            let _ = unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    origin.x,
                    origin.y,
                    target_w,
                    target_h,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                )
            };
        } else {
            apply_size(
                hwnd,
                &state.layout(),
                state.ui_scale,
                state.high_dpi_ui_scale,
            );
            if !first {
                place_initial(hwnd);
            }
        }
    } else if items_changed
        || state.layout().width != width_before
        || state.ui_scale != scale_before
        || state.high_dpi_ui_scale != high_scale_before
    {
        // A speed panel of another width (the dot matrix, docs/154) or UI scale resizes the toolbar.
        let moved = apply_size(
            hwnd,
            &state.layout(),
            state.ui_scale,
            state.high_dpi_ui_scale,
        );
        // The width change re-anchored the toolbar; keep a saved position in step with it.
        if moved && !first && p.remember_position && p.position.is_some() {
            save_toolbar_state(hwnd, state, true);
        }
    }
    state.saved_position = p.position;
    state.saved_work_area = p.position_work_area;
    state.saved_dpi = p.position_dpi;
    state.remember_position = p.remember_position;
    repaint(hwnd);
}

fn paint(hwnd: HWND, state: &mut WindowState) {
    let mut paint = PAINTSTRUCT::default();
    let dc = unsafe { BeginPaint(hwnd, &mut paint) };
    if dc.is_invalid() {
        return;
    }
    let mut client = RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut client) };
    let width = client.right.saturating_sub(client.left).max(1);
    let height = client.bottom.saturating_sub(client.top).max(1);
    let window_dpi = effective_dpi(hwnd, state.ui_scale, state.high_dpi_ui_scale);
    state.prepare_dpi(window_dpi);
    if let Some(buffer) = CompatibleBuffer::create(dc, width, height) {
        paint_surface(buffer.memory, &client, window_dpi, state);
        let _ = unsafe { BitBlt(dc, 0, 0, width, height, Some(buffer.memory), 0, 0, SRCCOPY) };
    } else {
        paint_surface(dc, &client, window_dpi, state);
    }
    let _ = unsafe { EndPaint(hwnd, &paint) };
}

/// The radius GDI draws the frame with, a little over what the window manager clips to.
const fn frame_radius(corner: WindowCorner) -> i32 {
    match corner {
        WindowCorner::Round => 9,
        WindowCorner::RoundSmall => 5,
        WindowCorner::Square => 0,
    }
}

fn paint_surface(dc: HDC, client: &RECT, dpi: u32, state: &WindowState) {
    let palette = state.palette();
    let shape = state.shape();
    let radius = scale(frame_radius(shape.window), dpi);
    fill_solid(dc, client, palette.surface);
    fill_rounded(dc, *client, radius, palette.surface, palette.border);
    if let Some(gloss) = palette.gloss {
        // One pixel row under the border, clear of the rounded corners.
        let line = (dpi / 96).max(1) as i32;
        fill_solid(
            dc,
            &rect(
                client.left + radius.max(1),
                client.top + 1,
                client.right - radius.max(1),
                client.top + 1 + line,
            ),
            gloss,
        );
    }
    if let Some(target) = state.hovered {
        let layout = state.layout();
        let area = match target {
            HoverTarget::Mode => layout.mode_area,
            HoverTarget::Punctuation => layout.punctuation,
            HoverTarget::Settings => layout.settings,
            HoverTarget::Expand => rect(4, 4, layout.width - 4, layout.height - 4),
        };
        let color = if state.pressed_at.is_some() && !state.dragged {
            palette.pressed
        } else {
            palette.hover
        };
        fill_rounded(
            dc,
            scale_rect(area, dpi),
            scale(i32::from(shape.badge_radius), dpi),
            color,
            color,
        );
    }
    if state.expanded {
        paint_expanded(dc, dpi, state);
    } else {
        paint_collapsed(dc, dpi, state);
    }
}

fn paint_expanded(dc: HDC, dpi: u32, state: &WindowState) {
    let layout = state.layout();
    let palette = state.palette();
    draw_icon(dc, state.icons.product.0, scale_rect(layout.app, dpi));
    if shown(layout.mode) {
        paint_mode(dc, dpi, layout.mode, false, state);
    }
    if shown(layout.label) {
        draw_user_label(
            dc,
            if state.mode == PreviewMode::Chinese {
                "拼音"
            } else {
                "英文"
            },
            scale_rect(layout.label, dpi),
            dpi,
            16,
            FW_SEMIBOLD.0 as i32,
            palette.text,
            &state.font,
        );
    }
    if shown(layout.speed) {
        paint_speed(dc, dpi, layout.speed, false, state);
    }
    for x in layout.separators.into_iter().flatten() {
        fill_solid(
            dc,
            &scale_rect(rect(x, 10, x + 1, 30), dpi),
            palette.separator,
        );
    }
    if shown(layout.punctuation) {
        draw_user_label(
            dc,
            if state.full_width_punctuation {
                "，。"
            } else {
                ", ."
            },
            scale_rect(layout.punctuation, dpi),
            dpi,
            18,
            FW_SEMIBOLD.0 as i32,
            palette.tools,
            &state.font,
        );
    }
    if shown(layout.settings) {
        draw_label(
            dc,
            "\u{e713}",
            scale_rect(layout.settings, dpi),
            dpi,
            18,
            FW_NORMAL.0 as i32,
            palette.tools,
            w!("Segoe Fluent Icons"),
        );
    }
}

fn paint_collapsed(dc: HDC, dpi: u32, state: &WindowState) {
    let layout = state.layout();
    draw_icon(dc, state.icons.product.0, scale_rect(layout.app, dpi));
    if shown(layout.mode) {
        paint_mode(dc, dpi, layout.mode, true, state);
    }
    if shown(layout.speed) {
        paint_speed(dc, dpi, layout.speed, true, state);
    }
}

/// The 中/英 mark. The existing skins keep the orange and blue icons; a skin with a badge colour
/// draws a filled block for Chinese and an outlined one for English (docs/154).
fn paint_mode(dc: HDC, dpi: u32, area: RECT, small: bool, state: &WindowState) {
    let palette = state.palette();
    let Some((fill, text)) = palette.badge else {
        draw_icon(
            dc,
            state.icons.mode(state.mode, small),
            scale_rect(area, dpi),
        );
        return;
    };
    let radius = i32::from(state.shape().badge_radius);
    let radius = scale(if small { radius.min(4) } else { radius }, dpi);
    let chinese = state.mode == PreviewMode::Chinese;
    // The outlined block keeps the toolbar's text colour, which reads on every surface.
    let (inside, mark) = if chinese {
        (fill, text)
    } else {
        (palette.surface, palette.text)
    };
    fill_rounded(dc, scale_rect(area, dpi), radius, inside, fill);
    draw_user_label(
        dc,
        if chinese { "中" } else { "英" },
        scale_rect(area, dpi),
        dpi,
        if small { 11 } else { 15 },
        FW_BOLD.0 as i32,
        mark,
        &state.font,
    );
}

/// A roadside speed sign: a dark LED panel in the dark theme, a light wash of the tier colour in
/// the light theme (docs/122). The compact panel shows only the digits and a thin bar; the full one
/// adds the unit label.
fn paint_speed(dc: HDC, dpi: u32, panel: RECT, compact: bool, state: &WindowState) {
    let view = state.speed;
    let radius = i32::from(state.shape().panel_radius);
    let radius = if compact { radius.min(4) } else { radius };
    let style = match state.speed_look() {
        PanelLook::Readout(style) => style,
        PanelLook::Matrix => return paint_matrix(dc, dpi, panel, compact, view, radius),
    };
    let geometry = if compact {
        ReadoutGeometry {
            digit_left: panel.left as f32 + 4.0,
            digit_top: panel.top as f32 + 5.0,
            digit_width: 8.0,
            digit_height: 13.0,
            stroke: 2.0,
            digit_gap: 2.5,
            bar: Some([panel.left as f32 + 4.0, panel.top as f32 + 20.0, 34.0, 1.5]),
        }
    } else {
        ReadoutGeometry {
            digit_left: panel.left as f32 + 6.0,
            digit_top: panel.top as f32 + 3.5,
            digit_width: 10.0,
            digit_height: 16.0,
            stroke: 2.4,
            digit_gap: 2.0,
            bar: Some([panel.left as f32 + 6.0, panel.top as f32 + 23.0, 72.0, 2.0]),
        }
    };
    let color = style.tier(view.shown());
    let off = view.phase == SpeedPhase::Off;
    let colors = style.colors(color, off);
    let text = if off {
        [' ', '-', '-']
    } else {
        let digits: Vec<char> = format!("{:>3}", view.shown()).chars().collect();
        [digits[0], digits[1], digits[2]]
    };

    fill_rounded(
        dc,
        scale_rect(panel, dpi),
        scale(radius, dpi),
        color_ref(style.fill(color)),
        color_ref(style.outline(color)),
    );
    // Inset by 2 so the pixel block stays inside the rounded corners.
    let inner = scale_rect(
        rect(
            panel.left + 2,
            panel.top + 2,
            panel.right - 2,
            panel.bottom - 2,
        ),
        dpi,
    );
    let width = inner.right.saturating_sub(inner.left).max(1);
    let height = inner.bottom.saturating_sub(inner.top).max(1);
    let mut pixels = speed_readout::Pixels::new(
        width as usize,
        height as usize,
        dpi as f32 / 96.0,
        inner.left as f32,
        inner.top as f32,
        style.fill(color),
    );
    speed_readout::paint(&mut pixels, &geometry, text, view.lit_bars(), colors);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: the pixel block is width x height 32-bit pixels and outlives the call.
    unsafe {
        SetDIBitsToDevice(
            dc,
            inner.left,
            inner.top,
            width as u32,
            height as u32,
            0,
            0,
            0,
            height as u32,
            pixels.data.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
        );
    }
    if !compact {
        let label = if view.phase == SpeedPhase::Summary {
            "区间"
        } else {
            "字/分"
        };
        let label_color = style.label(color, off);
        draw_user_label(
            dc,
            label,
            scale_rect(
                rect(
                    panel.left + 43,
                    panel.top + 2,
                    panel.right - 2,
                    panel.top + 23,
                ),
                dpi,
            ),
            dpi,
            12,
            FW_SEMIBOLD.0 as i32,
            color_ref(label_color),
            &state.font,
        );
    }
}

/// The dot matrix (docs/154): the number right-aligned in a three-digit cell, then four rows of
/// dots, one column per four seconds of the last minute (the newest seven when compact).
fn paint_matrix(dc: HDC, dpi: u32, panel: RECT, compact: bool, view: SpeedView, radius: i32) {
    let off = view.phase == SpeedPhase::Off;
    let area = scale_rect(panel, dpi);
    fill_rounded(
        dc,
        area,
        scale(radius, dpi),
        color_ref(speed_readout::MATRIX_PANEL),
        color_ref(speed_readout::MATRIX_BORDER),
    );
    let (cell_right, size) = if compact { (26, 12) } else { (35, 16) };
    let digits = if off {
        speed_readout::mix(
            speed_readout::MATRIX_PANEL,
            speed_readout::MATRIX_DIGITS,
            0.35,
        )
    } else {
        speed_readout::MATRIX_DIGITS
    };
    draw_text(
        dc,
        &if off {
            "--".to_owned()
        } else {
            view.shown().to_string()
        },
        scale_rect(
            rect(
                panel.left + 2,
                panel.top,
                panel.left + cell_right,
                panel.bottom,
            ),
            dpi,
        ),
        dpi,
        size,
        FW_BOLD.0 as i32,
        color_ref(digits),
        w!("Segoe UI"),
        DT_RIGHT,
    );
    let columns = if compact { 7 } else { HISTORY_COLUMNS };
    let rows = speed_readout::MATRIX_ROWS.len();
    let (dot, pitch) = speed_readout::matrix_dots(dpi as f32 / 96.0, compact);
    let block_width = pitch * (columns as i32 - 1) + dot;
    let block_height = pitch * (rows as i32 - 1) + dot;
    let left = area.right - scale(if compact { 5 } else { 8 }, dpi) - block_width;
    let top = area.top + (area.bottom - area.top - block_height) / 2;
    // One brush per colour: unlit first, then each row's own.
    let mut colors = vec![speed_readout::MATRIX_UNLIT];
    colors.extend(speed_readout::MATRIX_ROWS);
    for (index, color) in colors.into_iter().enumerate() {
        let brush = unsafe { CreateSolidBrush(color_ref(color)) };
        if brush.is_invalid() {
            continue;
        }
        for column in 0..columns {
            let lit = usize::from(view.history[HISTORY_COLUMNS - columns + column]);
            for row in 0..rows {
                // Brush 0 paints the dots above a column's height, brush `row + 1` those in it.
                if (index == 0) != (row >= lit) || (index > 0 && index != row + 1) {
                    continue;
                }
                let x = left + column as i32 * pitch;
                let y = top + (rows - 1 - row) as i32 * pitch;
                unsafe { FillRect(dc, &rect(x, y, x + dot, y + dot), brush) };
            }
        }
        let _ = unsafe { DeleteObject(HGDIOBJ(brush.0)) };
    }
}

const fn color_ref([red, green, blue]: [u8; 3]) -> COLORREF {
    rgb(red, green, blue)
}

fn draw_icon(dc: HDC, icon: HICON, rect: RECT) {
    if icon.is_invalid() {
        return;
    }
    let _ = unsafe {
        DrawIconEx(
            dc,
            rect.left,
            rect.top,
            icon,
            rect.right - rect.left,
            rect.bottom - rect.top,
            0,
            None,
            windows::Win32::UI::WindowsAndMessaging::DI_NORMAL,
        )
    };
}

fn fill_solid(dc: HDC, rect: &RECT, color: COLORREF) {
    let brush = unsafe { CreateSolidBrush(color) };
    if brush.is_invalid() {
        return;
    }
    unsafe { FillRect(dc, rect, brush) };
    let _ = unsafe { DeleteObject(HGDIOBJ(brush.0)) };
}

fn fill_rounded(dc: HDC, area: RECT, radius: i32, fill: COLORREF, border: COLORREF) {
    let brush = unsafe { CreateSolidBrush(fill) };
    let pen = unsafe { CreatePen(PS_SOLID, 1, border) };
    if !brush.is_invalid() && !pen.is_invalid() {
        unsafe {
            let old_brush = SelectObject(dc, HGDIOBJ(brush.0));
            let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
            let _ = RoundRect(
                dc,
                area.left,
                area.top,
                area.right,
                area.bottom,
                radius * 2,
                radius * 2,
            );
            SelectObject(dc, old_pen);
            SelectObject(dc, old_brush);
        }
    }
    unsafe {
        if !pen.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(pen.0));
        }
        if !brush.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(brush.0));
        }
    }
}

struct CompatibleBuffer {
    memory: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
}

impl CompatibleBuffer {
    fn create(target: HDC, width: i32, height: i32) -> Option<Self> {
        let memory = unsafe { CreateCompatibleDC(Some(target)) };
        if memory.is_invalid() {
            return None;
        }
        let bitmap = unsafe { CreateCompatibleBitmap(target, width.max(1), height.max(1)) };
        if bitmap.is_invalid() {
            let _ = unsafe { DeleteDC(memory) };
            return None;
        }
        let old_bitmap = unsafe { SelectObject(memory, HGDIOBJ(bitmap.0)) };
        Some(Self {
            memory,
            bitmap,
            old_bitmap,
        })
    }
}

impl Drop for CompatibleBuffer {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.memory, self.old_bitmap);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.memory);
        }
    }
}

/// Text centred in `rect` using the user's preferred font family (with safe fallback).
#[allow(clippy::too_many_arguments)]
fn draw_user_label(
    dc: HDC,
    text: &str,
    rect: RECT,
    dpi: u32,
    logical_size: i32,
    weight: i32,
    color: COLORREF,
    family: &str,
) {
    let font = create_user_label_font(dc, dpi, logical_size, weight, family);
    draw_text_with_font(dc, text, rect, color, font, DT_CENTER);
}

/// Text centred in `rect`.
#[allow(clippy::too_many_arguments)]
fn draw_label(
    dc: HDC,
    text: &str,
    rect: RECT,
    dpi: u32,
    logical_size: i32,
    weight: i32,
    color: COLORREF,
    family: PCWSTR,
) {
    draw_text(
        dc,
        text,
        rect,
        dpi,
        logical_size,
        weight,
        color,
        family,
        DT_CENTER,
    );
}

/// One line of text, vertically centred in `rect`; `align` is `DT_CENTER` or `DT_RIGHT`.
#[allow(clippy::too_many_arguments)]
fn draw_text(
    dc: HDC,
    text: &str,
    rect: RECT,
    dpi: u32,
    logical_size: i32,
    weight: i32,
    color: COLORREF,
    family: PCWSTR,
    align: DRAW_TEXT_FORMAT,
) {
    let font = create_label_font(dpi, logical_size, weight, family);
    draw_text_with_font(dc, text, rect, color, font, align);
}

fn draw_text_with_font(
    dc: HDC,
    text: &str,
    mut rect: RECT,
    color: COLORREF,
    font: HFONT,
    align: DRAW_TEXT_FORMAT,
) {
    if font.is_invalid() {
        return;
    }
    let mut utf16 = text.encode_utf16().collect::<Vec<_>>();
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, color);
        DrawTextW(
            dc,
            &mut utf16,
            &mut rect,
            align | DT_VCENTER | DT_SINGLELINE,
        );
        SelectObject(dc, old);
    }
    let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
}

fn create_user_label_font(
    dc: HDC,
    dpi: u32,
    logical_size: i32,
    weight: i32,
    family: &str,
) -> HFONT {
    let gdi_family = crate::system_fonts::resolve_gdi_face_name(family);
    let mut wide: Vec<u16> = gdi_family.encode_utf16().take(31).collect();
    wide.push(0);
    let font = create_label_font(dpi, logical_size, weight, PCWSTR(wide.as_ptr()));
    if font.is_invalid() || dc.is_invalid() {
        return font;
    }
    let mut face_buf = [0_u16; 64];
    let face_len = unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        let len = GetTextFaceW(dc, Some(&mut face_buf));
        SelectObject(dc, old);
        len
    };
    let actual = if face_len > 0 {
        let end = face_buf[..usize::try_from(face_len).unwrap_or(0)]
            .iter()
            .position(|ch| *ch == 0)
            .unwrap_or(face_len as usize);
        String::from_utf16_lossy(&face_buf[..end])
    } else {
        String::new()
    };
    if !family.eq_ignore_ascii_case(ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY)
        && !actual.is_empty()
        && !crate::system_fonts::font_family_matches(family, &actual)
    {
        let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
        return create_label_font(dpi, logical_size, weight, w!("Microsoft YaHei UI"));
    }
    font
}

fn create_label_font(dpi: u32, logical_size: i32, weight: i32, family: PCWSTR) -> HFONT {
    // Use the window's DPI, just like layout and icons. A memory DC reports system DPI.
    let height = -scale(logical_size, dpi);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            u32::from(DEFAULT_PITCH.0) | u32::from(FF_DONTCARE.0),
            family,
        )
    }
}

/// Resizes to the layout and reports whether the window's origin moved.
fn effective_dpi(hwnd: HWND, ui_scale: u8, high_dpi_ui_scale: u8) -> u32 {
    crate::dpi_util::effective_dpi(dpi(hwnd), ui_scale, high_dpi_ui_scale)
}

fn apply_size(hwnd: HWND, layout: &LogicalLayout, ui_scale: u8, high_dpi_ui_scale: u8) -> bool {
    let dpi = effective_dpi(hwnd, ui_scale, high_dpi_ui_scale);
    let mut window = RECT::default();
    let _ = unsafe { GetWindowRect(hwnd, &mut window) };
    let width = scale(layout.width, dpi);
    let height = scale(layout.height, dpi);
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
        ..Default::default()
    };
    let origin = if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        resized_origin(window, info.rcWork, width, height)
    } else {
        POINT {
            x: window.left,
            y: window.top,
        }
    };
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            origin.x,
            origin.y,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        )
    };
    origin.x != window.left || origin.y != window.top
}

/// Keeps the work-area edge nearer the toolbar's centre fixed when its size changes (docs/121), so
/// a toolbar parked at the right grows leftward instead of past the screen edge.
fn resized_origin(window: RECT, work_area: RECT, width: i32, height: i32) -> POINT {
    let current = POINT {
        x: window.left,
        y: window.top,
    };
    if width == window.right.saturating_sub(window.left)
        && height == window.bottom.saturating_sub(window.top)
    {
        return current;
    }
    let keep_right =
        window.left.saturating_add(window.right) > work_area.left.saturating_add(work_area.right);
    let origin = POINT {
        x: if keep_right {
            window.right.saturating_sub(width)
        } else {
            window.left
        },
        y: window.top,
    };
    clamp_window_origin_to_work_area(origin, width, height, work_area)
}

fn place_initial(hwnd: HWND) {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        let mut window = RECT::default();
        let _ = unsafe { GetWindowRect(hwnd, &mut window) };
        let width = window.right - window.left;
        let height = window.bottom - window.top;
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                info.rcWork.right - width - 24,
                info.rcWork.bottom - height - 48,
                width,
                height,
                SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
            )
        };
    }
}

fn clamped_drag_origin(hwnd: HWND, origin: POINT) -> POINT {
    let mut window = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut window) }.is_err() {
        return origin;
    }
    let width = window.right.saturating_sub(window.left);
    let height = window.bottom.saturating_sub(window.top);
    let proposed = rect(
        origin.x,
        origin.y,
        origin.x.saturating_add(width),
        origin.y.saturating_add(height),
    );
    let monitor = unsafe { MonitorFromRect(&proposed, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return origin;
    }
    clamp_window_origin_to_work_area(origin, width, height, info.rcWork)
}

fn cross_dpi_drag_origin(
    cursor: POINT,
    grab_ratio: (i32, i32),
    target_w: i32,
    target_h: i32,
    work_area: RECT,
) -> POINT {
    let offset_x = ((i64::from(target_w) * i64::from(grab_ratio.0.clamp(0, 10_000))) + 5_000) / 10_000;
    let offset_y = ((i64::from(target_h) * i64::from(grab_ratio.1.clamp(0, 10_000))) + 5_000) / 10_000;
    let proposed = POINT {
        x: cursor.x.saturating_sub(offset_x as i32),
        y: cursor.y.saturating_sub(offset_y as i32),
    };
    clamp_window_origin_to_work_area(proposed, target_w, target_h, work_area)
}

fn resolve_saved_toolbar_rect(
    saved_pos: [i32; 2],
    saved_work: Option<[i32; 4]>,
    saved_dpi: Option<u16>,
    target_work: RECT,
    target_base_dpi: u32,
    logical_w: i32,
    logical_h: i32,
    ui_scale: u8,
    high_dpi_ui_scale: u8,
) -> POINT {
    let target_eff_dpi =
        crate::dpi_util::effective_dpi(target_base_dpi, ui_scale, high_dpi_ui_scale);
    let target_w = scale(logical_w, target_eff_dpi);
    let target_h = scale(logical_h, target_eff_dpi);
    let target_arr = [
        target_work.left,
        target_work.top,
        target_work.right,
        target_work.bottom,
    ];
    let proposed = if saved_work == Some(target_arr)
        && saved_dpi.map(u32::from) == Some(target_base_dpi.max(96))
    {
        POINT {
            x: saved_pos[0],
            y: saved_pos[1],
        }
    } else if let (Some([sl, st, sr, sb]), Some(sdpi)) = (saved_work, saved_dpi)
        && sr > sl
        && sb > st
        && sdpi >= 48
    {
        let sdpi = u32::from(sdpi);
        let tdpi = target_base_dpi.max(96);
        let saved_eff_dpi =
            crate::dpi_util::effective_dpi(sdpi, ui_scale, high_dpi_ui_scale);
        let saved_w = scale(logical_w, saved_eff_dpi);
        let saved_h = scale(logical_h, saved_eff_dpi);
        let left_margin = saved_pos[0].saturating_sub(sl);
        let right_margin = sr.saturating_sub(saved_pos[0].saturating_add(saved_w));
        let x = if left_margin <= right_margin {
            target_work
                .left
                .saturating_add(scale(unscale(left_margin, sdpi), tdpi))
        } else {
            target_work
                .right
                .saturating_sub(target_w)
                .saturating_sub(scale(unscale(right_margin, sdpi), tdpi))
        };
        let top_margin = saved_pos[1].saturating_sub(st);
        let bottom_margin = sb.saturating_sub(saved_pos[1].saturating_add(saved_h));
        let y = if top_margin <= bottom_margin {
            target_work
                .top
                .saturating_add(scale(unscale(top_margin, sdpi), tdpi))
        } else {
            target_work
                .bottom
                .saturating_sub(target_h)
                .saturating_sub(scale(unscale(bottom_margin, sdpi), tdpi))
        };
        POINT { x, y }
    } else {
        POINT {
            x: saved_pos[0],
            y: saved_pos[1],
        }
    };
    clamp_window_origin_to_work_area(proposed, target_w, target_h, target_work)
}

fn clamp_window_origin_to_work_area(
    origin: POINT,
    width: i32,
    height: i32,
    work_area: RECT,
) -> POINT {
    let max_x = work_area.right.saturating_sub(width).max(work_area.left);
    let max_y = work_area.bottom.saturating_sub(height).max(work_area.top);
    POINT {
        x: origin.x.clamp(work_area.left, max_x),
        y: origin.y.clamp(work_area.top, max_y),
    }
}

fn clamp_to_visible_work_area(hwnd: HWND) {
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
        ..Default::default()
    };
    let mut window = RECT::default();
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool()
        || unsafe { GetWindowRect(hwnd, &mut window) }.is_err()
    {
        return;
    }
    let width = window.right.saturating_sub(window.left);
    let height = window.bottom.saturating_sub(window.top);
    let origin = clamp_window_origin_to_work_area(
        POINT {
            x: window.left,
            y: window.top,
        },
        width,
        height,
        info.rcWork,
    );
    let x = origin.x;
    let y = origin.y;
    if x != window.left || y != window.top {
        let _ = unsafe {
            SetWindowPos(
                hwnd,
                None,
                x,
                y,
                0,
                0,
                SWP_NOACTIVATE
                    | SWP_NOOWNERZORDER
                    | SWP_NOZORDER
                    | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
            )
        };
    }
}

fn module_instance() -> Result<HINSTANCE> {
    let module = unsafe { GetModuleHandleW(None)? };
    Ok(HINSTANCE(module.0))
}

fn apply_frame(hwnd: HWND, state: &WindowState) {
    let preference = match state.shape().window {
        WindowCorner::Round => DWMWCP_ROUND,
        WindowCorner::RoundSmall => DWMWCP_ROUNDSMALL,
        WindowCorner::Square => DWMWCP_DONOTROUND,
    };
    let preference = DWM_WINDOW_CORNER_PREFERENCE(preference.0);
    let border = state.palette().border;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const preference).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border).cast(),
            size_of::<COLORREF>() as u32,
        );
    }
}

fn dpi(hwnd: HWND) -> u32 {
    crate::dpi_util::window_dpi(hwnd)
}

fn scale(value: i32, dpi: u32) -> i32 {
    ((i64::from(value) * i64::from(dpi) + 48) / 96).clamp(0, i64::from(i32::MAX)) as i32
}

fn unscale(value: i32, dpi: u32) -> i32 {
    ((i64::from(value) * 96 + i64::from(dpi / 2)) / i64::from(dpi.max(1))) as i32
}

fn scale_rect(rect: RECT, dpi: u32) -> RECT {
    RECT {
        left: scale(rect.left, dpi),
        top: scale(rect.top, dpi),
        right: scale(rect.right, dpi),
        bottom: scale(rect.bottom, dpi),
    }
}

fn contains(rect: RECT, point: POINT) -> bool {
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

fn client_point(lparam: LPARAM) -> POINT {
    let packed = lparam.0 as u32;
    POINT {
        x: (packed & 0xffff) as i16 as i32,
        y: (packed >> 16) as i16 as i32,
    }
}

fn context_point(hwnd: HWND, lparam: LPARAM) -> POINT {
    if lparam.0 == -1 {
        let mut point = POINT::default();
        let _ = unsafe { GetCursorPos(&mut point) };
        return point;
    }
    let packed = lparam.0 as u32;
    let point = POINT {
        x: (packed & 0xffff) as i16 as i32,
        y: (packed >> 16) as i16 as i32,
    };
    if point.x == -1 && point.y == -1 {
        let mut fallback = POINT::default();
        let _ = unsafe { GetCursorPos(&mut fallback) };
        fallback
    } else {
        let _ = hwnd;
        point
    }
}

fn repaint(hwnd: HWND) {
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

const fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF(red as u32 | ((green as u32) << 8) | ((blue as u32) << 16))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_ipc_protocol::{
        FRONTEND_STATUS_FLAG_ACTIVE, FRONTEND_STATUS_FLAG_CHINESE_MODE,
        FRONTEND_STATUS_FLAG_FOCUSED,
    };

    #[test]
    fn manual_theme_survives_system_theme_changes_and_system_mode_tracks_them() {
        for system in [Theme::Light, Theme::Dark] {
            assert_eq!(ThemePreference::Light.resolve(system), Theme::Light);
            assert_eq!(ThemePreference::Dark.resolve(system), Theme::Dark);
            assert_eq!(ThemePreference::System.resolve(system), system);
        }
        assert_eq!(ThemePreference::from_value(99), ThemePreference::System);
    }

    #[test]
    fn appearance_choice_is_persisted_and_can_be_read_after_reopen() {
        struct TestKey(Vec<u16>);
        impl Drop for TestKey {
            fn drop(&mut self) {
                let _ = unsafe {
                    windows::Win32::System::Registry::RegDeleteTreeW(
                        HKEY_CURRENT_USER,
                        PCWSTR(self.0.as_ptr()),
                    )
                };
            }
        }
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let key = TestKey(
            format!(
                "Software\\MaNongIme\\Tests\\Appearance-{}-{nonce}\0",
                std::process::id()
            )
            .encode_utf16()
            .collect(),
        );
        let path = PCWSTR(key.0.as_ptr());
        assert_eq!(ThemePreference::load_from(path), ThemePreference::System);
        for preference in [
            ThemePreference::Dark,
            ThemePreference::Light,
            ThemePreference::System,
        ] {
            preference
                .save_to(path)
                .expect("save isolated test preference");
            assert_eq!(ThemePreference::load_from(path), preference);
        }
    }

    const NO_SPEED: ToolbarItems = ToolbarItems {
        speed: false,
        ..ToolbarItems::ALL
    };

    #[test]
    fn expanded_layout_has_one_mode_control_and_non_overlapping_actions() {
        let layout = LogicalLayout::expanded(NO_SPEED);
        assert_eq!((layout.width, layout.height), (216, 40));
        assert!(layout.mode.right <= layout.label.left);
        assert!(layout.label.right <= layout.punctuation.left);
        assert!(layout.punctuation.right <= layout.settings.left);
        assert_eq!(layout.settings.right + 8, layout.width);
    }

    #[test]
    fn speed_panel_sits_between_the_label_and_the_actions_without_covering_a_target() {
        let layout = LogicalLayout::expanded(ToolbarItems::ALL);
        // docs/123: the collapse arrow is gone, so the default toolbar is 32 px narrower.
        assert_eq!((layout.width, layout.height), (312, 40));
        assert!(layout.label.right + 5 < layout.speed.left);
        assert!(layout.speed.right + 7 < layout.punctuation.left);
        assert!(layout.punctuation.right <= layout.settings.left);
        assert_eq!(layout.separators, [Some(121), Some(219)]);
        for (point, expected) in [
            (POINT { x: 94, y: 20 }, Some(HoverTarget::Mode)),
            (POINT { x: 170, y: 20 }, None),
            (POINT { x: 246, y: 20 }, Some(HoverTarget::Punctuation)),
            (POINT { x: 288, y: 20 }, Some(HoverTarget::Settings)),
            (POINT { x: 308, y: 20 }, None),
        ] {
            assert_eq!(hover_target(&layout, true, point), expected);
        }

        let compact = LogicalLayout::collapsed(ToolbarItems::ALL);
        assert_eq!(compact.width, 110);
        assert!(compact.mode.right <= compact.speed.left);
        assert!(compact.speed.right <= compact.width);
        assert_eq!(
            hover_target(&compact, false, POINT { x: 80, y: 20 }),
            Some(HoverTarget::Expand)
        );
    }

    #[test]
    fn the_dot_matrix_panel_widens_the_toolbar_and_moves_what_follows_it() {
        let matrix = PanelLook::Matrix;
        let standard = LogicalLayout::expanded(ToolbarItems::ALL);
        let wide = LogicalLayout::expanded_with(ToolbarItems::ALL, matrix.width(false));
        assert_eq!((standard.width, wide.width), (312, 353));
        assert_eq!(wide.speed.left, standard.speed.left);
        assert_eq!(wide.speed.right - wide.speed.left, 125);
        assert_eq!(wide.separators, [Some(121), Some(260)]);
        for (moved, original) in [
            (wide.punctuation, standard.punctuation),
            (wide.settings, standard.settings),
        ] {
            assert_eq!(moved.left - original.left, 41);
            assert_eq!(moved.right - original.right, 41);
        }
        assert_eq!(
            hover_target(&wide, true, POINT { x: 329, y: 20 }),
            Some(HoverTarget::Settings)
        );
        let compact = LogicalLayout::collapsed_with(ToolbarItems::ALL, matrix.width(true));
        assert_eq!(compact.width, 130);
        assert_eq!(compact.speed.right - compact.speed.left, 62);
        // Without the speed panel its look changes nothing.
        let no_speed = ToolbarItems {
            speed: false,
            ..ToolbarItems::ALL
        };
        assert_eq!(
            LogicalLayout::expanded_with(no_speed, matrix.width(false)).width,
            LogicalLayout::expanded(no_speed).width
        );
    }

    #[test]
    fn each_skin_gives_the_toolbar_its_colours_and_the_new_ones_a_drawn_badge() {
        use ime_preferences_windows::{SKIN_COSMIC, SKIN_FROST, SKIN_INK, SKIN_PLAIN};
        // The plain skin is the toolbar as it was before skins.
        let plain = Palette::of(SKIN_PLAIN, Theme::Light);
        assert_eq!(plain.surface, rgb(255, 255, 255));
        assert_eq!(plain.border, rgb(218, 216, 213));
        assert_eq!(plain.hover, rgb(247, 243, 240));
        assert!(plain.badge.is_none() && plain.gloss.is_none());
        let plain_dark = Palette::of(SKIN_PLAIN, Theme::Dark);
        assert_eq!(plain_dark.surface, rgb(38, 38, 38));
        assert_eq!(plain_dark.pressed, rgb(77, 51, 43));
        // The cosmic toolbar takes the candidate window's cream and night colours.
        assert_eq!(
            Palette::of(SKIN_COSMIC, Theme::Light).surface,
            rgb(0xFF, 0xF9, 0xEF)
        );
        assert_eq!(
            Palette::of(SKIN_COSMIC, Theme::Dark).surface,
            rgb(0x1B, 0x1F, 0x2C)
        );
        assert!(Palette::of(SKIN_COSMIC, Theme::Dark).badge.is_none());
        let frost = Palette::of(SKIN_FROST, Theme::Light);
        assert_eq!(
            frost.badge,
            Some((rgb(0x1D, 0x4F, 0xBF), rgb(255, 255, 255)))
        );
        assert_eq!(frost.gloss, Some(rgb(255, 255, 255)));
        let ink = Palette::of(SKIN_INK, Theme::Dark);
        assert_eq!(
            ink.badge,
            Some((rgb(0xEC, 0xE9, 0xE1), rgb(0x1A, 0x19, 0x17)))
        );
        assert_eq!(frame_radius(WindowCorner::Square), 0);
        assert!(frame_radius(WindowCorner::RoundSmall) < frame_radius(WindowCorner::Round));
    }

    #[test]
    fn matrix_columns_follow_the_meter_and_go_dark_when_idle() {
        let mut speeds = [0; HISTORY_COLUMNS];
        speeds[HISTORY_COLUMNS - 1] = 132;
        speeds[HISTORY_COLUMNS - 2] = 66;
        speeds[HISTORY_COLUMNS - 3] = 4;
        let running = SpeedView::OFF
            .eased_toward(SpeedPhase::Running, 132, 132)
            .with_history(speeds);
        assert_eq!(running.history[HISTORY_COLUMNS - 4..], [0, 1, 2, 4]);
        // The digits gliding keeps the columns; an idle panel shows none.
        let gliding = running.eased_toward(SpeedPhase::Running, 100, 132);
        assert_eq!(gliding.history, running.history);
        let idle = running
            .eased_toward(SpeedPhase::Off, 0, 132)
            .with_history(speeds);
        assert_eq!(idle.history, [0; HISTORY_COLUMNS]);
        // The capture sample ends at the shown speed and never exceeds four dots.
        let sample = SpeedView::sample(SpeedPhase::Running, 86.0, 132);
        assert_eq!(sample.history[HISTORY_COLUMNS - 1], 3);
        assert!(sample.history.iter().all(|rows| (1..=4).contains(rows)));
    }

    #[test]
    fn speed_digits_glide_within_a_phase_and_jump_on_a_new_one() {
        let running = SpeedView::OFF.eased_toward(SpeedPhase::Running, 100, 0);
        assert_eq!(running.shown(), 100);
        let slower = running.eased_toward(SpeedPhase::Running, 60, 0);
        assert!(slower.shown() < 100 && slower.shown() > 60);
        let mut settled = slower;
        for _ in 0..20 {
            settled = settled.eased_toward(SpeedPhase::Running, 60, 0);
        }
        assert_eq!(settled.shown(), 60);
        assert_eq!(settled.lit_bars(), 10);
        assert_eq!(
            settled
                .eased_toward(SpeedPhase::Running, 60, 120)
                .lit_bars(),
            5
        );
        assert_eq!(settled.eased_toward(SpeedPhase::Off, 0, 120).lit_bars(), 0);
        assert!(!settled.paints_differently(&settled.eased_toward(SpeedPhase::Running, 60, 0)));
    }

    #[test]
    fn interactive_targets_keep_their_identity_across_monitor_scaling() {
        let layout = LogicalLayout::expanded(NO_SPEED);
        for dpi in [96, 120, 144, 168, 192, 240, 288] {
            for (point, expected) in [
                (POINT { x: 52, y: 20 }, Some(HoverTarget::Mode)),
                (POINT { x: 94, y: 20 }, Some(HoverTarget::Mode)),
                (POINT { x: 150, y: 20 }, Some(HoverTarget::Punctuation)),
                (POINT { x: 192, y: 20 }, Some(HoverTarget::Settings)),
                (POINT { x: 121, y: 20 }, None),
                (POINT { x: 174, y: 20 }, None),
                (POINT { x: 212, y: 20 }, None),
                (POINT { x: 20, y: 20 }, None),
            ] {
                let physical = POINT {
                    x: scale(point.x, dpi),
                    y: scale(point.y, dpi),
                };
                let logical = POINT {
                    x: unscale(physical.x, dpi),
                    y: unscale(physical.y, dpi),
                };
                assert_eq!(hover_target(&layout, true, logical), expected, "dpi={dpi}");
            }
        }
    }

    fn items_from_bits(bits: u8) -> ToolbarItems {
        ToolbarItems {
            mode_icon: bits & 1 != 0,
            mode_text: bits & 2 != 0,
            speed: bits & 4 != 0,
            punctuation: bits & 8 != 0,
            settings: bits & 16 != 0,
        }
    }

    #[test]
    fn hidden_items_take_no_room_and_the_rest_move_left() {
        // docs/123's width table, and docs/121's punctuation × speed table without the arrow.
        let only = |items: ToolbarItems| LogicalLayout::expanded(items).width;
        let none = items_from_bits(0);
        assert_eq!(only(ToolbarItems::ALL), 312);
        assert_eq!(only(NO_SPEED), 216);
        let mode_only = ToolbarItems {
            mode_icon: true,
            mode_text: true,
            ..none
        };
        assert_eq!(only(mode_only), 124);
        assert_eq!(
            only(ToolbarItems {
                speed: true,
                ..none
            }),
            132
        );
        assert_eq!(only(none), 40);
        for (speed, punctuation, width) in [
            (true, true, 312),
            (false, true, 216),
            (true, false, 264),
            (false, false, 168),
        ] {
            let items = ToolbarItems {
                speed,
                punctuation,
                ..ToolbarItems::ALL
            };
            assert_eq!(
                only(items),
                width,
                "speed={speed} punctuation={punctuation}"
            );
        }

        // Every combination: shown items keep toolbar order without touching, separators fall
        // between targets, and the last item keeps 8 px to the right edge.
        for bits in 0..32 {
            let items = items_from_bits(bits);
            let layout = LogicalLayout::expanded(items);
            assert_eq!(shown(layout.mode), items.mode_icon, "{items:?}");
            assert_eq!(shown(layout.label), items.mode_text, "{items:?}");
            assert_eq!(shown(layout.speed), items.speed, "{items:?}");
            assert_eq!(shown(layout.punctuation), items.punctuation, "{items:?}");
            assert_eq!(shown(layout.settings), items.settings, "{items:?}");
            let order: Vec<RECT> = [
                layout.app,
                layout.mode,
                layout.label,
                layout.speed,
                layout.punctuation,
                layout.settings,
            ]
            .into_iter()
            .filter(|item| shown(*item))
            .collect();
            for pair in order.windows(2) {
                assert!(pair[0].right + 4 <= pair[1].left, "{items:?}");
            }
            assert_eq!(order.last().unwrap().right + 8, layout.width, "{items:?}");
            for x in layout.separators.into_iter().flatten() {
                assert!(order.iter().all(|item| x < item.left || x >= item.right));
                assert!(order.iter().any(|item| item.left > x), "{items:?}");
            }
            assert_eq!(
                shown(layout.mode_area),
                items.mode_icon || items.mode_text,
                "{items:?}"
            );
            let compact = LogicalLayout::collapsed(items);
            assert_eq!(
                compact.width,
                match (items.mode_icon, items.speed) {
                    (true, true) => 110,
                    (true, false) => 64,
                    (false, true) => 86,
                    (false, false) => 40,
                },
                "{items:?}"
            );
        }

        // Where the punctuation toggle was, the settings button now answers.
        for (speed, x) in [(false, 150), (true, 246)] {
            let layout = LogicalLayout::expanded(ToolbarItems {
                speed,
                punctuation: false,
                ..ToolbarItems::ALL
            });
            for dpi in [96, 144, 192] {
                let logical = POINT {
                    x: unscale(scale(x, dpi), dpi),
                    y: 20,
                };
                assert_eq!(
                    hover_target(&layout, true, logical),
                    Some(HoverTarget::Settings),
                    "speed={speed} dpi={dpi}"
                );
            }
            // Nothing answers past the settings button.
            assert_eq!(
                hover_target(
                    &layout,
                    true,
                    POINT {
                        x: layout.settings.right + 4,
                        y: 20
                    }
                ),
                None
            );
        }

        // Either half of the mode group still switches the mode on its own.
        for (items, x) in [
            (
                ToolbarItems {
                    mode_icon: false,
                    ..ToolbarItems::ALL
                },
                62,
            ),
            (
                ToolbarItems {
                    mode_text: false,
                    ..ToolbarItems::ALL
                },
                52,
            ),
        ] {
            let layout = LogicalLayout::expanded(items);
            assert_eq!(
                hover_target(&layout, true, POINT { x, y: 20 }),
                Some(HoverTarget::Mode),
                "{items:?}"
            );
        }
        // With the mode group and the gear hidden, a click lands on nothing: the menu stays on
        // right-click.
        let bare = LogicalLayout::expanded(ToolbarItems {
            speed: true,
            ..none
        });
        assert_eq!(hover_target(&bare, true, POINT { x: 20, y: 20 }), None);
        assert_eq!(hover_target(&bare, true, POINT { x: 80, y: 20 }), None);
    }

    #[test]
    fn a_resize_keeps_the_nearer_work_area_edge_and_stays_on_screen() {
        let work = rect(0, 0, 1_920, 1_040);
        // Parked at the right: the right edge stays (the 10-29 install moved it 62 px instead).
        let right = rect(1_624, 976, 1_872, 1_016);
        assert_eq!(
            resized_origin(right, work, 344, 40),
            POINT { x: 1_528, y: 976 }
        );
        assert_eq!(
            resized_origin(right, work, 64, 40),
            POINT { x: 1_808, y: 976 }
        );
        // Parked at the left: the left edge stays.
        let left = rect(40, 976, 288, 1_016);
        assert_eq!(resized_origin(left, work, 344, 40), POINT { x: 40, y: 976 });
        assert_eq!(resized_origin(left, work, 64, 40), POINT { x: 40, y: 976 });
        // Same size (a DPI change already applied the suggested rect): nothing moves.
        let overflowing = rect(1_800, 976, 2_048, 1_016);
        assert_eq!(
            resized_origin(overflowing, work, 248, 40),
            POINT { x: 1_800, y: 976 }
        );
        // Growing past the far edge is still pulled back inside.
        let wide_left = rect(0, 0, 1_700, 40);
        assert_eq!(resized_origin(wide_left, work, 1_960, 40).x, 0);
        // A second monitor to the left of the primary uses its own work area.
        let second = rect(-1_280, 0, 0, 984);
        let parked = rect(-300, 900, -52, 940);
        assert_eq!(
            resized_origin(parked, second, 344, 40),
            POINT { x: -396, y: 900 }
        );
    }

    #[test]
    fn hiding_toolbar_items_changes_the_layout_but_not_the_punctuation_mode() {
        // No window: the size call fails harmlessly and nothing else on the desktop is touched.
        let window = ToolbarWindow::new(WindowState::new(HINSTANCE::default(), UiSource::Preview));
        let state = || window.state.borrow();
        let set_expanded = |expanded| window.state.borrow_mut().expanded = expanded;
        let hwnd = HWND::default();
        assert_eq!(state().layout().width, 312);
        let no_punctuation = ToolbarItems {
            punctuation: false,
            ..ToolbarItems::ALL
        };
        set_toolbar_items(hwnd, &window, no_punctuation);
        assert!(!state().punctuation_button);
        assert!(state().full_width_punctuation);
        assert_eq!(state().layout().width, 264);
        set_toolbar_items(
            hwnd,
            &window,
            ToolbarItems {
                speed: false,
                ..no_punctuation
            },
        );
        assert_eq!(state().layout().width, 168);
        set_expanded(false);
        assert_eq!(state().layout().width, 64);
        set_expanded(true);
        // docs/123: the mode icon, the mode name and the gear go the same way.
        set_toolbar_items(
            hwnd,
            &window,
            ToolbarItems {
                mode_icon: false,
                mode_text: false,
                settings: false,
                ..ToolbarItems::ALL
            },
        );
        assert!(!state().mode_icon && !state().mode_text && !state().settings_button);
        assert_eq!(state().chosen_items().speed, state().speedometer);
        assert_eq!(state().layout().width, 188);
        set_expanded(false);
        assert_eq!(state().layout().width, 86);
        set_expanded(true);
        set_toolbar_items(hwnd, &window, ToolbarItems::ALL);
        assert_eq!(state().layout().width, 312);
        assert_eq!(
            state().speed_summary().menu_line(),
            "今日 1,284 字 · 最高 96 字/分"
        );
    }

    #[test]
    fn collapsed_layout_keeps_the_product_icon_inside_the_window() {
        for bits in 0..32 {
            let layout = LogicalLayout::collapsed(items_from_bits(bits));
            assert!(layout.app.left >= 0 && layout.app.top >= 0);
            assert!(layout.app.right <= layout.width && layout.app.bottom <= layout.height);
        }
    }

    #[test]
    fn menu_focus_restore_never_overrides_a_user_selected_window() {
        // Nonzero-sized objects have distinct addresses even in optimized test builds.
        let mut owner_marker = 0_u8;
        let mut previous_marker = 0_u8;
        let mut clicked_elsewhere_marker = 0_u8;
        let owner = HWND(std::ptr::from_mut(&mut owner_marker).cast());
        let previous = HWND(std::ptr::from_mut(&mut previous_marker).cast());
        let clicked_elsewhere = HWND(std::ptr::from_mut(&mut clicked_elsewhere_marker).cast());
        assert!(should_restore_foreground(owner, previous, owner));
        assert!(!should_restore_foreground(
            owner,
            previous,
            clicked_elsewhere
        ));
        assert!(!should_restore_foreground(owner, owner, owner));
        assert!(!should_restore_foreground(owner, HWND::default(), owner));
    }

    #[test]
    fn settings_menu_anchors_to_the_button_and_opens_away_from_screen_edges() {
        let work = rect(0, 0, 1_920, 1_040);
        let lower_window = rect(1_600, 980, 1_888, 1_018);
        let lower_button = rect(1_814, 983, 1_844, 1_015);
        let lower = settings_menu_placement(lower_window, work, lower_button, false);
        assert_eq!(lower.point, POINT { x: 1_844, y: 980 });
        assert_eq!(lower.alignment, (TPM_RIGHTALIGN | TPM_BOTTOMALIGN).0);

        let upper_window = rect(20, 20, 308, 58);
        let upper_button = rect(234, 23, 264, 55);
        let upper = settings_menu_placement(upper_window, work, upper_button, false);
        assert_eq!(upper.point, POINT { x: 234, y: 58 });
        assert_eq!(upper.alignment, (TPM_LEFTALIGN | TPM_TOPALIGN).0);
    }

    #[test]
    fn drag_origin_stays_inside_the_monitor_work_area() {
        let work = rect(0, 0, 1_920, 1_040);
        assert_eq!(
            clamp_window_origin_to_work_area(POINT { x: 1_800, y: 1_030 }, 222, 38, work),
            POINT { x: 1_698, y: 1_002 }
        );
        assert_eq!(
            clamp_window_origin_to_work_area(POINT { x: -12, y: -8 }, 222, 38, work),
            POINT { x: 0, y: 0 }
        );

        let left_taskbar_work = rect(80, 0, 1_920, 1_080);
        assert_eq!(
            clamp_window_origin_to_work_area(POINT { x: 0, y: 200 }, 222, 38, left_taskbar_work),
            POINT { x: 80, y: 200 }
        );

        let narrow_work = rect(100, 100, 200, 160);
        assert_eq!(
            clamp_window_origin_to_work_area(POINT { x: 120, y: 120 }, 222, 80, narrow_work),
            POINT { x: 100, y: 100 }
        );
    }

    /// 2026-11-11: the display briefly fell back to 1024×768, the toolbar saved at (1587, 922)
    /// was clamped to (856, 680) and stayed there. Home is the saved spot, clamped afresh.
    #[test]
    fn a_display_that_shrinks_and_comes_back_returns_the_toolbar_home() {
        let saved = POINT { x: 1_587, y: 922 };
        let fallback_work = rect(0, 0, 1_024, 720);
        assert_eq!(
            clamp_window_origin_to_work_area(saved, 168, 40, fallback_work),
            POINT { x: 856, y: 680 }
        );
        let restored_work = rect(0, 0, 1_920, 1_032);
        assert_eq!(
            clamp_window_origin_to_work_area(saved, 168, 40, restored_work),
            saved
        );
    }

    #[test]
    fn only_a_visible_uncloaked_ordinary_window_above_counts_as_covering() {
        let above = |visible, topmost, cloaked| WindowAbove {
            visible,
            topmost,
            cloaked,
        };
        // Healthy: the taskbar and other topmost windows, hidden helpers, a cloaked frame.
        assert!(!covered_by_ordinary_window([
            above(true, true, false),
            above(false, false, false),
            above(true, false, true),
            above(false, true, false),
        ]));
        assert!(!covered_by_ordinary_window([]));
        // 2026-11-11: Explorer, Terminal, Edge and others sat above the toolbar.
        assert!(covered_by_ordinary_window([
            above(false, true, false),
            above(true, false, false),
            above(true, true, false),
        ]));
    }

    #[test]
    fn a_buried_topmost_window_is_found_and_raised_back_above_ordinary_windows() {
        use windows::Win32::UI::WindowsAndMessaging::{
            HWND_NOTOPMOST, SW_SHOWNOACTIVATE, WINDOW_STYLE,
        };
        struct Window(HWND);
        impl Drop for Window {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        // Offscreen 1×1 popups of the system STATIC class: nothing to register or see.
        let create = |extra: WINDOW_EX_STYLE| {
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0) | extra,
                    w!("STATIC"),
                    w!(""),
                    WINDOW_STYLE(WS_POPUP.0),
                    -20_000,
                    -20_000,
                    1,
                    1,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("test window");
            let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
            Window(hwnd)
        };
        let toolbar = create(WS_EX_TOPMOST);
        let ordinary = create(WINDOW_EX_STYLE(0));
        if !unsafe { IsWindowVisible(ordinary.0) }.as_bool() || is_cloaked(ordinary.0) {
            return;
        }
        assert!(!covered_by_ordinary_window(windows_above(toolbar.0)));

        // Demote out of the topmost band first (strict Windows Server Z-band rules refuse to
        // place a WS_EX_TOPMOST window beneath a non-topmost HWND directly), then bury beneath
        // the ordinary window.
        unsafe {
            SetWindowPos(
                toolbar.0,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        }
        .expect("demote the toolbar");
        unsafe {
            SetWindowPos(
                toolbar.0,
                Some(ordinary.0),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        }
        .expect("bury the toolbar");
        assert!(covered_by_ordinary_window(windows_above(toolbar.0)));

        let mut state = WindowState::new(HINSTANCE::default(), UiSource::Preview);
        state.z_order_checked_at = Some(Instant::now());
        keep_above_ordinary_windows(toolbar.0, &mut state);
        assert!(
            covered_by_ordinary_window(windows_above(toolbar.0)),
            "checks at most once a second"
        );
        state.z_order_checked_at = Some(Instant::now() - Z_ORDER_CHECK_INTERVAL);
        keep_above_ordinary_windows(toolbar.0, &mut state);
        assert!(!covered_by_ordinary_window(windows_above(toolbar.0)));
    }

    fn status(
        process_id: u32,
        thread_id: u32,
        session_id: u64,
        flags: u16,
        revision: u64,
    ) -> FrontendStatusPayload {
        FrontendStatusPayload {
            process_id,
            thread_id,
            session_id,
            flags,
            revision,
            host_window: 0,
        }
    }

    #[test]
    fn traditional_command_requires_new_tip_and_waits_for_applied_heartbeat() {
        use ime_ipc_protocol::{
            FRONTEND_STATUS_FLAG_SCRIPT_SWITCH, FRONTEND_STATUS_FLAG_TRADITIONAL,
        };
        let registry = FrontendRegistry::default();
        let mut value = status(
            41,
            7,
            3,
            FRONTEND_STATUS_FLAG_ACTIVE | FRONTEND_STATUS_FLAG_FOCUSED,
            1,
        );
        registry.apply_status(41, value).unwrap();
        assert!(!registry.queue_for(41, 7, FrontendCommandKind::ToggleTraditional));
        value.revision += 1;
        value.flags |= FRONTEND_STATUS_FLAG_SCRIPT_SWITCH;
        registry.apply_status(41, value).unwrap();
        assert!(registry.queue_for(41, 7, FrontendCommandKind::ToggleTraditional));
        assert!(registry.view_for(41, 7).unwrap().traditional);
        value.revision += 1;
        assert_eq!(
            registry.apply_status(41, value).unwrap().kind,
            FrontendCommandKind::ToggleTraditional
        );
        assert!(registry.view_for(41, 7).unwrap().traditional);
        value.revision += 1;
        value.flags |= FRONTEND_STATUS_FLAG_TRADITIONAL;
        assert_eq!(
            registry.apply_status(41, value).unwrap().kind,
            FrontendCommandKind::None
        );
        assert!(registry.view_for(41, 7).unwrap().traditional);
        assert!(registry.queue_for(41, 7, FrontendCommandKind::ToggleTraditional));
        assert!(!registry.view_for(41, 7).unwrap().traditional);
    }

    #[test]
    fn registry_rejects_a_payload_that_spoofs_another_pipe_process() {
        let registry = FrontendRegistry::default();
        let value = status(41, 7, 3, FRONTEND_STATUS_FLAG_ACTIVE, 1);
        assert!(registry.apply_status(42, value).is_err());
    }

    #[test]
    fn command_is_scoped_to_the_selected_frontend_session() {
        let registry = FrontendRegistry::default();
        let first = status(
            41,
            7,
            3,
            FRONTEND_STATUS_FLAG_ACTIVE
                | FRONTEND_STATUS_FLAG_FOCUSED
                | FRONTEND_STATUS_FLAG_CHINESE_MODE,
            1,
        );
        let second = status(
            42,
            8,
            4,
            FRONTEND_STATUS_FLAG_ACTIVE | FRONTEND_STATUS_FLAG_CHINESE_MODE,
            1,
        );
        registry.apply_status(41, first).expect("first heartbeat");
        registry.apply_status(42, second).expect("second heartbeat");

        assert!(registry.queue_for(41, 7, FrontendCommandKind::SetDirect));
        let unrelated = registry
            .apply_status(
                42,
                FrontendStatusPayload {
                    revision: 2,
                    ..second
                },
            )
            .expect("unrelated heartbeat");
        assert_eq!(unrelated.kind, FrontendCommandKind::None);
        let target = registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 2,
                    ..first
                },
            )
            .expect("target heartbeat");
        assert_eq!(target.kind, FrontendCommandKind::SetDirect);
        assert_eq!(target.session_id, 3);
        assert_ne!(target.command_id, 0);
    }

    #[test]
    fn newer_status_revision_drives_the_frontend_view() {
        let registry = FrontendRegistry::default();
        let initial = status(
            41,
            7,
            3,
            FRONTEND_STATUS_FLAG_ACTIVE
                | FRONTEND_STATUS_FLAG_FOCUSED
                | FRONTEND_STATUS_FLAG_CHINESE_MODE,
            1,
        );
        registry
            .apply_status(41, initial)
            .expect("initial heartbeat");
        registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    flags: FRONTEND_STATUS_FLAG_ACTIVE | FRONTEND_STATUS_FLAG_FOCUSED,
                    revision: 2,
                    ..initial
                },
            )
            .expect("new heartbeat");
        let view = registry.view_for(41, 7).expect("visible view");
        assert_eq!(view.mode, PreviewMode::Direct);
    }

    #[test]
    fn reported_mouse_mode_switch_does_not_flash_back_on_old_heartbeats() {
        let registry = FrontendRegistry::default();
        let chinese = status(
            41,
            7,
            3,
            FRONTEND_STATUS_FLAG_ACTIVE
                | FRONTEND_STATUS_FLAG_FOCUSED
                | FRONTEND_STATUS_FLAG_CHINESE_MODE,
            1,
        );
        registry.apply_status(41, chinese).unwrap();
        assert!(registry.queue_for(41, 7, FrontendCommandKind::SetDirect));
        assert_eq!(
            registry.view_for(41, 7).unwrap().mode,
            PreviewMode::Direct,
            "a timer before the next TIP heartbeat must preserve the clicked mode"
        );
        let command = registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 2,
                    ..chinese
                },
            )
            .unwrap();
        assert_eq!(command.kind, FrontendCommandKind::SetDirect);
        assert_eq!(
            registry.view_for(41, 7).unwrap().mode,
            PreviewMode::Direct,
            "returning the command does not mean the TIP has applied it yet"
        );
        registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 3,
                    flags: FRONTEND_STATUS_FLAG_ACTIVE | FRONTEND_STATUS_FLAG_FOCUSED,
                    ..chinese
                },
            )
            .unwrap();
        assert_eq!(registry.view_for(41, 7).unwrap().mode, PreviewMode::Direct);
        registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 4,
                    ..chinese
                },
            )
            .unwrap();
        assert_eq!(
            registry.view_for(41, 7).unwrap().mode,
            PreviewMode::Chinese,
            "a later keyboard Shift must regain authority after confirmation"
        );
    }

    #[test]
    fn rapid_mouse_clicks_keep_latest_visual_intent_and_deliver_in_order() {
        let registry = FrontendRegistry::default();
        let chinese = status(
            41,
            7,
            3,
            FRONTEND_STATUS_FLAG_ACTIVE
                | FRONTEND_STATUS_FLAG_FOCUSED
                | FRONTEND_STATUS_FLAG_CHINESE_MODE,
            1,
        );
        registry.apply_status(41, chinese).unwrap();
        assert!(registry.queue_for(41, 7, FrontendCommandKind::SetDirect));
        assert!(registry.queue_for(41, 7, FrontendCommandKind::SetChinese));
        assert!(registry.queue_for(41, 7, FrontendCommandKind::TogglePunctuation));
        let view = registry.view_for(41, 7).unwrap();
        assert_eq!(view.mode, PreviewMode::Chinese);
        assert!(view.full_width_punctuation);
        let first = registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 2,
                    ..chinese
                },
            )
            .unwrap();
        assert_eq!(first.kind, FrontendCommandKind::SetDirect);
        assert_eq!(
            registry
                .apply_status(
                    41,
                    FrontendStatusPayload {
                        revision: 3,
                        ..chinese
                    }
                )
                .unwrap()
                .kind,
            FrontendCommandKind::None
        );
        let second = registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 4,
                    flags: FRONTEND_STATUS_FLAG_ACTIVE | FRONTEND_STATUS_FLAG_FOCUSED,
                    ..chinese
                },
            )
            .unwrap();
        assert_eq!(second.kind, FrontendCommandKind::SetChinese);
        assert_ne!(second.command_id, first.command_id);
        assert_eq!(registry.view_for(41, 7).unwrap().mode, PreviewMode::Chinese);
        let third = registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 5,
                    ..chinese
                },
            )
            .unwrap();
        assert_eq!(third.kind, FrontendCommandKind::TogglePunctuation);
        assert_eq!(
            registry
                .apply_status(
                    41,
                    FrontendStatusPayload {
                        revision: 6,
                        flags: chinese.flags
                            | ime_ipc_protocol::FRONTEND_STATUS_FLAG_FULL_WIDTH_PUNCTUATION,
                        ..chinese
                    }
                )
                .unwrap()
                .kind,
            FrontendCommandKind::None
        );
        assert!(
            registry
                .inner
                .lock()
                .unwrap()
                .sessions
                .values()
                .all(|session| session.pending.is_empty())
        );
    }

    #[test]
    fn pending_mouse_commands_are_bounded_and_failure_restores_authoritative_state() {
        let registry = FrontendRegistry::default();
        let chinese = status(
            41,
            7,
            3,
            FRONTEND_STATUS_FLAG_ACTIVE
                | FRONTEND_STATUS_FLAG_FOCUSED
                | FRONTEND_STATUS_FLAG_CHINESE_MODE,
            1,
        );
        registry.apply_status(41, chinese).unwrap();
        for _ in 0..MAX_FRONTEND_COMMANDS {
            assert!(registry.queue_for(41, 7, FrontendCommandKind::SetDirect));
        }
        assert!(!registry.queue_for(41, 7, FrontendCommandKind::SetChinese));
        {
            let mut inner = registry.inner.lock().unwrap();
            let session = inner.sessions.values_mut().next().unwrap();
            session.pending.front_mut().unwrap().queued_at = Instant::now() - FRONTEND_COMMAND_TTL;
        }
        assert_eq!(registry.view_for(41, 7).unwrap().mode, PreviewMode::Chinese);
        assert_eq!(
            registry
                .apply_status(
                    41,
                    FrontendStatusPayload {
                        revision: 2,
                        ..chinese
                    }
                )
                .unwrap()
                .kind,
            FrontendCommandKind::None,
            "expired clicks must not be delivered later or replay toggles"
        );
        assert!(registry.queue_for(41, 7, FrontendCommandKind::SetDirect));
        registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 3,
                    flags: 0,
                    ..chinese
                },
            )
            .unwrap();
        assert!(registry.view_for(41, 7).is_none());
        assert!(!registry.queue_for(41, 7, FrontendCommandKind::SetChinese));
    }

    #[test]
    fn old_heartbeat_or_deactivation_cannot_undo_a_confirmed_mouse_change() {
        let registry = FrontendRegistry::default();
        let chinese = status(
            41,
            7,
            3,
            FRONTEND_STATUS_FLAG_ACTIVE
                | FRONTEND_STATUS_FLAG_FOCUSED
                | FRONTEND_STATUS_FLAG_CHINESE_MODE,
            1,
        );
        registry.apply_status(41, chinese).unwrap();
        assert!(registry.queue_for(41, 7, FrontendCommandKind::SetDirect));
        registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 2,
                    ..chinese
                },
            )
            .unwrap();
        registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 4,
                    flags: FRONTEND_STATUS_FLAG_ACTIVE | FRONTEND_STATUS_FLAG_FOCUSED,
                    ..chinese
                },
            )
            .unwrap();
        registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 3,
                    ..chinese
                },
            )
            .unwrap();
        registry
            .apply_status(
                41,
                FrontendStatusPayload {
                    revision: 2,
                    flags: 0,
                    ..chinese
                },
            )
            .unwrap();
        assert_eq!(registry.view_for(41, 7).unwrap().mode, PreviewMode::Direct);
        registry
            .apply_status(42, status(42, 8, 4, chinese.flags, 1))
            .unwrap();
        assert_eq!(registry.view_for(42, 8).unwrap().mode, PreviewMode::Chinese);
    }

    #[test]
    fn a_frame_around_another_process_does_not_stand_in_for_the_app_inside_it() {
        let registry = FrontendRegistry::default();
        // ApplicationFrameHost's own TIP (process 10) is active on the frame's thread in English;
        // the Store app's (process 20) has the keyboard focus, in Chinese.
        let frame = status(10, 1, 100, FRONTEND_STATUS_FLAG_ACTIVE, 1);
        let app = status(
            20,
            2,
            200,
            FRONTEND_STATUS_FLAG_ACTIVE
                | FRONTEND_STATUS_FLAG_FOCUSED
                | FRONTEND_STATUS_FLAG_CHINESE_MODE,
            1,
        );
        registry.apply_status(10, frame).unwrap();
        registry.apply_status(20, app).unwrap();
        let hosted = InputTarget {
            process_id: 20,
            thread_id: 2,
            frame_process_id: Some(10),
        };
        // The status bar shows the app's mode, and its buttons reach the app's TIP.
        assert_eq!(
            registry.view_for_target(hosted, None).unwrap().mode,
            PreviewMode::Chinese
        );
        assert!(registry.queue_for_target(hosted, None, FrontendCommandKind::SetDirect));
        assert_eq!(
            registry
                .apply_status(20, FrontendStatusPayload { revision: 2, ..app })
                .unwrap()
                .kind,
            FrontendCommandKind::SetDirect
        );
        // The app switches to another input method: its TIP reports inactive, and the frame's
        // TIP, still active, does not keep the status bar up.
        registry
            .apply_status(
                20,
                FrontendStatusPayload {
                    revision: 3,
                    flags: 0,
                    ..app
                },
            )
            .unwrap();
        assert!(registry.view_for_target(hosted, None).is_none());
        assert!(!registry.queue_for_target(hosted, None, FrontendCommandKind::SetChinese));
        // A window that has the keyboard focus itself is served by its own thread, as before.
        assert_eq!(registry.view_for(10, 1).unwrap().mode, PreviewMode::Direct);
    }

    /// A hidden toolbar window on the calling thread. Nothing is shown and no input is taken:
    /// the tests send it the messages themselves.
    struct HiddenToolbar {
        hwnd: HWND,
        window: Rc<ToolbarWindow>,
    }

    impl HiddenToolbar {
        fn new() -> Self {
            const TEST_CLASS: PCWSTR = w!("MaNongIme.HostedStatusBar.Test");
            static REGISTERED: std::sync::Once = std::sync::Once::new();
            let instance = module_instance().expect("module instance");
            REGISTERED.call_once(|| {
                let class = WNDCLASSW {
                    lpfnWndProc: Some(status_bar_wnd_proc),
                    hInstance: instance,
                    lpszClassName: TEST_CLASS,
                    ..Default::default()
                };
                assert_ne!(unsafe { RegisterClassW(&class) }, 0);
            });
            let window =
                ToolbarWindow::new(WindowState::new(HINSTANCE::default(), UiSource::Preview));
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0),
                    TEST_CLASS,
                    w!("toolbar test"),
                    WS_POPUP,
                    0,
                    0,
                    248,
                    40,
                    None,
                    None,
                    Some(instance),
                    Some(window.create_param()),
                )
            }
            .expect("hidden toolbar window");
            Self { hwnd, window }
        }

        fn send(&self, message: u32, wparam: usize, lparam: isize) {
            use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
            unsafe {
                SendMessageW(
                    self.hwnd,
                    message,
                    Some(WPARAM(wparam)),
                    Some(LPARAM(lparam)),
                )
            };
        }

        fn rect(&self) -> RECT {
            let mut window = RECT::default();
            unsafe { GetWindowRect(self.hwnd, &mut window) }.expect("window rectangle");
            window
        }

        fn pending(&self) -> u8 {
            self.window.pending.get()
        }
    }

    impl Drop for HiddenToolbar {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }

    /// A client point as mouse messages carry it.
    fn at(x: i32, y: i32) -> isize {
        ((y as u32) << 16 | x as u32) as isize
    }

    #[test]
    fn letting_go_after_a_drag_ends_the_press() {
        let toolbar = HiddenToolbar::new();
        toolbar.send(WM_LBUTTONDOWN, 0, at(20, 20));
        toolbar.send(WM_MOUSEMOVE, 0, at(60, 20));
        {
            let state = toolbar.window.state.borrow();
            assert!(state.pressed_at.is_some() && state.dragged);
        }
        // `ReleaseCapture` sends WM_CAPTURECHANGED from inside the button-up handler.
        toolbar.send(WM_LBUTTONUP, 0, at(60, 20));
        let state = toolbar.window.state.borrow();
        assert!(state.pressed_at.is_none());
        assert!(!state.dragged, "the capture change ended the drag");
        assert_eq!(toolbar.pending(), 0);
    }

    #[test]
    fn what_arrives_while_a_handler_holds_the_state_is_done_when_it_lets_go() {
        let toolbar = HiddenToolbar::new();
        {
            // Stands in for a handler that is still running when the capture goes away.
            let mut state = toolbar.window.state.borrow_mut();
            state.pressed_at = Some(POINT::default());
            state.dragged = true;
            toolbar.send(WM_CAPTURECHANGED, 0, 0);
            assert!(state.dragged, "the held state is left alone");
        }
        assert_eq!(toolbar.pending(), PENDING_RELEASE_PRESS);
        // The next message through the window finds the state free.
        toolbar.send(WM_NULL, 0, 0);
        assert_eq!(toolbar.pending(), 0);
        {
            let state = toolbar.window.state.borrow();
            assert!(state.pressed_at.is_none() && !state.dragged);
        }

        {
            let _held = toolbar.window.state.borrow_mut();
            toolbar.send(WM_DISPLAYCHANGE, 0, 0);
            toolbar.send(WM_SETTINGCHANGE, SPI_SETWORKAREA.0 as usize, 0);
            toolbar.send(WM_PAINT, 0, 0);
        }
        assert_eq!(
            toolbar.pending(),
            PENDING_RETURN_HOME | PENDING_SYSTEM_THEME | PENDING_REPAINT
        );
        toolbar.send(WM_NULL, 0, 0);
        assert_eq!(toolbar.pending(), 0);
    }

    #[test]
    fn a_dpi_change_under_a_handler_takes_the_suggested_place_then_the_layout_size() {
        let toolbar = HiddenToolbar::new();
        let suggested = rect(40, 60, 40 + 700, 60 + 90);
        let layout = {
            let state = toolbar.window.state.borrow_mut();
            toolbar.send(WM_DPICHANGED, 0, &raw const suggested as isize);
            state.layout()
        };
        assert_eq!(toolbar.rect(), suggested);
        assert_eq!(toolbar.pending(), PENDING_RELAYOUT);

        toolbar.send(WM_NULL, 0, 0);
        assert_eq!(toolbar.pending(), 0);
        let now = toolbar.rect();
        let dpi = dpi(toolbar.hwnd);
        assert_eq!(
            (now.right - now.left, now.bottom - now.top),
            (scale(layout.width, dpi), scale(layout.height, dpi))
        );
    }

    #[test]
    fn destroying_the_window_leaves_a_running_handlers_state_in_place() {
        let toolbar = HiddenToolbar::new();
        // The window's reference, and this one standing in for a running handler's.
        assert_eq!(Rc::strong_count(&toolbar.window), 2);
        unsafe { DestroyWindow(toolbar.hwnd) }.expect("destroy");
        assert_eq!(Rc::strong_count(&toolbar.window), 1);
        assert!(toolbar_window(toolbar.hwnd).is_none());
        toolbar.window.state.borrow_mut().menu_open = false;
    }

    #[test]
    fn saved_toolbar_position_adapts_edges_when_monitor_work_area_or_dpi_changes() {
        // Saved near bottom-right of a 2560x1520 work area at 192 DPI (200%), 200x36 logical size.
        // Outer margins from right/bottom = 48 px (24 DIP).
        let saved_work = Some([0, 0, 2560, 1520]);
        let saved_dpi = Some(192);
        let saved_pos = [2560 - 400 - 48, 1520 - 72 - 48];
        // Restored onto a 1920x1032 (96 DPI, 100%) monitor with 200x36 size:
        // DIP right/bottom outer margin = 24 -> (1920 - 200 - 24, 1032 - 36 - 24) = (1696, 972).
        let restored = resolve_saved_toolbar_rect(
            saved_pos,
            saved_work,
            saved_dpi,
            rect(0, 0, 1920, 1032),
            96,
            200,
            36,
            100,
            0,
        );
        assert_eq!(restored, POINT { x: 1696, y: 972 });

        // With high_dpi_ui_scale=125: toolbar size at 192 DPI is 500x90 (240 eff DPI),
        // while outer margins remain 48 px (24 DIP).
        let saved_pos_125 = [2560 - 500 - 48, 1520 - 90 - 48];
        let restored_125 = resolve_saved_toolbar_rect(
            saved_pos_125,
            saved_work,
            saved_dpi,
            rect(0, 0, 1920, 1032),
            96,
            200,
            36,
            100,
            125,
        );
        assert_eq!(restored_125, POINT { x: 1696, y: 972 });
    }

    #[test]
    fn cross_dpi_drag_origin_preserves_cursor_grab_anchor_and_clamps_to_work_area() {
        let origin = cross_dpi_drag_origin(
            POINT { x: 2700, y: 500 },
            (5000, 5000),
            200,
            40,
            rect(2560, 0, 4480, 1032),
        );
        assert_eq!(origin, POINT { x: 2600, y: 480 });
    }
}
