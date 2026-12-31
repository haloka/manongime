//! Typed user preferences shared by the host, native settings window, and TIP.
//! File refresh happens on the IPC worker, never inside a key callback.
#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime};

pub mod skins;
pub use skins::{SKIN_COSMIC, SKIN_FROST, SKIN_INK, SKIN_NAMES, SKIN_PLAIN, SKINS};

pub const MAX_CONFIG_BYTES: u64 = 1024 * 1024;
pub const MAX_PHRASES: usize = 1000;
pub const UI_SCALE_MIN: u8 = 75;
pub const UI_SCALE_MAX: u8 = 200;
pub const HIGH_DPI_THRESHOLD: u32 = 144;
pub const DEFAULT_FONT_FAMILY: &str = "LXGW WenKai";
pub const SOURCE_HAN_SANS_FONT_FAMILY: &str = "Source Han Sans SC";
pub const LEGACY_DEFAULT_FONT_FAMILY: &str = "Microsoft YaHei UI";
pub const MACOS_FALLBACK_FONT_FAMILY: &str = "PingFang SC";
pub const CURRENT_FONT_GENERATION: u8 = 1;
pub const CURRENT_LAYOUT_GENERATION: u8 = 1;
pub const LEGACY_DEFAULT_CANDIDATE_SIZE: u8 = 18;
pub const LEGACY_DEFAULT_PREEDIT_SIZE: u8 = 20;
pub const LEGACY_DEFAULT_HEADER_HEIGHT: u8 = 48;
pub const LEGACY_DEFAULT_ROW_HEIGHT: u8 = 38;
pub const DEFAULT_CANDIDATE_SIZE: u8 = 16;
pub const DEFAULT_PREEDIT_SIZE: u8 = 15;
pub const DEFAULT_HEADER_HEIGHT: u8 = 34;
pub const DEFAULT_ROW_HEIGHT: u8 = 34;

/// Platform-appropriate fallback CJK UI font family when `LXGW WenKai` is unavailable.
pub const fn default_fallback_font_family() -> &'static str {
    if cfg!(target_os = "macos") {
        MACOS_FALLBACK_FONT_FAMILY
    } else {
        LEGACY_DEFAULT_FONT_FAMILY
    }
}

const KNOWN_FONT_ALIAS_GROUPS: &[&[&str]] = &[
    &["LXGW WenKai", "霞鹜文楷", "霞鶩文楷"],
    &["Source Han Sans SC", "思源黑体", "Source Han Sans CN", "思源黑体 CN"],
    &["PingFang SC", "苹方-简", "蘋方-簡"],
    &["PingFang TC", "苹方-繁", "蘋方-繁"],
    &["Hiragino Sans GB", "冬青黑体简体中文"],
    &["Heiti SC", "黑体-简"],
    &["Kaiti SC", "楷体-简"],
    &["Songti SC", "宋体-简"],
    &["Microsoft YaHei UI", "Microsoft YaHei", "微软雅黑"],
    &["Microsoft JhengHei UI", "Microsoft JhengHei", "微軟正黑體", "微软正黑体"],
    &["SimSun", "宋体"],
    &["NSimSun", "新宋体"],
    &["KaiTi", "楷体"],
    &["FangSong", "仿宋"],
    &["SimHei", "黑体"],
    &["DengXian", "等线"],
    &["YouYuan", "幼圆"],
    &["LiSu", "隶书"],
    &["STXihei", "华文细黑"],
    &["STKaiti", "华文楷体"],
    &["STSong", "华文宋体"],
    &["STZhongsong", "华文中宋"],
    &["STFangsong", "华文仿宋"],
];

fn matches_font_token(candidate: &str, token: &str) -> bool {
    candidate.eq_ignore_ascii_case(token)
}

/// Returns whether a GDI-resolved typeface name matches the requested family,
/// accounting for localized CJK/UI family names reported by `GetTextFaceW`.
pub fn font_face_matches(requested: &str, actual: &str) -> bool {
    if matches_font_token(requested, actual) {
        return true;
    }
    KNOWN_FONT_ALIAS_GROUPS.iter().any(|group| {
        group.iter().any(|name| matches_font_token(requested, name))
            && group.iter().any(|name| matches_font_token(actual, name))
    })
}
static ACTIVE: AtomicBool = AtomicBool::new(false);
pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub general: General,
    pub appearance: Appearance,
    pub toolbar: Toolbar,
    pub privacy: Privacy,
    pub collaboration: Collaboration,
    pub phrases: Vec<Phrase>,
    pub app_modes: BTreeMap<String, bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct General {
    pub remember_app_mode: bool,
    /// 0 = both, 1 = left, 2 = right. The legacy shift_toggle flag enables it.
    pub shift_keys: u8,
    /// 0 = both groups, 1 = PageUp/Down only, 2 = -/= only.
    pub page_keys: u8,
    pub shift_raw: bool,
    pub correction: bool,
    pub fuzzy_initials: bool,
    pub fuzzy_finals: bool,
    /// Rank candidates with the neural language model as well (more accurate, slightly slower
    /// typing). On by default (docs/106); it only takes effect when the selected generation ships
    /// the model, and the user can turn it off.
    pub enhanced_model: bool,
    /// Show non-intrusive next-word predictions after committing a Chinese word (direct main-row
    /// digit `1`–`N` or mouse click to commit; `Space`/`Enter`/`Tab`/arrows/numpad pass through).
    pub next_word_prediction: bool,
    /// Append curated STEM symbols, Emoji, and kaomoji as companion candidates for exact pinyin matches.
    pub symbol_candidates: bool,
    /// Enter `/` slash symbol & LaTeX mode on main-keyboard `/` at idle in Chinese mode.
    pub slash_symbols: bool,
    /// Enable classical poetry, literary works, and story allusions supplement & continuations.
    pub classics_candidates: bool,
    /// Enable `Ctrl+Shift+R` idle shortcut to reopen the immediately preceding Chinese commit for reconversion.
    pub reconvert_shortcut: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredAppearance")]
pub struct Appearance {
    /// 0 = system, 1 = light, 2 = dark.
    pub theme: u8,
    /// One of `skins::SKINS` (docs/154): the look of the candidate window and the toolbar.
    pub skin: u8,
    /// 0 = vertical list (default), 1 = horizontal single-row strip.
    pub orientation: u8,
    /// Global UI scale percentage for candidate window, preedit box, and toolbar (75..=200).
    pub ui_scale: u8,
    /// Optional separate scale percentage for high-DPI monitors (>= 150%, DPI >= 144); 0 follows `ui_scale`.
    pub high_dpi_ui_scale: u8,
    pub font: String,
    pub font_generation: u8,
    pub layout_generation: u8,
    pub candidate_size: u8,
    pub preedit_size: u8,
    /// Logical preedit input header height in 96-DPI pixels (24..=64, default 34).
    pub header_height: u8,
    pub row_height: u8,
    pub page_size: u8,
    pub diagnostics: bool,
    pub annotations: bool,
    pub classics_subtitle: bool,
    /// Toolbar speed panel colours on a light and on a dark toolbar (docs/122).
    pub speed_light: SpeedPanel,
    pub speed_dark: SpeedPanel,
}

/// What a settings file may hold for `Appearance`. Files from before the skins have
/// `unified_theme` instead of `skin`: true was the plain look, false the cosmic one.
#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StoredAppearance {
    theme: u8,
    unified_theme: bool,
    skin: Option<u8>,
    orientation: u8,
    ui_scale: u8,
    #[serde(default)]
    high_dpi_ui_scale: u8,
    font: String,
    font_generation: u8,
    layout_generation: u8,
    candidate_size: u8,
    preedit_size: u8,
    header_height: u8,
    row_height: u8,
    page_size: u8,
    diagnostics: bool,
    annotations: bool,
    classics_subtitle: bool,
    speed_light: SpeedPanel,
    speed_dark: SpeedPanel,
}

