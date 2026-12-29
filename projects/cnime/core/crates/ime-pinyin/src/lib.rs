#![forbid(unsafe_code)]

pub mod t9;

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

pub use t9::{
    T9Edge, T9EdgeKind, T9Graph, T9SidebarItem, T9SidebarKind, T9SlotConstraint, T9Trie,
    T9Weights, letter_to_t9_digit, pinyin_to_t9_continuous, pinyin_to_t9_digits, t9_edge_allowed,
};

pub const MAX_INPUT_BYTES: usize = 64;
pub const MAX_READING_BYTES: usize = 256;
pub const MAX_SYLLABLES: usize = 64;
pub const MAX_SEGMENTATIONS: usize = 64;
pub const MAX_TABLE_SYLLABLES: usize = 2_048;
pub const MAX_TOLERANT_INPUT_BYTES: usize = 32;
pub const MAX_TOLERANT_PATHS: usize = 64;
pub const MAX_TOLERANT_STATES_PER_OFFSET: usize = 64;
pub const MAX_TOLERANT_EXPANSIONS: usize = 4_096;
pub const MAX_TOLERANT_ALIASES: usize = 131_072;
pub const MAX_JOINT_CORRECTIONS: usize = 2;
pub const MAX_JOINT_EXTRA_LETTERS: usize = 2;
pub const MIN_TOLERANT_INPUT_BYTES: usize = 3;
pub const MIN_JOINT_TWO_CORRECTION_INPUT_BYTES: usize = 6;
pub const MAX_ACTIVE_COMPLETION_PATHS: usize = 32;
pub const MIN_ACTIVE_COMPLETION_INPUT_BYTES: usize = 3;
/// Dedicated low cost for Mandarin orthographic `u`/`v` confusion (e.g. `shv -> shu`,
/// `bv -> bu`, `nu <-> nv`, `lu <-> lv`), strictly cheaper than a generic QWERTY neighbor
/// substitution (`100`) so unambiguous `v -> u` typos are never displaced by unrelated neighbors.
pub const ORTHOGRAPHIC_UV_COST: u16 = 60;
const MIN_TOLERANT_ALIAS_BYTES: usize = 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PinyinErrorKind {
    Empty,
    InputTooLong,
    InvalidCharacter,
    InvalidSyllable,
    TooManySyllables,
    UnknownSyllable,
    CannotSegment,
    InvalidLimit,
    TableTooLarge,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinyinError {
    kind: PinyinErrorKind,
    detail: String,
}

impl PinyinError {
    fn new(kind: PinyinErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }

    #[must_use]
    pub const fn kind(&self) -> PinyinErrorKind {
        self.kind
    }
}

impl fmt::Display for PinyinError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.detail)
    }
}

impl Error for PinyinError {}

