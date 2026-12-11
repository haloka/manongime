//! Pixels of the toolbar speed panel (docs/120): slanted seven-segment digits and a ten-step bar,
//! anti-aliased without GDI so every DPI stays crisp and no font has to provide LED digits.

/// Lower bound in units per minute of each speed tier.
const TIER_FLOORS: [u32; 5] = [0, 40, 80, 120, 180];
pub const BAR_STEPS: usize = 10;
const SLANT: f32 = 0.14;
const SAMPLES: usize = 4;

/// Colours of the speed panel for one toolbar theme (docs/122).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelStyle {
    /// One colour per tier, slowest first.
    pub tiers: [[u8; 3]; 5],
    pub panel: [u8; 3],
    pub border: [u8; 3],
    /// How far the panel fill and its border lean toward the tier colour.
    pub panel_tint: f32,
    pub border_tint: f32,
    /// Unlit segments and bar steps, as a mix from the panel fill toward the tier colour.
    pub ghost: f32,
    pub bar_unlit: f32,
    /// The unit label leans from the tier colour toward this.
    pub label_toward: [u8; 3],
    pub label_amount: f32,
}

/// The roadside LED sign: neon tiers on a near-black panel.
pub const DARK: PanelStyle = PanelStyle {
    tiers: NEON_TIERS,
    panel: [9, 12, 17],
    border: [27, 33, 41],
    panel_tint: 0.0,
    border_tint: 0.0,
    ghost: 0.09,
    bar_unlit: 0.12,
    label_toward: [255, 255, 255],
    label_amount: 0.2,
};

/// Deeper tiers that hold their contrast on a white toolbar; the panel takes a light wash of the
/// tier colour instead of the black sign.
pub const LIGHT: PanelStyle = PanelStyle {
    tiers: LIGHT_TIERS,
    panel: [255, 255, 255],
    border: [255, 255, 255],
    panel_tint: 0.09,
    border_tint: 0.28,
    ghost: 0.1,
    bar_unlit: 0.14,
    label_toward: [0, 0, 0],
    label_amount: 0.1,
};

const NEON_TIERS: [[u8; 3]; 5] = [
    [58, 184, 255],
    [34, 245, 176],
    [255, 194, 52],
    [255, 79, 178],
    [255, 59, 78],
];

/// At least 3.9:1 against their tinted panel.
pub(crate) const LIGHT_TIERS: [[u8; 3]; 5] = [
    [0, 112, 200],
    [0, 136, 88],
    [180, 102, 0],
    [194, 36, 128],
    [212, 34, 50],
];

/// The presets in settings order (色调底板, 灰色面板, 细框, 黑底霓虹), as drawn on a light toolbar.
pub const LIGHT_PRESETS: [PanelStyle; 4] = [
    LIGHT,
    PanelStyle {
        panel: [244, 242, 238],
        border: [226, 222, 216],
        panel_tint: 0.0,
        border_tint: 0.0,
        ..LIGHT
    },
    PanelStyle {
        panel_tint: 0.0,
        border_tint: 0.4,
        ghost: 0.07,
        ..LIGHT
    },
    DARK,
];

/// The same presets on a dark toolbar, with the neon tiers.
pub const DARK_PRESETS: [PanelStyle; 4] = [
    PanelStyle {
        panel: [30, 31, 33],
        border: [30, 31, 33],
        panel_tint: 0.13,
        border_tint: 0.4,
        ghost: 0.1,
        bar_unlit: 0.14,
        ..DARK
    },
    PanelStyle {
        panel: [54, 54, 54],
        border: [72, 72, 72],
        ghost: 0.1,
        bar_unlit: 0.14,
        ..DARK
    },
    PanelStyle {
        panel: [38, 38, 38],
        border: [38, 38, 38],
        border_tint: 0.55,
        ghost: 0.08,
        ..DARK
    },
    DARK,
];

/// What the speed panel draws (docs/154): the seven-segment readout in some colours, or the dot
/// matrix with its own fixed colours.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PanelLook {
    Readout(PanelStyle),
    Matrix,
}

impl PanelLook {
    /// Logical width of the panel on the expanded (`compact` false) or collapsed toolbar.
    pub const fn width(&self, compact: bool) -> i32 {
        match (self, compact) {
            (Self::Readout(_), false) => 84,
            (Self::Readout(_), true) => 42,
            (Self::Matrix, false) => 125,
            (Self::Matrix, true) => 62,
        }
    }
}

