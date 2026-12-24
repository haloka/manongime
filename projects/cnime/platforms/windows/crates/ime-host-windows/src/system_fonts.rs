//! Discovers installed Chinese fonts and caches localized/GDI family aliases via DirectWrite.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use serde_json::{Value, json};
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWriteCreateFactory, IDWriteFactory, IDWriteFont,
    IDWriteFontCollection, IDWriteFontFamily, IDWriteGdiInterop, IDWriteLocalizedStrings,
};
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DT_CENTER, DT_NOPREFIX,
    DT_SINGLELINE, DT_TOP, DT_VCENTER, DeleteObject, DrawTextW, FIXED, GDI_ERROR, GGO_METRICS,
    GLYPHMETRICS, GetGlyphOutlineW, GetTextMetricsW, HDC, HFONT, HGDIOBJ, LOGFONTW, MAT2,
    OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT, TextOutW,
};
use windows::core::{BOOL, w};

const MAX_FAMILY_UTF16_LEN: usize = 31;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FontSection {
    Recommended,
    Common,
}

#[derive(Clone, Debug)]
pub(crate) struct FontChoice {
    pub(crate) label: String,
    pub(crate) canonical: String,
    #[allow(dead_code)]
    pub(crate) subtitle: String,
    pub(crate) search_terms: String,
    pub(crate) section: FontSection,
    pub(crate) installed: bool,
}

#[derive(Clone, Debug)]
struct InstalledChineseFont {
    label: String,
    canonical: String,
    subtitle: String,
    search_terms: String,
    pin_rank: u8,
    sort_tier: u8,
    core_rank: u8,
}

#[derive(Default)]
struct SystemFontCatalog {
    chinese_fonts: Vec<InstalledChineseFont>,
    alias_groups: Vec<Vec<String>>,
    installed_names_lower: HashSet<String>,
    gdi_face_by_alias: HashMap<String, String>,
}

static CATALOG: RwLock<Option<Arc<SystemFontCatalog>>> = RwLock::new(None);

fn catalog() -> Arc<SystemFontCatalog> {
    if let Ok(guard) = CATALOG.read()
        && let Some(cached) = guard.as_ref()
    {
        return Arc::clone(cached);
    }
    let loaded = Arc::new(load_system_font_catalog(false));
    if let Ok(mut guard) = CATALOG.write() {
        return Arc::clone(guard.get_or_insert_with(|| Arc::clone(&loaded)));
    }
    loaded
}

/// Refreshes the cached DirectWrite system font catalog after `WM_FONTCHANGE` or when opening
/// the settings window so newly installed fonts appear without restarting the host process.
pub(crate) fn refresh_system_fonts() {
    let refreshed = Arc::new(load_system_font_catalog(true));
    if let Ok(mut guard) = CATALOG.write() {
        *guard = Some(refreshed);
    }
}

/// Resolves a DirectWrite/config family name to its GDI `LOGFONTW.lfFaceName` when known and
/// within `LF_FACESIZE` (<= 31 UTF-16 code units), falling back to `family` itself.
pub(crate) fn resolve_gdi_face_name(family: &str) -> String {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(face) = catalog()
        .gdi_face_by_alias
        .get(&trimmed.to_ascii_lowercase())
        && is_valid_config_family(face)
    {
        return face.clone();
    }
    trimmed.to_owned()
}

/// Returns installed Chinese font choices `(display_label, json!(family_name))` for Settings.
/// Pinned recommended fonts appear first, followed by remaining installed Chinese fonts sorted
/// by core tier, localized Chinese display name, and ASCII family name. Never emits uninstalled
/// fonts or download entries unless `current_font` itself points to a missing family so the button
/// caption never renders blank.
pub(crate) fn installed_chinese_font_choices(current_font: &str) -> Vec<(String, Value)> {
    installed_chinese_font_entries(current_font)
        .into_iter()
        .map(|entry| (entry.label, json!(entry.canonical)))
        .collect()
}

/// Returns structured Chinese font entries with sectioning and search keywords for the custom
/// font picker popover.
pub(crate) fn installed_chinese_font_entries(current_font: &str) -> Vec<FontChoice> {
    let cat = catalog();
    let mut items: Vec<FontChoice> = if cat.chinese_fonts.is_empty() {
        vec![FontChoice {
            label: "微软雅黑".to_owned(),
            canonical: ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY.to_owned(),
            subtitle: ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY.to_owned(),
            search_terms: build_search_terms(
                "微软雅黑",
                ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY,
                &[],
            ),
            section: FontSection::Recommended,
            installed: true,
        }]
    } else {
        cat.chinese_fonts
            .iter()
            .map(|entry| FontChoice {
                label: entry.label.clone(),
                canonical: entry.canonical.clone(),
                subtitle: entry.subtitle.clone(),
                search_terms: entry.search_terms.clone(),
                section: if entry.pin_rank < u8::MAX {
                    FontSection::Recommended
                } else {
                    FontSection::Common
                },
                installed: true,
            })
            .collect()
    };

    let trimmed = current_font.trim();
    if !trimmed.is_empty()
        && !items
            .iter()
            .any(|entry| entry.canonical.eq_ignore_ascii_case(trimmed))
    {
        if cat
            .installed_names_lower
            .contains(&trimmed.to_ascii_lowercase())
        {
            let base = friendly_display_name(trimmed).unwrap_or(trimmed);
            let label = if items
                .iter()
                .any(|existing| existing.label.eq_ignore_ascii_case(base))
                && !base.eq_ignore_ascii_case(trimmed)
            {
                format!("{base} ({trimmed})")
            } else {
                base.to_owned()
            };
            let subtitle = if label.eq_ignore_ascii_case(trimmed) {
                String::new()
            } else {
                trimmed.to_owned()
            };
            items.push(FontChoice {
                search_terms: build_search_terms(&label, trimmed, &[]),
                label,
                canonical: trimmed.to_owned(),
                subtitle,
                section: FontSection::Common,
                installed: true,
            });
        } else {
            let base = friendly_display_name(trimmed).unwrap_or(trimmed);
            let label = format!("{base}（未安装）");
            let subtitle = if base.eq_ignore_ascii_case(trimmed) {
                String::new()
            } else {
                trimmed.to_owned()
            };
            items.insert(
                0,
                FontChoice {
                    search_terms: build_search_terms(&label, trimmed, &[]),
                    label,
                    canonical: trimmed.to_owned(),
                    subtitle,
                    section: FontSection::Recommended,
                    installed: false,
                },
            );
        }
    }

    items
}

