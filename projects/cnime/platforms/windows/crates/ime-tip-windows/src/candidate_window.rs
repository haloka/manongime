use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::{
    Arc, LazyLock, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use ime_types::{CandidateId, CandidateSnapshot, ContextEpoch, ContextId, Generation};
use windows::Win32::Foundation::{
    COLORREF, E_ACCESSDENIED, E_UNEXPECTED, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_CLOAKED,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWCP_ROUNDSMALL,
    DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateRoundRectRgn, DEVMODEW, DeleteObject, ENUM_CURRENT_SETTINGS, EndPaint,
    EnumDisplaySettingsW, GetMonitorInfoW, HDC, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST,
    MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MonitorFromRect, MonitorFromWindow,
    PAINTSTRUCT, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleHandleExW,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, ReleaseCapture, SetCapture,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DROPSHADOW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    EVENT_OBJECT_LOCATIONCHANGE, GA_ROOT, GWLP_USERDATA, GetAncestor, GetClientRect,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST,
    IsWindow, KillTimer, MA_NOACTIVATE, OBJID_WINDOW, PostMessageW, RegisterClassW, SW_HIDE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, UnregisterClassW, WINDOW_EX_STYLE,
    WINEVENT_OUTOFCONTEXT, WM_APP, WM_CANCELMODE, WM_CAPTURECHANGED, WM_DPICHANGED, WM_ERASEBKGND,
    WM_FONTCHANGE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCCREATE, WM_NCDESTROY,
    WM_PAINT, WM_SETTINGCHANGE, WM_SYSCOLORCHANGE, WM_THEMECHANGED, WM_TIMER, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{ComObject, Error, HSTRING, PCWSTR, Result, w};

use crate::candidate_render::{self, FontSet, PaintRow, PaintView};
use crate::candidate_skin::{CandidateSkin, DecorationPreset};
use ime_preferences_windows::skins::WindowCorner;
use crate::candidate_ui::CandidateUiCommand;
use crate::counter::{CandidateWindowCounter, pointer_capture_ended, pointer_capture_started};
use crate::service::{TextService, record_bridge_event};

const CLASS_NAME_PREFIX: &str = "CNIME.M02.CandidateWindow";
const WM_CANDIDATE_HOST_LOCATION_IMMEDIATE: u32 = WM_APP + 0x32;
const WM_CANDIDATE_HOST_LOCATION_TRAILING: u32 = WM_APP + 0x33;
const HOST_LOCATION_TIMER_ID: usize = 0x434E_494D;
const DEFAULT_REFRESH_RATE_HZ: u32 = 60;
/// Logical width of the debug-mode rerank comparison column. The context-model column was retired
/// together with the structured shadow model (docs/104).
const COMPARISON_COLUMN_WIDTH: i32 = 260;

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
        // OUTOFCONTEXT posts the callback to the installing GUI thread. The callback itself only
        // posts a private message; COM and candidate repositioning remain on the TIP owner thread.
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
            // SAFETY: hook was created immediately above and has not been published.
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
        // SAFETY: this object owns the hook and drops it at most once.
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
    // SAFETY: this callback never enters COM. The private message is validated by the candidate
    // WndProc and silently discarded by Windows if the HWND was destroyed concurrently.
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
    // SAFETY: szDevice is a fixed-size NUL-terminated device name populated by GetMonitorInfoW,
    // and mode is writable with the required size initialized.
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
    #[cfg(test)]
    fn for_rows(row_count: usize, dpi: u32) -> Self {
        Self::for_skin(row_count, dpi, &CandidateSkin::default())
    }

    fn for_skin(row_count: usize, dpi: u32, skin: &CandidateSkin) -> Self {
        let rows = i32::try_from(row_count).unwrap_or(i32::MAX);
        let annotation_stack_height = skin
            .annotation_font_size
            .saturating_add(annotation_detail_font_size(skin))
            .saturating_add(6);
        let logical_row_height = skin
            .row_height
            .max(skin.candidate_font_size.saturating_add(16))
            .max(annotation_stack_height);
        let row_height = scale_metric(logical_row_height, dpi).max(1);
        let padding = scale_metric(skin.padding, dpi);
        let header_height = if skin.show_header {
            let logical_header_height = skin
                .header_height
                .max(skin.preedit_font_size.saturating_add(16))
                .max(skin.preview_font_size.saturating_add(16));
            scale_metric(logical_header_height, dpi)
        } else {
            0
        };
        Self {
            client_width: scale_metric(skin.width, dpi).max(1),
            client_height: padding
                .saturating_mul(2)
                .saturating_add(header_height)
                .saturating_add(row_height.saturating_mul(rows))
                .max(1),
            row_height,
            padding,
            header_height,
            content_top: padding.saturating_add(header_height),
            gap: scale_metric(skin.gap, dpi),
        }
    }

    fn for_view(row_count: usize, dpi: u32, skin: &CandidateSkin, preedit: &str) -> Self {
        let mut metrics = Self::for_skin(row_count, dpi, skin);
        metrics.client_width = scale_metric(adaptive_logical_width(skin, preedit), dpi).max(1);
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
        let mut metrics = Self::for_view(row_count.max(5), dpi, skin, preedit);
        metrics.client_width = metrics
            .client_width
            .saturating_add(scale_metric(COMPARISON_COLUMN_WIDTH, dpi));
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
    let primary = CandidateMetrics::for_view(5, dpi, skin, preedit).client_width;
    let total = primary.saturating_add(scale_metric(COMPARISON_COLUMN_WIDTH, dpi));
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
    let mut desired = candidate_render::TEXT_LEFT.saturating_add(estimated_logical_text_width(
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
        candidate_render::PLANET_RESERVE
    } else {
        16
    };
    desired
        .saturating_add(reserve)
        .clamp(skin.width, skin.max_width)
}

/// Logical width that fits the waiting hint after the pinyin in the header (docs/134), with the
/// same gap and right reserve the painter uses. Zero when the skin draws no header.
fn waiting_hint_logical_width(skin: &CandidateSkin, preedit: &str, hint: &str) -> i32 {
    if !skin.show_header {
        return 0;
    }
    let reserve = if skin.decoration == DecorationPreset::Cosmic {
        candidate_render::PLANET_RESERVE
    } else {
        14
    };
    candidate_render::TEXT_LEFT
        .saturating_add(estimated_logical_text_width(
            preedit,
            skin.preedit_font_size,
        ))
        // The painter's 16 px gap plus slack for the width estimate.
        .saturating_add(24)
        .saturating_add(estimated_logical_text_width(
            hint,
            skin.annotation_font_size,
        ))
        .saturating_add(reserve)
        .min(skin.max_width)
}

fn place_candidate(anchor: RECT, work: RECT, width: i32, height: i32, gap: i32) -> Option<RECT> {
    if work.right <= work.left || work.bottom <= work.top || width <= 0 || height <= 0 {
        return None;
    }

    let below = anchor.bottom.saturating_add(gap);
    let above = anchor.top.saturating_sub(gap).saturating_sub(height);
    let preferred_y = if below.saturating_add(height) <= work.bottom {
        below
    } else {
        above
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
    // SAFETY: the rectangle is writable and the style values exactly match CandidateWindow.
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
        let mut registry = CLASS_REGISTRY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
            // SAFETY: the HSTRING owns the UTF-16 class name through registration and the
            // registry retains it until the final candidate window releases its lease.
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
            .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
        Ok(Self { class_name })
    }

    fn class_name(&self) -> PCWSTR {
        PCWSTR(self.class_name.as_ptr())
    }
}

impl Drop for WindowClassLease {
    fn drop(&mut self) {
        let mut registry = CLASS_REGISTRY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.leases = registry.leases.saturating_sub(1);
        if registry.leases == 0 && registry.instance != 0 {
            let instance = HINSTANCE(registry.instance as *mut c_void);
            // SAFETY: no window using this class remains when the final lease is released.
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
    // SAFETY: FROM_ADDRESS interprets this argument as an address inside the current DLL.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address),
            &mut module,
        )?;
    }
    Ok(HINSTANCE(module.0))
}

struct WindowState {
    rerank_preview: Option<ime_types::ContextPreview>,
    skin: CandidateSkin,
    rows: Vec<PaintRow>,
    fonts: Option<Rc<FontSet>>,
    preedit: String,
    input_bytes: usize,
    candidate_ids: Vec<CandidateId>,
    selected_row: usize,
    context_id: ContextId,
    context_epoch: ContextEpoch,
    generation: Generation,
    revision: u64,
    pending: bool,
    /// Muted text after the pinyin while the host's answer is late (docs/134). Kept across
    /// pending repaints; the next installed snapshot clears it.
    waiting_hint: Option<&'static str>,
    pressed: Option<PressedCandidate>,
    capture_counted: bool,
    host_location_pending: Arc<AtomicBool>,
    host_refresh_rate_hz: u32,
    owner: ComObject<TextService>,
}

fn entry_is_partial(entry: &ime_types::CandidateEntry, input_bytes: usize) -> bool {
    entry.source() != ime_types::CandidateSource::Fallback
        && entry.consumed_input_bytes() > 0
        && entry.consumed_input_bytes() < input_bytes
}

impl WindowState {
    fn new(
        snapshot: &CandidateSnapshot,
        preedit: String,
        input_bytes: usize,
        skin: CandidateSkin,
        owner: ComObject<TextService>,
    ) -> Self {
        let mut state = Self {
            rerank_preview: None,
            skin,
            rows: Vec::new(),
            fonts: None,
            preedit,
            input_bytes,
            candidate_ids: Vec::new(),
            selected_row: 0,
            context_id: snapshot.context_id(),
            context_epoch: snapshot.context_epoch(),
            generation: snapshot.generation(),
            revision: snapshot.revision(),
            pending: false,
            waiting_hint: None,
            pressed: None,
            capture_counted: false,
            host_location_pending: Arc::new(AtomicBool::new(false)),
            host_refresh_rate_hz: DEFAULT_REFRESH_RATE_HZ,
            owner,
        };
        state.update(snapshot, None);
        state
    }

    fn update(&mut self, snapshot: &CandidateSnapshot, preedit: Option<(String, usize)>) {
        self.rerank_preview = snapshot.rerank_preview().cloned();
        if let Some((preedit, input_bytes)) = preedit {
            self.preedit = preedit;
            self.input_bytes = input_bytes;
        }
        self.rows = snapshot
            .page_entries()
            .iter()
            .enumerate()
            .map(|(index, entry)| PaintRow {
                number: index + 1,
                text: entry.text().to_owned(),
                partial: entry_is_partial(entry, self.input_bytes),
                annotation: entry
                    .annotation()
                    .map(|annotation| presentation_annotation(annotation, &self.preedit)),
            })
            .collect();
        self.candidate_ids = snapshot
            .page_entries()
            .iter()
            .map(|entry| entry.id())
            .collect();
        self.selected_row = snapshot
            .selected_index()
            .saturating_sub(snapshot.page_start());
        self.context_id = snapshot.context_id();
        self.context_epoch = snapshot.context_epoch();
        self.generation = snapshot.generation();
        self.revision = snapshot.revision();
        self.pending = false;
        self.waiting_hint = None;
        if self.pressed.is_some_and(|pressed| !self.matches(pressed)) {
            self.pressed = None;
        }
    }

    fn update_pending(&mut self, preedit: String) {
        self.preedit = preedit;
        self.pending = true;
        self.pressed = None;
        self.rerank_preview = Some(ime_types::ContextPreview {
            state: ime_types::ContextPreviewState::WaitingForCandidates,
            entries: Vec::new(),
        });
    }

    fn candidate_at_point(
        &self,
        x: i32,
        y: i32,
        dpi: u32,
        client: RECT,
    ) -> Option<(usize, CandidateId)> {
        if self.pending {
            return None;
        }
        let mut primary = client;
        primary.right = primary_column_right(client, dpi, &self.skin, &self.preedit);
        if x >= primary.right {
            return None;
        }
        let row =
            candidate_row_at_point_with_skin(x, y, dpi, self.rows.len(), primary, &self.skin)?;
        Some((row, *self.candidate_ids.get(row)?))
    }

    fn token(&self, candidate_id: CandidateId) -> PressedCandidate {
        PressedCandidate {
            candidate_id,
            context_id: self.context_id,
            context_epoch: self.context_epoch,
            generation: self.generation,
            revision: self.revision,
        }
    }

    fn matches(&self, pressed: PressedCandidate) -> bool {
        pressed.context_id == self.context_id
            && pressed.context_epoch == self.context_epoch
            && pressed.generation == self.generation
            && pressed.revision == self.revision
            && self
                .candidate_ids
                .get(self.selected_row)
                .is_some_and(|candidate_id| *candidate_id == pressed.candidate_id)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PressedCandidate {
    candidate_id: CandidateId,
    context_id: ContextId,
    context_epoch: ContextEpoch,
    generation: Generation,
    revision: u64,
}

pub struct CandidateWindow {
    hwnd: HWND,
    state: Rc<RefCell<WindowState>>,
    host_location_hook: Option<HostLocationHook>,
    _counter: CandidateWindowCounter,
    _class: WindowClassLease,
    requested_visible: bool,
    positioned: bool,
    shown: bool,
    /// The last caret rectangle and host window, so a hint that changes the width can re-place
    /// the window without waiting for the next layout callback.
    last_placement: Option<(RECT, Option<HWND>)>,
}

impl CandidateWindow {
    pub fn create(
        snapshot: &CandidateSnapshot,
        preedit: String,
        input_bytes: usize,
        skin: CandidateSkin,
        owner: ComObject<TextService>,
        host_window: Option<HWND>,
    ) -> Result<Self> {
        let class = WindowClassLease::acquire()?;
        let class_name = class.class_name();
        let state = Rc::new(RefCell::new(WindowState::new(
            snapshot,
            preedit,
            input_bytes,
            skin,
            owner,
        )));
        let state_ptr = Rc::as_ptr(&state);
        let ex_style: WINDOW_EX_STYLE = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
        let host = host_window.filter(|window| !window.is_invalid());
        let root = host.and_then(|window| {
            // SAFETY: GetAncestor reads window-manager state only.
            let root = unsafe { GetAncestor(window, GA_ROOT) };
            (!root.is_invalid()).then_some(root)
        });
        let owners = owner_order(root, host, own_focus_window());
        let instance = module_instance()?;
        let create_with_owner = |owner: Option<HWND>| {
            // SAFETY: the class is registered in this DLL and state remains boxed at a stable
            // address until the window is destroyed; the window procedure only borrows it. A popup
            // parent is its owner, as required for IME UI inside Windows-style application hosts.
            unsafe {
                CreateWindowExW(
                    ex_style,
                    class_name,
                    w!(""),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    owner,
                    None,
                    Some(instance),
                    Some(state_ptr.cast()),
                )
            }
        };
        // The host's root window comes first, as it always has. A Store app runs in an
        // AppContainer at low integrity while its CoreWindow is a child of ApplicationFrameHost's
        // frame, a medium-integrity window of another process. Windows refuses that frame when it
        // is named as the owner (access denied), but accepts the app's own window in its place
        // and then makes the frame the owner itself, which is how the app's own popups are owned
        // (measured; docs/158). A window without an owner is created in such a process but never
        // seen, so that is only the last resort.
        let (hwnd, choice, refused) = 'created: {
            let mut refused = 0_u32;
            for (choice, owner) in owners {
                match create_with_owner(owner) {
                    Ok(hwnd) => break 'created (hwnd, choice, refused),
                    Err(error) if owner.is_some() && error.code() == E_ACCESSDENIED => refused += 1,
                    Err(error) => return Err(error),
                }
            }
            return Err(Error::from_hresult(E_ACCESSDENIED));
        };
        if refused > 0 {
            report_owner_fallback(choice, refused);
        }
        Ok(Self {
            hwnd,
            state,
            host_location_hook: None,
            _counter: CandidateWindowCounter::new(),
            _class: class,
            requested_visible: true,
            positioned: false,
            shown: false,
            last_placement: None,
        })
    }

    pub fn update(&mut self, snapshot: &CandidateSnapshot, preedit: String, input_bytes: usize) {
        let (cancel_capture, had_hint) = {
            let mut state = self.state.borrow_mut();
            let was_pressed = state.pressed.is_some();
            let had_hint = state.waiting_hint.is_some();
            state.update(snapshot, Some((preedit, input_bytes)));
            (was_pressed && state.pressed.is_none(), had_hint)
        };
        if cancel_capture {
            release_capture_if_owned(self.hwnd);
        }
        if had_hint {
            // The answer replaced the hint; give back the width it needed.
            self.place_again();
        }
        // SAFETY: hwnd belongs to this object; null rect invalidates the whole client area.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    /// Shows or clears the muted waiting hint after the pinyin (docs/134). The window widens
    /// while a hint needs the room and is placed again at the last caret rectangle.
    pub fn set_waiting_hint(&mut self, hint: Option<&'static str>) {
        {
            let mut state = self.state.borrow_mut();
            if state.waiting_hint == hint {
                return;
            }
            state.waiting_hint = hint;
        }
        self.place_again();
        // SAFETY: hwnd belongs to this object; null rect invalidates the whole client area.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    fn place_again(&mut self) {
        if self.positioned
            && let Some((anchor, host_window)) = self.last_placement
        {
            self.position(anchor, host_window);
        }
    }

    pub fn update_pending(&mut self, preedit: String) {
        let cancel_capture = {
            let mut state = self.state.borrow_mut();
            let was_pressed = state.pressed.is_some();
            state.update_pending(preedit);
            was_pressed
        };
        if cancel_capture {
            release_capture_if_owned(self.hwnd);
        }
        // Keep the same visible HWND and last painted rows while the next generation is pending.
        // Pointer hit-testing is disabled until update() installs the matching snapshot.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    #[cfg(test)]
    pub fn update_preedit(&mut self, preedit: String) {
        self.state.borrow_mut().preedit = preedit;
        // SAFETY: hwnd belongs to this object; null rect invalidates the whole client area.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    pub fn request_visibility(&mut self, visible: bool) {
        self.requested_visible = visible;
        if visible && self.positioned {
            self.show_at_current_position();
        } else if !visible {
            self.hide();
        }
    }

    fn dpi_for_target_monitor(
        &mut self,
        target: windows::Win32::Graphics::Gdi::HMONITOR,
        anchor: RECT,
        work: RECT,
    ) -> Option<u32> {
        // A per-monitor-aware HWND reports the DPI of the monitor where it currently resides.
        // Move it while hidden before querying when the caret belongs to another monitor.
        let current = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONULL) };
        if current != target {
            self.hide();
            let max_x = work.right.saturating_sub(1).max(work.left);
            let max_y = work.bottom.saturating_sub(1).max(work.top);
            let probe_x = anchor.left.clamp(work.left, max_x);
            let probe_y = anchor.bottom.clamp(work.top, max_y);
            // SAFETY: the live popup is hidden first; this move cannot activate or show it.
            if unsafe {
                SetWindowPos(
                    self.hwnd,
                    None,
                    probe_x,
                    probe_y,
                    1,
                    1,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER,
                )
            }
            .is_err()
            {
                return None;
            }
        }
        // SAFETY: the HWND is live and now located on the target monitor.
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        (dpi != 0).then_some(dpi)
    }

    fn track_host_window(&mut self, host_window: Option<HWND>) {
        let root = host_window.and_then(|window| {
            if window.is_invalid() {
                return None;
            }
            // SAFETY: GetAncestor reads window-manager state only.
            let root = unsafe { GetAncestor(window, GA_ROOT) };
            (!root.is_invalid()).then_some(root)
        });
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

    pub fn position(&mut self, anchor: RECT, host_window: Option<HWND>) {
        self.track_host_window(host_window);
        if anchor.left == anchor.right && anchor.top == anchor.bottom {
            self.positioned = false;
            self.hide();
            return;
        }
        self.last_placement = Some((anchor, host_window));

        // SAFETY: anchor is a valid screen rectangle and the output structure has the right size.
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
            self.positioned = false;
            self.hide();
            return;
        }
        let refresh_rate_hz = monitor_refresh_rate(&info);
        self.state.borrow_mut().host_refresh_rate_hz = refresh_rate_hz;
        if let Some(hook) = self.host_location_hook.as_ref() {
            hook.set_refresh_rate(refresh_rate_hz);
        }
        let work = info.monitorInfo.rcWork;
        let Some(dpi) = self.dpi_for_target_monitor(monitor, anchor, work) else {
            self.positioned = false;
            self.hide();
            return;
        };
        let state = self.state.borrow();
        let mut metrics =
            CandidateMetrics::for_comparison(state.rows.len(), dpi, &state.skin, &state.preedit);
        if let Some(hint) = state.waiting_hint {
            metrics.client_width = metrics.client_width.max(scale_metric(
                waiting_hint_logical_width(&state.skin, &state.preedit, hint),
                dpi,
            ));
        }
        metrics.client_width = metrics
            .client_width
            .min((work.right - work.left - scale_metric(8, dpi)).max(1));
        let corner = state.skin.window_corner;
        let corner_radius = scale_metric(state.skin.corner_radius, dpi);
        let border_color = state.skin.border;
        drop(state);
        let Some((width, height)) = candidate_outer_size(metrics, dpi) else {
            self.positioned = false;
            self.hide();
            return;
        };
        let Some(rect) = place_candidate(anchor, work, width, height, metrics.gap) else {
            self.positioned = false;
            self.hide();
            return;
        };
        let mut current_rect = RECT::default();
        // SAFETY: hwnd is live and current_rect is writable.
        let geometry_unchanged = self.positioned
            && unsafe { GetWindowRect(self.hwnd, &mut current_rect) }.is_ok()
            && current_rect == rect;
        if geometry_unchanged {
            if self.requested_visible {
                self.show_at_current_position();
            } else {
                self.hide();
            }
            return;
        }
        let insert_after = if self.requested_visible {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };

        // SAFETY: flags preserve activation. Visibility is handled separately so Show(FALSE)
        // never flashes a hidden candidate window during a layout update.
        if unsafe {
            SetWindowPos(
                self.hwnd,
                Some(insert_after),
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
            self.positioned = true;
            if self.requested_visible {
                self.show_at_current_position();
            } else {
                self.hide();
            }
        } else {
            self.positioned = false;
            self.hide();
        }
    }

    #[must_use]
    pub const fn is_shown(&self) -> bool {
        self.shown
    }

    fn show_at_current_position(&mut self) {
        if self.shown {
            return;
        }
        // SAFETY: SetWindowPos keeps geometry and never activates the owned popup.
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
            report_if_cloaked(self.hwnd);
        }
    }

    fn hide(&mut self) {
        self.state.borrow_mut().pressed = None;
        // SAFETY: both calls target this owned popup and do not activate another window.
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
}

/// The owners to try for a candidate window, in order, each named for the log: the host's root
/// window, the host window itself, this process's focus window, and finally none. A window that
/// is already listed is not tried again.
fn owner_order(
    root: Option<HWND>,
    host: Option<HWND>,
    focus: Option<HWND>,
) -> Vec<(&'static str, Option<HWND>)> {
    let mut owners: Vec<(&'static str, Option<HWND>)> = Vec::with_capacity(4);
    for (choice, window) in [("root", root), ("host", host), ("focus", focus)] {
        if let Some(window) = window
            && !owners.iter().any(|(_, listed)| *listed == Some(window))
        {
            owners.push((choice, Some(window)));
        }
    }
    owners.push(("none", None));
    owners
}

/// The calling thread's focus window, when this process owns it.
fn own_focus_window() -> Option<HWND> {
    // SAFETY: GetFocus reads the calling thread's focus window and has no pointer inputs.
    let focused = unsafe { GetFocus() };
    if focused.is_invalid() {
        return None;
    }
    let mut process_id = 0;
    // SAFETY: the output is writable; a window that is gone yields thread id 0.
    let thread_id = unsafe { GetWindowThreadProcessId(focused, Some(&mut process_id)) };
    // SAFETY: GetCurrentProcessId has no preconditions.
    (thread_id != 0 && process_id == unsafe { GetCurrentProcessId() }).then_some(focused)
}

/// Notes, once per process, that the usual owner was refused and which one was used instead. The
/// line names no window and no text.
fn report_owner_fallback(choice: &str, refused: u32) {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if !REPORTED.swap(true, Ordering::Relaxed) {
        record_bridge_event(
            "candidate_window_owner",
            &format!("choice={choice} refused={refused}"),
        );
    }
}

/// Notes, once per process, a candidate window that was shown while the window manager keeps it
/// cloaked: it exists and counts as visible, yet nothing appears and nothing fails (docs/158).
fn report_if_cloaked(hwnd: HWND) {
    static REPORTED: AtomicBool = AtomicBool::new(false);
    if REPORTED.load(Ordering::Relaxed) {
        return;
    }
    let mut cloaked = 0_u32;
    // SAFETY: hwnd is a live window of this thread and the output is a writable u32 of that size.
    let read = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    };
    if read.is_ok() && cloaked != 0 && !REPORTED.swap(true, Ordering::Relaxed) {
        record_bridge_event("candidate_window_cloaked", &format!("value={cloaked}"));
    }
}

/// The window manager's corner setting for a skin's window shape (docs/154).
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
        let _ = unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                (&raw const border).cast(),
                u32::try_from(size_of::<u32>()).unwrap_or(u32::MAX),
            )
        };
        // Let DWM perform the final anti-aliased clip. This removes the one-bit stair-stepping
        // produced by CreateRoundRectRgn on fractional-DPI monitors.
        unsafe {
            SetWindowRgn(hwnd, None, true);
        }
        return;
    }

    if radius <= 0 {
        // A square window needs no region.
        unsafe {
            SetWindowRgn(hwnd, None, true);
        }
        return;
    }
    // Include the far edge because GDI regions use an exclusive right/bottom bound.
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
    // SetWindowRgn owns the region only when it succeeds.
    if unsafe { SetWindowRgn(hwnd, Some(region), true) } == 0 {
        let _ = unsafe { DeleteObject(HGDIOBJ(region.0)) };
    }
}

impl Drop for CandidateWindow {
    fn drop(&mut self) {
        self.host_location_hook = None;
        self.state
            .borrow()
            .host_location_pending
            .store(false, Ordering::Release);
        // SAFETY: this window owns the timer id and may cancel it idempotently before destruction.
        let _ = unsafe { KillTimer(Some(self.hwnd), HOST_LOCATION_TIMER_ID) };
        self.hide();
        // SAFETY: hwnd was created by this object and is destroyed exactly once here.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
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
            // SAFETY: WM_NCCREATE supplies a readable CREATESTRUCTW containing our Box pointer.
            let state = unsafe { (*create).lpCreateParams } as isize;
            // SAFETY: hwnd is being initialized and GWLP_USERDATA is reserved for app state.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state) };
            return LRESULT(1);
        }
        if message == WM_NCDESTROY {
            // Window destruction is also a capture-loss path. Clear the pointer state before
            // GWLP_USERDATA becomes unavailable so diagnostics cannot retain a phantom capture.
            clear_pressed(hwnd, false);
            clear_host_location_pending(hwnd);
            // SAFETY: the timer belongs to this HWND and is harmless to cancel if not armed.
            let _ = unsafe { KillTimer(Some(hwnd), HOST_LOCATION_TIMER_ID) };
            // SAFETY: the window is being destroyed and must no longer expose its state pointer.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            // SAFETY: the platform owns final non-client destruction processing.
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
            apply_dpi_suggested_rect(hwnd, lparam);
            return LRESULT(0);
        }
        if message == WM_CANDIDATE_HOST_LOCATION_IMMEDIATE {
            clear_host_location_pending(hwnd);
            refresh_after_host_location_change(hwnd);
            return LRESULT(0);
        }
        if message == WM_CANDIDATE_HOST_LOCATION_TRAILING {
            arm_host_location_refresh(hwnd);
            return LRESULT(0);
        }
        if message == WM_TIMER && wparam.0 == HOST_LOCATION_TIMER_ID {
            // SAFETY: this message identifies the timer owned by this candidate HWND.
            let _ = unsafe { KillTimer(Some(hwnd), HOST_LOCATION_TIMER_ID) };
            clear_host_location_pending(hwnd);
            mark_host_location_refresh(hwnd);
            refresh_after_host_location_change(hwnd);
            return LRESULT(0);
        }
        if matches!(
            message,
            WM_THEMECHANGED | WM_SYSCOLORCHANGE | WM_SETTINGCHANGE | WM_FONTCHANGE
        ) {
            // The stock GUI font is resolved at paint time. Repaint the whole
            // candidate without activating it when the host theme or font changes.
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            return LRESULT(0);
        }
        if message == WM_ERASEBKGND {
            return LRESULT(1);
        }
        if message == WM_PAINT {
            paint_window(hwnd);
            return LRESULT(0);
        }
        // SAFETY: unhandled messages are delegated to the platform default procedure.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    })) {
        Ok(result) => result,
        Err(_) => {
            // A panic must not strand mouse capture or leave a pressed candidate eligible for a
            // later commit. This cleanup is itself contained because no unwind may cross WndProc.
            let _ = catch_unwind(AssertUnwindSafe(|| clear_pressed(hwnd, true)));
            LRESULT(0)
        }
    }
}

