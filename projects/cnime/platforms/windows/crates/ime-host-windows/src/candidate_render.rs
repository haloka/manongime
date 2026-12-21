//! Paints the candidate window. Geometry is rasterized with analytic anti-aliasing into a 32-bit
//! DIB (signed distances per pixel, no extra graphics runtime in the host process), then GDI draws
//! ClearType text on top. A frame is painted only when the window is invalidated; nothing animates.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::rc::Rc;

use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_SIMULATIONS_BOLD, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_GLYPH_RUN,
    DWRITE_GLYPH_RUN_DESCRIPTION, DWRITE_LINE_METRICS, DWRITE_MATRIX, DWRITE_MEASURING_MODE,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
    DWRITE_RENDERING_MODE_CLEARTYPE_NATURAL_SYMMETRIC, DWRITE_STRIKETHROUGH,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_UNDERLINE,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWriteCreateFactory, IDWriteBitmapRenderTarget,
    IDWriteBitmapRenderTarget3, IDWriteFactory, IDWriteFactory2, IDWriteFontCollection,
    IDWriteGdiInterop, IDWriteInlineObject, IDWritePixelSnapping_Impl, IDWriteRenderingParams,
    IDWriteTextFormat, IDWriteTextRenderer, IDWriteTextRenderer_Impl,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT,
    DT_SINGLELINE, DT_TOP, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE, FW_NORMAL,
    FW_SEMIBOLD, GdiFlush, GetDC, GetTextExtentPoint32W, GetTextFaceW, GetTextMetricsW, HBITMAP,
    HDC, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS, ReleaseDC, SRCCOPY, SelectObject, SetBkMode,
    SetTextColor, TEXTMETRICW, TRANSPARENT,
};
use windows::core::{BOOL, IUnknown, Interface, PCWSTR, Ref, Result as WindowsResult, implement, w};

use ime_preferences_windows::skins::WindowCorner;

use crate::candidate_skin::{CandidateSkin, DecorationPreset};
use crate::candidate_window::{
    CandidateMetrics, annotation_detail_font_size, annotation_lines, annotation_two_line_rects,
    preedit_preview, primary_column_right, scale_metric,
};

/// Logical x of the vertical candidate text column (index and 3pt selection bar sit to its left).
#[cfg(test)]
pub(crate) const TEXT_LEFT: i32 = 38;
const INDEX_RIGHT: f32 = 30.0;
const PILL_VERTICAL_INSET: f32 = 2.0;
const INDEX_FAMILY: &str = "Segoe UI";
const FALLBACK_FAMILY: &str = ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY;
/// Muted suffix shown after candidates that leave unconverted pinyin open.
pub(crate) const PARTIAL_SUFFIX: &str = "..";

const INLINE_SUBTITLE_MIN_LOGICAL_WIDTH: f32 = 44.0;
const INLINE_SUBTITLE_GAP_LOGICAL: f32 = 12.0;
const HEADER_SUBTITLE_GAP_LOGICAL: f32 = 14.0;

/// One visible candidate row, already formatted for presentation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PaintRow {
    pub(crate) number: usize,
    pub(crate) text: String,
    pub(crate) partial: bool,
    pub(crate) annotation: Option<String>,
    pub(crate) subtitle: Option<String>,
}

pub(crate) fn active_classics_subtitle_row<'a>(
    rows: &'a [PaintRow],
    selected_row: Option<usize>,
    prediction_mode: bool,
    skin: &CandidateSkin,
) -> Option<(usize, &'a str)> {
    if !skin.show_classics_subtitle {
        return None;
    }
    let idx = if prediction_mode { Some(0) } else { selected_row }?;
    let sub = rows
        .get(idx)
        .and_then(|row| row.subtitle.as_deref())
        .map(str::trim)
        .filter(|sub| !sub.is_empty())?;
    Some((idx, sub))
}

#[cfg(test)]
pub(crate) fn active_classics_subtitle<'a>(
    rows: &'a [PaintRow],
    selected_row: Option<usize>,
    prediction_mode: bool,
    skin: &CandidateSkin,
) -> Option<&'a str> {
    active_classics_subtitle_row(rows, selected_row, prediction_mode, skin).map(|(_, sub)| sub)
}

impl PaintRow {
    /// The row as one numbered string, the form the window tests compare.
    #[cfg(test)]
    pub(crate) fn label(&self) -> String {
        if self.partial {
            format!("{}. {}{PARTIAL_SUFFIX}", self.number, self.text)
        } else {
            format!("{}. {}", self.number, self.text)
        }
    }
}

pub(crate) struct PaintView<'a> {
    pub(crate) rows: &'a [PaintRow],
    pub(crate) selected_row: Option<usize>,
    pub(crate) preedit: &'a str,
    pub(crate) skin: &'a CandidateSkin,
    pub(crate) rerank_preview: Option<&'a ime_types::ContextPreview>,
    /// Shown at the right of the header while the host has been slow to answer (docs/134).
    pub(crate) waiting_hint: Option<&'a str>,
    /// True when painting desktop next-word predictions (muted header label, no segmented preview).
    pub(crate) prediction_mode: bool,
    pub(crate) has_prev_page: bool,
    pub(crate) has_next_page: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rgb([f32; 3]);

const WHITE: Rgb = Rgb([255.0, 255.0, 255.0]);
const BLACK: Rgb = Rgb([0.0, 0.0, 0.0]);

impl Rgb {
    fn from(color: COLORREF) -> Self {
        let value = color.0;
        Self([
            (value & 0xFF) as f32,
            ((value >> 8) & 0xFF) as f32,
            ((value >> 16) & 0xFF) as f32,
        ])
    }

    fn mix(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        Self([
            self.0[0] + (other.0[0] - self.0[0]) * t,
            self.0[1] + (other.0[1] - self.0[1]) * t,
            self.0[2] + (other.0[2] - self.0[2]) * t,
        ])
    }

    fn channel(value: f32) -> u32 {
        value.round().clamp(0.0, 255.0) as u32
    }

    fn colorref(self) -> COLORREF {
        COLORREF(
            Self::channel(self.0[0])
                | (Self::channel(self.0[1]) << 8)
                | (Self::channel(self.0[2]) << 16),
        )
    }

    /// The 32-bit DIB layout: 0x00RRGGBB.
    fn pixel(self) -> u32 {
        (Self::channel(self.0[0]) << 16)
            | (Self::channel(self.0[1]) << 8)
            | Self::channel(self.0[2])
    }

    fn luminance(self) -> f32 {
        (0.2126 * self.0[0] + 0.7152 * self.0[1] + 0.0722 * self.0[2]) / 255.0
    }
}

/// Colors resolved once per frame from the session skin.
struct Palette {
    surface: Rgb,
    header_top: Rgb,
    header_bottom: Rgb,
    separator: Rgb,
    row_separator: Rgb,
    gloss: Option<Rgb>,
    text: Rgb,
    muted: Rgb,
    preedit: Rgb,
    selected_top: Rgb,
    selected_bottom: Rgb,
    selected_text: Rgb,
    selected_index: Rgb,
    selection_indicator: Rgb,
    prediction_selected: Rgb,
    stars: Rgb,
    planet: Rgb,
    planet_shadow: Rgb,
    ring: Rgb,
    night: bool,
}