/// Filters `entries` by whitespace-separated query tokens matching localized name, canonical
/// family name, DirectWrite aliases, or common pinyin keywords.
pub(crate) fn filter_font_entries(entries: &[FontChoice], query: &str) -> Vec<usize> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return (0..entries.len()).collect();
    }
    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(|part| part.to_lowercase())
        .collect();
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            let label_lower = entry.label.to_lowercase();
            let canonical_lower = entry.canonical.to_lowercase();
            tokens.iter().all(|tok| {
                entry.search_terms.contains(tok)
                    || label_lower.contains(tok)
                    || canonical_lower.contains(tok)
            })
        })
        .map(|(idx, _)| idx)
        .collect()
}

/// Returns whether a GDI-resolved typeface name belongs to the same font family as `requested`.
pub(crate) fn font_family_matches(requested: &str, actual: &str) -> bool {
    if ime_preferences_windows::font_face_matches(requested, actual) {
        return true;
    }
    let req = requested.trim();
    let act = actual.trim();
    if req.is_empty() || act.is_empty() {
        return false;
    }
    catalog().alias_groups.iter().any(|group| {
        group.iter().any(|name| name.eq_ignore_ascii_case(req))
            && group.iter().any(|name| name.eq_ignore_ascii_case(act))
    })
}

fn friendly_display_name(family: &str) -> Option<&'static str> {
    if family.eq_ignore_ascii_case(ime_preferences_windows::DEFAULT_FONT_FAMILY) {
        Some("霞鹜文楷")
    } else if family.eq_ignore_ascii_case(ime_preferences_windows::SOURCE_HAN_SANS_FONT_FAMILY)
        || family.eq_ignore_ascii_case("Source Han Sans CN")
    {
        Some("思源黑体")
    } else if family.eq_ignore_ascii_case(ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY)
        || family.eq_ignore_ascii_case("Microsoft YaHei")
    {
        Some("微软雅黑")
    } else if family.eq_ignore_ascii_case("Microsoft JhengHei UI")
        || family.eq_ignore_ascii_case("Microsoft JhengHei")
    {
        Some("微软正黑体")
    } else {
        None
    }
}

fn is_valid_config_family(name: &str) -> bool {
    !name.is_empty()
        && name.encode_utf16().count() <= MAX_FAMILY_UTF16_LEN
        && !name.chars().any(char::is_control)
}

fn read_localized_strings(strings: &IDWriteLocalizedStrings) -> Vec<(String, String)> {
    let count = unsafe { strings.GetCount() };
    let mut pairs = Vec::with_capacity(count as usize);
    for idx in 0..count {
        let Ok(locale_len) = (unsafe { strings.GetLocaleNameLength(idx) }) else {
            continue;
        };
        let Ok(str_len) = (unsafe { strings.GetStringLength(idx) }) else {
            continue;
        };
        let mut locale_buf = vec![0_u16; locale_len as usize + 1];
        let mut str_buf = vec![0_u16; str_len as usize + 1];
        if unsafe { strings.GetLocaleName(idx, &mut locale_buf) }.is_err()
            || unsafe { strings.GetString(idx, &mut str_buf) }.is_err()
        {
            continue;
        }
        let locale = String::from_utf16_lossy(&locale_buf[..locale_len as usize]);
        let value = String::from_utf16_lossy(&str_buf[..str_len as usize]);
        if !value.trim().is_empty() {
            pairs.push((locale.to_ascii_lowercase(), value));
        }
    }
    pairs
}

fn pick_preferred_name(pairs: &[(String, String)], preferred_locales: &[&str]) -> Option<String> {
    for target in preferred_locales {
        if let Some((_, val)) = pairs
            .iter()
            .find(|(loc, _)| loc == target || loc.starts_with(&format!("{target}-")))
        {
            return Some(val.clone());
        }
    }
    None
}

fn has_char(font: &IDWriteFont, ch: char) -> bool {
    unsafe { font.HasCharacter(ch as u32) }.is_ok_and(|exists| exists.as_bool())
}

fn supports_simplified_chinese(font: &IDWriteFont) -> bool {
    if unsafe { font.IsSymbolFont() }.as_bool() {
        return false;
    }
    const PROBES: [char; 10] = ['中', '文', '的', '字', '这', '说', '们', '输', '国', '语'];
    PROBES.iter().all(|&ch| has_char(font, ch))
}

