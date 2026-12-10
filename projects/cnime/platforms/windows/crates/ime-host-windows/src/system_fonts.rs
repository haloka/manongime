//! Discovers installed Chinese fonts and caches localized/GDI family aliases via DirectWrite.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use serde_json::{Value, json};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWriteCreateFactory, IDWriteFactory, IDWriteFont,
    IDWriteFontCollection, IDWriteFontFamily, IDWriteGdiInterop, IDWriteLocalizedStrings,
};
use windows::Win32::Graphics::Gdi::LOGFONTW;
use windows::core::BOOL;

const MAX_FAMILY_UTF16_LEN: usize = 31;

#[derive(Clone, Debug)]
pub(crate) struct InstalledChineseFont {
    pub(crate) label: String,
    pub(crate) canonical: String,
    pin_rank: u8,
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
/// by localized Chinese display name. Never emits uninstalled fonts or download entries unless
/// `current_font` itself points to a missing family so the button caption never renders blank.
pub(crate) fn installed_chinese_font_choices(current_font: &str) -> Vec<(String, Value)> {
    let cat = catalog();
    let mut items: Vec<(String, Value)> = if cat.chinese_fonts.is_empty() {
        vec![("微软雅黑".to_owned(), json!(ime_preferences_windows::LEGACY_DEFAULT_FONT_FAMILY))]
    } else {
        cat.chinese_fonts
            .iter()
            .map(|entry| (entry.label.clone(), json!(entry.canonical)))
            .collect()
    };

    let trimmed = current_font.trim();
    if !trimmed.is_empty()
        && !items
            .iter()
            .any(|(_, val)| val.as_str().is_some_and(|s| s.eq_ignore_ascii_case(trimmed)))
    {
        if cat
            .installed_names_lower
            .contains(&trimmed.to_ascii_lowercase())
        {
            let base = friendly_display_name(trimmed).unwrap_or(trimmed);
            let label = if items
                .iter()
                .any(|(existing, _)| existing.eq_ignore_ascii_case(base))
                && !base.eq_ignore_ascii_case(trimmed)
            {
                format!("{base} ({trimmed})")
            } else {
                base.to_owned()
            };
            items.push((label, json!(trimmed)));
        } else {
            let label = format!("{}（未安装）", friendly_display_name(trimmed).unwrap_or(trimmed));
            items.insert(0, (label, json!(trimmed)));
        }
    }

    items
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

fn supports_core_chinese(font: &IDWriteFont) -> bool {
    if unsafe { font.IsSymbolFont() }.as_bool() {
        return false;
    }
    has_char(font, '中')
        && has_char(font, '文')
        && has_char(font, '的')
        && has_char(font, '字')
        && (has_char(font, '输') || has_char(font, '輸'))
        && (has_char(font, '国') || has_char(font, '國'))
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

        let is_chinese = family_supports_chinese(&family);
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
                label: label.to_owned(),
                canonical: canonical.to_owned(),
                pin_rank,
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
            InstalledChineseFont {
                label,
                canonical,
                pin_rank: u8::MAX,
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
        left.pin_rank
            .cmp(&right.pin_rank)
            .then_with(|| left.label.cmp(&right.label))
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

fn family_supports_chinese(family: &IDWriteFontFamily) -> bool {
    let Ok(font) = (unsafe {
        family.GetFirstMatchingFont(
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
        )
    }) else {
        return false;
    };
    supports_core_chinese(&font)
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
}
