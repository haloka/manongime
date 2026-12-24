use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use ime_preferences_windows::skins::{CandidateColors, Color, WindowCorner, skin as builtin_skin};
use ime_types::CandidateId;
use windows::Win32::Foundation::{
    COLORREF, CloseHandle, E_ACCESSDENIED, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND,
    ERROR_INVALID_WINDOW_HANDLE, ERROR_SUCCESS, HANDLE, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT,
    POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_CLOAKED, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWCP_ROUNDSMALL, DwmGetWindowAttribute,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateFontW, CreatePen, CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteDC,
    DeleteObject, DrawTextW, EndPaint, FF_DONTCARE, FillRect, GetDC, GetMonitorInfoW,
    GetStockObject, GetTextExtentPoint32W, HDC, HFONT, HGDIOBJ, HMONITOR, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, MonitorFromWindow, NULL_BRUSH,
    NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, Rectangle, ReleaseDC, RoundRect, SRCCOPY,
    SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleHandleExW, GetModuleHandleW, GetProcAddress,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow,
    GetWindowDpiAwarenessContext, LogicalToPhysicalPointForPerMonitorDPI, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, GetCapture, GetFocus, ReleaseCapture, SetCapture,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CS_DROPSHADOW, CreateWindowExW, DefWindowProcW, DestroyWindow, GA_ROOT,
    GWL_EXSTYLE, GWLP_USERDATA, GetAncestor, GetClientRect, GetWindowLongPtrW, GetWindowLongW,
    GetWindowRect, HWND_TOPMOST, IsWindow, MA_NOACTIVATE, RegisterClassW, SW_HIDE, SWP_NOACTIVATE,
    SWP_NOOWNERZORDER, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    UnregisterClassW, WM_CANCELMODE, WM_CAPTURECHANGED, WM_DPICHANGED, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WNDCLASSW,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
#[cfg(test)]
use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
use windows::core::{BOOL, Error, HSTRING, PCWSTR, Result, s, w};

use crate::counter::CandidateWindowCounter;

const CLASS_NAME_PREFIX: &str = "MaNongIme.EmergencyCandidateStrip.v1";
/// Win32 Z-order band for normal desktop applications (`ZBID_DESKTOP`).
///
/// Any host window in a higher band (e.g. Windows Search `SearchHost.exe` band 6,
/// Start Menu `StartMenuExperienceHost.exe` band 6, Quick Settings / Notifications band 4,
/// Touch Keyboard band 3, UIAccess band 2, or restricted immersive overlays) is composited
/// strictly above `MaNongImeHost`'s `ZBID_DESKTOP` candidate window even with `WS_EX_TOPMOST`.
const ZBID_DESKTOP: u32 = 1;

pub(crate) type CandidateFinalizeCallback = Rc<dyn Fn(CandidateId, u64)>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct InprocCandidateRow {
    pub(crate) number: usize,
    pub(crate) candidate_id: CandidateId,
    pub(crate) partial: bool,
    pub(crate) text: String,
    pub(crate) annotation: Option<String>,
    pub(crate) subtitle: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct InprocCandidateView {
    pub(crate) preedit: String,
    pub(crate) rows: Vec<InprocCandidateRow>,
    pub(crate) selected_row: Option<usize>,
    pub(crate) waiting_hint: Option<&'static str>,
    pub(crate) has_prev_page: bool,
    pub(crate) has_next_page: bool,
    pub(crate) revision: u64,
    pub(crate) pending: bool,
    pub(crate) prediction_mode: bool,
}

struct ClassRegistryState {
    leases: usize,
    instance: isize,
    class_name: Option<HSTRING>,
}

static CLASS_REGISTRY: Mutex<ClassRegistryState> = Mutex::new(ClassRegistryState {
    leases: 0,
    instance: 0,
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
            let class_name = HSTRING::from(format!("{CLASS_NAME_PREFIX}.{:X}", instance.0 as usize));
            let class = WNDCLASSW {
                style: CS_DROPSHADOW,
                lpfnWndProc: Some(strip_wnd_proc),
                hInstance: instance,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            // SAFETY: class points to valid static strings and function pointer on this DLL module.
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
                // SAFETY: class_name was registered with this instance when leases dropped to zero.
                let _ = unsafe { UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(instance)) };
            }
            registry.instance = 0;
            registry.class_name = None;
        }
    }
}

fn module_instance() -> Result<HINSTANCE> {
    let mut module = HMODULE::default();
    let address = strip_wnd_proc as *const () as *const u16;
    // SAFETY: address is a function inside this DLL and GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT
    // keeps the module handle borrowed without changing refcount.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address),
            &mut module,
        )?;
    }
    Ok(HINSTANCE(module.0))
}

pub(crate) fn is_empty_anchor(rect: RECT) -> bool {
    rect.left == rect.right && rect.top == rect.bottom
}

fn is_valid_window(hwnd: HWND) -> bool {
    // SAFETY: IsWindow safely validates any HWND value without side effects.
    !hwnd.is_invalid() && unsafe { IsWindow(Some(hwnd)) }.as_bool()
}

fn monitor_effective_dpi(monitor: HMONITOR) -> Option<u32> {
    if monitor.is_invalid() {
        return None;
    }
    let mut dpi_x = 0_u32;
    let mut dpi_y = 0_u32;
    // SAFETY: `monitor` is non-null and output locals are writable.
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_ok()
        && dpi_x > 0
    {
        Some(dpi_x.max(96))
    } else {
        None
    }
}

pub(crate) fn to_physical_anchor_rect(anchor: RECT, host_window: Option<HWND>) -> RECT {
    if is_empty_anchor(anchor) {
        return anchor;
    }
    let Some(hwnd) = host_window.filter(|w| is_valid_window(*w)) else {
        return anchor;
    };
    // Convert against the top-level root HWND so child control bounds do not clip caret rects.
    // SAFETY: hwnd was validated via IsWindow above.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let target = if root.is_invalid() { hwnd } else { root };
    let ctx = unsafe { GetWindowDpiAwarenessContext(target) };
    if unsafe {
        AreDpiAwarenessContextsEqual(ctx, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).as_bool()
            || AreDpiAwarenessContextsEqual(ctx, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE).as_bool()
    } {
        return anchor;
    }
    let mut top_left = POINT {
        x: anchor.left,
        y: anchor.top,
    };
    let mut bottom_right = POINT {
        x: anchor.right,
        y: anchor.bottom,
    };
    // SAFETY: target is a live window and both points are writable stack locals.
    let ok_tl =
        unsafe { LogicalToPhysicalPointForPerMonitorDPI(Some(target), &mut top_left) }.as_bool();
    // SAFETY: target is a live window and both points are writable stack locals.
    let ok_br =
        unsafe { LogicalToPhysicalPointForPerMonitorDPI(Some(target), &mut bottom_right) }
            .as_bool();
    if ok_tl && ok_br && bottom_right.x >= top_left.x && bottom_right.y >= top_left.y {
        RECT {
            left: top_left.x,
            top: top_left.y,
            right: bottom_right.x,
            bottom: bottom_right.y,
        }
    } else {
        let win_dpi = unsafe { GetDpiForWindow(target) }.max(96);
        let mon_dpi = monitor_effective_dpi(unsafe {
            MonitorFromWindow(target, MONITOR_DEFAULTTONEAREST)
        })
        .unwrap_or(win_dpi);
        let mut win_rect = RECT::default();
        if mon_dpi != win_dpi && unsafe { GetWindowRect(target, &mut win_rect) }.is_ok() {
            let scale_rel = |v: i32, origin: i32| -> i32 {
                origin.saturating_add(
                    ((i64::from(v.saturating_sub(origin)) * i64::from(mon_dpi)
                        + i64::from(win_dpi / 2))
                        / i64::from(win_dpi)) as i32,
                )
            };
            RECT {
                left: scale_rel(anchor.left, win_rect.left),
                top: scale_rel(anchor.top, win_rect.top),
                right: scale_rel(anchor.right, win_rect.left),
                bottom: scale_rel(anchor.bottom, win_rect.top),
            }
        } else {
            anchor
        }
    }
}

type GetWindowBandFn = unsafe extern "system" fn(HWND, *mut u32) -> BOOL;

fn resolve_get_window_band() -> Option<GetWindowBandFn> {
    static PROC: OnceLock<Option<GetWindowBandFn>> = OnceLock::new();
    *PROC.get_or_init(|| {
        // SAFETY: user32.dll is permanently mapped in every GUI process hosting a TSF TIP.
        let module = unsafe { GetModuleHandleW(w!("user32.dll")) }.ok()?;
        // SAFETY: GetWindowBand is an exported user32.dll function since Windows 8.
        let proc = unsafe { GetProcAddress(module, s!("GetWindowBand")) }?;
        // SAFETY: user32!GetWindowBand has ABI `BOOL WINAPI GetWindowBand(HWND, PDWORD)`.
        Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, GetWindowBandFn>(proc) })
    })
}

