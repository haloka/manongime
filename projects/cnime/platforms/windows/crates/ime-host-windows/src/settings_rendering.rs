// Native settings drawing and redraw transactions. Own only the settings HWNDs;
// never lock the desktop or keep a window DC between frames.
use super::*;
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_SIMULATIONS_BOLD, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_GLYPH_RUN, DWRITE_GLYPH_RUN_DESCRIPTION, DWRITE_MATRIX,
    DWRITE_MEASURING_MODE, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_RENDERING_MODE_CLEARTYPE_NATURAL_SYMMETRIC, DWRITE_STRIKETHROUGH,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_UNDERLINE,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteBitmapRenderTarget, IDWriteFactory,
    IDWriteGdiInterop, IDWriteInlineObject, IDWritePixelSnapping_Impl, IDWriteRenderingParams,
    IDWriteTextRenderer, IDWriteTextRenderer_Impl,
};
use windows::Win32::Graphics::GdiPlus as gp;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::core::{IUnknown, Ref, Result as WinResult, implement};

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

/// Draws the shaded Cosmic planet emblem (with delicate tilted ring and subtle stars) inside the
/// appearance live preview, matching `candidate_render::Canvas::planet`.
pub(super) fn draw_saturn_emblem(dc: HDC, cx: f32, cy: f32, scale_px: f32, dark: bool) {
    let extent = (28.0 * scale_px).ceil() as i32;
    let w = (extent * 2).max(16);
    let h = ((16.0 * scale_px).ceil() as i32 * 2).max(16);
    let origin_x = (cx - w as f32 * 0.5).round() as i32;
    let origin_y = (cy - h as f32 * 0.5).round() as i32;
    let lcx = cx - origin_x as f32;
    let lcy = cy - origin_y as f32;

    let (planet, shadow, ring, stars) = if dark {
        (
            [116.0_f32, 166.0, 210.0],
            [52.0_f32, 86.0, 128.0],
            [241.0_f32, 188.0, 88.0],
            [236.0_f32, 224.0, 188.0],
        )
    } else {
        (
            [102.0_f32, 154.0, 204.0],
            [49.0_f32, 88.0, 136.0],
            [218.0_f32, 152.0, 44.0],
            [156.0_f32, 136.0, 104.0],
        )
    };
    let mix = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] {
        let t = t.clamp(0.0, 1.0);
        [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
        ]
    };

    unsafe {
        let mem = CreateCompatibleDC(Some(dc));
        if mem.is_invalid() {
            return;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let Ok(bmp) = CreateDIBSection(Some(mem), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(mem);
            return;
        };
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
            let _ = DeleteDC(mem);
            return;
        }
        let old = SelectObject(mem, HGDIOBJ(bmp.0));
        let _ = BitBlt(mem, 0, 0, w, h, Some(dc), origin_x, origin_y, SRCCOPY);
        let _ = GdiFlush();

        let pixels = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (w * h) as usize);
        let blend = |pixels: &mut [u32], x: i32, y: i32, col: [f32; 3], alpha: f32| {
            if x < 0 || y < 0 || x >= w || y >= h || alpha <= 0.0 {
                return;
            }
            let idx = (y * w + x) as usize;
            let old_px = pixels[idx];
            let bg = [
                ((old_px >> 16) & 0xFF) as f32,
                ((old_px >> 8) & 0xFF) as f32,
                (old_px & 0xFF) as f32,
            ];
            let out = mix(bg, col, alpha);
            pixels[idx] = ((out[0].round().clamp(0.0, 255.0) as u32) << 16)
                | ((out[1].round().clamp(0.0, 255.0) as u32) << 8)
                | (out[2].round().clamp(0.0, 255.0) as u32);
        };

        let p_scale = scale_px * 0.78;
        let star_scale = if dark { 0.85_f32 } else { 0.35 };
        for (dx, dy, sr, sa) in [
            (-19.0_f32, -6.5, 1.05, 0.8),
            (-26.0, 4.5, 0.85, 0.5),
            (-12.0, 7.5, 0.8, 0.45),
            (14.5, -7.0, 0.9, 0.65),
        ] {
            let sx = lcx + dx * p_scale;
            let sy = lcy + dy * p_scale;
            let rad = sr * p_scale;
            for py in ((sy - rad - 1.0).floor() as i32)..=((sy + rad + 1.0).ceil() as i32) {
                for px in ((sx - rad - 1.0).floor() as i32)..=((sx + rad + 1.0).ceil() as i32) {
                    let cov = (0.5 - ((px as f32 + 0.5 - sx).hypot(py as f32 + 0.5 - sy) - rad))
                        .clamp(0.0, 1.0);
                    blend(pixels, px, py, stars, cov * sa * star_scale);
                }
            }
        }

        let rx = 14.0 * p_scale;
        let ry = 4.2 * p_scale;
        let ring_w = (1.35 * p_scale).max(1.0);
        let (sin, cos) = (-0.34_f32).sin_cos();
        let draw_ring = |pixels: &mut [u32], front: bool| {
            for py in 0..h {
                for px in 0..w {
                    let dx = px as f32 + 0.5 - lcx;
                    let dy = py as f32 + 0.5 - lcy;
                    let u = cos * dx + sin * dy;
                    let v = -sin * dx + cos * dy;
                    if (v >= 0.0) != front {
                        continue;
                    }
                    let g = (u / rx).hypot(v / ry);
                    if g <= f32::EPSILON {
                        continue;
                    }
                    let grad = (u / (rx * rx)).hypot(v / (ry * ry)) / g;
                    let dist = (g - 1.0) / grad.max(1e-4);
                    let cov = (0.5 - (dist.abs() - ring_w * 0.5)).clamp(0.0, 1.0);
                    blend(pixels, px, py, ring, cov);
                }
            }
        };

        draw_ring(pixels, false);
        let radius = 7.4 * p_scale;
        let lit = mix(planet, [255.0, 255.0, 255.0], 0.42);
        let lx = lcx - 0.42 * radius;
        let ly = lcy - 0.5 * radius;
        for py in 0..h {
            for px in 0..w {
                let fx = px as f32 + 0.5;
                let fy = py as f32 + 0.5;
                let cov = (0.5 - ((fx - lcx).hypot(fy - lcy) - radius)).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let t = ((fx - lx).hypot(fy - ly) / (1.9 * radius)).clamp(0.0, 1.0);
                let body = if t < 0.55 {
                    mix(lit, planet, t / 0.55)
                } else {
                    mix(planet, shadow, (t - 0.55) / 0.45)
                };
                blend(pixels, px, py, body, cov);
            }
        }
        draw_ring(pixels, true);

        let _ = BitBlt(dc, origin_x, origin_y, w, h, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(HGDIOBJ(bmp.0));
        let _ = DeleteDC(mem);
    }
}

