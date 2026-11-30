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
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "StoredAppearance")]
pub struct Appearance {
    /// 0 = system, 1 = light, 2 = dark.
    pub theme: u8,
    /// One of `skins::SKINS` (docs/154): the look of the candidate window and the toolbar.
    pub skin: u8,
    pub font: String,
    pub candidate_size: u8,
    pub preedit_size: u8,
    pub row_height: u8,
    pub page_size: u8,
    pub diagnostics: bool,
    pub annotations: bool,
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
    font: String,
    candidate_size: u8,
    preedit_size: u8,
    row_height: u8,
    page_size: u8,
    diagnostics: bool,
    annotations: bool,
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
            font: known.font,
            candidate_size: known.candidate_size,
            preedit_size: known.preedit_size,
            row_height: known.row_height,
            page_size: known.page_size,
            diagnostics: known.diagnostics,
            annotations: known.annotations,
            speed_light: known.speed_light,
            speed_dark: known.speed_dark,
        }
    }
}

impl From<StoredAppearance> for Appearance {
    fn from(stored: StoredAppearance) -> Self {
        Self {
            theme: stored.theme,
            skin: stored.skin.unwrap_or(if stored.unified_theme {
                SKIN_PLAIN
            } else {
                SKIN_COSMIC
            }),
            font: stored.font,
            candidate_size: stored.candidate_size,
            preedit_size: stored.preedit_size,
            row_height: stored.row_height,
            page_size: stored.page_size,
            diagnostics: stored.diagnostics,
            annotations: stored.annotations,
            speed_light: stored.speed_light,
            speed_dark: stored.speed_dark,
        }
    }
}

impl Appearance {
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
        }
    }
}
impl General {
    pub fn shift_allowed(&self, virtual_key: u16, scan_code: u16) -> bool {
        match self.shift_keys {
            1 => virtual_key == 0xA0 || (virtual_key == 0x10 && scan_code == 0x2A),
            2 => virtual_key == 0xA1 || (virtual_key == 0x10 && scan_code == 0x36),
            _ => matches!(virtual_key, 0x10 | 0xA0 | 0xA1),
        }
    }
    pub fn paging_key_allowed(&self, virtual_key: u16) -> bool {
        let navigation_key = matches!(virtual_key, 0x21 | 0x22);
        !((self.page_keys == 1 && !navigation_key) || (self.page_keys == 2 && navigation_key))
    }
}
impl Default for Appearance {
    fn default() -> Self {
        Self {
            theme: 0,
            skin: SKIN_COSMIC,
            font: "Microsoft YaHei UI".into(),
            candidate_size: 18,
            preedit_size: 20,
            row_height: 38,
            page_size: 5,
            // 日常 (daily) mode; 调试对照 adds the rerank comparison column and annotations.
            diagnostics: false,
            annotations: true,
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
            speedometer: true,
            punctuation: true,
            mode_icon: true,
            mode_text: true,
            settings_button: true,
        }
    }
}
impl Default for Privacy {
    fn default() -> Self {
        Self {
            learning: true,
            observations: true,
            observation_limit_mb: 100,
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
impl Configuration {
    pub fn validate(&self) -> io::Result<()> {
        let p = &self.preferences;
        if self.schema_version != 1
            || self.revision == 0
            || p.general.shift_keys > 2
            || p.general.page_keys > 2
            || p.appearance.theme > 2
            || p.appearance.skin >= SKINS
            || p.appearance.font.is_empty()
            || p.appearance.font.encode_utf16().count() > 31
            || p.appearance.font.chars().any(char::is_control)
            || !(12..=32).contains(&p.appearance.candidate_size)
            || !(12..=32).contains(&p.appearance.preedit_size)
            || !(28..=64).contains(&p.appearance.row_height)
            || ![5, 7, 9].contains(&p.appearance.page_size)
            || !p.appearance.speed_light.is_valid()
            || !p.appearance.speed_dark.is_valid()
            || !(10..=500).contains(&p.privacy.observation_limit_mb)
            || p.phrases.len() > MAX_PHRASES
            || p.app_modes.len() > 256
        {
            return Err(invalid("设置值超出允许范围"));
        }
        for (index, phrase) in p.phrases.iter().enumerate() {
            if phrase.code.is_empty()
                || phrase.code.len() > 64
                || !phrase.code.bytes().any(|b| b.is_ascii_lowercase())
                || !phrase
                    .code
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b'\'' || b == b' ')
                || phrase.text.is_empty()
                || phrase.text.chars().count() > 64
                || phrase.text.chars().any(char::is_control)
                || p.phrases[..index]
                    .iter()
                    .any(|other| other.code == phrase.code && other.text == phrase.text)
            {
                return Err(invalid(
                    "短语输入码须为小写字母，文字须为1至64字，且不能重复",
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
    std::env::var_os("LOCALAPPDATA")
        .map(|root| PathBuf::from(root).join("MaNongIme/input-config.json"))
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
        assert!(config.preferences.toolbar.speedometer);
        assert!(config.preferences.toolbar.punctuation);
        let toolbar = &config.preferences.toolbar;
        assert!(toolbar.mode_icon && toolbar.mode_text && toolbar.settings_button);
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
    fn daily_display_mode_is_the_default_and_debug_view_stays_selectable() {
        let config = Configuration::default();
        assert!(!config.preferences.appearance.diagnostics);
        let debug = config
            .changed("preferences.appearance.diagnostics", true.into())
            .unwrap();
        assert!(debug.preferences.appearance.diagnostics);
    }
    #[test]
    fn configuration_rejects_invalid_edits_before_publication() {
        let config = Configuration::default();
        assert!(
            config
                .changed("preferences.appearance.page_size", 6.into())
                .is_err()
        );
        assert!(
            config
                .changed("preferences.appearance.candidate_size", 255.into())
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
}
