// Included inside `status_bar.rs` via `mod status_bar_menu { include!("status_bar_menu.rs"); }`
// so both `ime-host-windows` and `cnime-status-bar-preview` compile it with zero changes to `main.rs`.

use std::cell::RefCell;
use std::mem::size_of;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use ime_preferences_windows::skins::{self, Color, SKIN_NAMES, SKINS, WindowCorner};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_WINDOW_CORNER_PREFERENCE, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DWMWCP_ROUND, DWMWCP_ROUNDSMALL, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CENTER, DT_LEFT, DT_NOPREFIX, DT_RIGHT,
    DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_DONTCARE, FW_BOLD,
    FW_NORMAL, GdiFlush, GetMonitorInfoW, HBITMAP, HDC, HFONT, HGDIOBJ, InvalidateRect,
    MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint, OUT_DEFAULT_PRECIS, PAINTSTRUCT,
    SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_LBUTTON,
    VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, GetClientRect,
    GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST, IDC_ARROW,
    IsWindow, KillTimer, LoadCursorW, MA_NOACTIVATE, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOOWNERZORDER, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    WINDOW_EX_STYLE, WM_CANCELMODE, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::typing_speed::{HISTORY_COLUMNS, SpeedSummary};

pub(super) const QUICK_MENU_WIDTH: i32 = 268;
pub(super) const SPEED_CARD_WIDTH: i32 = 264;
pub(super) const SPEED_CARD_HEIGHT: i32 = 138;

const MENU_UI_FONT: &str = "Microsoft YaHei UI";
const MENU_ASCII_FONT: &str = "Segoe UI";

const QUICK_MENU_CLASS: PCWSTR = w!("MaNongIme.StatusBarQuickMenu.v1");
const SPEED_CARD_CLASS: PCWSTR = w!("MaNongIme.StatusBarSpeedCard.v1");
const DISMISS_POLL_TIMER_ID: usize = 0x4D4E_5101;
const DISMISS_POLL_MS: u32 = 25;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum QuickMenuAction {
    ToggleMode,
    ToggleTraditional,
    TogglePunctuation,
    SelectSkin(u8),
    ToggleOrientation,
    ToggleCollapse,
    OpenPhrases,
    OpenSettings,
    ExitPreview,
}

#[derive(Clone, Debug)]
pub(super) struct QuickMenuModel {
    pub(super) skin: u8,
    pub(super) dark: bool,
    pub(super) chinese: bool,
    pub(super) traditional: bool,
    pub(super) supports_script_switch: bool,
    pub(super) full_width_punctuation: bool,
    pub(super) horizontal_candidates: bool,
    pub(super) expanded: bool,
    pub(super) can_open_settings: bool,
    pub(super) preview_mode: bool,
}

#[derive(Clone, Debug)]
pub(super) struct SpeedCardModel {
    pub(super) skin: u8,
    pub(super) dark: bool,
    pub(super) current_cpm: u32,
    pub(super) is_idle: bool,
    pub(super) summary: SpeedSummary,
    pub(super) samples: [u32; HISTORY_COLUMNS],
}

#[derive(Clone, Copy, Debug)]
struct HitEntry {
    rect: RECT,
    action: QuickMenuAction,
    enabled: bool,
}

#[derive(Clone, Copy, Debug)]
struct Rgb([f32; 3]);

impl Rgb {
    const fn from_color([r, g, b]: Color) -> Self {
        Self([r as f32, g as f32, b as f32])
    }

    fn mix(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self([
            self.0[0] + (other.0[0] - self.0[0]) * t,
            self.0[1] + (other.0[1] - self.0[1]) * t,
            self.0[2] + (other.0[2] - self.0[2]) * t,
        ])
    }

    fn ch(v: f32) -> u32 {
        v.round().clamp(0.0, 255.0) as u32
    }

    fn pixel(self) -> u32 {
        (Self::ch(self.0[0]) << 16) | (Self::ch(self.0[1]) << 8) | Self::ch(self.0[2])
    }

    fn colorref(self) -> COLORREF {
        COLORREF(Self::ch(self.0[0]) | (Self::ch(self.0[1]) << 8) | (Self::ch(self.0[2]) << 16))
    }
}

struct DibCanvas {
    dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    bits: *mut u32,
    width: i32,
    height: i32,
}

impl DibCanvas {
    fn create(target: HDC, width: i32, height: i32) -> Option<Self> {
        let width = width.max(1);
        let height = height.max(1);
        unsafe {
            let dc = CreateCompatibleDC(Some(target));
            if dc.is_invalid() {
                return None;
            }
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
            let mut bits = std::ptr::null_mut();
            let bitmap =
                match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                    Ok(bitmap) if !bits.is_null() => bitmap,
                    Ok(bitmap) => {
                        let _ = DeleteObject(HGDIOBJ(bitmap.0));
                        let _ = DeleteDC(dc);
                        return None;
                    }
                    Err(_) => {
                        let _ = DeleteDC(dc);
                        return None;
                    }
                };
            let old_bitmap = SelectObject(dc, HGDIOBJ(bitmap.0));
            SetBkMode(dc, TRANSPARENT);
            Some(Self {
                dc,
                bitmap,
                old_bitmap,
                bits: bits.cast(),
                width,
                height,
            })
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        let _ = unsafe { GdiFlush() };
        unsafe {
            std::slice::from_raw_parts_mut(
                self.bits,
                usize::try_from(self.width * self.height).unwrap_or(0),
            )
        }
    }

    fn fill(&mut self, color: Rgb) {
        self.pixels().fill(color.pixel());
    }

    fn shade(&mut self, bounds: [f32; 4], mut sample: impl FnMut(f32, f32) -> Option<(Rgb, f32)>) {
        let width = self.width;
        let x0 = (bounds[0].floor() as i32).max(0);
        let y0 = (bounds[1].floor() as i32).max(0);
        let x1 = (bounds[2].ceil() as i32).min(width);
        let y1 = (bounds[3].ceil() as i32).min(self.height);
        let pixels = self.pixels();
        for y in y0..y1 {
            let row = (y * width) as usize;
            for x in x0..x1 {
                let Some((color, alpha)) = sample(x as f32 + 0.5, y as f32 + 0.5) else {
                    continue;
                };
                if alpha <= 0.0 {
                    continue;
                }
                let px = &mut pixels[row + x as usize];
                *px = if alpha >= 1.0 {
                    color.pixel()
                } else {
                    let old = *px;
                    Rgb([
                        ((old >> 16) & 0xFF) as f32,
                        ((old >> 8) & 0xFF) as f32,
                        (old & 0xFF) as f32,
                    ])
                    .mix(color, alpha)
                    .pixel()
                };
            }
        }
    }

