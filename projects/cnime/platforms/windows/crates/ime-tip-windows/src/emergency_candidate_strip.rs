use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::Win32::Foundation::{
    COLORREF, CloseHandle, HANDLE, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreatePen, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER,
    DeleteObject, DrawTextW, EndPaint, FF_DONTCARE, FillRect, GetMonitorInfoW, HDC, HFONT, HGDIOBJ,
    HMONITOR, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, Rectangle, SelectObject,
    SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleHandleExW,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, GetDpiForWindow,
    GetWindowDpiAwarenessContext, LogicalToPhysicalPointForPerMonitorDPI, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GA_ROOT, GWL_EXSTYLE,
    GWLP_USERDATA, GetAncestor, GetClientRect, GetWindowLongPtrW, GetWindowLongW, GetWindowRect,
    HWND_TOPMOST, IsWindow, MA_NOACTIVATE, RegisterClassW, SW_HIDE, SWP_NOACTIVATE,
    SWP_NOOWNERZORDER, SWP_NOZORDER, SWP_SHOWWINDOW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    UnregisterClassW, WM_DPICHANGED, WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_NCCREATE, WM_NCDESTROY,
    WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Error, HSTRING, PCWSTR, Result};

use crate::counter::CandidateWindowCounter;

const CLASS_NAME_PREFIX: &str = "MaNongIme.EmergencyCandidateStrip.v1";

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
    let Some(hwnd) =
        host_window.filter(|w| !w.is_invalid() && unsafe { IsWindow(Some(*w)) }.as_bool())
    else {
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
        unsafe { LogicalToPhysicalPointForPerMonitorDPI(Some(target), &mut bottom_right) }.as_bool();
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

pub(crate) fn requires_inproc_topmost_fallback(host_window: Option<HWND>) -> bool {
    if !current_process_is_elevated() {
        return false;
    }
    let Some(hwnd) =
        host_window.filter(|w| !w.is_invalid() && unsafe { IsWindow(Some(*w)) }.as_bool())
    else {
        return false;
    };
    // SAFETY: hwnd was validated via IsWindow above.
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let target = if root.is_invalid() { hwnd } else { root };
    // SAFETY: target is a live HWND; GWL_EXSTYLE returns extended style flags or 0 on error.
    let ex_style = unsafe { GetWindowLongW(target, GWL_EXSTYLE) } as u32;
    ex_style & WS_EX_TOPMOST.0 != 0
}

struct StripState {
    line: String,
    dpi: u32,
    destroyed: bool,
}

impl Default for StripState {
    fn default() -> Self {
        Self {
            line: String::new(),
            dpi: 96,
            destroyed: false,
        }
    }
}

impl StripState {
    fn set_content(
        &mut self,
        preedit: &str,
        rows: &[(usize, String)],
        selected_row: Option<usize>,
        waiting_hint: Option<&'static str>,
    ) {
        self.line.clear();
        if !preedit.is_empty() {
            self.line.push_str(preedit);
            if !rows.is_empty() || waiting_hint.is_some() {
                self.line.push_str("  |  ");
            }
        }
        for (idx, (num, text)) in rows.iter().enumerate() {
            if idx > 0 {
                self.line.push_str("  ");
            }
            if selected_row == Some(idx) {
                self.line.push('[');
                self.line.push_str(&format!("{num}.{text}"));
                self.line.push(']');
            } else {
                self.line.push_str(&format!("{num}.{text}"));
            }
        }
        if let Some(hint) = waiting_hint {
            if !self.line.is_empty() {
                self.line.push_str("  ");
            }
            self.line.push_str(hint);
        }
    }
}

pub(crate) struct EmergencyCandidateStrip {
    hwnd: HWND,
    state: Box<RefCell<StripState>>,
    _counter: CandidateWindowCounter,
    _class_lease: WindowClassLease,
    shown: bool,
    requested_visible: bool,
    anchor: Option<RECT>,
}

impl EmergencyCandidateStrip {
    pub(crate) fn create() -> Result<Self> {
        let class_lease = WindowClassLease::acquire()?;
        let state = Box::new(RefCell::new(StripState::default()));
        let state_ptr = (&*state as *const RefCell<StripState>).cast::<c_void>();
        // SAFETY: non-activating topmost tool popup with no parent; lpParam passes StripState ptr.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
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
            _counter: CandidateWindowCounter::new(),
            _class_lease: class_lease,
            shown: false,
            requested_visible: true,
            anchor: None,
        })
    }

    pub(crate) fn update(
        &mut self,
        preedit: &str,
        rows: &[(usize, String)],
        selected_row: Option<usize>,
        waiting_hint: Option<&'static str>,
    ) {
        self.state
            .borrow_mut()
            .set_content(preedit, rows, selected_row, waiting_hint);
        if self.shown
            && let Some(anchor) = self.anchor
        {
            self.place_and_show(anchor);
        }
        // SAFETY: hwnd is owned by this strip; null rect invalidates the full client area.
        let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
    }

    pub(crate) fn request_visibility(&mut self, visible: bool) {
        self.requested_visible = visible;
        if !visible {
            self.hide();
        } else if let Some(anchor) = self.anchor {
            self.position(anchor);
        }
    }

    pub(crate) fn position(&mut self, physical_anchor: RECT) {
        if is_empty_anchor(physical_anchor) {
            self.anchor = None;
            self.hide();
            return;
        }
        self.anchor = Some(physical_anchor);
        if self.requested_visible {
            self.place_and_show(physical_anchor);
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
        // SAFETY: hwnd is a valid top-level popup window owned by this strip.
        let dpi = unsafe { GetDpiForWindow(self.hwnd) }.max(96);
        self.state.borrow_mut().dpi = dpi;
        let scale = |logical: i32| ((logical * dpi as i32) + 48) / 96;
        let char_count = i32::try_from(self.state.borrow().line.chars().count()).unwrap_or(64);
        let width = (char_count.saturating_mul(scale(13)).saturating_add(scale(28)))
            .clamp(scale(140), scale(720));
        let height = scale(34).max(24);
        let gap = scale(4);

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

        // SAFETY: hwnd is owned by this strip; SetWindowPos places & shows without activating.
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                width,
                height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        };
        self.shown = true;
    }

    pub(crate) fn hide(&mut self) {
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
            // SAFETY: clears StripState back-pointer before destroying hwnd.
            let _ = unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0) };
            // SAFETY: self.hwnd is uniquely owned by this EmergencyCandidateStrip.
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

