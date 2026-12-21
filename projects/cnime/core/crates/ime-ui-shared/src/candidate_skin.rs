//! Platform-neutral candidate window skin specification shared by Windows and macOS frontends.
//! Colours are `[r, g, b]` sRGB triples and hashes use `aws-lc-rs` SHA-256 (`#![forbid(unsafe_code)]`).

use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Component, Path, PathBuf};

use aws_lc_rs::digest::{SHA256, digest};
use ime_ipc_protocol::PROTOCOL_MINOR;
use ime_preferences::skins::{self, Color, WindowCorner};
use serde::Deserialize;

const ENGINE_CURRENT_SCHEMA: &str = "cnime-engine-current-v1";
const SKIN_SCHEMA: &str = "cnime-candidate-skin-v2";
const SKIN_FILE: &str = "candidate-skin.json";
const MAX_SKIN_BYTES: u64 = 32 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecorationPreset {
    None,
    Cosmic,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CandidateSkinSpec {
    pub generation_id: String,
    pub width: i32,
    pub max_width: i32,
    pub row_height: i32,
    pub padding: i32,
    pub gap: i32,
    pub header_height: i32,
    pub corner_radius: i32,
    pub window_corner: WindowCorner,
    pub selection_radius: i32,
    pub selection_inset: i32,
    pub border_width: i32,
    pub separator_width: i32,
    pub font_family: String,
    pub candidate_font_size: i32,
    pub annotation_font_size: i32,
    pub preedit_font_size: i32,
    pub preview_font_size: i32,
    pub surface: Color,
    pub header_surface: Color,
    pub header_end: Color,
    pub header_card: Color,
    pub header_wave: Color,
    pub border: Color,
    pub separator: Color,
    pub row_separator: Color,
    pub gloss: Option<Color>,
    pub text: Color,
    pub muted_text: Color,
    pub preedit_text: Color,
    pub selected_start: Color,
    pub selected_end: Color,
    pub selected_text: Color,
    pub selection_indicator: Color,
    pub selection_index: Color,
    pub selection_bar_width: i32,
    pub selection_bar_height: i32,
    pub custom_manifest_colors: bool,
    pub decoration_color: Color,
    pub planet: Color,
    pub planet_shadow: Color,
    pub planet_ring: Color,
    pub show_header: bool,
    pub show_diagnostics: bool,
    pub show_annotations: bool,
    pub show_classics_subtitle: bool,
    pub show_segmented_preview: bool,
    pub show_separators: bool,
    pub selection_gradient: bool,
    pub horizontal: bool,
    pub ui_scale: u8,
    pub high_dpi_ui_scale: u8,
    pub decoration: DecorationPreset,
}

impl Default for CandidateSkinSpec {
    fn default() -> Self {
        Self {
            generation_id: "builtin-safe-default".to_owned(),
            width: 304,
            max_width: 760,
            row_height: i32::from(ime_preferences::DEFAULT_ROW_HEIGHT),
            padding: 3,
            gap: 6,
            header_height: i32::from(ime_preferences::DEFAULT_HEADER_HEIGHT),
            corner_radius: 12,
            window_corner: WindowCorner::Round,
            selection_radius: 8,
            selection_inset: 6,
            border_width: 1,
            separator_width: 1,
            font_family: ime_preferences::DEFAULT_FONT_FAMILY.to_owned(),
            candidate_font_size: i32::from(ime_preferences::DEFAULT_CANDIDATE_SIZE),
            annotation_font_size: 14,
            preedit_font_size: i32::from(ime_preferences::DEFAULT_PREEDIT_SIZE),
            preview_font_size: 14,
            surface: [0xFD, 0xFA, 0xF2],
            header_surface: [0xFD, 0xF8, 0xEC],
            header_end: [0xFD, 0xFA, 0xF2],
            header_card: [0xFD, 0xFA, 0xF2],
            header_wave: [0xFD, 0xFA, 0xF2],
            border: [0xE2, 0xD8, 0xC5],
            separator: [0xED, 0xE4, 0xD3],
            row_separator: [0xED, 0xE4, 0xD3],
            gloss: None,
            text: [0x23, 0x1D, 0x16],
            muted_text: [0x7A, 0x6D, 0x5D],
            preedit_text: [0x5F, 0x50, 0x3F],
            selected_start: [0xE9, 0xEF, 0xF9],
            selected_end: [0xE9, 0xEF, 0xF9],
            selected_text: [0x16, 0x24, 0x3D],
            selection_indicator: [0x2B, 0x5B, 0x9E],
            selection_index: [0x2B, 0x5B, 0x9E],
            selection_bar_width: 3,
            selection_bar_height: 16,
            custom_manifest_colors: false,
            decoration_color: [0xE3, 0xB5, 0x4A],
            planet: [0x7F, 0xC4, 0xDB],
            planet_shadow: [0x4D, 0x90, 0xB3],
            planet_ring: [0xF1, 0xB4, 0x3C],
            show_header: true,
            show_diagnostics: false,
            show_annotations: false,
            show_classics_subtitle: true,
            show_segmented_preview: false,
            show_separators: false,
            selection_gradient: false,
            horizontal: false,
            ui_scale: 100,
            high_dpi_ui_scale: 0,
            decoration: DecorationPreset::Cosmic,
        }
    }
}

impl CandidateSkinSpec {
    pub fn load_base_for_host(engine_current_path: Option<&Path>) -> Self {
        engine_current_path
            .and_then(|path| Self::load(path).ok())
            .unwrap_or_default()
    }

    pub fn load_skin_json(path: &Path) -> Result<Self, Box<dyn Error>> {
        let bytes = std::fs::read(path)?;
        Self::from_skin_json_bytes(&bytes, "standalone-skin-json".to_owned())
    }

    pub fn from_skin_json_bytes(
        bytes: &[u8],
        generation_id: String,
    ) -> Result<Self, Box<dyn Error>> {
        if bytes.len() as u64 > MAX_SKIN_BYTES {
            return Err("candidate skin exceeds the size limit".into());
        }
        let document: SkinDocument = serde_json::from_slice(bytes)?;
        document.into_skin(generation_id)
    }

    pub fn generation_id(&self) -> &str {
        &self.generation_id
    }

    pub fn resolve_from_base(
        base: &Self,
        config: Option<&ime_preferences::Configuration>,
        system_dark: bool,
    ) -> Self {
        let mut skin = base.clone();
        if let Some(cfg) = config {
            skin.apply_preferences(cfg, system_dark);
        } else if ime_preferences::active() {
            skin.apply_preferences(&ime_preferences::current(), system_dark);
        }
        skin
    }

    pub fn apply_preferences(
        &mut self,
        config: &ime_preferences::Configuration,
        system_dark: bool,
    ) {
        let p = &config.preferences.appearance;
        self.font_family = p.font.clone();
        self.candidate_font_size = i32::from(p.candidate_size);
        self.preedit_font_size = i32::from(p.preedit_size);
        self.header_height = i32::from(p.header_height);
        self.row_height = i32::from(p.row_height);
        self.ui_scale = p.ui_scale.clamp(
            ime_preferences::UI_SCALE_MIN,
            ime_preferences::UI_SCALE_MAX,
        );
        self.high_dpi_ui_scale = if p.high_dpi_ui_scale == 0 {
            0
        } else {
            p.high_dpi_ui_scale.clamp(
                ime_preferences::UI_SCALE_MIN,
                ime_preferences::UI_SCALE_MAX,
            )
        };
        self.show_diagnostics = p.diagnostics;
        self.show_annotations = p.annotations && p.diagnostics;
        self.show_classics_subtitle = p.classics_subtitle;
        self.horizontal = p.orientation == 1 && !p.diagnostics;
        let ref_header = i32::from(ime_preferences::DEFAULT_HEADER_HEIGHT);
        let ref_font = i32::from(ime_preferences::DEFAULT_CANDIDATE_SIZE);
        let ref_font_denom = ref_font + 12;
        if i32::from(p.header_height) < ref_header || i32::from(p.candidate_size) < ref_font {
            let by_header = (self.width * i32::from(p.header_height)) / ref_header;
            let by_font = (self.width * (i32::from(p.candidate_size) + 12)) / ref_font_denom;
            self.width = by_header.min(by_font).clamp(210, self.width);
        } else if i32::from(p.header_height) > ref_header || i32::from(p.candidate_size) > ref_font {
            let by_header = (self.width * i32::from(p.header_height)) / ref_header;
            let by_font = (self.width * (i32::from(p.candidate_size) + 12)) / ref_font_denom;
            self.width = self
                .width
                .max(by_header.max(by_font))
                .min(self.max_width);
        }
        let dark = p.dark(system_dark);
        let skin = skins::skin(p.skin);
        let is_cosmic = p.skin == ime_preferences::SKIN_COSMIC;
        if is_cosmic && self.custom_manifest_colors && !dark {
            self.window_corner = skin.shape.window;
            self.selection_radius = i32::from(skin.shape.selection_radius);
            self.selection_inset = i32::from(skin.shape.selection_inset);
            self.selection_bar_width = 3;
            self.selection_bar_height = 16;
            return;
        }
        let Some(colors) = skin.tone(dark).candidate else {
            if dark && self.decoration == DecorationPreset::Cosmic {
                self.apply_cosmic_night();
            }
            return;
        };
        self.decoration = if is_cosmic {
            DecorationPreset::Cosmic
        } else {
            DecorationPreset::None
        };
        self.selection_gradient = false;
        self.show_separators = colors.row_separator.is_some();
        self.surface = colors.surface;
        self.header_surface = colors.header_top;
        self.header_end = colors.header_bottom;
        self.header_card = self.surface;
        self.header_wave = self.surface;
        self.text = colors.text;
        self.muted_text = colors.muted;
        self.preedit_text = colors.preedit;
        self.border = colors.border;
        self.separator = colors.separator;
        self.row_separator = colors.row_separator.unwrap_or(colors.separator);
        self.gloss = colors.gloss;
        self.selected_start = colors.selected;
        self.selected_end = self.selected_start;
        self.selected_text = colors.selected_text;
        self.selection_indicator = colors.selection_indicator;
        self.selection_index = colors.selection_index;
        self.selection_bar_width = 3;
        self.selection_bar_height = 16;
        if is_cosmic {
            if dark {
                self.decoration_color = colors.selection_indicator;
                self.planet = [0x86, 0xC9, 0xDF];
                self.planet_shadow = [0x4A, 0x8D, 0xB0];
                self.planet_ring = [0xF2, 0xCE, 0x86];
            } else {
                self.decoration_color = [0xE3, 0xB5, 0x4A];
                self.planet = [0x7F, 0xC4, 0xDB];
                self.planet_shadow = [0x4D, 0x90, 0xB3];
                self.planet_ring = [0xF1, 0xB4, 0x3C];
            }
        }
        self.border_width = 1;
        self.window_corner = skin.shape.window;
        self.corner_radius = match p.skin {
            ime_preferences::SKIN_PLAIN => 11,
            ime_preferences::SKIN_FROST => 10,
            ime_preferences::SKIN_INK => 4,
            _ => 12,
        };
        self.selection_radius = i32::from(skin.shape.selection_radius);
        self.selection_inset = i32::from(skin.shape.selection_inset);
    }

    pub fn effective_dpi(&self, dpi: u32) -> u32 {
        let pct = if dpi >= ime_preferences::HIGH_DPI_THRESHOLD && self.high_dpi_ui_scale != 0 {
            self.high_dpi_ui_scale.clamp(
                ime_preferences::UI_SCALE_MIN,
                ime_preferences::UI_SCALE_MAX,
            )
        } else {
            self.ui_scale.clamp(
                ime_preferences::UI_SCALE_MIN,
                ime_preferences::UI_SCALE_MAX,
            )
        };
        ((dpi.max(1) * u32::from(pct) + 50) / 100).max(48)
    }

    pub fn effective_preedit_font_size(&self) -> i32 {
        if self.horizontal {
            self.preedit_font_size
                .min(self.candidate_font_size)
                .max(11)
        } else {
            self.preedit_font_size
        }
    }

    pub fn logical_header_height(&self) -> i32 {
        if !self.show_header {
            return 0;
        }
        let base_h = if self.horizontal && self.header_height >= 46 {
            ((self.header_height * 5 + 3) / 6).max(40)
        } else {
            self.header_height
        };
        let min_pad = if base_h < 38 {
            8
        } else if base_h < 46 {
            10
        } else {
            16
        };
        let mut h = base_h.max(self.effective_preedit_font_size().saturating_add(min_pad));
        if self.show_segmented_preview {
            h = h.max(self.preview_font_size.saturating_add(min_pad));
        }
        h
    }

    pub fn logical_row_height(&self) -> i32 {
        let pad = if self.row_height < 34 {
            8
        } else if self.row_height < 38 {
            12
        } else {
            16
        };
        let mut h = self
            .row_height
            .max(self.candidate_font_size.saturating_add(pad));
        if self.show_annotations {
            let stack = self
                .annotation_font_size
                .saturating_add(self.annotation_font_size.saturating_sub(3).max(10))
                .saturating_add(6);
            h = h.max(stack);
        }
        h
    }

    /// Logical left x-offset for the preedit header text (left-aligned without legacy 40px indent).
    pub fn header_text_left(&self) -> i32 {
        if self.horizontal {
            self.selection_inset.max(4).saturating_add(8)
        } else {
            14
        }
    }

    /// Logical left x-offset for candidate body text column.
    pub fn text_left(&self) -> i32 {
        if self.horizontal {
            return self.selection_inset.max(4).saturating_add(8);
        }
        let ref_font = i32::from(ime_preferences::DEFAULT_CANDIDATE_SIZE);
        if self.candidate_font_size >= ref_font {
            38
        } else {
            (38 * self.candidate_font_size.max(11) / ref_font).clamp(28, 38)
        }
    }

    pub fn planet_scale(&self) -> f32 {
        (self.logical_header_height() as f32 / 48.0).clamp(0.62, 1.15)
    }

    pub fn planet_reserve(&self) -> i32 {
        ((64.0 * self.planet_scale()).round() as i32).clamp(40, 74)
    }

    pub fn apply_cosmic_night(&mut self) {
        if let Some(colors) = skins::skin(ime_preferences::SKIN_COSMIC).dark.candidate {
            self.surface = colors.surface;
            self.header_surface = colors.header_top;
            self.header_end = colors.header_bottom;
            self.header_card = colors.surface;
            self.header_wave = colors.surface;
            self.border = colors.border;
            self.separator = colors.separator;
            self.row_separator = colors.row_separator.unwrap_or(colors.separator);
            self.gloss = colors.gloss;
            self.text = colors.text;
            self.muted_text = colors.muted;
            self.preedit_text = colors.preedit;
            self.selected_start = colors.selected;
            self.selected_end = colors.selected;
            self.selected_text = colors.selected_text;
            self.selection_indicator = colors.selection_indicator;
            self.selection_index = colors.selection_index;
            self.selection_gradient = false;
            self.decoration_color = colors.selection_indicator;
            self.planet = [0x86, 0xC9, 0xDF];
            self.planet_shadow = [0x4A, 0x8D, 0xB0];
            self.planet_ring = [0xF2, 0xCE, 0x86];
        }
    }

    pub fn load(manifest_path: &Path) -> Result<Self, Box<dyn Error>> {
        let manifest_path = manifest_path.canonicalize()?;
        let root = manifest_path
            .parent()
            .ok_or("engine-current manifest has no parent")?
            .canonicalize()?;
        let manifest: EngineCurrentManifest =
            serde_json::from_slice(&std::fs::read(&manifest_path)?)?;
        if manifest.schema != ENGINE_CURRENT_SCHEMA
            || manifest.schema_version != 1
            || manifest.product_id != "CNIME-M0.1-ENGINEERING"
            || !is_generation_id(&manifest.generation_id)
            || manifest
                .previous_generation_id
                .as_deref()
                .is_some_and(|value| !is_generation_id(value) || value == manifest.generation_id)
            || manifest.activated_utc.is_empty()
            || manifest.compatibility.windows_arch != "x86_64"
            || manifest.compatibility.bridge_protocol_major != 1
            || !(1..=PROTOCOL_MINOR).contains(&manifest.compatibility.bridge_protocol_minor)
            || manifest.compatibility.minimum_bridge_protocol_minor != 0
            || manifest.compatibility.lexicon_schema != 2
            || manifest.compatibility.decoder_schema != 1
            || manifest.compatibility.rank_schema != 1
            || manifest.compatibility.skin_schema != 2
            || manifest.compatibility.nextword_schema != 0
            || !is_generation_id(&manifest.model_payload_id)
            || manifest.signature != "not_verified_engineering"
        {
            return Err("engine-current skin policy is incompatible".into());
        }
        validate_file(&root, &manifest.install_set_manifest)?;
        let identity = manifest
            .files
            .get(SKIN_FILE)
            .ok_or("engine-current skin identity is missing")?;
        if identity.bytes > MAX_SKIN_BYTES {
            return Err("candidate skin exceeds the size limit".into());
        }
        let skin_path = validate_file(&root, identity)?;
        let generation_root = resolve_below(&root, &manifest.version_directory)?;
        if !skin_path.starts_with(&generation_root) {
            return Err("candidate skin is outside the active generation".into());
        }
        let bytes = std::fs::read(skin_path)?;
        Self::from_skin_json_bytes(&bytes, manifest.generation_id)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EngineCurrentManifest {
    schema: String,
    schema_version: u32,
    product_id: String,
    generation_id: String,
    previous_generation_id: Option<String>,
    activated_utc: String,
    compatibility: Compatibility,
    version_directory: String,
    install_set_manifest: FileIdentity,
    model_payload_id: String,
    files: BTreeMap<String, FileIdentity>,
    signature: String,
}

#[derive(Deserialize)]
struct Compatibility {
    windows_arch: String,
    bridge_protocol_major: u16,
    bridge_protocol_minor: u16,
    minimum_bridge_protocol_minor: u16,
    lexicon_schema: u32,
    decoder_schema: u32,
    rank_schema: u32,
    skin_schema: u32,
    #[serde(default)]
    nextword_schema: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileIdentity {
    path: String,
    bytes: u64,
    sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkinDocument {
    schema: String,
    schema_version: u32,
    name: String,
    layout: SkinLayout,
    typography: SkinTypography,
    colors: SkinColors,
    features: SkinFeatures,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkinLayout {
    width: i32,
    #[serde(default)]
    max_width: Option<i32>,
    row_height: i32,
    padding: i32,
    gap: i32,
    header_height: i32,
    corner_radius: i32,
    selection_radius: i32,
    border_width: i32,
    separator_width: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkinTypography {
    family: String,
    candidate_size: i32,
    annotation_size: i32,
    preedit_size: i32,
    preview_size: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkinColors {
    surface: String,
    header_surface: String,
    #[serde(default)]
    header_end: Option<String>,
    header_card: String,
    #[serde(default)]
    header_wave: Option<String>,
    border: String,
    separator: String,
    text: String,
    muted_text: String,
    preedit_text: String,
    selected_start: String,
    selected_end: String,
    selected_text: String,
    #[serde(default)]
    selection_indicator: Option<String>,
    #[serde(default)]
    selection_index: Option<String>,
    decoration: String,
    #[serde(default)]
    planet: Option<String>,
    #[serde(default)]
    planet_shadow: Option<String>,
    #[serde(default)]
    planet_ring: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SkinFeatures {
    header: bool,
    #[serde(default)]
    segmented_preview: bool,
    separators: bool,
    selection_gradient: bool,
    decoration: String,
}

impl SkinDocument {
    fn into_skin(self, generation_id: String) -> Result<CandidateSkinSpec, Box<dyn Error>> {
        let max_width = self.layout.max_width.unwrap_or(self.layout.width);
        if self.schema != SKIN_SCHEMA
            || self.schema_version != 2
            || self.name.trim().is_empty()
            || !(240..=960).contains(&self.layout.width)
            || !(self.layout.width..=960).contains(&max_width)
            || !(24..=96).contains(&self.layout.row_height)
            || !(0..=48).contains(&self.layout.padding)
            || !(0..=32).contains(&self.layout.gap)
            || !(0..=128).contains(&self.layout.header_height)
            || !(0..=48).contains(&self.layout.corner_radius)
            || !(0..=32).contains(&self.layout.selection_radius)
            || !(0..=8).contains(&self.layout.border_width)
            || !(0..=4).contains(&self.layout.separator_width)
            || self.typography.family.trim().is_empty()
            || self.typography.family.encode_utf16().count() > 128
            || !(12..=48).contains(&self.typography.candidate_size)
            || !(10..=32).contains(&self.typography.annotation_size)
            || !(12..=56).contains(&self.typography.preedit_size)
            || !(10..=32).contains(&self.typography.preview_size)
            || (self.features.header && self.layout.header_height == 0)
        {
            return Err("candidate skin policy is invalid".into());
        }
        let decoration = match self.features.decoration.as_str() {
            "none" => DecorationPreset::None,
            "cosmic" => DecorationPreset::Cosmic,
            _ => return Err("candidate skin decoration preset is invalid".into()),
        };
        let custom_manifest_colors = self.name != "manongime-cosmic-cream";
        let selected_start = parse_color(&self.colors.selected_start)?;
        let selected_end = parse_color(&self.colors.selected_end)?;
        let selected_text = parse_color(&self.colors.selected_text)?;
        let default_indicator = if custom_manifest_colors {
            selected_text
        } else {
            [0x2B, 0x5B, 0x9E]
        };
        let selection_indicator = match self.colors.selection_indicator.as_deref() {
            Some(value) => parse_color(value)?,
            None => default_indicator,
        };
        let selection_index = match self.colors.selection_index.as_deref() {
            Some(value) => parse_color(value)?,
            None => default_indicator,
        };
        Ok(CandidateSkinSpec {
            show_diagnostics: false,
            show_annotations: false,
            show_classics_subtitle: true,
            generation_id,
            width: self.layout.width,
            max_width,
            row_height: self.layout.row_height,
            padding: self.layout.padding,
            gap: self.layout.gap,
            header_height: self.layout.header_height,
            corner_radius: self.layout.corner_radius,
            window_corner: WindowCorner::Round,
            selection_radius: self.layout.selection_radius,
            selection_inset: 6,
            border_width: self.layout.border_width,
            separator_width: self.layout.separator_width,
            font_family: self.typography.family,
            candidate_font_size: self.typography.candidate_size,
            annotation_font_size: self.typography.annotation_size,
            preedit_font_size: self.typography.preedit_size,
            preview_font_size: self.typography.preview_size,
            surface: parse_color(&self.colors.surface)?,
            header_surface: parse_color(&self.colors.header_surface)?,
            header_end: parse_optional_color(
                self.colors.header_end.as_deref(),
                &self.colors.header_surface,
            )?,
            header_card: parse_color(&self.colors.header_card)?,
            header_wave: parse_optional_color(
                self.colors.header_wave.as_deref(),
                &self.colors.header_card,
            )?,
            border: parse_color(&self.colors.border)?,
            separator: parse_color(&self.colors.separator)?,
            row_separator: parse_color(&self.colors.separator)?,
            gloss: None,
            text: parse_color(&self.colors.text)?,
            muted_text: parse_color(&self.colors.muted_text)?,
            preedit_text: parse_color(&self.colors.preedit_text)?,
            selected_start,
            selected_end,
            selected_text,
            selection_indicator,
            selection_index,
            selection_bar_width: 3,
            selection_bar_height: 16,
            custom_manifest_colors,
            decoration_color: parse_color(&self.colors.decoration)?,
            planet: parse_optional_color(self.colors.planet.as_deref(), "#7EC7DC")?,
            planet_shadow: parse_optional_color(self.colors.planet_shadow.as_deref(), "#62ABC8")?,
            planet_ring: parse_optional_color(self.colors.planet_ring.as_deref(), "#FFC94D")?,
            show_header: self.features.header,
            show_segmented_preview: self.features.segmented_preview,
            show_separators: self.features.separators,
            selection_gradient: self.features.selection_gradient,
            horizontal: false,
            ui_scale: 100,
            high_dpi_ui_scale: 0,
            decoration,
        })
    }
}

fn resolve_below(root: &Path, relative: &str) -> Result<PathBuf, Box<dyn Error>> {
    let relative_path = Path::new(relative);
    if relative.is_empty()
        || relative.contains('\\')
        || relative_path.is_absolute()
        || relative_path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err("unsafe candidate skin relative path".into());
    }
    let resolved = root.join(relative_path).canonicalize()?;
    if !resolved.starts_with(root) {
        return Err("candidate skin path escapes the install root".into());
    }
    Ok(resolved)
}

fn validate_file(root: &Path, identity: &FileIdentity) -> Result<PathBuf, Box<dyn Error>> {
    if !is_generation_id(&identity.sha256) {
        return Err("candidate skin SHA-256 is invalid".into());
    }
    let path = resolve_below(root, &identity.path)?;
    let bytes = std::fs::read(&path)?;
    if bytes.len() as u64 != identity.bytes || sha256_upper_hex(&bytes) != identity.sha256 {
        return Err("candidate skin content identity does not match".into());
    }
    Ok(path)
}

pub fn sha256_upper_hex(bytes: &[u8]) -> String {
    let d = digest(&SHA256, bytes);
    d.as_ref().iter().map(|byte| format!("{byte:02X}")).collect()
}

fn is_generation_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
}

fn parse_color(value: &str) -> Result<Color, Box<dyn Error>> {
    ime_preferences::parse_color(value).ok_or_else(|| "candidate skin color must use #RRGGBB".into())
}

fn parse_optional_color(value: Option<&str>, fallback: &str) -> Result<Color, Box<dyn Error>> {
    parse_color(value.unwrap_or(fallback))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_all_four_skins_in_light_and_dark_themes() {
        for (
            skin_id,
            expected_corner,
            expected_radius,
            expected_deco,
            expected_surface_light,
            expected_surface_dark,
            expected_indicator_light,
            expected_indicator_dark,
        ) in [
            (
                ime_preferences::SKIN_COSMIC,
                WindowCorner::Round,
                12,
                DecorationPreset::Cosmic,
                [0xFD, 0xFA, 0xF2],
                [0x18, 0x1D, 0x2B],
                [0x2B, 0x5B, 0x9E],
                [0xF2, 0xCE, 0x86],
            ),
            (
                ime_preferences::SKIN_PLAIN,
                WindowCorner::Round,
                11,
                DecorationPreset::None,
                [0xFF, 0xFF, 0xFF],
                [0x1A, 0x1C, 0x21],
                [0x18, 0x18, 0x1B],
                [0xE5, 0xE7, 0xEB],
            ),
            (
                ime_preferences::SKIN_FROST,
                WindowCorner::RoundSmall,
                10,
                DecorationPreset::None,
                [0xF5, 0xF9, 0xFF],
                [0x11, 0x18, 0x27],
                [0x1D, 0x5F, 0xD6],
                [0x60, 0xA5, 0xFA],
            ),
            (
                ime_preferences::SKIN_INK,
                WindowCorner::Square,
                4,
                DecorationPreset::None,
                [0xFA, 0xF8, 0xF4],
                [0x15, 0x15, 0x14],
                [0xD4, 0x55, 0x2B],
                [0xB9, 0x44, 0x20],
            ),
        ] {
            let mut cfg = ime_preferences::Configuration::default();
            cfg.preferences.appearance.skin = skin_id;
            cfg.preferences.appearance.theme = 1;
            let light = CandidateSkinSpec::resolve_from_base(
                &CandidateSkinSpec::default(),
                Some(&cfg),
                false,
            );
            assert_eq!(light.window_corner, expected_corner);
            assert_eq!(light.corner_radius, expected_radius);
            assert_eq!(light.decoration, expected_deco);
            assert_eq!(light.surface, expected_surface_light);
            assert_eq!(light.selection_indicator, expected_indicator_light);
            assert_eq!((light.selection_bar_width, light.selection_bar_height), (3, 16));
            assert_eq!(light.width, 304);
            assert_eq!(light.header_text_left(), 14);
            assert_eq!(light.text_left(), 38);

            cfg.preferences.appearance.theme = 2;
            let dark = CandidateSkinSpec::resolve_from_base(
                &CandidateSkinSpec::default(),
                Some(&cfg),
                false,
            );
            assert_eq!(dark.window_corner, expected_corner);
            assert_eq!(dark.corner_radius, expected_radius);
            assert_eq!(dark.decoration, expected_deco);
            assert_eq!(dark.surface, expected_surface_dark);
            assert_eq!(dark.selection_indicator, expected_indicator_dark);
            assert_eq!((dark.selection_bar_width, dark.selection_bar_height), (3, 16));
        }
    }

    #[test]
    fn custom_manifest_variant_preserves_light_colors_and_header_left_separates_from_body() {
        let variant_json = br##"{
            "schema":"cnime-candidate-skin-v2",
            "schema_version":2,
            "name":"m07-custom-variant",
            "layout":{
                "width":304,"max_width":760,"row_height":34,"padding":3,"gap":6,
                "header_height":34,"corner_radius":14,"selection_radius":8,
                "border_width":1,"separator_width":1
            },
            "typography":{
                "family":"LXGW WenKai","candidate_size":16,
                "annotation_size":14,"preedit_size":15,"preview_size":14
            },
            "colors":{
                "surface":"#112233","header_surface":"#223344",
                "header_card":"#334455","border":"#445566",
                "separator":"#556677","text":"#667788",
                "muted_text":"#778899","preedit_text":"#8899AA",
                "selected_start":"#99AABB","selected_end":"#AABBCC",
                "selected_text":"#BBCCDD","decoration":"#CCDDEE"
            },
            "features":{
                "header":true,"segmented_preview":false,"separators":false,
                "selection_gradient":true,"decoration":"cosmic"
            }
        }"##;
        let base =
            CandidateSkinSpec::from_skin_json_bytes(variant_json, "A".repeat(64)).expect("parse");
        assert_eq!(base.generation_id(), "A".repeat(64));
        assert!(base.custom_manifest_colors);

        let mut cfg = ime_preferences::Configuration::default();
        cfg.preferences.appearance.skin = ime_preferences::SKIN_COSMIC;
        cfg.preferences.appearance.theme = 1;
        let light = CandidateSkinSpec::resolve_from_base(&base, Some(&cfg), false);
        assert_eq!(light.surface, [0x11, 0x22, 0x33]);
        assert_eq!(light.decoration, DecorationPreset::Cosmic);
        assert_eq!(light.width, 304);

        // Compact font shrinks width and clamps vertical text_left in 28..=38 while keeping header_text_left = 14.
        cfg.preferences.appearance.header_height = 28;
        cfg.preferences.appearance.candidate_size = 12;
        let compact = CandidateSkinSpec::resolve_from_base(&CandidateSkinSpec::default(), Some(&cfg), false);
        assert!(compact.width < 304 && compact.width >= 210);
        assert_eq!(compact.header_text_left(), 14);
        assert!((28..38).contains(&compact.text_left()));

        // Horizontal mode aligns both header_text_left and text_left to selection_inset.max(4) + 8.
        cfg.preferences.appearance.orientation = 1;
        let horiz = CandidateSkinSpec::resolve_from_base(&CandidateSkinSpec::default(), Some(&cfg), false);
        assert_eq!(horiz.header_text_left(), horiz.selection_inset.max(4) + 8);
        assert_eq!(horiz.text_left(), horiz.header_text_left());
    }

    #[test]
    fn checked_in_default_skin_asset_matches_cosmic_2_baseline() {
        let asset_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../assets/skins/candidate-skin.json");
        let spec = CandidateSkinSpec::load_skin_json(&asset_path).expect("load asset skin json");
        assert!(!spec.custom_manifest_colors);
        assert_eq!(spec.decoration, DecorationPreset::Cosmic);
        assert_eq!(
            (spec.width, spec.header_height, spec.row_height, spec.preedit_font_size, spec.candidate_font_size),
            (304, 34, 34, 15, 16)
        );
        assert_eq!(spec.surface, [0xFD, 0xFA, 0xF2]);
        assert_eq!(spec.selected_start, [0xE9, 0xEF, 0xF9]);
        assert_eq!(spec.selection_indicator, [0x2B, 0x5B, 0x9E]);
    }

    #[test]
    fn sha256_upper_hex_matches_known_vector() {
        assert_eq!(
            sha256_upper_hex(b"abc"),
            "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
        );
    }

    #[test]
    fn high_dpi_ui_scale_and_large_font_expand_width_on_high_dpi_only() {
        let mut config = ime_preferences::Configuration::default();
        config.preferences.appearance.ui_scale = 100;
        config.preferences.appearance.high_dpi_ui_scale = 125;
        config.preferences.appearance.candidate_size = 26;

        let skin = CandidateSkinSpec::resolve_from_base(
            &CandidateSkinSpec::default(),
            Some(&config),
            false,
        );
        assert_eq!(skin.effective_dpi(96), 96);
        assert_eq!(skin.effective_dpi(192), 240);
        assert!(skin.width > 304 && skin.width <= skin.max_width);

        config.preferences.appearance.ui_scale = 200;
        let scaled = CandidateSkinSpec::resolve_from_base(
            &CandidateSkinSpec::default(),
            Some(&config),
            false,
        );
        assert_eq!(scaled.ui_scale, 200);
    }
}