    fn round_rect(&mut self, rect: [f32; 4], radius: f32, fill: Rgb, border: Option<(Rgb, f32)>) {
        self.shade(
            [rect[0] - 1.0, rect[1] - 1.0, rect[2] + 1.0, rect[3] + 1.0],
            |x, y| {
                let d = sdf_round_rect(x, y, rect, radius);
                let fill_cov = (0.5 - d).clamp(0.0, 1.0);
                if fill_cov <= 0.0 {
                    return None;
                }
                if let Some((bcol, bw)) = border {
                    let inner = (0.5 - (d + bw)).clamp(0.0, 1.0);
                    let col = bcol.mix(fill, inner);
                    Some((col, fill_cov))
                } else {
                    Some((fill, fill_cov))
                }
            },
        );
    }

    fn disc(&mut self, cx: f32, cy: f32, radius: f32, fill: Rgb, ring: Option<(Rgb, f32)>) {
        let ext = radius + ring.map_or(1.5, |(_, w)| w + 1.5);
        self.shade([cx - ext, cy - ext, cx + ext, cy + ext], |x, y| {
            let dist = (x - cx).hypot(y - cy);
            let outer = radius + ring.map_or(0.0, |(_, w)| w);
            let cov = (0.5 - (dist - outer)).clamp(0.0, 1.0);
            if cov <= 0.0 {
                return None;
            }
            if let Some((rcol, _)) = ring {
                let inner = (0.5 - (dist - radius)).clamp(0.0, 1.0);
                Some((rcol.mix(fill, inner), cov))
            } else {
                Some((fill, cov))
            }
        });
    }

    fn line_segment(&mut self, p0: (f32, f32), p1: (f32, f32), thickness: f32, color: Rgb) {
        let half = (thickness * 0.5).max(0.6);
        let bounds = [
            p0.0.min(p1.0) - half - 1.5,
            p0.1.min(p1.1) - half - 1.5,
            p0.0.max(p1.0) + half + 1.5,
            p0.1.max(p1.1) + half + 1.5,
        ];
        let dx = p1.0 - p0.0;
        let dy = p1.1 - p0.1;
        let len_sq = dx * dx + dy * dy;
        self.shade(bounds, |x, y| {
            let t = if len_sq <= 1e-4 {
                0.0
            } else {
                (((x - p0.0) * dx + (y - p0.1) * dy) / len_sq).clamp(0.0, 1.0)
            };
            let px = p0.0 + dx * t;
            let py = p0.1 + dy * t;
            let dist = (x - px).hypot(y - py) - half;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            (cov > 0.0).then_some((color, cov))
        });
    }

    fn chevron_right(&mut self, cx: f32, cy: f32, half_h: f32, width: f32, thickness: f32, color: Rgb) {
        let left = cx - width * 0.5;
        let right = cx + width * 0.5;
        self.line_segment((left, cy - half_h), (right, cy), thickness, color);
        self.line_segment((right, cy), (left, cy + half_h), thickness, color);
    }

    fn fill_rect_px(&mut self, r: [i32; 4], color: Rgb) {
        let x0 = r[0].max(0);
        let y0 = r[1].max(0);
        let x1 = r[2].min(self.width);
        let y1 = r[3].min(self.height);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let px = color.pixel();
        let w = self.width;
        let pixels = self.pixels();
        for y in y0..y1 {
            let row = (y * w) as usize;
            pixels[row + x0 as usize..row + x1 as usize].fill(px);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        text: &str,
        rect: RECT,
        dpi: u32,
        logical_size: i32,
        weight: i32,
        color: Rgb,
        family: &str,
        align: DRAW_TEXT_FORMAT,
    ) {
        if text.is_empty() || rect.right <= rect.left || rect.bottom <= rect.top {
            return;
        }
        let font = create_font(family, logical_size, dpi, weight);
        if font.is_invalid() {
            return;
        }
        let mut utf16: Vec<u16> = text.encode_utf16().collect();
        let mut r = rect;
        unsafe {
            let old = SelectObject(self.dc, HGDIOBJ(font.0));
            SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, color.colorref());
            DrawTextW(
                self.dc,
                &mut utf16,
                &mut r,
                align | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(self.dc, old);
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
    }

    fn present(&self, target: HDC) {
        let _ = unsafe {
            BitBlt(
                target,
                0,
                0,
                self.width,
                self.height,
                Some(self.dc),
                0,
                0,
                SRCCOPY,
            )
        };
    }
}

impl Drop for DibCanvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bitmap);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

fn sdf_round_rect(x: f32, y: f32, rect: [f32; 4], radius: f32) -> f32 {
    let [x0, y0, x1, y1] = rect;
    let hw = (x1 - x0) * 0.5;
    let hh = (y1 - y0) * 0.5;
    let r = radius.min(hw).min(hh).max(0.0);
    let qx = (x - (x0 + x1) * 0.5).abs() - (hw - r);
    let qy = (y - (y0 + y1) * 0.5).abs() - (hh - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

fn create_font(family: &str, logical_size: i32, dpi: u32, weight: i32) -> HFONT {
    // Keep popup UI chrome on crisp native-hinted system weights (400 Regular / 700 Bold)
    // so small labels never suffer GDI synthetic-bold smearing at 96 DPI.
    let native_weight = if weight >= 600 {
        FW_BOLD.0 as i32
    } else {
        FW_NORMAL.0 as i32
    };
    let mut wide: Vec<u16> = family.encode_utf16().take(31).collect();
    wide.push(0);
    let height = -scale_px(logical_size, dpi).max(8);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            native_weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            u32::from(DEFAULT_PITCH.0) | u32::from(FF_DONTCARE.0),
            PCWSTR(wide.as_ptr()),
        )
    }
}

/// Distinct dual-tone swatch `(outer_surface, inner_accent)` per built-in skin so all 4 skins
/// are immediately recognizable and match Settings + macOS 1:1 in both Light and Dark themes.
fn skin_swatch_colors(skin_id: u8, dark: bool) -> (Rgb, Rgb) {
    let tone = skins::skin(skin_id).tone(dark);
    let outer = Rgb::from_color(tone.candidate.map_or(tone.toolbar.surface, |c| c.surface));
    let inner = match skin_id {
        0 => Rgb::from_color(if dark { [0xF2, 0xCE, 0x86] } else { [0x2B, 0x5B, 0x9E] }),
        1 => Rgb::from_color(if dark { [0x9C, 0xA3, 0xAF] } else { [0x71, 0x71, 0x7A] }),
        2 => Rgb::from_color(if dark { [0x60, 0xA5, 0xFA] } else { [0x1D, 0x5F, 0xD6] }),
        _ => Rgb::from_color([0xD4, 0x55, 0x2B]),
    };
    (outer, inner)
}

fn scale_px(value: i32, dpi: u32) -> i32 {
    ((i64::from(value) * i64::from(dpi.max(48)) + 48) / 96).clamp(0, i64::from(i32::MAX)) as i32
}

fn unscale_px(value: i32, dpi: u32) -> i32 {
    ((i64::from(value) * 96 + i64::from(dpi.max(48) / 2)) / i64::from(dpi.max(48))) as i32
}

const fn lrect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}