fn paint_strip(hwnd: HWND, line: &str, state_dpi: u32) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: paired with EndPaint below for this WM_PAINT dispatch.
    let hdc: HDC = unsafe { BeginPaint(hwnd, &mut ps) };
    if hdc.is_invalid() {
        return;
    }
    let mut rect = RECT::default();
    // SAFETY: rect is a writable local RECT and hwnd is valid.
    let _ = unsafe { GetClientRect(hwnd, &mut rect) };

    // SAFETY: Win32 GDI fill/border/text calls on a live paint DC; objects are deleted before EndPaint.
    unsafe {
        let bg = CreateSolidBrush(COLORREF(0x00FA_F8F7));
        let border_pen = CreatePen(PS_SOLID, 1, COLORREF(0x00DE_D7D0));
        FillRect(hdc, &rect, bg);
        let old_pen = SelectObject(hdc, HGDIOBJ(border_pen.0));
        let old_brush = SelectObject(hdc, HGDIOBJ(bg.0));
        let _ = Rectangle(hdc, rect.left, rect.top, rect.right, rect.bottom);
        SelectObject(hdc, old_brush);
        SelectObject(hdc, old_pen);

        let _ = state_dpi;
        let dpi = GetDpiForWindow(hwnd).max(96) as i32;
        let font_height = -((15 * dpi) + 48) / 96;
        let face = HSTRING::from("Microsoft YaHei UI");
        let font: HFONT = CreateFontW(
            font_height,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            DEFAULT_PITCH.0 as u32 | FF_DONTCARE.0 as u32,
            PCWSTR(face.as_ptr()),
        );
        let old_font = if !font.is_invalid() {
            SelectObject(hdc, HGDIOBJ(font.0))
        } else {
            HGDIOBJ::default()
        };
        SetBkMode(hdc, TRANSPARENT);
        SetTextColor(hdc, COLORREF(0x0024_1E1A));
        let pad = ((10 * dpi) + 48) / 96;
        let mut text_rect = RECT {
            left: rect.left + pad,
            top: rect.top,
            right: (rect.right - pad).max(rect.left + pad),
            bottom: rect.bottom,
        };
        let mut wide: Vec<u16> = line.encode_utf16().collect();
        DrawTextW(
            hdc,
            &mut wide,
            &mut text_rect,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        if !font.is_invalid() {
            SelectObject(hdc, old_font);
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
        let _ = DeleteObject(HGDIOBJ(border_pen.0));
        let _ = DeleteObject(HGDIOBJ(bg.0));
        let _ = EndPaint(hwnd, &ps);
    }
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
        WM_DPICHANGED => {
            let hi = ((wparam.0 >> 16) & 0xffff) as u32;
            let new_dpi = if hi >= 48 {
                hi.max(96)
            } else {
                unsafe { GetDpiForWindow(hwnd) }.max(96)
            };
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<StripState>;
            if !ptr.is_null() {
                unsafe { &*ptr }.borrow_mut().dpi = new_dpi;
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
            let (line, dpi) = if ptr.is_null() {
                (String::new(), 96)
            } else {
                let s = unsafe { &*ptr }.borrow();
                (s.line.clone(), s.dpi)
            };
            paint_strip(hwnd, &line, dpi);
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
        strip.update(
            "nihao",
            &[(1, "你好".to_owned()), (2, "你号".to_owned())],
            Some(0),
            Some("等候选…"),
        );
        strip.position(RECT {
            left: 100,
            top: 100,
            right: 102,
            bottom: 120,
        });
        assert!(strip.is_shown());
        strip.hide();
        assert!(!strip.is_shown());
        drop(strip);
        assert_eq!(crate::counter::counts().candidate_windows, before);
        Ok(())
    }
}
