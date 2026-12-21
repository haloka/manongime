use std::error::Error;
use std::path::Path;

use ime_preferences_windows::skins::{Color, WindowCorner};
pub(crate) use ime_ui_shared::candidate_skin::DecorationPreset;
use ime_ui_shared::candidate_skin::CandidateSkinSpec;
use windows::Win32::Foundation::COLORREF;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CandidateSkin {
    spec: CandidateSkinSpec,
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
    /// Inset vertical indicator bar color on the selected candidate row.
    pub(crate) selection_indicator: COLORREF,
    /// Independent index color on the selected candidate row.
    pub(crate) selection_index: COLORREF,
    pub(crate) selection_bar_width: i32,
    pub(crate) selection_bar_height: i32,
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
        Self::from_spec(CandidateSkinSpec::default())
    }
}

impl CandidateSkin {
    pub(crate) fn from_spec(spec: CandidateSkinSpec) -> Self {
        Self {
            width: spec.width,
            max_width: spec.max_width,
            row_height: spec.row_height,
            padding: spec.padding,
            gap: spec.gap,
            header_height: spec.header_height,
            corner_radius: spec.corner_radius,
            window_corner: spec.window_corner,
            selection_radius: spec.selection_radius,
            selection_inset: spec.selection_inset,
            border_width: spec.border_width,
            separator_width: spec.separator_width,
            font_family: spec.font_family.clone(),
            candidate_font_size: spec.candidate_font_size,
            annotation_font_size: spec.annotation_font_size,
            preedit_font_size: spec.preedit_font_size,
            preview_font_size: spec.preview_font_size,
            surface: colorref(spec.surface),
            header_surface: colorref(spec.header_surface),
            header_end: colorref(spec.header_end),
            header_card: colorref(spec.header_card),
            header_wave: colorref(spec.header_wave),
            border: colorref(spec.border),
            separator: colorref(spec.separator),
            row_separator: colorref(spec.row_separator),
            gloss: spec.gloss.map(colorref),
            text: colorref(spec.text),
            muted_text: colorref(spec.muted_text),
            preedit_text: colorref(spec.preedit_text),
            selected_start: colorref(spec.selected_start),
            selected_end: colorref(spec.selected_end),
            selected_text: colorref(spec.selected_text),
            selection_indicator: colorref(spec.selection_indicator),
            selection_index: colorref(spec.selection_index),
            selection_bar_width: spec.selection_bar_width,
            selection_bar_height: spec.selection_bar_height,
            decoration_color: colorref(spec.decoration_color),
            planet: colorref(spec.planet),
            planet_shadow: colorref(spec.planet_shadow),
            planet_ring: colorref(spec.planet_ring),
            show_header: spec.show_header,
            show_diagnostics: spec.show_diagnostics,
            show_annotations: spec.show_annotations,
            show_classics_subtitle: spec.show_classics_subtitle,
            show_segmented_preview: spec.show_segmented_preview,
            show_separators: spec.show_separators,
            selection_gradient: spec.selection_gradient,
            horizontal: spec.horizontal,
            ui_scale: spec.ui_scale,
            high_dpi_ui_scale: spec.high_dpi_ui_scale,
            decoration: spec.decoration,
            spec,
        }
    }

    pub(crate) fn load(manifest_path: &Path) -> Result<Self, Box<dyn Error>> {
        CandidateSkinSpec::load(manifest_path).map(Self::from_spec)
    }

