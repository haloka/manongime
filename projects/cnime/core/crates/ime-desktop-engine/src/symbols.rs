//! Bypass symbol, Emoji, and kaomoji catalog for Channel A (pinyin companions)
//! and Channel B (`/` slash LaTeX, category tables, shortcodes, and Unicode hex).

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use ime_ipc_protocol::{
    DecodeCandidatePayload, DecodeCorrectionKind, DecodeResponsePayload, DecodeStatus,
    MAX_DECODE_CANDIDATE_CHARS, MAX_DECODE_CANDIDATE_UTF8_BYTES, MAX_DECODE_CANDIDATES,
    MAX_DECODE_PINYIN_BYTES,
};
use ime_preferences::Phrase;
use ime_user_data::UserData;

use crate::pipeline::user_chose;

const BUILTIN_SYMBOLS_TSV: &str = include_str!("../../../../assets/lexicon/cnime-symbols.tsv");
const MAX_CHANNEL_A_COMPANIONS: usize = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SymbolCategory {
    Greek,
    Math,
    Logic,
    Arrow,
    Unit,
    SupSub,
    Number,
    Emoji,
    Kaomoji,
    Other,
}

impl SymbolCategory {
    fn parse(raw: &str) -> Self {
        match raw {
            "greek" => Self::Greek,
            "math" => Self::Math,
            "logic" => Self::Logic,
            "arrow" => Self::Arrow,
            "unit" => Self::Unit,
            "sup_sub" => Self::SupSub,
            "number" => Self::Number,
            "emoji" => Self::Emoji,
            "kaomoji" => Self::Kaomoji,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug)]
struct SymbolEntry {
    stable_id: u64,
    symbol: String,
    category: SymbolCategory,
    slash_codes: Vec<String>,
    priority: u16,
}

#[derive(Clone, Debug)]
struct PinyinCompanion {
    entry_idx: usize,
    dedicated: bool,
}

struct SymbolCatalog {
    entries: Vec<SymbolEntry>,
    exact_slash_ci: HashMap<String, Vec<usize>>,
    exact_pinyin: HashMap<String, Vec<PinyinCompanion>>,
    known_ids: HashSet<u64>,
}

static CATALOG: LazyLock<SymbolCatalog> = LazyLock::new(|| SymbolCatalog::parse(BUILTIN_SYMBOLS_TSV));

/// Returns true when `stable_id` belongs to a built-in symbol/Emoji/kaomoji entry.
#[must_use]
pub fn is_known_builtin_symbol_id(stable_id: u64) -> bool {
    !crate::dynamic_companions::is_dynamic_companion_id(stable_id)
        && CATALOG.known_ids.contains(&stable_id)
}

#[must_use]
pub fn slash_accepts_dot(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() >= 5
        && bytes[..4].eq_ignore_ascii_case(b"/rmb")
        && !bytes[4..].contains(&b'.')
        && (1..=12).contains(&(bytes.len() - 4))
        && bytes[4..].iter().all(u8::is_ascii_digit)
}

impl SymbolCatalog {
    fn parse(tsv: &str) -> Self {
        let mut entries = Vec::new();
        let mut exact_slash_ci: HashMap<String, Vec<usize>> = HashMap::new();
        let mut exact_pinyin: HashMap<String, Vec<PinyinCompanion>> = HashMap::new();
        let mut known_ids: HashSet<u64> = HashSet::new();

        for raw_line in tsv.lines() {
            let trimmed = raw_line.trim_end_matches(['\r', '\n']);
            if trimmed.trim().is_empty() || trimmed.trim_start().starts_with('#') {
                continue;
            }
            let mut cols = trimmed.split('\t');
            let Some(symbol) = cols.next() else { continue };
            let Some(cat_str) = cols.next() else { continue };
            let Some(slash_col) = cols.next() else { continue };
            let Some(pinyin_col) = cols.next() else { continue };
            let Some(prio_str) = cols.next() else { continue };
            if symbol.is_empty()
                || symbol.chars().count() > MAX_DECODE_CANDIDATE_CHARS
                || symbol.len() > MAX_DECODE_CANDIDATE_UTF8_BYTES
            {
                continue;
            }
            let priority = prio_str.parse::<u16>().unwrap_or(500);
            let category = SymbolCategory::parse(cat_str);
            let slash_codes: Vec<String> = slash_col
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect();

            let entry_idx = entries.len();
            for code in &slash_codes {
                exact_slash_ci
                    .entry(code.to_ascii_lowercase())
                    .or_default()
                    .push(entry_idx);
            }

            for raw_py in pinyin_col.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let (dedicated, key) = if let Some(rest) = raw_py.strip_prefix('*') {
                    (true, rest)
                } else {
                    (false, raw_py)
                };
                if key.is_empty() {
                    continue;
                }
                let list = exact_pinyin.entry(key.to_owned()).or_default();
                if !list.iter().any(|existing| existing.entry_idx == entry_idx) {
                    list.push(PinyinCompanion {
                        entry_idx,
                        dedicated,
                    });
                }
            }

            let primary_key = slash_codes.first().map_or("", String::as_str);
            let mut stable_id = stable_symbol_id(primary_key, symbol);
            while !known_ids.insert(stable_id) {
                stable_id = stable_id.wrapping_add(1).max(1);
            }

            entries.push(SymbolEntry {
                stable_id,
                symbol: symbol.to_owned(),
                category,
                slash_codes,
                priority,
            });
        }