/// Queries the Win32 Z-order band (`ZBID_*`) of `hwnd`, if available.
pub(crate) fn window_z_order_band(hwnd: HWND) -> Option<u32> {
    if !is_valid_window(hwnd) {
        return None;
    }
    let get_band = resolve_get_window_band()?;
    let mut band = 0_u32;
    // SAFETY: hwnd was validated via IsWindow and band is a writable stack local.
    if unsafe { get_band(hwnd, &raw mut band) }.as_bool() {
        Some(band)
    } else {
        None
    }
}

/// Returns whether a Win32 Z-order band cannot be covered by an out-of-process `ZBID_DESKTOP` window.
pub(crate) const fn band_requires_inproc_fallback(band: u32) -> bool {
    band > ZBID_DESKTOP
}

fn current_process_is_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| {
        let mut token = HANDLE::default();
        // SAFETY: OpenProcessToken queries the current pseudo-handle and writes a valid token.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut returned = 0_u32;
        // SAFETY: elevation buffer is writable and sized to TOKEN_ELEVATION.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                u32::try_from(size_of::<TOKEN_ELEVATION>()).unwrap_or(4),
                &mut returned,
            )
        }
        .is_ok();
        // SAFETY: token was opened above.
        let _ = unsafe { CloseHandle(token) };
        ok && elevation.TokenIsElevated != 0
    })
}

fn resolve_target_window(host_window: Option<HWND>) -> Option<(HWND, HWND)> {
    let candidate = host_window
        .filter(|w| is_valid_window(*w))
        .or_else(|| {
            // SAFETY: GetFocus has no pointer inputs and reads this thread's focus window.
            let focused = unsafe { GetFocus() };
            is_valid_window(focused).then_some(focused)
        })
        .or_else(|| {
            // SAFETY: GetActiveWindow has no pointer inputs and reads this thread's active window.
            let active = unsafe { GetActiveWindow() };
            is_valid_window(active).then_some(active)
        })?;
    // SAFETY: candidate was validated via IsWindow above.
    let root = unsafe { GetAncestor(candidate, GA_ROOT) };
    let target = if is_valid_window(root) {
        root
    } else {
        candidate
    };
    Some((candidate, target))
}

/// Returns the reason the TIP must draw its candidate window in-process instead of delegating to
/// `MaNongImeHost`'s out-of-process `ZBID_DESKTOP` hosted window.
pub(crate) fn inproc_candidate_fallback_reason(
    host_window: Option<HWND>,
) -> Option<&'static str> {
    let (candidate, target) = resolve_target_window(host_window)?;
    let band = window_z_order_band(target).or_else(|| {
        (target != candidate)
            .then(|| window_z_order_band(candidate))
            .flatten()
    });
    if band.is_some_and(band_requires_inproc_fallback) {
        return Some("elevated_band");
    }
    if current_process_is_elevated() {
        // SAFETY: target is a live HWND; GWL_EXSTYLE returns extended style flags or 0 on error.
        let ex_style = unsafe { GetWindowLongW(target, GWL_EXSTYLE) } as u32;
        if ex_style & WS_EX_TOPMOST.0 != 0 {
            return Some("elevated_topmost");
        }
    }
    None
}

fn owner_candidates(host_window: Option<HWND>) -> Vec<(&'static str, Option<HWND>)> {
    let mut out = Vec::with_capacity(4);
    let mut push_unique = |label: &'static str, hwnd: HWND| {
        if is_valid_window(hwnd) && !out.iter().any(|(_, existing)| *existing == Some(hwnd)) {
            out.push((label, Some(hwnd)));
        }
    };
    if let Some(host) = host_window.filter(|w| is_valid_window(*w)) {
        // SAFETY: host was validated via IsWindow above.
        let root = unsafe { GetAncestor(host, GA_ROOT) };
        if !root.is_invalid() {
            push_unique("root", root);
        }
        push_unique("host", host);
    }
    // SAFETY: GetFocus has no pointer inputs.
    let focus = unsafe { GetFocus() };
    if !focus.is_invalid() {
        push_unique("focus", focus);
    }
    out.push(("none", None));
    out
}

fn is_retryable_owner_error(error: &Error) -> bool {
    let code = error.code();
    code == E_ACCESSDENIED
        || code == ERROR_ACCESS_DENIED.to_hresult()
        || code == ERROR_INVALID_WINDOW_HANDLE.to_hresult()
}

const fn colorref([red, green, blue]: Color) -> COLORREF {
    COLORREF((red as u32) | ((green as u32) << 8) | ((blue as u32) << 16))
}

fn system_dark() -> bool {
    let mut light = 1_u32;
    let mut bytes = 4_u32;
    // SAFETY: light and bytes are writable locals for a DWORD registry query.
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
        return false;
    }
    light == 0
}

#[derive(Clone, Debug)]
struct StripTheme {
    colors: CandidateColors,
    window_corner: WindowCorner,
    selection_radius: i32,
    selection_inset: i32,
    horizontal: bool,
    font_family: String,
    candidate_font_size: i32,
    preedit_font_size: i32,
    header_height: i32,
    row_height: i32,
    ui_scale: u8,
    high_dpi_ui_scale: u8,
    show_annotations: bool,
    show_classics_subtitle: bool,
}

impl StripTheme {
    fn from_appearance(appearance: &ime_preferences_windows::Appearance, sys_dark: bool) -> Self {
        let dark = match appearance.theme {
            1 => false,
            2 => true,
            _ => sys_dark,
        };
        let skin = builtin_skin(appearance.skin);
        let colors = skin
            .tone(dark)
            .candidate
            .unwrap_or_else(|| builtin_skin(0).tone(dark).candidate.expect("cosmic candidate colors"));
        let font_family = if appearance.font.trim().is_empty() {
            ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY.to_owned()
        } else {
            appearance.font.clone()
        };
        let candidate_font_size = i32::from(appearance.candidate_size).clamp(11, 28);
        let preedit_font_size = i32::from(appearance.preedit_size).clamp(11, 26);
        let header_height = i32::from(appearance.header_height)
            .clamp(24, 64)
            .max(preedit_font_size.saturating_add(12));
        let row_height = i32::from(appearance.row_height)
            .clamp(24, 64)
            .max(candidate_font_size.saturating_add(12));
        Self {
            colors,
            window_corner: skin.shape.window,
            selection_radius: i32::from(skin.shape.selection_radius),
            selection_inset: i32::from(skin.shape.selection_inset),
            horizontal: appearance.orientation == 1,
            font_family,
            candidate_font_size,
            preedit_font_size,
            header_height,
            row_height,
            ui_scale: appearance.ui_scale,
            high_dpi_ui_scale: appearance.high_dpi_ui_scale,
            // Match ime-ui-shared CandidateSkinSpec::apply_preferences:
            // engine diagnostic annotations are only visible when diagnostics mode is also enabled.
            show_annotations: appearance.annotations && appearance.diagnostics,
            show_classics_subtitle: appearance.classics_subtitle,
        }
    }

    fn current() -> Self {
        let sys_dark = system_dark();
        if ime_preferences_windows::active() {
            let cfg = ime_preferences_windows::current();
            Self::from_appearance(&cfg.preferences.appearance, sys_dark)
        } else {
            Self::from_appearance(&ime_preferences_windows::Appearance::default(), sys_dark)
        }
    }

    fn effective_dpi(&self, dpi: u32) -> u32 {
        let pct = if dpi >= ime_preferences_windows::HIGH_DPI_THRESHOLD
            && self.high_dpi_ui_scale != 0
        {
            self.high_dpi_ui_scale.clamp(
                ime_preferences_windows::UI_SCALE_MIN,
                ime_preferences_windows::UI_SCALE_MAX,
            )
        } else {
            self.ui_scale.clamp(
                ime_preferences_windows::UI_SCALE_MIN,
                ime_preferences_windows::UI_SCALE_MAX,
            )
        };
        ((dpi.max(1) * u32::from(pct) + 50) / 100).max(48)
    }
}

#[derive(Clone, Debug)]
struct HitSlot {
    rect: RECT,
    candidate_id: CandidateId,
    revision: u64,
    index: usize,
    number_rect: RECT,
    text_rect: RECT,
    detail_rect: Option<RECT>,
    detail_text: Option<String>,
}

#[derive(Clone, Debug, Default)]
struct StripLayout {
    width: i32,
    height: i32,
    padding: i32,
    header_height: i32,
    header_rect: RECT,
    separator_y: Option<i32>,
    slots: Vec<HitSlot>,
    page_text: String,
    header_subtitle: Option<String>,
}

struct StripState {
    view: InprocCandidateView,
    theme: StripTheme,
    layout: StripLayout,
    dpi: u32,
    destroyed: bool,
    pressed: Option<(CandidateId, u64)>,
    on_finalize: Option<CandidateFinalizeCallback>,
}