fn arm_host_location_refresh(hwnd: HWND) {
    let interval = host_refresh_rate(hwnd)
        .map(trailing_refresh_timer_ms)
        .unwrap_or_else(|| trailing_refresh_timer_ms(DEFAULT_REFRESH_RATE_HZ));
    // Continuous movement is paced in the WinEvent callback. This one-shot timer only guarantees
    // that a final event arriving inside the current display frame is not lost when movement stops.
    let timer = unsafe { SetTimer(Some(hwnd), HOST_LOCATION_TIMER_ID, interval, None) };
    if timer == 0 {
        clear_host_location_pending(hwnd);
        refresh_after_host_location_change(hwnd);
    }
}

fn host_refresh_rate(hwnd: HWND) -> Option<u32> {
    let state_ptr = window_state_ptr(hwnd);
    if state_ptr.is_null() {
        return None;
    }
    // SAFETY: GWLP_USERDATA refers to the live state while the candidate HWND exists.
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
    // SAFETY: GWLP_USERDATA refers to the live state until WM_NCDESTROY clears it.
    unsafe {
        (&*state_ptr)
            .borrow()
            .host_location_pending
            .store(false, Ordering::Release);
    }
}

fn refresh_after_host_location_change(hwnd: HWND) {
    let state_ptr = window_state_ptr(hwnd);
    if state_ptr.is_null() {
        return;
    }
    // SAFETY: GWLP_USERDATA refers to the live state for the duration of this private message.
    let owner = unsafe { (&*state_ptr).borrow().owner.clone() };
    owner.get().candidate_host_location_changed(owner.clone());
}