#[derive(Clone, Debug, PartialEq)]
pub struct PinyinTable {
    syllables: Vec<String>,
    max_syllable_bytes: usize,
    tolerant_aliases: BTreeMap<String, Vec<TolerantAlias>>,
    max_tolerant_alias_bytes: usize,
    tolerant_aliases_complete: bool,
    t9_trie: T9Trie,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SegmentedPrefix {
    pub consumed_input_bytes: usize,
    pub paths: Vec<Vec<String>>,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum CorrectionKind {
    KeyboardNeighbor,
    TransposedLetters,
    MissingLetter,
    ExtraLetter,
    FuzzyInitial,
    FuzzyFinal,
}

impl CorrectionKind {
    #[must_use]
    pub const fn cost(self) -> u16 {
        match self {
            Self::KeyboardNeighbor => 100,
            Self::TransposedLetters => 105,
            Self::MissingLetter => 110,
            Self::ExtraLetter => 180,
            Self::FuzzyInitial | Self::FuzzyFinal => 130,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinyinCorrection {
    pub kind: CorrectionKind,
    pub input_start: usize,
    pub input_end: usize,
    pub typed: String,
    pub corrected_syllable: String,
    pub cost: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TolerantSegmentation {
    pub syllables: Vec<String>,
    pub correction: PinyinCorrection,
    pub corrections: Vec<PinyinCorrection>,
    pub total_cost: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TolerancePolicy {
    pub active_completion: bool,
    pub keyboard_neighbors: bool,
    pub transposed_letters: bool,
    pub missing_letter: bool,
    pub extra_letter: bool,
    pub fuzzy_initials: bool,
    pub fuzzy_finals: bool,
    pub max_corrections: u8,
    pub max_extra_letters: u8,
    pub max_total_cost: u16,
    pub compete_with_exact: bool,
}

impl TolerancePolicy {
    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            active_completion: false,
            keyboard_neighbors: false,
            transposed_letters: false,
            missing_letter: false,
            extra_letter: false,
            fuzzy_initials: false,
            fuzzy_finals: false,
            max_corrections: 0,
            max_extra_letters: 0,
            max_total_cost: 0,
            compete_with_exact: false,
        }
    }

    #[must_use]
    pub const fn product_default() -> Self {
        Self {
            active_completion: true,
            keyboard_neighbors: true,
            transposed_letters: false,
            missing_letter: true,
            extra_letter: false,
            fuzzy_initials: false,
            fuzzy_finals: false,
            max_corrections: 1,
            max_extra_letters: 0,
            max_total_cost: 130,
            compete_with_exact: false,
        }
    }

    #[must_use]
    pub const fn joint_v1() -> Self {
        Self {
            active_completion: true,
            keyboard_neighbors: true,
            transposed_letters: true,
            missing_letter: true,
            extra_letter: true,
            fuzzy_initials: false,
            fuzzy_finals: false,
            max_corrections: MAX_JOINT_CORRECTIONS as u8,
            max_extra_letters: MAX_JOINT_EXTRA_LETTERS as u8,
            max_total_cost: 360,
            compete_with_exact: true,
        }
    }

    #[must_use]
    pub const fn with_fuzzy(mut self, initials: bool, finals: bool) -> Self {
        self.fuzzy_initials = initials;
        self.fuzzy_finals = finals;
        if (initials || finals) && self.max_corrections == 0 {
            self.max_corrections = 1;
            self.max_total_cost = 130;
        }
        self
    }

    #[must_use]
    const fn allows(self, kind: CorrectionKind) -> bool {
        match kind {
            CorrectionKind::KeyboardNeighbor => self.keyboard_neighbors,
            CorrectionKind::TransposedLetters => self.transposed_letters,
            CorrectionKind::MissingLetter => self.missing_letter,
            CorrectionKind::ExtraLetter => self.extra_letter,
            CorrectionKind::FuzzyInitial => self.fuzzy_initials,
            CorrectionKind::FuzzyFinal => self.fuzzy_finals,
        }
    }

    #[must_use]
    const fn is_enabled(self) -> bool {
        self.max_corrections > 0
            && (self.keyboard_neighbors
                || self.transposed_letters
                || self.missing_letter
                || self.extra_letter
                || self.fuzzy_initials
                || self.fuzzy_finals)
    }
}

impl Default for TolerancePolicy {
    fn default() -> Self {
        Self::product_default()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TolerantAlias {
    canonical: String,
    steps: Vec<(CorrectionKind, u16)>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TolerantState {
    syllables: Vec<String>,
    corrections: Vec<PinyinCorrection>,
    total_cost: u16,
}

impl PinyinTable {
    pub fn new(values: impl IntoIterator<Item = impl Into<String>>) -> Result<Self, PinyinError> {
        let mut syllables = values.into_iter().map(Into::into).collect::<Vec<String>>();
        if syllables.len() > MAX_TABLE_SYLLABLES {
            return Err(PinyinError::new(
                PinyinErrorKind::TableTooLarge,
                format!(
                    "pinyin syllable table contains {} values; maximum is {MAX_TABLE_SYLLABLES}",
                    syllables.len()
                ),
            ));
        }
        for syllable in &syllables {
            validate_syllable(syllable)?;
        }
        syllables.sort();
        syllables.dedup();
        if syllables.is_empty() {
            return Err(PinyinError::new(
                PinyinErrorKind::Empty,
                "pinyin syllable table must not be empty",
            ));
        }
        let max_syllable_bytes = syllables.iter().map(String::len).max().unwrap_or(0);
        let (tolerant_aliases, tolerant_aliases_complete) = build_tolerant_aliases(&syllables);
        let max_tolerant_alias_bytes = tolerant_aliases.keys().map(String::len).max().unwrap_or(0);
        let t9_trie = T9Trie::build(&syllables);
        Ok(Self {
            syllables,
            max_syllable_bytes,
            tolerant_aliases,
            max_tolerant_alias_bytes,
            tolerant_aliases_complete,
            t9_trie,
        })
    }

    /// Builds the runtime table for CNIME's full-pinyin product path.
    ///
    /// Imported dictionaries may contain abbreviation keys such as `z`, `sh`, or `i`.
    /// Those keys remain valid source data, but treating them as complete syllables makes
    /// continuous full pinyin exponentially ambiguous. Typo tolerance and abbreviations belong
    /// to a separately bounded lattice in M0.7, not the exact full-pinyin segmentation table.
    pub fn new_full_pinyin(
        values: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, PinyinError> {
        let syllables = values
            .into_iter()
            .map(Into::into)
            .filter(|value: &String| is_full_pinyin_syllable(value))
            .collect::<Vec<_>>();
        Self::new(syllables)
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.syllables.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.syllables.is_empty()
    }

    #[must_use]
    pub fn contains(&self, syllable: &str) -> bool {
        self.syllables
            .binary_search_by(|known| known.as_str().cmp(syllable))
            .is_ok()
    }

    #[must_use]
    fn resolve_canonical_syllable<'a>(&self, syllable: &'a str) -> Option<&'a str> {
        if self.contains(syllable) {
            return Some(syllable);
        }
        canonicalize_orthographic_uv_syllable(syllable)
            .filter(|canonical| self.contains(canonical))
    }

    #[must_use]
    pub fn t9(&self) -> &T9Trie {
        &self.t9_trie
    }

    pub fn segment(&self, input: &str, max_paths: usize) -> Result<Vec<Vec<String>>, PinyinError> {
        if !(1..=MAX_SEGMENTATIONS).contains(&max_paths) {
            return Err(PinyinError::new(
                PinyinErrorKind::InvalidLimit,
                format!("max paths must be between 1 and {MAX_SEGMENTATIONS}"),
            ));
        }
        if input.trim().chars().any(|ch| ch.is_ascii_whitespace()) {
            let normalized = normalize_input(input)?;
            let raw_syllables = normalized.split_ascii_whitespace().collect::<Vec<_>>();
            if raw_syllables.len() > MAX_SYLLABLES {
                return Err(PinyinError::new(
                    PinyinErrorKind::TooManySyllables,
                    format!(
                        "pinyin contains {} syllables; maximum is {MAX_SYLLABLES}",
                        raw_syllables.len()
                    ),
                ));
            }
            let mut syllables = Vec::with_capacity(raw_syllables.len());
            for value in raw_syllables {
                let Some(canonical) = self.resolve_canonical_syllable(value) else {
                    return Err(PinyinError::new(
                        PinyinErrorKind::UnknownSyllable,
                        format!("unknown pinyin syllable: {value}"),
                    ));
                };
                syllables.push(canonical.to_owned());
            }
            return Ok(vec![syllables]);
        }

        let parsed = parse_continuous_input(input)?;
        let Some(segmented) = self.segment_longest_continuous(&parsed, max_paths) else {
            return Err(PinyinError::new(
                PinyinErrorKind::CannotSegment,
                format!("pinyin input cannot be segmented: {}", input.trim()),
            ));
        };
        if segmented.consumed_input_bytes != parsed.total_raw_bytes {
            return Err(PinyinError::new(
                PinyinErrorKind::CannotSegment,
                format!("pinyin input cannot be segmented: {}", input.trim()),
            ));
        }
        Ok(segmented.paths)
    }

    /// Returns the longest segmentable leading substring and its bounded full-pinyin paths.
    ///
    /// This is a forward lattice pass over byte offsets. It is used by the interactive decoder
    /// so an incomplete active syllable does not trigger repeated whole-prefix segmentation.
    pub fn segment_longest_prefix(
        &self,
        input: &str,
        max_paths: usize,
    ) -> Result<Option<SegmentedPrefix>, PinyinError> {
        if !(1..=MAX_SEGMENTATIONS).contains(&max_paths) {
            return Err(PinyinError::new(
                PinyinErrorKind::InvalidLimit,
                format!("max paths must be between 1 and {MAX_SEGMENTATIONS}"),
            ));
        }
        if input.trim().chars().any(|ch| ch.is_ascii_whitespace()) {
            let normalized = normalize_input(input)?;
            let paths = self.segment(&normalized, max_paths)?;
            return Ok(Some(SegmentedPrefix {
                consumed_input_bytes: normalized.len(),
                paths,
            }));
        }
        let parsed = match parse_continuous_input(input) {
            Ok(parsed) => parsed,
            Err(err) if err.kind() == PinyinErrorKind::CannotSegment => return Ok(None),
            Err(err) => return Err(err),
        };
        Ok(self.segment_longest_continuous(&parsed, max_paths))
    }

    /// Returns full-input pinyin paths containing exactly one bounded correction.
    ///
    /// Exact full-pinyin coverage always wins and returns an empty tolerant set. The caller can
    /// therefore invoke this only after its M0.6 exact lookup without risking an exact candidate
    /// being displaced by typo tolerance.
    pub fn segment_tolerant(
        &self,
        input: &str,
        policy: TolerancePolicy,
    ) -> Result<Vec<TolerantSegmentation>, PinyinError> {
        self.segment_tolerant_internal(input, policy, false)
    }

    /// Returns the same bounded one-edit lattice even when `input` also has an exact full-pinyin
    /// segmentation. This is only for a decoder comparing a weak per-character exact decode with
    /// a whole-word correction; callers must never use it to displace an exact dictionary term.
    pub fn segment_tolerant_competing(
        &self,
        input: &str,
        policy: TolerancePolicy,
    ) -> Result<Vec<TolerantSegmentation>, PinyinError> {
        self.segment_tolerant_internal(input, policy, true)
    }

    /// Returns full-input paths repaired by deleting one accidentally repeated letter.
    ///
    /// This deterministic lane is intentionally exposed separately from the general tolerant
    /// lattice. Interactive decoders can run it before returning a valid shorter exact prefix,
    /// without paying for or enabling arbitrary edit expansion on every long composition.
    pub fn segment_repeated_letter(
        &self,
        input: &str,
        policy: TolerancePolicy,
    ) -> Result<Vec<TolerantSegmentation>, PinyinError> {
        if !policy.is_enabled() {
            return Ok(Vec::new());
        }
        let normalized = normalize_input(input)?;
        if normalized.contains(' ')
            || normalized.len() < MIN_TOLERANT_INPUT_BYTES
            || normalized.len() > MAX_TOLERANT_INPUT_BYTES
        {
            return Ok(Vec::new());
        }
        Ok(self.segment_repeated_letter_fast(&normalized, policy))
    }

    fn segment_tolerant_internal(
        &self,
        input: &str,
        policy: TolerancePolicy,
        allow_exact_segmentation: bool,
    ) -> Result<Vec<TolerantSegmentation>, PinyinError> {
        if !policy.is_enabled() || !self.tolerant_aliases_complete {
            return Ok(Vec::new());
        }
        let normalized = normalize_input(input)?;
        if normalized.contains(' ')
            || normalized.len() < MIN_TOLERANT_INPUT_BYTES
            || normalized.len() > MAX_TOLERANT_INPUT_BYTES
        {
            return Ok(Vec::new());
        }
        if !allow_exact_segmentation
            && self
                .segment_longest_normalized(&normalized, 1)
                .is_some_and(|segmented| segmented.consumed_input_bytes == normalized.len())
        {
            return Ok(Vec::new());
        }
        let repeated_letter = self.segment_repeated_letter_fast(&normalized, policy);
        if !allow_exact_segmentation && !repeated_letter.is_empty() {
            return Ok(repeated_letter);
        }

        let mut states_at = vec![Vec::<TolerantState>::new(); normalized.len() + 1];
        states_at[0].push(TolerantState {
            syllables: Vec::new(),
            corrections: Vec::new(),
            total_cost: 0,
        });
        let maximum_edge_bytes = self.max_syllable_bytes.max(self.max_tolerant_alias_bytes);
        let correction_limit = usize::from(policy.max_corrections)
            .min(MAX_JOINT_CORRECTIONS)
            .min(
                if normalized.len() >= MIN_JOINT_TWO_CORRECTION_INPUT_BYTES {
                    2
                } else {
                    1
                },
            );
        let mut expansions = 0_usize;

        for offset in 0..normalized.len() {
            if states_at[offset].is_empty() {
                continue;
            }
            let prefixes = states_at[offset].clone();
            let maximum_end = normalized.len().min(offset + maximum_edge_bytes);
            for end in offset + 1..=maximum_end {
                let typed = &normalized[offset..end];
                if let Some(canonical) = self.resolve_canonical_syllable(typed) {
                    for prefix in &prefixes {
                        if prefix.syllables.len() >= MAX_SYLLABLES {
                            continue;
                        }
                        if expansions == MAX_TOLERANT_EXPANSIONS {
                            return Ok(repeated_letter);
                        }
                        expansions += 1;
                        let mut state = prefix.clone();
                        state.syllables.push(canonical.to_owned());
                        states_at[end].push(state);
                    }
                }
                if let Some(aliases) = self.tolerant_aliases.get(typed) {
                    for alias in aliases {
                        if alias.steps.iter().any(|(kind, _)| !policy.allows(*kind)) {
                            continue;
                        }
                        for prefix in prefixes.iter().filter(|prefix| {
                            prefix.corrections.len() + alias.steps.len() <= correction_limit
                                && count_corrections(
                                    &prefix.corrections,
                                    CorrectionKind::ExtraLetter,
                                ) + count_kinds(&alias.steps, CorrectionKind::ExtraLetter)
                                    <= usize::from(policy.max_extra_letters)
                                        .min(MAX_JOINT_EXTRA_LETTERS)
                        }) {
                            if prefix.syllables.len() >= MAX_SYLLABLES {
                                continue;
                            }
                            let next_cost = prefix
                                .total_cost
                                .saturating_add(alias_cost(&alias.steps));
                            if next_cost > policy.max_total_cost {
                                continue;
                            }
                            if expansions == MAX_TOLERANT_EXPANSIONS {
                                return Ok(repeated_letter);
                            }
                            expansions += 1;
                            let mut state = prefix.clone();
                            state.syllables.push(alias.canonical.clone());
                            state.corrections.extend(alias.steps.iter().map(|&(kind, cost)| {
                                PinyinCorrection {
                                    kind,
                                    input_start: offset,
                                    input_end: end,
                                    typed: typed.to_owned(),
                                    corrected_syllable: alias.canonical.clone(),
                                    cost,
                                }
                            }));
                            state.total_cost = next_cost;
                            states_at[end].push(state);
                        }
                    }
                }
                sort_and_bound_tolerant_states(&mut states_at[end]);
            }
        }

        let mut results = std::mem::take(&mut states_at[normalized.len()])
            .into_iter()
            .filter_map(|state| {
                state
                    .corrections
                    .first()
                    .cloned()
                    .map(|correction| TolerantSegmentation {
                        syllables: state.syllables,
                        correction,
                        corrections: state.corrections,
                        total_cost: state.total_cost,
                    })
            })
            .collect::<Vec<_>>();
        results.sort_by(|left, right| {
            left.total_cost
                .cmp(&right.total_cost)
                .then_with(|| compare_correction_sequences(&left.corrections, &right.corrections))
                .then_with(|| left.syllables.len().cmp(&right.syllables.len()))
                .then_with(|| left.syllables.cmp(&right.syllables))
        });
        results.dedup_by(|left, right| left.syllables == right.syllables);
        if repeated_letter.is_empty() {
            results.truncate(MAX_TOLERANT_PATHS);
        } else {
            let reserved = repeated_letter.len().min(4);
            results.truncate(MAX_TOLERANT_PATHS.saturating_sub(reserved));
            for path in repeated_letter {
                if results.len() >= MAX_TOLERANT_PATHS {
                    break;
                }
                if !results.iter().any(|existing| existing.syllables == path.syllables) {
                    results.push(path);
                }
            }
        }
        Ok(results)
    }

    fn segment_repeated_letter_fast(
        &self,
        normalized: &str,
        policy: TolerancePolicy,
    ) -> Vec<TolerantSegmentation> {
        if !policy.allows(CorrectionKind::ExtraLetter)
            || policy.max_corrections == 0
            || policy.max_extra_letters == 0
            || policy.max_total_cost < CorrectionKind::ExtraLetter.cost()
        {
            return Vec::new();
        }
        let bytes = normalized.as_bytes();
        let mut results = Vec::new();
        for removed_index in 1..bytes.len() {
            if bytes[removed_index] != bytes[removed_index - 1] {
                continue;
            }
            let mut corrected = bytes.to_vec();
            corrected.remove(removed_index);
            let Ok(corrected) = String::from_utf8(corrected) else {
                continue;
            };
            let Ok(paths) = self.segment(&corrected, MAX_TOLERANT_PATHS) else {
                continue;
            };
            for syllables in paths {
                let mut input_start = 0;
                let mut correction = None;
                for syllable in &syllables {
                    let corrected_end = input_start + syllable.len();
                    if removed_index <= corrected_end {
                        let input_end = corrected_end + 1;
                        correction = Some(PinyinCorrection {
                            kind: CorrectionKind::ExtraLetter,
                            input_start,
                            input_end,
                            typed: normalized[input_start..input_end].to_owned(),
                            corrected_syllable: syllable.clone(),
                            cost: CorrectionKind::ExtraLetter.cost(),
                        });
                        break;
                    }
                    input_start = corrected_end;
                }
                let Some(correction) = correction else {
                    continue;
                };
                results.push(TolerantSegmentation {
                    syllables,
                    correction: correction.clone(),
                    corrections: vec![correction],
                    total_cost: CorrectionKind::ExtraLetter.cost(),
                });
            }
        }
        results.sort_by(|left, right| {
            compare_correction_sequences(&left.corrections, &right.corrections)
                .then_with(|| left.syllables.len().cmp(&right.syllables.len()))
                .then_with(|| left.syllables.cmp(&right.syllables))
        });
        results.dedup_by(|left, right| left.syllables == right.syllables);
        results.truncate(MAX_TOLERANT_PATHS);
        results
    }

    /// Completes only the final unfinished syllable and returns bounded canonical paths.
    ///
    /// This is predictive completion, not typo correction: every typed byte remains an exact
    /// prefix of the returned reading. A fully segmentable input never enters this path.
    pub fn complete_active_syllable(
        &self,
        input: &str,
        max_paths: usize,
    ) -> Result<Vec<Vec<String>>, PinyinError> {
        if !(1..=MAX_ACTIVE_COMPLETION_PATHS).contains(&max_paths) {
            return Err(PinyinError::new(
                PinyinErrorKind::InvalidLimit,
                format!(
                    "active completion paths must be between 1 and {MAX_ACTIVE_COMPLETION_PATHS}"
                ),
            ));
        }
        if input.trim().chars().any(|ch| ch.is_ascii_whitespace()) {
            let _ = normalize_input(input)?;
            return Ok(Vec::new());
        }
        let parsed = match parse_continuous_input(input) {
            Ok(parsed) => parsed,
            Err(err) if err.kind() == PinyinErrorKind::CannotSegment => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        if parsed.ends_with_separator || parsed.letters.len() < MIN_ACTIVE_COMPLETION_INPUT_BYTES {
            return Ok(Vec::new());
        }
        let mut paths = Vec::<Vec<String>>::new();
        let min_boundary = parsed.forced_boundaries.last().copied().unwrap_or(0);
        let earliest_boundary = parsed
            .letters
            .len()
            .saturating_sub(self.max_syllable_bytes)
            .max(min_boundary);
        for boundary in earliest_boundary..parsed.letters.len() {
            let active_tail = &parsed.letters[boundary..];
            let canonical_tail = canonicalize_orthographic_uv_active_prefix(active_tail);
            let effective_tail = canonical_tail.as_deref().unwrap_or(active_tail);
            let prefixes = if boundary == 0 {
                vec![Vec::<String>::new()]
            } else {
                let prefix_boundaries: Vec<usize> = parsed
                    .forced_boundaries
                    .iter()
                    .copied()
                    .filter(|&b| b < boundary)
                    .collect();
                let Some(seg) = self.segment_longest_letters_with_boundaries(
                    &parsed.letters[..boundary],
                    &prefix_boundaries,
                    max_paths,
                ) else {
                    continue;
                };
                if seg.consumed_input_bytes != boundary {
                    continue;
                }
                seg.paths
            };
            for syllable in self.syllables.iter().filter(|syllable| {
                syllable.starts_with(effective_tail) && syllable.len() > effective_tail.len()
            }) {
                for prefix in &prefixes {
                    if prefix.len() >= MAX_SYLLABLES {
                        continue;
                    }
                    let mut path = prefix.clone();
                    path.push(syllable.clone());
                    paths.push(path);
                }
            }
        }
        paths.sort_by(|left, right| left.len().cmp(&right.len()).then_with(|| left.cmp(right)));
        paths.dedup();
        paths.truncate(max_paths);
        Ok(paths)
    }

    /// Extends only the final already-valid syllable (for example `xu` to
    /// `xue`). This is a cheap completion path for long phrases where running
    /// the full typo lattice on every key would violate the synchronous
    /// deadline.
    pub fn extend_final_syllable(
        &self,
        input: &str,
        max_paths: usize,
    ) -> Result<Vec<Vec<String>>, PinyinError> {
        if !(1..=MAX_ACTIVE_COMPLETION_PATHS).contains(&max_paths) {
            return Err(PinyinError::new(
                PinyinErrorKind::InvalidLimit,
                format!(
                    "final extension paths must be between 1 and {MAX_ACTIVE_COMPLETION_PATHS}"
                ),
            ));
        }
        if input.trim().chars().any(|ch| ch.is_ascii_whitespace()) {
            let _ = normalize_input(input)?;
            return Ok(Vec::new());
        }
        let parsed = match parse_continuous_input(input) {
            Ok(parsed) => parsed,
            Err(err) if err.kind() == PinyinErrorKind::CannotSegment => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        if parsed.ends_with_separator || parsed.letters.len() < MIN_ACTIVE_COMPLETION_INPUT_BYTES {
            return Ok(Vec::new());
        }
        let segmented = self
            .segment_longest_continuous(&parsed, max_paths)
            .filter(|seg| seg.consumed_input_bytes == parsed.total_raw_bytes)
            .ok_or_else(|| {
                PinyinError::new(
                    PinyinErrorKind::CannotSegment,
                    format!("pinyin input cannot be segmented: {}", input.trim()),
                )
            })?
            .paths;
        let mut paths = Vec::<Vec<String>>::new();
        for path in segmented {
            let Some(active) = path.last() else {
                continue;
            };
            for syllable in self
                .syllables
                .iter()
                .filter(|syllable| syllable.starts_with(active) && syllable.len() > active.len())
            {
                let mut extended = path[..path.len() - 1].to_vec();
                extended.push(syllable.clone());
                paths.push(extended);
            }
        }
        paths.sort_by(|left, right| left.len().cmp(&right.len()).then_with(|| left.cmp(right)));
        paths.dedup();
        paths.truncate(max_paths);
        Ok(paths)
    }

    /// Builds the bounded one-edit paths for an omitted letter at the end of the
    /// final, already-valid syllable (for example `za` to `zao`).
    ///
    /// Unlike the general tolerant lattice this never revisits an earlier
    /// boundary or correction family, so it is safe to run on the foreground
    /// key path before the more expensive typo search.
    pub fn segment_final_syllable_missing_letter(
        &self,
        input: &str,
        max_paths: usize,
    ) -> Result<Vec<TolerantSegmentation>, PinyinError> {
        if !(1..=MAX_ACTIVE_COMPLETION_PATHS).contains(&max_paths) {
            return Err(PinyinError::new(
                PinyinErrorKind::InvalidLimit,
                format!(
                    "final missing-letter paths must be between 1 and {MAX_ACTIVE_COMPLETION_PATHS}"
                ),
            ));
        }
        if input.trim().chars().any(|ch| ch.is_ascii_whitespace()) {
            let _ = normalize_input(input)?;
            return Ok(Vec::new());
        }
        let parsed = match parse_continuous_input(input) {
            Ok(parsed) => parsed,
            Err(err) if err.kind() == PinyinErrorKind::CannotSegment => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        if parsed.ends_with_separator || parsed.letters.len() < MIN_ACTIVE_COMPLETION_INPUT_BYTES {
            return Ok(Vec::new());
        }
        let exact_paths = self
            .segment_longest_continuous(&parsed, max_paths)
            .filter(|seg| seg.consumed_input_bytes == parsed.total_raw_bytes)
            .ok_or_else(|| {
                PinyinError::new(
                    PinyinErrorKind::CannotSegment,
                    format!("pinyin input cannot be segmented: {}", input.trim()),
                )
            })?
            .paths;
        let minimum_syllables = exact_paths.iter().map(Vec::len).min().unwrap_or_default();
        let mut paths = Vec::<TolerantSegmentation>::new();
        for exact in exact_paths
            .into_iter()
            .filter(|path| path.len() == minimum_syllables)
        {
            let Some(typed) = exact.last() else {
                continue;
            };
            let input_start = parsed.total_raw_bytes.saturating_sub(typed.len());
            for corrected in self.syllables.iter().filter(|syllable| {
                syllable.starts_with(typed.as_str()) && syllable.len() == typed.len() + 1
            }) {
                let mut syllables = exact[..exact.len() - 1].to_vec();
                syllables.push(corrected.clone());
                let correction = PinyinCorrection {
                    kind: CorrectionKind::MissingLetter,
                    input_start,
                    input_end: parsed.total_raw_bytes,
                    typed: typed.clone(),
                    corrected_syllable: corrected.clone(),
                    cost: CorrectionKind::MissingLetter.cost(),
                };
                paths.push(TolerantSegmentation {
                    syllables,
                    correction: correction.clone(),
                    corrections: vec![correction],
                    total_cost: CorrectionKind::MissingLetter.cost(),
                });
            }
        }
        paths.sort_by(|left, right| {
            left.syllables
                .len()
                .cmp(&right.syllables.len())
                .then_with(|| left.syllables.cmp(&right.syllables))
        });
        paths.dedup_by(|left, right| left.syllables == right.syllables);
        paths.truncate(max_paths);
        Ok(paths)
    }

    fn segment_longest_normalized(&self, input: &str, max_paths: usize) -> Option<SegmentedPrefix> {
        self.segment_longest_letters_with_boundaries(input, &[], max_paths)
    }

    fn segment_longest_continuous(
        &self,
        parsed: &ContinuousInput,
        max_paths: usize,
    ) -> Option<SegmentedPrefix> {
        let mut segmented = self.segment_longest_letters_with_boundaries(
            &parsed.letters,
            &parsed.forced_boundaries,
            max_paths,
        )?;
        segmented.consumed_input_bytes = parsed.raw_end_for_letters[segmented.consumed_input_bytes];
        Some(segmented)
    }

    fn segment_longest_letters_with_boundaries(
        &self,
        letters: &str,
        forced_boundaries: &[usize],
        max_paths: usize,
    ) -> Option<SegmentedPrefix> {
        let mut paths_at = vec![Vec::<Vec<String>>::new(); letters.len() + 1];
        paths_at[0].push(Vec::new());
        for offset in 0..letters.len() {
            if paths_at[offset].is_empty() {
                continue;
            }
            let prefixes = paths_at[offset].clone();
            let maximum_end = letters.len().min(offset + self.max_syllable_bytes);
            for end in offset + 1..=maximum_end {
                if forced_boundaries
                    .iter()
                    .any(|&boundary| offset < boundary && boundary < end)
                {
                    continue;
                }
                let syllable = &letters[offset..end];
                let Some(canonical) = self.resolve_canonical_syllable(syllable) else {
                    continue;
                };
                for prefix in &prefixes {
                    if prefix.len() >= MAX_SYLLABLES {
                        continue;
                    }
                    let mut path = prefix.clone();
                    path.push(canonical.to_owned());
                    paths_at[end].push(path);
                }
                paths_at[end].sort_by(|left, right| {
                    left.len().cmp(&right.len()).then_with(|| left.cmp(right))
                });
                paths_at[end].dedup();
                paths_at[end].truncate(max_paths);
            }
        }
        let consumed_input_bytes = (1..=letters.len())
            .rev()
            .find(|offset| !paths_at[*offset].is_empty())?;
        Some(SegmentedPrefix {
            consumed_input_bytes,
            paths: std::mem::take(&mut paths_at[consumed_input_bytes]),
        })
    }
}

struct ContinuousInput {
    letters: String,
    forced_boundaries: Vec<usize>,
    raw_end_for_letters: Vec<usize>,
    total_raw_bytes: usize,
    ends_with_separator: bool,
}

fn parse_continuous_input(input: &str) -> Result<ContinuousInput, PinyinError> {
    if input.len() > MAX_INPUT_BYTES {
        return Err(PinyinError::new(
            PinyinErrorKind::InputTooLong,
            format!(
                "pinyin input length {} exceeds maximum {MAX_INPUT_BYTES}",
                input.len()
            ),
        ));
    }
    let trimmed = input.trim();
    let mut letters = String::with_capacity(trimmed.len());
    let mut forced_boundaries = Vec::<usize>::new();
    let mut raw_end_for_letters = Vec::<usize>::with_capacity(trimmed.len() + 1);
    raw_end_for_letters.push(0);
    let mut last_was_separator = false;
    let mut starts_with_separator = false;
    for (raw_idx, raw_ch) in trimmed.char_indices() {
        let lower = raw_ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() {
            letters.push(lower);
            raw_end_for_letters.push(raw_idx + raw_ch.len_utf8());
            last_was_separator = false;
        } else if matches!(lower, '\'' | '-') {
            if raw_idx == 0 {
                starts_with_separator = true;
            }
            if let Some(last_end) = raw_end_for_letters.last_mut() {
                *last_end = raw_idx + raw_ch.len_utf8();
            }
            if !last_was_separator {
                forced_boundaries.push(letters.len());
                last_was_separator = true;
            }
        } else {
            return Err(PinyinError::new(
                PinyinErrorKind::InvalidCharacter,
                format!("invalid pinyin character: {raw_ch}"),
            ));
        }
    }
    if letters.is_empty() {
        return Err(PinyinError::new(
            PinyinErrorKind::Empty,
            "pinyin must not be empty",
        ));
    }
    if starts_with_separator {
        return Err(PinyinError::new(
            PinyinErrorKind::CannotSegment,
            format!("pinyin input cannot start with separator: {trimmed}"),
        ));
    }
    Ok(ContinuousInput {
        letters,
        forced_boundaries,
        raw_end_for_letters,
        total_raw_bytes: trimmed.len(),
        ends_with_separator: last_was_separator,
    })
}

/// Maps a count of consumed ASCII pinyin letters to the byte prefix length in `raw_input`
/// (including any explicit `'`/`-` separator immediately following the last consumed letter).
#[must_use]
pub fn raw_consumed_bytes_for_letters(raw_input: &str, letter_bytes: usize) -> usize {
    if letter_bytes == 0 {
        return 0;
    }
    let bytes = raw_input.as_bytes();
    let mut seen_letters = 0_usize;
    let mut idx = 0_usize;
    while idx < bytes.len() {
        if bytes[idx].is_ascii_alphabetic() {
            seen_letters += 1;
            idx += 1;
            if seen_letters == letter_bytes {
                while idx < bytes.len() && matches!(bytes[idx], b'\'' | b'-') {
                    idx += 1;
                }
                return idx;
            }
        } else {
            idx += 1;
        }
    }
    raw_input.len()
}

/// Returns whether `pinyin` (space-separated syllables) matches the full `raw_input`,
/// requiring any explicit `'`/`-`/` ` separator in `raw_input` to fall on a syllable boundary.
#[must_use]
pub fn pinyin_matches_raw_input(pinyin: &str, raw_input: &str) -> bool {
    match_raw_input_prefix(pinyin, raw_input.trim()) == Some(raw_input.trim().len())
}

/// Returns whether `pinyin` (space-separated syllables) matches a syllable-aligned prefix of `raw_input`.
#[must_use]
pub fn pinyin_is_raw_prefix(pinyin: &str, raw_input: &str) -> bool {
    match_raw_input_prefix(pinyin, raw_input.trim()).is_some()
}

/// Layer-1 zero-ambiguity orthographic `u`/`v` normalization for one lowercase syllable.
///
/// Maps:
/// - `j`/`q`/`x`/`y` + `v`/`ve`/`van`/`vn` -> canonical `u`/`ue`/`uan`/`un`
/// - `lue` -> `lve` and `nue` -> `nve` (lexicon canonical spelling)
///
/// Every mapping preserves exact ASCII byte length and never alters a leading `v`.
#[must_use]
pub fn canonicalize_orthographic_uv_syllable(syllable: &str) -> Option<&'static str> {
    match syllable {
        "jv" => Some("ju"),
        "jve" => Some("jue"),
        "jvan" => Some("juan"),
        "jvn" => Some("jun"),
        "qv" => Some("qu"),
        "qve" => Some("que"),
        "qvan" => Some("quan"),
        "qvn" => Some("qun"),
        "xv" => Some("xu"),
        "xve" => Some("xue"),
        "xvan" => Some("xuan"),
        "xvn" => Some("xun"),
        "yv" => Some("yu"),
        "yve" => Some("yue"),
        "yvan" => Some("yuan"),
        "yvn" => Some("yun"),
        "lue" => Some("lve"),
        "nue" => Some("nve"),
        _ => None,
    }
}

fn canonicalize_orthographic_uv_active_prefix(prefix: &str) -> Option<String> {
    let bytes = prefix.as_bytes();
    if bytes.len() >= 2
        && matches!(bytes[0], b'j' | b'q' | b'x' | b'y')
        && bytes[1] == b'v'
    {
        let mut normalized = bytes.to_vec();
        normalized[1] = b'u';
        return String::from_utf8(normalized).ok();
    }
    None
}

fn syllable_matches_raw_slice(canonical_syllable: &str, raw_slice: &[u8]) -> bool {
    if raw_slice.len() != canonical_syllable.len() {
        return false;
    }
    if raw_slice.eq_ignore_ascii_case(canonical_syllable.as_bytes()) {
        return true;
    }
    if raw_slice.len() > 8 || !raw_slice.iter().all(u8::is_ascii_alphabetic) {
        return false;
    }
    let mut lowered = [0_u8; 8];
    for (dst, &src) in lowered.iter_mut().zip(raw_slice.iter()) {
        *dst = src.to_ascii_lowercase();
    }
    let Ok(raw_lower) = std::str::from_utf8(&lowered[..raw_slice.len()]) else {
        return false;
    };
    canonicalize_orthographic_uv_syllable(raw_lower)
        .is_some_and(|mapped| mapped.eq_ignore_ascii_case(canonical_syllable))
}

fn match_raw_input_prefix(pinyin: &str, raw_trimmed: &str) -> Option<usize> {
    let raw = raw_trimmed.as_bytes();
    if raw.first().is_some_and(|b| matches!(b, b'\'' | b'-' | b' ')) {
        return None;
    }
    let mut cursor = 0_usize;
    let mut matched_any = false;
    for (syl_idx, syllable) in pinyin.split_ascii_whitespace().enumerate() {
        matched_any = true;
        if syl_idx > 0 {
            while cursor < raw.len() && matches!(raw[cursor], b'\'' | b'-' | b' ') {
                cursor += 1;
            }
        }
        let raw_slice = raw.get(cursor..cursor + syllable.len())?;
        if !syllable_matches_raw_slice(syllable, raw_slice) {
            return None;
        }
        cursor += syllable.len();
    }
    if !matched_any {
        return None;
    }
    while cursor < raw.len() && matches!(raw[cursor], b'\'' | b'-' | b' ') {
        cursor += 1;
    }
    Some(cursor)
}

fn sort_and_bound_tolerant_states(states: &mut Vec<TolerantState>) {
    states.sort_by(|left, right| {
        left.total_cost
            .cmp(&right.total_cost)
            .then_with(|| compare_correction_sequences(&left.corrections, &right.corrections))
            .then_with(|| left.syllables.len().cmp(&right.syllables.len()))
            .then_with(|| left.syllables.cmp(&right.syllables))
    });
    states.dedup_by(|left, right| {
        left.syllables == right.syllables && left.corrections.len() == right.corrections.len()
    });
    states.truncate(MAX_TOLERANT_STATES_PER_OFFSET);
}

fn compare_correction_sequences(left: &[PinyinCorrection], right: &[PinyinCorrection]) -> Ordering {
    left.len().cmp(&right.len()).then_with(|| {
        left.iter()
            .zip(right)
            .map(|(left, right)| compare_corrections(left, right))
            .find(|ordering| !ordering.is_eq())
            .unwrap_or(Ordering::Equal)
    })
}

fn compare_corrections(left: &PinyinCorrection, right: &PinyinCorrection) -> Ordering {
    left.cost
        .cmp(&right.cost)
        .then_with(|| left.kind.cmp(&right.kind))
        .then_with(|| left.input_start.cmp(&right.input_start))
        .then_with(|| left.input_end.cmp(&right.input_end))
        .then_with(|| left.corrected_syllable.cmp(&right.corrected_syllable))
}

fn count_corrections(corrections: &[PinyinCorrection], kind: CorrectionKind) -> usize {
    corrections
        .iter()
        .filter(|correction| correction.kind == kind)
        .count()
}

fn count_kinds(steps: &[(CorrectionKind, u16)], kind: CorrectionKind) -> usize {
    steps.iter().filter(|(current, _)| *current == kind).count()
}

fn build_tolerant_aliases(syllables: &[String]) -> (BTreeMap<String, Vec<TolerantAlias>>, bool) {
    let mut aliases = BTreeMap::<String, Vec<TolerantAlias>>::new();
    let mut alias_count = 0_usize;
    for canonical in syllables {
        for (typed, steps) in aliases_for_syllable(canonical) {
            if typed == *canonical || typed.len() < MIN_TOLERANT_ALIAS_BYTES {
                continue;
            }
            if alias_count == MAX_TOLERANT_ALIASES {
                return (BTreeMap::new(), false);
            }
            let targets = aliases.entry(typed).or_default();
            if targets
                .iter()
                .any(|target| target.canonical == *canonical && target.steps == steps)
            {
                continue;
            }
            targets.push(TolerantAlias {
                canonical: canonical.clone(),
                steps,
            });
            alias_count += 1;
        }
    }
    for targets in aliases.values_mut() {
        targets.sort_by(|left, right| {
            alias_cost(&left.steps)
                .cmp(&alias_cost(&right.steps))
                .then_with(|| left.steps.cmp(&right.steps))
                .then_with(|| left.canonical.cmp(&right.canonical))
        });
    }
    (aliases, true)
}

fn alias_cost(steps: &[(CorrectionKind, u16)]) -> u16 {
    steps
        .iter()
        .fold(0_u16, |cost, (_, step_cost)| cost.saturating_add(*step_cost))
}

fn aliases_for_syllable(canonical: &str) -> Vec<(String, Vec<(CorrectionKind, u16)>)> {
    let mut aliases = Vec::<(String, Vec<(CorrectionKind, u16)>)>::new();
    let bytes = canonical.as_bytes();
    for (index, character) in bytes.iter().copied().enumerate() {
        for neighbor in keyboard_neighbors(character) {
            let mut typed = bytes.to_vec();
            typed[index] = *neighbor;
            if let Ok(typed) = String::from_utf8(typed) {
                aliases.push((
                    typed,
                    vec![(
                        CorrectionKind::KeyboardNeighbor,
                        CorrectionKind::KeyboardNeighbor.cost(),
                    )],
                ));
            }
        }
    }
    // Two nearby-key substitutions can occur inside one syllable (`fsng -> dang`,
    // `gsp -> gao`). A state-per-syllable lattice cannot compose two one-edit aliases for the
    // same edge, so enumerate this bounded pair explicitly. Product-default policy still rejects
    // it because that policy permits only one correction.
    for first in 0..bytes.len() {
        for second in first + 1..bytes.len() {
            for first_neighbor in keyboard_neighbors(bytes[first]) {
                for second_neighbor in keyboard_neighbors(bytes[second]) {
                    let mut typed = bytes.to_vec();
                    typed[first] = *first_neighbor;
                    typed[second] = *second_neighbor;
                    if let Ok(typed) = String::from_utf8(typed) {
                        let neighbor_cost = CorrectionKind::KeyboardNeighbor.cost();
                        aliases.push((
                            typed,
                            vec![
                                (CorrectionKind::KeyboardNeighbor, neighbor_cost),
                                (CorrectionKind::KeyboardNeighbor, neighbor_cost),
                            ],
                        ));
                    }
                }
            }
        }
    }
    for index in 0..bytes.len().saturating_sub(1) {
        if bytes[index] == bytes[index + 1] {
            continue;
        }
        let mut typed = bytes.to_vec();
        typed.swap(index, index + 1);
        if let Ok(typed) = String::from_utf8(typed) {
            aliases.push((
                typed,
                vec![(
                    CorrectionKind::TransposedLetters,
                    CorrectionKind::TransposedLetters.cost(),
                )],
            ));
        }
    }
    if bytes.len() > MIN_TOLERANT_ALIAS_BYTES {
        for index in 0..bytes.len() {
            let mut typed = bytes.to_vec();
            typed.remove(index);
            if let Ok(typed) = String::from_utf8(typed) {
                aliases.push((
                    typed,
                    vec![(
                        CorrectionKind::MissingLetter,
                        CorrectionKind::MissingLetter.cost(),
                    )],
                ));
            }
        }
    }
    // An accidental extra key is constrained to the QWERTY neighborhood of either key beside
    // the insertion boundary. This covers repeated keys and realistic adjacent-key insertions
    // without opening an unbounded arbitrary-character channel. Two such edges may compose across
    // syllables under `joint_v1`, while the policy and lattice caps keep the total search bounded.
    for boundary in 0..=bytes.len() {
        let mut inserted = Vec::<u8>::new();
        if boundary > 0 {
            inserted.push(bytes[boundary - 1]);
            inserted.extend_from_slice(keyboard_neighbors(bytes[boundary - 1]));
        }
        if boundary < bytes.len() {
            inserted.push(bytes[boundary]);
            inserted.extend_from_slice(keyboard_neighbors(bytes[boundary]));
        }
        inserted.sort_unstable();
        inserted.dedup();
        for extra in inserted {
            let mut typed = Vec::with_capacity(bytes.len() + 1);
            typed.extend_from_slice(&bytes[..boundary]);
            typed.push(extra);
            typed.extend_from_slice(&bytes[boundary..]);
            if let Ok(typed) = String::from_utf8(typed) {
                aliases.push((
                    typed,
                    vec![(
                        CorrectionKind::ExtraLetter,
                        CorrectionKind::ExtraLetter.cost(),
                    )],
                ));
            }
        }
    }
    orthographic_uv_aliases(canonical, &mut aliases);
    fuzzy_initial_aliases(canonical, &mut aliases);
    fuzzy_final_aliases(canonical, &mut aliases);
    aliases
}

fn orthographic_uv_aliases(
    canonical: &str,
    aliases: &mut Vec<(String, Vec<(CorrectionKind, u16)>)>,
) {
    let bytes = canonical.as_bytes();
    // Isolated `v` typed instead of `u` inside a syllable (never at byte 0, and skipping
    // Layer-1 zero-ambiguity pairs already canonicalized at cost 0).
    for index in 1..bytes.len() {
        if bytes[index] != b'u' {
            continue;
        }
        let mut typed = bytes.to_vec();
        typed[index] = b'v';
        if let Ok(typed) = String::from_utf8(typed)
            && canonicalize_orthographic_uv_syllable(&typed) != Some(canonical)
        {
            aliases.push((
                typed,
                vec![(CorrectionKind::KeyboardNeighbor, ORTHOGRAPHIC_UV_COST)],
            ));
        }
    }
    // Competing `u -> v` aliases for `lv`/`nv` (e.g. `nuren -> nv ren` beats unrelated QWERTY
    // neighbor substitutions at cost 100). Exact dictionary words such as `lukou` / `nuli` never
    // enter competing tolerance in `ime-lexicon`.
    match canonical {
        "lv" => aliases.push((
            "lu".to_owned(),
            vec![(CorrectionKind::KeyboardNeighbor, ORTHOGRAPHIC_UV_COST)],
        )),
        "nv" => aliases.push((
            "nu".to_owned(),
            vec![(CorrectionKind::KeyboardNeighbor, ORTHOGRAPHIC_UV_COST)],
        )),
        _ => {}
    }
}

fn fuzzy_initial_aliases(
    canonical: &str,
    aliases: &mut Vec<(String, Vec<(CorrectionKind, u16)>)>,
) {
    let fuzzy_cost = CorrectionKind::FuzzyInitial.cost();
    for (left, right) in [("zh", "z"), ("ch", "c"), ("sh", "s")] {
        if let Some(suffix) = canonical.strip_prefix(left) {
            aliases.push((
                format!("{right}{suffix}"),
                vec![(CorrectionKind::FuzzyInitial, fuzzy_cost)],
            ));
        } else if let Some(suffix) = canonical.strip_prefix(right) {
            aliases.push((
                format!("{left}{suffix}"),
                vec![(CorrectionKind::FuzzyInitial, fuzzy_cost)],
            ));
        }
    }
    for (left, right) in [("n", "l")] {
        if let Some(suffix) = canonical.strip_prefix(left) {
            aliases.push((
                format!("{right}{suffix}"),
                vec![(CorrectionKind::FuzzyInitial, fuzzy_cost)],
            ));
        } else if let Some(suffix) = canonical.strip_prefix(right) {
            aliases.push((
                format!("{left}{suffix}"),
                vec![(CorrectionKind::FuzzyInitial, fuzzy_cost)],
            ));
        }
    }
}

fn fuzzy_final_aliases(
    canonical: &str,
    aliases: &mut Vec<(String, Vec<(CorrectionKind, u16)>)>,
) {
    let fuzzy_cost = CorrectionKind::FuzzyFinal.cost();
    for (left, right) in [("ang", "an"), ("eng", "en"), ("ing", "in")] {
        if let Some(prefix) = canonical.strip_suffix(left) {
            aliases.push((
                format!("{prefix}{right}"),
                vec![(CorrectionKind::FuzzyFinal, fuzzy_cost)],
            ));
        } else if let Some(prefix) = canonical.strip_suffix(right) {
            aliases.push((
                format!("{prefix}{left}"),
                vec![(CorrectionKind::FuzzyFinal, fuzzy_cost)],
            ));
        }
    }
}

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

#[must_use]
pub fn is_full_pinyin_syllable(value: &str) -> bool {
    match value {
        // These are complete zero-initial syllables in ordinary full pinyin.
        "a" | "e" | "o" => true,
        // Dictionary sources commonly use these as abbreviation keys, not complete syllables.
        "zh" | "ch" | "sh" => false,
        _ => value.len() > 1,
    }
}

pub fn normalize_input(value: &str) -> Result<String, PinyinError> {
    normalize(value, MAX_INPUT_BYTES, true)
}

pub fn normalize_reading(value: &str) -> Result<Vec<String>, PinyinError> {
    let normalized = normalize(value, MAX_READING_BYTES, false)?;
    let syllables = normalized
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if syllables.len() > MAX_SYLLABLES {
        return Err(PinyinError::new(
            PinyinErrorKind::TooManySyllables,
            format!(
                "pinyin reading contains {} syllables; maximum is {MAX_SYLLABLES}",
                syllables.len()
            ),
        ));
    }
    for syllable in &syllables {
        validate_syllable(syllable)?;
    }
    Ok(syllables)
}

fn normalize(value: &str, maximum: usize, allow_continuous: bool) -> Result<String, PinyinError> {
    if value.len() > maximum {
        return Err(PinyinError::new(
            PinyinErrorKind::InputTooLong,
            format!(
                "pinyin input length {} exceeds maximum {maximum}",
                value.len()
            ),
        ));
    }

    let mut result = String::with_capacity(value.len());
    let mut last_was_separator = true;
    for raw in value.trim().chars() {
        let character = raw.to_ascii_lowercase();
        if character.is_ascii_lowercase() || character == 'v' {
            result.push(character);
            last_was_separator = false;
        } else if matches!(character, ' ' | '\'' | '-') {
            if !last_was_separator {
                result.push(' ');
                last_was_separator = true;
            }
        } else {
            return Err(PinyinError::new(
                PinyinErrorKind::InvalidCharacter,
                format!("invalid pinyin character: {raw}"),
            ));
        }
    }
    while result.ends_with(' ') {
        result.pop();
    }
    if result.is_empty() {
        return Err(PinyinError::new(
            PinyinErrorKind::Empty,
            "pinyin must not be empty",
        ));
    }
    if !allow_continuous && !result.contains(' ') {
        validate_syllable(&result)?;
    }
    Ok(result)
}

fn validate_syllable(value: &str) -> Result<(), PinyinError> {
    if value.is_empty()
        || value.len() > 8
        || !value
            .chars()
            .all(|character| character.is_ascii_lowercase() || character == 'v')
    {
        return Err(PinyinError::new(
            PinyinErrorKind::InvalidSyllable,
            format!("invalid toneless pinyin syllable: {value}"),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> PinyinTable {
        PinyinTable::new(["an", "hao", "jin", "ni", "xi", "xian"]).expect("valid table")
    }

    #[test]
    fn normalizes_case_and_explicit_separators() {
        assert_eq!(normalize_input("  Xi'An-Jin  ").unwrap(), "xi an jin");
        assert_eq!(
            normalize_reading("NI HAO").unwrap(),
            vec!["ni".to_owned(), "hao".to_owned()]
        );
    }

    #[test]
    fn segments_ambiguous_continuous_pinyin_deterministically() {
        let paths = table().segment("xianjin", 8).unwrap();
        assert_eq!(
            paths,
            vec![
                vec!["xian".to_owned(), "jin".to_owned()],
                vec!["xi".to_owned(), "an".to_owned(), "jin".to_owned()]
            ]
        );
    }

    #[test]
    fn bounded_segmentation_keeps_long_syllables_ahead_of_letter_paths() {
        let table = PinyinTable::new([
            "c", "ci", "e", "g", "h", "i", "n", "o", "s", "shi", "t", "tong", "x", "xi", "yong",
            "z", "zhe",
        ])
        .unwrap();
        let paths = table.segment("zhecixitongshiyong", 8).unwrap();
        assert_eq!(
            paths[0],
            ["zhe", "ci", "xi", "tong", "shi", "yong"].map(str::to_owned)
        );
        assert!(
            paths
                .iter()
                .all(|path| path.len() <= paths.last().unwrap().len())
        );
    }

    #[test]
    fn full_pinyin_table_excludes_abbreviation_keys() {
        let table =
            PinyinTable::new_full_pinyin(["a", "e", "o", "i", "z", "zh", "zhe", "ci", "xi"])
                .unwrap();
        assert!(table.contains("a"));
        assert!(table.contains("zhe"));
        assert!(!table.contains("i"));
        assert!(!table.contains("z"));
        assert!(!table.contains("zh"));
        assert_eq!(
            table.segment("zhecixi", 8).unwrap(),
            vec![["zhe", "ci", "xi"].map(str::to_owned).to_vec()]
        );
    }

    #[test]
    fn longest_prefix_keeps_incomplete_active_syllable_outside_the_lattice() {
        let table = PinyinTable::new_full_pinyin(["zhe", "ci", "xi", "tong"]).unwrap();
        let segmented = table
            .segment_longest_prefix("zhecixit", 8)
            .unwrap()
            .unwrap();
        assert_eq!(segmented.consumed_input_bytes, "zhecixi".len());
        assert_eq!(
            segmented.paths,
            vec![["zhe", "ci", "xi"].map(str::to_owned).to_vec()]
        );
    }

    #[test]
    fn tolerant_lattice_handles_one_neighbor_or_missing_letter() {
        let table = PinyinTable::new_full_pinyin(["ni", "hao", "hou"]).unwrap();
        let neighbor = table
            .segment_tolerant("nihso", TolerancePolicy::default())
            .unwrap();
        assert_eq!(neighbor[0].syllables, ["ni", "hao"].map(str::to_owned));
        assert_eq!(
            neighbor[0].correction.kind,
            CorrectionKind::KeyboardNeighbor
        );
        assert_eq!(neighbor[0].correction.typed, "hso");
        assert_eq!(neighbor[0].correction.corrected_syllable, "hao");

        let missing = table
            .segment_tolerant("niho", TolerancePolicy::default())
            .unwrap();
        assert_eq!(missing[0].syllables, ["ni", "hao"].map(str::to_owned));
        assert_eq!(missing[0].correction.kind, CorrectionKind::MissingLetter);
        assert_eq!(missing[0].correction.input_start, 2);
        assert_eq!(missing[0].correction.input_end, 4);
    }

    #[test]
    fn exact_full_pinyin_and_disabled_policy_never_enter_tolerance() {
        let table = PinyinTable::new_full_pinyin(["ni", "hao"]).unwrap();
        assert!(
            table
                .segment_tolerant("nihao", TolerancePolicy::default())
                .unwrap()
                .is_empty()
        );
        assert!(
            table
                .segment_tolerant("nihso", TolerancePolicy::disabled())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn competing_lattice_can_correct_a_valid_syllable_boundary_for_whole_word_ranking() {
        let table = PinyinTable::new_full_pinyin(["ni", "mi", "hou", "tao"]).unwrap();
        assert!(
            table
                .segment_tolerant("nihoutao", TolerancePolicy::default())
                .unwrap()
                .is_empty(),
            "the ordinary API preserves exact-segmentation precedence"
        );

        let competing = table
            .segment_tolerant_competing("nihoutao", TolerancePolicy::default())
            .unwrap();
        let corrected = competing
            .iter()
            .find(|path| path.syllables == ["mi", "hou", "tao"])
            .expect("ni can be a keyboard-neighbor typo for mi");
        assert_eq!(corrected.correction.kind, CorrectionKind::KeyboardNeighbor);
        assert_eq!(corrected.correction.typed, "ni");
        assert_eq!(corrected.correction.corrected_syllable, "mi");
    }

    #[test]
    fn completes_only_the_unfinished_active_syllable() {
        let table = PinyinTable::new_full_pinyin(["ni", "ha", "hao", "hei", "hen", "hou"]).unwrap();
        let paths = table.complete_active_syllable("nih", 16).unwrap();
        assert_eq!(
            paths,
            vec![
                ["ni", "ha"].map(str::to_owned).to_vec(),
                ["ni", "hao"].map(str::to_owned).to_vec(),
                ["ni", "hei"].map(str::to_owned).to_vec(),
                ["ni", "hen"].map(str::to_owned).to_vec(),
                ["ni", "hou"].map(str::to_owned).to_vec(),
            ]
        );
        assert!(
            table
                .complete_active_syllable("nihao", 16)
                .unwrap()
                .is_empty(),
            "a complete exact reading must never be treated as prediction"
        );
        assert!(
            table.complete_active_syllable("ni", 16).unwrap().is_empty(),
            "short complete input stays on the exact path"
        );

        let phrase = PinyinTable::new_full_pinyin(["zhong", "guo", "ke", "xue", "yuan"])
            .unwrap()
            .complete_active_syllable("zhongguokexueyua", 16)
            .unwrap();
        assert_eq!(
            phrase,
            vec![
                ["zhong", "guo", "ke", "xue", "yuan"]
                    .map(str::to_owned)
                    .to_vec()
            ]
        );
    }

    #[test]
    fn extends_only_the_final_already_valid_syllable() {
        let table =
            PinyinTable::new_full_pinyin(["shang", "hai", "da", "xue", "xu", "xun"]).unwrap();
        let paths = table.extend_final_syllable("shanghaidaxu", 16).unwrap();
        assert_eq!(
            paths,
            vec![
                ["shang", "hai", "da", "xue"].map(str::to_owned).to_vec(),
                ["shang", "hai", "da", "xun"].map(str::to_owned).to_vec(),
            ]
        );
    }

    #[test]
    fn bounds_a_final_missing_letter_without_rebuilding_the_typo_lattice() {
        let table =
            PinyinTable::new_full_pinyin(["qing", "gai", "za", "zai", "zao", "zang"]).unwrap();
        let paths = table
            .segment_final_syllable_missing_letter("qinggaiza", 16)
            .unwrap();
        assert_eq!(
            paths
                .iter()
                .map(|path| path.syllables.join(" "))
                .collect::<Vec<_>>(),
            vec!["qing gai zai", "qing gai zao"]
        );
        assert!(paths.iter().all(|path| {
            path.correction.kind == CorrectionKind::MissingLetter
                && path.correction.input_start == 7
                && path.correction.input_end == 9
                && path.correction.typed == "za"
        }));

        let unambiguous =
            PinyinTable::new_full_pinyin(["ni", "hou", "ta", "tao", "o", "ou"]).unwrap();
        assert!(
            unambiguous
                .segment_final_syllable_missing_letter("nihoutao", 16)
                .unwrap()
                .is_empty(),
            "a fragmented alternative must not reinterpret a complete minimal path"
        );
    }

    #[test]
    fn fuzzy_rules_are_explicit_and_resegment_after_the_changed_edge() {
        let table = PinyinTable::new_full_pinyin(["zhong", "wen", "xi", "an", "jin"]).unwrap();
        assert!(
            table
                .segment_tolerant("zongwen", TolerancePolicy::disabled())
                .unwrap()
                .is_empty()
        );
        let fuzzy = table
            .segment_tolerant(
                "zongwen",
                TolerancePolicy::disabled().with_fuzzy(true, false),
            )
            .unwrap();
        assert_eq!(fuzzy[0].syllables, ["zhong", "wen"].map(str::to_owned));
        assert_eq!(fuzzy[0].correction.kind, CorrectionKind::FuzzyInitial);

        let boundary = table
            .segment_tolerant("xianhin", TolerancePolicy::default())
            .unwrap();
        assert_eq!(
            boundary[0].syllables,
            ["xi", "an", "jin"].map(str::to_owned)
        );
    }

    #[test]
    fn tolerant_lattice_rejects_two_edits_and_overlong_input() {
        let table = PinyinTable::new_full_pinyin(["ni", "hao"]).unwrap();
        assert!(
            table
                .segment_tolerant("nihsp", TolerancePolicy::default())
                .unwrap()
                .is_empty()
        );
        assert!(
            table
                .segment_tolerant(
                    &format!("nihso{}", "x".repeat(MAX_TOLERANT_INPUT_BYTES)),
                    TolerancePolicy::default(),
                )
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn joint_lattice_allows_two_costed_edges_only_for_long_input() {
        let table = PinyinTable::new_full_pinyin(["ni", "mi", "hou", "tao"]).unwrap();
        let paths = table
            .segment_tolerant_competing("nihoutso", TolerancePolicy::joint_v1())
            .unwrap();
        let corrected = paths
            .iter()
            .find(|path| path.syllables == ["mi", "hou", "tao"])
            .expect("two bounded neighbor edges");
        assert_eq!(corrected.corrections.len(), 2);
        assert_eq!(corrected.total_cost, 200);
        assert!(
            table
                .segment_tolerant("nihsp", TolerancePolicy::joint_v1())
                .unwrap()
                .is_empty(),
            "short input remains limited to one correction"
        );
    }

    #[test]
    fn joint_lattice_allows_two_keyboard_errors_inside_one_syllable() {
        let table = PinyinTable::new_full_pinyin(["wen", "dang", "bao", "gao"]).unwrap();
        let document = table
            .segment_tolerant("wenfsng", TolerancePolicy::joint_v1())
            .unwrap();
        let corrected = document
            .iter()
            .find(|path| path.syllables == ["wen", "dang"])
            .expect("two substitutions inside dang");
        assert_eq!(corrected.corrections.len(), 2);
        assert_eq!(corrected.total_cost, 200);

        let report = table
            .segment_tolerant("baogsp", TolerancePolicy::joint_v1())
            .unwrap();
        assert!(report.iter().any(|path| path.syllables == ["bao", "gao"]));
        assert!(
            table
                .segment_tolerant("wenfsng", TolerancePolicy::product_default())
                .unwrap()
                .is_empty(),
            "one-edit product policy must not consume a two-edit alias"
        );
    }

    #[test]
    fn joint_lattice_models_transposition_and_duplicated_letters() {
        let table = PinyinTable::new_full_pinyin(["gong", "zuo"]).unwrap();
        let transposed = table
            .segment_tolerant("gnogzuo", TolerancePolicy::joint_v1())
            .unwrap();
        assert_eq!(transposed[0].syllables, ["gong", "zuo"].map(str::to_owned));
        assert_eq!(
            transposed[0].correction.kind,
            CorrectionKind::TransposedLetters
        );

        let extra = table
            .segment_tolerant("gongzzuo", TolerancePolicy::joint_v1())
            .unwrap();
        assert_eq!(extra[0].syllables, ["gong", "zuo"].map(str::to_owned));
        assert_eq!(extra[0].correction.kind, CorrectionKind::ExtraLetter);
    }

    #[test]
    fn repeated_letter_fast_path_restores_a_complete_sentence() {
        let table = PinyinTable::new_full_pinyin(["a", "zhe", "jiu", "shi"]).unwrap();
        let corrected = table
            .segment_repeated_letter("azhejiuushi", TolerancePolicy::joint_v1())
            .unwrap();
        assert_eq!(
            corrected[0].syllables,
            ["a", "zhe", "jiu", "shi"].map(str::to_owned)
        );
        assert_eq!(corrected[0].correction.kind, CorrectionKind::ExtraLetter);
        assert_eq!(corrected[0].correction.typed, "jiuu");
        assert_eq!(corrected[0].correction.corrected_syllable, "jiu");
    }

    #[test]
    fn joint_lattice_models_bounded_qwerty_insertions() {
        let table = PinyinTable::new_full_pinyin(["diao", "lai", "qu", "gong", "zuo"]).unwrap();
        let inserted = table
            .segment_tolerant("diaolaidfiaoqu", TolerancePolicy::joint_v1())
            .unwrap();
        let corrected = inserted
            .iter()
            .find(|path| path.syllables == ["diao", "lai", "diao", "qu"])
            .expect("one adjacent key inserted inside diao");
        assert_eq!(corrected.corrections.len(), 1);
        assert_eq!(corrected.correction.kind, CorrectionKind::ExtraLetter);

        let two_insertions = table
            .segment_tolerant("gfongzxuo", TolerancePolicy::joint_v1())
            .unwrap();
        let corrected = two_insertions
            .iter()
            .find(|path| path.syllables == ["gong", "zuo"])
            .expect("two inserted keys compose across syllables");
        assert_eq!(corrected.corrections.len(), 2);
        assert_eq!(corrected.total_cost, 360);

        let mut one_extra_only = TolerancePolicy::joint_v1();
        one_extra_only.max_extra_letters = 1;
        assert!(
            table
                .segment_tolerant("gfongzxuo", one_extra_only)
                .unwrap()
                .iter()
                .all(|path| path.syllables != ["gong", "zuo"]),
            "the explicit policy cap rejects a second inserted key"
        );
        assert!(
            table
                .segment_tolerant("gqongzuo", TolerancePolicy::joint_v1())
                .unwrap()
                .iter()
                .all(|path| path.syllables != ["gong", "zuo"]),
            "a non-neighbor insertion stays outside the controlled channel"
        );
    }

    #[test]
    fn explicit_unknown_syllable_and_bad_limits_are_rejected() {
        assert_eq!(
            table().segment("ni xyz", 8).unwrap_err().kind(),
            PinyinErrorKind::UnknownSyllable
        );
        assert_eq!(
            table().segment("nihao", 0).unwrap_err().kind(),
            PinyinErrorKind::InvalidLimit
        );
    }

    #[test]
    fn invalid_and_oversized_inputs_are_bounded() {
        assert_eq!(
            normalize_input("ni3hao").unwrap_err().kind(),
            PinyinErrorKind::InvalidCharacter
        );
        for hostile in ["你hao", "ni\0hao", "ni\nhao", "ni🙂hao", "../nihao"] {
            assert_eq!(
                normalize_input(hostile).unwrap_err().kind(),
                PinyinErrorKind::InvalidCharacter,
                "{hostile:?}"
            );
        }
        assert_eq!(
            normalize_input(&"a".repeat(MAX_INPUT_BYTES + 1))
                .unwrap_err()
                .kind(),
            PinyinErrorKind::InputTooLong
        );
    }

    #[test]
    fn apostrophe_forces_syllable_boundary_in_continuous_input_and_completion() {
        let table = PinyinTable::new_full_pinyin([
            "xi", "an", "xian", "xiang", "ai", "ga", "gai", "gan", "zhe", "ge",
        ])
        .unwrap();
        assert_eq!(
            table.segment("xian'gaizhege", 8).unwrap(),
            vec![
                ["xian", "gai", "zhe", "ge"].map(str::to_owned).to_vec(),
                ["xi", "an", "gai", "zhe", "ge"].map(str::to_owned).to_vec(),
            ]
        );
        assert_eq!(
            table.segment("xi'an", 8).unwrap(),
            vec![["xi", "an"].map(str::to_owned).to_vec()]
        );
        let trailing = table.segment_longest_prefix("xian'", 8).unwrap().unwrap();
        assert_eq!(trailing.consumed_input_bytes, "xian'".len());
        assert!(
            table.complete_active_syllable("xian'", 8).unwrap().is_empty(),
            "trailing separator explicitly closes the syllable and blocks completion to xiang"
        );
        let completed = table.complete_active_syllable("xian'g", 16).unwrap();
        assert!(completed.contains(&["xian", "gai"].map(str::to_owned).to_vec()));
        assert!(
            completed.iter().all(|path| path.first().map(String::as_str) != Some("xiang")),
            "active completion after separator must not merge across the separator"
        );
        assert_eq!(raw_consumed_bytes_for_letters("xian'gaizhege", 4), 5);
        assert_eq!(raw_consumed_bytes_for_letters("xian'gaizhege", 7), 8);
        assert_eq!(raw_consumed_bytes_for_letters("xian'gaizhege", 12), 13);
        assert!(pinyin_matches_raw_input("xian gai zhe ge", "xian'gaizhege"));
        assert!(!pinyin_matches_raw_input("xiang ai zhe ge", "xian'gaizhege"));
        assert!(pinyin_is_raw_prefix("xian", "xian'gaizhege"));
        assert!(!pinyin_is_raw_prefix("xiang", "xian'gaizhege"));
    }

    #[test]
    fn layer1_orthographic_uv_canonicalizes_zero_ambiguity_syllables_and_preserves_leading_v() {
        let table = PinyinTable::new_full_pinyin([
            "ju", "jue", "juan", "jun", "qu", "que", "quan", "qun", "xu", "xue", "xuan", "xun",
            "yu", "yue", "yuan", "yun", "zi", "ding", "bu", "yin", "yi", "ce", "lu", "lv", "lve",
            "nu", "nv", "nve", "dai", "e", "er",
        ])
        .unwrap();

        for (raw, expected) in [
            ("jvzi", vec!["ju", "zi"]),
            ("qv", vec!["qu"]),
            ("jveding", vec!["jue", "ding"]),
            ("qvanbu", vec!["quan", "bu"]),
            ("yvyin", vec!["yu", "yin"]),
            ("xvyi", vec!["xu", "yi"]),
            ("jvn", vec!["jun"]),
            ("xvan", vec!["xuan"]),
            ("yve", vec!["yue"]),
            ("celue", vec!["ce", "lve"]),
            ("nuedai", vec!["nve", "dai"]),
            ("jv zi", vec!["ju", "zi"]),
            ("ce lue", vec!["ce", "lve"]),
        ] {
            let paths = table.segment(raw, 8).unwrap();
            assert_eq!(
                paths[0],
                expected.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
                "raw={raw}"
            );
        }

        // Consumed bytes align exactly with raw input length.
        let prefix = table.segment_longest_prefix("jvzi", 8).unwrap().unwrap();
        assert_eq!(prefix.consumed_input_bytes, 4);
        assert_eq!(prefix.paths[0], vec!["ju".to_owned(), "zi".to_owned()]);
        let prefix_lue = table.segment_longest_prefix("celue", 8).unwrap().unwrap();
        assert_eq!(prefix_lue.consumed_input_bytes, 5);
        assert_eq!(prefix_lue.paths[0], vec!["ce".to_owned(), "lve".to_owned()]);

        // Explicit apostrophe keeps `lu'e` split as `["lu", "e"]`, and `luer` stays `["lu", "er"]`.
        assert_eq!(
            table.segment("lu'e", 8).unwrap(),
            vec![vec!["lu".to_owned(), "e".to_owned()]]
        );
        assert_eq!(
            table.segment("luer", 8).unwrap(),
            vec![vec!["lu".to_owned(), "er".to_owned()]]
        );

        // Active completion handles `j/q/x/y + v...` prefixes (`qva -> quan`).
        let qva_paths = table.complete_active_syllable("qva", 8).unwrap();
        assert!(qva_paths.contains(&vec!["quan".to_owned()]));

        // Raw-input matching accepts Layer-1 orthographic equivalents while respecting apostrophe
        // and rejecting ambiguous Layer-3 pairs (`lu` vs `lv`).
        assert!(pinyin_matches_raw_input("ju zi", "jvzi"));
        assert!(pinyin_matches_raw_input("jue ding", "jveding"));
        assert!(pinyin_matches_raw_input("quan bu", "qvanbu"));
        assert!(pinyin_matches_raw_input("ce lve", "celue"));
        assert!(pinyin_matches_raw_input("nve dai", "nuedai"));
        assert!(pinyin_is_raw_prefix("ju", "jvzi"));
        assert!(!pinyin_matches_raw_input("lve", "lu'e"));
        assert!(pinyin_matches_raw_input("lu e", "lu'e"));
        assert!(!pinyin_matches_raw_input("lv", "lu"));

        // Leading `v` special input mode is never normalized or completed.
        assert!(table.segment("v", 8).is_err());
        assert!(table.segment_longest_prefix("v", 8).unwrap().is_none());
        assert!(table.complete_active_syllable("v", 8).unwrap().is_empty());
        assert!(table.complete_active_syllable("va", 8).unwrap().is_empty());
        assert!(
            table
                .segment_tolerant("vabc", TolerancePolicy::joint_v1())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn layer2_orthographic_uv_aliases_prioritize_low_cost_uv_over_qwerty_neighbors() {
        let table = PinyinTable::new_full_pinyin([
            "shu", "ju", "bu", "yong", "nv", "nu", "ren", "zu", "pai", "luo", "ji", "lu", "lv",
            "se",
        ])
        .unwrap();

        let shvju = table
            .segment_tolerant("shvju", TolerancePolicy::product_default())
            .unwrap();
        assert_eq!(shvju[0].syllables, vec!["shu".to_owned(), "ju".to_owned()]);
        assert_eq!(shvju[0].total_cost, ORTHOGRAPHIC_UV_COST);

        // `bvyong` must prefer `bu yong` (cost 60) over `nv yong` (QWERTY neighbor b->n cost 100).
        let bvyong = table
            .segment_tolerant("bvyong", TolerancePolicy::product_default())
            .unwrap();
        assert_eq!(
            bvyong[0].syllables,
            vec!["bu".to_owned(), "yong".to_owned()]
        );
        assert_eq!(bvyong[0].total_cost, ORTHOGRAPHIC_UV_COST);

        let zvpai = table
            .segment_tolerant("zvpai", TolerancePolicy::product_default())
            .unwrap();
        assert_eq!(zvpai[0].syllables, vec!["zu".to_owned(), "pai".to_owned()]);
        assert_eq!(zvpai[0].total_cost, ORTHOGRAPHIC_UV_COST);

        let lvoji = table
            .segment_tolerant("lvoji", TolerancePolicy::product_default())
            .unwrap();
        assert_eq!(lvoji[0].syllables, vec!["luo".to_owned(), "ji".to_owned()]);
        assert_eq!(lvoji[0].total_cost, ORTHOGRAPHIC_UV_COST);

        // Competing tolerance ranks `nuren -> nv ren` (cost 60) ahead of QWERTY neighbor `ju ren` (100).
        let nuren = table
            .segment_tolerant_competing("nuren", TolerancePolicy::joint_v1())
            .unwrap();
        assert_eq!(nuren[0].syllables, vec!["nv".to_owned(), "ren".to_owned()]);
        assert_eq!(nuren[0].total_cost, ORTHOGRAPHIC_UV_COST);

        // Non-competing `segment_tolerant` leaves exact valid `lvse` / `luse` untouched.
        assert!(
            table
                .segment_tolerant("lvse", TolerancePolicy::product_default())
                .unwrap()
                .is_empty()
        );
        assert!(
            table
                .segment_tolerant("luse", TolerancePolicy::product_default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn competing_tolerance_does_not_early_exit_on_double_consonant_while_non_exact_fast_path_persists() {
        let table = PinyinTable::new_full_pinyin([
            "a", "ba", "chong", "ci", "di", "dou", "eng", "gou", "jiu", "ou", "shi", "tiao",
            "yang", "zhe", "zheng", "zhong",
        ])
        .unwrap();

        // `zhonggou` is a valid 0-edit double-consonant boundary (`zhong + gou`). Competing
        // tolerance must NOT early-exit into `segment_repeated_letter_fast` alone (which would
        // hide non-ExtraLetter competing edits such as `chong gou` / `zhong dou`).
        let competing = table
            .segment_tolerant_competing("zhonggou", TolerancePolicy::joint_v1())
            .unwrap();
        assert!(
            competing
                .iter()
                .any(|p| p.correction.kind != CorrectionKind::ExtraLetter),
            "competing tolerance on valid 0-edit double-consonant input must retain non-ExtraLetter paths, got: {competing:?}"
        );

        // Non-exact inputs with repeated vowel keys still take the fast repeated-letter path.
        let jiuushi = table
            .segment_tolerant("jiuushizheyang", TolerancePolicy::joint_v1())
            .unwrap();
        assert_eq!(
            jiuushi[0].syllables,
            vec!["jiu", "shi", "zhe", "yang"]
        );
        assert_eq!(jiuushi[0].correction.kind, CorrectionKind::ExtraLetter);

        let azhejiuushi = table
            .segment_tolerant("azhejiuushi", TolerancePolicy::joint_v1())
            .unwrap();
        assert_eq!(
            azhejiuushi[0].syllables,
            vec!["a", "zhe", "jiu", "shi"]
        );
        assert_eq!(azhejiuushi[0].correction.kind, CorrectionKind::ExtraLetter);

        // 0-edit vowel repeat (`di|ba|a|tiao` -> `di|ba|tiao`) remains reachable in competing mode.
        let dibaatiao = table
            .segment_tolerant_competing("dibaatiao", TolerancePolicy::joint_v1())
            .unwrap();
        assert!(
            dibaatiao
                .iter()
                .any(|p| p.syllables == vec!["di", "ba", "tiao"]
                    && p.correction.kind == CorrectionKind::ExtraLetter),
            "vowel repeat competing path must remain reachable, got: {dibaatiao:?}"
        );
        let zheengshici = table
            .segment_tolerant_competing("zheengshici", TolerancePolicy::joint_v1())
            .unwrap();
        assert!(
            zheengshici
                .iter()
                .any(|p| p.syllables == vec!["zheng", "shi", "ci"]
                    && p.correction.kind == CorrectionKind::ExtraLetter),
            "vowel repeat competing path `zheengshici -> zheng shi ci` must remain reachable, got: {zheengshici:?}"
        );
    }
}