/// The look the user's settings ask for on a light or dark toolbar of the given skin.
pub fn look_for(
    panel: &ime_preferences::SpeedPanel,
    dark: bool,
    skin: u8,
) -> PanelLook {
    match panel.style {
        ime_preferences::SPEED_STYLE_MATRIX => PanelLook::Matrix,
        ime_preferences::SPEED_STYLE_SKIN => PanelLook::Readout(skin_style(skin, dark)),
        _ => PanelLook::Readout(style_for(panel, dark)),
    }
}

/// 跟随皮肤: the skin's own speed colours on its toolbar surface.
pub fn skin_style(skin: u8, dark: bool) -> PanelStyle {
    let tone = ime_preferences::skins::skin(skin).tone(dark);
    PanelStyle {
        tiers: tone.speed.tiers,
        panel: tone.toolbar.surface,
        border: tone.toolbar.surface,
        panel_tint: tone.speed.panel_tint,
        border_tint: tone.speed.border_tint,
        ghost: tone.speed.ghost,
        bar_unlit: tone.speed.bar_unlit,
        label_toward: if dark { [255, 255, 255] } else { [0, 0, 0] },
        label_amount: 0.0,
    }
}

/// The dot matrix (docs/154): a deep blue panel, white digits and four rows of dots, the same on
/// every skin. A column's height is that moment's speed against today's best.
pub const MATRIX_PANEL: [u8; 3] = [0x07, 0x0E, 0x22];
pub const MATRIX_BORDER: [u8; 3] = [0x1E, 0x3A, 0x8A];
pub const MATRIX_DIGITS: [u8; 3] = [0xEC, 0xFE, 0xFF];
pub const MATRIX_UNLIT: [u8; 3] = [0x1E, 0x26, 0x3A];
/// Bottom row first: cyan, cyan, violet, and pink for the row only today's best reaches.
pub const MATRIX_ROWS: [[u8; 3]; 4] = [
    [0x22, 0xD3, 0xEE],
    [0x22, 0xD3, 0xEE],
    [0x81, 0x8C, 0xF8],
    [0xF4, 0x72, 0xB6],
];

/// How many dots of a column light for a speed: none without typing, otherwise one to four as
/// the speed nears today's best one-minute average (at least 60 units a minute), like the bar.
pub fn matrix_rows(cpm: f32, today_best: u32) -> u8 {
    if cpm < 0.5 {
        return 0;
    }
    let full = today_best.max(60) as f32;
    ((cpm / full * MATRIX_ROWS.len() as f32).round() as usize).clamp(1, MATRIX_ROWS.len()) as u8
}

/// Dot size and pitch in device pixels. Both are whole pixels so every dot is the same crisp
/// square at any scale; the block may come out a little narrower than its logical size.
pub fn matrix_dots(scale: f32, compact: bool) -> (i32, i32) {
    let (dot, pitch) = if compact { (2.0, 4.0) } else { (3.0, 5.0) };
    let dot = ((dot * scale - 0.5).ceil() as i32).max(1);
    let pitch = ((pitch * scale).floor() as i32).max(dot + 1);
    (dot, pitch)
}

/// The panel the user's settings ask for on a light or dark toolbar. Custom colours replace the
/// tiers, panel and border of their base preset and keep its shading.
pub fn style_for(panel: &ime_preferences::SpeedPanel, dark: bool) -> PanelStyle {
    let presets = if dark { &DARK_PRESETS } else { &LIGHT_PRESETS };
    let index = if panel.style == ime_preferences::SPEED_STYLE_CUSTOM {
        panel.base
    } else {
        panel.style
    };
    let mut style = presets[usize::from(index).min(presets.len() - 1)];
    if let Some(colors) = panel.custom_colors() {
        style.tiers.copy_from_slice(&colors[..5]);
        style.panel = colors[5];
        style.border = colors[6];
    }
    style
}

impl PanelStyle {
    /// Tiers slowest first, then panel and border: the seven colours a custom style edits.
    pub fn editable_colors(&self) -> [[u8; 3]; 7] {
        let mut colors = [self.panel; 7];
        colors[..5].copy_from_slice(&self.tiers);
        colors[6] = self.border;
        colors
    }

    pub fn tier(&self, cpm: u32) -> [u8; 3] {
        let index = TIER_FLOORS
            .iter()
            .rposition(|minimum| cpm >= *minimum)
            .unwrap_or(0);
        self.tiers[index]
    }

    pub fn fill(&self, color: [u8; 3]) -> [u8; 3] {
        mix(self.panel, color, self.panel_tint)
    }

    pub fn outline(&self, color: [u8; 3]) -> [u8; 3] {
        mix(self.border, color, self.border_tint)
    }

    /// Segment and bar colours; with the meter off the digits show as faded dashes.
    pub fn colors(&self, color: [u8; 3], off: bool) -> ReadoutColors {
        self.colors_over(self.fill(color), color, off)
    }

