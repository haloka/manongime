// Native settings drawing and redraw transactions. Own only the settings HWNDs;
// never lock the desktop or keep a window DC between frames.
use super::*;
use windows::Win32::Graphics::GdiPlus as gp;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};

pub(super) const PRESENT: u32 = WM_APP + 71;
const HOT: PCWSTR = w!("MaNongIme.Settings.Hot");

pub(super) fn vector_available() -> bool {
    static TOKEN: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *TOKEN.get_or_init(|| {
        let mut token = 0;
        let input = gp::GdiplusStartupInput {
            GdiplusVersion: 1,
            SuppressExternalCodecs: BOOL(1),
            ..Default::default()
        };
        if unsafe { gp::GdiplusStartup(&raw mut token, &input, std::ptr::null_mut()) }.0 == 0 {
            token
        } else {
            0
        }
    }) != 0
}
fn argb(color: COLORREF) -> u32 {
    0xff000000 | ((color.0 & 255) << 16) | (color.0 & 0xff00) | ((color.0 >> 16) & 255)
}

/// GDI+ antialiased paths; text remains ClearType at the real device resolution.
pub(super) fn shape(
    dc: HDC,
    r: RECT,
    radius: i32,
    fill_color: Option<COLORREF>,
    stroke: Option<(COLORREF, f32)>,
) -> bool {
    if !vector_available() || r.right <= r.left || r.bottom <= r.top {
        return false;
    }
    unsafe {
        let mut graphics = std::ptr::null_mut();
        if gp::GdipCreateFromHDC(dc, &raw mut graphics).0 != 0 {
            return false;
        }
        gp::GdipSetSmoothingMode(graphics, gp::SmoothingModeAntiAlias8x8);
        gp::GdipSetPixelOffsetMode(graphics, gp::PixelOffsetModeHalf);
        // The MM_TEXT DC's viewport origin is already honored by GDI+.
        // Translating it again would displace rounded fields when scrolling.
        let mut path = std::ptr::null_mut();
        if gp::GdipCreatePath(gp::FillModeWinding, &raw mut path).0 != 0 {
            gp::GdipDeleteGraphics(graphics);
            return false;
        }
        let x = r.left as f32 + 0.5;
        let y = r.top as f32 + 0.5;
        let w = (r.right - r.left - 1).max(1) as f32;
        let h = (r.bottom - r.top - 1).max(1) as f32;
        let d = (radius as f32 * 2.0).min(w).min(h).max(1.0);
        for (ax, ay, angle) in [
            (x, y, 180.0),
            (x + w - d, y, 270.0),
            (x + w - d, y + h - d, 0.0),
            (x, y + h - d, 90.0),
        ] {
            gp::GdipAddPathArc(path, ax, ay, d, d, angle, 90.0);
        }
        gp::GdipClosePathFigure(path);
        if let Some(color) = fill_color {
            let mut brush = std::ptr::null_mut();
            if gp::GdipCreateSolidFill(argb(color), &raw mut brush).0 == 0 {
                gp::GdipFillPath(graphics, brush.cast(), path);
                gp::GdipDeleteBrush(brush.cast());
            }
        }
        if let Some((color, width)) = stroke {
            let mut pen = std::ptr::null_mut();
            if gp::GdipCreatePen1(argb(color), width, gp::UnitPixel, &raw mut pen).0 == 0 {
                gp::GdipDrawPath(graphics, pen, path);
                gp::GdipDeletePen(pen);
            }
        }
        gp::GdipDeletePath(path);
        gp::GdipDeleteGraphics(graphics);
    }
    true
}