impl StripState {
    fn new(on_finalize: Option<CandidateFinalizeCallback>) -> Self {
        Self {
            view: InprocCandidateView::default(),
            theme: StripTheme::current(),
            layout: StripLayout::default(),
            dpi: 96,
            destroyed: false,
            pressed: None,
            on_finalize,
        }
    }

    fn hit_test(&self, x: i32, y: i32) -> Option<(CandidateId, u64)> {
        if self.view.pending {
            return None;
        }
        self.layout.slots.iter().find_map(|slot| {
            let inside = x >= slot.rect.left
                && x < slot.rect.right
                && y >= slot.rect.top
                && y < slot.rect.bottom;
            inside.then_some((slot.candidate_id, slot.revision))
        })
    }
}

fn scale_px(logical: i32, dpi: u32) -> i32 {
    let scaled = i64::from(logical)
        .saturating_mul(i64::from(dpi.max(48)))
        .saturating_add(48)
        / 96;
    i32::try_from(scaled).unwrap_or(i32::MAX)
}

fn create_ui_font(face: &str, logical_pt: i32, dpi: u32, weight: i32) -> HFONT {
    let height = -scale_px(logical_pt, dpi).max(10);
    let face_wide = HSTRING::from(face);
    // SAFETY: face_wide is a valid null-terminated UTF-16 string.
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
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
            PCWSTR(face_wide.as_ptr()),
        )
    }
}

fn measure_text_width(hdc: HDC, font: HFONT, text: &str, fallback_pt: i32, dpi: u32) -> i32 {
    if text.is_empty() {
        return 0;
    }
    if !hdc.is_invalid() && !font.is_invalid() {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        // SAFETY: hdc and font are valid GDI handles; old font is restored before returning.
        let old = unsafe { SelectObject(hdc, HGDIOBJ(font.0)) };
        let ok = unsafe { GetTextExtentPoint32W(hdc, &wide, &mut size) }.as_bool();
        unsafe { SelectObject(hdc, old) };
        if ok && size.cx > 0 {
            return size.cx;
        }
    }
    let char_px = scale_px(fallback_pt, dpi).max(10);
    text.chars().fold(0_i32, |acc, ch| {
        let w = if ch.is_ascii() {
            (char_px * 3 + 2) / 5
        } else {
            char_px
        };
        acc.saturating_add(w.max(1))
    })
}

const PARTIAL_SUFFIX: &str = "…";

fn active_classics_subtitle_row(
    view: &InprocCandidateView,
    theme: &StripTheme,
) -> Option<(usize, String)> {
    if !theme.show_classics_subtitle {
        return None;
    }
    let idx = if view.prediction_mode {
        Some(0)
    } else {
        view.selected_row
    }?;
    let sub = view
        .rows
        .get(idx)
        .and_then(|row| row.subtitle.as_deref())
        .map(str::trim)
        .filter(|sub| !sub.is_empty())?;
    Some((idx, sub.to_owned()))
}

fn row_diagnostic_annotation(row: &InprocCandidateRow, theme: &StripTheme) -> Option<String> {
    if !theme.show_annotations {
        return None;
    }
    row.annotation
        .as_deref()
        .map(str::trim)
        .filter(|ann| !ann.is_empty())
        .map(str::to_owned)
}