#[cfg(test)]
fn candidate_row_at_y(y: i32, dpi: u32, row_count: usize) -> Option<usize> {
    candidate_row_at_y_with_skin(y, dpi, row_count, &CandidateSkin::default())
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

#[cfg(test)]
fn candidate_display_text(index: usize, entry: &ime_types::CandidateEntry) -> String {
    entry.annotation().map_or_else(
        || format!("{}. {}", index + 1, entry.text()),
        |annotation| format!("{}. {}  {}", index + 1, entry.text(), annotation),
    )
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

#[cfg(test)]
fn accessible_row_text(row: &str, selected: bool) -> String {
    if selected {
        format!("▶ {row}")
    } else {
        format!("  {row}")
    }
}

#[cfg(test)]
fn candidate_row_at_point(
    x: i32,
    y: i32,
    dpi: u32,
    row_count: usize,
    client: RECT,
) -> Option<usize> {
    candidate_row_at_point_with_skin(x, y, dpi, row_count, client, &CandidateSkin::default())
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

fn mouse_down(hwnd: HWND, lparam: LPARAM) {
    let state_ptr = window_state_ptr(hwnd);
    if state_ptr.is_null() {
        return;
    }
    let Some(client) = client_rect(hwnd) else {
        return;
    };
    let (x, y) = mouse_point(lparam);
    // SAFETY: GWLP_USERDATA is installed from the live CandidateWindow Box at WM_NCCREATE.
    let action = unsafe {
        let state = (&*state_ptr).borrow();
        state
            .candidate_at_point(x, y, GetDpiForWindow(hwnd), client)
            .map(|(_, candidate_id)| {
                (
                    state.owner.clone(),
                    candidate_id,
                    state.context_id,
                    state.context_epoch,
                    state.generation,
                    state.revision,
                )
            })
    };
    let Some((owner, candidate_id, context_id, context_epoch, generation, revision)) = action
    else {
        return;
    };

    // SAFETY: capture is limited to this non-activating popup and released on every exit path.
    let _ = unsafe { SetCapture(hwnd) };
    mark_capture_acquired(hwnd);
    let mut capture = CaptureGuard::new(hwnd);
    if owner
        .get()
        .process_candidate_ui_command(
            owner.clone(),
            CandidateUiCommand::Select {
                candidate_id,
                revision,
            },
        )
        .is_err()
    {
        return;
    }
    // A reentrant host callback can destroy the popup. Never reuse the old state pointer then.
    if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return;
    }
    let state_ptr = window_state_ptr(hwnd);
    if state_ptr.is_null() {
        release_capture_if_owned(hwnd);
        return;
    }
    // SAFETY: IsWindow succeeded and GWLP_USERDATA still refers to the live boxed state.
    let accepted = unsafe {
        let mut state = (&*state_ptr).borrow_mut();
        let same_snapshot = state.context_id == context_id
            && state.context_epoch == context_epoch
            && state.generation == generation;
        if same_snapshot
            && state
                .candidate_ids
                .get(state.selected_row)
                .is_some_and(|id| *id == candidate_id)
        {
            state.pressed = Some(state.token(candidate_id));
            true
        } else {
            state.pressed = None;
            false
        }
    };
    if accepted {
        capture.keep();
    }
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
    // SAFETY: GWLP_USERDATA refers to the live CandidateWindow state during this message.
    let action = unsafe {
        let mut state = (&*state_ptr).borrow_mut();
        let hit = state.candidate_at_point(x, y, GetDpiForWindow(hwnd), client);
        let pressed = state.pressed.take();
        pressed.and_then(|pressed| {
            let same_hit = hit.is_some_and(|(_, id)| id == pressed.candidate_id);
            (same_hit && state.matches(pressed)).then(|| {
                (
                    state.owner.clone(),
                    CandidateUiCommand::Finalize {
                        candidate_id: pressed.candidate_id,
                        revision: pressed.revision,
                    },
                )
            })
        })
    };
    release_capture_if_owned(hwnd);
    if let Some((owner, command)) = action {
        // Finalize can synchronously destroy this popup. Do not touch hwnd/state after the call.
        let _ = owner
            .get()
            .process_candidate_ui_command(owner.clone(), command);
    }
}

fn clear_pressed(hwnd: HWND, release_capture: bool) {
    let state_ptr = window_state_ptr(hwnd);
    if !state_ptr.is_null() {
        // SAFETY: GWLP_USERDATA refers to the live boxed state while the window exists.
        unsafe { (&*state_ptr).borrow_mut().pressed = None };
    }
    if release_capture {
        release_capture_if_owned(hwnd);
    } else {
        mark_capture_released(hwnd);
    }
}

fn apply_dpi_suggested_rect(hwnd: HWND, lparam: LPARAM) {
    let suggested = lparam.0 as *const RECT;
    if suggested.is_null() {
        return;
    }
    // A DPI transition changes geometry and hit-test scale. Invalidate any in-flight press so a
    // release in the resized window cannot commit using coordinates from the old layout.
    clear_pressed(hwnd, true);
    // SAFETY: WM_DPICHANGED supplies a readable suggested RECT for this live window.
    let rect = unsafe { *suggested };
    // SAFETY: the suggested rectangle comes from Windows; flags preserve non-activation/z-order.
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
    // SAFETY: repaint only this window after the DPI-dependent row metrics changed.
    let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
}

fn release_capture_if_owned(hwnd: HWND) {
    // SAFETY: GetCapture has no preconditions; ReleaseCapture affects only this thread's capture.
    unsafe {
        if GetCapture() == hwnd {
            let _ = ReleaseCapture();
        }
    }
    mark_capture_released(hwnd);
}

fn mark_capture_acquired(hwnd: HWND) {
    // SAFETY: GetCapture has no pointer preconditions.
    if unsafe { GetCapture() } != hwnd {
        return;
    }
    let state_ptr = window_state_ptr(hwnd);
    if state_ptr.is_null() {
        return;
    }
    // SAFETY: GWLP_USERDATA refers to the live state while this window owns capture.
    let newly_counted = unsafe {
        let mut state = (&*state_ptr).borrow_mut();
        if state.capture_counted {
            false
        } else {
            state.capture_counted = true;
            true
        }
    };
    if newly_counted {
        pointer_capture_started();
    }
}

fn mark_capture_released(hwnd: HWND) {
    let state_ptr = window_state_ptr(hwnd);
    if state_ptr.is_null() {
        return;
    }
    // SAFETY: GWLP_USERDATA refers to the live state until WM_NCDESTROY clears it.
    let was_counted = unsafe {
        let mut state = (&*state_ptr).borrow_mut();
        std::mem::take(&mut state.capture_counted)
    };
    if was_counted {
        pointer_capture_ended();
    }
}

struct CaptureGuard {
    hwnd: HWND,
    keep: bool,
}

impl CaptureGuard {
    const fn new(hwnd: HWND) -> Self {
        Self { hwnd, keep: false }
    }

    fn keep(&mut self) {
        self.keep = true;
    }
}

impl Drop for CaptureGuard {
    fn drop(&mut self) {
        if !self.keep {
            release_capture_if_owned(self.hwnd);
        }
    }
}

fn window_state_ptr(hwnd: HWND) -> *const RefCell<WindowState> {
    // SAFETY: reading GWLP_USERDATA is valid for any live HWND; zero means no state installed.
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<WindowState> }
}

fn client_rect(hwnd: HWND) -> Option<RECT> {
    let mut client = RECT::default();
    // SAFETY: hwnd is a live candidate window and the output rectangle is writable.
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
        // SAFETY: WM_PAINT grants this function the paint lifetime for hwnd.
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
        // SAFETY: this guard owns the matching successful BeginPaint call.
        let _ = unsafe { EndPaint(self.hwnd, &self.paint) };
    }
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

fn paint_window(hwnd: HWND) {
    let Some(paint) = PaintSession::begin(hwnd) else {
        return;
    };
    let Some(client) = client_rect(hwnd) else {
        return;
    };
    // SAFETY: hwnd is the live window currently being painted.
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(1);
    // Copy the paint data, and reuse or create the cached fonts, before drawing so reentrant
    // messages cannot observe a live RefCell borrow.
    let state_ptr = window_state_ptr(hwnd);
    let prepared = if state_ptr.is_null() {
        None
    } else {
        // SAFETY: GWLP_USERDATA refers to the live shared state while hwnd exists.
        unsafe { (&*state_ptr).try_borrow_mut().ok() }.and_then(|mut state| {
            let fonts = match state.fonts.as_ref() {
                Some(fonts) if fonts.matches(&state.skin, dpi) => Rc::clone(fonts),
                _ => {
                    let fonts = Rc::new(FontSet::new(&state.skin, dpi)?);
                    state.fonts = Some(Rc::clone(&fonts));
                    fonts
                }
            };
            Some((
                state.rows.clone(),
                state.selected_row,
                state.preedit.clone(),
                state.skin.clone(),
                state.rerank_preview.clone(),
                state.waiting_hint,
                fonts,
            ))
        })
    };
    match prepared {
        Some((rows, selected_row, preedit, skin, rerank_preview, waiting_hint, fonts)) => {
            candidate_render::paint(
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
                },
                &fonts,
            )
        }
        None => candidate_render::paint_blank(paint.target, client, &CandidateSkin::default()),
    }
}