fn srect(r: RECT, dpi: u32) -> RECT {
    RECT {
        left: scale_px(r.left, dpi),
        top: scale_px(r.top, dpi),
        right: scale_px(r.right, dpi),
        bottom: scale_px(r.bottom, dpi),
    }
}

fn rcontains(r: RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

pub(super) fn quick_menu_height(preview_mode: bool) -> i32 {
    if preview_mode { 315 } else { 282 }
}

fn build_menu_hits(model: &QuickMenuModel) -> Vec<HitEntry> {
    let mut hits = Vec::with_capacity(12);
    // Top 3 status capsules (width 268, padding 12 -> 244 available, 3 cols of 78 with 5 gap)
    let pill_w = 78;
    let pill_gap = 5;
    let pill_top = 12;
    let pill_bottom = 60;
    let pills = [
        (QuickMenuAction::ToggleMode, true),
        (
            QuickMenuAction::ToggleTraditional,
            model.supports_script_switch,
        ),
        (QuickMenuAction::TogglePunctuation, true),
    ];
    for (i, (action, enabled)) in pills.into_iter().enumerate() {
        let left = 12 + (pill_w + pill_gap) * i as i32;
        hits.push(HitEntry {
            rect: lrect(left, pill_top, left + pill_w, pill_bottom),
            action,
            enabled,
        });
    }
    // Middle 4 skin swatches (y = 78..128)
    let skin_left = 54;
    let skin_w = 50;
    let skin_gap = 2;
    for skin_id in 0..SKINS {
        let left = skin_left + (skin_w + skin_gap) * i32::from(skin_id);
        hits.push(HitEntry {
            rect: lrect(left, 78, left + skin_w, 128),
            action: QuickMenuAction::SelectSkin(skin_id),
            enabled: true,
        });
    }
    // Bottom 4 high-frequency commands (y = 142.., row height 31pt + 2pt gap)
    let mut y = 142;
    let row_h = 31;
    let commands = [
        (QuickMenuAction::ToggleOrientation, true),
        (QuickMenuAction::ToggleCollapse, true),
        (QuickMenuAction::OpenPhrases, model.can_open_settings),
        (QuickMenuAction::OpenSettings, model.can_open_settings),
    ];
    for (action, enabled) in commands {
        hits.push(HitEntry {
            rect: lrect(8, y, QUICK_MENU_WIDTH - 8, y + row_h),
            action,
            enabled,
        });
        y += row_h + 2;
    }
    if model.preview_mode {
        hits.push(HitEntry {
            rect: lrect(8, y, QUICK_MENU_WIDTH - 8, y + row_h),
            action: QuickMenuAction::ExitPreview,
            enabled: true,
        });
    }
    hits
}

pub(super) fn hit_test_quick_menu(
    model: &QuickMenuModel,
    logical_point: POINT,
) -> Option<QuickMenuAction> {
    build_menu_hits(model)
        .into_iter()
        .find(|entry| entry.enabled && rcontains(entry.rect, logical_point))
        .map(|entry| entry.action)
}

pub(super) fn paint_quick_menu_surface(
    target: HDC,
    client: RECT,
    dpi: u32,
    model: &QuickMenuModel,
    hovered: Option<QuickMenuAction>,
) {
    let w = client.right.saturating_sub(client.left).max(1);
    let h = client.bottom.saturating_sub(client.top).max(1);
    let Some(mut canvas) = DibCanvas::create(target, w, h) else {
        return;
    };
    let skin_def = skins::skin(model.skin);
    let tone = skin_def.tone(model.dark);
    let surface = Rgb::from_color(tone.toolbar.surface);
    let border = Rgb::from_color(tone.toolbar.border);
    let text = Rgb::from_color(tone.toolbar.text);
    let muted = Rgb::from_color(
        tone.candidate
            .map_or(tone.toolbar.tools, |c| c.muted),
    );
    let sep = Rgb::from_color(tone.toolbar.separator);
    let hover_bg = Rgb::from_color(tone.toolbar.hover);
    let active_pill_bg = Rgb::from_color(
        tone.candidate
            .map_or(tone.toolbar.hover, |c| c.selected),
    );
    let active_pill_text = Rgb::from_color(
        tone.candidate
            .map_or(tone.toolbar.text, |c| c.selected_text),
    );
    let accent = Rgb::from_color(
        tone.candidate
            .map_or(tone.toolbar.text, |c| c.selection_indicator),
    );
    let badge_cn = tone
        .toolbar
        .badge
        .map_or((accent, surface), |(f, t)| (Rgb::from_color(f), Rgb::from_color(t)));
    let badge_en = tone
        .toolbar
        .badge_en
        .map_or((hover_bg, text), |(f, t)| (Rgb::from_color(f), Rgb::from_color(t)));

    let scale = dpi as f32 / 96.0;
    // Flush surface so Windows 11 DWM handles the rounded outer clip + `DWMWA_BORDER_COLOR`
    // cleanly without any inner-vs-outer corner mismatch; draw crisp 1px edge for square Ink skin.
    canvas.fill(surface);
    if skin_def.shape.window == WindowCorner::Square {
        let edge = (scale.round() as i32).max(1);
        canvas.fill_rect_px([0, 0, w, edge], border);
        canvas.fill_rect_px([0, h - edge, w, h], border);
        canvas.fill_rect_px([0, 0, edge, h], border);
        canvas.fill_rect_px([w - edge, 0, w, h], border);
    }

    let hits = build_menu_hits(model);
    let pill_r = if skin_def.shape.window == WindowCorner::Square {
        3.0 * scale
    } else {
        7.0 * scale
    };

    // 1. Top 3 status capsules
    let pill_specs = [
        (
            QuickMenuAction::ToggleMode,
            if model.chinese { "中文" } else { "英文" },
            "Shift",
            model.chinese,
            true,
            true,
        ),
        (
            QuickMenuAction::ToggleTraditional,
            if model.traditional { "繁體" } else { "简体" },
            "简繁",
            model.traditional,
            model.supports_script_switch,
            false,
        ),
        (
            QuickMenuAction::TogglePunctuation,
            if model.full_width_punctuation { "，。" } else { ", ." },
            "标点",
            model.full_width_punctuation,
            true,
            false,
        ),
    ];
    for (action, title, sub, active, enabled, is_mode) in pill_specs {
        let Some(entry) = hits.iter().find(|e| e.action == action) else {
            continue;
        };
        let sr = srect(entry.rect, dpi);
        let is_hover = hovered == Some(action) && enabled;
        let (bg, fg, sub_fg, bdr) = if is_mode {
            let (bf, bt) = if active { badge_cn } else { badge_en };
            let bg = if is_hover { bf.mix(text, 0.08) } else { bf };
            (bg, bt, bt.mix(bg, 0.20), None)
        } else if active && enabled {
            let bg = if is_hover {
                active_pill_bg.mix(text, 0.06)
            } else {
                active_pill_bg
            };
            let stroke = if is_hover {
                border.mix(text, 0.25)
            } else {
                border
            };
            (
                bg,
                active_pill_text,
                muted.mix(active_pill_text, 0.25),
                Some((stroke, (1.0 * scale).max(1.0))),
            )
        } else {
            let bg = if is_hover {
                hover_bg
            } else {
                surface.mix(border, 0.22)
            };
            let fg = if enabled { text } else { muted };
            (bg, fg, muted, Some((border, (1.0 * scale).max(1.0))))
        };
        canvas.round_rect(
            [sr.left as f32, sr.top as f32, sr.right as f32, sr.bottom as f32],
            pill_r,
            bg,
            bdr,
        );
        let mid_y = sr.top + (sr.bottom - sr.top) * 56 / 100;
        let is_punct = action == QuickMenuAction::TogglePunctuation;
        if is_punct && model.full_width_punctuation {
            // Optically center `，` and `。` side-by-side and lift slightly so they match `中文`/`简体`.
            let lift = scale_px(3, dpi).max(2);
            let cx = (sr.left + sr.right) / 2;
            let top = sr.top + scale_px(3, dpi) - lift;
            let bot = mid_y - lift;
            canvas.draw_text(
                "，",
                RECT {
                    left: sr.left + scale_px(10, dpi),
                    top,
                    right: cx + scale_px(5, dpi),
                    bottom: bot,
                },
                dpi,
                14,
                FW_BOLD.0 as i32,
                fg,
                MENU_UI_FONT,
                DT_CENTER,
            );
            canvas.draw_text(
                "。",
                RECT {
                    left: cx - scale_px(3, dpi),
                    top,
                    right: sr.right - scale_px(10, dpi),
                    bottom: bot,
                },
                dpi,
                14,
                FW_BOLD.0 as i32,
                fg,
                MENU_UI_FONT,
                DT_CENTER,
            );
        } else {
            let lift = if is_punct { scale_px(2, dpi) } else { 0 };
            canvas.draw_text(
                title,
                RECT {
                    left: sr.left,
                    top: sr.top + scale_px(4, dpi) - lift,
                    right: sr.right,
                    bottom: mid_y - lift,
                },
                dpi,
                14,
                FW_BOLD.0 as i32,
                fg,
                if is_punct { MENU_ASCII_FONT } else { MENU_UI_FONT },
                DT_CENTER,
            );
        }
        canvas.draw_text(
            sub,
            RECT {
                left: sr.left,
                top: mid_y - scale_px(1, dpi),
                right: sr.right,
                bottom: sr.bottom - scale_px(3, dpi),
            },
            dpi,
            11,
            FW_NORMAL.0 as i32,
            sub_fg,
            if is_mode { MENU_ASCII_FONT } else { MENU_UI_FONT },
            DT_CENTER,
        );
    }

    // Divider 1
    let line_h = (scale.round() as i32).max(1);
    let div1_y = scale_px(69, dpi);
    canvas.fill_rect_px(
        [scale_px(12, dpi), div1_y, w - scale_px(12, dpi), div1_y + line_h],
        sep,
    );

    // 2. Skin quick-switch strip
    canvas.draw_text(
        "皮肤",
        srect(lrect(14, 78, 52, 128), dpi),
        dpi,
        12,
        FW_NORMAL.0 as i32,
        muted,
        MENU_UI_FONT,
        DT_LEFT,
    );
    const SHORT_SKIN_NAMES: [&str; SKINS as usize] = ["奶油", "素色", "霜蓝", "墨白"];
    for skin_id in 0..SKINS {
        let action = QuickMenuAction::SelectSkin(skin_id);
        let Some(entry) = hits.iter().find(|e| e.action == action) else {
            continue;
        };
        let sr = srect(entry.rect, dpi);
        let selected = model.skin == skin_id;
        let is_hover = hovered == Some(action);
        if selected || is_hover {
            canvas.round_rect(
                [sr.left as f32, sr.top as f32, sr.right as f32, sr.bottom as f32],
                6.0 * scale,
                if selected { active_pill_bg } else { hover_bg },
                selected.then_some((accent, (1.2 * scale).max(1.0))),
            );
        }
        let (outer_col, inner_col) = skin_swatch_colors(skin_id, model.dark);
        let dot_cx = (sr.left + sr.right) as f32 * 0.5;
        let dot_cy = sr.top as f32 + 16.5 * scale;
        let outer_r = 9.0 * scale;
        let ring = if selected {
            Some((accent, 1.6 * scale))
        } else {
            Some((border.mix(text, 0.18), 1.0 * scale))
        };
        canvas.disc(dot_cx, dot_cy, outer_r, outer_col, ring);
        canvas.disc(dot_cx, dot_cy, 4.2 * scale, inner_col, None);
        let label = SHORT_SKIN_NAMES
            .get(usize::from(skin_id))
            .copied()
            .unwrap_or(SKIN_NAMES[usize::from(skin_id)]);
        canvas.draw_text(
            label,
            RECT {
                left: sr.left,
                top: sr.top + scale_px(29, dpi),
                right: sr.right,
                bottom: sr.bottom - scale_px(2, dpi),
            },
            dpi,
            12,
            if selected {
                FW_BOLD.0 as i32
            } else {
                FW_NORMAL.0 as i32
            },
            if selected { active_pill_text } else { text },
            MENU_UI_FONT,
            DT_CENTER,
        );
    }

    // Divider 2
    let div2_y = scale_px(135, dpi);
    canvas.fill_rect_px(
        [scale_px(12, dpi), div2_y, w - scale_px(12, dpi), div2_y + line_h],
        sep,
    );

    // 3. Bottom 4 high-frequency commands (+ ExitPreview in preview mode)
    let cmd_specs: [(QuickMenuAction, &str, Option<&str>, bool); 5] = [
        (
            QuickMenuAction::ToggleOrientation,
            if model.horizontal_candidates {
                "切换为竖排候选"
            } else {
                "切换为横排候选"
            },
            Some(if model.horizontal_candidates {
                "当前横排"
            } else {
                "当前竖排"
            }),
            false,
        ),
        (
            QuickMenuAction::ToggleCollapse,
            if model.expanded {
                "收起为极简微豆"
            } else {
                "展开完整托盘"
            },
            Some(if model.expanded { "微豆" } else { "展开" }),
            false,
        ),
        (QuickMenuAction::OpenPhrases, "自定义短语库", None, true),
        (QuickMenuAction::OpenSettings, "打开设置中心…", None, true),
        (QuickMenuAction::ExitPreview, "退出预览", None, false),
    ];
    let item_r = if skin_def.shape.window == WindowCorner::Square {
        3.0 * scale
    } else {
        6.0 * scale
    };
    for (action, label, hint, has_chevron) in cmd_specs {
        let Some(entry) = hits.iter().find(|e| e.action == action) else {
            continue;
        };
        let sr = srect(entry.rect, dpi);
        if hovered == Some(action) && entry.enabled {
            canvas.round_rect(
                [sr.left as f32, sr.top as f32, sr.right as f32, sr.bottom as f32],
                item_r,
                hover_bg,
                None,
            );
        }
        let fg = if entry.enabled { text } else { muted };
        canvas.draw_text(
            label,
            RECT {
                left: sr.left + scale_px(10, dpi),
                top: sr.top,
                right: sr.right - scale_px(72, dpi),
                bottom: sr.bottom,
            },
            dpi,
            13,
            FW_NORMAL.0 as i32,
            fg,
            MENU_UI_FONT,
            DT_LEFT,
        );
        if let Some(hint_text) = hint {
            canvas.draw_text(
                hint_text,
                RECT {
                    left: sr.right - scale_px(76, dpi),
                    top: sr.top,
                    right: sr.right - scale_px(10, dpi),
                    bottom: sr.bottom,
                },
                dpi,
                12,
                FW_NORMAL.0 as i32,
                muted,
                MENU_UI_FONT,
                DT_RIGHT,
            );
        } else if has_chevron {
            let cy = (sr.top + sr.bottom) as f32 * 0.5;
            let cx = sr.right as f32 - 14.0 * scale;
            canvas.chevron_right(
                cx,
                cy,
                4.2 * scale,
                4.2 * scale,
                (1.4 * scale).max(1.2),
                muted,
            );
        }
    }

    canvas.present(target);
}

pub(super) fn paint_speed_card_surface(
    target: HDC,
    client: RECT,
    dpi: u32,
    model: &SpeedCardModel,
) {
    let w = client.right.saturating_sub(client.left).max(1);
    let h = client.bottom.saturating_sub(client.top).max(1);
    let Some(mut canvas) = DibCanvas::create(target, w, h) else {
        return;
    };
    let skin_def = skins::skin(model.skin);
    let tone = skin_def.tone(model.dark);
    let surface = Rgb::from_color(tone.toolbar.surface);
    let border = Rgb::from_color(tone.toolbar.border);
    let text = Rgb::from_color(tone.toolbar.text);
    let muted = Rgb::from_color(
        tone.candidate
            .map_or(tone.toolbar.tools, |c| c.muted),
    );
    let sep = Rgb::from_color(tone.toolbar.separator);
    let accent = Rgb::from_color(
        tone.candidate
            .map_or(tone.toolbar.text, |c| c.selection_indicator),
    );
    let chart_bg = surface.mix(border, if model.dark { 0.28 } else { 0.22 });
    let scale = dpi as f32 / 96.0;

    canvas.fill(surface);
    if skin_def.shape.window == WindowCorner::Square {
        let edge = (scale.round() as i32).max(1);
        canvas.fill_rect_px([0, 0, w, edge], border);
        canvas.fill_rect_px([0, h - edge, w, h], border);
        canvas.fill_rect_px([0, 0, edge, h], border);
        canvas.fill_rect_px([w - edge, 0, w, h], border);
    }

    // Header: title + current CPM
    canvas.draw_text(
        "今日输入测速",
        srect(lrect(12, 8, 140, 28), dpi),
        dpi,
        12,
        FW_BOLD.0 as i32,
        text,
        MENU_UI_FONT,
        DT_LEFT,
    );
    let live_text = if model.is_idle {
        "-- 字/分".to_owned()
    } else {
        format!("{} 字/分", model.current_cpm)
    };
    canvas.draw_text(
        &live_text,
        srect(lrect(142, 8, SPEED_CARD_WIDTH - 12, 28), dpi),
        dpi,
        12,
        FW_BOLD.0 as i32,
        accent,
        MENU_UI_FONT,
        DT_RIGHT,
    );

    let line_h = (scale.round() as i32).max(1);
    let div_y = scale_px(32, dpi);
    canvas.fill_rect_px(
        [scale_px(12, dpi), div_y, w - scale_px(12, dpi), div_y + line_h],
        sep,
    );

    // 4-stat compact grid (2 x 2) with generous 12pt center gutter
    let minutes = model.summary.today.active_ms / 60_000;
    let active_label = if model.summary.today.active_ms == 0 {
        "0 分钟".to_owned()
    } else if minutes == 0 {
        "<1 分钟".to_owned()
    } else {
        format!("{minutes} 分钟")
    };
    let units_label = format!("{} 字", format_thousands(model.summary.today.units));
    let today_best = format!("{} 字/分", model.summary.today.best_cpm);
    let history_best = format!("{} 字/分", model.summary.best_cpm);

    let stats = [
        (lrect(12, 37, 126, 57), "今日字数", units_label.as_str()),
        (lrect(138, 37, SPEED_CARD_WIDTH - 12, 57), "有效时长", active_label.as_str()),
        (lrect(12, 59, 126, 79), "今日峰值", today_best.as_str()),
        (lrect(138, 59, SPEED_CARD_WIDTH - 12, 79), "历史最高", history_best.as_str()),
    ];
    for (area, k, v) in stats {
        let sr = srect(area, dpi);
        let split = sr.left + scale_px(52, dpi);
        canvas.draw_text(
            k,
            RECT {
                left: sr.left,
                top: sr.top,
                right: split,
                bottom: sr.bottom,
            },
            dpi,
            12,
            FW_NORMAL.0 as i32,
            muted,
            MENU_UI_FONT,
            DT_LEFT,
        );
        canvas.draw_text(
            v,
            RECT {
                left: split,
                top: sr.top,
                right: sr.right,
                bottom: sr.bottom,
            },
            dpi,
            12,
            FW_BOLD.0 as i32,
            text,
            MENU_UI_FONT,
            DT_RIGHT,
        );
    }

    // 15-sample sparkline box (y = 86..126)
    let chart = srect(lrect(12, 86, SPEED_CARD_WIDTH - 12, 126), dpi);
    canvas.round_rect(
        [
            chart.left as f32,
            chart.top as f32,
            chart.right as f32,
            chart.bottom as f32,
        ],
        6.0 * scale,
        chart_bg,
        None,
    );
    let pad_x = 8.0 * scale;
    let pad_y = 6.0 * scale;
    let x0 = chart.left as f32 + pad_x;
    let x1 = chart.right as f32 - pad_x;
    let y0 = chart.top as f32 + pad_y;
    let y1 = chart.bottom as f32 - pad_y;
    let max_sample = model
        .samples
        .iter()
        .copied()
        .max()
        .unwrap_or(0)
        .max(model.summary.today.best_cpm)
        .max(60) as f32;
    let count = model.samples.len().max(2);
    let mut pts = Vec::with_capacity(count);
    for (i, &val) in model.samples.iter().enumerate() {
        let tx = i as f32 / (count - 1) as f32;
        let ty = (val as f32 / max_sample).clamp(0.0, 1.0);
        pts.push((x0 + (x1 - x0) * tx, y1 - (y1 - y0) * ty));
    }
    let bar_w = ((x1 - x0) / count as f32 * 0.45).max(2.0 * scale);
    let bar_col = accent.mix(chart_bg, 0.65);
    for &(px, py) in &pts {
        if y1 - py > 0.8 {
            canvas.round_rect(
                [px - bar_w * 0.5, py, px + bar_w * 0.5, y1],
                1.2 * scale,
                bar_col,
                None,
            );
        }
    }
    for pair in pts.windows(2) {
        canvas.line_segment(pair[0], pair[1], (1.8 * scale).max(1.2), accent);
    }
    if let Some(&(lx, ly)) = pts.last() {
        canvas.disc(lx, ly, 2.6 * scale, accent, Some((surface, 1.0 * scale)));
    }

    canvas.present(target);
}

fn format_thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PopupAlignX {
    /// Align right edge to `anchor.x` when on the right half of the work area (quick menu).
    AutoRightEdge,
    /// Center horizontally over the `exclude` rect (or around `anchor.x`) without secondary shift (speed micro-card).
    Centered,
}

pub(super) fn place_popup_near_anchor(
    anchor: POINT,
    exclude: Option<RECT>,
    width: i32,
    height: i32,
    work: RECT,
    align_x: PopupAlignX,
) -> POINT {
    let mut x = anchor.x;
    let mut y = anchor.y;
    if let Some(ex) = exclude {
        let gap = 6;
        // Prefer above when toolbar sits in the lower half of the work area.
        let work_mid_y = work.top + (work.bottom - work.top) / 2;
        let ex_mid_y = ex.top + (ex.bottom - ex.top) / 2;
        if ex_mid_y >= work_mid_y {
            y = ex.top - height - gap;
            if y < work.top {
                y = ex.bottom + gap;
            }
        } else {
            y = ex.bottom + gap;
            if y + height > work.bottom {
                y = ex.top - height - gap;
            }
        }
        match align_x {
            PopupAlignX::AutoRightEdge => {
                let work_mid_x = work.left + (work.right - work.left) / 2;
                if anchor.x >= work_mid_x {
                    x = anchor.x - width;
                }
            }
            PopupAlignX::Centered => {
                let ex_center_x = ex.left + (ex.right - ex.left) / 2;
                x = ex_center_x - width / 2;
            }
        }
    } else {
        match align_x {
            PopupAlignX::AutoRightEdge => {
                if x + width > work.right {
                    x = anchor.x - width;
                }
            }
            PopupAlignX::Centered => {
                x = anchor.x - width / 2;
            }
        }
        if y + height > work.bottom {
            y = anchor.y - height;
        }
    }
    let max_x = work.right.saturating_sub(width).max(work.left);
    let max_y = work.bottom.saturating_sub(height).max(work.top);
    POINT {
        x: x.clamp(work.left, max_x),
        y: y.clamp(work.top, max_y),
    }
}

struct MenuInner {
    owner: HWND,
    model: QuickMenuModel,
    hovered: Option<QuickMenuAction>,
    dpi: u32,
    on_action: Rc<dyn Fn(QuickMenuAction)>,
    on_close: Rc<dyn Fn()>,
    initial_fg: HWND,
    prev_mouse_down: bool,
    prev_esc_down: bool,
    closed: bool,
}

pub(super) struct QuickMenuPopup {
    hwnd: HWND,
    inner: Rc<RefCell<MenuInner>>,
}

impl QuickMenuPopup {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn show(
        instance: HINSTANCE,
        owner: HWND,
        anchor: POINT,
        exclude: Option<RECT>,
        dpi: u32,
        model: QuickMenuModel,
        on_action: impl Fn(QuickMenuAction) + 'static,
        on_close: impl Fn() + 'static,
    ) -> Option<Self> {
        ensure_popup_class(instance, QUICK_MENU_CLASS, quick_menu_wnd_proc)?;
        let logical_h = quick_menu_height(model.preview_mode);
        let width = scale_px(QUICK_MENU_WIDTH, dpi);
        let height = scale_px(logical_h, dpi);
        let work = monitor_work_area(anchor);
        let origin = place_popup_near_anchor(
            anchor,
            exclude,
            width,
            height,
            work,
            PopupAlignX::AutoRightEdge,
        );
        let initial_fg = unsafe { GetForegroundWindow() };
        let inner = Rc::new(RefCell::new(MenuInner {
            owner,
            model,
            hovered: None,
            dpi,
            on_action: Rc::new(on_action),
            on_close: Rc::new(on_close),
            initial_fg,
            prev_mouse_down: mouse_buttons_down(),
            prev_esc_down: esc_key_down(),
            closed: false,
        }));
        let param = Rc::as_ptr(&inner).cast();
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0),
                QUICK_MENU_CLASS,
                w!(""),
                WS_POPUP,
                origin.x,
                origin.y,
                width,
                height,
                None,
                None,
                Some(instance),
                Some(param),
            )
        }
        .ok()?;
        apply_popup_frame(hwnd, inner.borrow().model.skin, inner.borrow().model.dark);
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
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        let _ = unsafe { SetTimer(Some(hwnd), DISMISS_POLL_TIMER_ID, DISMISS_POLL_MS, None) };
        Some(Self { hwnd, inner })
    }

    pub(super) fn update_model(&self, model: QuickMenuModel) {
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            let skin = model.skin;
            let dark = model.dark;
            inner.model = model;
            apply_popup_frame(self.hwnd, skin, dark);
        }
        if unsafe { IsWindow(Some(self.hwnd)) }.as_bool() {
            let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
        }
    }

    pub(super) fn is_open(&self) -> bool {
        unsafe { IsWindow(Some(self.hwnd)) }.as_bool() && !self.inner.borrow().closed
    }

    pub(super) fn close(&self) {
        if unsafe { IsWindow(Some(self.hwnd)) }.as_bool() {
            let _ = unsafe { KillTimer(Some(self.hwnd), DISMISS_POLL_TIMER_ID) };
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

impl Drop for QuickMenuPopup {
    fn drop(&mut self) {
        self.close();
    }
}

struct SpeedCardInner {
    model: SpeedCardModel,
    dpi: u32,
}

pub(super) struct SpeedCardPopup {
    hwnd: HWND,
    inner: Rc<RefCell<SpeedCardInner>>,
}

impl SpeedCardPopup {
    pub(super) fn show(
        instance: HINSTANCE,
        anchor_rect: RECT,
        dpi: u32,
        model: SpeedCardModel,
    ) -> Option<Self> {
        ensure_popup_class(instance, SPEED_CARD_CLASS, speed_card_wnd_proc)?;
        let width = scale_px(SPEED_CARD_WIDTH, dpi);
        let height = scale_px(SPEED_CARD_HEIGHT, dpi);
        let center = POINT {
            x: (anchor_rect.left + anchor_rect.right) / 2,
            y: anchor_rect.top,
        };
        let work = monitor_work_area(center);
        let origin = place_popup_near_anchor(
            center,
            Some(anchor_rect),
            width,
            height,
            work,
            PopupAlignX::Centered,
        );
        let skin = model.skin;
        let dark = model.dark;
        let inner = Rc::new(RefCell::new(SpeedCardInner { model, dpi }));
        let param = Rc::as_ptr(&inner).cast();
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(WS_EX_NOACTIVATE.0 | WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0),
                SPEED_CARD_CLASS,
                w!(""),
                WS_POPUP,
                origin.x,
                origin.y,
                width,
                height,
                None,
                None,
                Some(instance),
                Some(param),
            )
        }
        .ok()?;
        apply_popup_frame(hwnd, skin, dark);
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
        let _ = unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
        Some(Self { hwnd, inner })
    }

    pub(super) fn update(&self, model: SpeedCardModel) {
        let (skin, dark) = (model.skin, model.dark);
        if let Ok(mut inner) = self.inner.try_borrow_mut() {
            inner.model = model;
        }
        if unsafe { IsWindow(Some(self.hwnd)) }.as_bool() {
            apply_popup_frame(self.hwnd, skin, dark);
            let _ = unsafe { InvalidateRect(Some(self.hwnd), None, false) };
        }
    }

    pub(super) fn hide(&self) {
        if unsafe { IsWindow(Some(self.hwnd)) }.as_bool() {
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

impl Drop for SpeedCardPopup {
    fn drop(&mut self) {
        self.hide();
    }
}

fn ensure_popup_class(
    instance: HINSTANCE,
    class_name: PCWSTR,
    wnd_proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> Option<()> {
    let class = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
        lpszClassName: class_name,
        ..Default::default()
    };
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        let err = std::io::Error::last_os_error();
        // ERROR_CLASS_ALREADY_EXISTS = 1410
        if err.raw_os_error() != Some(1410) {
            return None;
        }
    }
    Some(())
}

fn apply_popup_frame(hwnd: HWND, skin_id: u8, dark: bool) {
    let skin = skins::skin(skin_id);
    let pref = match skin.shape.window {
        WindowCorner::Square => DWMWCP_DONOTROUND,
        WindowCorner::RoundSmall => DWMWCP_ROUNDSMALL,
        WindowCorner::Round => DWMWCP_ROUND,
    };
    let pref = DWM_WINDOW_CORNER_PREFERENCE(pref.0);
    let border = Rgb::from_color(skin.tone(dark).toolbar.border).colorref();
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const pref).cast(),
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

fn monitor_work_area(point: POINT) -> RECT {
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(40),
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        info.rcWork
    } else {
        lrect(0, 0, 1920, 1040)
    }
}

fn mouse_buttons_down() -> bool {
    unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) < 0 || GetAsyncKeyState(i32::from(VK_RBUTTON.0)) < 0 }
}