/// Fills only the top-rounded header strip of a rounded card so sharp header corners never poke
/// past the outer card border.
pub(super) fn top_rounded_fill(dc: HDC, r: RECT, radius: i32, fill_color: COLORREF) -> bool {
    if !vector_available() || r.right <= r.left || r.bottom <= r.top {
        return false;
    }
    unsafe {
        let mut graphics = std::ptr::null_mut();
        if gp::GdipCreateFromHDC(dc, &raw mut graphics).0 != 0 {
            return false;
        }
        gp::GdipSetSmoothingMode(graphics, gp::SmoothingModeAntiAlias8x8);
        gp::GdipSetPixelOffsetMode(graphics, gp::PixelOffsetModeHalf);
        let mut path = std::ptr::null_mut();
        if gp::GdipCreatePath(gp::FillModeWinding, &raw mut path).0 != 0 {
            gp::GdipDeleteGraphics(graphics);
            return false;
        }
        let x = r.left as f32;
        let y = r.top as f32;
        let w = (r.right - r.left).max(1) as f32;
        let h = (r.bottom - r.top).max(1) as f32;
        if radius <= 0 {
            gp::GdipAddPathRectangle(path, x, y, w, h);
        } else {
            let d = (radius as f32 * 2.0).min(w).min(h * 2.0).max(1.0);
            gp::GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
            gp::GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
            gp::GdipAddPathLine(path, x + w, y + h, x, y + h);
            gp::GdipClosePathFigure(path);
        }
        let mut brush = std::ptr::null_mut();
        if gp::GdipCreateSolidFill(argb(fill_color), &raw mut brush).0 == 0 {
            gp::GdipFillPath(graphics, brush.cast(), path);
            gp::GdipDeleteBrush(brush.cast());
        }
        gp::GdipDeletePath(path);
        gp::GdipDeleteGraphics(graphics);
    }
    true
}

/// Draws the miniature Cosmic Saturn planet emblem inside the appearance live preview.
pub(super) fn draw_saturn_emblem(dc: HDC, cx: f32, cy: f32, scale_px: f32, dark: bool) {
    if !vector_available() {
        return;
    }
    unsafe {
        let mut graphics = std::ptr::null_mut();
        if gp::GdipCreateFromHDC(dc, &raw mut graphics).0 != 0 {
            return;
        }
        gp::GdipSetSmoothingMode(graphics, gp::SmoothingModeAntiAlias8x8);
        let planet_color = if dark {
            rgb(0x86, 0xC9, 0xDF)
        } else {
            rgb(0x7F, 0xC4, 0xDB)
        };
        let ring_color = rgb(0xF1, 0xB4, 0x3C);
        let mut ring_pen = std::ptr::null_mut();
        let mut planet_brush = std::ptr::null_mut();
        let _ = gp::GdipCreatePen1(
            argb(ring_color),
            (1.8 * scale_px).max(1.2),
            gp::UnitPixel,
            &raw mut ring_pen,
        );
        let _ = gp::GdipCreateSolidFill(argb(planet_color), &raw mut planet_brush);

        let rx = 12.0 * scale_px;
        let ry = 3.4 * scale_px;
        let pr = 5.6 * scale_px;

        let _ = gp::GdipTranslateWorldTransform(graphics, cx, cy, gp::MatrixOrderPrepend);
        let _ = gp::GdipRotateWorldTransform(graphics, -18.0, gp::MatrixOrderPrepend);
        if !ring_pen.is_null() {
            let _ = gp::GdipDrawArc(graphics, ring_pen, -rx, -ry, rx * 2.0, ry * 2.0, 180.0, 180.0);
        }
        if !planet_brush.is_null() {
            let _ = gp::GdipResetWorldTransform(graphics);
            let _ = gp::GdipFillEllipse(
                graphics,
                planet_brush.cast(),
                cx - pr,
                cy - pr,
                pr * 2.0,
                pr * 2.0,
            );
            let _ = gp::GdipTranslateWorldTransform(graphics, cx, cy, gp::MatrixOrderPrepend);
            let _ = gp::GdipRotateWorldTransform(graphics, -18.0, gp::MatrixOrderPrepend);
        }
        if !ring_pen.is_null() {
            let _ = gp::GdipDrawArc(graphics, ring_pen, -rx, -ry, rx * 2.0, ry * 2.0, 0.0, 180.0);
            gp::GdipDeletePen(ring_pen);
        }
        if !planet_brush.is_null() {
            gp::GdipDeleteBrush(planet_brush.cast());
        }
        gp::GdipDeleteGraphics(graphics);
    }
}

pub(super) fn buffered(dc: HDC, area: RECT, draw: impl FnOnce(HDC)) {
    let width = area.right - area.left;
    let height = area.bottom - area.top;
    if width <= 0 || height <= 0 {
        return;
    }
    unsafe {
        let memory = CreateCompatibleDC(Some(dc));
        let bitmap = CreateCompatibleBitmap(dc, width, height);
        if memory.is_invalid() || bitmap.is_invalid() {
            if !memory.is_invalid() {
                let _ = DeleteDC(memory);
            }
            if !bitmap.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
            }
            draw(dc);
            return;
        }
        let old = SelectObject(memory, HGDIOBJ(bitmap.0));
        draw(memory);
        let _ = BitBlt(
            dc,
            area.left,
            area.top,
            width,
            height,
            Some(memory),
            0,
            0,
            SRCCOPY,
        );
        SelectObject(memory, old);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(memory);
    }
}