fn compute_layout(
    view: &InprocCandidateView,
    theme: &StripTheme,
    window_dpi: u32,
    max_width_px: i32,
) -> StripLayout {
    let eff_dpi = theme.effective_dpi(window_dpi);
    let padding = scale_px(6, eff_dpi);
    let inset = scale_px(theme.selection_inset.max(4), eff_dpi);
    let detail_pt = theme.candidate_font_size.saturating_sub(3).max(10);
    let preedit_pt = if theme.horizontal {
        theme
            .preedit_font_size
            .min(theme.candidate_font_size)
            .max(11)
    } else {
        theme.preedit_font_size
    };

    // SAFETY: GetDC(None) returns a screen DC for measurement and is paired with ReleaseDC below.
    let screen_dc = unsafe { GetDC(None) };
    let cand_font = create_ui_font(&theme.font_family, theme.candidate_font_size, eff_dpi, 400);
    let preedit_font = create_ui_font(&theme.font_family, preedit_pt, eff_dpi, 500);
    let detail_font = create_ui_font(&theme.font_family, detail_pt, eff_dpi, 400);

    // Match HostedCandidateWindow: vertical mode never puts pager arrows in the header;
    // horizontal mode shows a compact pager on the right of the candidate strip.
    let page_text = if theme.horizontal && (view.has_prev_page || view.has_next_page) {
        match (view.has_prev_page, view.has_next_page) {
            (true, true) => "‹ ›".to_owned(),
            (true, false) => "‹".to_owned(),
            (false, true) => "›".to_owned(),
            (false, false) => String::new(),
        }
    } else {
        String::new()
    };
    let active_subtitle = active_classics_subtitle_row(view, theme);
    let show_header =
        !view.preedit.is_empty() || view.waiting_hint.is_some() || view.rows.is_empty();
    let header_height = if show_header {
        let base_h = if theme.horizontal {
            theme.header_height.min(34)
        } else {
            theme.header_height
        };
        scale_px(base_h, eff_dpi).max(scale_px(preedit_pt + 10, eff_dpi))
    } else {
        0
    };
    let row_height = scale_px(theme.row_height, eff_dpi)
        .max(scale_px(theme.candidate_font_size + 10, eff_dpi));
    let header_left_pad = scale_px(14, eff_dpi);
    let preedit_w = measure_text_width(screen_dc, preedit_font, &view.preedit, preedit_pt, eff_dpi);
    let hint_w = view
        .waiting_hint
        .map_or(0, |h| measure_text_width(screen_dc, detail_font, h, detail_pt, eff_dpi));
    let page_w = measure_text_width(screen_dc, detail_font, &page_text, detail_pt, eff_dpi);
    let mut header_needed = header_left_pad
        .saturating_mul(2)
        .saturating_add(preedit_w);
    if hint_w > 0 {
        header_needed = header_needed
            .saturating_add(scale_px(12, eff_dpi))
            .saturating_add(hint_w);
    }

    let layout = if theme.horizontal {
        let pill_pad_x = scale_px(9, eff_dpi);
        let pill_gap = scale_px(4, eff_dpi);
        let num_text_gap = scale_px(5, eff_dpi);
        let accent_pad = scale_px(5, eff_dpi);
        let mut cursor_x = inset;
        let row_top = padding.saturating_add(header_height);
        let mut raw_slots = Vec::with_capacity(view.rows.len());
        for (idx, row) in view.rows.iter().enumerate() {
            let num_str = row.number.to_string();
            let num_w = if view.prediction_mode {
                0
            } else {
                measure_text_width(screen_dc, detail_font, &num_str, detail_pt, eff_dpi)
            };
            let display_text = if row.partial {
                format!("{}{PARTIAL_SUFFIX}", row.text)
            } else {
                row.text.clone()
            };
            let text_w = measure_text_width(
                screen_dc,
                cand_font,
                &display_text,
                theme.candidate_font_size,
                eff_dpi,
            );
            let left = cursor_x;
            let num_left = left.saturating_add(pill_pad_x).saturating_add(accent_pad);
            let text_left = if view.prediction_mode {
                left.saturating_add(pill_pad_x)
            } else {
                num_left.saturating_add(num_w).saturating_add(num_text_gap)
            };
            let text_right = text_left.saturating_add(text_w);
            let right = text_right.saturating_add(pill_pad_x);
            raw_slots.push(HitSlot {
                rect: RECT {
                    left,
                    top: row_top,
                    right,
                    bottom: row_top.saturating_add(row_height),
                },
                candidate_id: row.candidate_id,
                revision: view.revision,
                index: idx,
                number_rect: RECT {
                    left: num_left,
                    top: row_top,
                    right: num_left.saturating_add(num_w),
                    bottom: row_top.saturating_add(row_height),
                },
                text_rect: RECT {
                    left: text_left,
                    top: row_top,
                    right: text_right,
                    bottom: row_top.saturating_add(row_height),
                },
                detail_rect: None,
                detail_text: None,
            });
            cursor_x = right.saturating_add(pill_gap);
        }
        let pager_reserve = if page_w > 0 {
            scale_px(10, eff_dpi).saturating_add(page_w)
        } else {
            0
        };
        let strip_needed = if raw_slots.is_empty() {
            0
        } else {
            cursor_x
                .saturating_sub(pill_gap)
                .saturating_add(pager_reserve)
                .saturating_add(inset)
        };
        let max_w = max_width_px.min(scale_px(780, eff_dpi)).max(scale_px(180, eff_dpi));
        let min_w = scale_px(200, eff_dpi).min(max_w);
        let width = header_needed.max(strip_needed).clamp(min_w, max_w);
        let rows_h = if raw_slots.is_empty() { 0 } else { row_height };
        let height = padding
            .saturating_mul(2)
            .saturating_add(header_height)
            .saturating_add(rows_h)
            .max(scale_px(36, eff_dpi));
        let clamp_right = width.saturating_sub(inset).saturating_sub(pager_reserve);
        let slots = raw_slots
            .into_iter()
            .filter_map(|mut slot| {
                if slot.rect.left >= clamp_right {
                    return None;
                }
                slot.rect.right = slot.rect.right.min(clamp_right);
                slot.text_rect.right = slot.text_rect.right.min(slot.rect.right);
                Some(slot)
            })
            .collect();
        StripLayout {
            width,
            height,
            padding,
            header_height,
            header_rect: RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: padding.saturating_add(header_height),
            },
            separator_y: (show_header && rows_h > 0)
                .then_some(padding.saturating_add(header_height)),
            slots,
            page_text,
            header_subtitle: active_subtitle.map(|(_, s)| s),
        }
    } else {
        let num_col_left = inset.saturating_add(scale_px(10, eff_dpi));
        let num_col_w = scale_px(16, eff_dpi);
        let text_left = if view.prediction_mode {
            scale_px(16, eff_dpi)
        } else {
            num_col_left
                .saturating_add(num_col_w)
                .saturating_add(scale_px(8, eff_dpi))
        };
        let right_pad = inset.saturating_add(scale_px(12, eff_dpi));
        let detail_gap = scale_px(10, eff_dpi);
        let mut max_row_needed = 0_i32;
        let mut row_annotations: Vec<(Option<String>, i32, i32)> =
            Vec::with_capacity(view.rows.len());
        for row in &view.rows {
            let display_text = if row.partial {
                format!("{}{PARTIAL_SUFFIX}", row.text)
            } else {
                row.text.clone()
            };
            let text_w = measure_text_width(
                screen_dc,
                cand_font,
                &display_text,
                theme.candidate_font_size,
                eff_dpi,
            );
            let ann_text = row_diagnostic_annotation(row, theme);
            let ann_w = ann_text.as_deref().map_or(0, |a| {
                measure_text_width(screen_dc, detail_font, a, detail_pt, eff_dpi)
                    .min(scale_px(160, eff_dpi))
            });
            let needed = text_left
                .saturating_add(text_w)
                .saturating_add(if ann_w > 0 {
                    detail_gap.saturating_add(ann_w)
                } else {
                    0
                })
                .saturating_add(right_pad);
            max_row_needed = max_row_needed.max(needed);
            row_annotations.push((ann_text, ann_w, text_w));
        }
        let max_w = max_width_px.min(scale_px(480, eff_dpi)).max(scale_px(180, eff_dpi));
        let min_w = scale_px(240, eff_dpi).min(max_w);
        let width = header_needed.max(max_row_needed).clamp(min_w, max_w);
        let rows_start_y = padding
            .saturating_add(header_height)
            .saturating_add(if show_header && !view.rows.is_empty() {
                scale_px(4, eff_dpi)
            } else {
                0
            });
        let mut slots = Vec::with_capacity(view.rows.len());
        for (idx, (row, (ann_text, ann_w, text_w))) in
            view.rows.iter().zip(row_annotations.into_iter()).enumerate()
        {
            let top = rows_start_y.saturating_add(row_height.saturating_mul(idx as i32));
            let bottom = top.saturating_add(row_height);
            let content_right = width.saturating_sub(right_pad);
            let (text_right, detail_rect, final_detail) = if ann_w > 0 {
                let d_left = content_right.saturating_sub(ann_w);
                if d_left > text_left.saturating_add(scale_px(48, eff_dpi)) {
                    (
                        d_left.saturating_sub(detail_gap),
                        Some(RECT {
                            left: d_left,
                            top,
                            right: content_right,
                            bottom,
                        }),
                        ann_text,
                    )
                } else {
                    (content_right, None, None)
                }
            } else if let Some((_, ref sub_text)) = active_subtitle
                && active_subtitle.as_ref().is_some_and(|(sub_idx, _)| *sub_idx == idx)
            {
                // Zero-increment inline classics attribution in the selected row's right whitespace,
                // matching HostedCandidateWindow.
                let sub_left = text_left
                    .saturating_add(text_w)
                    .saturating_add(scale_px(12, eff_dpi));
                let avail = content_right.saturating_sub(sub_left);
                let sub_w =
                    measure_text_width(screen_dc, detail_font, sub_text, detail_pt, eff_dpi);
                let min_needed = sub_w.min(scale_px(44, eff_dpi));
                if avail >= min_needed && avail > 0 {
                    (
                        sub_left.saturating_sub(scale_px(10, eff_dpi)),
                        Some(RECT {
                            left: sub_left,
                            top,
                            right: content_right,
                            bottom,
                        }),
                        Some(sub_text.clone()),
                    )
                } else {
                    (content_right, None, None)
                }
            } else {
                (content_right, None, None)
            };
            slots.push(HitSlot {
                rect: RECT {
                    left: inset,
                    top,
                    right: width.saturating_sub(inset),
                    bottom,
                },
                candidate_id: row.candidate_id,
                revision: view.revision,
                index: idx,
                number_rect: RECT {
                    left: num_col_left,
                    top,
                    right: num_col_left.saturating_add(num_col_w),
                    bottom,
                },
                text_rect: RECT {
                    left: text_left,
                    top,
                    right: text_right.max(text_left),
                    bottom,
                },
                detail_rect,
                detail_text: final_detail,
            });
        }
        let rows_h = row_height.saturating_mul(view.rows.len() as i32);
        let height = rows_start_y
            .saturating_add(rows_h)
            .saturating_add(padding)
            .max(scale_px(36, eff_dpi));
        StripLayout {
            width,
            height,
            padding,
            header_height,
            header_rect: RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: padding.saturating_add(header_height),
            },
            separator_y: (show_header && !view.rows.is_empty())
                .then_some(padding.saturating_add(header_height)),
            slots,
            page_text,
            header_subtitle: None,
        }
    };

    // SAFETY: all fonts were created above and screen_dc came from GetDC(None).
    unsafe {
        if !cand_font.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(cand_font.0));
        }
        if !preedit_font.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(preedit_font.0));
        }
        if !detail_font.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(detail_font.0));
        }
        if !screen_dc.is_invalid() {
            let _ = ReleaseDC(None, screen_dc);
        }
    }
    layout
}

fn apply_dwm_chrome(hwnd: HWND, theme: &StripTheme) {
    let pref = match theme.window_corner {
        WindowCorner::Round => DWMWCP_ROUND,
        WindowCorner::RoundSmall => DWMWCP_ROUNDSMALL,
        WindowCorner::Square => DWMWCP_DONOTROUND,
    };
    // SAFETY: DwmSetWindowAttribute safely ignores unsupported attributes on older OS builds.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const pref).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        )
    };
    let border = colorref(theme.colors.border);
    // SAFETY: border is a valid COLORREF stack value for DWMWA_BORDER_COLOR.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            (&raw const border).cast(),
            size_of::<COLORREF>() as u32,
        )
    };
}

fn query_window_cloaked(hwnd: HWND) -> Option<u32> {
    let mut cloaked = 0_u32;
    // SAFETY: cloaked is a writable u32 stack local for DWMWA_CLOAKED.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        )
    }
    .ok()
    .map(|()| cloaked)
}

pub(crate) struct EmergencyCandidateStrip {
    hwnd: HWND,
    state: Box<RefCell<StripState>>,
    _counter: CandidateWindowCounter,
    _class_lease: WindowClassLease,
    source_host_hwnd: Option<HWND>,
    owner_hwnd: Option<HWND>,
    owner_choice: &'static str,
    applied_chrome: Option<(WindowCorner, Color)>,
    shown: bool,
    requested_visible: bool,
    anchor: Option<RECT>,
    cloak_checked: bool,
}

impl EmergencyCandidateStrip {
    #[cfg(test)]
    pub(crate) fn create() -> Result<Self> {
        Self::create_for_host(None, None)
    }