fn supports_traditional_chinese(font: &IDWriteFont) -> bool {
    if unsafe { font.IsSymbolFont() }.as_bool() {
        return false;
    }
    const PROBES: [char; 11] = ['中', '文', '的', '字', '這', '說', '們', '輸', '國', '體', '語'];
    PROBES.iter().all(|&ch| has_char(font, ch))
}

fn has_os2_chinese_codepage(font: &IDWriteFont) -> bool {
    let Ok(face) = (unsafe { font.CreateFontFace() }) else {
        return false;
    };
    let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut size: u32 = 0;
    let mut context: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut exists = BOOL(0);
    let ok = unsafe {
        face.TryGetFontTable(
            u32::from_le_bytes(*b"OS/2"),
            &raw mut ptr,
            &raw mut size,
            &raw mut context,
            &raw mut exists,
        )
    };
    if ok.is_err() || !exists.as_bool() {
        return false;
    }
    let has_cjk_cp = if !ptr.is_null() && size >= 82 {
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size as usize) };
        let cp1 = u32::from_be_bytes([bytes[78], bytes[79], bytes[80], bytes[81]]);
        // Bit 18 = CP936 (Chinese Simplified), Bit 20 = CP950 (Chinese Traditional).
        (cp1 & ((1 << 18) | (1 << 20))) != 0
    } else {
        false
    };
    unsafe {
        face.ReleaseFontTable(context);
    }
    has_cjk_cp
}

fn has_zh_locale_name(name_pairs: &[(String, String)]) -> bool {
    name_pairs
        .iter()
        .any(|(loc, _)| loc == "zh" || loc.starts_with("zh-"))
}

fn aliases_indicate_chinese(aliases: &[String]) -> bool {
    aliases.iter().any(|alias| {
        let lower = alias.trim().to_ascii_lowercase();
        lower.ends_with(" sc")
            || lower.ends_with(" tc")
            || lower.ends_with(" hk")
            || lower.ends_with(" cn")
            || lower.ends_with(" tw")
            || lower.contains(" hans")
            || lower.contains(" hant")
            || lower.contains(" chinese")
            || lower.contains("wenkai")
            || lower.starts_with("source han")
    })
}

fn is_excluded_non_chinese_family(aliases: &[String]) -> bool {
    const EXCLUDED_PREFIXES: &[&str] = &[
        "arial unicode",
        "biz ud",
        "ms gothic",
        "ms mincho",
        "ms pgothic",
        "ms pmincho",
        "ms ui gothic",
        "ud digi kyokasho",
        "yu gothic",
        "yu mincho",
        "meiryo",
        "malgun gothic",
        "batang",
        "dotum",
        "gulim",
        "gungsuh",
        "hiragino",
        "kozuka",
        "ipaex",
        "ipagothic",
        "ipamincho",
        "ipapgothic",
        "ipapmincho",
        "takao",
        "m+ ",
    ];
    aliases.iter().any(|alias| {
        let lower = alias.trim().to_ascii_lowercase();
        if lower.is_empty() || lower.starts_with('@') {
            return true;
        }
        if EXCLUDED_PREFIXES.iter().any(|prefix| lower.starts_with(prefix)) {
            return true;
        }
        if lower.ends_with(" jp")
            || lower.ends_with(" kr")
            || lower.ends_with(" ja")
            || lower.ends_with(" ko")
            || lower.contains(" jp ")
            || lower.contains(" kr ")
            || lower.contains("japanese")
            || lower.contains("korean")
        {
            return true;
        }
        if (lower.starts_with("source han ")
            || lower.starts_with("noto ")
            || lower.starts_with("sarasa "))
            && (lower.ends_with(" j") || lower.ends_with(" k"))
        {
            return true;
        }
        lower.contains("-extb")
            || lower.contains("-extg")
            || lower.contains(" extb")
            || lower.contains(" extg")
    })
}

fn core_chinese_rank(canonical: &str, label: &str) -> Option<u8> {
    let c = canonical.trim().to_ascii_lowercase();
    let l = label.trim().to_ascii_lowercase();
    match (c.as_str(), l.as_str()) {
        ("dengxian", _) | (_, "等线") => Some(0),
        ("simhei", _) | (_, "黑体") => Some(1),
        ("kaiti", _) | (_, "楷体") => Some(2),
        ("simsun", _) | (_, "宋体") => Some(3),
        ("fangsong", _) | (_, "仿宋") => Some(4),
        ("nsimsun", _) | (_, "新宋体") => Some(5),
        ("pmingliu", _) | (_, "新細明體") | (_, "新细明体") => Some(6),
        ("mingliu", _) | (_, "細明體") | (_, "细明体") => Some(7),
        ("dfkai-sb", _) | (_, "標楷體") | (_, "标楷体") => Some(8),
        _ => None,
    }
}