        for list in exact_pinyin.values_mut() {
            list.sort_by(|a, b| {
                b.dedicated
                    .cmp(&a.dedicated)
                    .then_with(|| entries[b.entry_idx].priority.cmp(&entries[a.entry_idx].priority))
                    .then_with(|| a.entry_idx.cmp(&b.entry_idx))
            });
        }

        Self {
            entries,
            exact_slash_ci,
            exact_pinyin,
            known_ids,
        }
    }
}

/// Deterministic non-zero 64-bit FNV-1a ID isolated from `system.lexicon` IDs.
#[must_use]
pub fn stable_symbol_id(key: &str, text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in b"cnime-sym-v1\0"
        .iter()
        .copied()
        .chain(key.bytes())
        .chain([0])
        .chain(text.bytes())
    {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x1000_0000_01b3);
    }
    hash.max(1)
}

fn personal_boost(user_data: Option<&UserData>, bucket: u32, id: u64) -> u32 {
    let Some(user) = user_data else {
        return 0;
    };
    if !user_chose(user, id, bucket) {
        return 0;
    }
    let score = user.candidate_choice_count(id, false, bucket, false)
        + user.candidate_choice_count(id, true, bucket, false)
        + user.candidate_boost(id, false);
    if !score.is_finite() || score <= 0.0 {
        1
    } else {
        ((score * 1000.0).round() as u32).saturating_add(1)
    }
}

