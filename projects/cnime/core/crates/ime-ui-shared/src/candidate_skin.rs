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
            row_height: 38,
            padding: 3,
            gap: 6,
            header_height: 48,
            corner_radius: 12,
            window_corner: WindowCorner::Round,
            selection_radius: 8,
            selection_inset: 6,
            border_width: 0,
            separator_width: 1,
            font_family: ime_preferences::DEFAULT_FONT_FAMILY.to_owned(),
            candidate_font_size: 18,
            annotation_font_size: 14,
            preedit_font_size: 20,
            preview_font_size: 14,
            surface: [0xFF, 0xF9, 0xEF],
            header_surface: [0xFF, 0xF0, 0xCA],
            header_end: [0xFF, 0xF9, 0xEF],
            header_card: [0xFF, 0xFC, 0xF6],
            header_wave: [0xFF, 0xF3, 0xD4],
            border: [0xE9, 0xD6, 0xAF],
            separator: [0xF0, 0xE1, 0xC3],
            row_separator: [0xF0, 0xE1, 0xC3],
            gloss: None,
            text: [0x2B, 0x21, 0x1A],
            muted_text: [0x9C, 0x7B, 0x52],
            preedit_text: [0x7B, 0x5F, 0x44],
            selected_start: [0x3B, 0x70, 0xB2],
            selected_end: [0x2F, 0x60, 0x9F],
            selected_text: [0xFF, 0xFF, 0xFF],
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
            selection_gradient: true,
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
        if bytes.len() as u64 > MAX_SKIN_BYTES {
            return Err("candidate skin exceeds the size limit".into());
        }
        let document: SkinDocument = serde_json::from_slice(&bytes)?;
        document.into_skin("standalone-skin-json".to_owned())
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
        if p.header_height < 48 || p.candidate_size < 18 {
            let by_header = (self.width * i32::from(p.header_height)) / 48;
            let by_font = (self.width * (i32::from(p.candidate_size) + 12)) / 30;
            self.width = by_header.min(by_font).clamp(210, self.width);
        } else if p.header_height > 48 || p.candidate_size > 18 {
            let by_header = (self.width * i32::from(p.header_height)) / 48;
            let by_font = (self.width * (i32::from(p.candidate_size) + 12)) / 30;
            self.width = self
                .width
                .max(by_header.max(by_font))
                .min(self.max_width);
        }
        let dark = p.dark(system_dark);
        let skin = skins::skin(p.skin);
        let Some(colors) = skin.tone(dark).candidate else {
            if dark && self.decoration == DecorationPreset::Cosmic {
                self.apply_cosmic_night();
            }
            return;
        };
        self.decoration = DecorationPreset::None;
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
        self.border_width = 1;
        self.window_corner = skin.shape.window;
        self.corner_radius = match skin.shape.window {
            WindowCorner::Round => self.corner_radius,
            WindowCorner::RoundSmall => 4,
            WindowCorner::Square => 0,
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

    pub fn text_left(&self) -> i32 {
        if self.horizontal {
            return self.selection_inset.max(4).saturating_add(10);
        }
        if self.header_height >= 44 && self.candidate_font_size >= 16 {
            40
        } else {
            (40 * self.candidate_font_size.max(11) / 18).clamp(26, 40)
        }
    }

    pub fn planet_scale(&self) -> f32 {
        (self.logical_header_height() as f32 / 48.0).clamp(0.62, 1.15)
    }

    pub fn planet_reserve(&self) -> i32 {
        ((64.0 * self.planet_scale()).round() as i32).clamp(40, 74)
    }

    pub fn apply_cosmic_night(&mut self) {
        self.surface = [0x1B, 0x1F, 0x2C];
        self.header_surface = [0x26, 0x2D, 0x45];
        self.header_end = self.surface;
        self.header_card = [0x23, 0x29, 0x3B];
        self.header_wave = self.header_card;
        self.border = [0x36, 0x3D, 0x55];
        self.separator = [0x2D, 0x33, 0x48];
        self.text = [0xF2, 0xE9, 0xDA];
        self.muted_text = [0x8A, 0x92, 0xA8];
        self.preedit_text = [0xCB, 0xBF, 0xAA];
        self.selected_start = [0xF7, 0xE0, 0xA6];
        self.selected_end = [0xEF, 0xD0, 0x8A];
        self.selected_text = [0x2A, 0x20, 0x18];
        self.decoration_color = self.text;
        self.planet = [0x86, 0xC9, 0xDF];
        self.planet_shadow = [0x4A, 0x8D, 0xB0];
    }

    fn load(manifest_path: &Path) -> Result<Self, Box<dyn Error>> {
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
        let document: SkinDocument = serde_json::from_slice(&std::fs::read(skin_path)?)?;
        document.into_skin(manifest.generation_id)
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
            selected_start: parse_color(&self.colors.selected_start)?,
            selected_end: parse_color(&self.colors.selected_end)?,
            selected_text: parse_color(&self.colors.selected_text)?,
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
        for (skin_id, expected_corner, expected_surface_light, expected_surface_dark) in [
            (ime_preferences::SKIN_COSMIC, WindowCorner::Round, [0xFF, 0xF9, 0xEF], [0x1B, 0x1F, 0x2C]),
            (ime_preferences::SKIN_PLAIN, WindowCorner::Round, [0xFF, 0xFF, 0xFF], [0x26, 0x26, 0x26]),
            (ime_preferences::SKIN_FROST, WindowCorner::RoundSmall, [0xF6, 0xF9, 0xFD], [0x12, 0x1A, 0x28]),
            (ime_preferences::SKIN_INK, WindowCorner::Square, [0xF5, 0xF4, 0xF0], [0x1A, 0x19, 0x17]),
        ] {
            let mut cfg = ime_preferences::Configuration::default();
            cfg.preferences.appearance.skin = skin_id;
            cfg.preferences.appearance.theme = 1;
            let light = CandidateSkinSpec::resolve_from_base(&CandidateSkinSpec::default(), Some(&cfg), false);
            assert_eq!(light.window_corner, expected_corner);
            assert_eq!(light.surface, expected_surface_light);

            cfg.preferences.appearance.theme = 2;
            let dark = CandidateSkinSpec::resolve_from_base(&CandidateSkinSpec::default(), Some(&cfg), false);
            assert_eq!(dark.window_corner, expected_corner);
            assert_eq!(dark.surface, expected_surface_dark);
        }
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