    /// The same colours faded toward `base` instead of the panel fill. Painting the readout on
    /// black and on white with `base` equal to the canvas yields each pixel's opacity, which is
    /// how [`render_readout_panel_rgba_transparent`] works.
    fn colors_over(&self, base: [u8; 3], color: [u8; 3], off: bool) -> ReadoutColors {
        ReadoutColors {
            lit: if off { mix(base, color, 0.35) } else { color },
            ghost: mix(base, color, self.ghost),
            bar_lit: color,
            bar_unlit: mix(base, color, self.bar_unlit),
        }
    }

    /// The 字/分 label's colour and opacity on a transparent readout: [`Self::label`] with the
    /// panel fill taken away, so with the meter off it is the tier colour, faded.
    pub fn glass_label(&self, color: [u8; 3], off: bool) -> ([u8; 3], f32) {
        if off {
            (color, 0.45)
        } else {
            (mix(color, self.label_toward, self.label_amount), 1.0)
        }
    }

    pub fn label(&self, color: [u8; 3], off: bool) -> [u8; 3] {
        if off {
            mix(self.fill(color), color, 0.45)
        } else {
            mix(color, self.label_toward, self.label_amount)
        }
    }
}

pub fn mix(from: [u8; 3], to: [u8; 3], amount: f32) -> [u8; 3] {
    let channel =
        |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * amount).round() as u8;
    [
        channel(from[0], to[0]),
        channel(from[1], to[1]),
        channel(from[2], to[2]),
    ]
}

/// Logical (96-DPI) positions inside the toolbar.
#[derive(Clone, Copy, Debug)]
pub struct ReadoutGeometry {
    pub digit_left: f32,
    pub digit_top: f32,
    pub digit_width: f32,
    pub digit_height: f32,
    pub stroke: f32,
    pub digit_gap: f32,
    /// Left, top, width, height of the bar, if this panel shows one.
    pub bar: Option<[f32; 4]>,
}

#[derive(Clone, Copy, Debug)]
pub struct ReadoutColors {
    pub lit: [u8; 3],
    pub ghost: [u8; 3],
    pub bar_lit: [u8; 3],
    pub bar_unlit: [u8; 3],
}

/// A 32-bit top-down pixel block (`0x00RRGGBB`) covering part of the toolbar.
pub struct Pixels {
    pub data: Vec<u32>,
    pub width: usize,
    pub height: usize,
    /// Physical pixels per logical unit.
    pub scale: f32,
    /// Physical position of the block's first pixel inside the toolbar.
    pub left: f32,
    pub top: f32,
}

impl Pixels {
    pub fn new(
        width: usize,
        height: usize,
        scale: f32,
        left: f32,
        top: f32,
        background: [u8; 3],
    ) -> Self {
        Self {
            data: vec![pack(background); width * height],
            width,
            height,
            scale,
            left,
            top,
        }
    }

    /// Converts top-down `0x00RRGGBB` pixels into tightly packed RGBA8 bytes (`alpha = 255`).
    pub fn to_rgba_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.data.len() * 4);
        for &px in &self.data {
            let [r, g, b] = unpack(px);
            out.extend_from_slice(&[r, g, b, 255]);
        }
        out
    }

    fn fill_polygon(&mut self, logical: &[[f32; 2]], color: [u8; 3]) {
        let points: Vec<[f32; 2]> = logical
            .iter()
            .map(|[x, y]| [x * self.scale - self.left, y * self.scale - self.top])
            .collect();
        let (mut low_x, mut low_y, mut high_x, mut high_y) =
            (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for [x, y] in &points {
            low_x = low_x.min(*x);
            low_y = low_y.min(*y);
            high_x = high_x.max(*x);
            high_y = high_y.max(*y);
        }
        let columns =
            (low_x.floor().max(0.0) as usize)..(high_x.ceil().max(0.0) as usize).min(self.width);
        let rows =
            (low_y.floor().max(0.0) as usize)..(high_y.ceil().max(0.0) as usize).min(self.height);
        let clockwise = signed_area(&points) < 0.0;
        for row in rows {
            for column in columns.clone() {
                let mut inside = 0;
                for sample_y in 0..SAMPLES {
                    for sample_x in 0..SAMPLES {
                        let x = column as f32 + (sample_x as f32 + 0.5) / SAMPLES as f32;
                        let y = row as f32 + (sample_y as f32 + 0.5) / SAMPLES as f32;
                        if contains(&points, clockwise, x, y) {
                            inside += 1;
                        }
                    }
                }
                if inside > 0 {
                    let pixel = &mut self.data[row * self.width + column];
                    *pixel = pack(mix(
                        unpack(*pixel),
                        color,
                        inside as f32 / (SAMPLES * SAMPLES) as f32,
                    ));
                }
            }
        }
    }
}