fn esc_key_down() -> bool {
    unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) < 0 }
}

fn popup_client_point(lparam: LPARAM) -> POINT {
    let packed = lparam.0 as u32;
    POINT {
        x: (packed & 0xffff) as i16 as i32,
        y: (packed >> 16) as i16 as i32,
    }
}

unsafe extern "system" fn quick_menu_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        quick_menu_wnd_proc_inner(hwnd, message, wparam, lparam)
    })) {
        Ok(res) => res,
        Err(_) => LRESULT(0),
    }
}

unsafe fn quick_menu_wnd_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let ptr = create.lpCreateParams.cast::<RefCell<MenuInner>>().cast_const();
        if !ptr.is_null() {
            unsafe { Rc::increment_strong_count(ptr) };
        }
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize) };
        return LRESULT(1);
    }
    if message == WM_NCDESTROY {
        let _ = unsafe { KillTimer(Some(hwnd), DISMISS_POLL_TIMER_ID) };
        let ptr =
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const RefCell<MenuInner>;
        if !ptr.is_null() {
            let rc = unsafe { Rc::from_raw(ptr) };
            let notify_close = if let Ok(mut inner) = rc.try_borrow_mut() {
                if !inner.closed {
                    inner.closed = true;
                    Some(Rc::clone(&inner.on_close))
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(on_close) = notify_close {
                on_close();
            }
            drop(rc);
        }
        return LRESULT(0);
    }
    match message {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => return LRESULT(1),
        WM_CANCELMODE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            return LRESULT(0);
        }
        _ => {}
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<MenuInner>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    let rc = unsafe {
        Rc::increment_strong_count(ptr);
        Rc::from_raw(ptr)
    };
    match message {
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let dc = unsafe { BeginPaint(hwnd, &mut ps) };
            if !dc.is_invalid() {
                let mut client = RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &mut client) };
                if let Ok(inner) = rc.try_borrow() {
                    paint_quick_menu_surface(dc, client, inner.dpi, &inner.model, inner.hovered);
                }
                let _ = unsafe { EndPaint(hwnd, &ps) };
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let pt = popup_client_point(lparam);
            let mut changed = false;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                let logical = POINT {
                    x: unscale_px(pt.x, inner.dpi),
                    y: unscale_px(pt.y, inner.dpi),
                };
                let next = hit_test_quick_menu(&inner.model, logical);
                if inner.hovered != next {
                    inner.hovered = next;
                    changed = true;
                }
            }
            if changed {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = unsafe { TrackMouseEvent(&raw mut tme) };
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut inner) = rc.try_borrow_mut()
                && inner.hovered.take().is_some()
            {
                let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => LRESULT(0),
        WM_LBUTTONUP => {
            let pt = popup_client_point(lparam);
            let hit = rc.try_borrow().ok().and_then(|inner| {
                let logical = POINT {
                    x: unscale_px(pt.x, inner.dpi),
                    y: unscale_px(pt.y, inner.dpi),
                };
                hit_test_quick_menu(&inner.model, logical)
            });
            if let Some(action) = hit {
                let should_close = matches!(
                    action,
                    QuickMenuAction::ToggleOrientation
                        | QuickMenuAction::ToggleCollapse
                        | QuickMenuAction::OpenPhrases
                        | QuickMenuAction::OpenSettings
                        | QuickMenuAction::ExitPreview
                );
                let cb = Rc::clone(&rc.borrow().on_action);
                cb(action);
                if should_close {
                    let _ = unsafe { DestroyWindow(hwnd) };
                }
            }
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == DISMISS_POLL_TIMER_ID => {
            let mut should_close = false;
            if let Ok(mut inner) = rc.try_borrow_mut() {
                let esc = esc_key_down();
                if esc && !inner.prev_esc_down {
                    should_close = true;
                }
                inner.prev_esc_down = esc;
                let fg = unsafe { GetForegroundWindow() };
                if !inner.initial_fg.is_invalid() && fg != inner.initial_fg && fg != inner.owner {
                    should_close = true;
                }
                let down = mouse_buttons_down();
                if down && !inner.prev_mouse_down {
                    let mut cursor = POINT::default();
                    let mut menu_rect = RECT::default();
                    if unsafe { GetCursorPos(&mut cursor) }.is_ok()
                        && unsafe { GetWindowRect(hwnd, &mut menu_rect) }.is_ok()
                        && !rcontains(menu_rect, cursor)
                    {
                        should_close = true;
                    }
                }
                inner.prev_mouse_down = down;
            }
            if should_close {
                let _ = unsafe { DestroyWindow(hwnd) };
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

unsafe extern "system" fn speed_card_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        speed_card_wnd_proc_inner(hwnd, message, wparam, lparam)
    })) {
        Ok(res) => res,
        Err(_) => LRESULT(0),
    }
}

unsafe fn speed_card_wnd_proc_inner(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NCCREATE {
        let create = unsafe { &*(lparam.0 as *const CREATESTRUCTW) };
        let ptr = create
            .lpCreateParams
            .cast::<RefCell<SpeedCardInner>>()
            .cast_const();
        if !ptr.is_null() {
            unsafe { Rc::increment_strong_count(ptr) };
        }
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize) };
        return LRESULT(1);
    }
    if message == WM_NCDESTROY {
        let ptr =
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) } as *const RefCell<SpeedCardInner>;
        if !ptr.is_null() {
            drop(unsafe { Rc::from_raw(ptr) });
        }
        return LRESULT(0);
    }
    match message {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => return LRESULT(1),
        _ => {}
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<SpeedCardInner>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
    }
    if message == WM_PAINT {
        let rc = unsafe {
            Rc::increment_strong_count(ptr);
            Rc::from_raw(ptr)
        };
        let mut ps = PAINTSTRUCT::default();
        let dc = unsafe { BeginPaint(hwnd, &mut ps) };
        if !dc.is_invalid() {
            let mut client = RECT::default();
            let _ = unsafe { GetClientRect(hwnd, &mut client) };
            if let Ok(inner) = rc.try_borrow() {
                paint_speed_card_surface(dc, client, inner.dpi, &inner.model);
            }
            let _ = unsafe { EndPaint(hwnd, &ps) };
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}