impl Default for StoredAppearance {
    fn default() -> Self {
        let known = Appearance::default();
        Self {
            theme: known.theme,
            unified_theme: false,
            skin: None,
            orientation: known.orientation,
            ui_scale: known.ui_scale,
            high_dpi_ui_scale: known.high_dpi_ui_scale,
            font: known.font,
            font_generation: 0,
            layout_generation: 0,
            candidate_size: known.candidate_size,
            preedit_size: known.preedit_size,
            header_height: known.header_height,
            row_height: known.row_height,
            page_size: known.page_size,
            diagnostics: known.diagnostics,
            annotations: known.annotations,
            classics_subtitle: known.classics_subtitle,
            speed_light: known.speed_light,
            speed_dark: known.speed_dark,
        }
    }
}

impl From<StoredAppearance> for Appearance {
    fn from(stored: StoredAppearance) -> Self {
        let font = if stored.font_generation == 0 && stored.font == LEGACY_DEFAULT_FONT_FAMILY {
            DEFAULT_FONT_FAMILY.to_owned()
        } else {
            stored.font
        };
        let migrate_layout = stored.layout_generation == 0
            && stored.candidate_size == LEGACY_DEFAULT_CANDIDATE_SIZE
            && stored.preedit_size == LEGACY_DEFAULT_PREEDIT_SIZE
            && stored.header_height == LEGACY_DEFAULT_HEADER_HEIGHT
            && stored.row_height == LEGACY_DEFAULT_ROW_HEIGHT;
        let (candidate_size, preedit_size, header_height, row_height) = if migrate_layout {
            (
                DEFAULT_CANDIDATE_SIZE,
                DEFAULT_PREEDIT_SIZE,
                DEFAULT_HEADER_HEIGHT,
                DEFAULT_ROW_HEIGHT,
            )
        } else {
            (
                stored.candidate_size,
                stored.preedit_size,
                stored.header_height,
                stored.row_height,
            )
        };
        Self {
            theme: stored.theme,
            skin: stored.skin.unwrap_or(if stored.unified_theme {
                SKIN_PLAIN
            } else {
                SKIN_COSMIC
            }),
            orientation: stored.orientation,
            ui_scale: stored.ui_scale,
            high_dpi_ui_scale: stored.high_dpi_ui_scale,
            font,
            font_generation: CURRENT_FONT_GENERATION,
            layout_generation: CURRENT_LAYOUT_GENERATION,
            candidate_size,
            preedit_size,
            header_height,
            row_height,
            page_size: stored.page_size,
            diagnostics: stored.diagnostics,
            annotations: stored.annotations,
            classics_subtitle: stored.classics_subtitle,
            speed_light: stored.speed_light,
            speed_dark: stored.speed_dark,
        }
    }
}

impl Appearance {
    /// Effective UI scale percentage for a monitor's base DPI (`96` = 100%, `144` = 150%, `192` = 200%).
    pub fn effective_ui_scale_for_dpi(&self, monitor_dpi: u32) -> u8 {
        if monitor_dpi >= HIGH_DPI_THRESHOLD && self.high_dpi_ui_scale != 0 {
            self.high_dpi_ui_scale.clamp(UI_SCALE_MIN, UI_SCALE_MAX)
        } else {
            self.ui_scale.clamp(UI_SCALE_MIN, UI_SCALE_MAX)
        }
    }

    /// Effective DPI after applying either `ui_scale` or `high_dpi_ui_scale` for the given monitor DPI.
    pub fn effective_dpi(&self, monitor_dpi: u32) -> u32 {
        let pct = u32::from(self.effective_ui_scale_for_dpi(monitor_dpi));
        ((monitor_dpi.max(1).saturating_mul(pct)).saturating_add(50) / 100).max(48)
    }

    /// Whether the dark tone applies, given what the system currently uses.
    pub const fn dark(&self, system_dark: bool) -> bool {
        match self.theme {
            1 => false,
            2 => true,
            _ => system_dark,
        }
    }

    /// Switches the skin. A speed panel still on the old skin's default style moves to the new
    /// skin's default; one the user set otherwise stays as chosen.
    pub fn set_skin(&mut self, skin: u8) {
        let old = self.skin;
        for (panel, dark) in [(&mut self.speed_light, false), (&mut self.speed_dark, true)] {
            if panel.style == default_speed_style(old, dark) {
                panel.style = default_speed_style(skin, dark);
                if panel.style < SPEED_PRESETS {
                    panel.base = panel.style;
                }
            }
        }
        self.skin = skin;
    }
}

/// The speed panel a skin starts with: the two new skins follow their own colours, the existing
/// two keep the tinted panel on a light toolbar and the black LED sign on a dark one.
pub const fn default_speed_style(skin: u8, dark: bool) -> u8 {
    match (skin, dark) {
        (SKIN_FROST | SKIN_INK, _) => SPEED_STYLE_SKIN,
        (_, false) => 0,
        (_, true) => 3,
    }
}

/// The toolbar speed panel's look for one toolbar theme (docs/122).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpeedPanel {
    /// A preset (`SPEED_PRESETS`), `SPEED_STYLE_CUSTOM` for the user's own colours,
    /// `SPEED_STYLE_SKIN` for the skin's colours or `SPEED_STYLE_MATRIX` for the dot matrix.
    pub style: u8,
    /// The preset a custom style keeps its shading from: whether the panel takes the tier colour,
    /// how faint unlit segments are.
    pub base: u8,
    /// Custom colours as `#RRGGBB`: five speed tiers, slowest first, then panel and border. Empty
    /// until the user first picks 自定义.
    pub colors: Vec<String>,
}

/// 色调底板, 灰色面板, 细框, 黑底霓虹.
pub const SPEED_PRESETS: u8 = 4;
pub const SPEED_STYLE_CUSTOM: u8 = SPEED_PRESETS;
/// 跟随皮肤: the readout in the colours of the skin (docs/154).
pub const SPEED_STYLE_SKIN: u8 = 5;
/// 点阵: the number and a dot matrix of the last minute, on a deep blue panel (docs/154).
pub const SPEED_STYLE_MATRIX: u8 = 6;
pub const SPEED_STYLES: u8 = 7;
pub const SPEED_COLORS: usize = 7;

