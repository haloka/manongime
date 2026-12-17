use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Component, Path, PathBuf};

use ime_ipc_protocol::PROTOCOL_MINOR;
use ime_preferences_windows::skins::{self, WindowCorner};
use serde::Deserialize;
use windows::Win32::Foundation::COLORREF;
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
    BCryptCloseAlgorithmProvider, BCryptHash, BCryptOpenAlgorithmProvider,
};

const ENGINE_CURRENT_SCHEMA: &str = "cnime-engine-current-v1";
const SKIN_SCHEMA: &str = "cnime-candidate-skin-v2";
const SKIN_FILE: &str = "candidate-skin.json";
const MAX_SKIN_BYTES: u64 = 32 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DecorationPreset {
    None,
    Cosmic,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CandidateSkin {
    generation_id: String,
    pub(crate) width: i32,
    pub(crate) max_width: i32,
    pub(crate) row_height: i32,
    pub(crate) padding: i32,
    pub(crate) gap: i32,
    pub(crate) header_height: i32,
    pub(crate) corner_radius: i32,
    /// How the window manager rounds the window; `corner_radius` is the matching region radius
    /// where it cannot.
    pub(crate) window_corner: WindowCorner,
    pub(crate) selection_radius: i32,
    /// Distance of the selected row's highlight from the left and right window edges.
    pub(crate) selection_inset: i32,
    pub(crate) border_width: i32,
    pub(crate) separator_width: i32,
    pub(crate) font_family: String,
    pub(crate) candidate_font_size: i32,
    pub(crate) annotation_font_size: i32,
    pub(crate) preedit_font_size: i32,
    pub(crate) preview_font_size: i32,
    pub(crate) surface: COLORREF,
    pub(crate) header_surface: COLORREF,
    pub(crate) header_end: COLORREF,
    pub(crate) header_card: COLORREF,
    pub(crate) header_wave: COLORREF,
    pub(crate) border: COLORREF,
    /// The hairline under the header.
    pub(crate) separator: COLORREF,
    /// Hairlines between rows, drawn when `show_separators` is set.
    pub(crate) row_separator: COLORREF,
    /// A one-pixel highlight under the top border.
    pub(crate) gloss: Option<COLORREF>,
    pub(crate) text: COLORREF,
    pub(crate) muted_text: COLORREF,
    pub(crate) preedit_text: COLORREF,
    pub(crate) selected_start: COLORREF,
    pub(crate) selected_end: COLORREF,
    pub(crate) selected_text: COLORREF,
    pub(crate) decoration_color: COLORREF,
    pub(crate) planet: COLORREF,
    pub(crate) planet_shadow: COLORREF,
    pub(crate) planet_ring: COLORREF,
    pub(crate) show_header: bool,
    pub(crate) show_diagnostics: bool,
    pub(crate) show_annotations: bool,
    pub(crate) show_classics_subtitle: bool,
    pub(crate) show_segmented_preview: bool,
    pub(crate) show_separators: bool,
    pub(crate) selection_gradient: bool,
    pub(crate) horizontal: bool,
    pub(crate) ui_scale: u8,
    pub(crate) high_dpi_ui_scale: u8,
    pub(crate) decoration: DecorationPreset,
}

impl Default for CandidateSkin {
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
            font_family: ime_preferences_windows::DEFAULT_FONT_FAMILY.to_owned(),
            candidate_font_size: 18,
            annotation_font_size: 14,
            preedit_font_size: 20,
            preview_font_size: 14,
            surface: rgb(0xFF, 0xF9, 0xEF),
            header_surface: rgb(0xFF, 0xF0, 0xCA),
            header_end: rgb(0xFF, 0xF9, 0xEF),
            header_card: rgb(0xFF, 0xFC, 0xF6),
            header_wave: rgb(0xFF, 0xF3, 0xD4),
            border: rgb(0xE9, 0xD6, 0xAF),
            separator: rgb(0xF0, 0xE1, 0xC3),
            row_separator: rgb(0xF0, 0xE1, 0xC3),
            gloss: None,
            text: rgb(0x2B, 0x21, 0x1A),
            muted_text: rgb(0x9C, 0x7B, 0x52),
            preedit_text: rgb(0x7B, 0x5F, 0x44),
            selected_start: rgb(0x3B, 0x70, 0xB2),
            selected_end: rgb(0x2F, 0x60, 0x9F),
            selected_text: rgb(0xFF, 0xFF, 0xFF),
            decoration_color: rgb(0xE3, 0xB5, 0x4A),
            planet: rgb(0x7F, 0xC4, 0xDB),
            planet_shadow: rgb(0x4D, 0x90, 0xB3),
            planet_ring: rgb(0xF1, 0xB4, 0x3C),
            show_header: true,
            // Daily mode unless the user preferences select the debug comparison view.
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

impl CandidateSkin {
    /// Loads and validates the host's base skin manifest once per asset generation.
    pub(crate) fn load_base_for_host(engine_current_path: Option<&Path>) -> Self {
        match engine_current_path {
            Some(path) => match Self::load(path) {
                Ok(skin) => {
                    crate::diag_log::log_info(
                        "skin",
                        "manifest_loaded",
                        &format!(
                            "gen={} surface={} deco={:?}",
                            skin.generation_id,
                            format_colorref(skin.surface),
                            skin.decoration
                        ),
                    );
                    skin
                }
                Err(error) => {
                    crate::diag_log::log_warn(
                        "skin",
                        "manifest_load_fallback",
                        &format!("path={} err={error}", path.display()),
                    );
                    Self::default()
                }
            },
            None => {
                crate::diag_log::log_info(
                    "skin",
                    "manifest_path_none",
                    "source=builtin-safe-default",
                );
                Self::default()
            }
        }
    }

    pub(crate) fn diag_fingerprint(&self) -> (String, u32, u32, u32, u8, bool) {
        let deco = match self.decoration {
            DecorationPreset::None => 0,
            DecorationPreset::Cosmic => 1,
        };
        (
            self.generation_id.clone(),
            self.surface.0,
            self.header_surface.0,
            self.text.0,
            deco,
            self.horizontal,
        )
    }

    pub(crate) fn diag_summary(&self) -> String {
        format!(
            "gen={} deco={:?} surface={} header={} text={} horiz={} scale={} hidpi_scale={}",
            self.generation_id,
            self.decoration,
            format_colorref(self.surface),
            format_colorref(self.header_surface),
            format_colorref(self.text),
            self.horizontal,
            self.ui_scale,
            self.high_dpi_ui_scale
        )
    }

    /// Clones a cached base skin and overlays the live user preferences without re-reading disk.
    pub(crate) fn resolve_from_base(
        base: &Self,
        config: Option<&ime_preferences_windows::Configuration>,
    ) -> Self {
        let mut skin = base.clone();
        if let Some(cfg) = config {
            skin.apply_preferences(cfg);
        } else {
            if !cfg!(test) {
                ime_preferences_windows::refresh_profile();
            }
            if ime_preferences_windows::active() {
                skin.apply_preferences(&ime_preferences_windows::current());
            }
        }
        skin
    }

    /// Resolves and validates the active generation from the Host's `--engine-current` manifest,
    /// falling back to the built-in skin if the manifest is missing or incompatible, and applies
    /// the Host's live user preferences on top.
    #[allow(dead_code)]
    pub(crate) fn resolve_for_host(
        engine_current_path: Option<&Path>,
        config: Option<&ime_preferences_windows::Configuration>,
    ) -> Self {
        let base = Self::load_base_for_host(engine_current_path);
        Self::resolve_from_base(&base, config)
    }

    pub(crate) fn apply_preferences(&mut self, config: &ime_preferences_windows::Configuration) {
        let p = &config.preferences.appearance;
        self.font_family = p.font.clone();
        self.candidate_font_size = i32::from(p.candidate_size);
        self.preedit_font_size = i32::from(p.preedit_size);
        self.header_height = i32::from(p.header_height);
        self.row_height = i32::from(p.row_height);
        self.ui_scale = p.ui_scale.clamp(
            ime_preferences_windows::UI_SCALE_MIN,
            ime_preferences_windows::UI_SCALE_MAX,
        );
        self.high_dpi_ui_scale = if p.high_dpi_ui_scale == 0 {
            0
        } else {
            p.high_dpi_ui_scale.clamp(
                ime_preferences_windows::UI_SCALE_MIN,
                ime_preferences_windows::UI_SCALE_MAX,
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
        let dark = p.dark(system_dark());
        let skin = skins::skin(p.skin);
        let Some(colors) = skin.tone(dark).candidate else {
            // The cosmic skin keeps the colours of the generation's skin file.
            if dark && self.decoration == DecorationPreset::Cosmic {
                self.apply_cosmic_night();
            }
            return;
        };
        let color = |[red, green, blue]: skins::Color| rgb(red, green, blue);
        self.decoration = DecorationPreset::None;
        self.selection_gradient = false;
        self.show_separators = colors.row_separator.is_some();
        self.surface = color(colors.surface);
        self.header_surface = color(colors.header_top);
        self.header_end = color(colors.header_bottom);
        self.header_card = self.surface;
        self.header_wave = self.surface;
        self.text = color(colors.text);
        self.muted_text = color(colors.muted);
        self.preedit_text = color(colors.preedit);
        self.border = color(colors.border);
        self.separator = color(colors.separator);
        self.row_separator = color(colors.row_separator.unwrap_or(colors.separator));
        self.gloss = colors.gloss.map(color);
        self.selected_start = color(colors.selected);
        self.selected_end = self.selected_start;
        self.selected_text = color(colors.selected_text);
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

    pub(crate) fn effective_dpi(&self, dpi: u32) -> u32 {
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

    pub(crate) fn effective_preedit_font_size(&self) -> i32 {
        if self.horizontal {
            self.preedit_font_size
                .min(self.candidate_font_size)
                .max(11)
        } else {
            self.preedit_font_size
        }
    }

    pub(crate) fn logical_header_height(&self) -> i32 {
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

    pub(crate) fn logical_row_height(&self) -> i32 {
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

    pub(crate) fn text_left(&self) -> i32 {
        if self.horizontal {
            return self.selection_inset.max(4).saturating_add(10);
        }
        if self.header_height >= 44 && self.candidate_font_size >= 16 {
            40
        } else {
            (40 * self.candidate_font_size.max(11) / 18).clamp(26, 40)
        }
    }

    pub(crate) fn planet_scale(&self) -> f32 {
        (self.logical_header_height() as f32 / 48.0).clamp(0.62, 1.15)
    }

    pub(crate) fn planet_reserve(&self) -> i32 {
        ((64.0 * self.planet_scale()).round() as i32).clamp(40, 74)
    }

    /// The cosmic skin at night: deep ink paper, cream text and a cream "moon" selection, so the
    /// brand stays recognizable when the user's apps are dark (docs/109).
    fn apply_cosmic_night(&mut self) {
        self.surface = rgb(0x1B, 0x1F, 0x2C);
        self.header_surface = rgb(0x26, 0x2D, 0x45);
        self.header_end = self.surface;
        self.header_card = rgb(0x23, 0x29, 0x3B);
        self.header_wave = self.header_card;
        self.border = rgb(0x36, 0x3D, 0x55);
        self.separator = rgb(0x2D, 0x33, 0x48);
        self.text = rgb(0xF2, 0xE9, 0xDA);
        self.muted_text = rgb(0x8A, 0x92, 0xA8);
        self.preedit_text = rgb(0xCB, 0xBF, 0xAA);
        self.selected_start = rgb(0xF7, 0xE0, 0xA6);
        self.selected_end = rgb(0xEF, 0xD0, 0x8A);
        self.selected_text = rgb(0x2A, 0x20, 0x18);
        self.decoration_color = self.text;
        self.planet = rgb(0x86, 0xC9, 0xDF);
        self.planet_shadow = rgb(0x4A, 0x8D, 0xB0);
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

    #[cfg(test)]
    pub(crate) fn generation_id(&self) -> &str {
        &self.generation_id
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
    fn into_skin(self, generation_id: String) -> Result<CandidateSkin, Box<dyn Error>> {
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
            || self.typography.family.encode_utf16().count() > 31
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
        Ok(CandidateSkin {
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
    if bytes.len() as u64 != identity.bytes || sha256(&bytes)? != identity.sha256 {
        return Err("candidate skin content identity does not match".into());
    }
    Ok(path)
}

fn sha256(bytes: &[u8]) -> Result<String, Box<dyn Error>> {
    if bytes.len() > u32::MAX as usize {
        return Err("candidate skin is too large to hash".into());
    }
    let mut algorithm = BCRYPT_ALG_HANDLE::default();
    // SAFETY: all provider handles and byte slices are live for these calls.
    let open = unsafe {
        BCryptOpenAlgorithmProvider(
            &mut algorithm,
            BCRYPT_SHA256_ALGORITHM,
            None,
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        )
    };
    if open.0 < 0 {
        return Err("cannot open the SHA-256 provider".into());
    }
    let mut digest = [0_u8; 32];
    // SAFETY: algorithm is a live SHA-256 provider and output is writable.
    let hash = unsafe { BCryptHash(algorithm, None, bytes, &mut digest) };
    // SAFETY: the successfully opened provider is closed exactly once.
    let close = unsafe { BCryptCloseAlgorithmProvider(algorithm, 0) };
    if hash.0 < 0 || close.0 < 0 {
        return Err("candidate skin SHA-256 failed".into());
    }
    Ok(digest.iter().map(|byte| format!("{byte:02X}")).collect())
}

fn is_generation_id(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
}

fn parse_color(value: &str) -> Result<COLORREF, Box<dyn Error>> {
    let [red, green, blue] = ime_preferences_windows::parse_color(value)
        .ok_or("candidate skin color must use #RRGGBB")?;
    Ok(rgb(red, green, blue))
}

fn parse_optional_color(value: Option<&str>, fallback: &str) -> Result<COLORREF, Box<dyn Error>> {
    parse_color(value.unwrap_or(fallback))
}

const fn rgb(red: u8, green: u8, blue: u8) -> COLORREF {
    COLORREF((red as u32) | ((green as u32) << 8) | ((blue as u32) << 16))
}

pub(crate) fn format_colorref(color: COLORREF) -> String {
    let r = color.0 & 0xFF;
    let g = (color.0 >> 8) & 0xFF;
    let b = (color.0 >> 16) & 0xFF;
    format!("#{r:02X}{g:02X}{b:02X}")
}

pub(crate) fn system_dark() -> bool {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let mut light = 1_u32;
    let mut bytes = 4_u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            windows::core::w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&raw mut bytes),
        )
    };
    if status != ERROR_SUCCESS && status != ERROR_FILE_NOT_FOUND {
        crate::diag_log::log_warn(
            "skin",
            "system_dark_reg_err",
            &format!("win32_error={}", status.0),
        );
    }
    light == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_skin_parser_accepts_bounds_and_converts_rgb_to_colorref() {
        let document: SkinDocument = serde_json::from_str(
            r##"{
                "schema":"cnime-candidate-skin-v2",
                "schema_version":2,
                "name":"test",
                "layout":{
                    "width":440,"max_width":720,"row_height":48,"padding":10,"gap":6,
                    "header_height":64,"corner_radius":16,"selection_radius":8,
                    "border_width":2,"separator_width":1
                },
                "typography":{
                    "family":"Microsoft YaHei UI","candidate_size":24,
                    "annotation_size":16,"preedit_size":28,"preview_size":16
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
                    "header":true,"segmented_preview":true,"separators":true,
                    "selection_gradient":true,"decoration":"cosmic"
                }
            }"##,
        )
        .expect("strict skin JSON");
        let skin = document.into_skin("A".repeat(64)).expect("valid skin");
        assert_eq!(skin.generation_id(), "A".repeat(64));
        assert_eq!(skin.surface, COLORREF(0x0033_2211));
        assert_eq!(
            (
                skin.width,
                skin.max_width,
                skin.row_height,
                skin.padding,
                skin.gap
            ),
            (440, 720, 48, 10, 6)
        );
        assert_eq!(skin.decoration, DecorationPreset::Cosmic);
        assert!(skin.show_segmented_preview);
    }

    #[test]
    fn invalid_color_and_metric_are_rejected() {
        assert!(parse_color("112233").is_err());
        assert!(parse_color("#GG2233").is_err());
        // Seven bytes that are not seven characters, and signs where digits belong.
        assert!(parse_color("#中中").is_err());
        assert!(parse_color("#+1+2+3").is_err());
        assert_eq!(parse_color("#a1B2c3").unwrap(), COLORREF(0x00C3_B2A1));
        let default = CandidateSkin::default();
        assert_eq!(default.generation_id(), "builtin-safe-default");
    }

    #[test]
    fn preferences_control_candidate_appearance_without_changing_candidates() {
        let mut skin = CandidateSkin::default();
        let mut config = ime_preferences_windows::Configuration::default();
        config.preferences.appearance.theme = 2;
        config.preferences.appearance.skin = ime_preferences_windows::SKIN_PLAIN;
        config.preferences.appearance.candidate_size = 24;
        config.preferences.appearance.diagnostics = false;
        skin.apply_preferences(&config);
        assert_eq!(skin.surface, rgb(38, 38, 38));
        assert_eq!(skin.candidate_font_size, 24);
        assert!(!skin.show_diagnostics);
        assert!(!skin.show_annotations);
        assert_eq!(skin.decoration, DecorationPreset::None);
        // The plain skin looks as the unified theme did: large corners, the neutral selection.
        assert_eq!(skin.window_corner, WindowCorner::Round);
        assert_eq!((skin.selection_radius, skin.selection_inset), (8, 6));
        assert_eq!(skin.selected_start, rgb(55, 63, 79));
        assert_eq!(skin.selected_text, rgb(242, 239, 234));
        assert_eq!(skin.border, rgb(77, 77, 76));
        assert_eq!(skin.separator, rgb(56, 56, 55));
        assert!(!skin.show_separators && skin.gloss.is_none());
        config.preferences.appearance.theme = 1;
        let mut light = CandidateSkin::default();
        light.apply_preferences(&config);
        assert_eq!(light.surface, rgb(255, 255, 255));
        assert_eq!(light.muted_text, rgb(122, 120, 116));
        assert_eq!(light.selected_start, rgb(231, 237, 247));
        assert_eq!(light.preedit_text, light.text);
    }

    #[test]
    fn the_new_skins_bring_their_own_shape_as_well_as_their_colours() {
        let skin_for = |skin: u8, theme: u8| {
            let mut config = ime_preferences_windows::Configuration::default();
            config.preferences.appearance.skin = skin;
            config.preferences.appearance.theme = theme;
            let mut candidate = CandidateSkin::default();
            candidate.apply_preferences(&config);
            candidate
        };
        let frost = skin_for(ime_preferences_windows::SKIN_FROST, 1);
        assert_eq!(frost.decoration, DecorationPreset::None);
        assert_eq!(frost.window_corner, WindowCorner::RoundSmall);
        assert_eq!(frost.corner_radius, 4);
        assert_eq!((frost.selection_radius, frost.selection_inset), (3, 4));
        assert!(frost.show_separators);
        assert_eq!(frost.row_separator, rgb(0xE3, 0xEA, 0xF4));
        assert_eq!(frost.separator, rgb(0xD2, 0xDD, 0xEC));
        assert_eq!(frost.gloss, Some(rgb(0xFF, 0xFF, 0xFF)));
        assert_eq!(frost.header_surface, rgb(0xEA, 0xF1, 0xFA));
        assert_eq!(frost.header_end, frost.surface);
        assert_eq!(frost.selected_start, rgb(0x1D, 0x4F, 0xBF));
        assert!(!frost.selection_gradient);
        let frost_dark = skin_for(ime_preferences_windows::SKIN_FROST, 2);
        assert_eq!(frost_dark.surface, rgb(0x12, 0x1A, 0x28));
        assert_eq!(frost_dark.window_corner, WindowCorner::RoundSmall);

        let ink = skin_for(ime_preferences_windows::SKIN_INK, 1);
        assert_eq!(ink.window_corner, WindowCorner::Square);
        assert_eq!(ink.corner_radius, 0);
        assert_eq!((ink.selection_radius, ink.selection_inset), (1, 5));
        assert!(!ink.show_separators && ink.gloss.is_none());
        assert_eq!(ink.border, rgb(0x1D, 0x1C, 0x1A));
        assert_eq!(ink.selected_start, ink.text);
        assert_eq!(ink.selected_text, ink.surface);
        // At night the block is paper and the text on it ink.
        let ink_dark = skin_for(ime_preferences_windows::SKIN_INK, 2);
        assert_eq!(ink_dark.selected_start, rgb(0xEC, 0xE9, 0xE1));
        assert_eq!(ink_dark.selected_text, ink_dark.surface);
    }

    #[test]
    fn cosmic_skin_follows_a_dark_theme_with_the_night_palette() {
        let mut config = ime_preferences_windows::Configuration::default();
        config.preferences.appearance.theme = 2;
        let mut night = CandidateSkin::default();
        night.apply_preferences(&config);
        assert_eq!(night.decoration, DecorationPreset::Cosmic);
        assert_eq!(night.surface, rgb(0x1B, 0x1F, 0x2C));
        assert_eq!(night.selected_text, rgb(0x2A, 0x20, 0x18));
        assert_eq!(night.planet_ring, CandidateSkin::default().planet_ring);

        config.preferences.appearance.theme = 1;
        let mut day = CandidateSkin::default();
        day.apply_preferences(&config);
        assert_eq!(day.surface, CandidateSkin::default().surface);
        assert_eq!(day.selected_start, CandidateSkin::default().selected_start);
    }

    #[test]
    fn compact_laptop_preferences_unlock_smaller_header_row_and_horizontal_mode() {
        let mut config = ime_preferences_windows::Configuration::default();
        let app = &mut config.preferences.appearance;
        app.orientation = 1;
        app.ui_scale = 85;
        app.header_height = 28;
        app.preedit_size = 13;
        app.candidate_size = 13;
        app.row_height = 26;
        app.diagnostics = false;

        let mut skin = CandidateSkin::default();
        skin.apply_preferences(&config);
        assert!(skin.horizontal);
        assert_eq!(skin.ui_scale, 85);
        assert_eq!(skin.logical_header_height(), 28);
        assert_eq!(skin.logical_row_height(), 26);
        assert_eq!(skin.effective_dpi(96), 82);
        assert!(skin.width < 304);

        // Diagnostics forces vertical two-column view even when horizontal is selected.
        config.preferences.appearance.diagnostics = true;
        let mut diag = CandidateSkin::default();
        diag.apply_preferences(&config);
        assert!(!diag.horizontal);
    }

    #[test]
    fn engine_current_manifest_accepts_nextword_and_unknown_compatibility_schemas() {
        let unique = format!(
            "cnime-skin-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );
        let root = std::env::temp_dir().join(unique);
        let generation_id = "A".repeat(64);
        let version_dir = root.join("versions").join(&generation_id);
        std::fs::create_dir_all(&version_dir).expect("create temp version dir");

        let install_manifest_bytes = br#"{"schema":"test"}"#;
        let install_manifest_path = version_dir.join("install-set-manifest.json");
        std::fs::write(&install_manifest_path, install_manifest_bytes).expect("write install manifest");
        let install_manifest_sha = sha256(install_manifest_bytes).expect("sha install manifest");

        let skin_json = br##"{
            "schema":"cnime-candidate-skin-v2",
            "schema_version":2,
            "name":"manongime-cosmic-cream",
            "layout":{"width":304,"max_width":760,"row_height":38,"padding":3,"gap":6,"header_height":48,"corner_radius":12,"selection_radius":8,"border_width":0,"separator_width":1},
            "typography":{"family":"LXGW WenKai","candidate_size":18,"annotation_size":14,"preedit_size":20,"preview_size":14},
            "colors":{"surface":"#FFF9EF","header_surface":"#FFF0CA","header_card":"#FFFCF6","border":"#E9D6AF","separator":"#F0E1C3","text":"#2B211A","muted_text":"#9C7B52","preedit_text":"#7B5F44","selected_start":"#3B70B2","selected_end":"#2F609F","selected_text":"#FFFFFF","decoration":"#E3B54A"},
            "features":{"header":true,"segmented_preview":false,"separators":false,"selection_gradient":true,"decoration":"cosmic"}
        }"##;
        let skin_path = version_dir.join("candidate-skin.json");
        std::fs::write(&skin_path, skin_json).expect("write candidate-skin.json");
        let skin_sha = sha256(skin_json).expect("sha skin");

        let manifest = serde_json::json!({
            "schema": ENGINE_CURRENT_SCHEMA,
            "schema_version": 1,
            "product_id": "CNIME-M0.1-ENGINEERING",
            "generation_id": generation_id,
            "previous_generation_id": null,
            "activated_utc": "2026-12-09T03:32:40Z",
            "compatibility": {
                "windows_arch": "x86_64",
                "bridge_protocol_major": 1,
                "bridge_protocol_minor": PROTOCOL_MINOR,
                "minimum_bridge_protocol_minor": 0,
                "lexicon_schema": 2,
                "decoder_schema": 1,
                "rank_schema": 1,
                "skin_schema": 2,
                "nextword_schema": 0,
                "future_host_schema": 0
            },
            "version_directory": format!("versions/{generation_id}"),
            "install_set_manifest": {
                "path": format!("versions/{generation_id}/install-set-manifest.json"),
                "bytes": install_manifest_bytes.len(),
                "sha256": install_manifest_sha
            },
            "model_payload_id": "B".repeat(64),
            "files": {
                "candidate-skin.json": {
                    "path": format!("versions/{generation_id}/candidate-skin.json"),
                    "bytes": skin_json.len(),
                    "sha256": skin_sha
                }
            },
            "signature": "not_verified_engineering"
        });
        let manifest_path = root.join("engine-current.json");
        std::fs::write(
            &manifest_path,
            serde_json::to_vec(&manifest).expect("serialize engine-current"),
        )
        .expect("write engine-current.json");

        let loaded = CandidateSkin::load(&manifest_path).expect("load engine-current.json");
        assert_eq!(loaded.font_family, "LXGW WenKai");
        assert_eq!(loaded.width, 304);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fallback_skin_still_applies_user_preferences() {
        let mut config = ime_preferences_windows::Configuration::default();
        let app = &mut config.preferences.appearance;
        app.theme = 2;
        app.ui_scale = 85;
        app.font = "Microsoft YaHei UI".to_owned();
        app.candidate_size = 12;
        app.preedit_size = 12;
        app.header_height = 30;
        app.row_height = 24;

        let mut skin = CandidateSkin::default();
        skin.apply_preferences(&config);
        assert_eq!(skin.ui_scale, 85);
        assert_eq!(skin.candidate_font_size, 12);
        assert_eq!(skin.preedit_font_size, 12);
        assert_eq!(skin.header_height, 30);
        assert_eq!(skin.row_height, 24);
        assert_eq!(skin.font_family, "Microsoft YaHei UI");
        assert_eq!(skin.surface, rgb(0x1B, 0x1F, 0x2C));
    }

    #[test]
    fn high_dpi_ui_scale_and_large_font_expand_width_on_high_dpi_only() {
        let mut config = ime_preferences_windows::Configuration::default();
        config.preferences.appearance.ui_scale = 100;
        config.preferences.appearance.high_dpi_ui_scale = 125;
        config.preferences.appearance.candidate_size = 26;

        let mut skin = CandidateSkin::default();
        skin.apply_preferences(&config);
        assert_eq!(skin.effective_dpi(96), 96);
        assert_eq!(skin.effective_dpi(192), 240);
        assert!(skin.width > 304 && skin.width <= skin.max_width);
    }
}