fn decode_unicode_hex_slash(raw: &str) -> Option<String> {
    if !(4..=8).contains(&raw.len()) {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes[0] != b'/' {
        return None;
    }
    let hex = if bytes[1] == b'u' {
        if !bytes[2].is_ascii_digit() {
            return None;
        }
        &raw[2..]
    } else if bytes[1] == b'U' {
        &raw[2..]
    } else {
        return None;
    };
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let cp = u32::from_str_radix(hex, 16).ok()?;
    if cp < 0x20 || (0x7F..=0x9F).contains(&cp) {
        return None;
    }
    let ch = char::from_u32(cp)?;
    (!ch.is_control()).then(|| ch.to_string())
}

enum CategoryFilter {
    Exact(SymbolCategory),
    Superscripts,
    Subscripts,
}

fn category_shortcut(query_lower: &str) -> Option<CategoryFilter> {
    match query_lower {
        "xl" | "greek" => Some(CategoryFilter::Exact(SymbolCategory::Greek)),
        "sx" | "math" => Some(CategoryFilter::Exact(SymbolCategory::Math)),
        "lj" | "jh" | "logic" | "set" => Some(CategoryFilter::Exact(SymbolCategory::Logic)),
        "jt" | "arrow" | "chem" => Some(CategoryFilter::Exact(SymbolCategory::Arrow)),
        "dw" | "unit" => Some(CategoryFilter::Exact(SymbolCategory::Unit)),
        "sup" => Some(CategoryFilter::Superscripts),
        "sub" => Some(CategoryFilter::Subscripts),
        "sxb" => Some(CategoryFilter::Exact(SymbolCategory::SupSub)),
        "xh" | "num" | "roman" => Some(CategoryFilter::Exact(SymbolCategory::Number)),
        "bq" | "emoji" => Some(CategoryFilter::Exact(SymbolCategory::Emoji)),
        "ywz" | "kao" => Some(CategoryFilter::Exact(SymbolCategory::Kaomoji)),
        _ => None,
    }
}

fn entry_matches_category(entry: &SymbolEntry, filter: &CategoryFilter) -> bool {
    match filter {
        CategoryFilter::Exact(cat) => entry.category == *cat,
        CategoryFilter::Superscripts => {
            entry.category == SymbolCategory::SupSub
                && entry
                    .slash_codes
                    .first()
                    .is_some_and(|code| code.starts_with('x') || code.starts_with("sup"))
        }
        CategoryFilter::Subscripts => {
            entry.category == SymbolCategory::SupSub
                && entry
                    .slash_codes
                    .first()
                    .is_some_and(|code| code.starts_with('n') || code.starts_with("sub"))
        }
    }
}

/// Channel B: queries `/` slash symbol, LaTeX, category, shortcode, and Unicode hex candidates.
pub fn query_slash_candidates(
    raw: &str,
    limit: usize,
    full_width_punctuation: bool,
    phrases: &[Phrase],
    user_data: Option<&UserData>,
    bucket: u32,
) -> Vec<DecodeCandidatePayload> {
    query_slash_candidates_with_subtitles_at(
        raw,
        limit,
        full_width_punctuation,
        phrases,
        user_data,
        bucket,
        true,
        crate::dynamic_companions::LocalDateTimeSnapshot::now(),
    )
    .0
}

#[must_use]
pub fn query_slash_candidates_at(
    raw: &str,
    limit: usize,
    full_width_punctuation: bool,
    phrases: &[Phrase],
    user_data: Option<&UserData>,
    bucket: u32,
    clock: crate::dynamic_companions::LocalDateTimeSnapshot,
) -> Vec<DecodeCandidatePayload> {
    query_slash_candidates_with_subtitles_at(
        raw,
        limit,
        full_width_punctuation,
        phrases,
        user_data,
        bucket,
        true,
        clock,
    )
    .0
}

/// Returns `true` when `raw` (starting with `/`) has an exact or prefix match in either
/// user custom slash phrases or the built-in symbol/Emoji/kaomoji catalog.
#[must_use]
pub fn has_slash_symbol_or_phrase_match(raw: &str, phrases: &[Phrase]) -> bool {
    let Some(query) = raw.strip_prefix('/') else {
        return false;
    };
    if query.is_empty() {
        return false;
    }
    for phrase in phrases {
        if phrase.code.starts_with('/')
            && phrase.code.len() >= raw.len()
            && phrase
                .code
                .as_bytes()
                .get(..raw.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(raw.as_bytes()))
        {
            return true;
        }
    }
    let query_lower = query.to_ascii_lowercase();
    let catalog = &*CATALOG;
    if catalog.exact_slash_ci.contains_key(&query_lower) {
        return true;
    }
    if query.len() >= 2 {
        if catalog.exact_pinyin.contains_key(&query_lower) {
            return true;
        }
        for entry in &catalog.entries {
            for code in &entry.slash_codes {
                if code.len() > query.len()
                    && code
                        .as_bytes()
                        .get(..query.len())
                        .is_some_and(|p| p.eq_ignore_ascii_case(query.as_bytes()))
                {
                    return true;
                }
            }
        }
    }
    if query.len() >= 3
        && catalog
            .exact_pinyin
            .keys()
            .any(|py| py.len() > query_lower.len() && py.starts_with(&query_lower))
    {
        return true;
    }
    false
}

#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn query_slash_candidates_with_subtitles_at(
    raw: &str,
    limit: usize,
    full_width_punctuation: bool,
    phrases: &[Phrase],
    user_data: Option<&UserData>,
    bucket: u32,
    allow_dynamic: bool,
    clock: crate::dynamic_companions::LocalDateTimeSnapshot,
) -> (Vec<DecodeCandidatePayload>, Vec<(u64, String)>) {
    let cap = limit.min(MAX_DECODE_CANDIDATES);
    if cap == 0 || !raw.starts_with('/') || raw.len() > ime_ipc_protocol::MAX_DECODE_PINYIN_BYTES {
        return (Vec::new(), Vec::new());
    }

    struct SlashCandidateCollector {
        out: Vec<DecodeCandidatePayload>,
        seen_texts: HashSet<String>,
        seen_ids: HashSet<u64>,
        cap: usize,
        consumed: u16,
    }

    impl SlashCandidateCollector {
        fn is_full(&self) -> bool {
            self.out.len() >= self.cap
        }

        fn push_item_with_id(&mut self, stable_id: u64, text: &str, score: f32) -> Option<u64> {
            if self.is_full() {
                return None;
            }
            if text.is_empty()
                || text.chars().count() > MAX_DECODE_CANDIDATE_CHARS
                || text.len() > MAX_DECODE_CANDIDATE_UTF8_BYTES
                || !self.seen_texts.insert(text.to_owned())
            {
                return None;
            }
            let mut id = stable_id.max(1);
            while !self.seen_ids.insert(id) {
                id = id.wrapping_add(1).max(1);
            }
            self.out.push(DecodeCandidatePayload {
                stable_id: id,
                text: text.to_owned(),
                score,
                base_rank: self.out.len() as u8,
                consumed_input_bytes: self.consumed,
            });
            Some(id)
        }
    }

    let consumed = u16::try_from(raw.len()).unwrap_or(0);
    let mut collector = SlashCandidateCollector {
        out: Vec::new(),
        seen_texts: HashSet::new(),
        seen_ids: HashSet::new(),
        cap,
        consumed,
    };
    let mut subtitles: Vec<(u64, String)> = Vec::new();

    if raw == "/" {
        let (first, second) = if full_width_punctuation {
            ("、", "/")
        } else {
            ("/", "、")
        };
        let _ = collector.push_item_with_id(stable_symbol_id("/", first), first, 2.0);
        let _ = collector.push_item_with_id(stable_symbol_id("/", second), second, 1.0);
        return (collector.out, subtitles);
    }

    let query = &raw[1..];
    if query.is_empty() {
        return (collector.out, subtitles);
    }
    let query_lower = query.to_ascii_lowercase();

    // 1. Custom slash phrases: exact match first (case-sensitive, then case-insensitive).
    for phrase in phrases {
        if phrase.code == raw {
            let _ = collector.push_item_with_id(
                stable_symbol_id(raw, &phrase.text),
                &phrase.text,
                2000.0,
            );
        }
    }
    if query.len() >= 2 {
        for phrase in phrases {
            if phrase.code.starts_with('/') && phrase.code.eq_ignore_ascii_case(raw) {
                let _ = collector.push_item_with_id(
                    stable_symbol_id(raw, &phrase.text),
                    &phrase.text,
                    1950.0,
                );
            }
        }
    }

    // 2. Unicode hex submode (`/u221a` -> `√`, `/u1f680` -> `🚀`, `/Uff0c` -> `，`).
    if ime_ipc_protocol::is_unicode_hex_slash_query(raw) {
        if let Some(ch) = decode_unicode_hex_slash(raw) {
            let _ = collector.push_item_with_id(stable_symbol_id(raw, &ch), &ch, 1900.0);
        }
        return (collector.out, subtitles);
    }

    // 2b. Channel B dynamic bypass companions (`/date`, `/time`, `/week`, `/rmb<amount>`).
    if allow_dynamic {
        let dyn_items = crate::dynamic_companions::query_dynamic_slash_entries(raw, clock);
        if !dyn_items.is_empty() {
            for (idx, item) in dyn_items.into_iter().enumerate() {
                if let Some(inserted_id) =
                    collector.push_item_with_id(item.stable_id, &item.text, 1850.0 - idx as f32)
                {
                    subtitles.push((inserted_id, item.subtitle.to_owned()));
                }
                if collector.is_full() {
                    break;
                }
            }
            return (collector.out, subtitles);
        }
        if raw.eq_ignore_ascii_case("/rmb") {
            return (collector.out, subtitles);
        }
    }

    let catalog = &*CATALOG;

    // 3. Category shortcuts (`/xl`, `/sx`, `/dw`, `/jt`, `/sup`, `/sub`, `/xh`, `/bq`, `/ywz`).
    if let Some(filter) = category_shortcut(&query_lower) {
        let mut matches: Vec<&SymbolEntry> = catalog
            .entries
            .iter()
            .filter(|entry| entry_matches_category(entry, &filter))
            .collect();
        matches.sort_by(|a, b| {
            let a_boost = personal_boost(user_data, bucket, a.stable_id);
            let b_boost = personal_boost(user_data, bucket, b.stable_id);
            b_boost
                .cmp(&a_boost)
                .then_with(|| b.priority.cmp(&a.priority))
        });
        for entry in matches {
            let _ = collector.push_item_with_id(
                entry.stable_id,
                &entry.symbol,
                f32::from(entry.priority),
            );
            if collector.is_full() {
                break;
            }
        }
        return (collector.out, subtitles);
    }

    // 4. Built-in exact slash code matches.
    if let Some(indices) = catalog.exact_slash_ci.get(&query_lower) {
        let mut exact_matches: Vec<(u32, bool, &SymbolEntry)> = Vec::new();
        for &idx in indices {
            let entry = &catalog.entries[idx];
            let is_cs = entry.slash_codes.iter().any(|c| c == query);
            if is_cs || query.len() >= 2 {
                let boosted = personal_boost(user_data, bucket, entry.stable_id);
                exact_matches.push((boosted, is_cs, entry));
            }
        }
        exact_matches.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| b.2.priority.cmp(&a.2.priority))
        });
        for (_, _, entry) in exact_matches {
            let _ = collector.push_item_with_id(
                entry.stable_id,
                &entry.symbol,
                1500.0 + f32::from(entry.priority),
            );
        }
    }

    // 5. Built-in exact pinyin code matches when >= 2 chars (e.g. `/aerfa`, `/xiaoku`).
    if query.len() >= 2
        && let Some(companions) = catalog.exact_pinyin.get(&query_lower)
    {
        for comp in companions {
            let entry = &catalog.entries[comp.entry_idx];
            let _ = collector.push_item_with_id(
                entry.stable_id,
                &entry.symbol,
                1200.0 + f32::from(entry.priority),
            );
        }
    }

    // 6. Prefix completion matches ONLY when `query.len() >= 2` (1-char gate keeps `/u221a`, `/x2` clean).
    if query.len() >= 2 {
        for phrase in phrases {
            if phrase.code.starts_with('/')
                && phrase.code.len() > raw.len()
                && phrase.code.as_bytes().get(..raw.len()).is_some_and(|p| p.eq_ignore_ascii_case(raw.as_bytes()))
            {
                let _ = collector.push_item_with_id(
                    stable_symbol_id(&phrase.code, &phrase.text),
                    &phrase.text,
                    1100.0,
                );
            }
        }

        let mut prefix_hits: Vec<(bool, usize, u32, &SymbolEntry)> = Vec::new();
        for entry in &catalog.entries {
            let mut best_cs: Option<usize> = None;
            let mut best_ci: Option<usize> = None;
            for code in &entry.slash_codes {
                if code.len() <= query.len() {
                    continue;
                }
                if code.starts_with(query) {
                    best_cs = Some(best_cs.map_or(code.len(), |prev| prev.min(code.len())));
                } else if code.as_bytes()[..query.len()].eq_ignore_ascii_case(query.as_bytes()) {
                    best_ci = Some(best_ci.map_or(code.len(), |prev| prev.min(code.len())));
                }
            }
            if let Some(len) = best_cs.or(best_ci) {
                let boosted = personal_boost(user_data, bucket, entry.stable_id);
                prefix_hits.push((best_cs.is_some(), len, boosted, entry));
            }
        }
        prefix_hits.sort_by(|a, b| {
            b.2.cmp(&a.2)
                .then_with(|| b.0.cmp(&a.0))
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| b.3.priority.cmp(&a.3.priority))
        });
        for (_, _, _, entry) in prefix_hits {
            let _ = collector.push_item_with_id(
                entry.stable_id,
                &entry.symbol,
                f32::from(entry.priority),
            );
            if collector.is_full() {
                break;
            }
        }

        if query.len() >= 3 && !collector.is_full() {
            let mut py_prefix: Vec<&SymbolEntry> = Vec::new();
            for (py, list) in &catalog.exact_pinyin {
                if py.len() > query_lower.len() && py.starts_with(&query_lower) {
                    for comp in list {
                        py_prefix.push(&catalog.entries[comp.entry_idx]);
                    }
                }
            }
            py_prefix.sort_by(|a, b| b.priority.cmp(&a.priority));
            for entry in py_prefix {
                let _ = collector.push_item_with_id(
                    entry.stable_id,
                    &entry.symbol,
                    f32::from(entry.priority) * 0.8,
                );
                if collector.is_full() {
                    break;
                }
            }
        }
    }

    (collector.out, subtitles)
}

