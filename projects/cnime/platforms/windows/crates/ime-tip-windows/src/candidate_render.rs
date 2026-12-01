//! Paints the candidate window. Geometry is rasterized with analytic anti-aliasing into a 32-bit
//! DIB (signed distances per pixel, no extra graphics runtime in the host process), then GDI draws
//! ClearType text on top. A frame is painted only when the window is invalidated; nothing animates.

use std::mem::size_of;

use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
    DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT,
    DT_SINGLELINE, DT_TOP, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW, FF_DONTCARE, FW_NORMAL,
    FW_SEMIBOLD, GetTextExtentPoint32W, GetTextMetricsW, HBITMAP, HDC, HFONT, HGDIOBJ,
    OUT_DEFAULT_PRECIS, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT,
};

use ime_preferences_windows::skins::WindowCorner;

use crate::candidate_skin::{CandidateSkin, DecorationPreset};
use crate::candidate_window::{
    CandidateMetrics, annotation_detail_font_size, annotation_lines, annotation_two_line_rects,
    preedit_preview, primary_column_right,
};

/// Logical x of the candidate text column. The preedit starts on the same edge, so the typed
/// pinyin and its candidates share one alignment line while the indices hang to the left.
pub(crate) const TEXT_LEFT: i32 = 40;
/// Logical width that the header keeps free for the planet mark.
pub(crate) const PLANET_RESERVE: i32 = 64;
const INDEX_RIGHT: f32 = 30.0;
/// Where the index column starts; the selection highlight has its own inset in the skin.
const INDEX_LEFT: f32 = 8.0;
const PILL_VERTICAL_INSET: f32 = 2.0;
const INDEX_FAMILY: &str = "Segoe UI";
/// Muted suffix shown after candidates that leave unconverted pinyin open.
pub(crate) const PARTIAL_SUFFIX: &str = "..";

/// One visible candidate row, already formatted for presentation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PaintRow {
    pub(crate) number: usize,
    pub(crate) text: String,
    pub(crate) partial: bool,
    pub(crate) annotation: Option<String>,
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
    pub(crate) selected_row: usize,
    pub(crate) preedit: &'a str,
    pub(crate) skin: &'a CandidateSkin,
    pub(crate) rerank_preview: Option<&'a ime_types::ContextPreview>,
    /// Shown at the right of the header while the host has been slow to answer (docs/134).
    pub(crate) waiting_hint: Option<&'a str>,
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
            selected_index: selected_text.mix(selected_top, 0.38),
            stars: Rgb::from(skin.decoration_color),
            planet: Rgb::from(skin.planet),
            planet_shadow: Rgb::from(skin.planet_shadow),
            ring: Rgb::from(skin.planet_ring),
            night: surface.luminance() < 0.45,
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
            })
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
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

    /// A soft shadow under a shape drawn afterwards: coverage falls off smoothly over `blur` on
    /// both sides of the edge, and pixels deep inside (repainted by the shape) are skipped.
    fn shadow(&mut self, rect: [f32; 4], radius: f32, blur: f32, color: Rgb, alpha: f32) {
        let blur = blur.max(0.5);
        let bounds = [
            rect[0] - blur * 2.0,
            rect[1] - blur * 2.0,
            rect[2] + blur * 2.0,
            rect[3] + blur * 2.0,
        ];
        self.shade(bounds, |x, y| {
            let distance = round_rect_distance(x, y, rect, radius);
            if distance < -2.0 * blur {
                return None;
            }
            let t = ((blur - distance) / (2.0 * blur)).clamp(0.0, 1.0);
            let falloff = t * t * (3.0 - 2.0 * t);
            (falloff > 0.0).then_some((color, falloff * alpha))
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

    fn text(&self, font: &Face, color: Rgb, text: &str, rect: RECT, flags: DRAW_TEXT_FORMAT) {
        // An empty Vec<u16> carries a dangling alignment sentinel; some DrawTextW versions touch
        // the buffer even when the count is zero, so never pass an empty string.
        if text.is_empty() || rect.right <= rect.left || rect.bottom <= rect.top {
            return;
        }
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        let mut rect = rect;
        // SAFETY: the font, UTF-16 buffer and rectangle stay live through the call.
        unsafe {
            let old = SelectObject(self.dc, HGDIOBJ(font.font.0));
            SetTextColor(self.dc, color.colorref());
            DrawTextW(self.dc, &mut wide, &mut rect, flags);
            SelectObject(self.dc, old);
        }
    }

    fn text_width(&self, font: &Face, text: &str) -> i32 {
        let wide: Vec<u16> = text.encode_utf16().collect();
        if wide.is_empty() {
            return 0;
        }
        let mut size = SIZE::default();
        // SAFETY: the font and UTF-16 buffer stay live through the call.
        unsafe {
            let old = SelectObject(self.dc, HGDIOBJ(font.font.0));
            let _ = GetTextExtentPoint32W(self.dc, &wide, &mut size);
            SelectObject(self.dc, old);
        }
        size.cx
    }

    fn present(&self, target: HDC) {
        // SAFETY: both DCs are live and the canvas covers the client area being painted.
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

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: restore the original bitmap before deleting the owned DIB and memory DC.
        unsafe {
            SelectObject(self.dc, self.old_bitmap);
            let _ = DeleteObject(HGDIOBJ(self.bitmap.0));
            let _ = DeleteDC(self.dc);
        }
    }
}

/// A GDI font with the metrics needed for baseline alignment.
pub(crate) struct Face {
    font: HFONT,
    ascent: i32,
    height: i32,
}

impl Face {
    fn new(family: &str, size: i32, dpi: u32, weight: i32) -> Option<Self> {
        let mut family: Vec<u16> = family.encode_utf16().take(31).collect();
        family.push(0);
        let height = -crate::candidate_window::scale_metric(size, dpi).max(1);
        // SAFETY: the NUL-terminated family name lives through the call; the font is owned here.
        let font = unsafe {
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
                windows::core::PCWSTR(family.as_ptr()),
            )
        };
        if font.is_invalid() {
            return None;
        }
        let mut metrics = TEXTMETRICW::default();
        // SAFETY: a temporary memory DC measures the font and is deleted before returning.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if !dc.is_invalid() {
                let old = SelectObject(dc, HGDIOBJ(font.0));
                let _ = GetTextMetricsW(dc, &mut metrics);
                SelectObject(dc, old);
                let _ = DeleteDC(dc);
            }
        }
        Some(Self {
            font,
            ascent: metrics.tmAscent,
            height: metrics.tmHeight.max(1),
        })
    }
}