pub(super) fn request_frame(hwnd: HWND) {
    let _ = unsafe { PostMessageW(Some(hwnd), PRESENT, WPARAM(0), LPARAM(0)) };
}

/// WM_SETREDRAW changes WS_VISIBLE. Record visibility before freezing so hidden
/// preview windows never become visible when the batch ends.
pub(super) struct RedrawBatch {
    parent: HWND,
    parent_visible: bool,
    children: Vec<HWND>,
}
impl RedrawBatch {
    pub(super) fn begin(parent: HWND, children: impl Iterator<Item = HWND>) -> Self {
        let parent_visible =
            unsafe { GetWindowLongW(parent, GWL_STYLE) } as u32 & WS_VISIBLE.0 != 0;
        if parent_visible {
            unsafe {
                SendMessageW(parent, WM_SETREDRAW, Some(WPARAM(0)), None);
            }
        }
        let children: Vec<_> = children.collect();
        for child in &children {
            unsafe {
                SendMessageW(*child, WM_SETREDRAW, Some(WPARAM(0)), None);
            }
        }
        Self {
            parent,
            parent_visible,
            children,
        }
    }
    pub(super) fn finish(mut self, children: impl Iterator<Item = HWND>) {
        self.children = children.collect();
        // Drop restores the complete control tree; the queued frame is processed
        // only after the form's RefCell mutable borrow has ended.
    }
}
impl Drop for RedrawBatch {
    fn drop(&mut self) {
        for child in &self.children {
            if unsafe { IsWindow(Some(*child)) }.as_bool() {
                unsafe {
                    SendMessageW(*child, WM_SETREDRAW, Some(WPARAM(1)), None);
                    let _ = SetWindowPos(
                        *child,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE
                            | SWP_NOSIZE
                            | SWP_NOZORDER
                            | SWP_NOACTIVATE
                            | SWP_NOREDRAW
                            | SWP_SHOWWINDOW,
                    );
                }
            }
        }
        if self.parent_visible {
            unsafe {
                SendMessageW(self.parent, WM_SETREDRAW, Some(WPARAM(1)), None);
            }
        }
        request_frame(self.parent);
    }
}

pub(super) fn hot(hwnd: HWND) -> bool {
    !unsafe { GetPropW(hwnd, HOT) }.is_invalid()
}
pub(super) fn install_button(hwnd: HWND) {
    unsafe {
        let _ = SetWindowSubclass(hwnd, Some(button_proc), 71, 0);
    }
}
pub(super) fn focus_cues(hwnd: HWND, keyboard: bool) {
    let action = if keyboard { UIS_CLEAR } else { UIS_SET };
    unsafe {
        SendMessageW(
            hwnd,
            WM_CHANGEUISTATE,
            Some(WPARAM((action | (UISF_HIDEFOCUS << 16)) as usize)),
            None,
        );
    }
}
unsafe extern "system" fn button_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
        button_proc_inner(hwnd, message, wparam, lparam, id, data)
    }))
    .unwrap_or(LRESULT(0))
}

unsafe fn button_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    unsafe {
        match message {
            WM_MOUSEMOVE if !hot(hwnd) => {
                let _ = SetPropW(hwnd, HOT, Some(HANDLE(1_usize as *mut _)));
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&raw mut tracking);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_MOUSELEAVE => {
                let _ = RemovePropW(hwnd, HOT);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_LBUTTONDOWN => {
                if let Ok(parent) = GetParent(hwnd) {
                    focus_cues(parent, false);
                }
            }
            WM_KEYDOWN => {
                if let Ok(parent) = GetParent(hwnd) {
                    focus_cues(parent, true);
                }
            }
            WM_NCDESTROY => {
                let _ = RemovePropW(hwnd, HOT);
                let _ = RemoveWindowSubclass(hwnd, Some(button_proc), 71);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, message, wparam, lparam)
    }
}