/// Returns true when a `/` slash query can be extended by typing an ASCII digit (`0`-`9`)
/// into a valid built-in slash code, custom `/phrase`, or incomplete Unicode hex query.
#[must_use]
pub fn slash_query_has_digit_continuation(raw: &str, phrases: &[Phrase]) -> bool {
    if !raw.starts_with('/') {
        return false;
    }
    if raw == "/"
        || (ime_ipc_protocol::is_unicode_hex_slash_query(raw) && raw.len() < 8)
        || ime_ipc_protocol::is_rmb_slash_digit_extensible(raw)
    {
        return true;
    }
    let query = &raw[1..];
    if CATALOG.entries.iter().any(|entry| {
        entry.slash_codes.iter().any(|code| {
            code.len() > query.len()
                && code.as_bytes()[..query.len()].eq_ignore_ascii_case(query.as_bytes())
                && code.as_bytes()[query.len()].is_ascii_digit()
        })
    }) {
        return true;
    }
    phrases.iter().any(|phrase| {
        phrase.code.starts_with('/')
            && phrase.code.len() > raw.len()
            && phrase.code.as_bytes()[..raw.len()].eq_ignore_ascii_case(raw.as_bytes())
            && phrase.code.as_bytes()[raw.len()].is_ascii_digit()
    })
}