impl SpeedPanel {
    pub const fn preset(style: u8) -> Self {
        Self {
            style,
            base: style,
            colors: Vec::new(),
        }
    }

    /// The custom colours when this panel uses them.
    pub fn custom_colors(&self) -> Option<[[u8; 3]; SPEED_COLORS]> {
        if self.style != SPEED_STYLE_CUSTOM || self.colors.len() != SPEED_COLORS {
            return None;
        }
        let mut colors = [[0; 3]; SPEED_COLORS];
        for (slot, text) in colors.iter_mut().zip(&self.colors) {
            *slot = parse_color(text)?;
        }
        Some(colors)
    }

    fn is_valid(&self) -> bool {
        self.style < SPEED_STYLES
            && self.base < SPEED_PRESETS
            && (self.colors.is_empty() || self.colors.len() == SPEED_COLORS)
            && (self.style != SPEED_STYLE_CUSTOM || !self.colors.is_empty())
            && self.colors.iter().all(|text| parse_color(text).is_some())
    }
}

impl Default for SpeedPanel {
    fn default() -> Self {
        Self::preset(0)
    }
}

/// `#RRGGBB`, either case.
pub fn parse_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

pub fn format_color([red, green, blue]: [u8; 3]) -> String {
    format!("#{red:02X}{green:02X}{blue:02X}")
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Toolbar {
    pub visible: bool,
    pub auto_hide: bool,
    pub remember_position: bool,
    pub collapsed: bool,
    pub position: Option<[i32; 2]>,
    #[serde(default)]
    pub position_work_area: Option<[i32; 4]>,
    #[serde(default)]
    pub position_dpi: Option<u16>,
    /// Typing-speed readout on the toolbar (docs/120). Off also stops counting and saving.
    pub speedometer: bool,
    /// Punctuation button on the toolbar (docs/121); hiding it keeps the punctuation mode.
    pub punctuation: bool,
    /// Chinese/English mode icon (中/英) on the toolbar (docs/123).
    pub mode_icon: bool,
    /// Mode name (拼音/英文) on the toolbar (docs/123).
    pub mode_text: bool,
    /// Settings (gear) button on the toolbar (docs/123); right-click still opens the same menu.
    pub settings_button: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Privacy {
    pub learning: bool,
    pub observations: bool,
    pub observation_limit_mb: u16,
    /// Opt-in local runtime diagnostic log (skin/paint/UI-routing/IPC/lifecycle). Off by default,
    /// never records user input text (SAFE-001).
    pub diagnostic_log: bool,
}

/// Phone collaboration (docs/mobile-p2p, M3 / Batch 5C).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Collaboration {
    /// Listen for paired phones over post-quantum QUIC. Off by default: the host then opens no
    /// network port and creates no device credentials.
    pub listen: bool,
    /// Opt-in E2E encrypted clipboard sync with paired phones (default `false`; automatically
    /// skips password-manager / history-excluded clipboard formats).
    pub clipboard_sync: bool,
    /// Opt-in automatic router UDP port mapping via PCP / NAT-PMP / UPnP IGD (default `false`;
    /// always cleared to `false` on configuration backup import for security).
    #[serde(default)]
    pub port_mapping: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phrase {
    pub code: String,
    pub text: String,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            general: General::default(),
            appearance: Appearance::default(),
            toolbar: Toolbar::default(),
            privacy: Privacy::default(),
            collaboration: Collaboration::default(),
            phrases: Vec::new(),
            app_modes: BTreeMap::new(),
        }
    }
}
impl Default for General {
    fn default() -> Self {
        Self {
            remember_app_mode: false,
            shift_keys: 0,
            page_keys: 0,
            shift_raw: true,
            correction: true,
            fuzzy_initials: false,
            fuzzy_finals: false,
            enhanced_model: true,
            next_word_prediction: true,
            symbol_candidates: true,
            slash_symbols: true,
            classics_candidates: true,
            reconvert_shortcut: true,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShiftSide {
    Any,
    Left,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PagingKeyKind {
    PageUpDown,
    MinusEquals,
}

impl General {
    pub const fn shift_side_allowed(&self, side: ShiftSide) -> bool {
        match self.shift_keys {
            1 => matches!(side, ShiftSide::Left),
            2 => matches!(side, ShiftSide::Right),
            _ => true,
        }
    }

    pub const fn paging_kind_allowed(&self, kind: PagingKeyKind) -> bool {
        match self.page_keys {
            1 => matches!(kind, PagingKeyKind::PageUpDown),
            2 => matches!(kind, PagingKeyKind::MinusEquals),
            _ => true,
        }
    }

    pub fn shift_allowed(&self, virtual_key: u16, scan_code: u16) -> bool {
        match self.shift_keys {
            1 => virtual_key == 0xA0 || (virtual_key == 0x10 && scan_code == 0x2A),
            2 => virtual_key == 0xA1 || (virtual_key == 0x10 && scan_code == 0x36),
            _ => matches!(virtual_key, 0x10 | 0xA0 | 0xA1),
        }
    }
    pub fn paging_key_allowed(&self, virtual_key: u16) -> bool {
        let navigation_key = matches!(virtual_key, 0x21 | 0x22);
        self.paging_kind_allowed(if navigation_key {
            PagingKeyKind::PageUpDown
        } else {
            PagingKeyKind::MinusEquals
        })
    }
}
impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: 0,
            skin: SKIN_COSMIC,
            orientation: 0,
            ui_scale: 100,
            high_dpi_ui_scale: 0,
            font: DEFAULT_FONT_FAMILY.into(),
            font_generation: CURRENT_FONT_GENERATION,
            layout_generation: CURRENT_LAYOUT_GENERATION,
            candidate_size: DEFAULT_CANDIDATE_SIZE,
            preedit_size: DEFAULT_PREEDIT_SIZE,
            header_height: DEFAULT_HEADER_HEIGHT,
            row_height: DEFAULT_ROW_HEIGHT,
            page_size: 5,
            // 日常 (daily) mode; 调试对照 adds the rerank comparison column and annotations.
            diagnostics: false,
            annotations: true,
            classics_subtitle: true,
            // The light toolbar's panel takes a wash of the tier colour; the dark one keeps the
            // black LED sign.
            speed_light: SpeedPanel::preset(0),
            speed_dark: SpeedPanel::preset(3),
        }
    }
}
impl Default for Toolbar {
    fn default() -> Self {
        Self {
            visible: true,
            auto_hide: true,
            remember_position: true,
            collapsed: false,
            position: None,
            position_work_area: None,
            position_dpi: None,
            speedometer: true,
            punctuation: true,
            mode_icon: true,
            mode_text: false,
            settings_button: false,
        }
    }
}
impl Default for Privacy {
    fn default() -> Self {
        Self {
            learning: true,
            observations: true,
            observation_limit_mb: 100,
            diagnostic_log: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Configuration {
    pub schema_version: u16,
    pub revision: u64,
    pub chinese_mode: bool,
    pub full_width_punctuation: bool,
    pub shift_toggle: bool,
    #[serde(default)]
    pub traditional: bool,
    #[serde(default)]
    pub preferences: Preferences,
}
impl Default for Configuration {
    fn default() -> Self {
        Self {
            schema_version: 1,
            revision: 1,
            chinese_mode: true,
            full_width_punctuation: true,
            shift_toggle: true,
            traditional: false,
            preferences: Preferences::default(),
        }
    }
}
pub fn is_valid_phrase_code(code: &str) -> bool {
    if code.is_empty() || code.len() > 64 {
        return false;
    }
    if code.starts_with('/') {
        return code.len() >= 2
            && code.as_bytes()[1..]
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-');
    }
    code.bytes().any(|b| b.is_ascii_lowercase())
        && code
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'\'' || b == b' ')
}

impl Configuration {
    pub fn validate(&self) -> io::Result<()> {
        let p = &self.preferences;
        if self.schema_version != 1
            || self.revision == 0
            || p.general.shift_keys > 2
            || p.general.page_keys > 2
            || p.appearance.theme > 2
            || p.appearance.skin >= SKINS
            || p.appearance.orientation > 1
            || !(UI_SCALE_MIN..=UI_SCALE_MAX).contains(&p.appearance.ui_scale)
            || !(p.appearance.high_dpi_ui_scale == 0
                || (UI_SCALE_MIN..=UI_SCALE_MAX).contains(&p.appearance.high_dpi_ui_scale))
            || p.toolbar
                .position_work_area
                .is_some_and(|[l, t, r, b]| r <= l || b <= t)
            || p.toolbar
                .position_dpi
                .is_some_and(|d| !(48..=960).contains(&d))
            || p.appearance.font.is_empty()
            || p.appearance.font.encode_utf16().count() > 128
            || p.appearance.font.chars().any(char::is_control)
            || p.appearance.font_generation != CURRENT_FONT_GENERATION
            || p.appearance.layout_generation != CURRENT_LAYOUT_GENERATION
            || !(11..=32).contains(&p.appearance.candidate_size)
            || !(11..=32).contains(&p.appearance.preedit_size)
            || !(24..=64).contains(&p.appearance.header_height)
            || !(22..=64).contains(&p.appearance.row_height)
            || !(3..=9).contains(&p.appearance.page_size)
            || !p.appearance.speed_light.is_valid()
            || !p.appearance.speed_dark.is_valid()
            || !(10..=500).contains(&p.privacy.observation_limit_mb)
            || p.phrases.len() > MAX_PHRASES
            || p.app_modes.len() > 256
        {
            return Err(invalid("设置值超出允许范围"));
        }
        for (index, phrase) in p.phrases.iter().enumerate() {
            if !is_valid_phrase_code(&phrase.code)
                || phrase.text.is_empty()
                || phrase.text.chars().count() > 64
                || phrase.text.chars().any(char::is_control)
                || p.phrases[..index]
                    .iter()
                    .any(|other| other.code == phrase.code && other.text == phrase.text)
            {
                return Err(invalid(
                    "短语输入码须为小写字母或以 / 开头的字母数字编码，文字须为1至64字，且不能重复",
                ));
            }
        }
        if p.app_modes
            .keys()
            .any(|name| name.is_empty() || name.len() > 256 || name.chars().any(char::is_control))
        {
            return Err(invalid("应用名称无效"));
        }
        Ok(())
    }

    /// Keys come from the native form definition; deserialization validates the
    /// complete candidate before the host atomically publishes it.
    pub fn changed(&self, key: &str, value: serde_json::Value) -> io::Result<Self> {
        let mut document = serde_json::to_value(self).map_err(invalid)?;
        let path: Vec<_> = key.split('.').collect();
        let mut object = &mut document;
        for segment in &path[..path.len().saturating_sub(1)] {
            object = object
                .get_mut(*segment)
                .ok_or_else(|| invalid("未知设置"))?;
        }
        let leaf = object
            .get_mut(*path.last().ok_or_else(|| invalid("未知设置"))?)
            .ok_or_else(|| invalid("未知设置"))?;
        *leaf = value;
        let candidate: Self = serde_json::from_value(document).map_err(invalid)?;
        candidate.validate()?;
        Ok(candidate)
    }

    pub fn mode_for_application(&self, app: &str) -> bool {
        if self.preferences.general.remember_app_mode {
            self.preferences
                .app_modes
                .get(app)
                .copied()
                .unwrap_or(self.chinese_mode)
        } else {
            self.chinese_mode
        }
    }
}

fn invalid(message: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_string())
}
pub fn profile_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(|root| PathBuf::from(root).join("MaNongIme/input-config.json"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .map(|root| PathBuf::from(root).join("Library/Application Support/MaNongIme/input-config.json"))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .map(|root| root.join("MaNongIme/input-config.json"))
    }
}
pub fn application_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|s| s.to_string_lossy().to_lowercase()))
            .unwrap_or_else(|| "unknown".into())
    })
}
pub fn read(path: &Path) -> io::Result<Configuration> {
    if std::fs::metadata(path)?.len() > MAX_CONFIG_BYTES {
        return Err(invalid("设置文件过大"));
    }
    let value: Configuration = serde_json::from_slice(&std::fs::read(path)?).map_err(invalid)?;
    value.validate()?;
    Ok(value)
}
/// For the TIP: a newer host may have written settings this build does not know yet. Those are
/// dropped instead of rejecting the whole file, so the known settings still apply (docs/121).
/// Imports and the host's own writes stay strict through `read`.
pub fn read_tolerant(path: &Path) -> io::Result<Configuration> {
    if std::fs::metadata(path)?.len() > MAX_CONFIG_BYTES {
        return Err(invalid("设置文件过大"));
    }
    let bytes = std::fs::read(path)?;
    let value = match serde_json::from_slice::<Configuration>(&bytes) {
        Ok(value) => value,
        Err(_) => {
            let mut document: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(invalid)?;
            let known = serde_json::to_value(Configuration::default()).map_err(invalid)?;
            drop_unknown_fields(&mut document, &known);
            serde_json::from_value(document).map_err(invalid)?
        }
    };
    value.validate()?;
    Ok(value)
}
/// Struct objects keep only the fields of the default document; an object that is empty there is
/// a free-form map (application modes) and is kept whole.
fn drop_unknown_fields(document: &mut serde_json::Value, known: &serde_json::Value) {
    if let (serde_json::Value::Object(fields), serde_json::Value::Object(known)) = (document, known)
        && !known.is_empty()
    {
        fields.retain(|name, _| known.contains_key(name));
        for (name, field) in fields.iter_mut() {
            drop_unknown_fields(field, &known[name]);
        }
    }
}
fn cache() -> &'static RwLock<Arc<Configuration>> {
    static CACHE: OnceLock<RwLock<Arc<Configuration>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(Arc::new(Configuration::default())))
}
pub fn current() -> Arc<Configuration> {
    Arc::clone(
        &cache()
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}
pub fn publish(value: Configuration) {
    *cache()
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(value);
    ACTIVE.store(true, Ordering::Release);
}
pub fn refresh_profile() {
    refresh_profile_inner(false);
}
pub fn refresh_profile_on_activation() {
    refresh_profile_inner(true);
}
fn refresh_profile_inner(force: bool) {
    static LAST: OnceLock<Mutex<(Option<Instant>, Option<SystemTime>)>> = OnceLock::new();
    let mut last = LAST
        .get_or_init(|| Mutex::new((None, None)))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !force
        && last
            .0
            .is_some_and(|time| time.elapsed() < Duration::from_millis(150))
    {
        return;
    }
    last.0 = Some(Instant::now());
    let Some(path) = profile_path() else {
        return;
    };
    let stamp = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
    if stamp.is_none() || stamp == last.1 {
        return;
    }
    if let Ok(value) = read_tolerant(&path) {
        publish(value);
        last.1 = stamp;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn collaboration_port_mapping_defaults_false_and_reads_legacy_json() {
        let def = Collaboration::default();
        assert!(!def.listen);
        assert!(!def.clipboard_sync);
        assert!(!def.port_mapping);

        let legacy: Collaboration =
            serde_json::from_str(r#"{"listen":true,"clipboard_sync":true}"#).unwrap();
        assert!(legacy.listen);
        assert!(legacy.clipboard_sync);
        assert!(!legacy.port_mapping);

        let enabled: Collaboration = serde_json::from_str(
            r#"{"listen":true,"clipboard_sync":false,"port_mapping":true}"#,
        )
        .unwrap();
        assert!(enabled.port_mapping);
    }

    #[test]
    fn shift_sides_and_paging_groups_follow_the_selected_preferences() {
        let mut general = General::default();
        general.shift_keys = 1;
        assert!(general.shift_allowed(0xA0, 0x2A));
        assert!(general.shift_allowed(0x10, 0x2A));
        assert!(!general.shift_allowed(0xA1, 0x36));
        general.shift_keys = 2;
        assert!(general.shift_allowed(0x10, 0x36));
        assert!(!general.shift_allowed(0x10, 0x2A));
        general.page_keys = 1;
        assert!(general.paging_key_allowed(0x22));
        assert!(!general.paging_key_allowed(0xBB));
        general.page_keys = 2;
        assert!(!general.paging_key_allowed(0x21));
        assert!(general.paging_key_allowed(0xBD));
    }
    #[test]
    fn old_boolean_config_migrates_without_changing_existing_choices() {
        let old = r#"{"schema_version":1,"revision":4,"chinese_mode":false,"full_width_punctuation":false,"shift_toggle":false,"traditional":true}"#;
        let config: Configuration = serde_json::from_str(old).unwrap();
        config.validate().unwrap();
        assert!(config.traditional);
        assert!(!config.chinese_mode);
        assert_eq!(config.preferences.appearance.page_size, 5);
        assert!(config.preferences.general.shift_raw);
        assert!(config.preferences.general.enhanced_model);
        let toolbar = &config.preferences.toolbar;
        assert!(
            toolbar.visible
                && toolbar.auto_hide
                && toolbar.remember_position
                && !toolbar.collapsed
                && toolbar.speedometer
                && toolbar.punctuation
                && toolbar.mode_icon
                && !toolbar.mode_text
                && !toolbar.settings_button
        );
        assert_eq!(
            config.preferences.appearance.speed_light,
            SpeedPanel::preset(0)
        );
        assert_eq!(
            config.preferences.appearance.speed_dark,
            SpeedPanel::preset(3)
        );
    }
    #[test]
    fn speed_panel_colours_are_presets_or_seven_valid_custom_colours() {
        let config = Configuration::default();
        let colors: Vec<String> = ["#0070C8", "#008858", "#b46600", "#C22480", "#D42232"]
            .into_iter()
            .chain(["#FFFFFF", "#FFFFFF"])
            .map(str::to_owned)
            .collect();
        let custom = config
            .changed(
                "preferences.appearance.speed_light",
                serde_json::json!({"style": 4, "base": 0, "colors": colors}),
            )
            .unwrap();
        let panel = &custom.preferences.appearance.speed_light;
        assert_eq!(panel.custom_colors().unwrap()[2], [0xB4, 0x66, 0x00]);
        // A preset keeps the custom colours for later but does not use them.
        let preset = custom
            .changed("preferences.appearance.speed_light.style", 1.into())
            .unwrap();
        assert_eq!(preset.preferences.appearance.speed_light.colors.len(), 7);
        assert!(
            preset
                .preferences
                .appearance
                .speed_light
                .custom_colors()
                .is_none()
        );
        for bad in [
            serde_json::json!({"style": 7}),
            serde_json::json!({"style": 0, "base": 4}),
            serde_json::json!({"style": 4, "base": 0}),
            serde_json::json!({"style": 4, "base": 0, "colors": ["#FFFFFF"]}),
            serde_json::json!({"style": 4, "base": 0, "colors": vec!["#GGGGGG"; 7]}),
        ] {
            assert!(
                config
                    .changed("preferences.appearance.speed_dark", bad.clone())
                    .is_err(),
                "{bad}"
            );
        }
        assert_eq!(format_color([0, 112, 200]), "#0070C8");
        assert_eq!(parse_color("#0070c8"), Some([0, 112, 200]));
        assert_eq!(parse_color("0070C8"), None);
    }
    #[test]
    fn skin_comes_from_the_old_unified_theme_switch_until_one_is_chosen() {
        let stored = |appearance: &str| -> Configuration {
            let text = r#"{"schema_version":1,"revision":3,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"appearance":APPEARANCE}}"#;
            serde_json::from_str(&text.replace("APPEARANCE", appearance)).unwrap()
        };
        let default_skin = Configuration::default().preferences.appearance.skin;
        assert_eq!(default_skin, SKIN_COSMIC);
        assert_eq!(stored("{}").preferences.appearance.skin, SKIN_COSMIC);
        let cosmic = stored(r#"{"theme":2,"unified_theme":false}"#);
        assert_eq!(cosmic.preferences.appearance.skin, SKIN_COSMIC);
        assert_eq!(cosmic.preferences.appearance.theme, 2);
        let plain = stored(r#"{"unified_theme":true,"page_size":7}"#);
        assert_eq!(plain.preferences.appearance.skin, SKIN_PLAIN);
        assert_eq!(plain.preferences.appearance.page_size, 7);
        plain.validate().unwrap();
        // A chosen skin wins over the old switch, and the file is written without the switch.
        let chosen = stored(r#"{"unified_theme":true,"skin":3}"#);
        assert_eq!(chosen.preferences.appearance.skin, SKIN_INK);
        let written = serde_json::to_value(&plain).unwrap();
        let appearance = &written["preferences"]["appearance"];
        assert_eq!(appearance["skin"], 1);
        assert!(appearance.get("unified_theme").is_none());
        let reread: Configuration = serde_json::from_value(written).unwrap();
        assert_eq!(reread, plain);
        // Unknown appearance fields are still rejected.
        let unknown = r#"{"schema_version":1,"revision":3,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"appearance":{"unknown":1}}}"#;
        assert!(serde_json::from_str::<Configuration>(unknown).is_err());
        let config = Configuration::default();
        assert!(
            config
                .changed("preferences.appearance.skin", 4.into())
                .is_err()
        );
        let frost = config
            .changed("preferences.appearance.skin", 2.into())
            .unwrap();
        assert_eq!(frost.preferences.appearance.skin, SKIN_FROST);
    }
    #[test]
    fn a_new_skin_brings_its_speed_panel_unless_the_user_chose_one() {
        let mut appearance = Appearance::default();
        appearance.set_skin(SKIN_FROST);
        assert_eq!(appearance.speed_light.style, SPEED_STYLE_SKIN);
        assert_eq!(appearance.speed_dark.style, SPEED_STYLE_SKIN);
        appearance.set_skin(SKIN_INK);
        assert_eq!(appearance.speed_light.style, SPEED_STYLE_SKIN);
        // Back on an existing skin the panels return to its defaults, bases included.
        appearance.set_skin(SKIN_PLAIN);
        assert_eq!(appearance.speed_light, SpeedPanel::preset(0));
        assert_eq!(appearance.speed_dark, SpeedPanel::preset(3));
        // A style the user picked stays through a skin change.
        appearance.speed_light.style = SPEED_STYLE_MATRIX;
        appearance.speed_dark = SpeedPanel::preset(1);
        appearance.set_skin(SKIN_FROST);
        assert_eq!(appearance.speed_light.style, SPEED_STYLE_MATRIX);
        assert_eq!(appearance.speed_dark, SpeedPanel::preset(1));
        let mut config = Configuration::default();
        config.preferences.appearance = appearance;
        config.validate().unwrap();
        // The theme choice wins over the system; "follow the system" takes what it reports.
        let themed = |theme: u8| Appearance {
            theme,
            ..Appearance::default()
        };
        assert!(!themed(1).dark(true));
        assert!(themed(2).dark(false));
        assert!(themed(0).dark(true) && !themed(0).dark(false));
    }
    #[test]
    fn settings_from_a_newer_host_keep_their_known_fields_but_imports_stay_strict() {
        let directory =
            std::env::temp_dir().join(format!("cnime-preferences-tolerant-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("input-config.json");
        let newer = r#"{"schema_version":1,"revision":7,"chinese_mode":false,"full_width_punctuation":true,"shift_toggle":true,"future_flag":1,"preferences":{"general":{"page_keys":2,"future_general":"x"},"toolbar":{"collapsed":true,"future_item":{"nested":true}},"app_modes":{"notepad.exe":false},"future_section":{}}}"#;
        std::fs::write(&path, newer).unwrap();
        assert!(read(&path).is_err());
        let config = read_tolerant(&path).unwrap();
        assert_eq!(config.revision, 7);
        assert!(!config.chinese_mode);
        assert_eq!(config.preferences.general.page_keys, 2);
        assert!(config.preferences.toolbar.collapsed);
        assert_eq!(
            config.preferences.app_modes.get("notepad.exe"),
            Some(&false)
        );
        // Known fields with invalid values are still rejected.
        std::fs::write(&path, newer.replace(r#""page_keys":2"#, r#""page_keys":9"#)).unwrap();
        assert!(read_tolerant(&path).is_err());
        std::fs::remove_dir_all(&directory).unwrap();
    }
    #[test]
    fn enhanced_model_is_on_by_default_and_can_be_turned_off_and_on_again() {
        let general = r#"{"schema_version":1,"revision":2,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"general":{"correction":false}}}"#;
        let config: Configuration = serde_json::from_str(general).unwrap();
        assert!(config.preferences.general.enhanced_model);
        let off = config
            .changed("preferences.general.enhanced_model", false.into())
            .unwrap();
        assert!(!off.preferences.general.enhanced_model);
        assert!(!off.preferences.general.correction);
        let on = off
            .changed("preferences.general.enhanced_model", true.into())
            .unwrap();
        assert!(on.preferences.general.enhanced_model);
        // An explicit choice in the file is kept.
        let explicit = r#"{"schema_version":1,"revision":2,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"general":{"enhanced_model":false}}}"#;
        let kept: Configuration = serde_json::from_str(explicit).unwrap();
        assert!(!kept.preferences.general.enhanced_model);
        assert!(
            config
                .changed("preferences.general.enhanced_model", 1.into())
                .is_err()
        );
    }
    #[test]
    fn phone_collaboration_is_off_by_default_and_only_the_switch_turns_it_on() {
        assert!(!Configuration::default().preferences.collaboration.listen);
        // Every file written before the switch existed reads as off.
        let old = r#"{"schema_version":1,"revision":5,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"privacy":{"learning":true}}}"#;
        let config: Configuration = serde_json::from_str(old).unwrap();
        assert!(!config.preferences.collaboration.listen);
        let on = config
            .changed("preferences.collaboration.listen", true.into())
            .unwrap();
        assert!(on.preferences.collaboration.listen);
        let off = on
            .changed("preferences.collaboration.listen", false.into())
            .unwrap();
        assert!(!off.preferences.collaboration.listen);
        assert!(
            config
                .changed("preferences.collaboration.listen", "on".into())
                .is_err()
        );
    }
    #[test]
    fn daily_display_mode_is_the_default_and_debug_view_stays_selectable() {
        let config = Configuration::default();
        assert!(!config.preferences.appearance.diagnostics);
        let debug = config
            .changed("preferences.appearance.diagnostics", true.into())
            .unwrap();
        assert!(debug.preferences.appearance.diagnostics);
    }
    #[test]
    fn runtime_diagnostic_log_defaults_off_and_toggles_cleanly() {
        let config = Configuration::default();
        assert!(!config.preferences.privacy.diagnostic_log);
        let enabled = config
            .changed("preferences.privacy.diagnostic_log", true.into())
            .unwrap();
        assert!(enabled.preferences.privacy.diagnostic_log);
        let disabled = enabled
            .changed("preferences.privacy.diagnostic_log", false.into())
            .unwrap();
        assert!(!disabled.preferences.privacy.diagnostic_log);
        assert!(
            config
                .changed("preferences.privacy.diagnostic_log", "yes".into())
                .is_err()
        );
        // Legacy configs without `diagnostic_log` deserialize with it off.
        let legacy: Configuration = serde_json::from_str(
            r#"{"schema_version":1,"revision":2,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"privacy":{"learning":true,"observations":true,"observation_limit_mb":100}}}"#,
        )
        .unwrap();
        assert!(!legacy.preferences.privacy.diagnostic_log);
    }
    #[test]
    fn configuration_rejects_invalid_edits_before_publication() {
        let config = Configuration::default();
        assert!(
            config
                .changed("preferences.appearance.page_size", 2.into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.appearance.candidate_size", 255.into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.appearance.orientation", 2.into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.appearance.ui_scale", 70.into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.appearance.ui_scale", 150.into())
                .is_ok()
        );
        assert!(
            config
                .changed("preferences.appearance.ui_scale", 205.into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.appearance.high_dpi_ui_scale", 0.into())
                .is_ok()
        );
        assert!(
            config
                .changed("preferences.appearance.high_dpi_ui_scale", 50.into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.appearance.high_dpi_ui_scale", 205.into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.toolbar.position_dpi", 40.into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.toolbar.position_work_area", [100, 100, 50, 200].into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.appearance.header_height", 20.into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.appearance.row_height", 20.into())
                .is_err()
        );
        assert!(config.changed("missing", true.into()).is_err());
        assert_eq!(
            config
                .changed("preferences.appearance.page_size", 9.into())
                .unwrap()
                .preferences
                .appearance
                .page_size,
            9
        );
    }

    #[test]
    fn legacy_configs_default_new_layout_and_compact_laptop_values_round_trip() {
        let legacy = r#"{"schema_version":1,"revision":3,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"appearance":{"theme":1,"candidate_size":16}}}"#;
        let loaded: Configuration = serde_json::from_str(legacy).unwrap();
        loaded.validate().unwrap();
        assert_eq!(loaded.preferences.appearance.orientation, 0);
        assert_eq!(loaded.preferences.appearance.ui_scale, 100);
        assert_eq!(loaded.preferences.appearance.header_height, DEFAULT_HEADER_HEIGHT);

        let compact = loaded
            .changed("preferences.appearance.orientation", 1.into())
            .unwrap()
            .changed("preferences.appearance.ui_scale", 85.into())
            .unwrap()
            .changed("preferences.appearance.header_height", 28.into())
            .unwrap()
            .changed("preferences.appearance.candidate_size", 11.into())
            .unwrap()
            .changed("preferences.appearance.preedit_size", 11.into())
            .unwrap()
            .changed("preferences.appearance.row_height", 24.into())
            .unwrap()
            .changed("preferences.appearance.page_size", 6.into())
            .unwrap();
        compact.validate().unwrap();
        let json = serde_json::to_value(&compact).unwrap();
        let reread: Configuration = serde_json::from_value(json).unwrap();
        assert_eq!(reread, compact);
    }

    #[test]
    fn default_font_is_lxgw_wenkai_and_legacy_default_migrates_once() {
        let default = Configuration::default();
        assert_eq!(default.preferences.appearance.font, DEFAULT_FONT_FAMILY);
        assert_eq!(
            default.preferences.appearance.font_generation,
            CURRENT_FONT_GENERATION
        );

        let legacy_default = r#"{"schema_version":1,"revision":3,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"appearance":{"font":"Microsoft YaHei UI"}}}"#;
        let migrated: Configuration = serde_json::from_str(legacy_default).unwrap();
        migrated.validate().unwrap();
        assert_eq!(migrated.preferences.appearance.font, DEFAULT_FONT_FAMILY);
        assert_eq!(
            migrated.preferences.appearance.font_generation,
            CURRENT_FONT_GENERATION
        );
        let serialized = serde_json::to_value(&migrated).unwrap();
        assert_eq!(
            serialized["preferences"]["appearance"]["font_generation"],
            CURRENT_FONT_GENERATION
        );

        let legacy_custom = r#"{"schema_version":1,"revision":3,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"appearance":{"font":"Segoe UI"}}}"#;
        let kept_custom: Configuration = serde_json::from_str(legacy_custom).unwrap();
        kept_custom.validate().unwrap();
        assert_eq!(kept_custom.preferences.appearance.font, "Segoe UI");
        assert_eq!(
            kept_custom.preferences.appearance.font_generation,
            CURRENT_FONT_GENERATION
        );

        let explicit_yahei = migrated
            .changed(
                "preferences.appearance.font",
                serde_json::json!(LEGACY_DEFAULT_FONT_FAMILY),
            )
            .unwrap();
        let explicit_json = serde_json::to_string(&explicit_yahei).unwrap();
        let reloaded: Configuration = serde_json::from_str(&explicit_json).unwrap();
        assert_eq!(
            reloaded.preferences.appearance.font,
            LEGACY_DEFAULT_FONT_FAMILY
        );
        assert_eq!(
            reloaded.preferences.appearance.font_generation,
            CURRENT_FONT_GENERATION
        );
    }

    #[test]
    fn default_layout_is_compact_and_legacy_default_migrates_once() {
        let default = Configuration::default();
        assert_eq!(
            default.preferences.appearance.layout_generation,
            CURRENT_LAYOUT_GENERATION
        );
        assert_eq!(
            (
                default.preferences.appearance.header_height,
                default.preferences.appearance.row_height,
                default.preferences.appearance.preedit_size,
                default.preferences.appearance.candidate_size,
            ),
            (
                DEFAULT_HEADER_HEIGHT,
                DEFAULT_ROW_HEIGHT,
                DEFAULT_PREEDIT_SIZE,
                DEFAULT_CANDIDATE_SIZE,
            )
        );

        // Legacy config with all four old factory defaults migrates smoothly to (34, 34, 15, 16).
        let legacy_factory = r#"{"schema_version":1,"revision":3,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"appearance":{"candidate_size":18,"preedit_size":20,"header_height":48,"row_height":38}}}"#;
        let migrated: Configuration = serde_json::from_str(legacy_factory).unwrap();
        migrated.validate().unwrap();
        assert_eq!(
            migrated.preferences.appearance.layout_generation,
            CURRENT_LAYOUT_GENERATION
        );
        assert_eq!(
            (
                migrated.preferences.appearance.header_height,
                migrated.preferences.appearance.row_height,
                migrated.preferences.appearance.preedit_size,
                migrated.preferences.appearance.candidate_size,
            ),
            (34, 34, 15, 16)
        );
        let serialized = serde_json::to_value(&migrated).unwrap();
        assert_eq!(
            serialized["preferences"]["appearance"]["layout_generation"],
            CURRENT_LAYOUT_GENERATION
        );

        // Legacy config where user customized candidate_size keeps all 4 values intact.
        let legacy_large = r#"{"schema_version":1,"revision":3,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"appearance":{"candidate_size":24,"preedit_size":20,"header_height":48,"row_height":38}}}"#;
        let kept_large: Configuration = serde_json::from_str(legacy_large).unwrap();
        kept_large.validate().unwrap();
        assert_eq!(
            (
                kept_large.preferences.appearance.header_height,
                kept_large.preferences.appearance.row_height,
                kept_large.preferences.appearance.preedit_size,
                kept_large.preferences.appearance.candidate_size,
                kept_large.preferences.appearance.layout_generation,
            ),
            (48, 38, 20, 24, CURRENT_LAYOUT_GENERATION)
        );

        // Legacy config where user customized header_height keeps all 4 values intact.
        let legacy_compact = r#"{"schema_version":1,"revision":3,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"appearance":{"candidate_size":18,"preedit_size":20,"header_height":28,"row_height":38}}}"#;
        let kept_compact: Configuration = serde_json::from_str(legacy_compact).unwrap();
        kept_compact.validate().unwrap();
        assert_eq!(
            (
                kept_compact.preferences.appearance.header_height,
                kept_compact.preferences.appearance.row_height,
                kept_compact.preferences.appearance.preedit_size,
                kept_compact.preferences.appearance.candidate_size,
                kept_compact.preferences.appearance.layout_generation,
            ),
            (28, 38, 20, 18, CURRENT_LAYOUT_GENERATION)
        );

        // Once migrated (layout_generation == 1), choosing (48, 38, 20, 18) again is never overwritten.
        let restored_legacy = migrated
            .changed("preferences.appearance.header_height", 48.into())
            .unwrap()
            .changed("preferences.appearance.row_height", 38.into())
            .unwrap()
            .changed("preferences.appearance.preedit_size", 20.into())
            .unwrap()
            .changed("preferences.appearance.candidate_size", 18.into())
            .unwrap();
        let json = serde_json::to_string(&restored_legacy).unwrap();
        let reloaded: Configuration = serde_json::from_str(&json).unwrap();
        reloaded.validate().unwrap();
        assert_eq!(
            (
                reloaded.preferences.appearance.header_height,
                reloaded.preferences.appearance.row_height,
                reloaded.preferences.appearance.preedit_size,
                reloaded.preferences.appearance.candidate_size,
                reloaded.preferences.appearance.layout_generation,
            ),
            (48, 38, 20, 18, CURRENT_LAYOUT_GENERATION)
        );

        // validate() rejects stale layout_generation.
        let mut stale = Configuration::default();
        stale.preferences.appearance.layout_generation = 0;
        assert!(stale.validate().is_err());
    }

    #[test]
    fn font_face_matches_covers_localized_cjk_aliases() {
        assert!(font_face_matches("LXGW WenKai", "霞鹜文楷"));
        assert!(font_face_matches("Source Han Sans SC", "思源黑体"));
        assert!(font_face_matches("Microsoft YaHei UI", "微软雅黑"));
        assert!(font_face_matches("Microsoft JhengHei UI", "微軟正黑體"));
        assert!(font_face_matches("SimSun", "宋体"));
        assert!(font_face_matches("KaiTi", "楷体"));
        assert!(font_face_matches("SimHei", "黑体"));
        assert!(font_face_matches("PingFang SC", "苹方-简"));
        assert!(font_face_matches("Hiragino Sans GB", "冬青黑体简体中文"));
        assert!(!font_face_matches("SimSun", "SimHei"));
    }

    #[test]
    fn platform_neutral_key_enums_and_long_font_names_validate() {
        let mut general = General::default();
        general.shift_keys = 1;
        assert!(general.shift_side_allowed(ShiftSide::Left));
        assert!(!general.shift_side_allowed(ShiftSide::Right));
        general.page_keys = 2;
        assert!(general.paging_kind_allowed(PagingKeyKind::MinusEquals));
        assert!(!general.paging_kind_allowed(PagingKeyKind::PageUpDown));

        let config = Configuration::default()
            .changed(
                "preferences.appearance.font",
                serde_json::json!("Long PostScript Font Family Name Beyond 31 Chars"),
            )
            .unwrap();
        assert_eq!(
            config.preferences.appearance.font,
            "Long PostScript Font Family Name Beyond 31 Chars"
        );
    }

    #[test]
    fn high_dpi_ui_scale_splits_standard_and_high_dpi_monitors() {
        let mut app = Appearance::default();
        assert_eq!(app.high_dpi_ui_scale, 0);
        assert_eq!(app.effective_ui_scale_for_dpi(96), 100);
        assert_eq!(app.effective_ui_scale_for_dpi(192), 100);
        assert_eq!(app.effective_dpi(192), 192);

        app.ui_scale = 100;
        app.high_dpi_ui_scale = 125;
        assert_eq!(app.effective_ui_scale_for_dpi(96), 100);
        assert_eq!(app.effective_ui_scale_for_dpi(120), 100);
        assert_eq!(app.effective_ui_scale_for_dpi(144), 125);
        assert_eq!(app.effective_ui_scale_for_dpi(192), 125);
        assert_eq!(app.effective_dpi(96), 96);
        assert_eq!(app.effective_dpi(192), 240);

        // `read_tolerant` must keep newly added optional fields such as high_dpi_ui_scale and toolbar anchor metadata.
        let directory = std::env::temp_dir().join(format!(
            "cnime-preferences-highdpi-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("input-config.json");
        let json = r#"{
            "schema_version": 1,
            "revision": 9,
            "chinese_mode": true,
            "full_width_punctuation": true,
            "shift_toggle": true,
            "preferences": {
                "appearance": { "ui_scale": 100, "high_dpi_ui_scale": 125 },
                "toolbar": { "position": [120, 240], "position_work_area": [0, 0, 2560, 1520], "position_dpi": 192 }
            }
        }"#;
        std::fs::write(&path, json).unwrap();
        let loaded = read_tolerant(&path).unwrap();
        assert_eq!(loaded.preferences.appearance.high_dpi_ui_scale, 125);
        assert_eq!(
            loaded.preferences.toolbar.position_work_area,
            Some([0, 0, 2560, 1520])
        );
        assert_eq!(loaded.preferences.toolbar.position_dpi, Some(192));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn symbol_settings_default_true_and_slash_phrases_validate() {
        let legacy = r#"{"schema_version":1,"revision":2,"chinese_mode":true,"full_width_punctuation":true,"shift_toggle":true,"preferences":{"general":{"correction":true}}}"#;
        let parsed: Configuration = serde_json::from_str(legacy).unwrap();
        parsed.validate().unwrap();
        assert!(parsed.preferences.general.symbol_candidates);
        assert!(parsed.preferences.general.slash_symbols);
        assert!(parsed.preferences.general.classics_candidates);
        assert!(parsed.preferences.general.reconvert_shortcut);
        assert!(parsed.preferences.appearance.classics_subtitle);

        let toggled = parsed
            .changed("preferences.general.symbol_candidates", false.into())
            .unwrap()
            .changed("preferences.general.slash_symbols", false.into())
            .unwrap()
            .changed("preferences.general.classics_candidates", false.into())
            .unwrap()
            .changed("preferences.general.reconvert_shortcut", false.into())
            .unwrap()
            .changed("preferences.appearance.classics_subtitle", false.into())
            .unwrap();
        assert!(!toggled.preferences.general.symbol_candidates);
        assert!(!toggled.preferences.general.slash_symbols);
        assert!(!toggled.preferences.general.classics_candidates);
        assert!(!toggled.preferences.general.reconvert_shortcut);
        assert!(!toggled.preferences.appearance.classics_subtitle);

        assert!(is_valid_phrase_code("cnpm"));
        assert!(is_valid_phrase_code("xi'an"));
        assert!(is_valid_phrase_code("/myeq"));
        assert!(is_valid_phrase_code("/My_Eq-2"));
        assert!(!is_valid_phrase_code("/"));
        assert!(!is_valid_phrase_code("/bad code"));
        assert!(!is_valid_phrase_code("BAD"));

        let mut with_slash = Configuration::default();
        with_slash.preferences.phrases.push(Phrase {
            code: "/myeq".to_owned(),
            text: "E=mc²".to_owned(),
        });
        with_slash.validate().unwrap();
    }
}