fn extra_search_keywords(canonical: &str, label: &str) -> &'static str {
    let c = canonical.trim().to_ascii_lowercase();
    if c == "lxgw wenkai" || label.contains("霞鹜") {
        "xiawu wenkai 霞鹜文楷"
    } else if c.starts_with("source han sans") || label.contains("思源黑体") {
        "siyuan heiti 思源黑体"
    } else if c.starts_with("microsoft yahei") || label.contains("微软雅黑") {
        "weiruan yahei 微软雅黑"
    } else if c.starts_with("microsoft jhenghei") || label.contains("微软正黑") {
        "weiruan zhenghei zhengheiti 微软正黑体"
    } else if c == "dengxian" || label == "等线" {
        "dengxian 等线"
    } else if c == "simhei" || label == "黑体" {
        "heiti simhei 黑体"
    } else if c == "kaiti" || label == "楷体" {
        "kaiti 楷体"
    } else if c == "simsun" || label == "宋体" {
        "songti simsun 宋体"
    } else if c == "fangsong" || label == "仿宋" {
        "fangsong 仿宋"
    } else if c == "nsimsun" || label == "新宋体" {
        "xinsongti nsimsun 新宋体"
    } else if c == "youyuan" || label == "幼圆" {
        "youyuan 幼圆"
    } else if c == "lisu" || label == "隶书" {
        "lishu 隶书"
    } else if c == "pmingliu" || label.contains("細明體") || label.contains("细明体") {
        "ximingti xinxinmingti pmingliu 新细明体"
    } else if c == "mingliu" {
        "ximingti mingliu 细明体"
    } else if c == "dfkai-sb" || label.contains("標楷體") || label.contains("标楷体") {
        "biaokaiti dfkai 标楷体"
    } else if c.starts_with("st") || label.starts_with("华文") {
        "huawen 华文"
    } else {
        ""
    }
}

fn build_search_terms(label: &str, canonical: &str, aliases: &[String]) -> String {
    let mut parts = Vec::with_capacity(aliases.len() + 3);
    parts.push(label.trim().to_lowercase());
    parts.push(canonical.trim().to_lowercase());
    for alias in aliases {
        let trimmed = alias.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_lowercase());
        }
    }
    let extra = extra_search_keywords(canonical, label);
    if !extra.is_empty() {
        parts.push(extra.to_owned());
    }
    parts.join(" ")
}

fn gdi_face_name(gdi_interop: &IDWriteGdiInterop, font: &IDWriteFont) -> Option<String> {
    let mut logfont = LOGFONTW::default();
    let mut is_system = BOOL(0);
    unsafe { gdi_interop.ConvertFontToLOGFONT(font, &mut logfont, &mut is_system) }.ok()?;
    let end = logfont
        .lfFaceName
        .iter()
        .position(|&ch| ch == 0)
        .unwrap_or(logfont.lfFaceName.len());
    let name = String::from_utf16_lossy(&logfont.lfFaceName[..end]);
    (!name.trim().is_empty()).then_some(name)
}

fn push_unique_alias(aliases: &mut Vec<String>, candidate: &str) {
    let trimmed = candidate.trim();
    if !trimmed.is_empty()
        && !aliases.iter().any(|existing| existing.eq_ignore_ascii_case(trimmed))
    {
        aliases.push(trimmed.to_owned());
    }
}

fn classify_pinned_font(aliases: &[String]) -> Option<(&'static str, &'static str, u8)> {
    let has = |target: &str| aliases.iter().any(|a| a.eq_ignore_ascii_case(target));
    if has(ime_preferences_windows::DEFAULT_FONT_FAMILY) || has("霞鹜文楷") || has("霞鶩文楷") {
        return Some(("霞鹜文楷", ime_preferences_windows::DEFAULT_FONT_FAMILY, 0));
    }
    if has(ime_preferences_windows::SOURCE_HAN_SANS_FONT_FAMILY) || has("思源黑体") {
        return Some((
            "思源黑体",
            ime_preferences_windows::SOURCE_HAN_SANS_FONT_FAMILY,
            1,
        ));
    }
    if has("Source Han Sans CN") || has("思源黑体 CN") {
        return Some(("思源黑体", "Source Han Sans CN", 1));
    }
    if has(ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY) {
        return Some((
            "微软雅黑",
            ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY,
            2,
        ));
    }
    if has("Microsoft JhengHei UI") {
        return Some(("微软正黑体", "Microsoft JhengHei UI", 3));
    }
    None
}

fn should_skip_duplicate_non_ui_variant(aliases: &[String]) -> bool {
    let has = |target: &str| aliases.iter().any(|a| a.eq_ignore_ascii_case(target));
    (has("Microsoft YaHei") && !has("Microsoft YaHei UI"))
        || (has("Microsoft JhengHei") && !has("Microsoft JhengHei UI"))
}

