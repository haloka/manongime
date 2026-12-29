//! One mistyped key in an input that no longer splits into pinyin (rule T, docs/132).
//!
//! A missed, extra, swapped or neighbouring key leaves most inputs impossible to split
//! (`routishng`, `woxinagqu`). The lexicon's own repair runs only up to 14 letters and ranks its
//! result by dictionary weights alone; past 14 letters only the leading part that splits is
//! shown. When the typed input neither splits nor ends in a syllable that is still being typed,
//! every single edit near the point where it stops splitting is tried, and each one whose result
//! splits is a repair. The Host decodes the chosen repair exactly as if it had been typed cleanly
//! and maps the consumed bytes back to what was typed (as for one repeated key, rule A).

use ime_ipc_protocol::{
    DecodeCandidatePayload, DecodeCorrectionKind, DecodeResolutionKind, DecodeResponsePayload,
};
use ime_lexicon::Lexicon;

/// Shortest typed input that is repaired.
const MIN_INPUT_BYTES: usize = 4;

/// Edits are tried from this many letters before the point where the typed input stops
/// splitting to this many after it (the validation typo cases put 99% of true edits there).
const WINDOW_BEFORE: usize = 3;
const WINDOW_AFTER: usize = 4;

/// The lexicon reads each repair over this many segmentations with this beam before the
/// character model scores its best reading: on the validation typo cases one segmentation and a
/// beam of 4 chose exactly as well as 32 and 8, at a fraction of the time (docs/132).
pub const FEATURE_PATHS: usize = 1;
pub const FEATURE_BEAM: usize = 4;

/// Natural-log probability units charged per 100 of edit cost (validation typo cases, docs/132).
const COST_WEIGHT: f64 = 4.0;

/// The runner-up is decoded in full too when its score is within this of the leader's.
pub const SECOND_DECODE_GAP: f64 = 6.0;

/// A repair's score: the character model's log probability of its reading after the context,
/// less its edit cost.
pub fn score(log_probability: f64, edit: Edit) -> f64 {
    log_probability - COST_WEIGHT * f64::from(edit.cost()) / 100.0
}

#[must_use]
pub fn is_syllable_nasal_omission(raw: &str, position: usize, edit: Edit) -> bool {
    if edit != Edit::Missed(b'g') {
        return false;
    }
    let bytes = raw.as_bytes();
    if position > bytes.len() {
        return false;
    }
    if position >= 2
        && bytes[position - 1] == b'n'
        && matches!(bytes[position - 2], b'a' | b'e' | b'i')
    {
        return bytes
            .get(position)
            .is_none_or(|&next| !matches!(next, b'a' | b'e' | b'i' | b'o' | b'u' | b'v'));
    }
    // Inserting `g` directly after an existing syllable-initial `g` (e.g., `xian|guan` vs
    // `xiang|uan`) produces the identical repaired spelling.
    position >= 3
        && bytes[position - 1] == b'g'
        && bytes[position - 2] == b'n'
        && matches!(bytes[position - 3], b'a' | b'e' | b'i')
}

#[must_use]
pub fn effective_cost(raw: &str, repair: &Repair) -> u16 {
    if is_syllable_nasal_omission(raw, repair.position, repair.edit) {
        95
    } else {
        repair.edit.cost()
    }
}

#[must_use]
pub fn contextual_score(raw: &str, log_probability: f64, repair: &Repair) -> f64 {
    log_probability - COST_WEIGHT * f64::from(effective_cost(raw, repair)) / 100.0
}

/// The QWERTY neighbours used by the lexicon's own repair (`ime_pinyin`).
fn keyboard_neighbors(character: u8) -> &'static [u8] {
    match character {
        b'q' => b"wa",
        b'w' => b"qase",
        b'e' => b"wsdr",
        b'r' => b"edft",
        b't' => b"rfgy",
        b'y' => b"tghu",
        b'u' => b"yhji",
        b'i' => b"ujko",
        b'o' => b"iklp",
        b'p' => b"ol",
        b'a' => b"qwzs",
        b's' => b"weadzx",
        b'd' => b"erfsxc",
        b'f' => b"rtgdvc",
        b'g' => b"tyfhvb",
        b'h' => b"yugjbn",
        b'j' => b"uihknm",
        b'k' => b"iojlm",
        b'l' => b"opk",
        b'z' => b"asx",
        b'x' => b"sdzc",
        b'c' => b"dfxv",
        b'v' => b"fgbc",
        b'b' => b"ghvn",
        b'n' => b"hjbm",
        b'm' => b"jkn",
        _ => b"",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    /// The typed letter at `position` is an extra key.
    Extra,
    /// A key was missed: the repair has this letter at `position`.
    Missed(u8),
    /// The typed letters at `position` and `position + 1` are in the wrong order.
    Swapped,
    /// The typed letter at `position` is a neighbouring key of this one.
    Neighbor(u8),
    /// Mandarin orthographic `u`/`v` confusion (`v -> u` on isolated `v`, or `lu <-> lv`, `nu <-> nv`).
    UvConfusion(u8),
}