impl Drop for Face {
    fn drop(&mut self) {
        // SAFETY: the font is owned and no longer selected into any DC.
        let _ = unsafe { DeleteObject(HGDIOBJ(self.font.0)) };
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
            dpi,
            family: skin.font_family.clone(),
            candidate: skin.candidate_font_size,
            annotation: skin.annotation_font_size,
            preedit: skin.preedit_font_size,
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
}

impl FontSet {
    pub(crate) fn new(skin: &CandidateSkin, dpi: u32) -> Option<Self> {
        let family = skin.font_family.as_str();
        let normal = FW_NORMAL.0 as i32;
        let index_size = (skin.candidate_font_size * 3 / 4).max(10);
        Some(Self {
            key: FontKey::new(skin, dpi),
            candidate: Face::new(family, skin.candidate_font_size, dpi, normal)?,
            selected: Face::new(family, skin.candidate_font_size, dpi, FW_SEMIBOLD.0 as i32)?,
            index: Face::new(INDEX_FAMILY, index_size, dpi, FW_SEMIBOLD.0 as i32)?,
            preedit: Face::new(family, skin.preedit_font_size, dpi, normal)?,
            preview: Face::new(family, skin.preview_font_size, dpi, normal)?,
            annotation: Face::new(family, skin.annotation_font_size, dpi, normal)?,
            detail: Face::new(family, annotation_detail_font_size(skin), dpi, normal)?,
        })
    }