    #[allow(dead_code)]
    pub(crate) fn from_skin_json_bytes(
        bytes: &[u8],
        generation_id: String,
    ) -> Result<Self, Box<dyn Error>> {
        CandidateSkinSpec::from_skin_json_bytes(bytes, generation_id).map(Self::from_spec)
    }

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
                            skin.generation_id(),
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
                    Self::from_spec(CandidateSkinSpec::load_base_for_host(None))
                }
            },
            None => {
                crate::diag_log::log_info(
                    "skin",
                    "manifest_path_none",
                    "source=builtin-safe-default",
                );
                Self::from_spec(CandidateSkinSpec::load_base_for_host(None))
            }
        }
    }

    pub(crate) fn generation_id(&self) -> &str {
        self.spec.generation_id()
    }

    pub(crate) fn diag_fingerprint(&self) -> (String, u32, u32, u32, u8, bool) {
        let deco = match self.decoration {
            DecorationPreset::None => 0,
            DecorationPreset::Cosmic => 1,
        };
        (
            self.generation_id().to_owned(),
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
            self.generation_id(),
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
        let mut spec = self.spec.clone();
        spec.apply_preferences(config, system_dark());
        *self = Self::from_spec(spec);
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

    /// Logical left x-offset for the preedit header text (14pt in vertical mode).
    pub(crate) fn header_text_left(&self) -> i32 {
        if self.horizontal == self.spec.horizontal
            && self.selection_inset == self.spec.selection_inset
        {
            self.spec.header_text_left()
        } else if self.horizontal {
            self.selection_inset.max(4).saturating_add(8)
        } else {
            14
        }
    }

    /// Logical left x-offset for candidate body text column (38pt in vertical mode).
    pub(crate) fn text_left(&self) -> i32 {
        if self.horizontal == self.spec.horizontal
            && self.selection_inset == self.spec.selection_inset
            && self.candidate_font_size == self.spec.candidate_font_size
        {
            return self.spec.text_left();
        }
        if self.horizontal {
            return self.selection_inset.max(4).saturating_add(8);
        }
        let ref_font = i32::from(ime_preferences_windows::DEFAULT_CANDIDATE_SIZE);
        if self.candidate_font_size >= ref_font {
            38
        } else {
            (38 * self.candidate_font_size.max(11) / ref_font).clamp(28, 38)
        }
    }

    pub(crate) fn planet_scale(&self) -> f32 {
        (self.logical_header_height() as f32 / 48.0).clamp(0.62, 1.15)
    }

    pub(crate) fn planet_reserve(&self) -> i32 {
        ((64.0 * self.planet_scale()).round() as i32).clamp(40, 74)
    }
}

const fn colorref([red, green, blue]: Color) -> COLORREF {
    rgb(red, green, blue)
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
    use ime_ipc_protocol::PROTOCOL_MINOR;
    use ime_ui_shared::candidate_skin::sha256_upper_hex;

    #[test]
    fn strict_skin_parser_accepts_bounds_and_converts_rgb_to_colorref() {
        let json = br##"{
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
            }"##;
        let skin = CandidateSkin::from_skin_json_bytes(json, "A".repeat(64)).expect("valid skin");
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
        assert!(ime_preferences_windows::parse_color("112233").is_none());
        assert!(ime_preferences_windows::parse_color("#GG2233").is_none());
        assert!(ime_preferences_windows::parse_color("#中中").is_none());
        assert!(ime_preferences_windows::parse_color("#+1+2+3").is_none());
        assert_eq!(
            colorref(ime_preferences_windows::parse_color("#a1B2c3").unwrap()),
            COLORREF(0x00C3_B2A1)
        );
        let default = CandidateSkin::default();
        assert_eq!(default.generation_id(), "builtin-safe-default");
        assert_eq!(default.header_text_left(), 14);
        assert_eq!(default.text_left(), 38);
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
        assert_eq!(skin.surface, rgb(0x1A, 0x1C, 0x21));
        assert_eq!(skin.candidate_font_size, 24);
        assert!(!skin.show_diagnostics);
        assert!(!skin.show_annotations);
        assert_eq!(skin.decoration, DecorationPreset::None);
        assert_eq!(skin.window_corner, WindowCorner::Round);
        assert_eq!(skin.corner_radius, 11);
        assert_eq!((skin.selection_radius, skin.selection_inset), (7, 6));
        assert_eq!(skin.selected_start, rgb(0x28, 0x2C, 0x36));
        assert_eq!(skin.selected_text, rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(skin.selection_indicator, rgb(0xE5, 0xE7, 0xEB));
        assert_eq!(skin.selection_index, rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(skin.border, rgb(0x2E, 0x32, 0x3B));
        assert_eq!(skin.separator, rgb(0x28, 0x2B, 0x33));
        assert!(!skin.show_separators && skin.gloss.is_none());

        config.preferences.appearance.theme = 1;
        let mut light = CandidateSkin::default();
        light.apply_preferences(&config);
        assert_eq!(light.surface, rgb(0xFF, 0xFF, 0xFF));
        assert_eq!(light.muted_text, rgb(0x71, 0x71, 0x7A));
        assert_eq!(light.selected_start, rgb(0xF1, 0xF0, 0xEC));
        assert_eq!(light.preedit_text, rgb(0x3F, 0x3F, 0x46));
        assert_eq!(light.selection_indicator, rgb(0x18, 0x18, 0x1B));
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
        assert_eq!(frost.corner_radius, 10);
        assert_eq!((frost.selection_radius, frost.selection_inset), (6, 5));
        assert!(frost.show_separators);
        assert_eq!(frost.row_separator, rgb(0xE3, 0xEC, 0xF8));
        assert_eq!(frost.separator, rgb(0xDD, 0xE8, 0xF8));
        assert_eq!(frost.gloss, Some(rgb(0xFF, 0xFF, 0xFF)));
        assert_eq!(frost.header_surface, rgb(0xEF, 0xF5, 0xFE));
        assert_eq!(frost.header_end, frost.surface);
        assert_eq!(frost.selected_start, rgb(0xE5, 0xEF, 0xFD));
        assert_eq!(frost.selection_indicator, rgb(0x1D, 0x5F, 0xD6));
        assert_eq!(frost.selection_index, rgb(0x1D, 0x5F, 0xD6));
        assert!(!frost.selection_gradient);
        let frost_dark = skin_for(ime_preferences_windows::SKIN_FROST, 2);
        assert_eq!(frost_dark.surface, rgb(0x11, 0x18, 0x27));
        assert_eq!(frost_dark.window_corner, WindowCorner::RoundSmall);
        assert_eq!(frost_dark.selection_indicator, rgb(0x60, 0xA5, 0xFA));

        let ink = skin_for(ime_preferences_windows::SKIN_INK, 1);
        assert_eq!(ink.window_corner, WindowCorner::Square);
        assert_eq!(ink.corner_radius, 4);
        assert_eq!((ink.selection_radius, ink.selection_inset), (2, 5));
        assert!(!ink.show_separators && ink.gloss.is_none());
        assert_eq!(ink.border, rgb(0x18, 0x18, 0x17));
        assert_eq!(ink.selected_start, ink.text);
        assert_eq!(ink.selected_text, ink.surface);
        assert_eq!(ink.selection_indicator, rgb(0xD4, 0x55, 0x2B));
        assert_eq!(ink.selection_index, rgb(0xF2, 0xCE, 0x86));
        let ink_dark = skin_for(ime_preferences_windows::SKIN_INK, 2);
        assert_eq!(ink_dark.selected_start, rgb(0xFA, 0xF8, 0xF4));
        assert_eq!(ink_dark.selected_text, ink_dark.surface);
        assert_eq!(ink_dark.selection_indicator, rgb(0xB9, 0x44, 0x20));
    }

    #[test]
    fn cosmic_skin_follows_a_dark_theme_with_the_night_palette() {
        let mut config = ime_preferences_windows::Configuration::default();
        config.preferences.appearance.theme = 2;
        let mut night = CandidateSkin::default();
        night.apply_preferences(&config);
        assert_eq!(night.decoration, DecorationPreset::Cosmic);
        assert_eq!(night.surface, rgb(0x18, 0x1D, 0x2B));
        assert_eq!(night.selected_start, rgb(0x26, 0x2F, 0x44));
        assert_eq!(night.selected_text, rgb(0xF8, 0xF4, 0xEB));
        assert_eq!(night.selection_indicator, rgb(0xF2, 0xCE, 0x86));
        assert_eq!(night.selection_index, rgb(0xF2, 0xCE, 0x86));
        assert_eq!(night.planet_ring, rgb(0xF2, 0xCE, 0x86));

        config.preferences.appearance.theme = 1;
        let mut day = CandidateSkin::default();
        day.apply_preferences(&config);
        assert_eq!(day.decoration, DecorationPreset::Cosmic);
        assert_eq!(day.surface, CandidateSkin::default().surface);
        assert_eq!(day.selected_start, CandidateSkin::default().selected_start);
        assert_eq!(
            day.selection_indicator,
            CandidateSkin::default().selection_indicator
        );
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
        std::fs::write(&install_manifest_path, install_manifest_bytes)
            .expect("write install manifest");
        let install_manifest_sha = sha256_upper_hex(install_manifest_bytes);

        let skin_json = br##"{
            "schema":"cnime-candidate-skin-v2",
            "schema_version":2,
            "name":"manongime-cosmic-cream",
            "layout":{"width":304,"max_width":760,"row_height":34,"padding":3,"gap":6,"header_height":34,"corner_radius":12,"selection_radius":8,"border_width":1,"separator_width":1},
            "typography":{"family":"LXGW WenKai","candidate_size":16,"annotation_size":14,"preedit_size":15,"preview_size":14},
            "colors":{"surface":"#FDFAF2","header_surface":"#FDF8EC","header_card":"#FDFAF2","border":"#E2D8C5","separator":"#EDE4D3","text":"#231D16","muted_text":"#7A6D5D","preedit_text":"#5F503F","selected_start":"#E9EFF9","selected_end":"#E9EFF9","selected_text":"#16243D","decoration":"#E3B54A"},
            "features":{"header":true,"segmented_preview":false,"separators":false,"selection_gradient":false,"decoration":"cosmic"}
        }"##;
        let skin_path = version_dir.join("candidate-skin.json");
        std::fs::write(&skin_path, skin_json).expect("write candidate-skin.json");
        let skin_sha = sha256_upper_hex(skin_json);

        let manifest = serde_json::json!({
            "schema": "cnime-engine-current-v1",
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
        assert_eq!(skin.surface, rgb(0x18, 0x1D, 0x2B));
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