/// Seven-segment bits, `a` (top) to `g` (middle) in bits 0 to 6.
pub fn segments(character: char) -> u8 {
    match character {
        '0' => 0b011_1111,
        '1' => 0b000_0110,
        '2' => 0b101_1011,
        '3' => 0b100_1111,
        '4' => 0b110_0110,
        '5' => 0b110_1101,
        '6' => 0b111_1101,
        '7' => 0b000_0111,
        '8' => 0b111_1111,
        '9' => 0b110_1111,
        '-' => 0b100_0000,
        _ => 0,
    }
}

/// Paints three digit cells (`text` is right-aligned, blanks stay ghosted) and `lit_bars` steps.
pub fn paint(
    pixels: &mut Pixels,
    geometry: &ReadoutGeometry,
    text: [char; 3],
    lit_bars: usize,
    colors: ReadoutColors,
) {
    for (index, character) in text.into_iter().enumerate() {
        let lit = segments(character);
        let left = geometry.digit_left
            + index as f32 * (geometry.digit_width + geometry.digit_gap)
            + geometry.digit_height * SLANT / 2.0;
        for (segment, outline) in segment_outlines(geometry).into_iter().enumerate() {
            let shape: Vec<[f32; 2]> = outline
                .iter()
                .map(|[x, y]| [left + x - y * SLANT, geometry.digit_top + y])
                .collect();
            let color = if lit & (1 << segment) != 0 {
                colors.lit
            } else {
                colors.ghost
            };
            pixels.fill_polygon(&shape, color);
        }
    }
    if let Some([left, top, width, height]) = geometry.bar {
        let gap = (width * 0.025).max(1.0);
        let step = (width - gap * (BAR_STEPS - 1) as f32) / BAR_STEPS as f32;
        for index in 0..BAR_STEPS {
            let x = left + index as f32 * (step + gap);
            let color = if index < lit_bars {
                colors.bar_lit
            } else {
                colors.bar_unlit
            };
            pixels.fill_polygon(
                &[
                    [x, top],
                    [x + step, top],
                    [x + step, top + height],
                    [x, top + height],
                ],
                color,
            );
        }
    }
}

/// Hexagonal segments `a` to `g` of one upright digit cell, before slanting.
fn segment_outlines(geometry: &ReadoutGeometry) -> [Vec<[f32; 2]>; 7] {
    let t = geometry.stroke;
    let gap = t * 0.3;
    let (left, right) = (t / 2.0, geometry.digit_width - t / 2.0);
    let (top, middle, bottom) = (
        t / 2.0,
        geometry.digit_height / 2.0,
        geometry.digit_height - t / 2.0,
    );
    let across = |x1: f32, x2: f32, y: f32| {
        vec![
            [x1, y],
            [x1 + t / 2.0, y - t / 2.0],
            [x2 - t / 2.0, y - t / 2.0],
            [x2, y],
            [x2 - t / 2.0, y + t / 2.0],
            [x1 + t / 2.0, y + t / 2.0],
        ]
    };
    let down = |x: f32, y1: f32, y2: f32| {
        vec![
            [x, y1],
            [x + t / 2.0, y1 + t / 2.0],
            [x + t / 2.0, y2 - t / 2.0],
            [x, y2],
            [x - t / 2.0, y2 - t / 2.0],
            [x - t / 2.0, y1 + t / 2.0],
        ]
    };
    [
        across(left + gap, right - gap, top),
        down(right, top + gap, middle - gap),
        down(right, middle + gap, bottom - gap),
        across(left + gap, right - gap, bottom),
        down(left, middle + gap, bottom - gap),
        down(left, top + gap, middle - gap),
        across(left + gap, right - gap, middle),
    ]
}

fn signed_area(points: &[[f32; 2]]) -> f32 {
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .map(|(a, b)| a[0] * b[1] - b[0] * a[1])
        .sum()
}

/// Convex polygons only.
fn contains(points: &[[f32; 2]], clockwise: bool, x: f32, y: f32) -> bool {
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .all(|(a, b)| {
            let cross = (b[0] - a[0]) * (y - a[1]) - (b[1] - a[1]) * (x - a[0]);
            if clockwise {
                cross <= 0.0
            } else {
                cross >= 0.0
            }
        })
}

fn pack([red, green, blue]: [u8; 3]) -> u32 {
    (u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue)
}