fn load_system_font_catalog(check_for_updates: bool) -> SystemFontCatalog {
    let Ok(factory) = (unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) })
    else {
        return SystemFontCatalog::default();
    };
    let mut collection: Option<IDWriteFontCollection> = None;
    if unsafe { factory.GetSystemFontCollection(&mut collection, check_for_updates) }.is_err() {
        return SystemFontCatalog::default();
    }
    let Some(collection) = collection else {
        return SystemFontCatalog::default();
    };
    let gdi_interop = unsafe { factory.GetGdiInterop() }.ok();

    let mut catalog = SystemFontCatalog::default();
    let mut seen_canonicals = HashSet::new();
    let mut seen_source_han = false;
    let family_count = unsafe { collection.GetFontFamilyCount() };

    for idx in 0..family_count {
        let Ok(family) = (unsafe { collection.GetFontFamily(idx) }) else {
            continue;
        };
        let Some((aliases, name_pairs, gdi_face)) =
            collect_family_aliases(&family, gdi_interop.as_ref())
        else {
            continue;
        };
        for alias in &aliases {
            catalog
                .installed_names_lower
                .insert(alias.to_ascii_lowercase());
            if let Some(face) = gdi_face.as_ref()
                && is_valid_config_family(face)
            {
                catalog
                    .gdi_face_by_alias
                    .entry(alias.to_ascii_lowercase())
                    .or_insert_with(|| face.clone());
            }
        }

        let is_chinese = family_supports_chinese(&family, &aliases, &name_pairs);
        catalog.alias_groups.push(aliases.clone());
        if !is_chinese || should_skip_duplicate_non_ui_variant(&aliases) {
            continue;
        }

        let entry = if let Some((label, canonical, pin_rank)) = classify_pinned_font(&aliases) {
            if pin_rank == 1 {
                if seen_source_han {
                    continue;
                }
                seen_source_han = true;
            }
            InstalledChineseFont {
                subtitle: if label.eq_ignore_ascii_case(canonical) {
                    String::new()
                } else {
                    canonical.to_owned()
                },
                search_terms: build_search_terms(label, canonical, &aliases),
                label: label.to_owned(),
                canonical: canonical.to_owned(),
                pin_rank,
                sort_tier: 0,
                core_rank: pin_rank,
            }
        } else {
            let zh_label = pick_preferred_name(
                &name_pairs,
                &[
                    "zh-cn", "zh-hans", "zh-chs", "zh-sg", "zh", "zh-tw", "zh-hant", "zh-cht",
                    "zh-hk", "en-us",
                ],
            )
            .or_else(|| {
                name_pairs
                    .iter()
                    .find(|(loc, _)| loc.starts_with("zh"))
                    .map(|(_, v)| v.clone())
            })
            .or_else(|| name_pairs.first().map(|(_, v)| v.clone()))
            .unwrap_or_default();
            let en_name = pick_preferred_name(&name_pairs, &["en-us"])
                .or_else(|| name_pairs.first().map(|(_, v)| v.clone()))
                .unwrap_or_else(|| zh_label.clone());
            let canonical = if is_valid_config_family(&en_name) {
                en_name
            } else if is_valid_config_family(&zh_label) {
                zh_label.clone()
            } else {
                continue;
            };
            let label = if zh_label.trim().is_empty() {
                canonical.clone()
            } else {
                zh_label
            };
            let (sort_tier, core_rank) = if let Some(rank) = core_chinese_rank(&canonical, &label) {
                (1, rank)
            } else if label.chars().next().is_some_and(|ch| !ch.is_ascii()) {
                (2, u8::MAX)
            } else {
                (3, u8::MAX)
            };
            InstalledChineseFont {
                subtitle: if label.eq_ignore_ascii_case(&canonical) {
                    String::new()
                } else {
                    canonical.clone()
                },
                search_terms: build_search_terms(&label, &canonical, &aliases),
                label,
                canonical,
                pin_rank: u8::MAX,
                sort_tier,
                core_rank,
            }
        };

        if !is_valid_config_family(&entry.canonical) {
            continue;
        }
        let key = entry.canonical.to_ascii_lowercase();
        if seen_canonicals.insert(key) {
            catalog.chinese_fonts.push(entry);
        }
    }

    catalog.chinese_fonts.sort_by(|left, right| {
        left.sort_tier
            .cmp(&right.sort_tier)
            .then_with(|| left.core_rank.cmp(&right.core_rank))
            .then_with(|| {
                if left.sort_tier == 3 {
                    left.label
                        .to_ascii_lowercase()
                        .cmp(&right.label.to_ascii_lowercase())
                } else {
                    left.label.cmp(&right.label)
                }
            })
            .then_with(|| left.canonical.cmp(&right.canonical))
    });

    let mut seen_labels = HashSet::new();
    for entry in &mut catalog.chinese_fonts {
        let lower_label = entry.label.to_ascii_lowercase();
        if !seen_labels.insert(lower_label) && !entry.label.eq_ignore_ascii_case(&entry.canonical) {
            entry.label = format!("{} ({})", entry.label, entry.canonical);
            seen_labels.insert(entry.label.to_ascii_lowercase());
        }
    }

    catalog
}

fn collect_family_aliases(
    family: &IDWriteFontFamily,
    gdi_interop: Option<&IDWriteGdiInterop>,
) -> Option<(Vec<String>, Vec<(String, String)>, Option<String>)> {
    let names = unsafe { family.GetFamilyNames() }.ok()?;
    let pairs = read_localized_strings(&names);
    if pairs.is_empty() {
        return None;
    }
    let mut aliases = Vec::new();
    for (_, val) in &pairs {
        push_unique_alias(&mut aliases, val);
    }
    let gdi_face = gdi_interop.and_then(|gdi| {
        unsafe {
            family.GetFirstMatchingFont(
                DWRITE_FONT_WEIGHT_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                DWRITE_FONT_STYLE_NORMAL,
            )
        }
        .ok()
        .and_then(|font| gdi_face_name(gdi, &font))
    });
    if let Some(face) = gdi_face.as_ref() {
        push_unique_alias(&mut aliases, face);
    }
    Some((aliases, pairs, gdi_face))
}

fn family_supports_chinese(
    family: &IDWriteFontFamily,
    aliases: &[String],
    name_pairs: &[(String, String)],
) -> bool {
    if is_excluded_non_chinese_family(aliases) {
        return false;
    }
    let Ok(font) = (unsafe {
        family.GetFirstMatchingFont(
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
        )
    }) else {
        return false;
    };
    if supports_simplified_chinese(&font) {
        return true;
    }
    supports_traditional_chinese(&font)
        && (has_zh_locale_name(name_pairs)
            || has_os2_chinese_codepage(&font)
            || aliases_indicate_chinese(aliases))
}