    pub(crate) fn create_for_host(
        host_window: Option<HWND>,
        on_finalize: Option<CandidateFinalizeCallback>,
    ) -> Result<Self> {
        let class_lease = WindowClassLease::acquire()?;
        let module = module_instance()?;
        let state = Box::new(RefCell::new(StripState::new(on_finalize)));
        let state_ptr = (&*state as *const RefCell<StripState>).cast::<c_void>();

        let candidates = owner_candidates(host_window);
        let mut refused = 0_u32;
        let mut created: Option<(HWND, Option<HWND>, &'static str)> = None;
        let mut last_error: Option<Error> = None;

        for (choice, owner) in candidates {
            // SAFETY: non-activating topmost tool popup; lpParam passes live StripState ptr.
            match unsafe {
                CreateWindowExW(
                    WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                    class_lease.class_name(),
                    PCWSTR::null(),
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    owner,
                    None,
                    Some(module),
                    Some(state_ptr),
                )
            } {
                Ok(hwnd) => {
                    created = Some((hwnd, owner, choice));
                    break;
                }
                Err(error) if is_retryable_owner_error(&error) => {
                    refused = refused.saturating_add(1);
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        let Some((hwnd, owner_hwnd, owner_choice)) = created else {
            return Err(last_error.unwrap_or_else(Error::from_thread));
        };
        if refused > 0 {
            crate::diag_log::log_throttled(
                "inproc_owner_fallback",
                Duration::from_secs(10),
                crate::diag_log::Level::Info,
                "ui_route",
                "candidate_window_owner",
                &format!("choice={owner_choice} refused={refused}"),
            );
        }

        let (corner, border) = {
            let st = state.borrow();
            apply_dwm_chrome(hwnd, &st.theme);
            (st.theme.window_corner, st.theme.colors.border)
        };

        Ok(Self {
            hwnd,
            state,
            _counter: CandidateWindowCounter::new(),
            _class_lease: class_lease,
            source_host_hwnd: host_window,
            owner_hwnd,
            owner_choice,
            applied_chrome: Some((corner, border)),
            shown: false,
            requested_visible: true,
            anchor: None,
            cloak_checked: false,
        })
    }

    pub(crate) fn matches_host_window(&self, host_window: Option<HWND>) -> bool {
        if self.source_host_hwnd != host_window {
            return false;
        }
        if let Some(owner) = self.owner_hwnd
            && !is_valid_window(owner)
        {
            return false;
        }
        is_valid_window(self.hwnd)
    }

    pub(crate) fn sync(&mut self, view: InprocCandidateView, visible: bool, anchor: RECT) {
        let chrome = {
            let mut st = self.state.borrow_mut();
            st.theme = StripTheme::current();
            if view.pending || st.view.revision != view.revision {
                st.pressed = None;
            }
            st.view = view;
            (st.theme.window_corner, st.theme.colors.border)
        };
        if self.applied_chrome != Some(chrome) {
            apply_dwm_chrome(self.hwnd, &self.state.borrow().theme);
            self.applied_chrome = Some(chrome);
        }
        self.requested_visible = visible;
        if !visible || is_empty_anchor(anchor) {
            if is_empty_anchor(anchor) {
                self.anchor = None;
            } else {
                self.anchor = Some(anchor);
            }
            self.hide();
            return;
        }
        self.anchor = Some(anchor);
        self.place_and_show(anchor);
        // SAFETY: hwnd is owned by this strip; null rect invalidates the full client area.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    #[cfg(test)]
    pub(crate) fn update(
        &mut self,
        preedit: &str,
        rows: &[(usize, String)],
        selected_row: Option<usize>,
        waiting_hint: Option<&'static str>,
    ) {
        let view = InprocCandidateView {
            preedit: preedit.to_owned(),
            rows: rows
                .iter()
                .map(|(num, text)| InprocCandidateRow {
                    number: *num,
                    candidate_id: CandidateId(*num as u64),
                    partial: false,
                    text: text.clone(),
                    annotation: None,
                    subtitle: None,
                })
                .collect(),
            selected_row,
            waiting_hint,
            has_prev_page: false,
            has_next_page: false,
            revision: 1,
            pending: false,
            prediction_mode: false,
        };
        let chrome = {
            let mut st = self.state.borrow_mut();
            st.theme = StripTheme::current();
            st.view = view;
            (st.theme.window_corner, st.theme.colors.border)
        };
        if self.applied_chrome != Some(chrome) {
            apply_dwm_chrome(self.hwnd, &self.state.borrow().theme);
            self.applied_chrome = Some(chrome);
        }
        if self.shown
            && let Some(anchor) = self.anchor
        {
            self.place_and_show(anchor);
        }
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    #[cfg(test)]
    pub(crate) fn position(&mut self, anchor: RECT) {
        if is_empty_anchor(anchor) {
            self.anchor = None;
            self.hide();
            return;
        }
        self.anchor = Some(anchor);
        if self.requested_visible {
            self.place_and_show(anchor);
        } else {
            self.hide();
        }
    }

    fn place_and_show(&mut self, anchor: RECT) {
        let pt = POINT {
            x: anchor.left,
            y: anchor.bottom,
        };
        // SAFETY: pt is a stack local POINT and MONITOR_DEFAULTTONEAREST always returns a monitor.
        let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let mut info = MONITORINFO {
            cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
            ..Default::default()
        };
        let work = if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            info.rcWork
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        };
        // SAFETY: hwnd is a valid top-level popup window owned by this strip.
        let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96);
        let max_width_px = work.right.saturating_sub(work.left).saturating_sub(16).max(180);
        let (width, height, gap) = {
            let mut st = self.state.borrow_mut();
            st.dpi = dpi;
            let layout = compute_layout(&st.view, &st.theme, dpi, max_width_px);
            let width = layout.width;
            let height = layout.height;
            let gap = scale_px(6, st.theme.effective_dpi(dpi));
            st.layout = layout;
            (width, height, gap)
        };

        let mut x = anchor.left;
        if x + width > work.right {
            x = work.right - width;
        }
        if x < work.left {
            x = work.left;
        }
        let mut y = anchor.bottom + gap;
        if y + height > work.bottom && anchor.top - gap - height >= work.top {
            y = anchor.top - gap - height;
        }
        if y + height > work.bottom {
            y = work.bottom - height;
        }
        if y < work.top {
            y = work.top;
        }

        let desired_rect = RECT {
            left: x,
            top: y,
            right: x.saturating_add(width),
            bottom: y.saturating_add(height),
        };
        let mut current_rect = RECT::default();
        let geometry_unchanged = self.shown
            && unsafe { GetWindowRect(self.hwnd, &mut current_rect) }.is_ok()
            && current_rect == desired_rect;
        if !geometry_unchanged {
            // SAFETY: hwnd is owned by this strip; SWP_NOACTIVATE + SWP_NOOWNERZORDER keeps focus
            // and owner band ordering intact (critical for SearchHost / StartMenu).
            let _ = unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    width,
                    height,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_SHOWWINDOW,
                )
            };
        }
        self.shown = true;
        if !self.cloak_checked {
            self.cloak_checked = true;
            if let Some(cloaked) = query_window_cloaked(self.hwnd)
                && cloaked != 0
            {
                let band = window_z_order_band(self.hwnd).unwrap_or(0);
                crate::diag_log::log_throttled(
                    "inproc_candidate_cloaked",
                    Duration::from_secs(10),
                    crate::diag_log::Level::Warn,
                    "ui_route",
                    "candidate_window_cloaked",
                    &format!("value={cloaked} band={band} owner_choice={}", self.owner_choice),
                );
            }
        }
    }

    pub(crate) fn hide(&mut self) {
        self.state.borrow_mut().pressed = None;
        // SAFETY: only releases capture if this window owns it.
        if unsafe { GetCapture() } == self.hwnd {
            let _ = unsafe { ReleaseCapture() };
        }
        if self.shown {
            // SAFETY: hwnd is valid and owned by this strip.
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            self.shown = false;
        }
    }

    pub(crate) const fn is_shown(&self) -> bool {
        self.shown
    }
}

impl Drop for EmergencyCandidateStrip {
    fn drop(&mut self) {
        if !self.state.borrow().destroyed {
            if unsafe { GetCapture() } == self.hwnd {
                let _ = unsafe { ReleaseCapture() };
            }
            // SAFETY: clears StripState back-pointer before destroying hwnd.
            let _ = unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0) };
            // SAFETY: self.hwnd is uniquely owned by this EmergencyCandidateStrip.
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

fn paint_strip(hwnd: HWND, state: &StripState) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: paired with EndPaint below for this WM_PAINT dispatch.
    let hdc: HDC = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_invalid() {
        return;
    }
    let mut rect = RECT::default();
    // SAFETY: rect is a writable local RECT and hwnd is valid.
    let _ = unsafe { GetClientRect(hwnd, &mut rect) };
    let width = rect.right.saturating_sub(rect.left);
    let height = rect.bottom.saturating_sub(rect.top);
    if width <= 0 || height <= 0 {
        let _ = unsafe { EndPaint(hwnd, &ps) };
        return;
    }

    // Double-buffer into an offscreen bitmap to eliminate typing flicker.
    // SAFETY: every allocated DC/bitmap is restored and deleted before EndPaint.
    unsafe {
        let mem_dc = CreateCompatibleDC(Some(hdc));
        let mem_bmp = if !mem_dc.is_invalid() {
            CreateCompatibleBitmap(hdc, width, height)
        } else {
            windows::Win32::Graphics::Gdi::HBITMAP::default()
        };
        let (target_dc, old_bmp) = if !mem_dc.is_invalid() && !mem_bmp.is_invalid() {
            let prev = SelectObject(mem_dc, HGDIOBJ(mem_bmp.0));
            (mem_dc, Some(prev))
        } else {
            (hdc, None)
        };

        paint_strip_contents(target_dc, rect, state);

        if let Some(prev) = old_bmp {
            let _ = BitBlt(hdc, 0, 0, width, height, Some(mem_dc), 0, 0, SRCCOPY);
            SelectObject(mem_dc, prev);
        }
        if !mem_bmp.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(mem_bmp.0));
        }
        if !mem_dc.is_invalid() {
            let _ = DeleteDC(mem_dc);
        }
        let _ = EndPaint(hwnd, &ps);
    }
}