fn unpack(pixel: u32) -> [u8; 3] {
    [(pixel >> 16) as u8, (pixel >> 8) as u8, pixel as u8]
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Renders the anti-aliased seven-segment digits and progress bar into an RGBA8 pixel buffer
/// ready for `CGImage` / cross-platform UI presentation.
pub fn render_readout_panel_rgba(
    style: PanelStyle,
    cpm: u32,
    today_best: u32,
    off: bool,
    compact: bool,
    narrow: bool,
    scale: f32,
) -> RgbaFrame {
    let color = style.tier(cpm);
    let layout = ReadoutLayout::pick(compact, narrow);
    let pixels = readout_pixels(
        style.fill(color),
        style.colors(color, off),
        cpm,
        today_best,
        off,
        layout,
        scale,
    );
    RgbaFrame {
        width: pixels.width as u32,
        height: pixels.height as u32,
        rgba: pixels.to_rgba_bytes(),
    }
}

/// The readout without its panel, for hosts that draw the meter on a material such as macOS
/// glass: transparent where the panel would be, digits and lit bar steps in the speed tier
/// colour, unlit segments and steps only faintly so; the host draws the 字/分 label beside the
/// digits, as on an opaque panel (see [`PanelStyle::glass_label`]). Painted once on black and
/// once on white; the difference is each pixel's coverage, so anti-aliased edges stay smooth. Premultiplied RGBA (the black pass is exactly colour × coverage), as
/// `CGImageAlphaInfo.premultipliedLast` expects.
pub fn render_readout_panel_rgba_transparent(
    style: PanelStyle,
    cpm: u32,
    today_best: u32,
    off: bool,
    compact: bool,
    narrow: bool,
    scale: f32,
) -> RgbaFrame {
    const BLACK: [u8; 3] = [0, 0, 0];
    const WHITE: [u8; 3] = [255, 255, 255];
    let color = style.tier(cpm);
    // Without the panel behind them, the skin's ghost and unlit-bar amounts make the readout
    // murky; keep only a hint of them.
    let colors_over = |base: [u8; 3]| ReadoutColors {
        lit: if off { mix(base, color, 0.35) } else { color },
        ghost: mix(base, color, 0.07),
        bar_lit: color,
        bar_unlit: mix(base, color, 0.16),
    };
    let layout = ReadoutLayout::pick(compact, narrow);
    let on_black = readout_pixels(BLACK, colors_over(BLACK), cpm, today_best, off, layout, scale);
    let on_white = readout_pixels(WHITE, colors_over(WHITE), cpm, today_best, off, layout, scale);
    let mut rgba = Vec::with_capacity(on_black.data.len() * 4);
    for (&black, &white) in on_black.data.iter().zip(&on_white.data) {
        let (b, w) = (unpack(black), unpack(white));
        // white - black = 255 * (1 - alpha) in every channel; average out rounding.
        let spread: f32 = (0..3)
            .map(|i| f32::from(w[i]) - f32::from(b[i]))
            .sum::<f32>()
            / 3.0;
        let alpha = ((1.0 - spread / 255.0).clamp(0.0, 1.0) * 255.0).round() as u8;
        // Premultiplied colour cannot exceed its alpha.
        rgba.extend_from_slice(&[b[0].min(alpha), b[1].min(alpha), b[2].min(alpha), alpha]);
    }
    RgbaFrame {
        width: on_black.width as u32,
        height: on_black.height as u32,
        rgba,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadoutLayout {
    Full,
    Compact,
    /// Digits and bar only, for hosts that hide the 字/分 label beside the digits.
    Narrow,
}

impl ReadoutLayout {
    fn pick(compact: bool, narrow: bool) -> Self {
        if compact {
            Self::Compact
        } else if narrow {
            Self::Narrow
        } else {
            Self::Full
        }
    }
}

/// Logical width of the readout without its 字/分 label (`narrow`).
pub const NARROW_READOUT_WIDTH: f32 = 50.0;

fn readout_pixels(
    background: [u8; 3],
    colors: ReadoutColors,
    cpm: u32,
    today_best: u32,
    off: bool,
    layout: ReadoutLayout,
    scale: f32,
) -> Pixels {
    let scale = scale.clamp(1.0, 4.0);
    let logical_w = match layout {
        ReadoutLayout::Full => 80.0_f32,
        ReadoutLayout::Compact => 38.0,
        ReadoutLayout::Narrow => NARROW_READOUT_WIDTH,
    };
    let logical_h = 24.0_f32;
    let width = (logical_w * scale).round().max(1.0) as usize;
    let height = (logical_h * scale).round().max(1.0) as usize;
    let geometry = match layout {
        ReadoutLayout::Compact => ReadoutGeometry {
            digit_left: 2.0,
            digit_top: 3.0,
            digit_width: 8.0,
            digit_height: 13.0,
            stroke: 2.0,
            digit_gap: 2.5,
            bar: Some([2.0, 18.0, 34.0, 1.5]),
        },
        ReadoutLayout::Full => ReadoutGeometry {
            digit_left: 4.0,
            digit_top: 1.5,
            digit_width: 10.0,
            digit_height: 16.0,
            stroke: 2.4,
            digit_gap: 2.0,
            bar: Some([4.0, 21.0, 72.0, 2.0]),
        },
        ReadoutLayout::Narrow => ReadoutGeometry {
            digit_left: 7.0,
            digit_top: 1.5,
            digit_width: 10.0,
            digit_height: 16.0,
            stroke: 2.4,
            digit_gap: 2.0,
            bar: Some([8.0, 20.5, 34.0, 2.0]),
        },
    };
    let text = if off {
        [' ', '-', '-']
    } else {
        let chars: Vec<char> = format!("{:>3}", cpm.min(999)).chars().collect();
        [chars[0], chars[1], chars[2]]
    };
    let lit_bars = if off {
        0
    } else {
        let full = today_best.max(60) as f32;
        ((cpm as f32 / full * BAR_STEPS as f32).round() as usize).min(BAR_STEPS)
    };
    let mut pixels = Pixels::new(width, height, scale, 0.0, 0.0, background);
    paint(&mut pixels, &geometry, text, lit_bars, colors);
    pixels
}

/// Renders the 15x4 (or compact 7x4) dot matrix block on crisp whole device pixels.
pub fn render_matrix_dots_rgba(history_rows: &[u8], compact: bool, scale: f32) -> RgbaFrame {
    matrix_dots_rgba(history_rows, compact, scale, false)
}

/// The dot matrix with its panel left transparent (unlit dots stay visible), for glass hosts.
pub fn render_matrix_dots_rgba_transparent(
    history_rows: &[u8],
    compact: bool,
    scale: f32,
) -> RgbaFrame {
    matrix_dots_rgba(history_rows, compact, scale, true)
}

fn matrix_dots_rgba(
    history_rows: &[u8],
    compact: bool,
    scale: f32,
    transparent: bool,
) -> RgbaFrame {
    let scale = scale.clamp(1.0, 4.0);
    let columns: usize = if compact { 7 } else { 15 };
    let rows = MATRIX_ROWS.len();
    let (dot_i, pitch_i) = matrix_dots(scale, compact);
    let dot = dot_i.max(1) as usize;
    let pitch = pitch_i.max(1) as usize;
    let width = ((columns - 1) * pitch + dot).max(1);
    let height = ((rows - 1) * pitch + dot).max(1);
    let mut data = vec![pack(MATRIX_PANEL); width * height];
    let start_col = history_rows.len().saturating_sub(columns);
    for col in 0..columns {
        let lit = usize::from(*history_rows.get(start_col + col).unwrap_or(&0));
        for row in 0..rows {
            let color = if row < lit {
                MATRIX_ROWS[row]
            } else {
                MATRIX_UNLIT
            };
            let packed = pack(color);
            let x0 = col * pitch;
            let y0 = (rows - 1 - row) * pitch;
            for dy in 0..dot {
                for dx in 0..dot {
                    let x = x0 + dx;
                    let y = y0 + dy;
                    if x < width && y < height {
                        data[y * width + x] = packed;
                    }
                }
            }
        }
    }
    let mut rgba = Vec::with_capacity(data.len() * 4);
    for px in data {
        let [r, g, b] = unpack(px);
        if transparent && px == pack(MATRIX_PANEL) {
            // Premultiplied transparent pixel.
            rgba.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            rgba.extend_from_slice(&[r, g, b, 255]);
        }
    }
    RgbaFrame {
        width: width as u32,
        height: height as u32,
        rgba,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GEOMETRY: ReadoutGeometry = ReadoutGeometry {
        digit_left: 0.0,
        digit_top: 0.0,
        digit_width: 10.0,
        digit_height: 16.0,
        stroke: 2.4,
        digit_gap: 2.0,
        bar: Some([0.0, 19.0, 34.0, 2.0]),
    };
    const COLORS: ReadoutColors = ReadoutColors {
        lit: [255, 0, 0],
        ghost: [0, 0, 255],
        bar_lit: [0, 255, 0],
        bar_unlit: [0, 0, 128],
    };

    fn at(pixels: &Pixels, x: f32, y: f32) -> [u8; 3] {
        unpack(
            pixels.data[(y * pixels.scale) as usize * pixels.width + (x * pixels.scale) as usize],
        )
    }

    #[test]
    fn tiers_follow_the_documented_boundaries() {
        for style in [DARK, LIGHT] {
            assert_eq!(style.tier(0), style.tiers[0]);
            assert_eq!(style.tier(39), style.tiers[0]);
            assert_eq!(style.tier(40), style.tiers[1]);
            assert_eq!(style.tier(119), style.tiers[2]);
            assert_eq!(style.tier(120), style.tiers[3]);
            assert_eq!(style.tier(999), style.tiers[4]);
        }
        assert_eq!(DARK.tier(40), [34, 245, 176]);
    }

    #[test]
    fn settings_pick_a_preset_per_theme_and_custom_colours_keep_the_base_shading() {
        use ime_preferences::{Preferences, SPEED_PRESETS, SpeedPanel, format_color};
        assert_eq!(LIGHT_PRESETS.len(), usize::from(SPEED_PRESETS));
        assert_eq!(DARK_PRESETS.len(), usize::from(SPEED_PRESETS));
        let defaults = Preferences::default().appearance;
        assert_eq!(style_for(&defaults.speed_light, false), LIGHT);
        assert_eq!(style_for(&defaults.speed_dark, true), DARK);
        assert_eq!(style_for(&SpeedPanel::preset(3), false), DARK);

        let mut colors = LIGHT.editable_colors();
        colors[0] = [1, 2, 3];
        colors[5] = [250, 250, 240];
        let custom = SpeedPanel {
            style: ime_preferences::SPEED_STYLE_CUSTOM,
            base: 0,
            colors: colors.iter().map(|color| format_color(*color)).collect(),
        };
        let style = style_for(&custom, false);
        assert_eq!(style.tier(0), [1, 2, 3]);
        assert_eq!(style.panel, [250, 250, 240]);
        assert_eq!(style.panel_tint, LIGHT.panel_tint);
        assert_eq!(style.editable_colors(), colors);
        // The same colours on a dark-based custom style keep the dark preset's shading.
        let dark_based = SpeedPanel { base: 3, ..custom };
        assert_eq!(style_for(&dark_based, true).panel_tint, DARK.panel_tint);
    }

    #[test]
    fn the_skin_and_matrix_styles_pick_their_own_look_and_width() {
        use ime_preferences::{
            SKIN_FROST, SKIN_INK, SPEED_STYLE_MATRIX, SPEED_STYLE_SKIN, SpeedPanel, skins,
        };
        let styled = |style: u8| SpeedPanel {
            style,
            ..SpeedPanel::default()
        };
        // Presets look the same on every skin.
        assert_eq!(
            look_for(&SpeedPanel::preset(3), false, SKIN_INK),
            PanelLook::Readout(DARK)
        );
        let PanelLook::Readout(frost) = look_for(&styled(SPEED_STYLE_SKIN), false, SKIN_FROST)
        else {
            panic!("the skin style is a readout");
        };
        let tone = skins::skin(SKIN_FROST).tone(false);
        assert_eq!(frost.tiers, tone.speed.tiers);
        assert_eq!(frost.panel, tone.toolbar.surface);
        // The unit label is the tier colour itself.
        assert_eq!(frost.label(frost.tier(86), false), frost.tier(86));
        assert_ne!(
            look_for(&styled(SPEED_STYLE_SKIN), true, SKIN_FROST),
            PanelLook::Readout(frost)
        );
        let matrix = look_for(&styled(SPEED_STYLE_MATRIX), true, SKIN_INK);
        assert_eq!(matrix, PanelLook::Matrix);
        assert_eq!((matrix.width(false), matrix.width(true)), (125, 62));
        assert_eq!(
            (
                PanelLook::Readout(LIGHT).width(false),
                PanelLook::Readout(LIGHT).width(true)
            ),
            (84, 42)
        );
    }

    #[test]
    fn matrix_columns_rise_toward_todays_best_and_dots_stay_whole_pixels() {
        assert_eq!(matrix_rows(0.0, 132), 0);
        // Any typing lights the bottom dot; the top one needs nearly today's best.
        assert_eq!(matrix_rows(3.0, 132), 1);
        assert_eq!(matrix_rows(66.0, 132), 2);
        assert_eq!(matrix_rows(86.0, 132), 3);
        assert_eq!(matrix_rows(110.0, 132), 3);
        assert_eq!(matrix_rows(120.0, 132), 4);
        assert_eq!(matrix_rows(400.0, 132), 4);
        // Without a record yet, 60 units a minute is the full height.
        assert_eq!(matrix_rows(60.0, 0), 4);
        for (scale, compact, expected) in [
            (1.0, false, (3, 5)),
            (1.0, true, (2, 4)),
            (1.25, false, (4, 6)),
            (1.5, false, (4, 7)),
            (1.5, true, (3, 6)),
            (1.75, false, (5, 8)),
            (2.0, false, (6, 10)),
            (2.0, true, (4, 8)),
        ] {
            assert_eq!(matrix_dots(scale, compact), expected, "{scale} {compact}");
            // Fifteen (or seven) columns fit the room the panel leaves for them.
            let (dot, pitch) = expected;
            let (columns, room) = if compact { (7, 26.0) } else { (15, 73.0) };
            assert!(((columns - 1) * pitch + dot) as f32 <= (room * scale).ceil());
        }
    }

    #[test]
    fn lit_and_ghost_segments_and_bar_steps_land_where_expected_at_any_scale() {
        for scale in [1.0, 1.5, 2.0] {
            let mut pixels = Pixels::new(
                (40.0 * scale) as usize,
                (24.0 * scale) as usize,
                scale,
                0.0,
                0.0,
                DARK.panel,
            );
            paint(&mut pixels, &GEOMETRY, [' ', '1', '-'], 3, COLORS);
            let slant = GEOMETRY.digit_height * SLANT / 2.0;
            // Digit two is a "1": its right column is lit and its middle is ghosted.
            let second = 12.0 + slant;
            assert_eq!(
                at(&pixels, second + 8.8 - 4.0 * SLANT, 4.0),
                COLORS.lit,
                "scale={scale}"
            );
            assert_eq!(
                at(&pixels, second + 5.0 - 8.0 * SLANT, 8.0),
                COLORS.ghost,
                "scale={scale}"
            );
            // Digit three is a dash: only its middle bar is lit.
            let third = 24.0 + slant;
            assert_eq!(
                at(&pixels, third + 5.0 - 8.0 * SLANT, 8.0),
                COLORS.lit,
                "scale={scale}"
            );
            assert_eq!(
                at(&pixels, third + 5.0 - 1.2 * SLANT, 1.2),
                COLORS.ghost,
                "scale={scale}"
            );
            // The space between digits stays panel colour.
            assert_eq!(at(&pixels, 11.0, 8.0), DARK.panel, "scale={scale}");
            assert_eq!(at(&pixels, 1.0, 20.0), COLORS.bar_lit, "scale={scale}");
            assert_eq!(at(&pixels, 33.0, 20.0), COLORS.bar_unlit, "scale={scale}");
        }
    }

    #[test]
    fn rgba_readout_and_matrix_helpers_produce_valid_opaque_buffers() {
        let clear = render_readout_panel_rgba_transparent(DARK, 86, 132, false, false, false, 2.0);
        assert_eq!(clear.rgba.len(), (clear.width * clear.height * 4) as usize);
        // The panel itself is fully transparent; lit segments are opaque in the tier colour.
        assert_eq!(clear.rgba[3], 0, "top-left corner is panel, not readout");
        let lit = DARK.tier(86);
        assert!(
            clear
                .rgba
                .chunks(4)
                .any(|px| px[3] == 255 && px[..3] == lit[..])
        );
        assert!(
            clear.rgba.chunks(4).any(|px| px[3] > 0 && px[3] < 255),
            "ghost/edge pixels are translucent"
        );
        let panel = render_readout_panel_rgba(DARK, 86, 132, false, false, false, 2.0);
        assert_eq!(panel.width, 160);
        assert_eq!(panel.height, 48);
        assert_eq!(panel.rgba.len(), 160 * 48 * 4);
        assert!(panel.rgba.chunks_exact(4).all(|c| c[3] == 255));
        // Without the 字/分 label the readout narrows; both painters agree on its size.
        let narrow = render_readout_panel_rgba(DARK, 86, 132, false, false, true, 2.0);
        assert_eq!(narrow.width, (NARROW_READOUT_WIDTH * 2.0) as u32);
        assert_eq!(narrow.height, 48);
        assert!(narrow.rgba.chunks_exact(4).all(|c| c[3] == 255));
        let narrow_clear = render_readout_panel_rgba_transparent(DARK, 86, 132, false, false, true, 2.0);
        assert_eq!((narrow_clear.width, narrow_clear.height), (narrow.width, narrow.height));

        let dots = render_matrix_dots_rgba(&[1, 2, 3, 4, 2, 1, 0, 3, 2, 1, 4, 3, 2, 1, 3], false, 2.0);
        assert!(dots.width > 0 && dots.height > 0);
        assert_eq!(dots.rgba.len(), (dots.width * dots.height * 4) as usize);
        assert!(dots.rgba.chunks_exact(4).all(|c| c[3] == 255));
    }
}