struct SettingsDWriteDrawCtx<'a> {
    target: &'a IDWriteBitmapRenderTarget,
    params: &'a IDWriteRenderingParams,
    color: COLORREF,
}

#[implement(IDWriteTextRenderer)]
struct SettingsDWriteRenderer;

#[allow(non_snake_case)]
impl IDWritePixelSnapping_Impl for SettingsDWriteRenderer_Impl {
    fn IsPixelSnappingDisabled(&self, _ctx: *const core::ffi::c_void) -> WinResult<BOOL> {
        Ok(BOOL(0))
    }
    fn GetCurrentTransform(
        &self,
        _ctx: *const core::ffi::c_void,
        transform: *mut DWRITE_MATRIX,
    ) -> WinResult<()> {
        if !transform.is_null() {
            unsafe {
                *transform = DWRITE_MATRIX {
                    m11: 1.0,
                    m12: 0.0,
                    m21: 0.0,
                    m22: 1.0,
                    dx: 0.0,
                    dy: 0.0,
                };
            }
        }
        Ok(())
    }
    fn GetPixelsPerDip(&self, _ctx: *const core::ffi::c_void) -> WinResult<f32> {
        Ok(1.0)
    }
}

#[allow(non_snake_case)]
impl IDWriteTextRenderer_Impl for SettingsDWriteRenderer_Impl {
    fn DrawGlyphRun(
        &self,
        ctx: *const core::ffi::c_void,
        baseline_x: f32,
        baseline_y: f32,
        measuring_mode: DWRITE_MEASURING_MODE,
        glyph_run: *const DWRITE_GLYPH_RUN,
        _desc: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _effect: Ref<'_, IUnknown>,
    ) -> WinResult<()> {
        if ctx.is_null() || glyph_run.is_null() {
            return Ok(());
        }
        let ctx = unsafe { &*(ctx as *const SettingsDWriteDrawCtx<'_>) };
        unsafe {
            ctx.target.DrawGlyphRun(
                baseline_x,
                baseline_y,
                measuring_mode,
                glyph_run,
                ctx.params,
                ctx.color,
                None,
            )
        }
    }
    fn DrawUnderline(
        &self,
        _: *const core::ffi::c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_UNDERLINE,
        _: Ref<'_, IUnknown>,
    ) -> WinResult<()> {
        Ok(())
    }
    fn DrawStrikethrough(
        &self,
        _: *const core::ffi::c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_STRIKETHROUGH,
        _: Ref<'_, IUnknown>,
    ) -> WinResult<()> {
        Ok(())
    }
    fn DrawInlineObject(
        &self,
        ctx: *const core::ffi::c_void,
        ox: f32,
        oy: f32,
        inline: Ref<'_, IDWriteInlineObject>,
        sideways: BOOL,
        rtl: BOOL,
        effect: Ref<'_, IUnknown>,
    ) -> WinResult<()> {
        if let Some(obj) = inline.as_ref() {
            let renderer: IDWriteTextRenderer = SettingsDWriteRenderer.into();
            unsafe {
                let _ = obj.Draw(
                    Some(ctx),
                    &renderer,
                    ox,
                    oy,
                    sideways.as_bool(),
                    rtl.as_bool(),
                    effect.as_ref(),
                );
            }
        }
        Ok(())
    }
}

struct SettingsDWrite {
    factory: IDWriteFactory,
    gdi_interop: IDWriteGdiInterop,
    params: IDWriteRenderingParams,
    renderer: IDWriteTextRenderer,
}

impl SettingsDWrite {
    fn new() -> Option<Self> {
        let factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
        let gdi_interop = unsafe { factory.GetGdiInterop() }.ok()?;
        let base = unsafe { factory.CreateRenderingParams() }.ok()?;
        let params = unsafe {
            factory.CreateCustomRenderingParams(
                base.GetGamma(),
                base.GetEnhancedContrast(),
                base.GetClearTypeLevel(),
                base.GetPixelGeometry(),
                DWRITE_RENDERING_MODE_CLEARTYPE_NATURAL_SYMMETRIC,
            )
        }
        .unwrap_or(base);
        Some(Self {
            factory,
            gdi_interop,
            params,
            renderer: SettingsDWriteRenderer.into(),
        })
    }
}

thread_local! {
    static SETTINGS_DWRITE: RefCell<Option<Option<SettingsDWrite>>> = const { RefCell::new(None) };
}

/// Renders crisp DirectWrite ClearType Natural Symmetric text into `dc` inside `r`, automatically
/// suppressing synthetic bolding for single-weight fonts such as `LXGW WenKai`.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_dwrite_text(
    dc: HDC,
    family: &str,
    text: &str,
    r: RECT,
    color: COLORREF,
    px_size: f32,
    bold: bool,
    alignment: DRAW_TEXT_FORMAT,
) -> bool {
    let w = r.right.saturating_sub(r.left);
    let h = r.bottom.saturating_sub(r.top);
    if text.is_empty() || w <= 0 || h <= 0 {
        return true;
    }
    SETTINGS_DWRITE.with(|cell| {
        let mut slot = cell.borrow_mut();
        let dw = slot.get_or_insert_with(SettingsDWrite::new);
        let Some(dw) = dw.as_ref() else {
            return false;
        };
        let mut coll = None;
        if unsafe { dw.factory.GetSystemFontCollection(&mut coll, false) }.is_err() {
            return false;
        }
        let Some(coll) = coll else {
            return false;
        };
        let find_family = |name: &str| -> Option<u32> {
            let wname = wide(name);
            let mut idx = 0_u32;
            let mut exists = BOOL(0);
            unsafe { coll.FindFamilyName(PCWSTR(wname.as_ptr()), &mut idx, &mut exists) }.ok()?;
            exists.as_bool().then_some(idx)
        };
        let (resolved_name, resolved_idx) = if let Some(idx) = find_family(family) {
            (family, Some(idx))
        } else {
            ("Microsoft YaHei UI", find_family("Microsoft YaHei UI"))
        };
        let mut weight = if bold {
            DWRITE_FONT_WEIGHT_BOLD
        } else {
            DWRITE_FONT_WEIGHT_NORMAL
        };
        if bold
            && let Some(idx) = resolved_idx
            && let Ok(ff) = unsafe { coll.GetFontFamily(idx) }
            && let Ok(font) = unsafe {
                ff.GetFirstMatchingFont(
                    weight,
                    DWRITE_FONT_STRETCH_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                )
            }
            && unsafe { font.GetSimulations() }.contains(DWRITE_FONT_SIMULATIONS_BOLD)
        {
            weight = DWRITE_FONT_WEIGHT_NORMAL;
        }
        let wface = wide(resolved_name);
        let Ok(format) = (unsafe {
            dw.factory.CreateTextFormat(
                PCWSTR(wface.as_ptr()),
                resolved_idx.is_some().then_some(&coll),
                DWRITE_FONT_WEIGHT(weight.0),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                px_size.max(8.0),
                w!("zh-CN"),
            )
        }) else {
            return false;
        };
        unsafe {
            let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }
        let wide_text: Vec<u16> = text.encode_utf16().collect();
        let Ok(layout) = (unsafe {
            dw.factory
                .CreateTextLayout(&wide_text, &format, w as f32, h as f32)
        }) else {
            return false;
        };
        let h_align = if (alignment.0 & DT_RIGHT.0) != 0 {
            DWRITE_TEXT_ALIGNMENT_TRAILING
        } else if (alignment.0 & DT_CENTER.0) != 0 {
            DWRITE_TEXT_ALIGNMENT_CENTER
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        };
        unsafe {
            let _ = layout.SetTextAlignment(h_align);
            let _ = layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            if let Ok(ellipsis) = dw.factory.CreateEllipsisTrimmingSign(&format) {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = layout.SetTrimming(&trimming, Some(&ellipsis));
            }
        }
        let Ok(rt) = (unsafe {
            dw.gdi_interop
                .CreateBitmapRenderTarget(Some(dc), w as u32, h as u32)
        }) else {
            return false;
        };
        unsafe {
            let _ = rt.SetPixelsPerDip(1.0);
            let mem_dc = rt.GetMemoryDC();
            let _ = BitBlt(mem_dc, 0, 0, w, h, Some(dc), r.left, r.top, SRCCOPY);
            let ctx = SettingsDWriteDrawCtx {
                target: &rt,
                params: &dw.params,
                color,
            };
            let _ = layout.Draw(Some((&raw const ctx).cast()), &dw.renderer, 0.0, 0.0);
            let _ = BitBlt(dc, r.left, r.top, w, h, Some(mem_dc), 0, 0, SRCCOPY);
        }
        true
    })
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