fn draw_single_line(hdc: HDC, text: &str, mut rect: RECT, color: Color, align_right: bool) {
    if text.is_empty() || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let align = if align_right { DT_RIGHT } else { DT_LEFT };
    // SAFETY: hdc is a live paint DC, wide is valid UTF-16, and rect is writable.
    unsafe {
        SetTextColor(hdc, colorref(color));
        DrawTextW(
            hdc,
            &mut wide,
            &mut rect,
            align | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
    }
}

fn paint_strip_contents(hdc: HDC, rect: RECT, state: &StripState) {
    let colors = state.theme.colors;
    let eff_dpi = state.theme.effective_dpi(state.dpi.max(96));
    let detail_pt = state.theme.candidate_font_size.saturating_sub(3).max(10);
    let preedit_pt = if state.theme.horizontal {
        state
            .theme
            .preedit_font_size
            .min(state.theme.candidate_font_size)
            .max(11)
    } else {
        state.theme.preedit_font_size
    };

    let cand_font = create_ui_font(
        &state.theme.font_family,
        state.theme.candidate_font_size,
        eff_dpi,
        400,
    );
    let cand_font_bold = create_ui_font(
        &state.theme.font_family,
        state.theme.candidate_font_size,
        eff_dpi,
        600,
    );
    let preedit_font = create_ui_font(&state.theme.font_family, preedit_pt, eff_dpi, 500);
    let detail_font = create_ui_font(&state.theme.font_family, detail_pt, eff_dpi, 400);

    // SAFETY: all created GDI objects are deselected and deleted before returning.
    unsafe {
        SetBkMode(hdc, TRANSPARENT);
        let surface_brush = CreateSolidBrush(colorref(colors.surface));
        FillRect(hdc, &rect, surface_brush);

        if state.layout.header_height > 0 {
            let header_brush = CreateSolidBrush(colorref(colors.header_top));
            FillRect(hdc, &state.layout.header_rect, header_brush);
            let _ = DeleteObject(HGDIOBJ(header_brush.0));

            let pad_x = scale_px(14, eff_dpi);
            let mut right_bound = rect.right.saturating_sub(pad_x);
            let header_top = state.layout.padding;
            let header_bottom = state.layout.padding.saturating_add(state.layout.header_height);

            if let Some(hint) = state.view.waiting_hint {
                let old = SelectObject(hdc, HGDIOBJ(detail_font.0));
                let hw = measure_text_width(hdc, detail_font, hint, detail_pt, eff_dpi)
                    .saturating_add(scale_px(4, eff_dpi));
                let hint_rect = RECT {
                    left: right_bound
                        .saturating_sub(hw)
                        .max(rect.left.saturating_add(pad_x)),
                    top: header_top,
                    right: right_bound,
                    bottom: header_bottom,
                };
                draw_single_line(hdc, hint, hint_rect, colors.muted, true);
                SelectObject(hdc, old);
                right_bound = hint_rect.left.saturating_sub(scale_px(8, eff_dpi));
            } else if state.theme.horizontal
                && let Some(sub) = state.layout.header_subtitle.as_deref()
            {
                let old = SelectObject(hdc, HGDIOBJ(preedit_font.0));
                let pw = measure_text_width(hdc, preedit_font, &state.view.preedit, preedit_pt, eff_dpi);
                SelectObject(hdc, old);
                let sub_left = rect
                    .left
                    .saturating_add(pad_x)
                    .saturating_add(pw)
                    .saturating_add(scale_px(14, eff_dpi));
                let avail = right_bound.saturating_sub(sub_left);
                let old = SelectObject(hdc, HGDIOBJ(detail_font.0));
                let sw = measure_text_width(hdc, detail_font, sub, detail_pt, eff_dpi);
                let min_needed = sw.min(scale_px(44, eff_dpi));
                if avail >= min_needed && avail > 0 {
                    draw_single_line(
                        hdc,
                        sub,
                        RECT {
                            left: sub_left,
                            top: header_top,
                            right: right_bound,
                            bottom: header_bottom,
                        },
                        colors.muted,
                        true,
                    );
                    right_bound = sub_left.saturating_sub(scale_px(8, eff_dpi));
                }
                SelectObject(hdc, old);
            }

            let preedit_rect = RECT {
                left: rect.left.saturating_add(pad_x),
                top: header_top,
                right: right_bound.max(rect.left.saturating_add(pad_x)),
                bottom: header_bottom,
            };
            let header_color = if state.view.prediction_mode {
                colors.muted
            } else {
                colors.preedit
            };
            let old = SelectObject(hdc, HGDIOBJ(preedit_font.0));
            draw_single_line(hdc, &state.view.preedit, preedit_rect, header_color, false);
            SelectObject(hdc, old);
        }

        if let Some(sep_y) = state.layout.separator_y {
            let sep_brush = CreateSolidBrush(colorref(colors.separator));
            let sep_rect = RECT {
                left: rect.left.saturating_add(1),
                top: sep_y,
                right: rect.right.saturating_sub(1),
                bottom: sep_y.saturating_add(1),
            };
            FillRect(hdc, &sep_rect, sep_brush);
            let _ = DeleteObject(HGDIOBJ(sep_brush.0));
        }

        let sel_brush = CreateSolidBrush(colorref(colors.selected));
        let indicator_brush = CreateSolidBrush(colorref(colors.selection_indicator));
        let row_sep_brush = colors.row_separator.map(|c| CreateSolidBrush(colorref(c)));
        let sel_radius = scale_px(state.theme.selection_radius, eff_dpi).saturating_mul(2);
        let null_pen = GetStockObject(NULL_PEN);

        for (slot_pos, slot) in state.layout.slots.iter().enumerate() {
            let Some(row) = state.view.rows.get(slot.index) else {
                continue;
            };
            let is_selected =
                !state.view.prediction_mode && state.view.selected_row == Some(slot.index);

            if !state.theme.horizontal
                && slot_pos > 0
                && !is_selected
                && (state.view.prediction_mode
                    || state.view.selected_row != Some(slot.index.saturating_sub(1)))
                && let Some(sep) = row_sep_brush
            {
                let sep_rect = RECT {
                    left: slot.rect.left.saturating_add(scale_px(8, eff_dpi)),
                    top: slot.rect.top,
                    right: slot.rect.right.saturating_sub(scale_px(8, eff_dpi)),
                    bottom: slot.rect.top.saturating_add(1),
                };
                FillRect(hdc, &sep_rect, sep);
            }

            if is_selected {
                let old_pen = SelectObject(hdc, null_pen);
                let old_brush = SelectObject(hdc, HGDIOBJ(sel_brush.0));
                if sel_radius > 0 {
                    let _ = RoundRect(
                        hdc,
                        slot.rect.left,
                        slot.rect.top,
                        slot.rect.right.saturating_add(1),
                        slot.rect.bottom.saturating_add(1),
                        sel_radius,
                        sel_radius,
                    );
                } else {
                    FillRect(hdc, &slot.rect, sel_brush);
                }
                SelectObject(hdc, old_brush);
                SelectObject(hdc, old_pen);

                let bar_w = scale_px(3, eff_dpi).max(2);
                let row_h = slot.rect.bottom.saturating_sub(slot.rect.top);
                let bar_h = scale_px(16, eff_dpi).min(row_h.saturating_sub(6)).max(8);
                let bar_top = slot.rect.top.saturating_add((row_h.saturating_sub(bar_h)) / 2);
                let bar_left = slot.rect.left.saturating_add(scale_px(4, eff_dpi));
                let bar_rect = RECT {
                    left: bar_left,
                    top: bar_top,
                    right: bar_left.saturating_add(bar_w),
                    bottom: bar_top.saturating_add(bar_h),
                };
                FillRect(hdc, &bar_rect, indicator_brush);
            }

            if !state.view.prediction_mode {
                let num_text = row.number.to_string();
                let num_color = if is_selected {
                    colors.selection_index
                } else {
                    colors.muted
                };
                let old = SelectObject(hdc, HGDIOBJ(detail_font.0));
                draw_single_line(
                    hdc,
                    &num_text,
                    slot.number_rect,
                    num_color,
                    !state.theme.horizontal,
                );
                SelectObject(hdc, old);
            }

            let text_font = if is_selected {
                cand_font_bold
            } else {
                cand_font
            };
            let text_color = if is_selected {
                colors.selected_text
            } else {
                colors.text
            };
            let old = SelectObject(hdc, HGDIOBJ(text_font.0));
            if row.partial {
                let display_text = format!("{}{PARTIAL_SUFFIX}", row.text);
                draw_single_line(hdc, &display_text, slot.text_rect, text_color, false);
            } else {
                draw_single_line(hdc, &row.text, slot.text_rect, text_color, false);
            }
            SelectObject(hdc, old);

            if let (Some(detail_rect), Some(detail_text)) =
                (slot.detail_rect, slot.detail_text.as_deref())
            {
                let detail_color = if is_selected {
                    colors.selection_index
                } else {
                    colors.muted
                };
                let old = SelectObject(hdc, HGDIOBJ(detail_font.0));
                draw_single_line(
                    hdc,
                    detail_text,
                    detail_rect,
                    detail_color,
                    !state.theme.horizontal,
                );
                SelectObject(hdc, old);
            }
        }

        if state.theme.horizontal
            && !state.layout.page_text.is_empty()
            && let Some(first_slot) = state.layout.slots.first()
        {
            let inset = scale_px(state.theme.selection_inset.max(4), eff_dpi);
            let old = SelectObject(hdc, HGDIOBJ(detail_font.0));
            let pw = measure_text_width(
                hdc,
                detail_font,
                &state.layout.page_text,
                detail_pt,
                eff_dpi,
            )
            .saturating_add(scale_px(4, eff_dpi));
            let pager_right = rect.right.saturating_sub(inset);
            let pager_rect = RECT {
                left: pager_right.saturating_sub(pw),
                top: first_slot.rect.top,
                right: pager_right,
                bottom: first_slot.rect.bottom,
            };
            draw_single_line(hdc, &state.layout.page_text, pager_rect, colors.muted, true);
            SelectObject(hdc, old);
        }

        // Only draw a manual 1px border for square windows; rounded windows use DWMWA_BORDER_COLOR,
        // matching HostedCandidateWindow.
        if state.theme.window_corner == WindowCorner::Square {
            let border_pen = CreatePen(PS_SOLID, 1, colorref(colors.border));
            let old_pen = SelectObject(hdc, HGDIOBJ(border_pen.0));
            let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
            let _ = Rectangle(hdc, rect.left, rect.top, rect.right, rect.bottom);
            SelectObject(hdc, old_brush);
            SelectObject(hdc, old_pen);
            let _ = DeleteObject(HGDIOBJ(border_pen.0));
        }

        if let Some(sep) = row_sep_brush {
            let _ = DeleteObject(HGDIOBJ(sep.0));
        }
        let _ = DeleteObject(HGDIOBJ(indicator_brush.0));
        let _ = DeleteObject(HGDIOBJ(sel_brush.0));
        let _ = DeleteObject(HGDIOBJ(surface_brush.0));
        if !cand_font.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(cand_font.0));
        }
        if !cand_font_bold.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(cand_font_bold.0));
        }
        if !preedit_font.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(preedit_font.0));
        }
        if !detail_font.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(detail_font.0));
        }
    }
}