const IDENTITY: MAT2 = MAT2 {
    eM11: FIXED { fract: 0, value: 1 },
    eM12: FIXED { fract: 0, value: 0 },
    eM21: FIXED { fract: 0, value: 0 },
    eM22: FIXED { fract: 0, value: 1 },
};

/// Measures the union vertical ink bounds `(ink_top, ink_bottom, cell_height)` of `text` inside
/// the currently selected GDI font's text cell (`y = 0` at cell top, `y = tmAscent` at baseline).
/// Returns `None` if `text` contains non-BMP characters or GDI glyph outlines are unavailable.
fn measure_ink_vertical_bounds(dc: HDC, text: &str) -> Option<(i32, i32, i32)> {
    let mut metrics = TEXTMETRICW::default();
    if !unsafe { GetTextMetricsW(dc, &raw mut metrics) }.as_bool() || metrics.tmHeight <= 0 {
        return None;
    }
    let mut ink_top = i32::MAX;
    let mut ink_bottom = i32::MIN;
    for ch in text.chars() {
        let code = u32::from(ch);
        if code > u32::from(u16::MAX) {
            return None;
        }
        let mut gm = GLYPHMETRICS::default();
        let res = unsafe {
            GetGlyphOutlineW(dc, code, GGO_METRICS, &raw mut gm, 0, None, &IDENTITY)
        };
        if res == GDI_ERROR as u32 {
            return None;
        }
        if gm.gmBlackBoxY > 0 {
            let g_top = metrics.tmAscent.saturating_sub(gm.gmptGlyphOrigin.y);
            let g_bottom = g_top.saturating_add(i32::try_from(gm.gmBlackBoxY).unwrap_or(0));
            ink_top = ink_top.min(g_top);
            ink_bottom = ink_bottom.max(g_bottom);
        }
    }
    if ink_top >= 0 && ink_bottom > ink_top {
        Some((ink_top, ink_bottom, metrics.tmHeight))
    } else {
        None
    }
}

/// Computes the `DT_TOP` target rect whose vertical ink span `[ink_top, ink_bottom)` sits centered
/// inside `rect`. Breaks odd-pixel remainders downward (`(diff + 1).div_euclid(2)`) so top-heavy
/// CJK glyphs like `中` sit on their optical visual center while even remainders land at 0.0 px.
fn optical_vertical_rect(rect: RECT, ink_top: i32, ink_bottom: i32, cell_height: i32) -> RECT {
    let box_h = rect.bottom.saturating_sub(rect.top);
    let ink_h = ink_bottom.saturating_sub(ink_top);
    let desired_ink_top = rect
        .top
        .saturating_add(box_h.saturating_sub(ink_h).saturating_add(1).div_euclid(2));
    let cell_top = desired_ink_top.saturating_sub(ink_top);
    let draw_h = cell_height.max(ink_bottom).max(box_h);
    RECT {
        left: rect.left,
        top: cell_top,
        right: rect.right,
        bottom: cell_top.saturating_add(draw_h),
    }
}

/// Draws single-line text horizontally centered inside `rect` and vertically aligned by its
/// rasterized glyph ink bounding box (`GetTextMetricsW` + `GetGlyphOutlineW`). Falls back to
/// `DT_VCENTER` if GDI glyph metrics are unavailable. Caller retains ownership of `font`.
pub(crate) fn draw_optically_centered_text(
    dc: HDC,
    text: &str,
    rect: RECT,
    color: COLORREF,
    font: HFONT,
) {
    if text.is_empty() || font.is_invalid() || rect.right <= rect.left || rect.bottom <= rect.top {
        return;
    }
    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, color);
        let (mut target, format) = match measure_ink_vertical_bounds(dc, text) {
            Some((ink_top, ink_bottom, cell_height)) => (
                optical_vertical_rect(rect, ink_top, ink_bottom, cell_height),
                DT_CENTER | DT_TOP | DT_SINGLELINE | DT_NOPREFIX,
            ),
            None => (rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX),
        };
        DrawTextW(dc, &mut utf16, &mut target, format);
        SelectObject(dc, old);
    }
}

/// Draws the toolbar's full-width `，。` pair centered in `rect` by its ink. Both glyphs occupy a
/// corner of a full em box, so laying them out by advance leaves them small, low and far apart;
/// here each is placed by its measured ink box with a fixed optical gap.
pub(crate) fn draw_fullwidth_punctuation(dc: HDC, rect: RECT, dpi: u32, color: COLORREF) {
    let px = |logical: i32| (logical * dpi.max(96) as i32 + 48) / 96;
    let font = unsafe {
        CreateFontW(
            -px(17),
            0,
            0,
            0,
            700,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Microsoft YaHei UI"),
        )
    };
    if font.is_invalid() {
        return;
    }
    unsafe {
        let old = SelectObject(dc, HGDIOBJ(font.0));
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, color);
        if let Some(origins) = fullwidth_punctuation_origins(dc, rect, px(4)) {
            for (glyph, (x, y)) in ['，', '。'].into_iter().zip(origins) {
                let _ = TextOutW(dc, x, y, &[glyph as u16]);
            }
        } else {
            let mut pair: Vec<u16> = "，。".encode_utf16().collect();
            let mut target = rect;
            DrawTextW(
                dc,
                &mut pair,
                &mut target,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
        }
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(font.0));
    }
}