impl Palette {
    fn new(skin: &CandidateSkin) -> Self {
        let surface = Rgb::from(skin.surface);
        let selected_top = Rgb::from(skin.selected_start);
        let selected_text = Rgb::from(skin.selected_text);
        let night = surface.luminance() < 0.45;
        let prediction_selected = surface.mix(if night { WHITE } else { BLACK }, 0.06);
        Self {
            surface,
            header_top: Rgb::from(skin.header_surface),
            header_bottom: Rgb::from(skin.header_end),
            separator: Rgb::from(skin.separator),
            row_separator: Rgb::from(skin.row_separator),
            gloss: skin.gloss.map(Rgb::from),
            text: Rgb::from(skin.text),
            muted: Rgb::from(skin.muted_text),
            preedit: Rgb::from(skin.preedit_text),
            selected_top,
            selected_bottom: if skin.selection_gradient {
                Rgb::from(skin.selected_end)
            } else {
                selected_top
            },
            selected_text,
            selected_index: Rgb::from(skin.selection_index),
            selection_indicator: Rgb::from(skin.selection_indicator),
            prediction_selected,
            stars: Rgb::from(skin.decoration_color),
            planet: Rgb::from(skin.planet),
            planet_shadow: Rgb::from(skin.planet_shadow),
            ring: Rgb::from(skin.planet_ring),
            night,
        }
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Half {
    Back,
    Front,
}

/// Signed distance from a pixel center to a rounded rectangle (negative inside).
fn round_rect_distance(x: f32, y: f32, rect: [f32; 4], radius: f32) -> f32 {
    let [x0, y0, x1, y1] = rect;
    let half_width = (x1 - x0) / 2.0;
    let half_height = (y1 - y0) / 2.0;
    let radius = radius.min(half_width).min(half_height).max(0.0);
    let qx = (x - (x0 + x1) / 2.0).abs() - (half_width - radius);
    let qy = (y - (y0 + y1) / 2.0).abs() - (half_height - radius);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

/// A 32-bit top-down DIB selected into a memory DC compatible with the paint target.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    bits: *mut u32,
    width: i32,
    height: i32,
    dwrite_target: RefCell<Option<IDWriteBitmapRenderTarget>>,
}

impl Canvas {
    fn create(target: HDC, width: i32, height: i32) -> Option<Self> {
        let width = width.max(1);
        let height = height.max(1);
        // SAFETY: target is a live paint DC; every created object is owned by the canvas.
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
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            {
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
                dwrite_target: RefCell::new(None),
            })
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        if let Some(rt) = self.dwrite_target.borrow_mut().take() {
            // SAFETY: syncs DirectWrite render target pixels back into self.dc before direct DIB reads.
            unsafe {
                let mem_dc = rt.GetMemoryDC();
                let _ = BitBlt(
                    self.dc,
                    0,
                    0,
                    self.width,
                    self.height,
                    Some(mem_dc),
                    0,
                    0,
                    SRCCOPY,
                );
            }
        }
        // SAFETY: ensures any prior BitBlt into self.dc has completed before reading/writing the DIB slice.
        let _ = unsafe { GdiFlush() };
        // SAFETY: the DIB holds width * height 32-bit pixels for the canvas lifetime, and pixel
        // access happens before any GDI drawing is issued to the same bitmap.
        unsafe {
            std::slice::from_raw_parts_mut(
                self.bits,
                usize::try_from(self.width * self.height).unwrap_or(0),
            )
        }
    }

    fn fill(&mut self, color: Rgb) {
        let pixel = color.pixel();
        self.pixels().fill(pixel);
    }

    fn fill_rows(&mut self, rect: [i32; 4], top: Rgb, bottom: Rgb) {
        let [x0, y0, x1, y1] = rect;
        let (x0, x1) = (x0.max(0), x1.min(self.width));
        let (y0, y1) = (y0.max(0), y1.min(self.height));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let width = self.width;
        let span = (y1 - y0).max(1) as f32;
        let pixels = self.pixels();
        for y in y0..y1 {
            let pixel = top.mix(bottom, (y - y0) as f32 / span).pixel();
            let row = (y * width) as usize;
            pixels[row + x0 as usize..row + x1 as usize].fill(pixel);
        }
    }

    /// Runs `sample` at every pixel center inside the bounds and blends what it returns.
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
                let pixel = &mut pixels[row + x as usize];
                *pixel = if alpha >= 1.0 {
                    color.pixel()
                } else {
                    let old = *pixel;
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

    fn round_rect(&mut self, rect: [f32; 4], radius: f32, top: Rgb, bottom: Rgb) {
        let height = (rect[3] - rect[1]).max(1.0);
        self.shade(rect, |x, y| {
            let coverage = (0.5 - round_rect_distance(x, y, rect, radius)).clamp(0.0, 1.0);
            (coverage > 0.0).then(|| (top.mix(bottom, (y - rect[1]) / height), coverage))
        });
    }

    fn disc(&mut self, cx: f32, cy: f32, radius: f32, color: Rgb, alpha: f32) {
        let bounds = [
            cx - radius - 1.0,
            cy - radius - 1.0,
            cx + radius + 1.0,
            cy + radius + 1.0,
        ];
        self.shade(bounds, |x, y| {
            let coverage = (0.5 - ((x - cx).hypot(y - cy) - radius)).clamp(0.0, 1.0);
            (coverage > 0.0).then_some((color, coverage * alpha))
        });
    }

    /// An elliptical ring tilted by `angle`. `Half::Back` is the arc behind the planet (the upper
    /// half in the ring's own frame), `Half::Front` the arc in front of it.
    #[allow(clippy::too_many_arguments)]
    fn ring(
        &mut self,
        center: (f32, f32),
        radii: (f32, f32),
        angle: f32,
        width: f32,
        color: Rgb,
        half: Half,
    ) {
        let (cx, cy) = center;
        let (rx, ry) = radii;
        let (sin, cos) = angle.sin_cos();
        let extent = rx + width;
        self.shade(
            [cx - extent, cy - extent, cx + extent, cy + extent],
            |x, y| {
                let (dx, dy) = (x - cx, y - cy);
                let u = cos * dx + sin * dy;
                let v = -sin * dx + cos * dy;
                if (v >= 0.0) != (half == Half::Front) {
                    return None;
                }
                let g = (u / rx).hypot(v / ry);
                if g <= f32::EPSILON {
                    return None;
                }
                let gradient = (u / (rx * rx)).hypot(v / (ry * ry)) / g;
                let distance = (g - 1.0) / gradient.max(1e-4);
                let coverage = (0.5 - (distance.abs() - width / 2.0)).clamp(0.0, 1.0);
                (coverage > 0.0).then_some((color, coverage))
            },
        );
    }

    /// The brand mark: a small lit planet whose tilted ring passes behind and in front of it.
    fn planet(&mut self, center: (f32, f32), scale: f32, palette: &Palette) {
        let (cx, cy) = center;
        let radius = 8.0 * scale;
        let radii = (14.8 * scale, 4.6 * scale);
        let angle = -0.34;
        let ring_width = 1.4 * scale;
        self.ring(center, radii, angle, ring_width, palette.ring, Half::Back);
        let lit = palette.planet.mix(WHITE, 0.42);
        let (lx, ly) = (cx - 0.42 * radius, cy - 0.5 * radius);
        let bounds = [
            cx - radius - 1.0,
            cy - radius - 1.0,
            cx + radius + 1.0,
            cy + radius + 1.0,
        ];
        self.shade(bounds, |x, y| {
            let coverage = (0.5 - ((x - cx).hypot(y - cy) - radius)).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                return None;
            }
            let t = ((x - lx).hypot(y - ly) / (1.9 * radius)).clamp(0.0, 1.0);
            let body = if t < 0.55 {
                lit.mix(palette.planet, t / 0.55)
            } else {
                palette.planet.mix(palette.planet_shadow, (t - 0.55) / 0.45)
            };
            Some((body, coverage))
        });
        self.ring(center, radii, angle, ring_width, palette.ring, Half::Front);
    }

    fn ensure_dwrite_target(&self, dwrite: &DWriteContext) -> Option<IDWriteBitmapRenderTarget> {
        let mut slot = self.dwrite_target.borrow_mut();
        if let Some(rt) = slot.as_ref() {
            return Some(rt.clone());
        }
        // SAFETY: self.dc is a live compatible memory DC sized to width x height.
        let rt = unsafe {
            dwrite.gdi_interop.CreateBitmapRenderTarget(
                Some(self.dc),
                u32::try_from(self.width).unwrap_or(1),
                u32::try_from(self.height).unwrap_or(1),
            )
        }
        .ok()?;
        unsafe {
            let _ = rt.SetPixelsPerDip(1.0);
            let mem_dc = rt.GetMemoryDC();
            SetBkMode(mem_dc, TRANSPARENT);
            let _ = BitBlt(
                mem_dc,
                0,
                0,
                self.width,
                self.height,
                Some(self.dc),
                0,
                0,
                SRCCOPY,
            );
        }
        *slot = Some(rt.clone());
        Some(rt)
    }

    fn text(&self, font: &Face, color: Rgb, text: &str, rect: RECT, flags: DRAW_TEXT_FORMAT) {
        // An empty Vec<u16> carries a dangling alignment sentinel; some DrawTextW versions touch
        // the buffer even when the count is zero, so never pass an empty string.
        if text.is_empty() || rect.right <= rect.left || rect.bottom <= rect.top {
            return;
        }
        match &font.backend {
            FaceBackend::DirectWrite {
                dwrite,
                format,
                ellipsis,
            } => {
                let Some(rt) = self.ensure_dwrite_target(dwrite) else {
                    return;
                };
                let sanitized = sanitize_single_line(text);
                let wide: Vec<u16> = sanitized.encode_utf16().collect();
                if wide.is_empty() {
                    return;
                }
                let max_width = (rect.right - rect.left).max(1) as f32;
                let max_height = (rect.bottom - rect.top).max(1) as f32;
                // SAFETY: format and wide stay live through CreateTextLayout.
                let Ok(layout) = (unsafe {
                    dwrite
                        .factory
                        .CreateTextLayout(&wide, format, max_width, max_height)
                }) else {
                    return;
                };
                unsafe {
                    let h_align = if (flags.0 & DT_RIGHT.0) != 0 {
                        DWRITE_TEXT_ALIGNMENT_TRAILING
                    } else if (flags.0 & DT_CENTER.0) != 0 {
                        DWRITE_TEXT_ALIGNMENT_CENTER
                    } else {
                        DWRITE_TEXT_ALIGNMENT_LEADING
                    };
                    let v_align = if (flags.0 & DT_VCENTER.0) != 0 {
                        DWRITE_PARAGRAPH_ALIGNMENT_CENTER
                    } else {
                        DWRITE_PARAGRAPH_ALIGNMENT_NEAR
                    };
                    let _ = layout.SetTextAlignment(h_align);
                    let _ = layout.SetParagraphAlignment(v_align);
                    if (flags.0 & DT_END_ELLIPSIS.0) != 0 {
                        let trimming = DWRITE_TRIMMING {
                            granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                            delimiter: 0,
                            delimiterCount: 0,
                        };
                        let _ = layout.SetTrimming(&trimming, ellipsis.as_ref());
                    }
                    let ctx = DrawCallContext {
                        target: &rt,
                        target3: rt.cast::<IDWriteBitmapRenderTarget3>().ok(),
                        factory2: dwrite.factory2.as_ref(),
                        params: &dwrite.rendering_params,
                        renderer: &dwrite.renderer,
                        color: color.colorref(),
                    };
                    let _ = layout.Draw(
                        Some((&raw const ctx).cast()),
                        &dwrite.renderer,
                        rect.left as f32,
                        rect.top as f32,
                    );
                }
            }
            FaceBackend::Gdi { font: gdi_font } => {
                let mut wide: Vec<u16> = text.encode_utf16().collect();
                let mut rect = rect;
                let dc = self
                    .dwrite_target
                    .borrow()
                    .as_ref()
                    .map_or(self.dc, |rt| unsafe { rt.GetMemoryDC() });
                // SAFETY: the font, UTF-16 buffer and rectangle stay live through the call.
                unsafe {
                    let old = SelectObject(dc, HGDIOBJ(gdi_font.0));
                    SetBkMode(dc, TRANSPARENT);
                    SetTextColor(dc, color.colorref());
                    DrawTextW(dc, &mut wide, &mut rect, flags);
                    SelectObject(dc, old);
                }
            }
        }
    }

    fn text_width(&self, font: &Face, text: &str) -> i32 {
        font.measure_width(text, Some(self.dc))
    }

    fn present(&self, target: HDC) {
        let rt_guard = self.dwrite_target.borrow();
        let src_dc = rt_guard
            .as_ref()
            .map_or(self.dc, |rt| unsafe { rt.GetMemoryDC() });
        // SAFETY: both DCs are live and the canvas covers the client area being painted.
        let _ = unsafe {
            BitBlt(
                target,
                0,
                0,
                self.width,
                self.height,
                Some(src_dc),
                0,
                0,
                SRCCOPY,
            )
        };
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        self.dwrite_target.borrow_mut().take();
        // SAFETY: restore the original bitmap before deleting the owned DIB and memory DC.
        unsafe {
            SelectObject(self.dc, self.old_bitmap);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

fn sanitize_single_line(text: &str) -> Cow<'_, str> {
    if !text.contains(['\r', '\n']) {
        return Cow::Borrowed(text);
    }
    Cow::Owned(
        text.chars()
            .map(|ch| if ch == '\r' || ch == '\n' { ' ' } else { ch })
            .collect(),
    )
}

fn to_wide_z(text: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    wide
}

struct DrawCallContext<'a> {
    target: &'a IDWriteBitmapRenderTarget,
    target3: Option<IDWriteBitmapRenderTarget3>,
    factory2: Option<&'a IDWriteFactory2>,
    params: &'a IDWriteRenderingParams,
    renderer: &'a IDWriteTextRenderer,
    color: COLORREF,
}

#[implement(IDWriteTextRenderer)]
struct BitmapTextRenderer;

impl IDWritePixelSnapping_Impl for BitmapTextRenderer_Impl {
    fn IsPixelSnappingDisabled(
        &self,
        _clientdrawingcontext: *const core::ffi::c_void,
    ) -> WindowsResult<BOOL> {
        Ok(BOOL(0))
    }

    fn GetCurrentTransform(
        &self,
        _clientdrawingcontext: *const core::ffi::c_void,
        transform: *mut DWRITE_MATRIX,
    ) -> WindowsResult<()> {
        if !transform.is_null() {
            // SAFETY: caller provides a writable DWRITE_MATRIX pointer.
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

    fn GetPixelsPerDip(&self, _clientdrawingcontext: *const core::ffi::c_void) -> WindowsResult<f32> {
        Ok(1.0)
    }
}

impl IDWriteTextRenderer_Impl for BitmapTextRenderer_Impl {
    fn DrawGlyphRun(
        &self,
        clientdrawingcontext: *const core::ffi::c_void,
        baselineoriginx: f32,
        baselineoriginy: f32,
        measuringmode: DWRITE_MEASURING_MODE,
        glyphrun: *const DWRITE_GLYPH_RUN,
        glyphrundescription: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _clientdrawingeffect: Ref<'_, IUnknown>,
    ) -> WindowsResult<()> {
        if clientdrawingcontext.is_null() || glyphrun.is_null() {
            return Ok(());
        }
        // SAFETY: DrawCallContext is pinned on the stack for the synchronous IDWriteTextLayout::Draw call.
        let ctx = unsafe { &*(clientdrawingcontext as *const DrawCallContext<'_>) };
        if let Some(rt3) = ctx.target3.as_ref()
            && unsafe {
                rt3.DrawGlyphRunWithColorSupport(
                    baselineoriginx,
                    baselineoriginy,
                    measuringmode,
                    glyphrun,
                    ctx.params,
                    ctx.color,
                    0,
                    None,
                )
            }
            .is_ok()
        {
            return Ok(());
        }
        if let Some(factory2) = ctx.factory2
            && let Ok(enumerator) = unsafe {
                factory2.TranslateColorGlyphRun(
                    baselineoriginx,
                    baselineoriginy,
                    glyphrun,
                    (!glyphrundescription.is_null()).then_some(glyphrundescription),
                    measuringmode,
                    None,
                    0,
                )
            }
        {
            while unsafe { enumerator.MoveNext() }?.as_bool() {
                let run_ptr = unsafe { enumerator.GetCurrentRun() }?;
                if run_ptr.is_null() {
                    continue;
                }
                let run = unsafe { &*run_ptr };
                let layer_color = if run.paletteIndex == 0xFFFF {
                    ctx.color
                } else if run.runColor.a <= 0.05 {
                    continue;
                } else {
                    Rgb([
                        run.runColor.r * 255.0,
                        run.runColor.g * 255.0,
                        run.runColor.b * 255.0,
                    ])
                    .colorref()
                };
                let _ = unsafe {
                    ctx.target.DrawGlyphRun(
                        run.baselineOriginX,
                        run.baselineOriginY,
                        measuringmode,
                        &run.glyphRun,
                        ctx.params,
                        layer_color,
                        None,
                    )
                };
            }
            return Ok(());
        }
        unsafe {
            ctx.target.DrawGlyphRun(
                baselineoriginx,
                baselineoriginy,
                measuringmode,
                glyphrun,
                ctx.params,
                ctx.color,
                None,
            )
        }
    }

    fn DrawUnderline(
        &self,
        _clientdrawingcontext: *const core::ffi::c_void,
        _baselineoriginx: f32,
        _baselineoriginy: f32,
        _underline: *const DWRITE_UNDERLINE,
        _clientdrawingeffect: Ref<'_, IUnknown>,
    ) -> WindowsResult<()> {
        Ok(())
    }

    fn DrawStrikethrough(
        &self,
        _clientdrawingcontext: *const core::ffi::c_void,
        _baselineoriginx: f32,
        _baselineoriginy: f32,
        _strikethrough: *const DWRITE_STRIKETHROUGH,
        _clientdrawingeffect: Ref<'_, IUnknown>,
    ) -> WindowsResult<()> {
        Ok(())
    }

    fn DrawInlineObject(
        &self,
        clientdrawingcontext: *const core::ffi::c_void,
        originx: f32,
        originy: f32,
        inlineobject: Ref<'_, IDWriteInlineObject>,
        issideways: BOOL,
        isrighttoleft: BOOL,
        clientdrawingeffect: Ref<'_, IUnknown>,
    ) -> WindowsResult<()> {
        if clientdrawingcontext.is_null() {
            return Ok(());
        }
        let Some(inline) = inlineobject.as_ref() else {
            return Ok(());
        };
        // SAFETY: DrawCallContext is live for the synchronous Draw call.
        let ctx = unsafe { &*(clientdrawingcontext as *const DrawCallContext<'_>) };
        unsafe {
            inline.Draw(
                Some(clientdrawingcontext),
                ctx.renderer,
                originx,
                originy,
                issideways.as_bool(),
                isrighttoleft.as_bool(),
                clientdrawingeffect.as_ref(),
            )
        }
    }
}

pub(crate) struct DWriteContext {
    factory: IDWriteFactory,
    factory2: Option<IDWriteFactory2>,
    gdi_interop: IDWriteGdiInterop,
    rendering_params: IDWriteRenderingParams,
    renderer: IDWriteTextRenderer,
    system_collection: RefCell<Option<IDWriteFontCollection>>,
    refreshed_system_collection: Cell<bool>,
    #[cfg(test)]
    refresh_calls: Cell<usize>,
}

impl DWriteContext {
    fn new() -> Option<Self> {
        // SAFETY: DWriteCreateFactory initializes a shared per-process factory handle.
        let factory: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
        let factory2 = factory.cast::<IDWriteFactory2>().ok();
        let gdi_interop = unsafe { factory.GetGdiInterop() }.ok()?;
        let base_params = unsafe { factory.CreateRenderingParams() }.ok()?;
        let rendering_params = unsafe {
            factory.CreateCustomRenderingParams(
                base_params.GetGamma(),
                base_params.GetEnhancedContrast(),
                base_params.GetClearTypeLevel(),
                base_params.GetPixelGeometry(),
                DWRITE_RENDERING_MODE_CLEARTYPE_NATURAL_SYMMETRIC,
            )
        }
        .unwrap_or(base_params);
        let renderer: IDWriteTextRenderer = BitmapTextRenderer.into();
        Some(Self {
            factory,
            factory2,
            gdi_interop,
            rendering_params,
            renderer,
            system_collection: RefCell::new(None),
            refreshed_system_collection: Cell::new(false),
            #[cfg(test)]
            refresh_calls: Cell::new(0),
        })
    }

    fn resolve_family(&self, family: &str) -> Option<(IDWriteFontCollection, Option<u32>)> {
        let mut collection = if let Some(cached) = self.system_collection.borrow().as_ref() {
            cached.clone()
        } else {
            let mut initial = None;
            unsafe { self.factory.GetSystemFontCollection(&mut initial, false) }.ok()?;
            let initial = initial?;
            *self.system_collection.borrow_mut() = Some(initial.clone());
            initial
        };
        let mut family_index = find_family_in_collection(&collection, family);
        if family_index.is_none() && !self.refreshed_system_collection.replace(true) {
            #[cfg(test)]
            self.refresh_calls.set(self.refresh_calls.get() + 1);
            let mut refreshed = None;
            if unsafe { self.factory.GetSystemFontCollection(&mut refreshed, true) }.is_ok()
                && let Some(refreshed_collection) = refreshed
            {
                collection = refreshed_collection.clone();
                *self.system_collection.borrow_mut() = Some(refreshed_collection);
                family_index = find_family_in_collection(&collection, family);
            }
        }
        Some((collection, family_index))
    }
}

fn find_family_in_collection(
    collection: &windows::Win32::Graphics::DirectWrite::IDWriteFontCollection,
    family: &str,
) -> Option<u32> {
    let wide = to_wide_z(family);
    let mut index = 0_u32;
    let mut exists = BOOL(0);
    // SAFETY: wide is NUL-terminated and output pointers are writable.
    unsafe { collection.FindFamilyName(PCWSTR(wide.as_ptr()), &mut index, &mut exists) }.ok()?;
    exists.as_bool().then_some(index)
}

fn create_gdi_font(family: &str, height: i32, weight: i32) -> HFONT {
    let gdi_family = crate::system_fonts::resolve_gdi_face_name(family);
    let mut wide: Vec<u16> = gdi_family.encode_utf16().take(31).collect();
    wide.push(0);
    // SAFETY: the NUL-terminated family name lives through the call; the caller owns the font.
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
            PCWSTR(wide.as_ptr()),
        )
    }
}

#[cfg(test)]
fn resolved_face_matches(requested: &str, actual: &str) -> bool {
    crate::system_fonts::font_family_matches(requested, actual)
}

enum FaceBackend {
    DirectWrite {
        dwrite: Rc<DWriteContext>,
        format: IDWriteTextFormat,
        ellipsis: Option<IDWriteInlineObject>,
    },
    Gdi {
        font: HFONT,
    },
}

impl Drop for FaceBackend {
    fn drop(&mut self) {
        if let Self::Gdi { font } = self {
            // SAFETY: the font is owned and no longer selected into any DC.
            let _ = unsafe { DeleteObject(HGDIOBJ(font.0)) };
        }
    }
}

/// A font face with the metrics needed for baseline alignment.
pub(crate) struct Face {
    backend: FaceBackend,
    ascent: i32,
    height: i32,
    #[cfg_attr(not(test), allow(dead_code))]
    resolved_family: String,
    #[cfg_attr(not(test), allow(dead_code))]
    effective_weight: i32,
}

impl Face {
    #[cfg(test)]
    fn new(family: &str, size: i32, dpi: u32, weight: i32) -> Option<Self> {
        let dwrite = DWriteContext::new().map(Rc::new);
        Self::new_with_engine(dwrite.as_ref(), family, size, dpi, weight)
    }

    fn new_with_engine(
        dwrite: Option<&Rc<DWriteContext>>,
        family: &str,
        size: i32,
        dpi: u32,
        weight: i32,
    ) -> Option<Self> {
        if let Some(dwrite) = dwrite
            && let Some(face) = Self::new_dwrite(Rc::clone(dwrite), family, size, dpi, weight)
        {
            return Some(face);
        }
        Self::new_gdi(family, size, dpi, weight)
    }

    fn new_dwrite(
        dwrite: Rc<DWriteContext>,
        family: &str,
        size: i32,
        dpi: u32,
        weight: i32,
    ) -> Option<Self> {
        let (collection, family_index) = dwrite.resolve_family(family)?;
        let (resolved_family, resolved_index) = if let Some(idx) = family_index {
            (family.to_owned(), Some(idx))
        } else if !family.eq_ignore_ascii_case(FALLBACK_FAMILY) {
            (
                FALLBACK_FAMILY.to_owned(),
                find_family_in_collection(&collection, FALLBACK_FAMILY),
            )
        } else {
            (FALLBACK_FAMILY.to_owned(), None)
        };

        let mut effective_weight = weight;
        if weight > FW_NORMAL.0 as i32
            && let Some(idx) = resolved_index
            && let Ok(font_family) = unsafe { collection.GetFontFamily(idx) }
            && let Ok(matching) = unsafe {
                font_family.GetFirstMatchingFont(
                    DWRITE_FONT_WEIGHT(weight),
                    DWRITE_FONT_STRETCH_NORMAL,
                    DWRITE_FONT_STYLE_NORMAL,
                )
            }
        {
            // Suppress synthetic bolding (e.g. LXGW WenKai Regular only ships weight 400).
            if unsafe { matching.GetSimulations() }.contains(DWRITE_FONT_SIMULATIONS_BOLD) {
                effective_weight = DWRITE_FONT_WEIGHT_NORMAL.0;
            }
        }

        let px_size = crate::candidate_window::scale_metric(size, dpi).max(1) as f32;
        let family_wide = to_wide_z(&resolved_family);
        let format = unsafe {
            dwrite.factory.CreateTextFormat(
                PCWSTR(family_wide.as_ptr()),
                resolved_index.is_some().then_some(&collection),
                DWRITE_FONT_WEIGHT(effective_weight),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                px_size,
                w!("zh-CN"),
            )
        }
        .ok()?;
        unsafe {
            let _ = format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        }
        let ellipsis = unsafe { dwrite.factory.CreateEllipsisTrimmingSign(&format) }.ok();

        let sample: Vec<u16> = "Ag你好".encode_utf16().collect();
        let (ascent, height) = if let Ok(layout) =
            unsafe { dwrite.factory.CreateTextLayout(&sample, &format, 4096.0, 4096.0) }
        {
            let mut line = [DWRITE_LINE_METRICS::default(); 1];
            let mut count = 0_u32;
            let _ = unsafe { layout.GetLineMetrics(Some(&mut line), &mut count) };
            if count > 0 && line[0].height > 0.0 {
                (
                    line[0].baseline.round().max(1.0) as i32,
                    line[0].height.ceil().max(1.0) as i32,
                )
            } else {
                (
                    px_size.round().max(1.0) as i32,
                    px_size.ceil().max(1.0) as i32,
                )
            }
        } else {
            (
                px_size.round().max(1.0) as i32,
                px_size.ceil().max(1.0) as i32,
            )
        };

        Some(Self {
            backend: FaceBackend::DirectWrite {
                dwrite,
                format,
                ellipsis,
            },
            ascent,
            height,
            resolved_family,
            effective_weight,
        })
    }

    fn new_gdi(family: &str, size: i32, dpi: u32, weight: i32) -> Option<Self> {
        let height = -crate::candidate_window::scale_metric(size, dpi).max(1);
        let mut font = create_gdi_font(family, height, weight);
        if font.is_invalid() {
            return None;
        }
        let mut resolved_family = family.to_owned();
        let mut metrics = TEXTMETRICW::default();
        // SAFETY: a temporary memory DC inspects and measures the font and is deleted before returning.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if !dc.is_invalid() {
                let mut old = SelectObject(dc, HGDIOBJ(font.0));
                let mut face_buf = [0_u16; 64];
                let face_len = GetTextFaceW(dc, Some(&mut face_buf));
                let actual = if face_len > 0 {
                    let end = face_buf[..usize::try_from(face_len).unwrap_or(0)]
                        .iter()
                        .position(|ch| *ch == 0)
                        .unwrap_or(face_len as usize);
                    String::from_utf16_lossy(&face_buf[..end])
                } else {
                    String::new()
                };
                if !actual.is_empty() {
                    resolved_family = actual.clone();
                }
                if !family.eq_ignore_ascii_case(FALLBACK_FAMILY)
                    && !actual.is_empty()
                    && !crate::system_fonts::font_family_matches(family, &actual)
                {
                    SelectObject(dc, old);
                    let _ = DeleteObject(HGDIOBJ(font.0));
                    let fallback = create_gdi_font(FALLBACK_FAMILY, height, weight);
                    if fallback.is_invalid() {
                        let _ = DeleteDC(dc);
                        return None;
                    }
                    font = fallback;
                    resolved_family = FALLBACK_FAMILY.to_owned();
                    old = SelectObject(dc, HGDIOBJ(font.0));
                }
                let _ = GetTextMetricsW(dc, &mut metrics);
                SelectObject(dc, old);
                let _ = DeleteDC(dc);
            }
        }
        Some(Self {
            backend: FaceBackend::Gdi { font },
            ascent: metrics.tmAscent,
            height: metrics.tmHeight.max(1),
            resolved_family,
            effective_weight: weight,
        })
    }

    #[cfg(test)]
    fn resolved_family(&self) -> &str {
        &self.resolved_family
    }

    #[cfg(test)]
    const fn effective_weight(&self) -> i32 {
        self.effective_weight
    }

    pub(crate) fn measure_width(&self, text: &str, fallback_dc: Option<HDC>) -> i32 {
        if text.is_empty() {
            return 0;
        }
        match &self.backend {
            FaceBackend::DirectWrite { dwrite, format, .. } => {
                let sanitized = sanitize_single_line(text);
                let wide: Vec<u16> = sanitized.encode_utf16().collect();
                if wide.is_empty() {
                    return 0;
                }
                let Ok(layout) = (unsafe {
                    dwrite
                        .factory
                        .CreateTextLayout(&wide, format, 32_768.0, 4_096.0)
                }) else {
                    return 0;
                };
                let mut metrics = DWRITE_TEXT_METRICS::default();
                if unsafe { layout.GetMetrics(&mut metrics) }.is_err() {
                    return 0;
                }
                (metrics.widthIncludingTrailingWhitespace.ceil() as i32).max(0)
            }
            FaceBackend::Gdi { font } => {
                let Some(dc) = fallback_dc.filter(|dc| !dc.is_invalid()) else {
                    return 0;
                };
                let wide: Vec<u16> = text.encode_utf16().collect();
                if wide.is_empty() {
                    return 0;
                }
                let mut size = SIZE::default();
                // SAFETY: `dc` is a valid compatible DC and `font` is live for the borrow.
                unsafe {
                    let old = SelectObject(dc, HGDIOBJ(font.0));
                    let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
                    SelectObject(dc, old);
                }
                size.cx.max(0)
            }
        }
    }
}

struct MeasureDc {
    dcs: RefCell<Option<(HDC, HDC)>>,
}

impl MeasureDc {
    fn new() -> Self {
        Self {
            dcs: RefCell::new(None),
        }
    }

    fn ensure_gdi_dc(&self) -> Option<HDC> {
        let mut slot = self.dcs.borrow_mut();
        if let Some((_, dc)) = *slot {
            return (!dc.is_invalid()).then_some(dc);
        }
        // SAFETY: acquires one screen-compatible memory DC lazily only when GDI fallback runs.
        let screen = unsafe { GetDC(None) };
        let dc = if !screen.is_invalid() {
            unsafe { CreateCompatibleDC(Some(screen)) }
        } else {
            HDC::default()
        };
        *slot = Some((screen, dc));
        (!dc.is_invalid()).then_some(dc)
    }

    fn measure(&self, face: &Face, text: &str) -> i32 {
        match &face.backend {
            FaceBackend::DirectWrite { .. } => face.measure_width(text, None),
            FaceBackend::Gdi { .. } => face.measure_width(text, self.ensure_gdi_dc()),
        }
    }
}

impl Drop for MeasureDc {
    fn drop(&mut self) {
        if let Some((screen, dc)) = self.dcs.borrow_mut().take() {
            // SAFETY: owns the memory DC and screen DC reference created in `ensure_gdi_dc`.
            unsafe {
                if !dc.is_invalid() {
                    let _ = DeleteDC(dc);
                }
                if !screen.is_invalid() {
                    let _ = ReleaseDC(None, screen);
                }
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct FontKey {
    dpi: u32,
    family: String,
    candidate: i32,
    annotation: i32,
    preedit: i32,
    preview: i32,
}

impl FontKey {
    fn new(skin: &CandidateSkin, dpi: u32) -> Self {
        Self {
            dpi: skin.effective_dpi(dpi),
            family: skin.font_family.clone(),
            candidate: skin.candidate_font_size,
            annotation: skin.annotation_font_size,
            preedit: skin.effective_preedit_font_size(),
            preview: skin.preview_font_size,
        }
    }
}

/// Fonts of one candidate window, created once per skin and DPI instead of on every paint.
pub(crate) struct FontSet {
    key: FontKey,
    candidate: Face,
    selected: Face,
    index: Face,
    preedit: Face,
    preview: Face,
    annotation: Face,
    detail: Face,
    subtitle: Face,
}

impl FontSet {
    pub(crate) fn new(skin: &CandidateSkin, dpi: u32) -> Option<Self> {
        let eff_dpi = skin.effective_dpi(dpi);
        let family = skin.font_family.as_str();
        let normal = FW_NORMAL.0 as i32;
        let semibold = FW_SEMIBOLD.0 as i32;
        let index_size = (skin.candidate_font_size * 3 / 4).max(9);
        let subtitle_size = (skin.candidate_font_size * 2 / 3).clamp(10, 13);
        let dwrite = DWriteContext::new().map(Rc::new);
        let dw = dwrite.as_ref();
        Some(Self {
            key: FontKey::new(skin, dpi),
            candidate: Face::new_with_engine(dw, family, skin.candidate_font_size, eff_dpi, normal)?,
            selected: Face::new_with_engine(dw, family, skin.candidate_font_size, eff_dpi, semibold)?,
            index: Face::new_with_engine(dw, INDEX_FAMILY, index_size, eff_dpi, semibold)?,
            preedit: Face::new_with_engine(
                dw,
                family,
                skin.effective_preedit_font_size(),
                eff_dpi,
                normal,
            )?,
            preview: Face::new_with_engine(dw, family, skin.preview_font_size, eff_dpi, normal)?,
            annotation: Face::new_with_engine(dw, family, skin.annotation_font_size, eff_dpi, normal)?,
            detail: Face::new_with_engine(dw, family, annotation_detail_font_size(skin), eff_dpi, normal)?,
            subtitle: Face::new_with_engine(dw, family, subtitle_size, eff_dpi, normal)?,
        })
    }

    pub(crate) fn matches(&self, skin: &CandidateSkin, dpi: u32) -> bool {
        self.key == FontKey::new(skin, dpi)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct HorizontalSlot {
    pub(crate) pill: RECT,
    pub(crate) index_left: i32,
    pub(crate) index_right: i32,
    pub(crate) text_left: i32,
    pub(crate) text_right: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HorizontalLayout {
    pub(crate) client_width: i32,
    pub(crate) client_height: i32,
    pub(crate) header_height: i32,
    pub(crate) content_top: i32,
    pub(crate) row_height: i32,
    pub(crate) gap: i32,
    pub(crate) slots: Vec<HorizontalSlot>,
    pub(crate) pager: Option<RECT>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_horizontal(
    rows: &[PaintRow],
    preedit: &str,
    waiting_hint: Option<&str>,
    has_pager: bool,
    prediction_mode: bool,
    eff_dpi: u32,
    max_width: Option<i32>,
    skin: &CandidateSkin,
    fonts: &FontSet,
) -> HorizontalLayout {
    let eff_dpi = eff_dpi.max(1);
    let body_pad = scale_metric(skin.padding.max(4), eff_dpi);
    let header_height = if skin.show_header {
        scale_metric(skin.logical_header_height(), eff_dpi)
    } else {
        0
    };
    let row_height = scale_metric(skin.logical_row_height(), eff_dpi).max(1);
    let content_top = header_height.saturating_add(body_pad);
    let client_height = header_height
        .saturating_add(body_pad.saturating_mul(2))
        .saturating_add(if rows.is_empty() { 0 } else { row_height })
        .max(1);
    let side_inset = scale_metric(skin.selection_inset.max(4), eff_dpi);
    let header_left = scale_metric(skin.header_text_left(), eff_dpi);
    let slot_gap = scale_metric(6, eff_dpi);
    let pad_left = if prediction_mode {
        (header_left - side_inset).max(scale_metric(8, eff_dpi))
    } else {
        (header_left - side_inset).max(scale_metric(11, eff_dpi))
    };
    let idx_gap = scale_metric(6, eff_dpi);
    let pad_right = scale_metric(11, eff_dpi);
    let suffix_gap = scale_metric(1, eff_dpi).max(1);
    let pager_reserve = if has_pager && !rows.is_empty() {
        scale_metric(28, eff_dpi)
    } else {
        0
    };
    let measure = MeasureDc::new();
    let suffix_w = measure.measure(&fonts.selected, PARTIAL_SUFFIX);

    let mut idx_widths = Vec::with_capacity(rows.len());
    let mut widths = Vec::with_capacity(rows.len());
    let effective_idx_gap = if prediction_mode { 0 } else { idx_gap };
    for row in rows {
        let idx_w = if prediction_mode {
            0
        } else {
            let idx_label = row.number.to_string();
            measure.measure(&fonts.index, &idx_label).max(1)
        };
        let word_w = measure
            .measure(&fonts.selected, &row.text)
            .max(measure.measure(&fonts.candidate, &row.text));
        let partial_w = if row.partial {
            suffix_gap + suffix_w
        } else {
            0
        };
        idx_widths.push(idx_w);
        widths.push(pad_left + idx_w + effective_idx_gap + word_w + partial_w + pad_right);
    }

    if let Some(cap) = max_width
        && !widths.is_empty()
    {
        let total_gaps = slot_gap.saturating_mul(widths.len().saturating_sub(1) as i32);
        let available = (cap - side_inset.saturating_mul(2) - pager_reserve - total_gaps)
            .max(widths.len() as i32 * 24);
        let sum_natural: i32 = widths.iter().sum();
        if sum_natural > available {
            let mut remaining = available;
            let mut unresolved: Vec<usize> = (0..widths.len()).collect();
            while !unresolved.is_empty() {
                let share = (remaining / unresolved.len() as i32).max(20);
                let mut narrowed = Vec::new();
                let mut fixed_any = false;
                for idx in unresolved {
                    if widths[idx] <= share {
                        remaining -= widths[idx];
                        fixed_any = true;
                    } else {
                        narrowed.push(idx);
                    }
                }
                unresolved = narrowed;
                if !fixed_any {
                    let count = unresolved.len() as i32;
                    let each = (remaining / count.max(1)).max(20);
                    let mut rem = remaining - each * count;
                    for idx in unresolved {
                        let extra = if rem > 0 {
                            rem -= 1;
                            1
                        } else {
                            0
                        };
                        widths[idx] = each + extra;
                    }
                    break;
                }
            }
        }
    }

    let mut slots = Vec::with_capacity(rows.len());
    let mut cursor_x = side_inset;
    for (idx, width) in widths.iter().copied().enumerate() {
        let idx_w = idx_widths[idx];
        let pill = RECT {
            left: cursor_x,
            top: content_top,
            right: cursor_x + width,
            bottom: content_top + row_height,
        };
        let index_left = pill.left + pad_left;
        let index_right = if prediction_mode {
            index_left
        } else {
            (index_left + idx_w).min(pill.right - 2)
        };
        let text_left = if prediction_mode {
            index_left
        } else {
            (index_right + effective_idx_gap).min(pill.right - 2)
        };
        let text_right = (pill.right - pad_right).max(text_left);
        slots.push(HorizontalSlot {
            pill,
            index_left,
            index_right,
            text_left,
            text_right,
        });
        cursor_x = pill.right + slot_gap;
    }

    let pager = slots.last().filter(|_| pager_reserve > 0).map(|last| RECT {
        left: last.pill.right + scale_metric(4, eff_dpi),
        top: content_top,
        right: last.pill.right + pager_reserve,
        bottom: content_top + row_height,
    });
    let slots_right = slots
        .last()
        .map_or(side_inset, |slot| slot.pill.right + pager_reserve + side_inset);
    let mut header_needed = header_left + measure.measure(&fonts.preedit, preedit);
    if let Some(hint) = waiting_hint.filter(|h| !h.is_empty()) {
        header_needed += scale_metric(16, eff_dpi) + measure.measure(&fonts.annotation, hint);
    } else if skin.show_segmented_preview && !prediction_mode {
        header_needed +=
            scale_metric(12, eff_dpi) + measure.measure(&fonts.preview, &preedit_preview(preedit));
    }
    let reserve = if skin.decoration == DecorationPreset::Cosmic {
        scale_metric(skin.planet_reserve(), eff_dpi)
    } else {
        scale_metric(14, eff_dpi)
    };
    header_needed += reserve;

    let min_width = scale_metric(skin.width.min(220), eff_dpi);
    let mut client_width = header_needed.max(slots_right).max(min_width);
    if let Some(cap) = max_width {
        client_width = client_width.min(cap.max(1));
    }

    HorizontalLayout {
        client_width: client_width.max(1),
        client_height,
        header_height,
        content_top,
        row_height,
        gap: scale_metric(skin.gap, eff_dpi),
        slots,
        pager,
    }
}

const ROW_TEXT: DRAW_TEXT_FORMAT =
    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0);
const CENTERED_LINE: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(
    DT_LEFT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0,
);
const RIGHT_LINE: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(
    DT_RIGHT.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_END_ELLIPSIS.0 | DT_NOPREFIX.0,
);

/// Fills an empty frame, used when the window state is unavailable.
pub(crate) fn paint_blank(target: HDC, client: RECT, skin: &CandidateSkin) {
    if let Some(mut canvas) = Canvas::create(
        target,
        client.right - client.left,
        client.bottom - client.top,
    ) {
        canvas.fill(Rgb::from(skin.surface));
        canvas.present(target);
    }
}

pub(crate) fn paint(target: HDC, client: RECT, dpi: u32, view: &PaintView<'_>, fonts: &FontSet) {
    let Some(mut canvas) = Canvas::create(
        target,
        client.right - client.left,
        client.bottom - client.top,
    ) else {
        return;
    };
    let skin = view.skin;
    let eff_dpi = skin.effective_dpi(dpi);
    let scale = eff_dpi as f32 / 96.0;
    let px = |value: f32| value * scale;
    let palette = Palette::new(skin);
    let active_subtitle_row =
        active_classics_subtitle_row(view.rows, view.selected_row, view.prediction_mode, skin);
    let active_subtitle = active_subtitle_row.map(|(_, sub)| sub);
    let horizontal_layout = skin.horizontal.then(|| {
        layout_horizontal(
            view.rows,
            view.preedit,
            view.waiting_hint,
            view.has_prev_page || view.has_next_page,
            view.prediction_mode,
            eff_dpi,
            Some(client.right - client.left),
            skin,
            fonts,
        )
    });
    let metrics = CandidateMetrics::for_comparison(view.rows.len(), dpi, skin, view.preedit);
    let primary_right = primary_column_right(client, dpi, skin, view.preedit);
    let right = primary_right as f32;
    let content_top = horizontal_layout
        .as_ref()
        .map_or(metrics.content_top, |layout| layout.content_top);
    let row_height = horizontal_layout
        .as_ref()
        .map_or(metrics.row_height, |layout| layout.row_height);
    let header_height = horizontal_layout
        .as_ref()
        .map_or(metrics.header_height, |layout| layout.header_height);
    let hairline = (scale.round() as i32).max(1);
    let has_header = skin.show_header && header_height > 0;
    let cosmic = skin.decoration == DecorationPreset::Cosmic;

    // Geometry first: every direct pixel write precedes the GDI text below.
    canvas.fill(palette.surface);
    if has_header {
        canvas.fill_rows(
            [0, 0, primary_right, header_height],
            palette.header_top,
            palette.header_bottom,
        );
        if cosmic {
            let p_scale = scale * skin.planet_scale();
            let center = (
                right - px(skin.planet_reserve() as f32 / 2.0),
                header_height as f32 / 2.0,
            );
            let star_scale = if palette.night { 1.0 } else { 0.42 };
            for (dx, dy, radius, alpha) in [
                (-28.0, -9.0, 1.15, 0.85),
                (-46.0, 6.0, 0.95, 0.55),
                (-17.0, 11.0, 0.85, 0.50),
                (18.0, -10.0, 0.95, 0.65),
            ] {
                canvas.disc(
                    center.0 + dx * p_scale,
                    center.1 + dy * p_scale,
                    radius * p_scale,
                    palette.stars,
                    alpha * star_scale,
                );
            }
            canvas.planet(center, p_scale, &palette);
        }
        let inset = px(10.0) as i32;
        canvas.fill_rows(
            [
                inset,
                header_height - hairline,
                primary_right - inset,
                header_height,
            ],
            palette.separator,
            palette.separator,
        );
    }
    if let Some(gloss) = palette.gloss {
        // One pixel row under the window border, clear of the rounded corners.
        let inset = px(skin.corner_radius.max(1) as f32) as i32;
        let width = canvas.width;
        canvas.fill_rows([inset, hairline, width - inset, hairline * 2], gloss, gloss);
    }
    if let Some(hlayout) = horizontal_layout.as_ref() {
        if skin.show_separators && hlayout.slots.len() > 1 {
            let sep_top = content_top + row_height * 22 / 100;
            let sep_bottom = content_top + row_height - row_height * 22 / 100;
            for index in 1..hlayout.slots.len() {
                if view
                    .selected_row
                    .is_some_and(|sel| index == sel || index == sel + 1)
                {
                    continue;
                }
                let mid_x = (hlayout.slots[index - 1].pill.right + hlayout.slots[index].pill.left) / 2;
                canvas.fill_rows(
                    [mid_x, sep_top, mid_x + hairline, sep_bottom],
                    palette.row_separator,
                    palette.row_separator,
                );
            }
        }
        if let Some(selected_row) = view.selected_row
            && let Some(slot) = hlayout.slots.get(selected_row)
        {
            let pill = [
                slot.pill.left as f32,
                slot.pill.top as f32 + px(PILL_VERTICAL_INSET),
                slot.pill.right as f32,
                slot.pill.bottom as f32 - px(PILL_VERTICAL_INSET),
            ];
            let radius = px(skin.selection_radius as f32);
            if view.prediction_mode {
                canvas.round_rect(
                    pill,
                    radius,
                    palette.prediction_selected,
                    palette.prediction_selected,
                );
            } else {
                canvas.round_rect(pill, radius, palette.selected_top, palette.selected_bottom);
                let bar_w = ((skin.selection_bar_width as f32 * scale).round() as i32).max(2) as f32;
                let pill_h = (pill[3] - pill[1]).max(1.0);
                let bar_h = (skin.selection_bar_height as f32 * scale)
                    .round()
                    .min((pill_h - px(6.0)).max(4.0));
                let bar_x = (pill[0] + px(3.0)).round();
                let bar_y = ((pill[1] + pill[3] - bar_h) * 0.5).round();
                let bar_r = if skin.window_corner == WindowCorner::Square {
                    px(1.0).min(bar_w * 0.5)
                } else {
                    bar_w * 0.5
                };
                canvas.round_rect(
                    [bar_x, bar_y, bar_x + bar_w, bar_y + bar_h],
                    bar_r,
                    palette.selection_indicator,
                    palette.selection_indicator,
                );
            }
        }
    } else {
        if skin.show_separators {
            for index in 1..view.rows.len() {
                if view
                    .selected_row
                    .is_some_and(|sel| index == sel || index == sel + 1)
                {
                    continue;
                }
                let y = content_top + row_height * index as i32;
                let inset = px(skin.text_left() as f32) as i32;
                canvas.fill_rows(
                    [inset, y - hairline, primary_right - px(14.0) as i32, y],
                    palette.row_separator,
                    palette.row_separator,
                );
            }
        }
        if let Some(selected_row) = view.selected_row
            && selected_row < view.rows.len()
        {
            let top = (content_top + row_height * selected_row as i32) as f32;
            let inset = px(skin.selection_inset as f32);
            let pill = [
                inset,
                top + px(PILL_VERTICAL_INSET),
                right - inset,
                top + row_height as f32 - px(PILL_VERTICAL_INSET),
            ];
            let radius = px(skin.selection_radius as f32);
            if view.prediction_mode {
                canvas.round_rect(
                    pill,
                    radius,
                    palette.prediction_selected,
                    palette.prediction_selected,
                );
            } else {
                canvas.round_rect(pill, radius, palette.selected_top, palette.selected_bottom);
                let bar_w = ((skin.selection_bar_width as f32 * scale).round() as i32).max(2) as f32;
                let pill_h = (pill[3] - pill[1]).max(1.0);
                let bar_h = (skin.selection_bar_height as f32 * scale)
                    .round()
                    .min((pill_h - px(6.0)).max(4.0));
                let bar_x = (pill[0] + px(4.0)).round();
                let bar_y = ((pill[1] + pill[3] - bar_h) * 0.5).round();
                let bar_r = if skin.window_corner == WindowCorner::Square {
                    px(1.0).min(bar_w * 0.5)
                } else {
                    bar_w * 0.5
                };
                canvas.round_rect(
                    [bar_x, bar_y, bar_x + bar_w, bar_y + bar_h],
                    bar_r,
                    palette.selection_indicator,
                    palette.selection_indicator,
                );
            }
        }
    }
    if skin.show_diagnostics {
        canvas.fill_rows(
            [
                primary_right,
                px(8.0) as i32,
                primary_right + hairline,
                client.bottom - px(8.0) as i32,
            ],
            palette.separator,
            palette.separator,
        );
    }

    if skin.window_corner == WindowCorner::Square {
        // The window manager outlines only rounded windows; a square one draws its own border,
        // one device pixel like theirs.
        let border = Rgb::from(skin.border);
        let (width, height) = (canvas.width, canvas.height);
        for edge in [
            [0, 0, width, 1],
            [0, height - 1, width, height],
            [0, 0, 1, height],
            [width - 1, 0, width, height],
        ] {
            canvas.fill_rows(edge, border, border);
        }
    }

    // Text.
    let logical_text_left = skin.text_left();
    let header_left = scale_metric(skin.header_text_left(), eff_dpi);
    let text_left = if skin.horizontal {
        scale_metric(logical_text_left, eff_dpi)
    } else {
        px(logical_text_left as f32) as i32
    };
    if has_header {
        let preedit_right = if cosmic {
            primary_right - px(skin.planet_reserve() as f32) as i32
        } else {
            primary_right - px(14.0) as i32
        };
        let header = RECT {
            left: header_left,
            top: 0,
            right: preedit_right,
            bottom: header_height,
        };
        canvas.text(
            &fonts.preedit,
            if view.prediction_mode {
                palette.muted
            } else {
                palette.preedit
            },
            view.preedit,
            header,
            CENTERED_LINE,
        );
        let preedit_used = canvas.text_width(&fonts.preedit, view.preedit);
        let mut header_content_end = header_left.saturating_add(preedit_used);
        let mut hint_drawn = false;
        if let Some(hint) = view.waiting_hint.filter(|hint| !hint.is_empty()) {
            // Only where it fits after the typed text, which always wins the space.
            let needed = canvas.text_width(&fonts.annotation, hint);
            if header_content_end + px(16.0) as i32 + needed <= header.right {
                canvas.text(&fonts.annotation, palette.muted, hint, header, RIGHT_LINE);
                hint_drawn = true;
            }
        }
        if skin.show_segmented_preview && !hint_drawn && !view.prediction_mode {
            let preview = preedit_preview(view.preedit);
            let preview_left = header_content_end + px(12.0) as i32;
            canvas.text(
                &fonts.preview,
                palette.muted,
                &preview,
                RECT {
                    left: preview_left,
                    ..header
                },
                CENTERED_LINE,
            );
            header_content_end = preview_left.saturating_add(canvas.text_width(&fonts.preview, &preview));
        }
        if skin.horizontal
            && !hint_drawn
            && let Some(subtitle) = active_subtitle
        {
            // Horizontal mode keeps candidate pills compact and places the subtitle in the
            // natural right-side breathing room of the header with 0px window size delta.
            let sub_left = header_content_end.saturating_add(px(HEADER_SUBTITLE_GAP_LOGICAL) as i32);
            let avail_w = header.right - sub_left;
            let sub_w = canvas.text_width(&fonts.subtitle, subtitle);
            let min_needed = sub_w.min(px(INLINE_SUBTITLE_MIN_LOGICAL_WIDTH) as i32);
            if avail_w >= min_needed && avail_w > 0 {
                canvas.text(
                    &fonts.subtitle,
                    palette.muted,
                    subtitle,
                    RECT {
                        left: sub_left,
                        ..header
                    },
                    RIGHT_LINE,
                );
            }
        }
    }
    if let Some(hlayout) = horizontal_layout.as_ref() {
        for (index, (row, slot)) in view.rows.iter().zip(&hlayout.slots).enumerate() {
            let selected = view.selected_row == Some(index);
            let face = if selected {
                &fonts.selected
            } else {
                &fonts.candidate
            };
            let baseline = slot.pill.top + (row_height - face.height) / 2 + face.ascent;
            let text_top = baseline - face.ascent;
            let text_bottom = text_top + face.height;
            if !view.prediction_mode {
                canvas.text(
                    &fonts.index,
                    if selected {
                        palette.selected_index
                    } else {
                        palette.muted
                    },
                    &row.number.to_string(),
                    RECT {
                        left: slot.index_left,
                        top: baseline - fonts.index.ascent,
                        right: slot.index_right,
                        bottom: baseline - fonts.index.ascent + fonts.index.height,
                    },
                    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0),
                );
            }
            canvas.text(
                face,
                if selected && !view.prediction_mode {
                    palette.selected_text
                } else {
                    palette.text
                },
                &row.text,
                RECT {
                    left: slot.text_left,
                    top: text_top,
                    right: slot.text_right,
                    bottom: text_bottom,
                },
                ROW_TEXT,
            );
            if row.partial {
                let text_width = canvas.text_width(face, &row.text);
                let suffix_gap = (px(1.0) as i32).max(1);
                let suffix_left = slot
                    .text_left
                    .saturating_add(text_width)
                    .saturating_add(suffix_gap);
                let suffix_width = canvas.text_width(face, PARTIAL_SUFFIX);
                if suffix_left.saturating_add(suffix_width) <= slot.text_right {
                    canvas.text(
                        face,
                        if selected && !view.prediction_mode {
                            palette.selected_index
                        } else {
                            palette.muted
                        },
                        PARTIAL_SUFFIX,
                        RECT {
                            left: suffix_left,
                            top: text_top,
                            right: slot.text_right,
                            bottom: text_bottom,
                        },
                        DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0),
                    );
                }
            }
        }
        if let Some(pager) = hlayout.pager.filter(|r| r.right <= canvas.width) {
            let mid = (pager.left + pager.right) / 2;
            let dimmed = palette.muted.mix(palette.surface, 0.55);
            let prev_color = if view.has_prev_page { palette.muted } else { dimmed };
            let next_color = if view.has_next_page { palette.muted } else { dimmed };
            let pager_fmt = DRAW_TEXT_FORMAT(DT_CENTER.0 | DT_VCENTER.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0);
            canvas.text(
                &fonts.index,
                prev_color,
                "‹",
                RECT { left: pager.left, top: pager.top, right: mid, bottom: pager.bottom },
                pager_fmt,
            );
            canvas.text(
                &fonts.index,
                next_color,
                "›",
                RECT { left: mid, top: pager.top, right: pager.right, bottom: pager.bottom },
                pager_fmt,
            );
        }
        canvas.present(target);
        return;
    }
    let candidate_right = if skin.show_annotations {
        (right * 0.68) as i32
    } else {
        primary_right - px(14.0) as i32
    };
    let index_left_logical =
        (skin.selection_inset.max(5) + 4 + skin.selection_bar_width + 3) as f32;
    let index_right_logical = if logical_text_left >= 38 {
        INDEX_RIGHT
    } else {
        (logical_text_left - 8)
            .max(index_left_logical as i32 + 10) as f32
    };
    let row_text_left = if view.prediction_mode {
        scale_metric(16, eff_dpi)
    } else {
        text_left
    };
    for (index, row) in view.rows.iter().enumerate() {
        let selected = view.selected_row == Some(index);
        let active_selected = selected && !view.prediction_mode;
        let top = content_top + row_height * index as i32;
        let face = if active_selected {
            &fonts.selected
        } else {
            &fonts.candidate
        };
        let baseline = top + (row_height - face.height) / 2 + face.ascent;
        if !view.prediction_mode {
            canvas.text(
                &fonts.index,
                if active_selected {
                    palette.selected_index
                } else {
                    palette.muted
                },
                &row.number.to_string(),
                RECT {
                    left: px(index_left_logical) as i32,
                    top: baseline - fonts.index.ascent,
                    right: px(index_right_logical) as i32,
                    bottom: baseline - fonts.index.ascent + fonts.index.height,
                },
                DRAW_TEXT_FORMAT(DT_RIGHT.0 | DT_TOP.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0),
            );
        }
        let text_top = baseline - face.ascent;
        let text_bottom = text_top + face.height;
        canvas.text(
            face,
            if active_selected {
                palette.selected_text
            } else {
                palette.text
            },
            &row.text,
            RECT {
                left: row_text_left,
                top: text_top,
                right: candidate_right,
                bottom: text_bottom,
            },
            ROW_TEXT,
        );
        let text_width = canvas.text_width(face, &row.text);
        let mut content_end = row_text_left.saturating_add(text_width);
        if row.partial {
            let suffix_gap = (px(1.0) as i32).max(1);
            let suffix_left = content_end.saturating_add(suffix_gap);
            let suffix_width = canvas.text_width(face, PARTIAL_SUFFIX);
            if suffix_left.saturating_add(suffix_width) <= candidate_right {
                canvas.text(
                    face,
                    if active_selected {
                        palette.selected_index
                    } else {
                        palette.muted
                    },
                    PARTIAL_SUFFIX,
                    RECT {
                        left: suffix_left,
                        top: text_top,
                        right: candidate_right,
                        bottom: text_bottom,
                    },
                    DRAW_TEXT_FORMAT(DT_LEFT.0 | DT_TOP.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0),
                );
                content_end = suffix_left.saturating_add(suffix_width);
            }
        }
        let has_visible_annotation = skin.show_annotations
            && row.annotation.as_deref().is_some_and(|ann| !ann.is_empty());
        if let Some(annotation) = row
            .annotation
            .as_deref()
            .filter(|ann| skin.show_annotations && !ann.is_empty())
        {
            let color = if active_selected {
                palette.selected_index
            } else {
                palette.muted
            };
            let area = RECT {
                left: (right * 0.58) as i32,
                top,
                right: primary_right - px(16.0) as i32,
                bottom: top + row_height,
            };
            let lines = annotation_lines(annotation);
            match lines.detail {
                Some(detail) => {
                    let (label_rect, detail_rect) = annotation_two_line_rects(area, dpi, skin);
                    canvas.text(
                        &fonts.annotation,
                        color,
                        lines.label,
                        label_rect,
                        RIGHT_LINE,
                    );
                    canvas.text(&fonts.detail, color, detail, detail_rect, RIGHT_LINE);
                }
                None => canvas.text(&fonts.annotation, color, lines.label, area, RIGHT_LINE),
            }
        }
        if !has_visible_annotation
            && let Some((_, subtitle)) = active_subtitle_row.filter(|(idx, _)| *idx == index)
        {
            // Vertical mode tucks the classics attribution into the right-side whitespace of
            // the active candidate row (0px width/height jitter; auto-elides or hides on long rows).
            let sub_right = primary_right - px((skin.selection_inset + 10).max(14) as f32) as i32;
            let sub_left = content_end.saturating_add(px(INLINE_SUBTITLE_GAP_LOGICAL) as i32);
            let avail_w = sub_right - sub_left;
            let sub_w = canvas.text_width(&fonts.subtitle, subtitle);
            let min_needed = sub_w.min(px(INLINE_SUBTITLE_MIN_LOGICAL_WIDTH) as i32);
            if avail_w >= min_needed && avail_w > 0 {
                let sub_color = if active_selected {
                    palette.selected_index
                } else {
                    palette.muted
                };
                canvas.text(
                    &fonts.subtitle,
                    sub_color,
                    subtitle,
                    RECT {
                        left: sub_left,
                        top,
                        right: sub_right,
                        bottom: top + row_height,
                    },
                    RIGHT_LINE,
                );
            }
        }
    }
    if skin.show_diagnostics {
        paint_rerank_column(
            &canvas,
            &metrics,
            primary_right,
            client,
            scale,
            view,
            fonts,
            &palette,
        );
    }
    canvas.present(target);
}

#[allow(clippy::too_many_arguments)]
fn paint_rerank_column(
    canvas: &Canvas,
    metrics: &CandidateMetrics,
    left: i32,
    client: RECT,
    scale: f32,
    view: &PaintView<'_>,
    fonts: &FontSet,
    palette: &Palette,
) {
    let px = |value: f32| (value * scale) as i32;
    let text_left = left + px(14.0);
    let text_right = client.right - px(12.0);
    canvas.text(
        &fonts.annotation,
        palette.muted,
        "重排结果对照",
        RECT {
            left: text_left,
            top: 0,
            right: text_right,
            bottom: metrics.header_height,
        },
        CENTERED_LINE,
    );
    let state = view
        .rerank_preview
        .map_or(ime_types::ContextPreviewState::Unavailable, |preview| {
            preview.state
        });
    if state != ime_types::ContextPreviewState::Ready {
        let label = if state == ime_types::ContextPreviewState::WaitingForCandidates {
            "等待候选…"
        } else {
            "暂无重排结果"
        };
        canvas.text(
            &fonts.annotation,
            palette.muted,
            label,
            RECT {
                left: text_left,
                top: metrics.content_top,
                right: text_right,
                bottom: metrics.content_top + metrics.row_height,
            },
            CENTERED_LINE,
        );
        return;
    }
    let Some(preview) = view.rerank_preview else {
        return;
    };
    for (index, entry) in preview.entries.iter().take(5).enumerate() {
        let top = metrics.content_top + metrics.row_height * index as i32;
        let split = top + metrics.row_height * 3 / 5;
        canvas.text(
            &fonts.candidate,
            palette.text,
            &format!("{}  {}", index + 1, entry.text),
            RECT {
                left: text_left,
                top,
                right: text_right,
                bottom: split,
            },
            CENTERED_LINE,
        );
        let origin = if entry.original_rank == 0 {
            "主列外".to_owned()
        } else {
            format!("主列第 {} 位", entry.original_rank)
        };
        canvas.text(
            &fonts.detail,
            palette.muted,
            &format!(
                "{origin}，{}，基础分 {:.2}",
                if entry.partial { "部分" } else { "完整" },
                entry.score
            ),
            RECT {
                left: text_left,
                top: split,
                right: text_right,
                bottom: top + metrics.row_height,
            },
            CENTERED_LINE,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_rect_distance_is_negative_inside_and_rounds_the_corner() {
        let rect = [0.0, 0.0, 20.0, 10.0];
        assert!(round_rect_distance(10.0, 5.0, rect, 4.0) < 0.0);
        assert!((round_rect_distance(10.0, -2.0, rect, 4.0) - 2.0).abs() < 1e-4);
        // The square corner point lies outside a rounded corner of radius 4.
        assert!(round_rect_distance(0.2, 0.2, rect, 4.0) > 0.0);
        assert!(round_rect_distance(0.2, 0.2, rect, 0.0) < 0.0);
    }

    #[test]
    fn colors_round_trip_between_colorref_and_dib_pixels() {
        let color = Rgb::from(COLORREF(0x0033_2211));
        assert_eq!(color.colorref(), COLORREF(0x0033_2211));
        assert_eq!(color.pixel(), 0x0011_2233);
        assert_eq!(color.mix(WHITE, 1.0).pixel(), 0x00FF_FFFF);
        assert!(Rgb::from(COLORREF(0x002C_1F1B)).luminance() < 0.45);
    }

    #[test]
    fn row_label_keeps_the_numbered_accessible_form() {
        let row = PaintRow {
            number: 3,
            text: "拟好".into(),
            partial: false,
            annotation: None,
            subtitle: None,
        };
        assert_eq!(row.label(), "3. 拟好");

        let partial = PaintRow {
            number: 2,
            text: "当码农想要个".into(),
            partial: true,
            annotation: None,
            subtitle: None,
        };
        assert_eq!(partial.label(), "2. 当码农想要个..");
    }

    #[test]
    fn partial_rows_paint_muted_dots_after_candidate_text() {
        let _counter_guard = crate::candidate_window::test_render_guard();
        let skin = CandidateSkin::default();
        let dpi = 96;
        let fonts = FontSet::new(&skin, dpi).expect("fonts");
        let metrics = CandidateMetrics::for_comparison(2, dpi, &skin, "dangmanong");
        let client = RECT {
            left: 0,
            top: 0,
            right: metrics.client_width,
            bottom: metrics.client_height,
        };
        let render_pixels = |partial: bool| unsafe {
            let screen = windows::Win32::Graphics::Gdi::GetDC(None);
            let mut canvas =
                Canvas::create(screen, client.right, client.bottom).expect("offscreen canvas");
            let rows = [
                PaintRow {
                    number: 1,
                    text: "当码农".into(),
                    partial,
                    annotation: None,
                    subtitle: None,
                },
                PaintRow {
                    number: 2,
                    text: "当".into(),
                    partial,
                    annotation: None,
                    subtitle: None,
                },
            ];
            paint(
                canvas.dc,
                client,
                dpi,
                &PaintView {
                    rows: &rows,
                    selected_row: Some(0),
                    preedit: "dangmanong",
                    skin: &skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: false,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &fonts,
            );
            let text_w_row0 = canvas.text_width(&fonts.selected, "当码农");
            let text_w_row1 = canvas.text_width(&fonts.candidate, "当");
            let pixels = canvas.pixels().to_vec();
            windows::Win32::Graphics::Gdi::ReleaseDC(None, screen);
            (pixels, text_w_row0, text_w_row1)
        };

        let (plain, text_w_row0, text_w_row1) = render_pixels(false);
        let (with_dots, _, _) = render_pixels(true);
        let width = client.right as usize;
        let changed_in_rect = |x0: i32, y0: i32, x1: i32, y1: i32| {
            let mut changed = 0_usize;
            for y in y0..y1 {
                for x in x0..x1 {
                    let idx = y as usize * width + x as usize;
                    if plain[idx] != with_dots[idx] {
                        changed += 1;
                    }
                }
            }
            changed
        };
        // Selected row (row 0) and unselected row (row 1) both paint trailing '..' to the right
        // of their candidate glyphs, without altering pixels inside the candidate glyph span.
        let row0_top = metrics.content_top;
        let row1_top = metrics.content_top + metrics.row_height;
        assert_eq!(
            changed_in_rect(TEXT_LEFT, row0_top, TEXT_LEFT + text_w_row0, row0_top + metrics.row_height),
            0
        );
        assert!(
            changed_in_rect(
                TEXT_LEFT + text_w_row0,
                row0_top,
                TEXT_LEFT + text_w_row0 + 24,
                row0_top + metrics.row_height,
            ) > 0,
            "selected partial row must paint muted '..' after text"
        );
        assert_eq!(
            changed_in_rect(TEXT_LEFT, row1_top, TEXT_LEFT + text_w_row1, row1_top + metrics.row_height),
            0
        );
        assert!(
            changed_in_rect(
                TEXT_LEFT + text_w_row1,
                row1_top,
                TEXT_LEFT + text_w_row1 + 24,
                row1_top + metrics.row_height,
            ) > 0,
            "unselected partial row must paint muted '..' after text"
        );
    }

    #[test]
    fn missing_custom_font_falls_back_to_microsoft_yahei_ui_instead_of_arial() {
        let face = Face::new("MissingFontForTestOnly", 18, 96, FW_NORMAL.0 as i32)
            .expect("fallback font must load");
        assert_ne!(face.resolved_family(), "Arial");
        assert!(
            resolved_face_matches(FALLBACK_FAMILY, face.resolved_family()),
            "unexpected resolved face: {}",
            face.resolved_family()
        );
        unsafe {
            let screen = GetDC(None);
            let mut canvas = Canvas::create(screen, 120, 40).expect("offscreen canvas");
            canvas.fill(Rgb([255.0, 249.0, 239.0]));
            canvas.text(
                &face,
                Rgb([43.0, 33.0, 26.0]),
                "你好",
                RECT {
                    left: 8,
                    top: 4,
                    right: 112,
                    bottom: 36,
                },
                ROW_TEXT,
            );
            let bg = Rgb([255.0, 249.0, 239.0]).pixel();
            let painted = canvas.pixels().iter().filter(|&&p| p != bg).count();
            ReleaseDC(None, screen);
            assert!(painted > 0, "expected non-blank fallback glyph pixels");
        }
    }

    #[test]
    fn regular_only_font_suppresses_synthetic_bold_while_native_bold_keeps_weight() {
        let segoe = Face::new("Segoe UI", 14, 96, FW_SEMIBOLD.0 as i32).expect("Segoe UI");
        assert_eq!(segoe.effective_weight(), FW_SEMIBOLD.0 as i32);

        let yahei =
            Face::new(FALLBACK_FAMILY, 18, 96, FW_SEMIBOLD.0 as i32).expect("Microsoft YaHei UI");
        assert_eq!(yahei.effective_weight(), FW_SEMIBOLD.0 as i32);

        let wenkai = Face::new(
            ime_preferences_windows::DEFAULT_FONT_FAMILY,
            18,
            96,
            FW_SEMIBOLD.0 as i32,
        )
        .expect("LXGW WenKai or fallback");
        if ime_preferences_windows::font_face_matches(
            ime_preferences_windows::DEFAULT_FONT_FAMILY,
            wenkai.resolved_family(),
        ) {
            assert_eq!(wenkai.effective_weight(), FW_NORMAL.0 as i32);
            unsafe {
                let screen = GetDC(None);
                let mut canvas = Canvas::create(screen, 120, 40).expect("offscreen canvas");
                canvas.fill(Rgb([59.0, 112.0, 178.0]));
                canvas.text(
                    &wenkai,
                    Rgb([255.0, 255.0, 255.0]),
                    "啊",
                    RECT {
                        left: 10,
                        top: 4,
                        right: 100,
                        bottom: 36,
                    },
                    ROW_TEXT,
                );
                let bg = Rgb([59.0, 112.0, 178.0]).pixel();
                let painted = canvas.pixels().iter().filter(|&&p| p != bg).count();
                ReleaseDC(None, screen);
                assert!(painted > 0, "expected non-blank LXGW WenKai glyph pixels");
            }
        }
    }

    #[test]
    fn mixed_directwrite_and_gdi_fallback_preserves_transparent_background() {
        let dw_face = Face::new("Segoe UI", 14, 96, FW_SEMIBOLD.0 as i32).expect("Segoe UI");
        let gdi_face = Face::new_gdi(FALLBACK_FAMILY, 18, 96, FW_NORMAL.0 as i32).expect("GDI face");
        unsafe {
            let screen = GetDC(None);
            let mut canvas = Canvas::create(screen, 160, 44).expect("offscreen canvas");
            let bg_rgb = Rgb([27.0, 31.0, 44.0]);
            canvas.fill(bg_rgb);
            canvas.text(
                &dw_face,
                Rgb([156.0, 167.0, 190.0]),
                "1.",
                RECT {
                    left: 6,
                    top: 6,
                    right: 28,
                    bottom: 38,
                },
                ROW_TEXT,
            );
            canvas.text(
                &gdi_face,
                Rgb([220.0, 230.0, 245.0]),
                "你好",
                RECT {
                    left: 32,
                    top: 6,
                    right: 140,
                    bottom: 38,
                },
                ROW_TEXT,
            );
            let bg = bg_rgb.pixel();
            let pixels = canvas.pixels();
            let mut right_painted = 0_usize;
            for y in 6..38 {
                for x in 32..140 {
                    if pixels[y * 160 + x] != bg {
                        right_painted += 1;
                    }
                }
            }
            let white_pixels = pixels.iter().filter(|&&p| p == 0x00FF_FFFF).count();
            ReleaseDC(None, screen);
            assert!(right_painted > 0, "expected GDI fallback glyph pixels");
            assert_eq!(white_pixels, 0, "unexpected opaque white background box");
        }
    }

    #[test]
    fn missing_font_refreshes_system_font_collection_at_most_once_per_context() {
        let dwrite = Rc::new(DWriteContext::new().expect("dwrite"));
        for _ in 0..6 {
            let face = Face::new_with_engine(
                Some(&dwrite),
                "MissingFontForTestOnly",
                18,
                96,
                FW_NORMAL.0 as i32,
            )
            .expect("fallback face");
            assert!(resolved_face_matches(FALLBACK_FAMILY, face.resolved_family()));
        }
        assert_eq!(dwrite.refresh_calls.get(), 1);
    }

    #[test]
    fn directwrite_canvas_renders_color_emoji_and_stem_symbols() {
        let dwrite = Rc::new(DWriteContext::new().expect("dwrite"));
        let face = Face::new_with_engine(
            Some(&dwrite),
            "Segoe UI",
            22,
            96,
            FW_NORMAL.0 as i32,
        )
        .expect("DirectWrite face");
        unsafe {
            let screen = GetDC(None);
            let bg_rgb = Rgb([40.0, 40.0, 40.0]);
            let bg = bg_rgb.pixel();

            let mut emoji_canvas = Canvas::create(screen, 160, 56).expect("emoji canvas");
            emoji_canvas.fill(bg_rgb);
            emoji_canvas.text(
                &face,
                Rgb([240.0, 240.0, 240.0]),
                "😂 🚀",
                RECT {
                    left: 8,
                    top: 6,
                    right: 152,
                    bottom: 50,
                },
                ROW_TEXT,
            );
            let emoji_pixels = emoji_canvas.pixels();
            let emoji_painted = emoji_pixels.iter().filter(|&&p| p != bg).count();
            let chromatic = emoji_pixels
                .iter()
                .filter(|&&p| {
                    let r = (p >> 16) & 0xFF;
                    let g = (p >> 8) & 0xFF;
                    let b = p & 0xFF;
                    r.abs_diff(g) >= 24 || g.abs_diff(b) >= 24 || r.abs_diff(b) >= 24
                })
                .count();
            assert!(emoji_painted > 0, "expected emoji pixels on canvas");
            assert!(
                chromatic > 0,
                "expected color emoji pixels beyond monochrome grayscale"
            );

            let mut stem_canvas = Canvas::create(screen, 200, 56).expect("stem canvas");
            stem_canvas.fill(bg_rgb);
            stem_canvas.text(
                &face,
                Rgb([240.0, 240.0, 240.0]),
                "∑ ∫ ℝ ∀",
                RECT {
                    left: 8,
                    top: 6,
                    right: 192,
                    bottom: 50,
                },
                ROW_TEXT,
            );
            let stem_painted = stem_canvas.pixels().iter().filter(|&&p| p != bg).count();
            ReleaseDC(None, screen);
            assert!(stem_painted > 0, "expected STEM symbol glyph pixels");
        }
    }

    #[test]
    fn classics_inline_subtitle_keeps_zero_size_delta_in_vertical_and_horizontal_modes() {
        let _counter_guard = crate::candidate_window::test_render_guard();
        let dpi = 96;
        for (horizontal, dark) in [(false, false), (false, true), (true, false), (true, true)] {
            let mut skin = CandidateSkin::default();
            skin.horizontal = horizontal;
            if dark {
                skin.surface = Rgb([0x1B as f32, 0x1F as f32, 0x2C as f32]).colorref();
                skin.header_surface = Rgb([0x26 as f32, 0x2D as f32, 0x45 as f32]).colorref();
                skin.header_end = skin.surface;
                skin.text = Rgb([0xF2 as f32, 0xE9 as f32, 0xDA as f32]).colorref();
                skin.muted_text = Rgb([0x8A as f32, 0x92 as f32, 0xA8 as f32]).colorref();
                skin.selected_start = Rgb([0xF7 as f32, 0xE0 as f32, 0xA6 as f32]).colorref();
                skin.selected_end = Rgb([0xEF as f32, 0xD0 as f32, 0x8A as f32]).colorref();
                skin.selected_text = Rgb([0x2A as f32, 0x20 as f32, 0x18 as f32]).colorref();
            }
            let fonts = FontSet::new(&skin, dpi).expect("fonts");
            let plain_rows = vec![
                PaintRow {
                    number: 1,
                    text: "芝麻开门".into(),
                    partial: false,
                    annotation: None,
                    subtitle: None,
                },
                PaintRow {
                    number: 2,
                    text: "芝麻".into(),
                    partial: true,
                    annotation: None,
                    subtitle: None,
                },
                PaintRow {
                    number: 3,
                    text: "只".into(),
                    partial: true,
                    annotation: None,
                    subtitle: None,
                },
                PaintRow {
                    number: 4,
                    text: "知".into(),
                    partial: true,
                    annotation: None,
                    subtitle: None,
                },
                PaintRow {
                    number: 5,
                    text: "直".into(),
                    partial: true,
                    annotation: None,
                    subtitle: None,
                },
            ];
            let mut sub_rows = plain_rows.clone();
            sub_rows[0].subtitle = Some("一千零一夜".into());

            let (plain_w, plain_h, sub_w, sub_h, header_h, content_top, row_h) = if horizontal {
                let p = layout_horizontal(
                    &plain_rows,
                    "zhimakaimen",
                    None,
                    false,
                    false,
                    dpi,
                    Some(800),
                    &skin,
                    &fonts,
                );
                let s = layout_horizontal(
                    &sub_rows,
                    "zhimakaimen",
                    None,
                    false,
                    false,
                    dpi,
                    Some(800),
                    &skin,
                    &fonts,
                );
                (
                    p.client_width,
                    p.client_height,
                    s.client_width,
                    s.client_height,
                    p.header_height,
                    p.content_top,
                    p.row_height,
                )
            } else {
                let p =
                    CandidateMetrics::for_comparison(plain_rows.len(), dpi, &skin, "zhimakaimen");
                let s = CandidateMetrics::for_comparison(sub_rows.len(), dpi, &skin, "zhimakaimen");
                (
                    p.client_width,
                    p.client_height,
                    s.client_width,
                    s.client_height,
                    p.header_height,
                    p.content_top,
                    p.row_height,
                )
            };
            assert_eq!(plain_w, sub_w, "inline subtitle must cause 0px width jitter");
            assert_eq!(
                plain_h, sub_h,
                "inline subtitle must cause 0px height jitter"
            );
            assert_eq!(
                active_classics_subtitle(&sub_rows, Some(0), false, &skin),
                Some("一千零一夜")
            );
            assert_eq!(
                active_classics_subtitle(&sub_rows, None, true, &skin),
                Some("一千零一夜")
            );

            unsafe {
                let screen = windows::Win32::Graphics::Gdi::GetDC(None);
                let mut canvas_plain =
                    Canvas::create(screen, sub_w, sub_h).expect("plain canvas");
                paint(
                    canvas_plain.dc,
                    RECT {
                        left: 0,
                        top: 0,
                        right: sub_w,
                        bottom: sub_h,
                    },
                    dpi,
                    &PaintView {
                        rows: &plain_rows,
                        selected_row: Some(0),
                        preedit: "zhimakaimen",
                        skin: &skin,
                        rerank_preview: None,
                        waiting_hint: None,
                        prediction_mode: false,
                        has_prev_page: false,
                        has_next_page: false,
                    },
                    &fonts,
                );
                let mut canvas_sub = Canvas::create(screen, sub_w, sub_h).expect("sub canvas");
                paint(
                    canvas_sub.dc,
                    RECT {
                        left: 0,
                        top: 0,
                        right: sub_w,
                        bottom: sub_h,
                    },
                    dpi,
                    &PaintView {
                        rows: &sub_rows,
                        selected_row: Some(0),
                        preedit: "zhimakaimen",
                        skin: &skin,
                        rerank_preview: None,
                        waiting_hint: None,
                        prediction_mode: false,
                        has_prev_page: false,
                        has_next_page: false,
                    },
                    &fonts,
                );
                let mut diff_in_target = 0usize;
                let mut diff_outside_target = 0usize;
                let w = sub_w as usize;
                let (band_top, band_bottom) = if horizontal {
                    (0_usize, header_h as usize)
                } else {
                    (content_top as usize, (content_top + row_h) as usize)
                };
                for y in 0..(sub_h as usize) {
                    for x in 0..w {
                        let idx = y * w + x;
                        if canvas_plain.pixels()[idx] != canvas_sub.pixels()[idx] {
                            if y >= band_top && y < band_bottom && x > w / 2 {
                                diff_in_target += 1;
                            } else {
                                diff_outside_target += 1;
                            }
                        }
                    }
                }
                windows::Win32::Graphics::Gdi::ReleaseDC(None, screen);
                assert!(
                    diff_in_target > 0,
                    "subtitle must paint inside target right-side band (horizontal={horizontal}, dark={dark})"
                );
                assert_eq!(
                    diff_outside_target, 0,
                    "subtitle must not touch pixels outside target band (horizontal={horizontal}, dark={dark})"
                );
            }
        }
    }

    #[test]
    fn classics_inline_subtitle_respects_overflow_annotations_diagnostics_and_toggle() {
        let _counter_guard = crate::candidate_window::test_render_guard();
        let dpi = 96;

        // 1. Diagnostics column isolation: subtitle stays strictly left of primary_right.
        let mut diag_skin = CandidateSkin::default();
        diag_skin.show_diagnostics = true;
        let diag_fonts = FontSet::new(&diag_skin, dpi).expect("fonts");
        let diag_plain = vec![PaintRow {
            number: 1,
            text: "落霞与孤鹜齐飞".into(),
            partial: false,
            annotation: None,
            subtitle: None,
        }];
        let mut diag_sub = diag_plain.clone();
        diag_sub[0].subtitle = Some("王勃·滕王阁序".into());
        let metrics =
            CandidateMetrics::for_comparison(diag_sub.len(), dpi, &diag_skin, "luoxiayuguwuqifei");
        let client = RECT {
            left: 0,
            top: 0,
            right: metrics.client_width,
            bottom: metrics.client_height,
        };
        let primary_right = primary_column_right(client, dpi, &diag_skin, "luoxiayuguwuqifei");
        assert!(primary_right < client.right);

        // 2. Prediction mode (selected_row = None) still renders inline on row 0 in muted tone.
        let pred_skin = CandidateSkin::default();
        let pred_fonts = FontSet::new(&pred_skin, dpi).expect("fonts");
        let pred_plain = vec![PaintRow {
            number: 1,
            text: "上山打老虎".into(),
            partial: false,
            annotation: None,
            subtitle: None,
        }];
        let mut pred_sub = pred_plain.clone();
        pred_sub[0].subtitle = Some("传统童谣".into());
        let pred_metrics =
            CandidateMetrics::for_comparison(pred_sub.len(), dpi, &pred_skin, "续句 · 空格");

        // 3. Ultra-long candidate text gracefully hides subtitle instead of overlapping/expanding.
        let long_plain = vec![PaintRow {
            number: 1,
            text: "老当益壮宁移白首之心穷且益坚不坠青云之志".into(),
            partial: false,
            annotation: None,
            subtitle: None,
        }];
        let mut long_sub = long_plain.clone();
        long_sub[0].subtitle = Some("王勃·滕王阁序".into());
        let long_metrics =
            CandidateMetrics::for_comparison(long_sub.len(), dpi, &pred_skin, "laodang");

        // 4. Annotation priority: when show_annotations is on and row has an annotation, subtitle yields.
        let mut ann_skin = CandidateSkin::default();
        ann_skin.show_annotations = true;
        let ann_fonts = FontSet::new(&ann_skin, dpi).expect("fonts");
        let ann_plain = vec![PaintRow {
            number: 1,
            text: "芝麻开门".into(),
            partial: false,
            annotation: Some("主候选".into()),
            subtitle: None,
        }];
        let mut ann_sub = ann_plain.clone();
        ann_sub[0].subtitle = Some("一千零一夜".into());
        let ann_metrics =
            CandidateMetrics::for_comparison(ann_sub.len(), dpi, &ann_skin, "zhimakaimen");

        unsafe {
            let screen = windows::Win32::Graphics::Gdi::GetDC(None);

            // Check diagnostics isolation
            let mut c_dp = Canvas::create(screen, client.right, client.bottom).expect("dp");
            let mut c_ds = Canvas::create(screen, client.right, client.bottom).expect("ds");
            paint(
                c_dp.dc,
                client,
                dpi,
                &PaintView {
                    rows: &diag_plain,
                    selected_row: Some(0),
                    preedit: "luoxiayuguwuqifei",
                    skin: &diag_skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: false,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &diag_fonts,
            );
            paint(
                c_ds.dc,
                client,
                dpi,
                &PaintView {
                    rows: &diag_sub,
                    selected_row: Some(0),
                    preedit: "luoxiayuguwuqifei",
                    skin: &diag_skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: false,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &diag_fonts,
            );
            let w = client.right as usize;
            let mut primary_diffs = 0usize;
            let mut diag_bleed = 0usize;
            for y in 0..(client.bottom as usize) {
                for x in 0..w {
                    if c_dp.pixels()[y * w + x] != c_ds.pixels()[y * w + x] {
                        if (x as i32) < primary_right {
                            primary_diffs += 1;
                        } else {
                            diag_bleed += 1;
                        }
                    }
                }
            }
            assert!(primary_diffs > 0, "subtitle should paint inside primary column");
            assert_eq!(diag_bleed, 0, "subtitle must not bleed into diagnostics column");

            // Check prediction mode inline paint
            let pred_rect = RECT {
                left: 0,
                top: 0,
                right: pred_metrics.client_width,
                bottom: pred_metrics.client_height,
            };
            let mut c_pp = Canvas::create(screen, pred_rect.right, pred_rect.bottom).expect("pp");
            let mut c_ps = Canvas::create(screen, pred_rect.right, pred_rect.bottom).expect("ps");
            paint(
                c_pp.dc,
                pred_rect,
                dpi,
                &PaintView {
                    rows: &pred_plain,
                    selected_row: None,
                    preedit: "续句 · 空格",
                    skin: &pred_skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: true,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &pred_fonts,
            );
            paint(
                c_ps.dc,
                pred_rect,
                dpi,
                &PaintView {
                    rows: &pred_sub,
                    selected_row: None,
                    preedit: "续句 · 空格",
                    skin: &pred_skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: true,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &pred_fonts,
            );
            assert_ne!(
                c_pp.pixels(),
                c_ps.pixels(),
                "prediction mode row 0 should display inline classics subtitle"
            );

            // Check overflow graceful hide
            let long_rect = RECT {
                left: 0,
                top: 0,
                right: long_metrics.client_width,
                bottom: long_metrics.client_height,
            };
            let mut c_lp = Canvas::create(screen, long_rect.right, long_rect.bottom).expect("lp");
            let mut c_ls = Canvas::create(screen, long_rect.right, long_rect.bottom).expect("ls");
            paint(
                c_lp.dc,
                long_rect,
                dpi,
                &PaintView {
                    rows: &long_plain,
                    selected_row: Some(0),
                    preedit: "laodang",
                    skin: &pred_skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: false,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &pred_fonts,
            );
            paint(
                c_ls.dc,
                long_rect,
                dpi,
                &PaintView {
                    rows: &long_sub,
                    selected_row: Some(0),
                    preedit: "laodang",
                    skin: &pred_skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: false,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &pred_fonts,
            );
            assert_eq!(
                c_lp.pixels(),
                c_ls.pixels(),
                "ultra-long candidate text must suppress inline subtitle instead of overlapping"
            );

            // Check annotation priority
            let ann_rect = RECT {
                left: 0,
                top: 0,
                right: ann_metrics.client_width,
                bottom: ann_metrics.client_height,
            };
            let mut c_ap = Canvas::create(screen, ann_rect.right, ann_rect.bottom).expect("ap");
            let mut c_as = Canvas::create(screen, ann_rect.right, ann_rect.bottom).expect("as");
            paint(
                c_ap.dc,
                ann_rect,
                dpi,
                &PaintView {
                    rows: &ann_plain,
                    selected_row: Some(0),
                    preedit: "zhimakaimen",
                    skin: &ann_skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: false,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &ann_fonts,
            );
            paint(
                c_as.dc,
                ann_rect,
                dpi,
                &PaintView {
                    rows: &ann_sub,
                    selected_row: Some(0),
                    preedit: "zhimakaimen",
                    skin: &ann_skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: false,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &ann_fonts,
            );
            assert_eq!(
                c_ap.pixels(),
                c_as.pixels(),
                "visible debug annotation must take right-side priority over inline subtitle"
            );

            windows::Win32::Graphics::Gdi::ReleaseDC(None, screen);
        }

        // 5. Disabled setting suppresses subtitle completely.
        let mut disabled_skin = CandidateSkin::default();
        disabled_skin.show_classics_subtitle = false;
        assert_eq!(
            active_classics_subtitle(&diag_sub, Some(0), false, &disabled_skin),
            None
        );
    }

    #[test]
    fn selected_row_paints_indicator_bar_and_prediction_mode_suppresses_it() {
        let _counter_guard = crate::candidate_window::test_render_guard();
        let dpi = 96;
        let skin = CandidateSkin::default();
        let fonts = FontSet::new(&skin, dpi).expect("fonts");
        let metrics = CandidateMetrics::for_comparison(2, dpi, &skin, "nihao");
        let rect = RECT {
            left: 0,
            top: 0,
            right: metrics.client_width,
            bottom: metrics.client_height,
        };
        let rows = [
            PaintRow {
                number: 1,
                text: "你好".into(),
                partial: false,
                annotation: None,
                subtitle: None,
            },
            PaintRow {
                number: 2,
                text: "拟好".into(),
                partial: false,
                annotation: None,
                subtitle: None,
            },
        ];
        let indicator_px = Rgb::from(skin.selection_indicator).pixel();
        unsafe {
            let screen = GetDC(None);
            let mut active_canvas = Canvas::create(screen, rect.right, rect.bottom).expect("active");
            paint(
                active_canvas.dc,
                rect,
                dpi,
                &PaintView {
                    rows: &rows,
                    selected_row: Some(0),
                    preedit: "nihao",
                    skin: &skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: false,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &fonts,
            );
            let mut pred_canvas = Canvas::create(screen, rect.right, rect.bottom).expect("pred");
            paint(
                pred_canvas.dc,
                rect,
                dpi,
                &PaintView {
                    rows: &rows,
                    selected_row: Some(0),
                    preedit: "续句 · 空格",
                    skin: &skin,
                    rerank_preview: None,
                    waiting_hint: None,
                    prediction_mode: true,
                    has_prev_page: false,
                    has_next_page: false,
                },
                &fonts,
            );
            let w = rect.right as usize;
            let row0_top = metrics.content_top as usize;
            let row0_bot = (metrics.content_top + metrics.row_height) as usize;
            let mut active_indicator_hits = 0_usize;
            let mut pred_indicator_hits = 0_usize;
            for y in row0_top..row0_bot {
                for x in 8..16 {
                    if active_canvas.pixels()[y * w + x] == indicator_px {
                        active_indicator_hits += 1;
                    }
                    if pred_canvas.pixels()[y * w + x] == indicator_px {
                        pred_indicator_hits += 1;
                    }
                }
            }
            // Verify preedit starts near header_text_left (14pt), not old 40pt indent.
            let header_bg = Rgb::from(skin.header_surface).pixel();
            let mut left_header_ink = 0_usize;
            for y in 4..(metrics.header_height as usize).saturating_sub(4) {
                for x in 14..36 {
                    if active_canvas.pixels()[y * w + x] != header_bg {
                        left_header_ink += 1;
                    }
                }
            }
            ReleaseDC(None, screen);
            assert!(
                active_indicator_hits >= 30,
                "active selected row must draw 3x16 indicator bar, got {active_indicator_hits}"
            );
            assert_eq!(
                pred_indicator_hits, 0,
                "prediction mode must not draw strong accent indicator bar"
            );
            assert!(
                left_header_ink > 0,
                "header preedit must align at 14pt instead of legacy 40pt indent"
            );
        }
    }
}