fn lparam_client_point(lparam: LPARAM) -> (i32, i32) {
    let x = i32::from((lparam.0 & 0xFFFF) as u16 as i16);
    let y = i32::from(((lparam.0 >> 16) & 0xFFFF) as u16 as i16);
    (x, y)
}

unsafe extern "system" fn strip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        strip_wnd_proc_inner(hwnd, msg, wparam, lparam)
    }))
    .unwrap_or(LRESULT(0))
}

unsafe fn strip_wnd_proc_inner(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            // SAFETY: lparam points to CREATESTRUCTW during WM_NCCREATE.
            let cs = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
            // SAFETY: stores StripState pointer for the lifetime of EmergencyCandidateStrip.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize) };
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            let (x, y) = lparam_client_point(lparam);
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<StripState>;
            let captured = if !ptr.is_null() {
                let mut state = unsafe { &*ptr }.borrow_mut();
                let hit = state.hit_test(x, y);
                state.pressed = hit;
                hit.is_some()
            } else {
                false
            };
            if captured {
                unsafe { SetCapture(hwnd) };
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = lparam_client_point(lparam);
            // Clone callback and release RefMut<StripState> before invoking finalize, because
            // finalizing a candidate may synchronously destroy this window and drop StripState.
            let dispatch = {
                let ptr =
                    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<StripState>;
                if ptr.is_null() {
                    None
                } else {
                    let mut state = unsafe { &*ptr }.borrow_mut();
                    let pressed = state.pressed.take();
                    let hit = state.hit_test(x, y);
                    match (pressed, hit) {
                        (Some((p_id, p_rev)), Some((h_id, h_rev)))
                            if p_id == h_id && p_rev == h_rev =>
                        {
                            state.on_finalize.clone().map(|cb| (cb, h_id, h_rev))
                        }
                        _ => None,
                    }
                }
            };
            if unsafe { GetCapture() } == hwnd {
                let _ = unsafe { ReleaseCapture() };
            }
            if let Some((cb, candidate_id, revision)) = dispatch {
                cb(candidate_id, revision);
            }
            LRESULT(0)
        }
        WM_CANCELMODE | WM_CAPTURECHANGED => {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<StripState>;
            if !ptr.is_null() {
                unsafe { &*ptr }.borrow_mut().pressed = None;
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let hi = ((wparam.0 >> 16) & 0xffff) as u32;
            let new_dpi = if hi >= 48 {
                hi.max(96)
            } else {
                unsafe { GetDpiForWindow(hwnd) }.max(96)
            };
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<StripState>;
            if !ptr.is_null() {
                let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
                let mut info = MONITORINFO {
                    cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
                    ..Default::default()
                };
                let max_w = if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
                    info.rcWork
                        .right
                        .saturating_sub(info.rcWork.left)
                        .saturating_sub(16)
                        .max(180)
                } else {
                    1200
                };
                let mut state = unsafe { &*ptr }.borrow_mut();
                state.dpi = new_dpi;
                state.layout = compute_layout(&state.view, &state.theme, new_dpi, max_w);
            }
            let suggested = lparam.0 as *const RECT;
            if !suggested.is_null() {
                let r = unsafe { *suggested };
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        r.right.saturating_sub(r.left),
                        r.bottom.saturating_sub(r.top),
                        SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOZORDER,
                    )
                };
            }
            let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            LRESULT(0)
        }
        WM_PAINT => {
            // SAFETY: GWLP_USERDATA is either 0 or a live RefCell<StripState> owned by EmergencyCandidateStrip.
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<StripState>;
            if !ptr.is_null() {
                let state = unsafe { &*ptr }.borrow();
                paint_strip(hwnd, &state);
            } else {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                if !hdc.is_invalid() {
                    let _ = unsafe { EndPaint(hwnd, &ps) };
                }
            }
            LRESULT(0)
        }
        WM_NCDESTROY => {
            // SAFETY: marks state destroyed if EmergencyCandidateStrip is still alive and clears user data.
            let ptr = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const RefCell<StripState>;
            if !ptr.is_null() {
                unsafe { &*ptr }.borrow_mut().destroyed = true;
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_FAIL;

    #[test]
    fn band_classification_routes_immersive_and_shell_bands_inproc() {
        assert!(!band_requires_inproc_fallback(0)); // ZBID_DEFAULT
        assert!(!band_requires_inproc_fallback(1)); // ZBID_DESKTOP
        assert!(band_requires_inproc_fallback(2)); // ZBID_UIACCESS
        assert!(band_requires_inproc_fallback(3)); // ZBID_IMMERSIVE_IHM
        assert!(band_requires_inproc_fallback(4)); // ZBID_IMMERSIVE_NOTIFICATION / Quick Settings
        assert!(band_requires_inproc_fallback(6)); // ZBID_IMMERSIVE_MOGO (SearchHost / StartMenu)
        assert!(band_requires_inproc_fallback(12)); // ZBID_IMMERSIVE_BACKGROUND
        assert!(band_requires_inproc_fallback(15)); // ZBID_IMMERSIVE_RESTRICTED (WebView2)
        assert!(band_requires_inproc_fallback(16)); // ZBID_SYSTEM_TOOLS
        assert!(band_requires_inproc_fallback(17)); // ZBID_LOCK
    }

    #[test]
    fn retryable_owner_errors_cover_access_denied_and_invalid_handle_only() {
        assert!(is_retryable_owner_error(&Error::from_hresult(E_ACCESSDENIED)));
        assert!(is_retryable_owner_error(&Error::from_hresult(
            ERROR_ACCESS_DENIED.to_hresult()
        )));
        assert!(is_retryable_owner_error(&Error::from_hresult(
            ERROR_INVALID_WINDOW_HANDLE.to_hresult()
        )));
        assert!(!is_retryable_owner_error(&Error::from_hresult(E_FAIL)));
    }

    #[test]
    fn strip_theme_resolves_light_dark_and_all_skins() {
        for skin_id in 0..ime_preferences_windows::SKINS {
            for (theme_pref, sys_dark, expect_dark) in [
                (0, false, false),
                (0, true, true),
                (1, true, false),
                (2, false, true),
            ] {
                let mut appearance = ime_preferences_windows::Appearance::default();
                appearance.skin = skin_id;
                appearance.theme = theme_pref;
                let resolved = StripTheme::from_appearance(&appearance, sys_dark);
                let expected = builtin_skin(skin_id)
                    .tone(expect_dark)
                    .candidate
                    .expect("skin candidate colors");
                assert_eq!(resolved.colors, expected);
                // Default diagnostics=false must suppress engine diagnostic annotations even when annotations=true.
                assert!(!resolved.show_annotations);
            }
        }
        let mut diag_appearance = ime_preferences_windows::Appearance::default();
        diag_appearance.annotations = true;
        diag_appearance.diagnostics = true;
        assert!(StripTheme::from_appearance(&diag_appearance, true).show_annotations);
    }

    #[test]
    fn vertical_and_horizontal_layouts_produce_non_overlapping_hit_slots() {
        let view = InprocCandidateView {
            preedit: "renwujihua".to_owned(),
            rows: vec![
                InprocCandidateRow {
                    number: 1,
                    candidate_id: CandidateId(10),
                    partial: false,
                    text: "任务计划".to_owned(),
                    annotation: Some("组合 #1 w5.00e5".to_owned()),
                    subtitle: None,
                },
                InprocCandidateRow {
                    number: 2,
                    candidate_id: CandidateId(20),
                    partial: false,
                    text: "任务".to_owned(),
                    annotation: Some("组合 #2 w76154.00".to_owned()),
                    subtitle: None,
                },
            ],
            selected_row: Some(0),
            waiting_hint: None,
            has_prev_page: false,
            has_next_page: true,
            revision: 7,
            pending: false,
            prediction_mode: false,
        };

        for orientation in [0_u8, 1_u8] {
            let mut appearance = ime_preferences_windows::Appearance::default();
            appearance.orientation = orientation;
            appearance.diagnostics = false;
            appearance.annotations = true;
            let theme = StripTheme::from_appearance(&appearance, true);
            let layout = compute_layout(&view, &theme, 96, 1200);
            assert!(layout.width >= 180);
            assert!(layout.height >= 36);
            assert_eq!(layout.slots.len(), 2);
            let first = &layout.slots[0];
            let second = &layout.slots[1];
            assert_eq!(first.candidate_id, CandidateId(10));
            assert_eq!(second.candidate_id, CandidateId(20));
            assert_eq!(first.revision, 7);
            // Diagnostic annotations must stay hidden when diagnostics=false.
            assert_eq!(first.detail_text, None);
            assert_eq!(second.detail_text, None);
            if orientation == 0 {
                assert!(first.rect.bottom <= second.rect.top);
                assert!(
                    layout.page_text.is_empty(),
                    "vertical mode must not render pager arrows in header"
                );
            } else {
                assert!(first.rect.right <= second.rect.left);
                assert_eq!(layout.page_text, "›");
            }
        }
    }

    #[test]
    fn empty_anchor_detection_and_strip_lifecycle_maintain_counters() -> Result<()> {
        assert!(is_empty_anchor(RECT::default()));
        assert!(!is_empty_anchor(RECT {
            left: 10,
            top: 20,
            right: 11,
            bottom: 40,
        }));
        let _guard = crate::counter::test_counter_guard();
        let before = crate::counter::counts().candidate_windows;
        let mut strip = EmergencyCandidateStrip::create()?;
        assert_eq!(crate::counter::counts().candidate_windows, before + 1);
        assert_eq!(window_z_order_band(strip.hwnd), Some(ZBID_DESKTOP));
        if !current_process_is_elevated() {
            assert_eq!(inproc_candidate_fallback_reason(Some(strip.hwnd)), None);
        }
        let owners = owner_candidates(Some(strip.hwnd));
        assert_eq!(owners.first().map(|(label, _)| *label), Some("root"));
        assert_eq!(owners.last(), Some(&("none", None)));

        strip.update(
            "renwujihua",
            &[(1, "任务计划".to_owned()), (2, "任务".to_owned())],
            Some(0),
            None,
        );
        strip.position(RECT {
            left: 100,
            top: 100,
            right: 102,
            bottom: 120,
        });
        assert!(strip.is_shown());
        let first_rect = strip.state.borrow().layout.slots[0].rect;
        let hit = strip.state.borrow().hit_test(
            (first_rect.left + first_rect.right) / 2,
            (first_rect.top + first_rect.bottom) / 2,
        );
        assert_eq!(hit, Some((CandidateId(1), 1)));
        strip.hide();
        assert!(!strip.is_shown());
        drop(strip);
        assert_eq!(crate::counter::counts().candidate_windows, before);
        Ok(())
    }

    #[test]
    fn owner_fallback_creates_strip_with_valid_owner_and_tracks_host_changes() -> Result<()> {
        let _guard = crate::counter::test_counter_guard();
        let before = crate::counter::counts().candidate_windows;
        let host = EmergencyCandidateStrip::create()?;
        let owned = EmergencyCandidateStrip::create_for_host(Some(host.hwnd), None)?;
        assert_eq!(owned.owner_hwnd, Some(host.hwnd));
        assert_eq!(owned.owner_choice, "root");
        assert!(owned.matches_host_window(Some(host.hwnd)));
        assert!(!owned.matches_host_window(None));
        drop(owned);
        drop(host);
        assert_eq!(crate::counter::counts().candidate_windows, before);
        Ok(())
    }

    #[test]
    fn pending_view_blocks_click_hit_test_and_click_finalize_tolerates_synchronous_drop()
    -> Result<()> {
        let _guard = crate::counter::test_counter_guard();
        let before = crate::counter::counts().candidate_windows;
        let slot: Rc<RefCell<Option<EmergencyCandidateStrip>>> = Rc::new(RefCell::new(None));
        let finalized: Rc<RefCell<Vec<(CandidateId, u64)>>> = Rc::new(RefCell::new(Vec::new()));
        let cb_slot = Rc::clone(&slot);
        let cb_finalized = Rc::clone(&finalized);
        let on_finalize: CandidateFinalizeCallback = Rc::new(move |id, rev| {
            cb_finalized.borrow_mut().push((id, rev));
            // Simulate synchronous candidate commit tearing down the in-process strip inside WM_LBUTTONUP.
            drop(cb_slot.borrow_mut().take());
        });

        let mut strip = EmergencyCandidateStrip::create_for_host(None, Some(on_finalize))?;
        let anchor = RECT {
            left: 120,
            top: 120,
            right: 122,
            bottom: 140,
        };
        let mut view = InprocCandidateView {
            preedit: "renwujihua".to_owned(),
            rows: vec![
                InprocCandidateRow {
                    number: 1,
                    candidate_id: CandidateId(101),
                    partial: false,
                    text: "任务计划".to_owned(),
                    annotation: None,
                    subtitle: None,
                },
                InprocCandidateRow {
                    number: 2,
                    candidate_id: CandidateId(102),
                    partial: false,
                    text: "任务".to_owned(),
                    annotation: None,
                    subtitle: None,
                },
            ],
            selected_row: Some(0),
            waiting_hint: None,
            has_prev_page: false,
            has_next_page: false,
            revision: 9,
            pending: true,
            prediction_mode: false,
        };
        strip.sync(view.clone(), true, anchor);
        let target_rect = strip.state.borrow().layout.slots[1].rect;
        let cx = (target_rect.left + target_rect.right) / 2;
        let cy = (target_rect.top + target_rect.bottom) / 2;
        assert_eq!(
            strip.state.borrow().hit_test(cx, cy),
            None,
            "pending carried-prefix view must disable click hit-testing"
        );

        view.pending = false;
        strip.sync(view, true, anchor);
        let hwnd = strip.hwnd;
        *slot.borrow_mut() = Some(strip);
        let lparam = LPARAM((((cy as u16 as usize) << 16) | (cx as u16 as usize)) as isize);
        // SAFETY: hwnd is a live window owned by `slot` on this thread; callbacks drop it safely.
        unsafe {
            let _ = SendMessageW(hwnd, WM_LBUTTONDOWN, Some(WPARAM(0)), Some(lparam));
            let _ = SendMessageW(hwnd, WM_LBUTTONUP, Some(WPARAM(0)), Some(lparam));
        }
        assert!(slot.borrow().is_none(), "callback must have torn down strip");
        assert_eq!(*finalized.borrow(), vec![(CandidateId(102), 9)]);
        assert_eq!(crate::counter::counts().candidate_windows, before);
        Ok(())
    }
}