    pub(crate) fn matches(&self, skin: &CandidateSkin, dpi: u32) -> bool {
        self.key == FontKey::new(skin, dpi)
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
    let dpi = dpi.max(1);
    let scale = dpi as f32 / 96.0;
    let px = |value: f32| value * scale;
    let palette = Palette::new(skin);
    let metrics = CandidateMetrics::for_comparison(view.rows.len(), dpi, skin, view.preedit);
    let primary_right = primary_column_right(client, dpi, skin, view.preedit);
    let right = primary_right as f32;
    let content_top = metrics.content_top;
    let row_height = metrics.row_height;
    let hairline = (scale.round() as i32).max(1);
    let has_header = skin.show_header && metrics.header_height > 0;
    let cosmic = skin.decoration == DecorationPreset::Cosmic;

    // Geometry first: every direct pixel write precedes the GDI text below.
    canvas.fill(palette.surface);
    if has_header {
        canvas.fill_rows(
            [0, 0, primary_right, content_top],
            palette.header_top,
            palette.header_bottom,
        );
        if cosmic {
            let center = (right - px(32.0), content_top as f32 / 2.0);
            if palette.night {
                for (dx, dy, radius, alpha) in [
                    (-28.0, -10.0, 1.2, 0.9),
                    (-47.0, 7.0, 1.0, 0.6),
                    (-17.0, 12.0, 0.9, 0.55),
                    (19.0, -11.0, 1.0, 0.7),
                ] {
                    canvas.disc(
                        center.0 + px(dx),
                        center.1 + px(dy),
                        px(radius),
                        palette.stars,
                        alpha,
                    );
                }
            }
            canvas.planet(center, scale, &palette);
        }
        let inset = px(10.0) as i32;
        canvas.fill_rows(
            [
                inset,
                content_top - hairline,
                primary_right - inset,
                content_top,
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
    if skin.show_separators {
        for index in 1..view.rows.len() {
            if index == view.selected_row || index == view.selected_row + 1 {
                continue;
            }
            let y = content_top + row_height * index as i32;
            let inset = px(TEXT_LEFT as f32) as i32;
            canvas.fill_rows(
                [inset, y - hairline, primary_right - px(14.0) as i32, y],
                palette.row_separator,
                palette.row_separator,
            );
        }
    }
    if view.selected_row < view.rows.len() {
        let top = (content_top + row_height * view.selected_row as i32) as f32;
        let inset = px(skin.selection_inset as f32);
        let pill = [
            inset,
            top + px(PILL_VERTICAL_INSET),
            right - inset,
            top + row_height as f32 - px(PILL_VERTICAL_INSET),
        ];
        let radius = px(skin.selection_radius as f32);
        // Only the branded light pill is lifted; the plain theme and the night pill stay flat.
        if cosmic && !palette.night {
            let lifted = [pill[0], pill[1] + px(1.5), pill[2], pill[3] + px(1.5)];
            canvas.shadow(
                lifted,
                radius,
                px(3.0),
                palette.selected_bottom.mix(BLACK, 0.55),
                0.26,
            );
        }
        canvas.round_rect(pill, radius, palette.selected_top, palette.selected_bottom);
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
    let text_left = px(TEXT_LEFT as f32) as i32;
    if has_header {
        let preedit_right = if cosmic {
            primary_right - px(PLANET_RESERVE as f32) as i32
        } else {
            primary_right - px(14.0) as i32
        };
        let header = RECT {
            left: text_left,
            top: 0,
            right: preedit_right,
            bottom: content_top,
        };
        canvas.text(
            &fonts.preedit,
            palette.preedit,
            view.preedit,
            header,
            CENTERED_LINE,
        );
        let mut hint_drawn = false;
        if let Some(hint) = view.waiting_hint.filter(|hint| !hint.is_empty()) {
            // Only where it fits after the typed text, which always wins the space.
            let used = canvas.text_width(&fonts.preedit, view.preedit);
            let needed = canvas.text_width(&fonts.annotation, hint);
            if text_left + used + px(16.0) as i32 + needed <= header.right {
                canvas.text(&fonts.annotation, palette.muted, hint, header, RIGHT_LINE);
                hint_drawn = true;
            }
        }
        if skin.show_segmented_preview && !hint_drawn {
            let used = canvas.text_width(&fonts.preedit, view.preedit);
            canvas.text(
                &fonts.preview,
                palette.muted,
                &preedit_preview(view.preedit),
                RECT {
                    left: text_left + used + px(12.0) as i32,
                    ..header
                },
                CENTERED_LINE,
            );
        }
    }
    let candidate_right = if skin.show_annotations {
        (right * 0.68) as i32
    } else {
        primary_right - px(14.0) as i32
    };
    for (index, row) in view.rows.iter().enumerate() {
        let selected = index == view.selected_row;
        let top = content_top + row_height * index as i32;
        let face = if selected {
            &fonts.selected
        } else {
            &fonts.candidate
        };
        let baseline = top + (row_height - face.height) / 2 + face.ascent;
        canvas.text(
            &fonts.index,
            if selected {
                palette.selected_index
            } else {
                palette.muted
            },
            &row.number.to_string(),
            RECT {
                left: px(INDEX_LEFT) as i32,
                top: baseline - fonts.index.ascent,
                right: px(INDEX_RIGHT) as i32,
                bottom: baseline - fonts.index.ascent + fonts.index.height,
            },
            DRAW_TEXT_FORMAT(DT_RIGHT.0 | DT_TOP.0 | DT_SINGLELINE.0 | DT_NOPREFIX.0),
        );
        let text_top = baseline - face.ascent;
        let text_bottom = text_top + face.height;
        canvas.text(
            face,
            if selected {
                palette.selected_text
            } else {
                palette.text
            },
            &row.text,
            RECT {
                left: text_left,
                top: text_top,
                right: candidate_right,
                bottom: text_bottom,
            },
            ROW_TEXT,
        );
        if row.partial {
            let text_width = canvas.text_width(face, &row.text);
            let suffix_gap = (px(1.0) as i32).max(1);
            let suffix_left = text_left
                .saturating_add(text_width)
                .saturating_add(suffix_gap);
            let suffix_width = canvas.text_width(face, PARTIAL_SUFFIX);
            if suffix_left.saturating_add(suffix_width) <= candidate_right {
                canvas.text(
                    face,
                    if selected {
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
            }
        }
        if let Some(annotation) = row.annotation.as_deref().filter(|_| skin.show_annotations) {
            let color = if selected {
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
            bottom: metrics.content_top,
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
        };
        assert_eq!(row.label(), "3. 拟好");

        let partial = PaintRow {
            number: 2,
            text: "当码农想要个".into(),
            partial: true,
            annotation: None,
        };
        assert_eq!(partial.label(), "2. 当码农想要个..");
    }

    #[test]
    fn partial_rows_paint_muted_dots_after_candidate_text() {
        let _counter_guard = crate::counter::test_counter_guard();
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
                },
                PaintRow {
                    number: 2,
                    text: "当".into(),
                    partial,
                    annotation: None,
                },
            ];
            paint(
                canvas.dc,
                client,
                dpi,
                &PaintView {
                    rows: &rows,
                    selected_row: 0,
                    preedit: "dangmanong",
                    skin: &skin,
                    rerank_preview: None,
                    waiting_hint: None,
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
}