/// Text-cell origins that put the ink of `，` and `。` side by side, centered in `rect` on a shared
/// baseline and `gap` pixels apart.
fn fullwidth_punctuation_origins(dc: HDC, rect: RECT, gap: i32) -> Option<[(i32, i32); 2]> {
    let mut metrics = TEXTMETRICW::default();
    if !unsafe { GetTextMetricsW(dc, &raw mut metrics) }.as_bool() {
        return None;
    }
    let ink = |glyph: char| {
        let mut gm = GLYPHMETRICS::default();
        let res = unsafe {
            GetGlyphOutlineW(
                dc,
                u32::from(glyph),
                GGO_METRICS,
                &raw mut gm,
                0,
                None,
                &IDENTITY,
            )
        };
        (res != GDI_ERROR as u32 && gm.gmBlackBoxX > 0 && gm.gmBlackBoxY > 0).then(|| {
            let top = metrics.tmAscent - gm.gmptGlyphOrigin.y;
            (
                gm.gmptGlyphOrigin.x,
                gm.gmBlackBoxX as i32,
                top,
                top + gm.gmBlackBoxY as i32,
            )
        })
    };
    let (comma_x, comma_w, comma_top, comma_bottom) = ink('，')?;
    let (stop_x, stop_w, stop_top, stop_bottom) = ink('。')?;
    let top = comma_top.min(stop_top);
    let bottom = comma_bottom.max(stop_bottom);
    let left = rect.left + (rect.right - rect.left - comma_w - gap - stop_w) / 2;
    let y = rect.top + (rect.bottom - rect.top - (bottom - top)) / 2 - top;
    Some([
        (left - comma_x, y),
        (left + comma_w + gap - stop_x, y),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_chinese_fonts_include_yahei_and_valid_names() {
        let choices =
            installed_chinese_font_choices(ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY);
        assert!(!choices.is_empty());
        assert!(
            choices.iter().any(|(_, value)| value.as_str()
                == Some(ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY)),
            "Microsoft YaHei UI should appear in installed Chinese font choices: {choices:?}"
        );
        for (_, value) in &choices {
            let family = value.as_str().expect("font value must be a string");
            assert!(is_valid_config_family(family), "invalid family {family:?}");
        }
    }

    #[test]
    fn uninstalled_current_font_keeps_visible_fallback_choice() {
        let missing = "Definitely Missing Font 99";
        let choices = installed_chinese_font_choices(missing);
        assert!(
            choices
                .iter()
                .any(|(label, value)| value.as_str() == Some(missing) && label.contains("未安装"))
        );
    }

    #[test]
    fn gdi_localized_alias_matching_handles_system_chinese_fonts() {
        assert!(font_family_matches("Microsoft YaHei UI", "微软雅黑"));
        assert!(font_family_matches("SimHei", "黑体"));
        assert!(!font_family_matches("SimSun", "SimHei"));
    }

    #[test]
    fn refresh_and_gdi_face_and_non_ui_label_disambiguation_work() {
        refresh_system_fonts();
        let face = resolve_gdi_face_name(ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY);
        assert!(is_valid_config_family(&face));

        let choices = installed_chinese_font_choices("Microsoft YaHei");
        let labels: Vec<&str> = choices.iter().map(|(label, _)| label.as_str()).collect();
        let yahei_labels = labels
            .iter()
            .filter(|label| label.starts_with("微软雅黑"))
            .count();
        assert!(yahei_labels >= 1);
        assert!(
            choices
                .iter()
                .any(|(label, val)| val.as_str() == Some("Microsoft YaHei")
                    && label.contains("Microsoft YaHei")),
            "expected disambiguated label for non-UI Microsoft YaHei: {choices:?}"
        );
    }

    #[test]
    fn non_chinese_and_extension_families_are_excluded() {
        for blocked in [
            "BIZ UDGothic",
            "MS Gothic",
            "MS PGothic",
            "Yu Gothic",
            "Meiryo",
            "Malgun Gothic",
            "Noto Sans JP",
            "Noto Serif KR",
            "Source Han Sans J",
            "Arial Unicode MS",
            "@SimSun",
            "SimSun-ExtB",
        ] {
            assert!(
                is_excluded_non_chinese_family(&[blocked.to_owned()]),
                "expected {blocked} to be excluded"
            );
        }
        for allowed in [
            "LXGW WenKai",
            "Microsoft YaHei UI",
            "SimSun",
            "Noto Sans SC",
            "Noto Sans TC",
            "Ma Shan Zheng",
        ] {
            assert!(
                !is_excluded_non_chinese_family(&[allowed.to_owned()]),
                "expected {allowed} to remain allowed"
            );
        }
    }

    #[test]
    fn live_font_entries_are_filtered_tiered_and_searchable() {
        let entries =
            installed_chinese_font_entries(ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY);
        assert!(!entries.is_empty());
        assert_eq!(entries[0].section, FontSection::Recommended);

        let mut seen_common = false;
        let mut seen_ascii_common = false;
        for entry in &entries {
            assert!(
                !is_excluded_non_chinese_family(std::slice::from_ref(&entry.canonical)),
                "unexpected excluded family in live catalog: {}",
                entry.canonical
            );
            match entry.section {
                FontSection::Recommended => {
                    assert!(
                        !seen_common,
                        "recommended font {} appeared after common section",
                        entry.label
                    );
                }
                FontSection::Common => {
                    seen_common = true;
                    let is_ascii = entry.label.chars().next().is_some_and(|c| c.is_ascii());
                    if is_ascii {
                        seen_ascii_common = true;
                    } else {
                        assert!(
                            !seen_ascii_common,
                            "CJK-labeled font {} appeared after ASCII-labeled font",
                            entry.label
                        );
                    }
                }
            }
        }

        let yahei = filter_font_entries(&entries, "微软雅黑");
        assert!(!yahei.is_empty());
        assert!(yahei.iter().any(|&i| entries[i].canonical == "Microsoft YaHei UI"));

        let pinyin = filter_font_entries(&entries, "yahei ui");
        assert!(pinyin.iter().any(|&i| entries[i].canonical == "Microsoft YaHei UI"));

        let empty = filter_font_entries(&entries, "definitely_no_such_font_xyz");
        assert!(empty.is_empty());
    }

    #[test]
    fn optical_vertical_rect_centers_even_and_breaks_odd_ties_downward() {
        // 96 DPI `中`: 20 px box, 11 px ink (`ink_top=3, ink_bottom=14`) -> top=5, bottom=4.
        let r = optical_vertical_rect(
            RECT {
                left: 34,
                top: 8,
                right: 54,
                bottom: 28,
            },
            3,
            14,
            17,
        );
        assert_eq!(r.left, 34);
        assert_eq!(r.right, 54);
        assert_eq!(r.top + 3 - 8, 5);
        assert_eq!(28 - (r.top + 14), 4);
        assert!(r.bottom >= r.top + 17);

        // 144 DPI `中`: 30 px box, 18 px ink (`ink_top=4, ink_bottom=22`) -> top=6, bottom=6.
        let r = optical_vertical_rect(
            RECT {
                left: 0,
                top: 12,
                right: 30,
                bottom: 42,
            },
            4,
            22,
            25,
        );
        assert_eq!(r.top + 4 - 12, 6);
        assert_eq!(42 - (r.top + 22), 6);
    }

    #[test]
    fn badge_text_is_optically_centered_in_gdi_dib_across_dpis() {
        use windows::Win32::Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS,
            CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, FF_DONTCARE, FW_BOLD, GdiFlush,
            OUT_DEFAULT_PRECIS,
        };
        use windows::core::w;

        let cases = [
            ("中", w!("Microsoft YaHei UI"), 12_i32),
            ("EN", w!("Segoe UI"), 10_i32),
        ];
        for (text, family, logical_size) in cases {
            for dpi in [72_u32, 96, 120, 144, 168, 192] {
                let box_px = crate::dpi_util::scale_dip(20, dpi);
                let margin = 8_i32;
                let canvas = box_px + margin * 2;
                let dc = unsafe { CreateCompatibleDC(None) };
                assert!(!dc.is_invalid());
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                        biWidth: canvas,
                        biHeight: -canvas,
                        biPlanes: 1,
                        biBitCount: 32,
                        biCompression: BI_RGB.0,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let mut bits = std::ptr::null_mut();
                let bmp = unsafe {
                    CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                }
                .expect("DIB section");
                assert!(!bits.is_null());
                let old_bmp = unsafe { SelectObject(dc, HGDIOBJ(bmp.0)) };
                let pixel_bytes = (canvas * canvas * 4) as usize;
                unsafe { std::ptr::write_bytes(bits.cast::<u8>(), 0, pixel_bytes) };

                let font = unsafe {
                    CreateFontW(
                        -crate::dpi_util::scale_dip(logical_size, dpi),
                        0,
                        0,
                        0,
                        FW_BOLD.0 as i32,
                        0,
                        0,
                        0,
                        DEFAULT_CHARSET,
                        OUT_DEFAULT_PRECIS,
                        CLIP_DEFAULT_PRECIS,
                        CLEARTYPE_QUALITY,
                        u32::from(DEFAULT_PITCH.0) | u32::from(FF_DONTCARE.0),
                        family,
                    )
                };
                assert!(!font.is_invalid());

                let badge = RECT {
                    left: margin,
                    top: margin,
                    right: margin + box_px,
                    bottom: margin + box_px,
                };
                draw_optically_centered_text(dc, text, badge, COLORREF(0x00ff_ffff), font);
                let _ = unsafe { GdiFlush() };

                let pixels = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), pixel_bytes) };
                let mut min_y = canvas;
                let mut max_y = -1_i32;
                for y in 0..canvas {
                    for x in 0..canvas {
                        let off = ((y * canvas + x) * 4) as usize;
                        if pixels[off] > 20 || pixels[off + 1] > 20 || pixels[off + 2] > 20 {
                            min_y = min_y.min(y);
                            max_y = max_y.max(y);
                        }
                    }
                }

                unsafe {
                    let _ = DeleteObject(HGDIOBJ(font.0));
                    SelectObject(dc, old_bmp);
                    let _ = DeleteObject(HGDIOBJ(bmp.0));
                    let _ = DeleteDC(dc);
                }

                assert!(max_y >= min_y, "no ink drawn for {text:?} at {dpi} DPI");
                let top_gap = min_y - badge.top;
                let bot_gap = (badge.bottom - 1) - max_y;
                assert!(
                    (top_gap - bot_gap).abs() <= 1,
                    "vertical centering off for {text:?} at {dpi} DPI (box={box_px}): top_gap={top_gap}, bot_gap={bot_gap}"
                );
                if text == "中" && dpi == 96 {
                    assert_eq!((top_gap, bot_gap), (5, 4));
                }
                if text == "中" && matches!(dpi, 120 | 144 | 168 | 192) {
                    assert_eq!(
                        top_gap, bot_gap,
                        "expected exact 0px vertical balance for 中 at {dpi} DPI"
                    );
                }
            }
        }
    }
}