/// Channel A: appends curated STEM symbols, Emoji, and kaomoji as non-intrusive companions
/// for exact, correction-free pinyin matches without ever altering Top-1 or Top-3 Chinese candidates.
pub fn inject_pinyin_symbol_companions(
    raw_pinyin: &str,
    limit: usize,
    response: &mut DecodeResponsePayload,
    user_data: Option<&UserData>,
    bucket: u32,
) {
    let _ = inject_pinyin_symbol_companions_with_subtitles_at(
        raw_pinyin,
        limit,
        response,
        user_data,
        bucket,
        true,
        crate::dynamic_companions::LocalDateTimeSnapshot::now(),
    );
}

pub fn inject_pinyin_symbol_companions_with_subtitles_at(
    raw_pinyin: &str,
    limit: usize,
    response: &mut DecodeResponsePayload,
    user_data: Option<&UserData>,
    bucket: u32,
    allow_dynamic: bool,
    clock: crate::dynamic_companions::LocalDateTimeSnapshot,
) -> Vec<(u64, String)> {
    if response.status != DecodeStatus::Ready
        || response.correction != DecodeCorrectionKind::None
        || response.candidates.is_empty()
        || raw_pinyin.is_empty()
        || raw_pinyin.len() > MAX_DECODE_PINYIN_BYTES
        || raw_pinyin.starts_with('/')
        || ime_types::is_single_consonant_initial_query(raw_pinyin)
    {
        return Vec::new();
    }
    let Ok(raw_consumed) = u16::try_from(raw_pinyin.len()) else {
        return Vec::new();
    };
    let cap = limit.clamp(1, MAX_DECODE_CANDIDATES);
    let normalized: String = raw_pinyin.chars().filter(|&c| c != '\'').collect();
    if normalized.is_empty() {
        return Vec::new();
    }
    let catalog = &*CATALOG;
    if let Some(companions) = catalog.exact_pinyin.get(&normalized) {
        let whole_count = response
            .candidates
            .iter()
            .filter(|c| usize::from(c.consumed_input_bytes) == raw_pinyin.len())
            .count();

        let mut inserted = 0_usize;
        for comp in companions {
            if inserted >= MAX_CHANNEL_A_COMPANIONS {
                break;
            }
            let entry = &catalog.entries[comp.entry_idx];
            let stable_id = entry.stable_id;
            if response
                .candidates
                .iter()
                .any(|c| c.text == entry.symbol || c.stable_id == stable_id)
            {
                continue;
            }

            let boosted = personal_boost(user_data, bucket, stable_id) > 0;
            let target_idx = if boosted {
                1.min(response.candidates.len())
            } else if response.candidates.len() < 3 {
                response.candidates.len()
            } else {
                let base_slot = if comp.dedicated { 3 } else { 4 };
                whole_count.clamp(3, base_slot).min(response.candidates.len())
            };
            let insert_idx = target_idx.saturating_add(inserted).min(response.candidates.len());
            if insert_idx >= cap {
                break;
            }

            let payload = DecodeCandidatePayload {
                stable_id,
                text: entry.symbol.clone(),
                score: -10.0 + f32::from(entry.priority) * 0.001,
                base_rank: insert_idx as u8,
                consumed_input_bytes: raw_consumed,
            };
            response.candidates.insert(insert_idx, payload);
            inserted += 1;
        }

        if inserted > 0 {
            response.consumed_input_bytes = response.consumed_input_bytes.max(raw_consumed);
            response.candidates.truncate(cap);
            for (idx, cand) in response.candidates.iter_mut().enumerate() {
                cand.base_rank = idx as u8;
            }

            if let Some(preview) = response.rerank_preview.as_mut() {
                for (idx, preview_cand) in preview.candidates.iter().enumerate() {
                    let new_rank = response
                        .candidates
                        .iter()
                        .position(|c| c.stable_id == preview_cand.stable_id)
                        .map_or(0, |pos| (pos + 1) as u8);
                    if let Some(slot) = preview.primary_ranks.get_mut(idx) {
                        *slot = new_rank;
                    }
                }
            }
        }
    }

    if allow_dynamic {
        crate::dynamic_companions::inject_dynamic_pinyin_companions_at(
            raw_pinyin, limit, response, clock,
        )
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_ipc_protocol::{
        DECODER_SCHEMA_VERSION, DecodeResolutionKind, LEXICON_SCHEMA_VERSION, RerankPreviewPayload,
    };

    #[test]
    fn all_builtin_symbols_and_kaomoji_are_invariant_under_opencc_s2t() {
        assert!(CATALOG.entries.len() >= 400);
        for entry in &CATALOG.entries {
            let converted = ime_script_convert::display(&entry.symbol, true);
            assert_eq!(
                converted, entry.symbol,
                "OpenCC S2t altered symbol {:?} -> {:?}",
                entry.symbol, converted
            );
        }
    }

    #[test]
    fn slash_mode_resolves_latex_case_categories_hex_and_custom_phrases() {
        let phrases = vec![Phrase {
            code: "/myeq".to_owned(),
            text: "E=mc²".to_owned(),
        }];

        let bare_cn = query_slash_candidates("/", 10, true, &phrases, None, 0);
        assert_eq!(bare_cn[0].text, "、");
        assert_eq!(bare_cn[1].text, "/");

        let bare_en = query_slash_candidates("/", 10, false, &phrases, None, 0);
        assert_eq!(bare_en[0].text, "/");
        assert_eq!(bare_en[1].text, "、");

        assert_eq!(
            query_slash_candidates("/alpha", 10, true, &phrases, None, 0)[0].text,
            "α"
        );
        assert_eq!(
            query_slash_candidates("/Alpha", 10, true, &phrases, None, 0)[0].text,
            "Α"
        );
        let omega_lower = query_slash_candidates("/omega", 10, true, &phrases, None, 0);
        assert_eq!(omega_lower[0].text, "ω");
        assert_eq!(omega_lower[1].text, "Ω");
        let omega_upper = query_slash_candidates("/Omega", 10, true, &phrases, None, 0);
        assert_eq!(omega_upper[0].text, "Ω");
        assert_eq!(omega_upper[1].text, "ω");

        assert_eq!(
            query_slash_candidates("/R", 10, true, &phrases, None, 0)[0].text,
            "ℝ"
        );
        assert!(
            query_slash_candidates("/x", 10, true, &phrases, None, 0).is_empty(),
            "1-char lowercase /x stays empty so /x2 can be typed"
        );
        assert_eq!(
            query_slash_candidates("/x2", 10, true, &phrases, None, 0)[0].text,
            "²"
        );
        assert!(
            query_slash_candidates("/u", 10, true, &phrases, None, 0).is_empty(),
            "1-char /u stays empty so /u221a can be typed"
        );
        assert!(
            query_slash_candidates("/u2", 10, true, &phrases, None, 0).is_empty(),
            "incomplete 1-hex-digit /u2 waits for more hex digits"
        );
        assert_eq!(
            query_slash_candidates("/u221a", 10, true, &phrases, None, 0)[0].text,
            "√"
        );
        assert_eq!(
            query_slash_candidates("/u1f680", 10, true, &phrases, None, 0)[0].text,
            "🚀"
        );
        assert_eq!(
            query_slash_candidates("/Uff0c", 10, true, &phrases, None, 0)[0].text,
            "，"
        );
        assert_eq!(
            query_slash_candidates("/in", 10, true, &phrases, None, 0)[0].text,
            "∈"
        );
        assert_eq!(
            query_slash_candidates("/tada", 10, true, &phrases, None, 0)[0].text,
            "🎉"
        );
        assert_eq!(
            query_slash_candidates("/tableflip", 10, true, &phrases, None, 0)[0].text,
            "(╯°□°)╯︵ ┻━┻"
        );
        assert_eq!(
            query_slash_candidates("/myeq", 10, true, &phrases, None, 0)[0].text,
            "E=mc²"
        );

        for cat in [
            "/xl", "/sx", "/lj", "/jt", "/dw", "/sup", "/sub", "/xh", "/bq", "/ywz",
        ] {
            let res = query_slash_candidates(cat, 10, true, &phrases, None, 0);
            assert!(!res.is_empty(), "category {cat} should return entries");
        }
        assert_eq!(
            query_slash_candidates("/sup", 10, true, &phrases, None, 0)
                .iter()
                .find(|c| c.text == "²")
                .map(|c| c.text.as_str()),
            Some("²")
        );
        assert_eq!(
            query_slash_candidates("/sub", 10, true, &phrases, None, 0)
                .iter()
                .find(|c| c.text == "₂")
                .map(|c| c.text.as_str()),
            Some("₂")
        );
    }

    #[test]
    fn channel_a_preserves_top3_and_keeps_rerank_preview_valid() {
        let primary = vec![
            DecodeCandidatePayload {
                stable_id: 101,
                text: "笑哭".to_owned(),
                score: 5.0,
                base_rank: 0,
                consumed_input_bytes: 6,
            },
            DecodeCandidatePayload {
                stable_id: 102,
                text: "小库".to_owned(),
                score: 4.0,
                base_rank: 1,
                consumed_input_bytes: 6,
            },
            DecodeCandidatePayload {
                stable_id: 103,
                text: "校库".to_owned(),
                score: 3.0,
                base_rank: 2,
                consumed_input_bytes: 6,
            },
            DecodeCandidatePayload {
                stable_id: 104,
                text: "消库".to_owned(),
                score: 2.0,
                base_rank: 3,
                consumed_input_bytes: 6,
            },
            DecodeCandidatePayload {
                stable_id: 105,
                text: "笑".to_owned(),
                score: 1.0,
                base_rank: 4,
                consumed_input_bytes: 4,
            },
        ];
        let preview_candidates = vec![
            DecodeCandidatePayload {
                base_rank: 0,
                ..primary[1].clone()
            },
            DecodeCandidatePayload {
                base_rank: 1,
                ..primary[0].clone()
            },
            DecodeCandidatePayload {
                base_rank: 2,
                ..primary[3].clone()
            },
        ];
        let mut resp = DecodeResponsePayload {
            rerank_preview: Some(RerankPreviewPayload {
                candidates: preview_candidates,
                primary_ranks: vec![2, 1, 4],
            }),
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Exact,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 1,
            elapsed_us: 100,
            engine_generation_id: [1; 32],
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 6,
            candidates: primary,
            candidate_subtitles: Vec::new(),
        };

        inject_pinyin_symbol_companions("xiaoku", 5, &mut resp, None, 0);
        assert_eq!(resp.candidates.len(), 5);
        assert_eq!(resp.candidates[0].text, "笑哭");
        assert_eq!(resp.candidates[1].text, "小库");
        assert_eq!(resp.candidates[2].text, "校库");
        assert_eq!(resp.candidates[3].text, "😂");
        assert_eq!(resp.candidates[4].text, "🤣");

        // Must serialize & validate with remapped rerank_preview.primary_ranks.
        let encoded = resp.encode().expect("remapped rerank_preview stays valid");
        let decoded = DecodeResponsePayload::decode(&encoded).unwrap();
        assert_eq!(
            decoded.rerank_preview.unwrap().primary_ranks,
            vec![2, 1, 0]
        );
    }

    #[test]
    fn channel_a_partial_prefix_raises_response_consumed_input_bytes_and_encodes() {
        for (raw, prefix_bytes, hanzi, expected_symbol) in [
            ("ok", 1_u16, "哦", "👌"),
            ("yes", 2_u16, "也", "✌️"),
            ("bug", 2_u16, "不", "🐛"),
            ("fai", 2_u16, "发", "φ"),
            ("dadelta", 4_u16, "大的", "Δ"),
        ] {
            let primary = vec![
                DecodeCandidatePayload {
                    stable_id: 201,
                    text: hanzi.to_owned(),
                    score: 5.0,
                    base_rank: 0,
                    consumed_input_bytes: prefix_bytes,
                },
                DecodeCandidatePayload {
                    stable_id: 202,
                    text: format!("{hanzi}一"),
                    score: 4.0,
                    base_rank: 1,
                    consumed_input_bytes: prefix_bytes,
                },
            ];
            let preview_candidates = vec![
                DecodeCandidatePayload {
                    base_rank: 0,
                    ..primary[1].clone()
                },
                DecodeCandidatePayload {
                    base_rank: 1,
                    ..primary[0].clone()
                },
            ];
            let mut resp = DecodeResponsePayload {
                rerank_preview: Some(RerankPreviewPayload {
                    candidates: preview_candidates,
                    primary_ranks: vec![2, 1],
                }),
                context_rank_ticket: 0,
                status: DecodeStatus::Ready,
                resolution: DecodeResolutionKind::Completion,
                correction: DecodeCorrectionKind::None,
                correction_start: 0,
                correction_end: 0,
                corrected_syllable: String::new(),
                context_epoch: 1,
                elapsed_us: 100,
                engine_generation_id: [1; 32],
                lexicon_schema: LEXICON_SCHEMA_VERSION,
                decoder_schema: DECODER_SCHEMA_VERSION,
                consumed_input_bytes: prefix_bytes,
                candidates: primary,
                candidate_subtitles: Vec::new(),
            };

            inject_pinyin_symbol_companions(raw, 8, &mut resp, None, 0);

            let expected_consumed = raw.len() as u16;
            assert_eq!(resp.consumed_input_bytes, expected_consumed, "raw={raw}");
            let injected = resp
                .candidates
                .iter()
                .find(|c| c.text == expected_symbol)
                .unwrap_or_else(|| panic!("missing symbol {expected_symbol} for {raw}"));
            assert_eq!(injected.consumed_input_bytes, expected_consumed);

            let encoded = resp
                .encode()
                .unwrap_or_else(|e| panic!("encode failed for {raw}: {e:?}"));
            let decoded = DecodeResponsePayload::decode(&encoded)
                .unwrap_or_else(|e| panic!("decode failed for {raw}: {e:?}"));
            assert_eq!(decoded.consumed_input_bytes, expected_consumed);
            assert!(decoded.candidates.iter().any(|c| c.text == expected_symbol));
        }
    }

    #[test]
    fn dynamic_slash_subtitles_align_at_exact_cap_and_skip_duplicate_custom_phrases() {
        let clock = crate::dynamic_companions::LocalDateTimeSnapshot::from_unix_secs(
            1_797_469_530,
            480,
        );
        // 1. Exact cap == 3 for `/date`: all 3 dynamic candidates must keep their subtitles.
        let (cands, subs) = query_slash_candidates_with_subtitles_at(
            "/date",
            3,
            true,
            &[],
            None,
            0,
            true,
            clock,
        );
        assert_eq!(cands.len(), 3);
        assert_eq!(subs.len(), 3);
        for cand in &cands {
            assert!(
                subs.iter().any(|(id, _)| *id == cand.stable_id),
                "missing subtitle for {}",
                cand.text
            );
        }

        // 2. Duplicate custom phrase matching the first dynamic `/date` text must NOT emit an
        //    orphan subtitle ID that has no matching candidate in `cands`.
        let custom = [Phrase {
            code: "/date".to_owned(),
            text: clock.date_iso(),
        }];
        let (cands_dup, subs_dup) = query_slash_candidates_with_subtitles_at(
            "/date",
            8,
            true,
            &custom,
            None,
            0,
            true,
            clock,
        );
        assert_eq!(cands_dup.len(), 3);
        assert_eq!(subs_dup.len(), 2);
        for (sub_id, _) in &subs_dup {
            assert!(
                cands_dup.iter().any(|c| c.stable_id == *sub_id),
                "orphan subtitle id {sub_id}"
            );
        }
    }
}