#[cfg(test)]
#[path = "candidate_gallery_tests.rs"]
mod gallery_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use ime_types::{
        CANDIDATE_PAGE_SIZE, CandidateEntry, CandidateSource, ContextEpoch, ContextId, Generation,
    };
    use windows::Win32::System::Threading::{
        GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
    };

    fn rect_tuple(rect: RECT) -> (i32, i32, i32, i32) {
        (rect.left, rect.top, rect.right, rect.bottom)
    }

    #[test]
    fn candidate_window_owners_run_from_the_root_to_the_host_and_none_comes_last() {
        let window = |value: usize| HWND(value as *mut c_void);
        // A control inside a desktop window: its root as always, then the control itself.
        assert_eq!(
            owner_order(Some(window(1)), Some(window(2)), Some(window(2))),
            vec![
                ("root", Some(window(1))),
                ("host", Some(window(2))),
                ("none", None)
            ]
        );
        // A top-level host is its own root and is tried once.
        assert_eq!(
            owner_order(Some(window(1)), Some(window(1)), None),
            vec![("root", Some(window(1))), ("none", None)]
        );
        // A focus window of this process that is neither of them follows the host.
        assert_eq!(
            owner_order(Some(window(1)), Some(window(2)), Some(window(3))),
            vec![
                ("root", Some(window(1))),
                ("host", Some(window(2))),
                ("focus", Some(window(3))),
                ("none", None)
            ]
        );
        // Without a host window there is no owner, as before.
        assert_eq!(owner_order(None, None, None), vec![("none", None)]);
    }

    #[test]
    fn comparison_column_reserves_five_rows_and_never_hits_baseline_candidates() {
        let _counter_guard = crate::counter::test_counter_guard();
        let mut skin = CandidateSkin::default();
        skin.show_diagnostics = true;
        for dpi in [96, 144, 192] {
            let metrics = CandidateMetrics::for_comparison(2, dpi, &skin, "nibangwo");
            assert_eq!(
                metrics.client_height,
                CandidateMetrics::for_view(5, dpi, &skin, "nibangwo").client_height
            );
            assert_eq!(
                metrics.client_width,
                CandidateMetrics::for_view(5, dpi, &skin, "nibangwo").client_width
                    + scale_metric(COMPARISON_COLUMN_WIDTH, dpi)
            );
            for width in [metrics.client_width, scale_metric(400, dpi)] {
                let client = RECT {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: metrics.client_height,
                };
                let split = primary_column_right(client, dpi, &skin, "nibangwo");
                assert!(split > 0 && split < client.right);
                let owner = ComObject::new(TextService::new());
                let state =
                    WindowState::new(&test_snapshot(), "nibangwo".into(), 8, skin.clone(), owner);
                assert!(
                    state
                        .candidate_at_point(split + 1, metrics.content_top + 2, dpi, client)
                        .is_none()
                );
            }
        }
    }

    #[test]
    fn daily_mode_uses_the_whole_window_for_candidates() {
        let mut skin = CandidateSkin::default();
        skin.show_diagnostics = false;
        let metrics = CandidateMetrics::for_comparison(3, 96, &skin, "nibangwo");
        assert_eq!(
            metrics,
            CandidateMetrics::for_view(3, 96, &skin, "nibangwo")
        );
        let client = RECT {
            left: 0,
            top: 0,
            right: metrics.client_width,
            bottom: metrics.client_height,
        };
        assert_eq!(
            primary_column_right(client, 96, &skin, "nibangwo"),
            client.right
        );
    }

    #[test]
    fn host_location_pacing_tracks_display_refresh_rate() {
        assert_eq!(normalized_refresh_rate(0), 60);
        assert_eq!(normalized_refresh_rate(60), 60);
        assert_eq!(normalized_refresh_rate(144), 144);
        assert_eq!(normalized_refresh_rate(1000), 60);
        assert_eq!(trailing_refresh_timer_ms(60), 17);
        assert_eq!(trailing_refresh_timer_ms(120), 9);
        assert_eq!(trailing_refresh_timer_ms(144), 7);
        assert!(refresh_period(144) < refresh_period(60));
    }

    #[test]
    fn selected_row_has_a_non_color_marker() {
        assert_eq!(accessible_row_text("1. 你好", true), "▶ 1. 你好");
        assert_eq!(accessible_row_text("2. 你号", false), "  2. 你号");
    }

    #[test]
    fn correction_annotation_is_visible_and_part_of_the_accessible_row() {
        let entry = CandidateEntry::new(
            CandidateId(1),
            "你好",
            Some("ni hao".to_owned()),
            5,
            CandidateSource::SystemLexicon,
            1.0,
            Some("纠正为 nihao".to_owned()),
        )
        .expect("corrected candidate");
        let row = candidate_display_text(0, &entry);
        assert_eq!(row, "1. 你好  纠正为 nihao");
        assert_eq!(accessible_row_text(&row, true), "▶ 1. 你好  纠正为 nihao");
    }

    #[test]
    fn annotation_metadata_splits_into_a_readable_label_and_smaller_detail_line() {
        assert_eq!(
            annotation_lines("精确 #1 w3850.00"),
            AnnotationLines {
                label: "精确",
                detail: Some("#1 w3850.00"),
            }
        );
        assert_eq!(
            annotation_lines("单字 2/5 #3 w1.00"),
            AnnotationLines {
                label: "单字",
                detail: Some("2/5 #3 w1.00"),
            }
        );
        assert_eq!(
            annotation_lines("补全"),
            AnnotationLines {
                label: "补全",
                detail: None,
            }
        );
        assert_eq!(annotation_detail_font_size(&CandidateSkin::default()), 11);
    }

    #[test]
    fn annotation_two_line_layout_stays_inside_the_candidate_row_at_each_dpi() {
        let skin = CandidateSkin::default();
        for (dpi, bottom) in [(96, 38), (192, 76)] {
            let row = RECT {
                left: 180,
                top: 0,
                right: 290,
                bottom,
            };
            let (label, detail) = annotation_two_line_rects(row, dpi, &skin);
            assert_eq!(label.left, row.left);
            assert_eq!(label.right, row.right);
            assert_eq!(detail.left, row.left);
            assert_eq!(detail.right, row.right);
            assert!(label.top >= row.top);
            assert!(label.bottom > label.top);
            assert_eq!(detail.top, label.bottom);
            assert!(detail.bottom > detail.top);
            assert!(detail.bottom <= row.bottom);
        }
    }

    #[test]
    fn reported_buyizhangka_paging_keeps_painted_rows_and_candidate_identity() {
        let _counter_guard = crate::counter::test_counter_guard();
        let entries = [
            "不一张卡",
            "不一",
            "不宜",
            "不",
            "部",
            "步",
            "布",
            "补",
            "捕",
            "卜",
        ]
        .iter()
        .enumerate()
        .map(|(index, text)| {
            CandidateEntry::new(
                CandidateId(index as u64 + 1),
                *text,
                None,
                if index == 0 {
                    11
                } else if index < 3 {
                    4
                } else {
                    2
                },
                CandidateSource::Fixture,
                1.0,
                None,
            )
            .unwrap()
        })
        .collect();
        let mut snapshot = CandidateSnapshot::new(
            ContextId(1),
            ContextEpoch(2),
            Generation(3),
            4,
            entries,
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap();
        let owner = ComObject::new(TextService::new());
        let mut state = WindowState::new(
            &snapshot,
            "buyizhangka".into(),
            "buyizhangka".len(),
            CandidateSkin::default(),
            owner,
        );
        assert_eq!(
            state.rows.iter().map(PaintRow::label).collect::<Vec<_>>(),
            ["1. 不一张卡", "2. 不一..", "3. 不宜..", "4. 不..", "5. 部.."]
        );
        assert!(snapshot.move_page(1));
        state.update(&snapshot, None);
        assert_eq!(
            state.rows.iter().map(PaintRow::label).collect::<Vec<_>>(),
            ["1. 步..", "2. 布..", "3. 补..", "4. 捕..", "5. 卜.."]
        );
        assert_eq!(state.candidate_ids[2], CandidateId(8));
        assert_eq!(state.selected_row, 0);
        assert_eq!(state.preedit, "buyizhangka");
        assert!(
            !snapshot.move_page(1),
            "the last page clamps without dropping rows"
        );
        state.update(&snapshot, None);
        assert_eq!(state.rows.len(), 5);
        assert_eq!(state.candidate_ids[2], CandidateId(8));
        assert!(snapshot.move_page(-1));
        state.update(&snapshot, None);
        assert_eq!(state.rows[0].label(), "1. 不一张卡");
    }

    #[test]
    fn partial_marker_tracks_raw_input_bytes_across_mixed_ascii_and_fallbacks() {
        let _counter_guard = crate::counter::test_counter_guard();
        let snapshot = CandidateSnapshot::new(
            ContextId(1),
            ContextEpoch(2),
            Generation(3),
            4,
            vec![
                CandidateEntry::new(
                    CandidateId(1),
                    "AI时代GB",
                    Some("shidai".to_owned()),
                    "shidai".len(),
                    CandidateSource::Model,
                    3.0,
                    None,
                )
                .unwrap(),
                CandidateEntry::new(
                    CandidateId(2),
                    "AI时",
                    Some("shi".to_owned()),
                    "shi".len(),
                    CandidateSource::Model,
                    2.0,
                    None,
                )
                .unwrap(),
                CandidateEntry::new(
                    CandidateId(u64::MAX),
                    "shi",
                    Some("shi".to_owned()),
                    "shi".len(),
                    CandidateSource::Fallback,
                    0.0,
                    None,
                )
                .unwrap(),
            ],
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap();
        let owner = ComObject::new(TextService::new());
        // Preedit is longer ("AIshidaiGB", 10 bytes), while unconverted raw pinyin is "shidai" (6).
        let state = WindowState::new(
            &snapshot,
            "AIshidaiGB".into(),
            "shidai".len(),
            CandidateSkin::default(),
            owner,
        );
        assert_eq!(
            state.rows.iter().map(PaintRow::label).collect::<Vec<_>>(),
            ["1. AI时代GB", "2. AI时..", "3. shi"]
        );
        assert!(!state.rows[0].partial);
        assert!(state.rows[1].partial);
        assert!(!state.rows[2].partial);
    }

    fn test_snapshot() -> CandidateSnapshot {
        let entries = [(1, "你好"), (2, "你号"), (3, "泥豪")]
            .into_iter()
            .map(|(id, text)| {
                CandidateEntry::new(
                    CandidateId(id),
                    text,
                    None,
                    1,
                    CandidateSource::Fixture,
                    1.0,
                    None,
                )
                .expect("valid candidate")
            })
            .collect();
        CandidateSnapshot::new(
            ContextId(1),
            ContextEpoch(2),
            Generation(3),
            4,
            entries,
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid snapshot")
    }

    fn capture_candidate_client_bmp(hwnd: HWND, output: &std::path::Path) -> Result<()> {
        let mut client = RECT::default();
        // SAFETY: hwnd is the live preview window and client is writable.
        unsafe { GetClientRect(hwnd, &mut client)? };
        let width = client.right.saturating_sub(client.left);
        let height = client.bottom.saturating_sub(client.top);
        if width <= 0 || height <= 0 {
            return Err(Error::from_thread());
        }
        // SAFETY: hwnd remains live until this function returns.
        let dc = unsafe { windows::Win32::Graphics::Gdi::GetDC(Some(hwnd)) };
        if dc.is_invalid() {
            return Err(Error::from_thread());
        }
        let row_bytes = usize::try_from(width)
            .ok()
            .and_then(|width| width.checked_mul(3))
            .ok_or_else(Error::from_thread)?;
        let stride = row_bytes
            .checked_add(3)
            .map(|value| value & !3)
            .ok_or_else(Error::from_thread)?;
        let pixel_bytes = stride
            .checked_mul(usize::try_from(height).map_err(|_| Error::from_thread())?)
            .ok_or_else(Error::from_thread)?;
        let file_size = 54_usize
            .checked_add(pixel_bytes)
            .ok_or_else(Error::from_thread)?;
        let mut bytes = Vec::with_capacity(file_size);
        bytes.extend_from_slice(b"BM");
        bytes.extend_from_slice(
            &u32::try_from(file_size)
                .map_err(|_| Error::from_thread())?
                .to_le_bytes(),
        );
        bytes.extend_from_slice(&[0; 4]);
        bytes.extend_from_slice(&54_u32.to_le_bytes());
        bytes.extend_from_slice(&40_u32.to_le_bytes());
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&24_u16.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(
            &u32::try_from(pixel_bytes)
                .map_err(|_| Error::from_thread())?
                .to_le_bytes(),
        );
        bytes.extend_from_slice(&96_u32.to_le_bytes());
        bytes.extend_from_slice(&96_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        for y in (0..height).rev() {
            for x in 0..width {
                // SAFETY: x/y are within the client bounds of the acquired window DC.
                let color = unsafe { windows::Win32::Graphics::Gdi::GetPixel(dc, x, y) }.0;
                bytes.push(((color >> 16) & 0xFF) as u8);
                bytes.push(((color >> 8) & 0xFF) as u8);
                bytes.push((color & 0xFF) as u8);
            }
            bytes.resize(bytes.len().saturating_add(stride - row_bytes), 0);
        }
        // SAFETY: this releases the DC acquired above for the same live hwnd.
        let _ = unsafe { windows::Win32::Graphics::Gdi::ReleaseDC(Some(hwnd), dc) };
        std::fs::write(output, bytes).map_err(|_| Error::from_thread())
    }

    #[test]
    #[ignore = "manual screenshot gate for the reference skin"]
    fn reference_skin_preview_stays_visible_for_capture() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let entries = [(1, "鱼虾蟹", None), (2, "鱼", None), (3, "余", None)]
            .into_iter()
            .map(|(id, text, annotation)| {
                CandidateEntry::new(
                    CandidateId(id),
                    text,
                    Some("yuxiaxie".to_owned()),
                    8,
                    CandidateSource::Fixture,
                    1.0,
                    annotation.map(str::to_owned),
                )
                .expect("valid preview candidate")
            })
            .collect();
        let snapshot = CandidateSnapshot::new(
            ContextId(1),
            ContextEpoch(2),
            Generation(3),
            4,
            entries,
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid preview snapshot");
        let owner = ComObject::new(TextService::new());
        let mut window = CandidateWindow::create(
            &snapshot,
            "yuxiaxie".to_owned(),
            "yuxiaxie".len(),
            CandidateSkin::default(),
            owner,
            None,
        )?;
        window.position(
            RECT {
                left: 200,
                top: 80,
                right: 202,
                bottom: 100,
            },
            None,
        );
        // SAFETY: hwnd is the live preview window and UpdateWindow paints synchronously.
        let _ = unsafe { windows::Win32::Graphics::Gdi::UpdateWindow(window.hwnd) };
        let output = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../artifacts/candidate-skin-preview.bmp");
        capture_candidate_client_bmp(window.hwnd, &output)?;
        println!("{}", output.display());
        std::thread::sleep(Duration::from_secs(2));
        Ok(())
    }

    #[test]
    fn hidden_candidate_window_lifecycle_100_has_no_counter_drift() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let owner = ComObject::new(TextService::new());
        let snapshot = test_snapshot();

        // Warm up one window lifecycle so one-time Win32 GUI/GDI subsystem initialization
        // on a cold test process does not masquerade as per-window handle drift.
        let warmup = CandidateWindow::create(
            &snapshot,
            "nihao".to_owned(),
            "nihao".len(),
            CandidateSkin::default(),
            owner.clone(),
            None,
        )?;
        assert!(!warmup.is_shown());
        assert_eq!(crate::counter::counts().candidate_windows, 1);
        drop(warmup);
        assert_eq!(crate::counter::counts().candidate_windows, 0);
        assert_eq!(crate::counter::counts().pointer_captures, 0);

        // SAFETY: pseudo process handles are valid for GetGuiResources and need not be closed.
        let process = unsafe { GetCurrentProcess() };
        let gdi_before = unsafe { GetGuiResources(process, GR_GDIOBJECTS) };
        let user_before = unsafe { GetGuiResources(process, GR_USEROBJECTS) };

        for _ in 0..100 {
            let window = CandidateWindow::create(
                &snapshot,
                "nihao".to_owned(),
                "nihao".len(),
                CandidateSkin::default(),
                owner.clone(),
                None,
            )?;
            assert!(!window.is_shown());
            assert_eq!(crate::counter::counts().candidate_windows, 1);
            drop(window);
            assert_eq!(crate::counter::counts().candidate_windows, 0);
            assert_eq!(crate::counter::counts().pointer_captures, 0);
        }
        // SAFETY: the same process handle remains valid for the duration of the test. Other tests
        // may release a transient GUI object concurrently, so a lower final count is harmless;
        // only positive drift is a leak signal.
        let gdi_after = unsafe { GetGuiResources(process, GR_GDIOBJECTS) };
        let user_after = unsafe { GetGuiResources(process, GR_USEROBJECTS) };
        assert!(
            gdi_after <= gdi_before,
            "GDI handle drift after 100 hidden candidate windows: before={gdi_before}, after={gdi_after}"
        );
        assert!(
            user_after <= user_before,
            "USER handle drift after 100 hidden candidate windows: before={user_before}, after={user_after}"
        );
        Ok(())
    }

    #[test]
    fn visible_candidate_window_backspace_to_empty_paints_without_crashing() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let owner = ComObject::new(TextService::new());
        let snapshot = test_snapshot();
        let mut window = CandidateWindow::create(
            &snapshot,
            "yuxiaxie".to_owned(),
            "yuxiaxie".len(),
            CandidateSkin::default(),
            owner,
            None,
        )?;
        let anchor = RECT {
            left: 200,
            top: 80,
            right: 202,
            bottom: 100,
        };

        for preedit in [
            "yuxiaxie", "yuxiaxi", "yuxiax", "yuxia", "yuxi", "yux", "yu", "y", "",
        ] {
            window.update_preedit(preedit.to_owned());
            window.position(anchor, None);
            // SAFETY: hwnd remains live for the loop and UpdateWindow paints synchronously.
            let _ = unsafe { windows::Win32::Graphics::Gdi::UpdateWindow(window.hwnd) };
        }

        assert!(window.is_shown());
        Ok(())
    }

    #[test]
    fn pending_generation_keeps_the_visible_hwnd_and_disables_stale_rows() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let owner = ComObject::new(TextService::new());
        let snapshot = test_snapshot();
        let mut window = CandidateWindow::create(
            &snapshot,
            "nihao".to_owned(),
            "nihao".len(),
            CandidateSkin::default(),
            owner,
            None,
        )?;
        window.position(
            RECT {
                left: 200,
                top: 80,
                right: 202,
                bottom: 100,
            },
            None,
        );
        assert!(window.is_shown());
        let original_hwnd = window.hwnd.0;
        let original_rows = window.state.borrow().rows.len();
        let client = client_rect(window.hwnd).expect("candidate client rect");
        let dpi = unsafe { GetDpiForWindow(window.hwnd) };
        let metrics = CandidateMetrics::for_skin(original_rows, dpi, &CandidateSkin::default());
        let hit_x = client
            .left
            .saturating_add(metrics.padding)
            .saturating_add(4);
        let hit_y = client
            .top
            .saturating_add(metrics.content_top)
            .saturating_add(4);
        assert!(
            window
                .state
                .borrow()
                .candidate_at_point(hit_x, hit_y, dpi, client)
                .is_some()
        );

        window.update_pending("nihaox".to_owned());
        assert!(window.is_shown());
        assert_eq!(window.hwnd.0, original_hwnd);
        assert_eq!(crate::counter::counts().candidate_windows, 1);
        assert_eq!(window.state.borrow().rows.len(), original_rows);
        assert!(window.state.borrow().pending);
        assert!(
            window
                .state
                .borrow()
                .candidate_at_point(hit_x, hit_y, dpi, client)
                .is_none(),
            "stale painted rows must not accept pointer selection"
        );

        window.update(&snapshot, "nihaox".to_owned(), "nihaox".len());
        assert!(!window.state.borrow().pending);
        assert!(window.is_shown());
        assert_eq!(window.hwnd.0, original_hwnd);
        Ok(())
    }

    #[test]
    fn metrics_round_once_and_keep_paint_hit_test_in_sync() {
        assert_eq!(
            CandidateMetrics::for_rows(3, 96),
            CandidateMetrics {
                client_width: 304,
                client_height: 168,
                row_height: 38,
                padding: 3,
                header_height: 48,
                content_top: 51,
                gap: 6,
            }
        );
        assert_eq!(
            CandidateMetrics::for_rows(3, 120),
            CandidateMetrics {
                client_width: 380,
                client_height: 212,
                row_height: 48,
                padding: 4,
                header_height: 60,
                content_top: 64,
                gap: 8,
            }
        );
        assert_eq!(candidate_row_at_y(63, 120, 3), None);
        assert_eq!(candidate_row_at_y(64, 120, 3), Some(0));
        assert_eq!(candidate_row_at_y(111, 120, 3), Some(0));
        assert_eq!(candidate_row_at_y(112, 120, 3), Some(1));
        assert_eq!(candidate_row_at_y(207, 120, 3), Some(2));
        assert_eq!(candidate_row_at_y(208, 120, 3), None);
    }

    #[test]
    fn dpi_and_future_font_overrides_keep_text_inside_rows_and_header() {
        let mut skin = CandidateSkin::default();
        skin.candidate_font_size = 48;
        skin.preedit_font_size = 56;

        let at_96 = CandidateMetrics::for_skin(3, 96, &skin);
        assert_eq!(at_96.row_height, 64);
        assert_eq!(at_96.header_height, 72);
        assert_eq!(at_96.client_height, 270);

        let at_192 = CandidateMetrics::for_skin(3, 192, &skin);
        assert_eq!(at_192.client_width, at_96.client_width * 2);
        assert_eq!(at_192.row_height, at_96.row_height * 2);
        assert_eq!(at_192.header_height, at_96.header_height * 2);
        assert_eq!(at_192.client_height, at_96.client_height * 2);
    }

    #[test]
    fn long_preedit_expands_within_the_skin_width_budget() {
        let skin = CandidateSkin::default();
        let short = CandidateMetrics::for_view(3, 96, &skin, "nihao");
        let reported = CandidateMetrics::for_view(3, 96, &skin, "yuxiaxie");
        let long = CandidateMetrics::for_view(3, 96, &skin, "zhegeshiyigefeichangchangdepinyin");
        assert_eq!(short.client_width, skin.width);
        assert_eq!(reported.client_width, short.client_width);
        assert!(long.client_width > reported.client_width);
        assert!(long.client_width <= skin.max_width);

        let mut preview_skin = skin;
        preview_skin.show_segmented_preview = true;
        let with_preview = CandidateMetrics::for_view(3, 96, &preview_skin, "qinggaizao");
        assert!(with_preview.client_width > reported.client_width);
    }

    #[test]
    fn placement_flips_and_clamps_on_positive_and_negative_monitors() {
        let work = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let below = place_candidate(
            RECT {
                left: 100,
                top: 100,
                right: 102,
                bottom: 120,
            },
            work,
            302,
            108,
            4,
        )
        .expect("valid placement");
        assert_eq!(rect_tuple(below), (100, 124, 402, 232));

        let above = place_candidate(
            RECT {
                left: 500,
                top: 1000,
                right: 502,
                bottom: 1020,
            },
            work,
            302,
            108,
            4,
        )
        .expect("valid placement");
        assert_eq!(rect_tuple(above), (500, 888, 802, 996));

        let negative_work = RECT {
            left: -1920,
            top: -200,
            right: 0,
            bottom: 880,
        };
        let clamped = place_candidate(
            RECT {
                left: -100,
                top: 20,
                right: -98,
                bottom: 40,
            },
            negative_work,
            302,
            108,
            4,
        )
        .expect("valid negative-monitor placement");
        assert_eq!(rect_tuple(clamped), (-302, 44, 0, 152));
    }

    #[test]
    fn placement_handles_tiny_work_areas_and_rejects_invalid_geometry() {
        let tiny = place_candidate(
            RECT {
                left: 150,
                top: 60,
                right: 151,
                bottom: 70,
            },
            RECT {
                left: 0,
                top: 0,
                right: 200,
                bottom: 80,
            },
            302,
            108,
            4,
        )
        .expect("oversized candidate anchors at work-area origin");
        assert_eq!(rect_tuple(tiny), (0, 0, 302, 108));
        assert!(place_candidate(RECT::default(), RECT::default(), 302, 108, 4).is_none());
        assert!(
            place_candidate(
                RECT::default(),
                RECT {
                    left: 0,
                    top: 0,
                    right: 100,
                    bottom: 100,
                },
                0,
                10,
                4,
            )
            .is_none()
        );
    }

    #[test]
    fn dpi_adjusted_outer_size_preserves_requested_client_area() {
        let _counter_guard = crate::counter::test_counter_guard();
        for dpi in [96, 120, 144, 192] {
            let metrics = CandidateMetrics::for_rows(3, dpi);
            let (width, height) =
                candidate_outer_size(metrics, dpi).expect("Windows adjusts popup border");
            assert!(width >= metrics.client_width);
            assert!(height >= metrics.client_height);
        }
    }

    #[test]
    fn hit_test_respects_padding_rows_and_dpi() {
        assert_eq!(candidate_row_at_y(50, 96, 3), None);
        assert_eq!(candidate_row_at_y(51, 96, 3), Some(0));
        assert_eq!(candidate_row_at_y(88, 96, 3), Some(0));
        assert_eq!(candidate_row_at_y(89, 96, 3), Some(1));
        assert_eq!(candidate_row_at_y(164, 96, 3), Some(2));
        assert_eq!(candidate_row_at_y(165, 96, 3), None);

        assert_eq!(candidate_row_at_y(101, 192, 3), None);
        assert_eq!(candidate_row_at_y(102, 192, 3), Some(0));
        assert_eq!(candidate_row_at_y(177, 192, 3), Some(0));
        assert_eq!(candidate_row_at_y(178, 192, 3), Some(1));
        assert_eq!(candidate_row_at_y(329, 192, 3), Some(2));
        assert_eq!(candidate_row_at_y(330, 192, 3), None);
    }

    #[test]
    fn hit_test_rejects_horizontal_and_vertical_drag_out() {
        let client = RECT {
            left: 0,
            top: 0,
            right: 400,
            bottom: 172,
        };
        assert_eq!(candidate_row_at_point(0, 60, 96, 3, client), Some(0));
        assert_eq!(candidate_row_at_point(399, 100, 96, 3, client), Some(1));
        assert_eq!(candidate_row_at_point(-1, 60, 96, 3, client), None);
        assert_eq!(candidate_row_at_point(400, 60, 96, 3, client), None);
        assert_eq!(candidate_row_at_point(20, -1, 96, 3, client), None);
        assert_eq!(candidate_row_at_point(20, 172, 96, 3, client), None);
    }

    #[test]
    fn mouse_point_keeps_signed_client_coordinates() {
        let packed = ((-3_i32 << 16) | (0xFFFF & -4_i32)) as isize;
        assert_eq!(mouse_point(LPARAM(packed)), (-4, -3));
        assert_eq!(mouse_point(LPARAM((25_i32 << 16 | 17) as isize)), (17, 25));
    }
}