impl Edit {
    /// The lexicon's correction costs (`ime_pinyin::CorrectionKind::cost` / `ORTHOGRAPHIC_UV_COST`).
    pub fn cost(self) -> u16 {
        match self {
            Self::UvConfusion(_) => ime_pinyin::ORTHOGRAPHIC_UV_COST,
            Self::Neighbor(_) => 100,
            Self::Swapped => 105,
            Self::Missed(_) => 110,
            Self::Extra => 180,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Extra => "extra",
            Self::Missed(_) => "missed",
            Self::Swapped => "swapped",
            Self::Neighbor(_) => "neighbor",
            Self::UvConfusion(_) => "uv",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repair {
    pub corrected: String,
    pub edit: Edit,
    /// Index in the typed input (see `Edit`).
    pub position: usize,
    /// Bytes of the typed input that split before the edit (`Lexicon::exact_prefix_bytes`).
    pub stop: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct RepairEnumOptions {
    pub min_input_bytes: usize,
    pub min_corrected_bytes: usize,
    pub allow_missed: bool,
    pub allow_extra: bool,
    pub allow_swapped: bool,
    pub allow_neighbor: bool,
}

impl RepairEnumOptions {
    pub const STANDARD: Self = Self {
        min_input_bytes: MIN_INPUT_BYTES,
        min_corrected_bytes: MIN_INPUT_BYTES - 1,
        allow_missed: true,
        allow_extra: true,
        allow_swapped: true,
        allow_neighbor: true,
    };

    pub const COMPLETION_TAIL: Self = Self {
        min_input_bytes: 5,
        min_corrected_bytes: 5,
        allow_missed: true,
        allow_extra: false,
        allow_swapped: true,
        allow_neighbor: true,
    };

    pub const SHORT_STRUCTURED: Self = Self {
        min_input_bytes: 3,
        min_corrected_bytes: 2,
        allow_missed: true,
        allow_extra: true,
        allow_swapped: true,
        allow_neighbor: true,
    };
}

pub fn splits(lexicon: &Lexicon, input: &str) -> bool {
    lexicon
        .segment(input, 1)
        .is_ok_and(|paths| !paths.is_empty())
}

/// Plain letters that neither split into pinyin nor end in a syllable still being typed.
pub fn broken(lexicon: &Lexicon, raw: &str) -> bool {
    raw.len() >= MIN_INPUT_BYTES
        && raw.bytes().all(|byte| byte.is_ascii_lowercase())
        && !splits(lexicon, raw)
        && !lexicon.ends_in_unfinished_syllable(raw)
}

/// All valid single-key repairs of `raw` across `[first..=last]` that split cleanly.
pub fn repairs_in_range(
    lexicon: &Lexicon,
    raw: &str,
    first: usize,
    last: usize,
) -> Vec<Repair> {
    repairs_in_range_with_options(lexicon, raw, first, last, RepairEnumOptions::STANDARD)
}

/// All valid single-key repairs of `raw` across `[first..=last]` under `options`.
pub fn repairs_in_range_with_options(
    lexicon: &Lexicon,
    raw: &str,
    first: usize,
    last: usize,
    options: RepairEnumOptions,
) -> Vec<Repair> {
    let stop = lexicon.exact_prefix_bytes(raw);
    repairs_in_range_with_stop_and_options(lexicon, raw, first, last, stop, options)
}

/// Every single edit in the window whose result splits, cheapest edit first for each result,
/// then nearest the stop point.
pub fn repairs(lexicon: &Lexicon, raw: &str) -> Vec<Repair> {
    let bytes = raw.as_bytes();
    let stop = lexicon.exact_prefix_bytes(raw);
    let first = stop.saturating_sub(WINDOW_BEFORE);
    let last = (stop + WINDOW_AFTER).min(bytes.len());
    repairs_in_range_with_stop_and_options(
        lexicon,
        raw,
        first,
        last,
        stop,
        RepairEnumOptions::STANDARD,
    )
}

fn repairs_in_range_with_stop_and_options(
    lexicon: &Lexicon,
    raw: &str,
    first: usize,
    last: usize,
    stop: usize,
    options: RepairEnumOptions,
) -> Vec<Repair> {
    let bytes = raw.as_bytes();
    if bytes.len() < options.min_input_bytes
        || !bytes.iter().all(|byte| byte.is_ascii_lowercase())
    {
        return Vec::new();
    }
    let first = first.min(bytes.len());
    let last = last.min(bytes.len());
    if first > last {
        return Vec::new();
    }
    let mut edits = Vec::<(Vec<u8>, Edit, usize)>::new();
    for position in first..=last {
        if options.allow_missed {
            for letter in b'a'..=b'z' {
                let mut corrected = bytes.to_vec();
                corrected.insert(position, letter);
                edits.push((corrected, Edit::Missed(letter), position));
            }
        }
        if position >= bytes.len() {
            continue;
        }
        if options.allow_extra {
            let mut corrected = bytes.to_vec();
            corrected.remove(position);
            edits.push((corrected, Edit::Extra, position));
        }
        if options.allow_swapped
            && position + 1 < bytes.len()
            && bytes[position] != bytes[position + 1]
        {
            let mut corrected = bytes.to_vec();
            corrected.swap(position, position + 1);
            edits.push((corrected, Edit::Swapped, position));
        }
        if options.allow_neighbor {
            // Layer-2 isolated `v -> u` orthographic correction (never at byte 0 so leading `v`
            // special mode is untouched), priced below generic QWERTY neighbors (`60 < 100`).
            // Skip redundant `v -> u` inside `lve`/`nve` unless followed by `r`/`n` (`lver -> luer`,
            // `lven -> luen`), because Layer 1 canonicalizes plain `lue`/`nue` back to `lve`/`nve`.
            if position > 0 && bytes[position] == b'v' {
                let redundant_ve = matches!(bytes[position - 1], b'l' | b'n')
                    && bytes.get(position + 1) == Some(&b'e')
                    && !matches!(bytes.get(position + 2), Some(b'r' | b'n'));
                if !redundant_ve {
                    let mut corrected = bytes.to_vec();
                    corrected[position] = b'u';
                    edits.push((corrected, Edit::UvConfusion(b'u'), position));
                }
            }
            for &neighbor in keyboard_neighbors(bytes[position]) {
                let mut corrected = bytes.to_vec();
                corrected[position] = neighbor;
                edits.push((corrected, Edit::Neighbor(neighbor), position));
            }
        }
    }
    edits.sort_by_key(|(_, edit, position)| (edit.cost(), position.abs_diff(stop), *position));
    let mut found = Vec::<Repair>::new();
    for (corrected, edit, position) in edits {
        let Ok(corrected) = String::from_utf8(corrected) else {
            continue;
        };
        if corrected.len() < options.min_corrected_bytes
            || found.iter().any(|repair| repair.corrected == corrected)
            || !splits(lexicon, &corrected)
        {
            continue;
        }
        found.push(Repair {
            corrected,
            edit,
            position,
            stop,
        });
    }
    found
}

/// Generates single-syllable `lu <-> lv` and `nu <-> nv` orthographic swaps along the exact
/// syllable boundaries of `term_pinyin` for a complete lowercase `raw` input (Layer 3).
///
/// Never alters a leading `v` or non-`lu`/`lv`/`nu`/`nv` syllables, and returns empty when `raw`
/// does not align byte-for-byte with `term_pinyin`.
pub fn uv_ambiguous_repairs(
    lexicon: &Lexicon,
    raw: &str,
    term_pinyin: &[String],
) -> Vec<Repair> {
    const MIN_UV_BYTES: usize = 4;
    const MAX_UV_BYTES: usize = 24;
    if !(MIN_UV_BYTES..=MAX_UV_BYTES).contains(&raw.len())
        || !raw.bytes().all(|byte| byte.is_ascii_lowercase())
    {
        return Vec::new();
    }
    let raw_bytes = raw.as_bytes();
    let mut byte_pos = 0_usize;
    let mut swap_positions = Vec::<(usize, u8)>::new();
    for tp in term_pinyin {
        for syl in tp.split_ascii_whitespace() {
            let end = byte_pos.saturating_add(syl.len());
            if end > raw_bytes.len() {
                return Vec::new();
            }
            if &raw_bytes[byte_pos..end] == syl.as_bytes() {
                match syl {
                    "lu" | "nu" => swap_positions.push((byte_pos + 1, b'v')),
                    "lv" | "nv" => swap_positions.push((byte_pos + 1, b'u')),
                    _ => {}
                }
            }
            byte_pos = end;
        }
    }
    if byte_pos != raw_bytes.len() || swap_positions.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::with_capacity(swap_positions.len());
    for (position, replacement) in swap_positions {
        let mut corrected = raw_bytes.to_vec();
        corrected[position] = replacement;
        let Ok(corrected) = String::from_utf8(corrected) else {
            continue;
        };
        if found.iter().any(|repair: &Repair| repair.corrected == corrected)
            || !splits(lexicon, &corrected)
        {
            continue;
        }
        found.push(Repair {
            corrected,
            edit: Edit::UvConfusion(replacement),
            position,
            stop: position,
        });
    }
    found
}

fn is_demonstrative_prefix(term: &str) -> bool {
    matches!(term, "这" | "那" | "每" | "哪" | "各" | "某" | "第")
}

fn is_numeral_term(term: &str) -> bool {
    matches!(
        term,
        "一" | "二"
            | "两"
            | "三"
            | "四"
            | "五"
            | "六"
            | "七"
            | "八"
            | "九"
            | "十"
            | "百"
            | "千"
            | "万"
            | "几"
            | "半"
    )
}

fn is_builtin_classifier(term: &str) -> bool {
    matches!(
        term,
        "个" | "位"
            | "名"
            | "条"
            | "项"
            | "列"
            | "行"
            | "栏"
            | "格"
            | "张"
            | "页"
            | "篇"
            | "章"
            | "节"
            | "段"
            | "句"
            | "本"
            | "册"
            | "部"
            | "卷"
            | "份"
            | "批"
            | "组"
            | "套"
            | "件"
            | "块"
            | "种"
            | "类"
            | "次"
            | "遍"
            | "回"
            | "趟"
            | "场"
            | "层"
            | "座"
            | "栋"
            | "间"
            | "家"
            | "处"
            | "所"
            | "台"
            | "辆"
            | "艘"
            | "架"
            | "支"
            | "根"
            | "棵"
            | "朵"
            | "只"
            | "头"
            | "匹"
            | "双"
            | "对"
            | "天"
            | "周"
            | "年"
            | "岁"
            | "秒"
            | "分"
            | "倍"
            | "成"
            | "元"
            | "角"
    )
}

/// Counts single-syllable terms (excluding cohesive `[Dem +] Num + Clf` phrases) and computes
/// the `[first, last]` byte window spanning them, padded by 2 bytes on each side. Returns
/// `(total_syllables, single_syllable_terms, first, last)`.
pub fn soft_typo_window(
    raw: &str,
    text: &str,
    term_pinyin: &[String],
    extra_classifier: impl Fn(&str, &str) -> bool,
) -> (usize, usize, usize, usize) {
    let (total_syllables, fragments) =
        soft_typo_fragments(raw, text, term_pinyin, extra_classifier);
    let first = fragments.iter().map(|&(start, _)| start).min();
    let last = fragments.iter().map(|&(_, end)| end).max();
    match (first, last) {
        (Some(first), Some(last)) => (
            total_syllables,
            fragments.len(),
            first.saturating_sub(2),
            (last + 2).min(raw.len()),
        ),
        _ => (total_syllables, 0, 0, 0),
    }
}

/// Whether `repair` changes only letters of the single-syllable fragments (typed byte ranges from
/// [`soft_typo_fragments`]): a missed key may go at a fragment's edge, every other edit must
/// change a fragment's own letters. A repair inside a word the reading already has (盖子 of
/// 两头的盖子都 into 孩子) is not the accidental split the soft repair is for (docs/155 review).
pub fn touches_only_fragments(repair: &Repair, fragments: &[(usize, usize)]) -> bool {
    let inside = |byte: usize| fragments.iter().any(|&(start, end)| (start..end).contains(&byte));
    match repair.edit {
        Edit::Missed(_) => fragments
            .iter()
            .any(|&(start, end)| (start..=end).contains(&repair.position)),
        Edit::Extra | Edit::Neighbor(_) | Edit::UvConfusion(_) => inside(repair.position),
        Edit::Swapped => inside(repair.position) && inside(repair.position + 1),
    }
}

/// The typed byte ranges of the single-syllable terms of a reading, without cohesive
/// `[Dem +] Num + Clf` phrases, and the reading's syllable count.
pub fn soft_typo_fragments(
    raw: &str,
    text: &str,
    term_pinyin: &[String],
    extra_classifier: impl Fn(&str, &str) -> bool,
) -> (usize, Vec<(usize, usize)>) {
    let mut total_syllables = 0_usize;
    let mut byte_pos = 0_usize;
    let mut raw_terms = Vec::with_capacity(term_pinyin.len());
    for tp in term_pinyin {
        let syl_count = tp.split_ascii_whitespace().count();
        let tp_bytes = tp.bytes().filter(|b| !b.is_ascii_whitespace()).count();
        let start = byte_pos;
        let end = (byte_pos + tp_bytes).min(raw.len());
        total_syllables += syl_count;
        raw_terms.push((syl_count, start, end));
        byte_pos = end;
    }

    let mut char_offsets: Vec<usize> = text.char_indices().map(|(idx, _)| idx).collect();
    char_offsets.push(text.len());
    let aligned = char_offsets.len().saturating_sub(1) == total_syllables;

    let mut terms = Vec::with_capacity(raw_terms.len());
    let mut char_pos = 0_usize;
    for (syl_count, start, end) in raw_terms {
        let slice = if aligned && syl_count > 0 {
            &text[char_offsets[char_pos]..char_offsets[char_pos + syl_count]]
        } else {
            ""
        };
        char_pos += syl_count;
        terms.push((syl_count, start, end, slice));
    }

    let is_clf = |num: &str, clf: &str| {
        !is_numeral_term(clf) && (is_builtin_classifier(clf) || extra_classifier(num, clf))
    };

    let mut fragments = Vec::new();
    let mut i = 0_usize;
    while i < terms.len() {
        if i + 2 < terms.len()
            && terms[i].0 == 1
            && terms[i + 1].0 == 1
            && terms[i + 2].0 == 1
            && is_demonstrative_prefix(terms[i].3)
            && is_numeral_term(terms[i + 1].3)
            && is_clf(terms[i + 1].3, terms[i + 2].3)
        {
            i += 3;
        } else if i + 1 < terms.len()
            && terms[i].0 == 1
            && terms[i + 1].0 == 1
            && is_numeral_term(terms[i].3)
            && is_clf(terms[i].3, terms[i + 1].3)
        {
            i += 2;
        } else if terms[i].0 == 1 {
            fragments.push((terms[i].1, terms[i].2));
            i += 1;
        } else {
            i += 1;
        }
    }
    (total_syllables, fragments)
}

/// Inserts `lit_top` at row #2 (index 1), deduplicating later rows with identical text; on
/// `Decoded` responses complete rows past three on the first page (`page_size`) move to the start
/// of the second page, so the first page keeps rows that take part of the input and nothing is
/// deleted; then keeps the `max_candidates` bound and renumbers `base_rank`.
pub fn preserve_literal_second_row(
    response: &mut DecodeResponsePayload,
    lit_top: &DecodeCandidatePayload,
    max_candidates: usize,
    page_size: usize,
) {
    let first_text = response.candidates.first().map(|c| c.text.as_str());
    if first_text == Some(lit_top.text.as_str()) {
        return;
    }
    if let Some(existing_pos) = response
        .candidates
        .iter()
        .position(|c| c.text == lit_top.text)
    {
        if existing_pos == 1 {
            return;
        }
        response.candidates.remove(existing_pos);
    }
    let insert_at = 1.min(response.candidates.len());
    response.candidates.insert(insert_at, lit_top.clone());
    if response.resolution == DecodeResolutionKind::Decoded {
        let full_bytes = response.consumed_input_bytes;
        let mut moved = Vec::new();
        let mut full_seen = 0_usize;
        let mut idx = 0_usize;
        while idx < response.candidates.len() && idx < page_size {
            if response.candidates[idx].consumed_input_bytes == full_bytes {
                full_seen += 1;
                if full_seen > 3 {
                    moved.push(response.candidates.remove(idx));
                    continue;
                }
            }
            idx += 1;
        }
        let at = page_size.min(response.candidates.len());
        for (offset, row) in moved.into_iter().enumerate() {
            response.candidates.insert(at + offset, row);
        }
    }
    if max_candidates >= 2 {
        response.candidates.truncate(max_candidates);
    }
    for (index, candidate) in response.candidates.iter_mut().enumerate() {
        candidate.base_rank = u8::try_from(index).unwrap_or(u8::MAX);
    }
}

impl Repair {
    /// Bytes of the typed input covered by the first `bytes` of the repair; `None` for a span
    /// that ends between two swapped letters.
    pub fn typed_bytes(&self, bytes: usize) -> Option<usize> {
        let p = self.position;
        match self.edit {
            // A span that reaches the extra letter also covers it.
            Edit::Extra => Some(if bytes >= p { bytes + 1 } else { bytes }),
            Edit::Missed(_) => Some(if bytes > p { bytes - 1 } else { bytes }),
            Edit::Swapped => (bytes != p + 1).then_some(bytes),
            Edit::Neighbor(_) | Edit::UvConfusion(_) => Some(bytes),
        }
    }

    /// The typed span of the repaired syllables the edit touches, and those syllables: for an
    /// extra letter the syllable ending at or after it (the letter is covered), for a swap both
    /// letters' syllables, otherwise the syllable holding the edited letter.
    fn touched(&self, lexicon: &Lexicon, typed_len: usize) -> Option<(usize, usize, String)> {
        let path = lexicon
            .segment(&self.corrected, 1)
            .ok()?
            .into_iter()
            .next()?;
        let p = self.position;
        let last = if self.edit == Edit::Swapped { p + 1 } else { p };
        let mut start = 0;
        let mut span: Option<(usize, usize)> = None;
        let mut syllables = String::new();
        for syllable in path {
            let end = start + syllable.len();
            let touches = match self.edit {
                Edit::Extra => end >= p,
                _ => p < end && start <= last,
            };
            if touches {
                span = Some((span.map_or(start, |(first, _)| first), end));
                syllables.push_str(&syllable);
                if self.edit == Edit::Extra || end > last {
                    break;
                }
            }
            start = end;
        }
        let (start, end) = span?;
        let (start, end) = match self.edit {
            Edit::Extra => (start, end + 1),
            Edit::Missed(_) => (start, end - 1),
            Edit::Swapped | Edit::Neighbor(_) | Edit::UvConfusion(_) => (start, end),
        };
        let end = end.min(typed_len);
        let (start, end) = if start < end {
            (start, end)
        } else if start < typed_len {
            (start, start + 1)
        } else {
            (typed_len.checked_sub(1)?, typed_len)
        };
        Some((start, end, syllables))
    }

    /// Maps a decode of the repair back to the typed input. Rows whose span ends between two
    /// swapped letters are dropped. Returns false when the response cannot be mapped.
    pub fn map_back(
        &self,
        lexicon: &Lexicon,
        typed_len: usize,
        response: &mut DecodeResponsePayload,
    ) -> bool {
        let map = |bytes: u16| {
            self.typed_bytes(usize::from(bytes))
                .map(|typed| typed.min(typed_len))
                .and_then(|typed| u16::try_from(typed).ok())
        };
        let Some(consumed) = map(response.consumed_input_bytes) else {
            return false;
        };
        response.consumed_input_bytes = consumed;
        response.candidates.retain_mut(|candidate| {
            map(candidate.consumed_input_bytes).is_some_and(|typed| {
                candidate.consumed_input_bytes = typed;
                typed > 0
            })
        });
        if response.candidates.is_empty() {
            return false;
        }
        for (index, candidate) in response.candidates.iter_mut().enumerate() {
            candidate.base_rank = u8::try_from(index).unwrap_or(u8::MAX);
        }
        if let Some(mut preview) = response.rerank_preview.take() {
            preview.candidates.retain_mut(|candidate| {
                map(candidate.consumed_input_bytes).is_some_and(|typed| {
                    candidate.consumed_input_bytes = typed;
                    typed > 0
                })
            });
            for (index, candidate) in preview.candidates.iter_mut().enumerate() {
                candidate.base_rank = u8::try_from(index).unwrap_or(u8::MAX);
            }
            response.rerank_preview = (!preview.candidates.is_empty())
                .then(|| crate::repeated_key::rank_in(preview, &response.candidates));
        }
        if response.correction != DecodeCorrectionKind::None {
            match (map(response.correction_start), map(response.correction_end)) {
                (Some(start), Some(end)) if start < end => {
                    response.correction_start = start;
                    response.correction_end = end;
                    return true;
                }
                _ => {}
            }
        }
        let Some((typed_start, typed_end, syllables)) = self.touched(lexicon, typed_len) else {
            response.correction = DecodeCorrectionKind::None;
            response.correction_start = 0;
            response.correction_end = 0;
            response.corrected_syllable = String::new();
            return true;
        };
        response.correction = match self.edit {
            Edit::Neighbor(_) | Edit::UvConfusion(_) => DecodeCorrectionKind::KeyboardNeighbor,
            // Protocol v1 has no kind for an extra, missed or swapped key; the resolver reports
            // the first two as `MissingLetter`, and the TIP labels it by the change in length.
            _ => DecodeCorrectionKind::MissingLetter,
        };
        response.correction_start = u16::try_from(typed_start).unwrap_or(u16::MAX);
        response.correction_end = u16::try_from(typed_end).unwrap_or(u16::MAX);
        response.corrected_syllable = syllables;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_ipc_protocol::{
        DECODER_SCHEMA_VERSION, DecodeCandidatePayload, DecodeResolutionKind, DecodeStatus,
        LEXICON_SCHEMA_VERSION,
    };

    fn fixture() -> Lexicon {
        let entries = [
            ("肉体", "rou ti"),
            ("上", "shang"),
            ("生", "sheng"),
            ("我", "wo"),
            ("想", "xiang"),
            ("去", "qu"),
            ("西", "xi"),
            ("那", "na"),
        ]
        .map(|(term, pinyin)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight: 100.0,
        });
        Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode")).expect("open")
    }

    fn row(stable_id: u64, text: &str, bytes: u16) -> DecodeCandidatePayload {
        DecodeCandidatePayload {
            stable_id,
            text: text.into(),
            score: 1.0,
            base_rank: 0,
            consumed_input_bytes: bytes,
        }
    }

    fn response(bytes: u16, candidates: Vec<DecodeCandidatePayload>) -> DecodeResponsePayload {
        DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Decoded,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 1,
            elapsed_us: 0,
            engine_generation_id: [1; 32],
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: bytes,
            candidates,
            candidate_subtitles: Vec::new(),
        }
    }

    fn find(lexicon: &Lexicon, raw: &str, corrected: &str) -> Repair {
        repairs(lexicon, raw)
            .into_iter()
            .find(|repair| repair.corrected == corrected)
            .expect("repair")
    }

    #[test]
    fn only_inputs_that_neither_split_nor_end_in_an_unfinished_syllable_are_broken() {
        let lexicon = fixture();
        assert!(broken(&lexicon, "routishng"));
        assert!(!broken(&lexicon, "routishang"));
        // Still typing shang or sheng.
        assert!(!broken(&lexicon, "routish"));
        assert!(!broken(&lexicon, "Routishng"));
        assert!(!broken(&lexicon, "rot"));
    }

    #[test]
    fn repairs_are_the_single_edits_near_the_stop_whose_result_splits() {
        let lexicon = fixture();
        let found = repairs(&lexicon, "routishng");
        assert!(found.iter().all(|repair| splits(&lexicon, &repair.corrected)));
        let shang = find(&lexicon, "routishng", "routishang");
        assert_eq!((shang.edit, shang.position, shang.stop), (Edit::Missed(b'a'), 7, 5));
        assert!(found.iter().any(|repair| repair.corrected == "routisheng"));
        // The cheaper edit is kept when two give the same result.
        let mut seen = std::collections::BTreeSet::new();
        assert!(found.iter().all(|repair| seen.insert(repair.corrected.clone())));
    }

    #[test]
    fn a_missed_key_maps_back_with_its_syllable_as_the_correction() {
        let lexicon = fixture();
        let repair = find(&lexicon, "routishng", "routishang");
        let mut decoded = response(10, vec![row(1, "肉体上", 10), row(2, "肉体", 5)]);
        assert!(repair.map_back(&lexicon, 9, &mut decoded));
        assert_eq!(decoded.consumed_input_bytes, 9);
        assert_eq!(
            decoded.candidates.iter().map(|c| c.consumed_input_bytes).collect::<Vec<_>>(),
            [9, 5]
        );
        assert_eq!(decoded.correction, DecodeCorrectionKind::MissingLetter);
        assert_eq!((decoded.correction_start, decoded.correction_end), (5, 9));
        assert_eq!(decoded.corrected_syllable, "shang");
        decoded.encode().expect("valid response");
    }

    #[test]
    fn an_extra_key_is_covered_by_the_syllable_that_reaches_it() {
        let lexicon = fixture();
        assert!(broken(&lexicon, "routisahang"));
        let repair = find(&lexicon, "routisahang", "routishang");
        assert_eq!((repair.edit, repair.position), (Edit::Extra, 6));
        let mut decoded = response(10, vec![row(1, "肉体上", 10), row(2, "肉体", 5)]);
        assert!(repair.map_back(&lexicon, 11, &mut decoded));
        assert_eq!(decoded.candidates[0].consumed_input_bytes, 11);
        assert_eq!((decoded.correction_start, decoded.correction_end), (5, 11));
        decoded.encode().expect("valid response");
    }

    #[test]
    fn a_swap_drops_rows_that_end_between_the_swapped_letters() {
        let lexicon = fixture();
        let repair = find(&lexicon, "woxinagqu", "woxiangqu");
        assert_eq!((repair.edit, repair.position), (Edit::Swapped, 4));
        let mut decoded = response(
            9,
            vec![row(1, "我想去", 9), row(2, "我瞎", 5), row(3, "我想", 7), row(4, "我", 2)],
        );
        assert!(repair.map_back(&lexicon, 9, &mut decoded));
        assert_eq!(
            decoded.candidates.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(),
            ["我想去", "我想", "我"]
        );
        assert!(decoded
            .candidates
            .iter()
            .enumerate()
            .all(|(index, c)| usize::from(c.base_rank) == index));
        assert_eq!((decoded.correction_start, decoded.correction_end), (2, 7));
        assert_eq!(decoded.corrected_syllable, "xiang");
        decoded.encode().expect("valid response");
    }

    fn repair(corrected: &str, edit: Edit, position: usize) -> Repair {
        Repair {
            corrected: corrected.into(),
            edit,
            position,
            stop: 0,
        }
    }

    #[test]
    fn typed_bytes_follow_each_edit() {
        // routishng -> routishang: `a` inserted at 7.
        let missed = repair("routishang", Edit::Missed(b'a'), 7);
        assert_eq!(missed.typed_bytes(5), Some(5));
        assert_eq!(missed.typed_bytes(7), Some(7));
        assert_eq!(missed.typed_bytes(10), Some(9));
        // haiishi -> haishi: the extra `i` at 3 is covered once a span reaches it.
        let extra = repair("haishi", Edit::Extra, 3);
        assert_eq!(extra.typed_bytes(2), Some(2));
        assert_eq!(extra.typed_bytes(3), Some(4));
        assert_eq!(extra.typed_bytes(6), Some(7));
        // xinag -> xiang: a span ending between the swapped letters has no typed equivalent.
        let swapped = repair("xiang", Edit::Swapped, 2);
        assert_eq!(swapped.typed_bytes(2), Some(2));
        assert_eq!(swapped.typed_bytes(3), None);
        assert_eq!(swapped.typed_bytes(5), Some(5));
        let neighbor = repair("zhong", Edit::Neighbor(b'n'), 3);
        assert_eq!(neighbor.typed_bytes(5), Some(5));
    }

    #[test]
    fn soft_typo_window_finds_henbangxixie_and_rouyishang_repairs() {
        let lex = Lexicon::from_bytes(
            ime_lexicon::encode(
                &[
                    ("很棒", "hen bang", 1000.0),
                    ("谢谢", "xie xie", 1000.0),
                    ("很", "hen", 500.0),
                    ("棒", "bang", 500.0),
                    ("西", "xi", 400.0),
                    ("写", "xie", 400.0),
                    ("肉体", "rou ti", 1000.0),
                    ("上", "shang", 900.0),
                    ("肉", "rou", 500.0),
                    ("以", "yi", 500.0),
                ]
                .map(|(t, p, w)| ime_lexicon::SourceEntry {
                    term: t.into(),
                    pinyin: p.into(),
                    weight: w,
                }),
            )
            .unwrap(),
        )
        .unwrap();
        let (total, singles, first, last) = soft_typo_window(
            "henbangxixie",
            "很棒西写",
            &["hen bang".into(), "xi".into(), "xie".into()],
            |_, _| false,
        );
        assert_eq!((total, singles, first, last), (4, 2, 5, 12));
        let reps = repairs_in_range(&lex, "henbangxixie", first, last);
        assert!(reps.iter().any(|r| r.corrected == "henbangxiexie"));

        let (_, r_singles, r_first, r_last) = soft_typo_window(
            "rouyishang",
            "肉以上",
            &["rou".into(), "yi".into(), "shang".into()],
            |_, _| false,
        );
        assert_eq!(r_singles, 3);
        let r_reps = repairs_in_range(&lex, "rouyishang", r_first, r_last);
        assert!(r_reps.iter().any(|r| r.corrected == "routishang"));

        // Cohesive demonstrative + numeral + classifier ("这三项") is not treated as fragmented.
        assert_eq!(
            soft_typo_window(
                "zhesanxiangjichengdaoyiqi",
                "这三项集成到一起",
                &[
                    "zhe".into(),
                    "san".into(),
                    "xiang".into(),
                    "ji cheng".into(),
                    "dao yi qi".into(),
                ],
                |_, _| false,
            ),
            (8, 0, 0, 0)
        );
        assert_eq!(
            soft_typo_window(
                "dishisatiao",
                "的是撒条",
                &["de".into(), "shi".into(), "sa".into(), "tiao".into()],
                |_, _| false,
            )
            .1,
            4
        );
    }

    #[test]
    fn soft_repairs_stay_inside_single_syllable_fragments() {
        let lex = Lexicon::from_bytes(
            ime_lexicon::encode(
                &[
                    ("两头", "liang tou", 1000.0),
                    ("的", "de", 1000.0),
                    ("盖子", "gai zi", 800.0),
                    ("孩子", "hai zi", 5000.0),
                    ("都", "dou", 900.0),
                    ("很棒", "hen bang", 1000.0),
                    ("谢谢", "xie xie", 1000.0),
                    ("西", "xi", 400.0),
                    ("写", "xie", 400.0),
                ]
                .map(|(t, p, w)| ime_lexicon::SourceEntry {
                    term: t.into(),
                    pinyin: p.into(),
                    weight: w,
                }),
            )
            .unwrap(),
        )
        .unwrap();
        // 两头|的|盖子|都: only 的 and 都 are fragments, so 盖子 → 孩子 is out of reach.
        let (_, fragments) = soft_typo_fragments(
            "liangtoudegaizidou",
            "两头的盖子都",
            &["liang tou".into(), "de".into(), "gai zi".into(), "dou".into()],
            |_, _| false,
        );
        assert_eq!(fragments, [(8, 10), (15, 18)]);
        let reps = repairs_in_range(&lex, "liangtoudegaizidou", 6, 18);
        let haizi = reps
            .iter()
            .find(|r| r.corrected == "liangtoudehaizidou")
            .expect("the neighbouring-key repair splits");
        assert!(!touches_only_fragments(haizi, &fragments));
        // 很棒|西|写: the missed e after xi lies on a fragment's edge.
        let (_, fragments) = soft_typo_fragments(
            "henbangxixie",
            "很棒西写",
            &["hen bang".into(), "xi".into(), "xie".into()],
            |_, _| false,
        );
        let reps = repairs_in_range(&lex, "henbangxixie", 5, 12);
        let xiexie = reps
            .iter()
            .find(|r| r.corrected == "henbangxiexie")
            .expect("the missed-key repair splits");
        assert!(touches_only_fragments(xiexie, &fragments));
    }

    #[test]
    fn preserve_literal_second_row_places_literal_at_index_one_without_duplicates() {
        let mut resp = response(
            12,
            vec![
                row(1, "很棒谢谢", 12),
                row(2, "很棒写写", 12),
                row(3, "很棒夕写", 12),
                row(4, "很棒", 7),
            ],
        );
        let lit = row(5, "很棒西写", 12);
        preserve_literal_second_row(&mut resp, &lit, 5, 5);
        let texts: Vec<(&str, u16)> = resp
            .candidates
            .iter()
            .map(|c| (c.text.as_str(), c.consumed_input_bytes))
            .collect();
        // The fourth complete row moves past the first page's partial row; nothing is deleted.
        assert_eq!(
            texts,
            [
                ("很棒谢谢", 12),
                ("很棒西写", 12),
                ("很棒写写", 12),
                ("很棒", 7),
                ("很棒夕写", 12)
            ]
        );
        for (i, c) in resp.candidates.iter().enumerate() {
            assert_eq!(usize::from(c.base_rank), i);
        }
    }

    #[test]
    fn phase3c_enum_options_and_nasal_omission_cost_work_without_truncating_completions() {
        let entries = [
            ("月", "yue", 500.0),
            ("一", "yi", 400.0),
            ("饿", "e", 300.0),
            ("泄漏", "xie lou", 400.0),
            ("咯", "lo", 50.0),
            ("学校", "xue xiao", 400.0),
            ("相关", "xiang guan", 500.0),
            ("县官", "xian guan", 200.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode"))
            .expect("open lexicon");
        // Path 3: short 3-byte input `yie` -> `yue` allowed under SHORT_STRUCTURED.
        let short_reps = repairs_in_range_with_options(
            &lex,
            "yie",
            0,
            3,
            RepairEnumOptions::SHORT_STRUCTURED,
        );
        assert!(short_reps.iter().any(|r| r.corrected == "yue"));
        assert!(repairs_in_range(&lex, "yie", 0, 3).is_empty());

        // Path 1: completion tail `xieloy` -> `xielou`, while `xuexiaow` never drops trailing `w`.
        let tail_reps = repairs_in_range_with_options(
            &lex,
            "xieloy",
            3,
            6,
            RepairEnumOptions::COMPLETION_TAIL,
        );
        assert!(tail_reps.iter().any(|r| r.corrected == "xielou"));
        let unfinished_reps = repairs_in_range_with_options(
            &lex,
            "xuexiaow",
            5,
            8,
            RepairEnumOptions::COMPLETION_TAIL,
        );
        assert!(
            unfinished_reps.iter().all(|r| r.corrected != "xuexiao"),
            "COMPLETION_TAIL must never delete an unfinished next-syllable consonant"
        );

        // Path 2: nasal omission `xianguan` -> `xiangguan` at pos 4 costs 95.
        let exact_reps = repairs_in_range(&lex, "xianguan", 0, 8);
        let xg = exact_reps
            .iter()
            .find(|r| r.corrected == "xiangguan")
            .expect("xiangguan missed g repair");
        assert!(is_syllable_nasal_omission("xianguan", xg.position, xg.edit));
        assert_eq!(effective_cost("xianguan", xg), 95);
    }

    #[test]
    fn uv_confusion_repairs_prioritize_isolated_v_and_generate_layer3_swaps_without_leading_v() {
        let entries = [
            ("数据", "shu ju", 500.0),
            ("不用", "bu yong", 500.0),
            ("女用", "nv yong", 200.0),
            ("组排", "zu pai", 400.0),
            ("逻辑", "luo ji", 400.0),
            ("绿色", "lv se", 500.0),
            ("卢瑟", "lu se", 10.0),
            ("女儿", "nv er", 500.0),
            ("努尔", "nu er", 50.0),
            ("再排序", "zai pai xu", 500.0),
            ("排序", "pai xu", 400.0),
            ("杂", "za", 50.0),
            ("再", "zai", 400.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode"))
            .expect("open lexicon");

        // Layer 2: `bvyong` yields `buyong` at cost 60 ahead of QWERTY neighbor `nvyong` (cost 100).
        let bv = repairs(&lex, "bvyong");
        assert_eq!(bv[0].corrected, "buyong");
        assert_eq!(bv[0].edit, Edit::UvConfusion(b'u'));
        assert_eq!(bv[0].edit.cost(), 60);

        let shv = repairs(&lex, "shvju");
        assert_eq!(shv[0].corrected, "shuju");
        assert_eq!(shv[0].edit, Edit::UvConfusion(b'u'));

        let lvo = repairs(&lex, "lvoji");
        assert_eq!(lvo[0].corrected, "luoji");
        assert_eq!(lvo[0].edit, Edit::UvConfusion(b'u'));

        // Leading `v` must never trigger `Edit::UvConfusion`.
        let leading_v = repairs(&lex, "vyong");
        assert!(
            leading_v
                .iter()
                .all(|r| !matches!(r.edit, Edit::UvConfusion(_))),
            "leading v must not produce UvConfusion repair"
        );

        // Redundant `v -> u` inside plain `lve`/`nve` (which Layer 1 maps back to `lve`/`nve`) is
        // skipped in `repairs_in_range`, while `lver -> luer` remains reachable.
        let lex_ve = Lexicon::from_bytes(
            ime_lexicon::encode(
                &[
                    ("策略", "ce lve", 500.0),
                    ("虐待", "nve dai", 500.0),
                    ("鹿儿", "lu er", 300.0),
                ]
                .map(|(t, p, w)| ime_lexicon::SourceEntry {
                    term: t.into(),
                    pinyin: p.into(),
                    weight: w,
                }),
            )
            .unwrap(),
        )
        .unwrap();
        let celve_reps = repairs_in_range(&lex_ve, "celve", 0, 5);
        assert!(
            celve_reps
                .iter()
                .all(|r| !(r.corrected == "celue" && matches!(r.edit, Edit::UvConfusion(_)))),
            "redundant lve->lue UvConfusion edit should be skipped"
        );
        let nvedai_reps = repairs_in_range(&lex_ve, "nvedai", 0, 6);
        assert!(
            nvedai_reps
                .iter()
                .all(|r| !(r.corrected == "nuedai" && matches!(r.edit, Edit::UvConfusion(_)))),
            "redundant nve->nue UvConfusion edit should be skipped"
        );
        let lver_reps = repairs(&lex_ve, "lver");
        assert!(
            lver_reps
                .iter()
                .any(|r| r.corrected == "luer" && r.edit == Edit::UvConfusion(b'u')),
            "lver -> luer should remain reachable"
        );

        // Layer 3: `uv_ambiguous_repairs` swaps `lu <-> lv` and `nu <-> nv` on aligned syllables.
        let luse = uv_ambiguous_repairs(&lex, "luse", &["lu se".into()]);
        assert_eq!(luse.len(), 1);
        assert_eq!(luse[0].corrected, "lvse");
        assert_eq!(luse[0].edit, Edit::UvConfusion(b'v'));
        assert_eq!(luse[0].position, 1);

        let lvse = uv_ambiguous_repairs(&lex, "lvse", &["lv se".into()]);
        assert_eq!(lvse.len(), 1);
        assert_eq!(lvse[0].corrected, "luse");
        assert_eq!(lvse[0].edit, Edit::UvConfusion(b'u'));

        let nuer = uv_ambiguous_repairs(&lex, "nuer", &["nu er".into()]);
        assert_eq!(nuer.len(), 1);
        assert_eq!(nuer[0].corrected, "nver");

        // Short 2-byte `lu` or non-aligned / leading `v` returns empty.
        assert!(uv_ambiguous_repairs(&lex, "lu", &["lu".into()]).is_empty());
        assert!(uv_ambiguous_repairs(&lex, "v123", &["v".into()]).is_empty());

        // Single-fragment `1+2` (`杂|排序`): `soft_typo_fragments` isolates `"za"` (`0..2`), and
        // `repairs_in_range` + `touches_only_fragments` generates `zaipaixu` (`Edit::Missed(b'i')`).
        let (total_syls, frags) = soft_typo_fragments(
            "zapaixu",
            "杂排序",
            &["za".into(), "pai xu".into()],
            |_, _| false,
        );
        assert_eq!(total_syls, 3);
        assert_eq!(frags, vec![(0, 2)]);
        let mut za_reps = repairs_in_range(&lex, "zapaixu", 0, 4);
        za_reps.retain(|r| touches_only_fragments(r, &frags));
        assert!(
            za_reps
                .iter()
                .any(|r| r.corrected == "zaipaixu" && r.edit == Edit::Missed(b'i'))
        );
    }
}
