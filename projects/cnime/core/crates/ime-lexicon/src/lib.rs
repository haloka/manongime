#![deny(unsafe_code)]

mod format;
mod format_v5;
pub mod hybrid_lm;
mod storage;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;

use ime_pinyin::{PinyinTable, TolerantSegmentation, normalize_reading};

pub use ime_pinyin::{CorrectionKind, PinyinCorrection, TolerancePolicy};

pub use format::{
    COMPACT_FORMAT_VERSION, FORMAT_VERSION, MAX_ENTRIES, MAX_FILE_BYTES, MAX_KEY_BYTES, MAX_KEYS,
    MAX_TERM_BYTES,
};
pub use format_v5::COMPACT_V5_FORMAT_VERSION;

use format::{KeyRecord, Metadata};
use storage::Storage;

pub const MAX_TOP_K: usize = 64;
pub const MAX_BEAM_WIDTH: usize = 128;
pub const DEFAULT_BEAM_WIDTH: usize = 32;
pub const COMPLETION_ADDED_BYTE_COST: f32 = 0.15;
pub const MAX_SEGMENTATION_PATHS: usize = 32;
const MAX_INTERACTIVE_SEGMENTATION_PATHS: usize = 8;
pub const MAX_PREFIX_WORD_SYLLABLES: usize = 4;
pub const MAX_ABBREVIATION_WORD_SYLLABLES: usize = 8;
pub const MAX_ABBREVIATION_KEY_CANDIDATES: usize = 512;
const MAX_EDGE_CANDIDATES: usize = 16;
const MAX_GUIDED_SYLLABLES: usize = 32;
const MAX_ABBREVIATION_EDGE_CANDIDATES: usize = 128;
const MAX_CACHED_SEGMENTATIONS: usize = 4;
// Retain every interactive search frontier for the next key, while publishing the same
// four highest-scoring segmentation caches as before.
const MAX_FRONTIER_CACHED_SEGMENTATIONS: usize = MAX_INTERACTIVE_SEGMENTATION_PATHS;
// A score-only beam can be filled by homophones from one word-boundary family before the
// sentence ranker gets a chance to compare another valid interpretation. Keep a small bounded
// reservoir of distinct term-boundary paths at every endpoint; the remaining slots still follow
// the ordinary first-pass score.
const MAX_RETAINED_TERM_BOUNDARY_FAMILIES: usize = 4;
const MAX_RETAINED_PREFIX_FAMILIES_PER_BOUNDARY: usize = 2;
const MAX_RETAINED_STATES_PER_PREFIX_BOUNDARY_FAMILY: usize = 2;
const MAX_RETAINED_PATHS_PER_SURFACE: usize = 2;
// The primary beam is score-optimal but can miss a sentence that needs two adjacent non-primary
// lexical choices. Reserve a bounded half-pool for exact-reading pairwise variants of one strong
// boundary path. These candidates keep their real dictionary scores and must still pass product
// ranking; this is recall diversity, not a phrase or score override.
const MIN_PAIRWISE_ALTERNATE_RECALL_TOP_K: usize = 32;
const MIN_PAIRWISE_ALTERNATE_RECALL_SYLLABLES: usize = 5;
const MIN_PAIRWISE_ALTERNATE_RECALL_TERMS: usize = 3;
const MAX_PAIRWISE_ALTERNATE_RECALL_TERMS: usize = 6;
const MAX_PAIRWISE_ALTERNATES_PER_EDGE: usize = 8;
const MAX_PAIRWISE_ALTERNATE_RECALL_COVERAGE_NUMERATOR: usize = 2;
const MAX_PAIRWISE_ALTERNATE_RECALL_COVERAGE_DENOMINATOR: usize = 3;
// Competing typo correction is allowed on a weak decoded path up to four syllables. A complete
// direct dictionary reading is intentional input and never enters the correction lattice.
const MAX_COMPETING_DECODED_SYLLABLES: usize = 4;
const MAX_ACTIVE_COMPLETION_TAIL_BYTES: usize = 6;
// A single missing letter at an early syllable is common in search-like continuous input. The
// full joint lattice can generate dozens of equally costed paths before product ranking. Try a
// small missing-letter-only prefix first and accept it only when the decoded winner has strong
// dictionary coverage; otherwise fall back to the complete weighted edit lattice.
const MAX_FAST_MISSING_LETTER_PATHS: usize = 8;
// Active-tail completion is only a typing preview. A full 32-wide composed beam for every
// possible final-syllable extension can exceed the 45 ms transport budget (`...che` / `...chen`)
// even though the immediately following complete syllable decodes in a few milliseconds. Keep a
// first-page-sized structural beam; direct whole-phrase completion still uses the normal Top-K.
const MAX_ACTIVE_COMPLETION_COMPOSED_CANDIDATES: usize = 8;
const MAX_ACTIVE_COMPLETION_COMPOSED_BEAM_WIDTH: usize = 8;
// The tolerant lattice is synchronous and grows rapidly with every additional
// letter. Product correction targets short words/phrases; longer compositions
// keep their exact prefix and wait for more input instead of spending the key
// event deadline trying to reinterpret an unfinished sentence tail.
pub const MAX_SYNCHRONOUS_TOLERANT_INPUT_BYTES: usize = 14;
const MAX_COMBINED_TOLERANT_PATHS: usize =
    ime_pinyin::MAX_TOLERANT_PATHS + ime_pinyin::MAX_ACTIVE_COMPLETION_PATHS;
// A one-edit correction must beat an exact dictionary phrase by e^3 (~20x) before displacing it.
// This keeps strong proper nouns and polyphonic readings stable while still correcting the
// 80-100x frequency gaps observed in the frozen typo set.
const JOINT_EDIT_LOG_PENALTY_PER_100: f32 = 3.0;
// Within the corrected candidate pool, rank primarily by how many independent edits the user
// would have made. Small type-cost differences (for example neighbor=100 versus missing=110)
// remain deterministic tie-break evidence, but must not let a lower-frequency one-edit reading
// outrank a nearly identical one-edit reading or let a two-edit reading borrow the winner's cost.
const JOINT_EDIT_LOG_PENALTY_PER_CORRECTION: f32 = 3.0;
// A direct dictionary word correcting a fragmented beam is stronger evidence than another beam,
// but it still has to clear a calibrated e^1.5 total advantage (one edit penalty plus a separate
// half-log margin).  This admits strong adjacent transpositions without letting a weaker direct
// phrase reinterpret a high-confidence raw composition.
const EXACT_TO_DECODED_EDIT_LOG_PENALTY_PER_100: f32 = 1.0;
const EXACT_TO_DECODED_MIN_LOG_MARGIN: f32 = 0.5;
// A corrected decoded sentence must win by a meaningful margin. A tiny score advantage is not
// enough to reinterpret a fully segmentable raw path such as `xun lian ma`.
const CORRECTED_DECODED_MIN_LOG_MARGIN: f32 = 1.0;
const WORD_COST: f32 = 12.0;
const PREFIX_WORD_RELATIVE_WEIGHT_FLOOR: f32 = 0.01;
const EPHEMERAL_COMBINATION_RECALL_K: usize = 5;
const EPHEMERAL_COMBINATION_MAX_SEGMENTS: usize = 4;
const EPHEMERAL_COMBINATION_MAX_CHARACTERS: usize = 8;
const COHERENT_DECODE_COVERAGE_NUMERATOR: usize = 3;
const COHERENT_DECODE_COVERAGE_DENOMINATOR: usize = 4;
const TOLERANT_BEAM_FALLBACK_COVERAGE_NUMERATOR: usize = 2;
const TOLERANT_BEAM_FALLBACK_COVERAGE_DENOMINATOR: usize = 3;
// Rime weights are frequency-like values. Without enough boundary reward, multiplying the
// single-character weights makes `这|次|系统|是|用` beat the much safer lexical path
// `这次|系统|使用`. This remains a bounded first-pass heuristic; a language model may rerank the
// resulting complete candidates, but raw letter-by-letter paths must not dominate recall.
const MULTI_SYLLABLE_REWARD: f32 = 8.0;
/// Entries of a one-syllable key the standalone extension looks at for the edges it adds.
const STANDALONE_EDGE_SCAN: usize = 48;
/// How far the logarithm of an entry's weight may lie from the weight a character's standalone
/// change was measured against (both are kept in hundredths) for the entry to be that reading.
const STANDALONE_WEIGHT_TOLERANCE: f32 = 0.02;

/// Optional bounded, local word-transition evidence used while expanding the beam.
/// It receives composition-internal words only, not document text or target labels.
pub trait WordTransitionModel: Send + Sync {
    fn bonus(&self, previous: &str, next: &str) -> f32;
    fn minimum_input_bytes(&self) -> usize {
        1
    }
    fn supports_signed_transition(&self) -> bool {
        false
    }
    fn transition_score(&self, _prev2: Option<&str>, prev1: Option<&str>, next: &str) -> f32 {
        prev1.map_or(0.0, |p| self.bonus(p, next).clamp(0.0, 3.0))
    }
    /// Opt-in prediction scoring must be bounded and memory-only. It is independent of
    /// whether recall-only dictionary entries count as trusted lexical coverage.
    fn supports_completion(&self) -> bool {
        false
    }
    fn completion_bonus(&self, _previous: &str, _next: &str) -> f32 {
        0.0
    }
}

/// Character-language continuation evidence for the separate language-guided recall beam.
///
/// The score only orders which dictionary paths survive that beam. Returned paths keep their
/// own lexical scores, so callers never mistake a language probability for a dictionary score.
pub trait ContinuationScorer {
    /// Natural-log probability of `text` following `history`. Only the trailing
    /// `history_characters()` characters of `history` may influence the value.
    fn continuation_log_probability(&self, history: &str, text: &str) -> f32;
    fn history_characters(&self) -> usize;
}

/// Bounds of one language-guided recall decode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LanguageGuidedOptions {
    pub beam_width: usize,
    pub edge_limit: usize,
    pub language_weight: f32,
    pub top_k: usize,
}

/// One-character entries beyond the language-guided recall's reach, which join it as characters
/// standing alone (docs/145); see [`Lexicon::set_standalone_extension`].
#[derive(Clone, Debug, PartialEq)]
pub struct StandaloneExtension {
    pub characters: HashMap<char, StandaloneCharacter>,
    /// Entries of a key the recall reads anyway (its `edge_limit`): the extension starts after them.
    pub reach: usize,
    /// Most entries of one key the extension adds.
    pub edges: usize,
    /// Most complete paths holding an added entry that one recall returns after its own.
    pub results: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StandaloneCharacter {
    /// Added to the logarithm of the entry's weight where the character is a term of a longer path.
    pub change: f32,
    /// Logarithm of the entry weight the change was measured against, the character's heaviest
    /// reading. Its entries under other readings (了 as `liao`) are not the measured word.
    pub weight_ln: f32,
}

/// An entry the standalone extension adds to the edges of a one-syllable key.
struct StandaloneEntry<'a> {
    term: &'a str,
    /// Logarithm of the entry's weight with the character's change.
    changed_weight_ln: f32,
    trusted: bool,
}

#[derive(Clone)]
struct GuidedState {
    lexical: f32,
    language: f32,
    ids: Vec<u64>,
    terms: Vec<Arc<str>>,
    readings: Vec<Arc<str>>,
    text: String,
    /// The last characters of context plus text that the continuation scorer may read.
    tail: String,
    covered: usize,
    trusted_covered: usize,
}

impl GuidedState {
    /// The state after `edge`, an entry of the key `reading` that covers `span` syllables.
    #[allow(clippy::too_many_arguments)]
    fn followed_by(
        &self,
        edge: &GuidedEdge,
        reading: &Arc<str>,
        span: usize,
        lexical: f32,
        language: f32,
        text: String,
        tail: String,
    ) -> Self {
        let mut state = self.clone();
        state.lexical = lexical;
        state.language = language;
        state.ids.push(edge.id);
        state.terms.push(Arc::clone(&edge.term));
        state.readings.push(Arc::clone(reading));
        if span >= 2 {
            state.covered += span;
            if edge.trusted {
                state.trusted_covered += span;
            }
        }
        state.tail = tail;
        state.text = text;
        state
    }
}

struct GuidedEdge {
    id: u64,
    term: Arc<str>,
    score: f32,
    trusted: bool,
}

// Continuous pinyin contains zero-edit ambiguities such as `bian`/`bi an`, `xuan`/`xu an` and
// `xia`/`xi a`. Dictionary frequency alone can make a chain of very common fragments beat the
// intact syllable path, producing fluent-looking but unrelated candidates. Charge only the extra
// syllables relative to the least-fragmented valid path; strong lexical evidence can still recover
// `xi an`, while arbitrary splits no longer receive a free frequency advantage.
const EXTRA_SEGMENTED_SYLLABLE_COST: f32 = 7.0;
// Chinese negation/aspect frames commonly place a single-character function word around a real
// lexical predicate (`不|组装|了`). The ordinary per-term cost otherwise strongly prefers an
// unrelated pair of longer dictionary entries (`不足|装了`). Keep this closed-class grammar
// signal small and structural; it never names a content word or a complete target sentence.
const NEGATED_PREDICATE_FRAME_BONUS: f32 = 5.0;
// A complete multi-syllable predicate followed by a sentence-final particle is a productive
// composition (`全选|吧`), while the same trailing syllable may also close an unrelated lexical
// word (`全|选拔`). Keep the signal smaller than the negated-predicate frame and require a
// multi-syllable head, so bare lexical input such as `xuan ba` continues to prefer `选拔`.
const PRODUCTIVE_PARTICLE_FRAME_BONUS: f32 = 2.0;
// `A着A着` is a productive durative reduplication, but a score-only beam is otherwise filled by
// high-frequency noun/pronoun homophones before a lower-frequency verb reaches Top-K. Require
// independent dictionary evidence for the verb-like `A没A` frame and use that evidence only as a
// structural recall score. No content word or complete reported phrase is named here.
const REPEATED_PROGRESSIVE_FRAME_BONUS: f32 = 5.0;
const MAX_REPEATED_PROGRESSIVE_HEAD_CANDIDATES: usize = 16;
const MAX_REPEATED_PROGRESSIVE_RESCUES: usize = 8;
const ABBREVIATION_METADATA_SEPARATOR: char = '\u{e000}';

#[derive(Clone, Debug, PartialEq)]
pub struct SourceEntry {
    pub term: String,
    pub pinyin: String,
    pub weight: f32,
}

/// Runtime role retained by the compact lexicon after layered source compilation.
///
/// Recall-only entries remain normal selectable candidates. On a zero-edit exact-pinyin path they
/// may prove a word boundary; corrected paths still exclude them from the lexical-coherence signal
/// that can suppress typo correction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LexiconLayerRole {
    Trusted,
    RecallOnly,
}

impl LexiconLayerRole {
    #[must_use]
    pub const fn is_trusted(self) -> bool {
        matches!(self, Self::Trusted)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct LayeredSourceEntry {
    pub entry: SourceEntry,
    pub role: LexiconLayerRole,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Candidate {
    pub stable_id: u64,
    pub term: String,
    pub pinyin: String,
    pub weight: f32,
    pub score_kind: CandidateScoreKind,
    /// Source quality retained for exact dictionary entries. Composed decoder paths are admitted
    /// by their own coherence checks and use `Trusted` here.
    pub source_role: LexiconLayerRole,
    pub lexical_coverage: DecodedLexicalCoverage,
    /// Dictionary terms selected by sentence decoding. Exact entries contain one term.
    pub terms: Vec<String>,
    /// Per-term readings aligned one-to-one with `terms`.
    pub term_pinyin: Vec<String>,
}

/// Identifies the unit of `Candidate::weight`; dictionary frequencies and beam
/// scores must never be compared as if they were the same measurement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateScoreKind {
    LexiconFrequency,
    DecoderLogScore,
}

impl Candidate {
    /// Places a direct dictionary term on the same scale used by the beam.
    #[must_use]
    pub fn base_log_score(&self) -> f64 {
        match self.score_kind {
            CandidateScoreKind::LexiconFrequency => {
                f64::from(self.weight.max(0.0001)).ln()
                    + f64::from(MULTI_SYLLABLE_REWARD)
                        * self
                            .pinyin
                            .split_ascii_whitespace()
                            .count()
                            .saturating_sub(1) as f64
                    - f64::from(WORD_COST)
            }
            CandidateScoreKind::DecoderLogScore => f64::from(self.weight),
        }
    }

    pub fn retain_stronger_score(&mut self, other: &Self) {
        if other.base_log_score() > self.base_log_score() {
            self.weight = other.weight;
            self.score_kind = other.score_kind;
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PrefixCandidate {
    pub candidate: Candidate,
    pub consumed_input_bytes: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedLexicalCoverage {
    pub covered_syllables: usize,
    pub total_syllables: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CandidateResolution {
    pub consumed_input_bytes: usize,
    pub candidates: Vec<Candidate>,
    pub kind: CandidateResolutionKind,
    pub correction: Option<PinyinCorrection>,
    pub correction_cost: u16,
    pub correction_count: u8,
}

/// Offline-only stage diagnosis for one expected target.
///
/// This deliberately requires the caller to provide a pronunciation-index slice so bulk
/// evaluation does not perform a full reverse lexicon scan for every case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TargetDiagnostics {
    pub lexicon_hit: bool,
    pub correction_path_available: bool,
    pub correction_path: String,
    pub generation_rank: Option<usize>,
    pub after_cost_rank: Option<usize>,
}

pub struct TargetDiagnosisRequest<'a> {
    pub input: &'a str,
    pub target: &'a str,
    pub pronunciations: &'a [Candidate],
    pub top_k: usize,
    pub beam_width: usize,
    pub tolerance: TolerancePolicy,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateResolutionKind {
    Exact,
    Decoded,
    Completion,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DecodeResult {
    pub text: String,
    pub score: f32,
    pub candidate_ids: Vec<u64>,
    pub terms: Vec<String>,
    pub term_pinyin: Vec<String>,
    pub pinyin: String,
    pub lexical_coverage: DecodedLexicalCoverage,
    pub trusted_lexical_coverage: DecodedLexicalCoverage,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexiconStatistics {
    pub entries: usize,
    pub keys: usize,
    pub syllables: usize,
    pub term_character_counts: BTreeMap<usize, usize>,
    pub pinyin_syllable_counts: BTreeMap<usize, usize>,
}

struct HitEntry<'a> {
    term: &'a str,
    weight: f32,
    trusted_for_correction: bool,
}

enum KeyHit<'a> {
    V4(KeyRecord),
    V5Slice(&'a [format_v5::DecodedEntry]),
    V5Owned(Vec<format_v5::DecodedEntry>),
}

pub struct Lexicon {
    storage: Storage,
    metadata: Metadata,
    pinyin: PinyinTable,
    key_lookup: KeyLookupIndex,
    v5: Option<format_v5::V5Index>,
    word_transition_model: Option<Arc<dyn WordTransitionModel>>,
    /// See [`Lexicon::set_standalone_extension`].
    standalone_extension: Option<Arc<StandaloneExtension>>,
    #[cfg(feature = "calibration")]
    multi_syllable_reward: f32,
    #[cfg(feature = "calibration")]
    recall_only_long_term_penalty: f32,
}

/// Compact open-addressed filter for the much larger mmap key table.
///
/// Each slot stores a 32-bit hash fingerprint and a one-based 32-bit key index.  Hash matches are
/// always verified against the mmap key text, so collisions cannot produce a false dictionary
/// hit.  A negative lookup normally touches only this contiguous table instead of several random
/// pages in a multi-million-key lexicon.
struct KeyLookupIndex {
    slots: Vec<u64>,
    mask: usize,
}

impl KeyLookupIndex {
    const fn empty() -> Self {
        Self {
            slots: Vec::new(),
            mask: 0,
        }
    }

    fn build(storage: &Storage, metadata: &Metadata) -> io::Result<Self> {
        let capacity = metadata
            .key_count
            .checked_add(1)
            .and_then(usize::checked_next_power_of_two)
            .ok_or_else(|| invalid("key lookup capacity overflow"))?;
        let mut slots = Vec::<u64>::new();
        slots
            .try_reserve_exact(capacity)
            .map_err(|error| invalid(format!("key lookup allocation failed: {error}")))?;
        slots.resize(capacity, 0);
        let mask = capacity - 1;

        for index in 0..metadata.key_count {
            let record = format::key_record(storage.bytes(), metadata, index)?;
            let key = format::key_text(storage.bytes(), metadata, record)?;
            let hash = pinyin_key_hash(key);
            let fingerprint = (hash >> 32) as u32;
            let stored_index =
                u32::try_from(index + 1).map_err(|_| invalid("key lookup index exceeds u32"))?;
            let packed = (u64::from(fingerprint) << 32) | u64::from(stored_index);
            let mut slot = hash as usize & mask;
            loop {
                if slots[slot] == 0 {
                    slots[slot] = packed;
                    break;
                }
                slot = (slot + 1) & mask;
            }
        }

        Ok(Self { slots, mask })
    }

    fn candidate_indices(&self, wanted: &str) -> KeyLookupCandidates<'_> {
        let hash = pinyin_key_hash(wanted);
        KeyLookupCandidates {
            index: self,
            slot: hash as usize & self.mask,
            fingerprint: (hash >> 32) as u32,
            remaining: self.slots.len(),
        }
    }

    const fn bytes(&self) -> usize {
        self.slots.len() * std::mem::size_of::<u64>()
    }
}

struct KeyLookupCandidates<'a> {
    index: &'a KeyLookupIndex,
    slot: usize,
    fingerprint: u32,
    remaining: usize,
}

impl Iterator for KeyLookupCandidates<'_> {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        while self.remaining > 0 {
            self.remaining -= 1;
            let packed = self.index.slots[self.slot];
            self.slot = (self.slot + 1) & self.index.mask;
            if packed == 0 {
                self.remaining = 0;
                return None;
            }
            if (packed >> 32) as u32 == self.fingerprint {
                return Some((packed as u32).saturating_sub(1) as usize);
            }
        }
        None
    }
}

#[derive(Clone, Debug)]
struct BeamState {
    score: f32,
    ids: Vec<u64>,
    terms: Vec<Arc<str>>,
    term_pinyin: Vec<Arc<str>>,
    covered_syllables: usize,
    trusted_covered_syllables: usize,
}

#[derive(Clone)]
struct BeamEdge {
    id: u64,
    term: Arc<str>,
    reading: Arc<str>,
    score: f32,
    role: LexiconLayerRole,
}

// Keep rejected expansions as references to an immutable predecessor. Only the
// selected frontier materializes path vectors; search scores and ordering stay
// identical to the eager path-copy implementation.
enum PendingBeamState<'a> {
    Extended {
        parent: &'a BeamState,
        edge: BeamEdge,
        score: f32,
        covered: usize,
        trusted_covered: usize,
    },
    Ready(BeamState),
}

impl PendingBeamState<'_> {
    fn score(&self) -> f32 {
        match self {
            Self::Extended { score, .. } => *score,
            Self::Ready(state) => state.score,
        }
    }
    fn prefix_ids(&self) -> &[u64] {
        match self {
            Self::Extended { parent, .. } => &parent.ids,
            Self::Ready(state) => &state.ids[..state.ids.len().saturating_sub(1)],
        }
    }
    fn boundary(&self) -> BeamBoundaryKey {
        match self {
            Self::Extended { parent, edge, .. } => beam_boundary_key(
                parent
                    .term_pinyin
                    .iter()
                    .map(AsRef::as_ref)
                    .chain(std::iter::once(edge.reading.as_ref())),
            ),
            Self::Ready(state) => beam_boundary_key(state.term_pinyin.iter().map(AsRef::as_ref)),
        }
    }
    fn materialize(&self) -> BeamState {
        match self {
            Self::Ready(state) => state.clone(),
            Self::Extended {
                parent,
                edge,
                score,
                covered,
                trusted_covered,
            } => {
                let mut state = (*parent).clone();
                state.ids.push(edge.id);
                state.terms.push(Arc::clone(&edge.term));
                state.term_pinyin.push(Arc::clone(&edge.reading));
                state.score = *score;
                state.covered_syllables = *covered;
                state.trusted_covered_syllables = *trusted_covered;
                state
            }
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum BeamBoundaryKey {
    Inline(u64),
    Wide(Vec<usize>),
}

fn beam_boundary_key<'a>(readings: impl Iterator<Item = &'a str>) -> BeamBoundaryKey {
    let (mut end, mut mask, mut wide) = (0, 0_u64, None::<Vec<usize>>);
    for reading in readings {
        let length = reading.split_ascii_whitespace().count();
        end += length;
        if let Some(ends) = &mut wide {
            ends.push(end);
        } else if length > 0 && end <= 64 {
            mask |= 1_u64 << (end - 1);
        } else {
            let mut ends = (0..64)
                .filter(|bit| mask & (1_u64 << bit) != 0)
                .map(|bit| bit + 1)
                .collect::<Vec<_>>();
            ends.push(end);
            wide = Some(ends);
        }
    }
    wide.map_or(BeamBoundaryKey::Inline(mask), BeamBoundaryKey::Wide)
}

fn select_pending_beam_states(
    mut states: Vec<PendingBeamState<'_>>,
    limit: usize,
) -> Vec<BeamState> {
    states.sort_by(|a, b| b.score().total_cmp(&a.score()));
    if states.len() <= limit {
        return states.iter().map(PendingBeamState::materialize).collect();
    }
    let mut boundaries = BTreeSet::<BeamBoundaryKey>::new();
    let mut prefix_counts = BTreeMap::<(BeamBoundaryKey, &[u64]), usize>::new();
    let mut prefixes_per_boundary = BTreeMap::<BeamBoundaryKey, usize>::new();
    let mut reserved = BTreeSet::<usize>::new();
    for (index, state) in states.iter().enumerate() {
        let boundary = state.boundary();
        if !boundaries.contains(&boundary)
            && boundaries.len() == MAX_RETAINED_TERM_BOUNDARY_FAMILIES.min(limit)
        {
            continue;
        }
        boundaries.insert(boundary.clone());
        let family = (boundary.clone(), state.prefix_ids());
        if !prefix_counts.contains_key(&family) {
            let count = prefixes_per_boundary.entry(boundary).or_default();
            if *count == MAX_RETAINED_PREFIX_FAMILIES_PER_BOUNDARY {
                continue;
            }
            *count += 1;
        }
        let count = prefix_counts.entry(family).or_default();
        if *count < MAX_RETAINED_STATES_PER_PREFIX_BOUNDARY_FAMILY {
            reserved.insert(index);
            *count += 1;
            if reserved.len() == limit {
                break;
            }
        }
    }
    let mut retained = Vec::with_capacity(limit);
    for index in &reserved {
        retained.push(states[*index].materialize());
    }
    for (index, state) in states.iter().enumerate() {
        if retained.len() == limit {
            break;
        }
        if !reserved.contains(&index) {
            retained.push(state.materialize());
        }
    }
    retained.sort_by(|a, b| b.score.total_cmp(&a.score));
    retained
}

#[derive(Clone, Debug)]
struct RecallEdgeChoice {
    candidate: Candidate,
    role: LexiconLayerRole,
}

#[derive(Clone, Debug)]
struct PathDecodeCache {
    syllables: Vec<String>,
    states: Vec<Arc<Vec<BeamState>>>,
    recall_only_is_lexical_evidence: bool,
    transitions_enabled: bool,
    completion_scoring: bool,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct DecodePathIdentity {
    text: String,
    pinyin: String,
    term_pinyin: Vec<String>,
}

impl From<&DecodeResult> for DecodePathIdentity {
    fn from(result: &DecodeResult) -> Self {
        Self {
            text: result.text.clone(),
            pinyin: result.pinyin.clone(),
            term_pinyin: result.term_pinyin.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct DecodeBoundaryFamily {
    pinyin: String,
    syllable_ends: Vec<usize>,
}

#[derive(Clone, Copy)]
struct TolerantResolveOptions {
    policy: TolerancePolicy,
    compete_with_exact_segmentation: bool,
    allow_decoded_fallback: bool,
}

impl PathDecodeCache {
    fn best_score(&self) -> f32 {
        self.states
            .last()
            .and_then(|states| states.first())
            .map_or(f32::NEG_INFINITY, |state| state.score)
    }
}

/// Per-composition first-pass state. It contains only bounded dictionary beam frontiers and can
/// be discarded at any time without affecting correctness.
#[derive(Debug, Default)]
pub struct IncrementalDecoder {
    cache_groups: Vec<DecodeCacheGroup>,
    best_path_results: Vec<DecodeResult>,
    pairwise_alternate_candidate_ids: BTreeSet<u64>,
    tail_predictions: Vec<Candidate>,
}

#[derive(Debug)]
struct DecodeCacheGroup {
    beam_width: usize,
    recall_only_is_lexical_evidence: bool,
    completion_scoring: bool,
    caches: Vec<PathDecodeCache>,
}

impl IncrementalDecoder {
    pub fn reset(&mut self) {
        self.cache_groups.clear();
        self.best_path_results.clear();
        self.pairwise_alternate_candidate_ids.clear();
        self.tail_predictions.clear();
    }
    /// Predictions compatible with the current fully segmentable input. They must not
    /// bypass the product policy for the independently decoded exact candidates.
    pub fn compatible_tail_predictions(&self) -> &[Candidate] {
        &self.tail_predictions
    }

    /// Returns whether the current exact decode retained more than one continuous-pinyin
    /// segmentation. Callers can use this to widen only genuinely ambiguous compositions.
    #[must_use]
    pub fn has_cached_competing_segmentations(&self) -> bool {
        self.best_path_results.len() > 1
    }

    /// Returns the best candidate from each already-built segmentation cache.
    ///
    /// This performs no lexicon lookup or tolerant correction and is intended for product-layer
    /// alternate-boundary recall after the normal latency-bounded resolution has completed. It
    /// deliberately does not reconstruct the full beam for any segmentation family.
    #[must_use]
    pub fn cached_best_segmentation_candidates(&self) -> Vec<Candidate> {
        let mut best = self.best_path_results.clone();
        best.sort_by(compare_decode_result);
        best.dedup_by(|left, right| same_decode_path(left, right));
        best.into_iter()
            .map(|result| Candidate {
                stable_id: stable_candidate_id(&result.text, &result.pinyin),
                term: result.text,
                pinyin: result.pinyin,
                weight: result.score,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: result.lexical_coverage,
                terms: result.terms,
                term_pinyin: result.term_pinyin,
            })
            .collect()
    }

    #[must_use]
    pub fn is_pairwise_alternate_candidate(&self, stable_id: u64) -> bool {
        self.pairwise_alternate_candidate_ids.contains(&stable_id)
    }

    /// Reconstructs a diverse recall pool from the beam frontiers already built by the most
    /// recent exact decode. This performs no dictionary lookup and does not affect the product
    /// Top-K order, so the host can keep a wider shadow ledger without paying for a second decode.
    #[must_use]
    pub fn cached_recall_candidates(&self, limit: usize) -> Vec<Candidate> {
        let limit = limit.min(MAX_TOP_K);
        let Some(group) = self.cache_groups.last() else {
            return Vec::new();
        };
        if limit == 0 || group.caches.is_empty() {
            return Vec::new();
        }
        let minimum_syllables = group
            .caches
            .iter()
            .take(MAX_CACHED_SEGMENTATIONS)
            .map(|cache| cache.syllables.len())
            .min()
            .unwrap_or_default();
        let mut best = BTreeMap::<DecodePathIdentity, DecodeResult>::new();
        for cache in group.caches.iter().take(MAX_CACHED_SEGMENTATIONS) {
            let path_cost = extra_segmentation_cost(cache.syllables.len(), minimum_syllables);
            for mut result in results_from_cache(cache, limit) {
                result.score -= path_cost;
                let identity = DecodePathIdentity::from(&result);
                match best.get(&identity) {
                    Some(current) if current.score >= result.score => {}
                    _ => {
                        best.insert(identity, result);
                    }
                }
            }
        }
        let mut results = best.into_values().collect::<Vec<_>>();
        retain_diverse_decode_results(&mut results, limit);
        results
            .into_iter()
            .map(|result| Candidate {
                stable_id: stable_candidate_id(&result.text, &result.pinyin),
                term: result.text,
                pinyin: result.pinyin,
                weight: result.score,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: result.lexical_coverage,
                terms: result.terms,
                term_pinyin: result.term_pinyin,
            })
            .collect()
    }

    pub fn resolve(
        &mut self,
        lexicon: &Lexicon,
        input: &str,
        top_k: usize,
        beam_width: usize,
    ) -> io::Result<Option<CandidateResolution>> {
        self.resolve_with_policy(
            lexicon,
            input,
            top_k,
            beam_width,
            TolerancePolicy::default(),
        )
    }

    pub fn resolve_with_policy(
        &mut self,
        lexicon: &Lexicon,
        input: &str,
        top_k: usize,
        beam_width: usize,
        tolerance: TolerancePolicy,
    ) -> io::Result<Option<CandidateResolution>> {
        self.tail_predictions.clear();
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        validate_limit(beam_width, MAX_BEAM_WIDTH, "beam-width")?;
        let segmented = lexicon
            .pinyin
            .segment_longest_prefix(input, MAX_INTERACTIVE_SEGMENTATION_PATHS)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let mut fragmented_decode = false;
        let mut top_incomplete_decode = false;
        let mut complete_lexical_tail = false;
        let mut allow_tolerant_beam_fallback = true;
        let exact = if let Some(segmented) = segmented.as_ref() {
            let mut candidates = lexicon.query_paths(&segmented.paths, top_k)?;
            if !candidates.is_empty() {
                self.append_ephemeral_combinations(
                    lexicon,
                    &segmented.paths,
                    &mut candidates,
                    top_k,
                    beam_width,
                )?;
                Some(CandidateResolution {
                    consumed_input_bytes: segmented.consumed_input_bytes,
                    candidates,
                    kind: CandidateResolutionKind::Exact,
                    correction: None,
                    correction_cost: 0,
                    correction_count: 0,
                })
            } else {
                let decoded =
                    self.decode_paths(lexicon, &segmented.paths, top_k, beam_width, true)?;
                complete_lexical_tail = if let Some(result) = decoded.first()
                    && result
                        .trusted_lexical_coverage
                        .total_syllables
                        .saturating_sub(result.trusted_lexical_coverage.covered_syllables)
                        <= 1
                    && let Some((term, reading)) =
                        result.terms.last().zip(result.term_pinyin.last())
                    && reading.split_ascii_whitespace().count() >= 2
                {
                    lexicon
                        .query_dictionary_key(reading, MAX_EDGE_CANDIDATES)?
                        .iter()
                        .any(|candidate| {
                            candidate.term == *term && candidate.source_role.is_trusted()
                        })
                } else {
                    false
                };
                if segmented.consumed_input_bytes == input.len()
                    && tolerance.active_completion
                    && !complete_lexical_tail
                {
                    // A complete trusted final word is evidence that the user has finished that
                    // syllable. Preserve the exact beam before trying to extend it. A loose final
                    // character can still use the bounded extension without opening the typo lattice.
                    let minimum_added_bytes = if input.len() <= MAX_SYNCHRONOUS_TOLERANT_INPUT_BYTES
                    {
                        2
                    } else {
                        1
                    };
                    let completion = self.resolve_final_syllable_extension(
                        lexicon,
                        input,
                        top_k,
                        minimum_added_bytes,
                    )?;
                    if completion.is_some() {
                        return Ok(completion);
                    }
                }
                // Correction is a recall fallback for the whole bounded generation pool, not a
                // reaction to one noisy score-only Top-1. A coherent exact-pinyin path can sit a
                // few ranks below a locally frequent word salad (`这|中介|是` before
                // `这种|解释`). Opening the global typo lattice in that case adds no recall and
                // can make the already-present exact sentence miss the foreground deadline.
                fragmented_decode = !decoded.iter().any(exact_path_has_structural_support);
                // Final-syllable recovery should depend on the candidate that would actually be
                // shown first. A lower-ranked word-salad path can happen to have full dictionary
                // coverage (`北京|施加` for an unfinished `beijingshijia`) and must not hide a
                // strong direct phrase such as `北京时间`.
                top_incomplete_decode = decoded.first().is_none_or(|result| {
                    !is_repeated_progressive_frame(&result.terms, &result.term_pinyin)
                        && (result.trusted_lexical_coverage.total_syllables == 0
                            || result.trusted_lexical_coverage.covered_syllables
                                < result.trusted_lexical_coverage.total_syllables)
                });
                allow_tolerant_beam_fallback = !decoded.iter().any(|result| {
                    result.trusted_lexical_coverage.total_syllables > 0
                        && result.trusted_lexical_coverage.covered_syllables
                            * TOLERANT_BEAM_FALLBACK_COVERAGE_DENOMINATOR
                            >= result.trusted_lexical_coverage.total_syllables
                                * TOLERANT_BEAM_FALLBACK_COVERAGE_NUMERATOR
                });
                let candidates = decoded
                    .into_iter()
                    .map(|result| Candidate {
                        stable_id: stable_candidate_id(&result.text, &result.pinyin),
                        term: result.text,
                        pinyin: result.pinyin,
                        weight: result.score,
                        score_kind: CandidateScoreKind::DecoderLogScore,
                        source_role: LexiconLayerRole::Trusted,
                        lexical_coverage: result.lexical_coverage,
                        terms: result.terms,
                        term_pinyin: result.term_pinyin,
                    })
                    .collect::<Vec<_>>();
                (!candidates.is_empty()).then_some(CandidateResolution {
                    consumed_input_bytes: segmented.consumed_input_bytes,
                    candidates,
                    kind: CandidateResolutionKind::Decoded,
                    correction: None,
                    correction_cost: 0,
                    correction_count: 0,
                })
            }
        } else {
            None
        };

        if tolerance.active_completion
            && !complete_lexical_tail
            && input.len() <= 32
            && lexicon
                .word_transition_model
                .as_ref()
                .is_some_and(|m| m.supports_completion())
            && let Some(current) = exact.as_ref().filter(|r| {
                r.kind == CandidateResolutionKind::Decoded
                    && r.correction_count == 0
                    && r.consumed_input_bytes == input.len()
            })
            && let Some(completion) =
                self.resolve_supported_word_extension(lexicon, input, current, top_k, beam_width)?
        {
            self.tail_predictions = completion.candidates;
        }
        // A duplicated key can leave a perfectly valid exact prefix (`jiu` in
        // `jiuushizheyang`). Run the bounded one-deletion repair before the exact-prefix and
        // long-input exits so the rest of the sentence is not discarded. This is a structural
        // pinyin repair: it does not depend on a phrase, character, or score override.
        if input.len() <= MAX_SYNCHRONOUS_TOLERANT_INPUT_BYTES
            && segmented
                .as_ref()
                .is_none_or(|segmented| segmented.consumed_input_bytes < input.len())
        {
            let repeated_paths = lexicon
                .pinyin
                .segment_repeated_letter(input, tolerance)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
            if !repeated_paths.is_empty()
                && let Some(corrected) = self.resolve_tolerant_paths(
                    lexicon,
                    input,
                    top_k,
                    beam_width,
                    &repeated_paths,
                    true,
                )?
            {
                return Ok(Some(corrected));
            }
            if let Some(completion) = self.resolve_repeated_letter_active_completion(
                lexicon, input, top_k, beam_width, tolerance,
            )? {
                return Ok(Some(completion));
            }
        }

        if exact.as_ref().is_some_and(|resolution| {
            resolution.consumed_input_bytes == input.len()
                && matches!(
                    resolution.kind,
                    CandidateResolutionKind::Exact | CandidateResolutionKind::Completion
                )
        }) {
            // A complete direct dictionary reading is intentional input. Do not reinterpret its
            // syllables merely because a different reading has a much higher corpus frequency:
            // `zhang wei` must stay on 张伟 rather than becoming `shang wei` / 尚未. Tolerance
            // remains available for incomplete or fragmented input such as `niha` -> `ni hao`.
            return Ok(exact);
        }
        if exact.as_ref().is_some_and(|resolution| {
            resolution.consumed_input_bytes == input.len()
                && resolution.kind == CandidateResolutionKind::Decoded
        }) {
            if input.len() > MAX_SYNCHRONOUS_TOLERANT_INPUT_BYTES
                && tolerance.active_completion
                && !complete_lexical_tail
            {
                let completion =
                    self.resolve_active_completion(lexicon, input, top_k, beam_width, false)?;
                if completion.is_some() {
                    return Ok(completion);
                }
            }
            let word_sized = segmented.as_ref().is_some_and(|segmented| {
                segmented
                    .paths
                    .iter()
                    .any(|path| path.len() <= MAX_COMPETING_DECODED_SYLLABLES)
            });
            // Try the bounded final-syllable path before the full correction lattice, regardless
            // of how fragmented the raw Top-1 is.  Inputs such as `qing gai za` need only a few
            // `za` -> `zao` paths; decoding dozens of unrelated cross-syllable corrections first
            // adds no recall and can exceed the foreground key deadline.
            if word_sized
                && top_incomplete_decode
                && tolerance.active_completion
                && tolerance.missing_letter
            {
                let tolerant = self.resolve_final_syllable_missing_letter(
                    lexicon,
                    input,
                    top_k,
                    beam_width,
                    allow_tolerant_beam_fallback,
                )?;
                if let (Some(corrected), Some(exact)) = (tolerant, exact.as_ref())
                    && corrected_beats_exact_with_incomplete(
                        &corrected,
                        exact,
                        top_incomplete_decode,
                    )
                {
                    return Ok(Some(merge_competing_resolutions(
                        corrected,
                        exact,
                        top_k,
                        top_incomplete_decode,
                    )));
                }
            }
            if word_sized && fragmented_decode {
                let tolerant = self.resolve_tolerant(
                    lexicon,
                    input,
                    top_k,
                    beam_width,
                    TolerantResolveOptions {
                        policy: tolerance,
                        compete_with_exact_segmentation: true,
                        allow_decoded_fallback: allow_tolerant_beam_fallback,
                    },
                )?;
                let should_use = if tolerance.compete_with_exact {
                    exact.as_ref().is_some_and(|exact| {
                        tolerant.as_ref().is_some_and(|corrected| {
                            corrected_beats_exact_with_incomplete(
                                corrected,
                                exact,
                                top_incomplete_decode,
                            )
                        })
                    })
                } else {
                    tolerant
                        .as_ref()
                        .is_some_and(|resolution| resolution.kind == CandidateResolutionKind::Exact)
                };
                if should_use {
                    return Ok(tolerant.map(|corrected| {
                        merge_competing_resolutions(
                            corrected,
                            exact.as_ref().expect("full decoded resolution exists"),
                            top_k,
                            top_incomplete_decode,
                        )
                    }));
                }
            }
            return Ok(exact);
        }
        let incomplete_tail_bytes = input.len().saturating_sub(
            exact
                .as_ref()
                .map_or(0, |resolution| resolution.consumed_input_bytes),
        );
        if (1..=MAX_ACTIVE_COMPLETION_TAIL_BYTES).contains(&incomplete_tail_bytes)
            && tolerance.active_completion
        {
            let completion =
                self.resolve_active_completion(lexicon, input, top_k, beam_width, true)?;
            if completion.is_some() {
                return Ok(completion);
            }
        }
        if incomplete_tail_bytes <= 1 {
            return Ok(exact);
        }
        // A long composition with a valid decoded prefix must never enter the full tolerant
        // lattice merely because its active tail is still unfinished.  That lattice can exceed
        // the product deadline and used to make both this generation and the immediately
        // following exact generation disappear behind transport backoff.  Keep the prefix
        // candidates visible and let the next key complete the tail instead.
        if input.len() >= MAX_SYNCHRONOUS_TOLERANT_INPUT_BYTES && exact.is_some() {
            return Ok(exact);
        }
        if exact.is_none()
            && tolerance.missing_letter
            && let Some(corrected) = self
                .resolve_single_missing_letter_fast(lexicon, input, top_k, beam_width, tolerance)?
        {
            return Ok(Some(corrected));
        }
        let tolerant = self.resolve_tolerant(
            lexicon,
            input,
            top_k,
            beam_width,
            TolerantResolveOptions {
                policy: tolerance,
                compete_with_exact_segmentation: false,
                allow_decoded_fallback: true,
            },
        )?;
        if tolerant.is_some() {
            return Ok(tolerant);
        }
        if exact.is_none() {
            self.reset();
        }
        Ok(exact)
    }

    fn resolve_single_missing_letter_fast(
        &mut self,
        lexicon: &Lexicon,
        input: &str,
        top_k: usize,
        beam_width: usize,
        tolerance: TolerancePolicy,
    ) -> io::Result<Option<CandidateResolution>> {
        if input.len() > MAX_SYNCHRONOUS_TOLERANT_INPUT_BYTES {
            return Ok(None);
        }
        let mut missing_only = TolerancePolicy::disabled();
        missing_only.missing_letter = true;
        missing_only.max_corrections = 1;
        missing_only.max_total_cost = tolerance.max_total_cost;
        let mut paths = lexicon
            .pinyin
            .segment_tolerant(input, missing_only)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
            .into_iter()
            .filter(|path| {
                path.corrections.len() == 1 && path.correction.kind == CorrectionKind::MissingLetter
            })
            .collect::<Vec<_>>();
        paths.truncate(MAX_FAST_MISSING_LETTER_PATHS);
        if paths.is_empty() {
            return Ok(None);
        }
        let corrected =
            self.resolve_tolerant_paths(lexicon, input, top_k, beam_width, &paths, true)?;
        Ok(corrected.filter(|resolution| {
            resolution.candidates.first().is_some_and(|candidate| {
                let coverage = candidate.lexical_coverage;
                candidate.source_role == LexiconLayerRole::Trusted
                    && coverage.total_syllables > 0
                    && coverage.covered_syllables * COHERENT_DECODE_COVERAGE_DENOMINATOR
                        >= coverage.total_syllables * COHERENT_DECODE_COVERAGE_NUMERATOR
            })
        }))
    }

    /// Diagnoses recall stages without changing the product IPC payload or synchronous key path.
    ///
    /// `generation_rank` is measured in the target-compatible Top-K pool before the joint
    /// correction-cost competition. `after_cost_rank` is measured after the normal joint
    /// resolver, before the host's optional contextual reranker and IPC truncation.
    pub fn diagnose_target(
        &mut self,
        lexicon: &Lexicon,
        request: TargetDiagnosisRequest<'_>,
    ) -> io::Result<TargetDiagnostics> {
        let TargetDiagnosisRequest {
            input,
            target,
            pronunciations,
            top_k,
            beam_width,
            tolerance,
        } = request;
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        validate_limit(beam_width, MAX_BEAM_WIDTH, "beam-width")?;
        let target_readings = pronunciations
            .iter()
            .map(|candidate| candidate.pinyin.as_str())
            .collect::<BTreeSet<_>>();
        let lexicon_hit = !target_readings.is_empty();
        let mut compatible_paths = BTreeMap::<Vec<String>, String>::new();

        if let Some(segmented) = lexicon
            .pinyin
            .segment_longest_prefix(input, MAX_SEGMENTATION_PATHS)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
            .filter(|segmented| segmented.consumed_input_bytes == input.len())
        {
            for path in segmented.paths {
                if target_readings.contains(path.join(" ").as_str()) {
                    compatible_paths
                        .entry(path)
                        .or_insert_with(|| "exact".into());
                }
            }
        }

        let mut tolerant_paths = lexicon
            .pinyin
            .segment_tolerant(input, tolerance)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        tolerant_paths.extend(
            lexicon
                .pinyin
                .segment_tolerant_competing(input, tolerance)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?,
        );
        tolerant_paths.sort_by(|left, right| {
            left.total_cost
                .cmp(&right.total_cost)
                .then_with(|| left.syllables.cmp(&right.syllables))
        });
        for path in tolerant_paths {
            if !target_readings.contains(path.syllables.join(" ").as_str()) {
                continue;
            }
            let label = path
                .corrections
                .iter()
                .map(|correction| correction_kind_name(correction.kind))
                .collect::<Vec<_>>()
                .join("+");
            compatible_paths.entry(path.syllables).or_insert(label);
        }

        let correction_path = compatible_paths
            .values()
            .next()
            .cloned()
            .unwrap_or_else(|| "none".into());
        let paths = compatible_paths.keys().cloned().collect::<Vec<_>>();
        let generation_rank = if paths.is_empty() {
            None
        } else {
            let exact = lexicon.query_paths(&paths, top_k)?;
            if exact.is_empty() {
                self.decode_paths(lexicon, &paths, top_k, beam_width, false)?
                    .iter()
                    .position(|candidate| candidate.text == target)
                    .map(|position| position + 1)
            } else {
                exact
                    .iter()
                    .position(|candidate| candidate.term == target)
                    .map(|position| position + 1)
            }
        };
        let mut resolver = IncrementalDecoder::default();
        let after_cost_rank = resolver
            .resolve_with_policy(lexicon, input, top_k, beam_width, tolerance)?
            .and_then(|resolution| {
                resolution
                    .candidates
                    .iter()
                    .position(|candidate| candidate.term == target)
                    .map(|position| position + 1)
            });
        Ok(TargetDiagnostics {
            lexicon_hit,
            correction_path_available: !paths.is_empty(),
            correction_path,
            generation_rank,
            after_cost_rank,
        })
    }

    /// A duplicate followed by an unfinished syllable needs one deletion and predictive
    /// completion, not a second edit of an otherwise correct tail. Keep the search bounded and
    /// preserve the original byte span; no typed letter after the deletion may be substituted.
    fn resolve_repeated_letter_active_completion(
        &mut self,
        lexicon: &Lexicon,
        input: &str,
        top_k: usize,
        beam_width: usize,
        policy: TolerancePolicy,
    ) -> io::Result<Option<CandidateResolution>> {
        if !policy.active_completion
            || !policy.extra_letter
            || policy.max_corrections == 0
            || policy.max_extra_letters == 0
            || policy.max_total_cost < CorrectionKind::ExtraLetter.cost()
            || !input.bytes().all(|byte| byte.is_ascii_lowercase())
        {
            return Ok(None);
        }
        let mut attempts = 0;
        for (start, pair) in input.as_bytes().windows(2).enumerate() {
            if pair[0] != pair[1] {
                continue;
            }
            attempts += 1;
            if attempts > 4 {
                break;
            }
            let mut corrected = input.to_owned();
            corrected.remove(start + 1);
            let Some(prefix) = lexicon
                .pinyin
                .segment_longest_prefix(&corrected, 1)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
            else {
                continue;
            };
            if prefix.consumed_input_bytes == corrected.len() {
                continue;
            }
            let Some(mut completion) =
                self.resolve_active_completion(lexicon, &corrected, top_k, beam_width, true)?
            else {
                continue;
            };
            completion.consumed_input_bytes = input.len();
            completion.correction = Some(PinyinCorrection {
                kind: CorrectionKind::ExtraLetter,
                input_start: start,
                input_end: start + 2,
                typed: input[start..start + 2].to_owned(),
                corrected_syllable: input[start..start + 1].to_owned(),
                cost: CorrectionKind::ExtraLetter.cost(),
            });
            completion.correction_count = 1;
            completion.correction_cost = CorrectionKind::ExtraLetter.cost();
            return Ok(Some(completion));
        }
        Ok(None)
    }

    fn resolve_active_completion(
        &mut self,
        lexicon: &Lexicon,
        input: &str,
        top_k: usize,
        beam_width: usize,
        allow_composed: bool,
    ) -> io::Result<Option<CandidateResolution>> {
        let paths = lexicon
            .pinyin
            .complete_active_syllable(input, ime_pinyin::MAX_ACTIVE_COMPLETION_PATHS)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        if paths.is_empty() {
            return Ok(None);
        }
        let completion_top_k = if allow_composed {
            top_k.min(MAX_ACTIVE_COMPLETION_COMPOSED_CANDIDATES)
        } else {
            top_k
        };
        let mut candidates = lexicon.query_paths(&paths, completion_top_k)?;
        if candidates.is_empty() && allow_composed {
            // Product phrases are commonly compositions of dictionary terms rather than one
            // direct entry. Reuse the prefix beam retained by the incremental decoder and extend
            // only the bounded active-syllable paths. This keeps `mian fei zheng sh` on the cheap
            // completion path and can produce `免费证书` without opening the global typo
            // lattice.
            candidates = self
                .decode_completion_paths(
                    lexicon,
                    &paths,
                    top_k.min(MAX_ACTIVE_COMPLETION_COMPOSED_CANDIDATES),
                    beam_width.min(MAX_ACTIVE_COMPLETION_COMPOSED_BEAM_WIDTH),
                )?
                .into_iter()
                .map(|result| Candidate {
                    stable_id: stable_candidate_id(&result.text, &result.pinyin),
                    term: result.text,
                    pinyin: result.pinyin,
                    weight: result.score,
                    score_kind: CandidateScoreKind::DecoderLogScore,
                    source_role: LexiconLayerRole::Trusted,
                    lexical_coverage: result.lexical_coverage,
                    terms: result.terms,
                    term_pinyin: result.term_pinyin,
                })
                .collect();
        }
        Ok((!candidates.is_empty()).then_some(CandidateResolution {
            consumed_input_bytes: input.len(),
            candidates,
            kind: CandidateResolutionKind::Completion,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        }))
    }

    fn resolve_final_syllable_extension(
        &self,
        lexicon: &Lexicon,
        input: &str,
        top_k: usize,
        minimum_added_bytes: usize,
    ) -> io::Result<Option<CandidateResolution>> {
        let paths = lexicon
            .pinyin
            .extend_final_syllable(input, ime_pinyin::MAX_ACTIVE_COMPLETION_PATHS)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
            .into_iter()
            .filter(|path| {
                let compact_bytes = path.iter().map(String::len).sum::<usize>();
                let extension_bytes = compact_bytes.saturating_sub(input.len());
                extension_bytes >= minimum_added_bytes
                    && (minimum_added_bytes <= 1
                        || path
                            .iter()
                            .flat_map(|syllable| syllable.bytes())
                            .nth(input.len())
                            .is_some_and(|byte| matches!(byte, b'a' | b'e' | b'i' | b'o' | b'u')))
            })
            .collect::<Vec<_>>();
        if paths.is_empty() {
            return Ok(None);
        }
        let candidates = lexicon.query_paths(&paths, top_k)?;
        Ok((!candidates.is_empty()).then_some(CandidateResolution {
            consumed_input_bytes: input.len(),
            candidates,
            kind: CandidateResolutionKind::Completion,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        }))
    }

    fn resolve_supported_word_extension(
        &mut self,
        lexicon: &Lexicon,
        input: &str,
        exact: &CandidateResolution,
        top_k: usize,
        beam_width: usize,
    ) -> io::Result<Option<CandidateResolution>> {
        let Some(base) = exact.candidates.first() else {
            return Ok(None);
        };
        let Some(head) = base.terms.first().filter(|word| word.chars().count() >= 2) else {
            return Ok(None);
        };
        // A different segmentation of the SAME displayed text can prove a completed tail.
        // Do not let a high-frequency single-character representation hide that evidence.
        for same_text in exact.candidates.iter().filter(|c| c.term == base.term) {
            if let Some((word, reading)) = same_text.terms.last().zip(same_text.term_pinyin.last())
                && reading.split_ascii_whitespace().count() >= 2
                && lexicon
                    .query_dictionary_key(reading, MAX_EDGE_CANDIDATES)?
                    .iter()
                    .any(|entry| entry.term == *word && entry.source_role.is_trusted())
            {
                return Ok(None);
            }
        }
        let paths = lexicon
            .pinyin
            .extend_final_syllable(input, ime_pinyin::MAX_ACTIVE_COMPLETION_PATHS)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?
            .into_iter()
            .filter(|path| {
                (3..=8).contains(&path.len()) && {
                    let added = path
                        .iter()
                        .map(String::len)
                        .sum::<usize>()
                        .saturating_sub(input.len());
                    (1..=3).contains(&added)
                }
            })
            .collect::<Vec<_>>();
        if paths.is_empty() {
            return Ok(None);
        }
        let exact_best_paths = self.best_path_results.clone();
        let exact_pairwise = self.pairwise_alternate_candidate_ids.clone();
        let decoded =
            self.decode_completion_paths(lexicon, &paths, top_k.min(8), beam_width.min(8));
        self.best_path_results = exact_best_paths;
        self.pairwise_alternate_candidate_ids = exact_pairwise;
        let mut candidates = decoded?
            .into_iter()
            .filter(|r| {
                r.terms.first() == Some(head)
                    && r.terms.len() >= 2
                    && r.term_pinyin
                        .last()
                        .is_some_and(|p| p.split_ascii_whitespace().count() >= 2)
                    && r.trusted_lexical_coverage.covered_syllables
                        > base.lexical_coverage.covered_syllables
                    && r.pinyin.replace(' ', "").starts_with(input)
            })
            .map(|r| Candidate {
                stable_id: stable_candidate_id(&r.text, &r.pinyin),
                term: r.text,
                pinyin: r.pinyin,
                weight: r.score,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: r.trusted_lexical_coverage,
                terms: r.terms,
                term_pinyin: r.term_pinyin,
            })
            .collect::<Vec<_>>();
        let adjusted = |c: &Candidate| {
            c.base_log_score()
                - f64::from(COMPLETION_ADDED_BYTE_COST)
                    * c.pinyin.replace(' ', "").len().saturating_sub(input.len()) as f64
        };
        candidates.sort_by(|a, b| adjusted(b).total_cmp(&adjusted(a)));
        if candidates.is_empty() {
            return Ok(None);
        }
        Ok(Some(CandidateResolution {
            kind: CandidateResolutionKind::Completion,
            candidates,
            consumed_input_bytes: input.len(),
            correction: None,
            correction_count: 0,
            correction_cost: 0,
        }))
    }

    fn resolve_tolerant(
        &mut self,
        lexicon: &Lexicon,
        input: &str,
        top_k: usize,
        beam_width: usize,
        options: TolerantResolveOptions,
    ) -> io::Result<Option<CandidateResolution>> {
        let TolerantResolveOptions {
            policy,
            compete_with_exact_segmentation,
            allow_decoded_fallback,
        } = options;
        if input.len() > MAX_SYNCHRONOUS_TOLERANT_INPUT_BYTES {
            return Ok(None);
        }
        let mut paths = Vec::<TolerantSegmentation>::new();
        if compete_with_exact_segmentation && policy.active_completion && policy.missing_letter {
            paths.extend(
                lexicon
                    .pinyin
                    .segment_final_syllable_missing_letter(
                        input,
                        ime_pinyin::MAX_ACTIVE_COMPLETION_PATHS,
                    )
                    .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?,
            );
        }
        let general_paths = if compete_with_exact_segmentation {
            lexicon.pinyin.segment_tolerant_competing(input, policy)
        } else {
            lexicon.pinyin.segment_tolerant(input, policy)
        }
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        for path in general_paths {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        paths.truncate(MAX_COMBINED_TOLERANT_PATHS);
        if paths.is_empty() {
            return Ok(None);
        }

        self.resolve_tolerant_paths(
            lexicon,
            input,
            top_k,
            beam_width,
            &paths,
            allow_decoded_fallback,
        )
    }

    fn resolve_final_syllable_missing_letter(
        &mut self,
        lexicon: &Lexicon,
        input: &str,
        top_k: usize,
        beam_width: usize,
        allow_decoded_fallback: bool,
    ) -> io::Result<Option<CandidateResolution>> {
        let paths = lexicon
            .pinyin
            .segment_final_syllable_missing_letter(input, ime_pinyin::MAX_ACTIVE_COMPLETION_PATHS)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        if paths.is_empty() {
            return Ok(None);
        }
        self.resolve_tolerant_paths(
            lexicon,
            input,
            top_k,
            beam_width,
            &paths,
            allow_decoded_fallback,
        )
    }

    fn resolve_tolerant_paths(
        &mut self,
        lexicon: &Lexicon,
        input: &str,
        top_k: usize,
        beam_width: usize,
        paths: &[TolerantSegmentation],
        allow_decoded_fallback: bool,
    ) -> io::Result<Option<CandidateResolution>> {
        let mut exact_candidates = Vec::<(&TolerantSegmentation, Candidate, f32)>::new();
        for path in paths {
            let candidates = lexicon.query_paths(std::slice::from_ref(&path.syllables), top_k)?;
            for candidate in candidates {
                let score = tolerant_candidate_score(path, &candidate);
                if let Some(current) = exact_candidates.iter_mut().find(|(_, existing, _)| {
                    existing.stable_id == candidate.stable_id || existing.term == candidate.term
                }) {
                    if score > current.2 {
                        *current = (path, candidate, score);
                    }
                } else {
                    exact_candidates.push((path, candidate, score));
                }
            }
        }
        exact_candidates.sort_by(|left, right| {
            right
                .2
                .total_cmp(&left.2)
                .then_with(|| compare_tolerant_choice(left.0, &left.1, right.0, &right.1))
        });
        exact_candidates.truncate(top_k);
        if let Some((path, _, _)) = exact_candidates.first() {
            let path = *path;
            let candidates = exact_candidates
                .into_iter()
                .map(|(_, candidate, _)| candidate)
                .collect();
            return Ok(Some(CandidateResolution {
                consumed_input_bytes: input.len(),
                candidates,
                kind: CandidateResolutionKind::Exact,
                correction: Some(path.correction.clone()),
                correction_cost: path.total_cost,
                correction_count: u8::try_from(path.corrections.len()).unwrap_or(u8::MAX),
            }));
        }
        if !allow_decoded_fallback {
            return Ok(None);
        }

        let syllable_paths = paths
            .iter()
            .map(|path| path.syllables.clone())
            .collect::<Vec<_>>();
        let decoded = self.decode_paths(lexicon, &syllable_paths, MAX_TOP_K, beam_width, false)?;
        let mut decoded_candidates = decoded
            .into_iter()
            .filter_map(|result| {
                let path = paths
                    .iter()
                    .find(|path| path.syllables.join(" ") == result.pinyin)?;
                let score = result.score
                    - f32::from(path.total_cost) / 100.0 * JOINT_EDIT_LOG_PENALTY_PER_100;
                Some((
                    path,
                    Candidate {
                        stable_id: stable_candidate_id(&result.text, &result.pinyin),
                        term: result.text,
                        pinyin: result.pinyin,
                        weight: result.score,
                        score_kind: CandidateScoreKind::DecoderLogScore,
                        source_role: LexiconLayerRole::Trusted,
                        lexical_coverage: result.lexical_coverage,
                        terms: result.terms,
                        term_pinyin: result.term_pinyin,
                    },
                    score,
                ))
            })
            .collect::<Vec<_>>();
        decoded_candidates.sort_by(|left, right| {
            right
                .2
                .total_cmp(&left.2)
                .then_with(|| compare_tolerant_choice(left.0, &left.1, right.0, &right.1))
        });
        decoded_candidates.dedup_by(|left, right| {
            left.1.stable_id == right.1.stable_id || left.1.term == right.1.term
        });
        decoded_candidates.truncate(top_k);
        let Some((path, _, _)) = decoded_candidates.first() else {
            return Ok(None);
        };
        let path = *path;
        let candidates = decoded_candidates
            .into_iter()
            .map(|(_, candidate, _)| candidate)
            .collect::<Vec<_>>();
        Ok((!candidates.is_empty()).then_some(CandidateResolution {
            consumed_input_bytes: input.len(),
            candidates,
            kind: CandidateResolutionKind::Decoded,
            correction: Some(path.correction.clone()),
            correction_cost: path.total_cost,
            correction_count: u8::try_from(path.corrections.len()).unwrap_or(u8::MAX),
        }))
    }

    fn decode_paths(
        &mut self,
        lexicon: &Lexicon,
        paths: &[Vec<String>],
        top_k: usize,
        beam_width: usize,
        recall_only_is_lexical_evidence: bool,
    ) -> io::Result<Vec<DecodeResult>> {
        self.decode_paths_scored(
            lexicon,
            paths,
            top_k,
            beam_width,
            recall_only_is_lexical_evidence,
            false,
        )
    }

    fn decode_completion_paths(
        &mut self,
        lexicon: &Lexicon,
        paths: &[Vec<String>],
        top_k: usize,
        beam_width: usize,
    ) -> io::Result<Vec<DecodeResult>> {
        let neutral = self.decode_paths_scored(lexicon, paths, top_k, beam_width, false, false)?;
        let Some(model) = lexicon
            .word_transition_model
            .as_ref()
            .filter(|m| m.supports_completion())
        else {
            return Ok(neutral);
        };
        let mut scored =
            self.decode_paths_scored(lexicon, paths, top_k, beam_width, false, true)?;
        // Preserve a real frequency-only reference even when association ranking changes
        // the beam. The presentation policy can then abstain from topic-based reordering.
        if top_k >= 2
            && let Some(mut reference) = neutral.into_iter().next()
            && !scored.iter().any(|r| same_decode_path(r, &reference))
        {
            reference.score += reference
                .terms
                .windows(2)
                .map(|w| model.completion_bonus(&w[0], &w[1]))
                .filter(|v| v.is_finite())
                .map(|v| v.clamp(0.0, 3.0))
                .sum::<f32>();
            scored.truncate(top_k - 1);
            scored.push(reference);
            scored.sort_by(compare_decode_result);
        }
        Ok(scored)
    }

    fn decode_paths_scored(
        &mut self,
        lexicon: &Lexicon,
        paths: &[Vec<String>],
        top_k: usize,
        beam_width: usize,
        recall_only_is_lexical_evidence: bool,
        completion_scoring: bool,
    ) -> io::Result<Vec<DecodeResult>> {
        let completion_scoring = completion_scoring
            && lexicon
                .word_transition_model
                .as_ref()
                .is_some_and(|m| m.supports_completion());
        let profile = (std::env::var_os("CNIME_TRACE_CORE_TIMING").as_deref()
            == Some(std::ffi::OsStr::new("1")))
        .then(std::time::Instant::now);
        self.pairwise_alternate_candidate_ids.clear();
        let mut best = BTreeMap::<DecodePathIdentity, DecodeResult>::new();
        let mut next_caches = Vec::<PathDecodeCache>::new();
        let mut best_path_results = Vec::<DecodeResult>::new();
        let minimum_syllables = paths.iter().map(Vec::len).min().unwrap_or_default();
        for path in paths {
            let transitions_enabled = recall_only_is_lexical_evidence
                && lexicon.word_transition_model.as_ref().is_some_and(|model| {
                    path.iter().map(String::len).sum::<usize>() >= model.minimum_input_bytes()
                });
            let previous = self
                .cache_groups
                .iter()
                .filter(|group| group.beam_width == beam_width)
                .flat_map(|group| group.caches.iter())
                // Tail alternatives in this request share most of their prefix too.
                // Reuse completed frontiers before rebuilding the same head for each path.
                .chain(next_caches.iter())
                .filter(|cache| {
                    cache.transitions_enabled == transitions_enabled
                        && cache.completion_scoring == completion_scoring
                })
                .max_by_key(|cache| common_syllable_prefix(&cache.syllables, path));
            let cache = lexicon.extend_path_cache_scored(
                previous,
                path,
                beam_width,
                MAX_EDGE_CANDIDATES,
                false,
                recall_only_is_lexical_evidence,
                completion_scoring,
            )?;
            let path_cost = extra_segmentation_cost(path.len(), minimum_syllables);
            let mut path_results = results_from_cache(&cache, beam_width);
            if let Some(mut path_best) = path_results.first().cloned() {
                path_best.score -= path_cost;
                best_path_results.push(path_best);
            }
            for mut result in path_results.drain(..) {
                result.score -= path_cost;
                let identity = DecodePathIdentity::from(&result);
                match best.get(&identity) {
                    Some(current) if current.score >= result.score => {}
                    _ => {
                        best.insert(identity, result);
                    }
                }
            }
            retain_best_cache(&mut next_caches, cache);
        }
        // Narrow completion searches and full decoding have different frontier contracts.
        // Keep a bounded set of profiles so completing one syllable does not discard the
        // expensive full-prefix frontier, or reuse a narrow beam as if it were a full one.
        if let Some(index) = self.cache_groups.iter().position(|group| {
            group.beam_width == beam_width
                && group.recall_only_is_lexical_evidence == recall_only_is_lexical_evidence
                && group.completion_scoring == completion_scoring
        }) {
            self.cache_groups.remove(index);
        }
        if self.cache_groups.len() == 4 {
            self.cache_groups.remove(0);
        }
        self.cache_groups.push(DecodeCacheGroup {
            beam_width,
            recall_only_is_lexical_evidence,
            completion_scoring,
            caches: next_caches,
        });
        best_path_results.sort_by(compare_decode_result);
        best_path_results.dedup_by(|left, right| same_decode_path(left, right));
        best_path_results.truncate(MAX_CACHED_SEGMENTATIONS);
        self.best_path_results = best_path_results;
        let mut results = best.into_values().collect::<Vec<_>>();
        results.sort_by(compare_decode_result);
        let beam_us = profile.map(|start| start.elapsed().as_micros());
        let repeated_rescues = repeated_progressive_recall(
            lexicon,
            paths,
            MAX_REPEATED_PROGRESSIVE_RESCUES.min(top_k),
            recall_only_is_lexical_evidence,
        )?;
        let rescue_limit = if top_k >= MIN_PAIRWISE_ALTERNATE_RECALL_TOP_K {
            top_k / 2
        } else {
            0
        };
        let rescues = self.pairwise_alternate_recall(
            lexicon,
            &results,
            rescue_limit,
            recall_only_is_lexical_evidence,
        )?;
        let rescues_us = profile.map(|start| start.elapsed().as_micros());
        retain_diverse_decode_results(&mut results, top_k);
        let mut identities = results
            .iter()
            .map(DecodePathIdentity::from)
            .collect::<BTreeSet<_>>();
        let unique_repeated_rescues = repeated_rescues
            .into_iter()
            .filter(|result| identities.insert(DecodePathIdentity::from(result)))
            .collect::<Vec<_>>();
        let unique_pairwise_rescues = rescues
            .into_iter()
            .filter(|result| identities.insert(DecodePathIdentity::from(result)))
            .take(rescue_limit)
            .collect::<Vec<_>>();
        self.pairwise_alternate_candidate_ids = unique_pairwise_rescues
            .iter()
            .map(|result| stable_candidate_id(&result.text, &result.pinyin))
            .collect();
        if !unique_repeated_rescues.is_empty() || !unique_pairwise_rescues.is_empty() {
            let keep_primary =
                top_k.saturating_sub(unique_repeated_rescues.len() + unique_pairwise_rescues.len());
            results.truncate(keep_primary);
            results.extend(unique_repeated_rescues);
            results.extend(unique_pairwise_rescues);
            results.sort_by(compare_decode_result);
        }
        if let Some(start) = profile {
            eprintln!(
                "trace=core_timing raw={} paths={} beam_us={} through_rescues_us={} total_us={}",
                paths.first().map_or(String::new(), |path| path.concat()),
                paths.len(),
                beam_us.unwrap_or(0),
                rescues_us.unwrap_or(0),
                start.elapsed().as_micros()
            );
        }
        Ok(results)
    }

    fn pairwise_alternate_recall(
        &self,
        lexicon: &Lexicon,
        ranked: &[DecodeResult],
        limit: usize,
        recall_only_is_lexical_evidence: bool,
    ) -> io::Result<Vec<DecodeResult>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let Some(seed) = ranked.iter().find(|result| {
            let terms = result.term_pinyin.len();
            (MIN_PAIRWISE_ALTERNATE_RECALL_TERMS..=MAX_PAIRWISE_ALTERNATE_RECALL_TERMS)
                .contains(&terms)
                && result.pinyin.split_ascii_whitespace().count()
                    >= MIN_PAIRWISE_ALTERNATE_RECALL_SYLLABLES
                && result.terms.len() == terms
                && result.candidate_ids.len() == terms
                && result.lexical_coverage.covered_syllables
                    * MAX_PAIRWISE_ALTERNATE_RECALL_COVERAGE_DENOMINATOR
                    <= result.lexical_coverage.total_syllables
                        * MAX_PAIRWISE_ALTERNATE_RECALL_COVERAGE_NUMERATOR
        }) else {
            return Ok(Vec::new());
        };

        let mut edges = Vec::<Vec<RecallEdgeChoice>>::with_capacity(seed.terms.len());
        for ((reading, base_id), base_term) in seed
            .term_pinyin
            .iter()
            .zip(&seed.candidate_ids)
            .zip(&seed.terms)
        {
            let Some(hit) = lexicon.find_key_hit(reading, MAX_PAIRWISE_ALTERNATES_PER_EDGE)?
            else {
                return Ok(Vec::new());
            };
            let entries = lexicon.hit_entries(&hit, MAX_PAIRWISE_ALTERNATES_PER_EDGE)?;
            let mut choices = Vec::with_capacity(entries.len());
            for entry in entries {
                let (candidate, role) = lexicon.hit_candidate(&entry, reading);
                choices.push(RecallEdgeChoice { candidate, role });
            }
            let Some(base_index) = choices.iter().position(|choice| {
                choice.candidate.stable_id == *base_id && choice.candidate.term == *base_term
            }) else {
                return Ok(Vec::new());
            };
            choices.swap(0, base_index);
            edges.push(choices);
        }

        let mut by_adjacent_pair = Vec::<Vec<DecodeResult>>::new();
        for left_index in 0..edges.len().saturating_sub(1) {
            let right_index = left_index + 1;
            let left_alternates = &edges[left_index][1..];
            let right_alternates = &edges[right_index][1..];
            if left_alternates.is_empty() || right_alternates.is_empty() {
                continue;
            }
            let mut pair = Vec::with_capacity(
                left_alternates.len() + right_alternates.len().saturating_sub(1),
            );
            let best_left = &left_alternates[0];
            for right in right_alternates {
                pair.push(build_pairwise_alternate_result(
                    seed,
                    &edges,
                    left_index,
                    best_left,
                    right_index,
                    right,
                    recall_only_is_lexical_evidence,
                ));
            }
            let best_right = &right_alternates[0];
            for left in left_alternates.iter().skip(1) {
                pair.push(build_pairwise_alternate_result(
                    seed,
                    &edges,
                    left_index,
                    left,
                    right_index,
                    best_right,
                    recall_only_is_lexical_evidence,
                ));
            }
            by_adjacent_pair.push(pair);
        }

        let mut output = Vec::with_capacity(limit);
        let mut offset = 0;
        while output.len() < limit {
            let mut added = false;
            for pair in &by_adjacent_pair {
                if let Some(result) = pair.get(offset) {
                    output.push(result.clone());
                    added = true;
                    if output.len() == limit {
                        break;
                    }
                }
            }
            if !added {
                break;
            }
            offset += 1;
        }
        Ok(output)
    }

    fn append_ephemeral_combinations(
        &mut self,
        lexicon: &Lexicon,
        paths: &[Vec<String>],
        candidates: &mut Vec<Candidate>,
        top_k: usize,
        beam_width: usize,
    ) -> io::Result<()> {
        let recall_limit = top_k.min(EPHEMERAL_COMBINATION_RECALL_K);
        let saturated = candidates.len() >= recall_limit;
        let bounded_paths = paths
            .iter()
            .filter(|path| path.len() <= EPHEMERAL_COMBINATION_MAX_CHARACTERS)
            .collect::<Vec<_>>();
        if bounded_paths.is_empty()
            || (saturated && bounded_paths.iter().all(|path| path.len() < 3))
        {
            return Ok(());
        }
        let exact_readings = candidates
            .iter()
            .map(|candidate| candidate.pinyin.clone())
            .collect::<BTreeSet<_>>();
        let exact_paths = paths
            .iter()
            .filter(|path| exact_readings.contains(path.join(" ").as_str()))
            .cloned()
            .collect::<Vec<_>>();
        let decoded = self.decode_paths(lexicon, &exact_paths, top_k, beam_width, true)?;
        if saturated {
            // Saturated exact pools keep their established order. The host can inspect this
            // already-built bounded cache when it needs one composed competitor, without making
            // core/TIP snapshots lose low-rank homophones or prefix characters.
            return Ok(());
        }
        for result in decoded {
            let characters = result.text.chars().count();
            if !(2..=EPHEMERAL_COMBINATION_MAX_SEGMENTS).contains(&result.terms.len())
                || characters > EPHEMERAL_COMBINATION_MAX_CHARACTERS
            {
                continue;
            }
            let candidate = Candidate {
                stable_id: stable_candidate_id(&result.text, &result.pinyin),
                term: result.text,
                pinyin: result.pinyin,
                weight: result.score,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: result.lexical_coverage,
                terms: result.terms,
                term_pinyin: result.term_pinyin,
            };
            if let Some(existing) = candidates
                .iter_mut()
                .find(|existing| existing.term == candidate.term)
            {
                // A surface may expose a composed representation, but its stronger exact score
                // must survive. Both original word-boundary paths remain in cached recall.
                if candidate.lexical_coverage.covered_syllables > 0
                    && (existing.terms.len() == 1
                        || candidate.lexical_coverage.covered_syllables
                            > existing.lexical_coverage.covered_syllables
                        || candidate.base_log_score() > existing.base_log_score())
                {
                    let mut represented = candidate;
                    represented.retain_stronger_score(existing);
                    *existing = represented;
                }
                continue;
            }
            candidates.push(candidate);
            if candidates.len() >= recall_limit {
                break;
            }
        }
        Ok(())
    }
}

fn correction_kind_name(kind: CorrectionKind) -> &'static str {
    match kind {
        CorrectionKind::KeyboardNeighbor => "neighbor-key",
        CorrectionKind::TransposedLetters => "transposition",
        CorrectionKind::MissingLetter => "missing-letter",
        CorrectionKind::ExtraLetter => "extra-letter",
        CorrectionKind::FuzzyInitial => "fuzzy-initial",
        CorrectionKind::FuzzyFinal => "fuzzy-final",
    }
}

impl fmt::Debug for Lexicon {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Lexicon")
            .field("entry_count", &self.metadata.entry_count)
            .field("key_count", &self.metadata.key_count)
            .field("syllable_count", &self.metadata.syllable_count)
            .field("file_bytes", &self.metadata.file_bytes)
            .field("key_lookup_bytes", &self.key_lookup.bytes())
            .field("mapped", &self.storage.is_mapped())
            .finish()
    }
}

impl Lexicon {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::from_storage(Storage::open(path)?)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> io::Result<Self> {
        Self::from_storage(Storage::owned(bytes))
    }

    fn from_storage(storage: Storage) -> io::Result<Self> {
        if storage.bytes().starts_with(b"CNIMELX5") {
            let v5 = format_v5::V5Index::parse_and_validate(storage.bytes())?;
            let metadata = Metadata {
                format_version: COMPACT_V5_FORMAT_VERSION,
                file_bytes: v5.metadata.file_bytes,
                entry_count: v5.metadata.entry_count,
                key_count: v5.metadata.key_count,
                syllable_count: v5.metadata.syllable_count,
                max_key_syllables: v5.metadata.max_key_syllables,
                key_table_offset: 0,
                entry_table_offset: 0,
                blob_offset: 0,
            };
            let pinyin = PinyinTable::new_full_pinyin(v5.syllables.clone())
                .map_err(|error| invalid(format!("invalid syllable table: {error}")))?;
            return Ok(Self {
                storage,
                metadata,
                pinyin,
                key_lookup: KeyLookupIndex::empty(),
                v5: Some(v5),
                word_transition_model: None,
                standalone_extension: None,
                #[cfg(feature = "calibration")]
                multi_syllable_reward: MULTI_SYLLABLE_REWARD,
                #[cfg(feature = "calibration")]
                recall_only_long_term_penalty: 0.0,
            });
        }
        let validation = format::validate(storage.bytes())?;
        let pinyin = PinyinTable::new_full_pinyin(validation.syllables)
            .map_err(|error| invalid(format!("invalid syllable table: {error}")))?;
        let key_lookup = KeyLookupIndex::build(&storage, &validation.metadata)?;
        Ok(Self {
            storage,
            metadata: validation.metadata,
            pinyin,
            key_lookup,
            v5: None,
            word_transition_model: None,
            standalone_extension: None,
            #[cfg(feature = "calibration")]
            multi_syllable_reward: MULTI_SYLLABLE_REWARD,
            #[cfg(feature = "calibration")]
            recall_only_long_term_penalty: 0.0,
        })
    }

    pub fn set_word_transition_model(&mut self, model: Arc<dyn WordTransitionModel>) {
        self.word_transition_model = Some(model);
    }

    /// Lets composed paths use one-character entries the language-guided recall cannot reach
    /// (docs/145).
    ///
    /// The recall reads the first `edge_limit` entries of a key in stored order, which follows the
    /// entry weights. The weight of a one-character entry counts every occurrence of the
    /// character, inside words included, so a character that is rare in text but a word of its own
    /// (酶, 膜, 碳) lies behind more frequent characters of its syllable that mostly occur inside
    /// words, and no composed path could use it: 催化酶 was never offered.
    ///
    /// With an extension set, up to `edges` further entries of a one-syllable key are edges of a
    /// longer input as well: entries after the first `reach`, among the first
    /// [`STANDALONE_EDGE_SCAN`], whose character has a standalone change measured against that
    /// entry, best by changed weight. Such an entry is weighed with its change by the recall and
    /// by [`Self::path_lexical_score_with`] alike, so a path's score does not depend on how it was
    /// found. Nothing else changes: the recall searches the paths that hold an added entry apart
    /// from the ordinary ones and returns at most `results` of them after its ordinary results,
    /// each only when it orders above the last of those (it would have been a result, had it
    /// been allowed to displace one); entries within reach, the exact beam and a path that is one
    /// entry keep their weights. The recall uses the extension only when its `edge_limit` equals
    /// `reach`.
    pub fn set_standalone_extension(&mut self, extension: Option<StandaloneExtension>) {
        self.standalone_extension = extension
            .filter(|extension| !extension.characters.is_empty() && extension.edges > 0)
            .map(Arc::new);
    }

    /// The entries of the one-syllable key `reading` that `extension` adds, best first.
    fn standalone_extension_entries_for_key<'h>(
        &'h self,
        extension: &StandaloneExtension,
        hit: &'h KeyHit<'h>,
    ) -> io::Result<Vec<StandaloneEntry<'h>>> {
        let all = self.hit_entries(hit, STANDALONE_EDGE_SCAN)?;
        let scanned = all.len();
        let mut added = Vec::<StandaloneEntry<'h>>::new();
        for entry in all.iter().skip(extension.reach.min(scanned)) {
            let term = entry.term;
            let mut characters = term.chars();
            let (Some(character), None) = (characters.next(), characters.next()) else {
                continue;
            };
            let Some(standalone) = extension.characters.get(&character) else {
                continue;
            };
            let weight_ln = entry.weight.max(0.0001).ln();
            if (weight_ln - standalone.weight_ln).abs() > STANDALONE_WEIGHT_TOLERANCE
                || added.iter().any(|seen| seen.term == term)
            {
                continue;
            }
            added.push(StandaloneEntry {
                term,
                changed_weight_ln: weight_ln + standalone.change,
                trusted: entry.trusted_for_correction,
            });
        }
        if added.is_empty() {
            return Ok(added);
        }
        // A character with an entry within reach is an edge already.
        for entry in all.iter().take(extension.reach.min(scanned)) {
            added.retain(|seen| seen.term != entry.term);
        }
        // Stable: equal changed weights keep the stored order.
        added.sort_by(|left, right| right.changed_weight_ln.total_cmp(&left.changed_weight_ln));
        added.truncate(extension.edges);
        Ok(added)
    }

    /// What the standalone extension adds to the logarithm of the weight of `term` under
    /// `reading` as one term of a longer path: the character's change when the entry is one the
    /// extension adds to the recall's edges, and zero otherwise.
    fn standalone_extension_change(&self, term: &str, reading: &str) -> io::Result<f32> {
        let Some(extension) = self.standalone_extension.as_deref() else {
            return Ok(0.0);
        };
        let mut characters = term.chars();
        let (Some(character), None) = (characters.next(), characters.next()) else {
            return Ok(0.0);
        };
        let Some(standalone) = extension.characters.get(&character) else {
            return Ok(0.0);
        };
        let Some(hit) = self.find_key_hit(reading, STANDALONE_EDGE_SCAN)? else {
            return Ok(0.0);
        };
        let added = self
            .standalone_extension_entries_for_key(extension, &hit)?
            .iter()
            .any(|entry| entry.term == term);
        Ok(if added { standalone.change } else { 0.0 })
    }

    /// Recover an exact dictionary-backed boundary path that a bounded beam omitted.
    /// Every edge is re-read and scored independently; callers cannot supply a score,
    /// introduce a word, or borrow the score/coverage of a different surface.
    pub fn compose_exact_path(
        &self,
        terms: &[String],
        readings: &[String],
    ) -> io::Result<Option<Candidate>> {
        if terms.is_empty() || terms.len() > 16 || terms.len() != readings.len() {
            return Ok(None);
        }
        let mut score = 0.0_f32;
        let mut covered = 0;
        let mut total = 0;
        for (term, reading) in terms.iter().zip(readings) {
            let syllables = reading.split_ascii_whitespace().count();
            if syllables == 0
                || syllables != term.chars().count()
                || reading
                    .split_ascii_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    != *reading
            {
                return Ok(None);
            }
            let entries = self.query_dictionary_key(reading, MAX_TOP_K)?;
            let Some(entry) = entries
                .iter()
                .find(|entry| entry.term == *term && entry.source_role.is_trusted())
            else {
                return Ok(None);
            };
            #[cfg(feature = "calibration")]
            let reward = self.multi_syllable_reward;
            #[cfg(not(feature = "calibration"))]
            let reward = MULTI_SYLLABLE_REWARD;
            score += entry.weight.max(0.0001).ln() + reward * syllables.saturating_sub(1) as f32
                - WORD_COST;
            total += syllables;
            if syllables > 1 {
                covered += syllables;
            }
        }
        if total > 32 {
            return Ok(None);
        }
        score += grammatical_frame_bonus(terms, readings) + simile_frame_bonus(terms);
        let term = terms.concat();
        let pinyin = readings.join(" ");
        let raw = readings
            .iter()
            .flat_map(|r| r.split_ascii_whitespace())
            .collect::<String>();
        let minimum = self
            .segment(&raw, MAX_SEGMENTATION_PATHS)?
            .iter()
            .map(Vec::len)
            .min()
            .unwrap_or(total);
        score -= extra_segmentation_cost(total, minimum);
        Ok(Some(Candidate {
            stable_id: stable_candidate_id(&term, &pinyin),
            term,
            pinyin,
            weight: score,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            terms: terms.to_vec(),
            term_pinyin: readings.to_vec(),
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: covered,
                total_syllables: total,
            },
        }))
    }

    /// Score an existing dictionary path with the same edge formula, frame bonuses and
    /// segmentation cost as the exact beam, independently of how the path was found. Recall-only
    /// edges are accepted because they are ordinary selectable beam edges; the result is `None`
    /// when any term is not a dictionary entry for its reading.
    pub fn path_lexical_score(
        &self,
        terms: &[String],
        readings: &[String],
        minimum_syllables: usize,
    ) -> io::Result<Option<f32>> {
        self.path_lexical_score_with(terms, readings, minimum_syllables, |term, reading| {
            self.term_weight(term, reading)
        })
    }

    /// The largest weight of `term` among the dictionary entries of `reading`, or `None` when the
    /// term is not an entry of that reading.
    pub fn term_weight(&self, term: &str, reading: &str) -> io::Result<Option<f32>> {
        let Some(hit) = self.find_key_hit(reading, usize::MAX)? else {
            return Ok(None);
        };
        let mut weight = None::<f32>;
        for entry in self.hit_entries(&hit, usize::MAX)? {
            if entry.term == term {
                weight = Some(weight.map_or(entry.weight, |old: f32| old.max(entry.weight)));
            }
        }
        Ok(weight)
    }

    /// [`Self::path_lexical_score`] with a caller-supplied entry-weight lookup, so a caller that
    /// scores many paths sharing words can reuse weights it already read. `weight` must return
    /// what [`Self::term_weight`] returns.
    pub fn path_lexical_score_with(
        &self,
        terms: &[String],
        readings: &[String],
        minimum_syllables: usize,
        mut weight: impl FnMut(&str, &str) -> io::Result<Option<f32>>,
    ) -> io::Result<Option<f32>> {
        if terms.is_empty() || terms.len() > 32 || terms.len() != readings.len() {
            return Ok(None);
        }
        #[cfg(feature = "calibration")]
        let reward = self.multi_syllable_reward;
        #[cfg(not(feature = "calibration"))]
        let reward = MULTI_SYLLABLE_REWARD;
        let mut score = 0.0_f32;
        let mut total = 0;
        for (term, reading) in terms.iter().zip(readings) {
            let syllables = reading.split_ascii_whitespace().count();
            let Some(weight) = weight(term, reading)? else {
                return Ok(None);
            };
            score +=
                weight.max(0.0001).ln() + reward * syllables.saturating_sub(1) as f32 - WORD_COST;
            if terms.len() >= 2 {
                score += self.standalone_extension_change(term, reading)?;
            }
            total += syllables;
        }
        score += grammatical_frame_bonus(terms, readings) + simile_frame_bonus(terms);
        score -= extra_segmentation_cost(total, minimum_syllables.min(total));
        Ok(score.is_finite().then_some(score))
    }

    /// Re-decode one complete exact syllable path, ordering dictionary expansions by lexical
    /// score plus `language_weight` times the character-language continuation probability after
    /// `context`. States with the same text are recombined because their futures are identical.
    ///
    /// This is a recall pass only: every returned path is made of real dictionary edges and its
    /// `score` is that path's own lexical score (with the exact beam's frame bonuses), never the
    /// language-adjusted ordering value.
    ///
    /// With a standalone extension ([`Self::set_standalone_extension`]) the paths that use an
    /// entry it adds are searched in a second beam of the same width; those that order above the
    /// last of the `top_k` ordinary results follow them, and the ordinary results are what they
    /// are without the extension.
    pub fn decode_language_guided(
        &self,
        syllables: &[String],
        context: &str,
        scorer: &dyn ContinuationScorer,
        options: LanguageGuidedOptions,
    ) -> io::Result<Vec<DecodeResult>> {
        validate_limit(options.beam_width, MAX_BEAM_WIDTH, "beam-width")?;
        validate_limit(options.top_k, MAX_TOP_K, "top-k")?;
        validate_limit(options.edge_limit, MAX_TOP_K, "edge-limit")?;
        if syllables.is_empty()
            || syllables.len() > MAX_GUIDED_SYLLABLES
            || !options.language_weight.is_finite()
            || options.language_weight < 0.0
        {
            return Ok(Vec::new());
        }
        #[cfg(feature = "calibration")]
        let reward = self.multi_syllable_reward;
        #[cfg(not(feature = "calibration"))]
        let reward = MULTI_SYLLABLE_REWARD;
        let width = scorer.history_characters();
        let tail = |prefix: &str, text: &str| -> String {
            let joined = prefix.chars().chain(text.chars()).collect::<Vec<_>>();
            joined[joined.len().saturating_sub(width)..]
                .iter()
                .collect()
        };
        let weight = options.language_weight;
        let extension = self
            .standalone_extension
            .as_deref()
            .filter(|extension| syllables.len() >= 2 && extension.reach == options.edge_limit);
        let mut states = vec![Vec::<GuidedState>::new(); syllables.len() + 1];
        // States whose path holds an entry the standalone extension adds.
        let mut extended = vec![Vec::<GuidedState>::new(); syllables.len() + 1];
        states[0].push(GuidedState {
            lexical: 0.0,
            language: 0.0,
            ids: Vec::new(),
            terms: Vec::new(),
            readings: Vec::new(),
            text: String::new(),
            tail: tail(context, ""),
            covered: 0,
            trusted_covered: 0,
        });
        let mut key = String::with_capacity(MAX_KEY_BYTES);
        for end in 1..=syllables.len() {
            let minimum_start = end.saturating_sub(self.metadata.max_key_syllables);
            // Expansions are scored first and only the surviving ones are materialized. The
            // visiting order, text recombination and tie rules match an eager construction.
            // (start, reading, the key's edges, the edges the standalone extension adds)
            let mut spans = Vec::<(usize, Arc<str>, Vec<GuidedEdge>, Vec<GuidedEdge>)>::new();
            for start in minimum_start..end {
                if states[start].is_empty() && extended[start].is_empty() {
                    continue;
                }
                key.clear();
                for (index, syllable) in syllables[start..end].iter().enumerate() {
                    if index > 0 {
                        key.push(' ');
                    }
                    key.push_str(syllable);
                }
                let hit_limit = if extension.is_some() && end - start == 1 {
                    STANDALONE_EDGE_SCAN
                } else {
                    options.edge_limit
                };
                let Some(hit) = self.find_key_hit(&key, hit_limit)? else {
                    continue;
                };
                let entries = self.hit_entries(&hit, options.edge_limit)?;
                let mut edges = Vec::with_capacity(entries.len());
                for entry in entries {
                    edges.push(GuidedEdge {
                        id: stable_candidate_id(entry.term, &key),
                        term: Arc::from(entry.term),
                        score: entry.weight.max(0.0001).ln()
                            + reward * (end - start).saturating_sub(1) as f32
                            - WORD_COST,
                        trusted: entry.trusted_for_correction,
                    });
                }
                let mut added = Vec::new();
                if let Some(extension) = extension.filter(|_| end - start == 1) {
                    for entry in self.standalone_extension_entries_for_key(extension, &hit)? {
                        added.push(GuidedEdge {
                            id: stable_candidate_id(entry.term, &key),
                            term: Arc::from(entry.term),
                            score: entry.changed_weight_ln - WORD_COST,
                            trusted: entry.trusted,
                        });
                    }
                }
                spans.push((start, Arc::from(key.as_str()), edges, added));
            }
            // text -> (guided, lexical, language, span slot, parent index, edge index)
            let mut best = HashMap::<String, (f32, f32, f32, usize, usize, usize)>::new();
            for (slot, (start, _, edges, _)) in spans.iter().enumerate() {
                for (parent, state) in states[*start].iter().enumerate() {
                    for (index, edge) in edges.iter().enumerate() {
                        let continuation =
                            scorer.continuation_log_probability(&state.tail, &edge.term);
                        if !continuation.is_finite() {
                            continue;
                        }
                        let lexical = state.lexical + edge.score;
                        let language = state.language + continuation;
                        let guided = lexical + weight * language;
                        let mut text = String::with_capacity(state.text.len() + edge.term.len());
                        text.push_str(&state.text);
                        text.push_str(&edge.term);
                        match best.get(&text) {
                            Some(current) if current.0 >= guided => {}
                            _ => {
                                best.insert(text, (guided, lexical, language, slot, parent, index));
                            }
                        }
                    }
                }
            }
            let mut selected = best.into_iter().collect::<Vec<_>>();
            selected.sort_by(|left, right| {
                right
                    .1
                    .0
                    .total_cmp(&left.1.0)
                    .then_with(|| left.0.cmp(&right.0))
            });
            selected.truncate(options.beam_width);
            let frontier = selected
                .into_iter()
                .map(|(text, (_, lexical, language, slot, parent, index))| {
                    let (start, reading, edges, _) = &spans[slot];
                    let parent = &states[*start][parent];
                    let edge = &edges[index];
                    let tail = tail(&parent.tail, &edge.term);
                    parent.followed_by(edge, reading, end - *start, lexical, language, text, tail)
                })
                .collect::<Vec<_>>();
            states[end] = frontier;
            if extension.is_none() {
                continue;
            }
            // The same step for the paths that hold an added entry: an ordinary state with an
            // added edge, or such a state with any edge.
            // text -> (guided, lexical, language, span slot, parent is such a state, parent index,
            // edge is an added one, edge index)
            let mut best =
                HashMap::<String, (f32, f32, f32, usize, bool, usize, bool, usize)>::new();
            for (slot, (start, _, edges, added)) in spans.iter().enumerate() {
                for (holds, parents) in [(false, &states[*start]), (true, &extended[*start])] {
                    for (parent, state) in parents.iter().enumerate() {
                        for (adds, candidates) in [(false, edges), (true, added)] {
                            if !holds && !adds {
                                continue;
                            }
                            for (index, edge) in candidates.iter().enumerate() {
                                let continuation =
                                    scorer.continuation_log_probability(&state.tail, &edge.term);
                                if !continuation.is_finite() {
                                    continue;
                                }
                                let lexical = state.lexical + edge.score;
                                let language = state.language + continuation;
                                let guided = lexical + weight * language;
                                let mut text =
                                    String::with_capacity(state.text.len() + edge.term.len());
                                text.push_str(&state.text);
                                text.push_str(&edge.term);
                                // The ordinary search carries this text already.
                                if states[end].iter().any(|ordinary| ordinary.text == text) {
                                    continue;
                                }
                                match best.get(&text) {
                                    Some(current) if current.0 >= guided => {}
                                    _ => {
                                        best.insert(
                                            text,
                                            (guided, lexical, language, slot, holds, parent, adds, index),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let mut selected = best.into_iter().collect::<Vec<_>>();
            selected.sort_by(|left, right| {
                right
                    .1
                    .0
                    .total_cmp(&left.1.0)
                    .then_with(|| left.0.cmp(&right.0))
            });
            selected.truncate(options.beam_width);
            let frontier = selected
                .into_iter()
                .map(|(text, (_, lexical, language, slot, holds, parent, adds, index))| {
                    let (start, reading, edges, added) = &spans[slot];
                    let parent = if holds {
                        &extended[*start][parent]
                    } else {
                        &states[*start][parent]
                    };
                    let edge = if adds { &added[index] } else { &edges[index] };
                    let tail = tail(&parent.tail, &edge.term);
                    parent.followed_by(edge, reading, end - *start, lexical, language, text, tail)
                })
                .collect::<Vec<_>>();
            extended[end] = frontier;
        }
        let pinyin = syllables.join(" ");
        let total = syllables.len();
        let mut results = std::mem::take(&mut states[total]);
        results.truncate(options.top_k);
        if let Some(extension) = extension {
            let order = |state: &GuidedState| state.lexical + weight * state.language;
            let last = results
                .last()
                .filter(|_| results.len() == options.top_k)
                .map_or(f32::NEG_INFINITY, order);
            results.extend(
                std::mem::take(&mut extended[total])
                    .into_iter()
                    .filter(|state| order(state) > last)
                    .take(extension.results),
            );
        }
        Ok(results
            .into_iter()
            .map(|state| DecodeResult {
                score: state.lexical
                    + grammatical_frame_bonus(&state.terms, &state.readings)
                    + simile_frame_bonus(&state.terms),
                candidate_ids: state.ids,
                terms: state.terms.iter().map(ToString::to_string).collect(),
                term_pinyin: state.readings.iter().map(ToString::to_string).collect(),
                text: state.text,
                pinyin: pinyin.clone(),
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: state.covered,
                    total_syllables: total,
                },
                trusted_lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: state.trusted_covered,
                    total_syllables: total,
                },
            })
            .collect())
    }

    /// Offline beam-prior experiment; default production construction is unchanged.
    #[cfg(feature = "calibration")]
    pub fn set_calibration_boundary_reward(&mut self, reward: f32) -> io::Result<()> {
        if !reward.is_finite() || !(0.0..=12.0).contains(&reward) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid calibration reward",
            ));
        }
        self.multi_syllable_reward = reward;
        Ok(())
    }

    #[cfg(feature = "calibration")]
    pub fn set_calibration_recall_only_penalty(&mut self, penalty: f32) -> io::Result<()> {
        if !penalty.is_finite() || !(0.0..=4.0).contains(&penalty) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid calibration source penalty",
            ));
        }
        self.recall_only_long_term_penalty = penalty;
        Ok(())
    }

    #[must_use]
    pub const fn format_version(&self) -> u32 {
        self.metadata.format_version
    }

    #[must_use]
    pub const fn entry_count(&self) -> usize {
        self.metadata.entry_count
    }

    #[must_use]
    pub const fn key_count(&self) -> usize {
        self.metadata.key_count
    }

    #[must_use]
    pub const fn syllable_count(&self) -> usize {
        self.metadata.syllable_count
    }

    #[must_use]
    pub const fn file_bytes(&self) -> usize {
        self.metadata.file_bytes
    }

    #[must_use]
    pub const fn is_memory_mapped(&self) -> bool {
        self.storage.is_mapped()
    }

    #[must_use]
    pub const fn key_lookup_bytes(&self) -> usize {
        if let Some(v5) = &self.v5 {
            v5.lookup_bytes()
        } else {
            self.key_lookup.bytes()
        }
    }

    pub fn segment(&self, input: &str, max_paths: usize) -> io::Result<Vec<Vec<String>>> {
        self.pinyin
            .segment(input, max_paths)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
    }

    /// Whether `input` is whole syllables followed by the beginning of one more (`nihaozh`): the
    /// user is still typing that syllable. Callers check first that the input does not split.
    #[must_use]
    pub fn ends_in_unfinished_syllable(&self, input: &str) -> bool {
        self.pinyin
            .complete_active_syllable(input, 1)
            .is_ok_and(|paths| !paths.is_empty())
    }

    /// Bytes of the longest leading part of `input` that splits into exact syllables (zero when
    /// none does, or the input is not pinyin).
    #[must_use]
    pub fn exact_prefix_bytes(&self, input: &str) -> usize {
        self.pinyin
            .segment_longest_prefix(input, 1)
            .ok()
            .flatten()
            .map_or(0, |segmented| segmented.consumed_input_bytes)
    }

    pub fn query(&self, input: &str, top_k: usize) -> io::Result<Vec<Candidate>> {
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        let paths = self.segment(input, MAX_SEGMENTATION_PATHS)?;
        self.query_paths(&paths, top_k)
    }

    /// Looks up one canonical dictionary key without running the full-pinyin segmenter.
    ///
    /// Product abbreviation decoding uses this bounded primitive for keys such as `x z`. Those
    /// keys can be preserved by imported dictionaries, but are deliberately excluded from the
    /// continuous full-pinyin syllable table so they cannot increase exact-path ambiguity.
    pub fn query_dictionary_key(&self, input: &str, top_k: usize) -> io::Result<Vec<Candidate>> {
        validate_limit(
            top_k,
            MAX_ABBREVIATION_KEY_CANDIDATES,
            "dictionary-key top-k",
        )?;
        let key = normalize_reading(input)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
            .join(" ");
        let Some(hit) = self.find_key_hit(&key, top_k)? else {
            return Ok(Vec::new());
        };
        let entries = self.hit_entries(&hit, top_k)?;
        Ok(entries
            .iter()
            .map(|entry| self.hit_candidate(entry, &key).0)
            .collect())
    }

    /// Returns abbreviation edges with their original complete reading restored.
    pub fn query_abbreviation_key(&self, input: &str, top_k: usize) -> io::Result<Vec<Candidate>> {
        self.query_dictionary_key(input, top_k)?
            .into_iter()
            .filter_map(|mut candidate| {
                let (term, full_pinyin) =
                    candidate.term.split_once(ABBREVIATION_METADATA_SEPARATOR)?;
                if term.is_empty() || full_pinyin.is_empty() {
                    return None;
                }
                let term = term.to_owned();
                let full_pinyin = full_pinyin.to_owned();
                candidate.stable_id = stable_candidate_id(&term, &full_pinyin);
                candidate.term = term.clone();
                candidate.pinyin = full_pinyin.clone();
                candidate.terms = vec![term];
                candidate.term_pinyin = vec![full_pinyin.clone()];
                candidate.lexical_coverage = whole_lexical_coverage(&full_pinyin);
                Some(Ok(candidate))
            })
            .collect()
    }

    /// Decodes a sequence of pinyin initials against an abbreviation-only lexicon.
    ///
    /// The abbreviation lexicon is a separate compact asset. Keeping this path separate prevents
    /// single-letter keys from multiplying the ordinary continuous-full-pinyin segmentation
    /// lattice. Valid full pinyin must therefore be attempted by the caller before this fallback.
    pub fn decode_abbreviation(
        &self,
        input: &str,
        top_k: usize,
        beam_width: usize,
    ) -> io::Result<Vec<DecodeResult>> {
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        validate_limit(beam_width, MAX_BEAM_WIDTH, "beam-width")?;
        let normalized = input.trim().to_ascii_lowercase();
        if normalized.len() < 2 || !normalized.bytes().all(|byte| byte.is_ascii_lowercase()) {
            return Ok(Vec::new());
        }
        let initials = normalized
            .bytes()
            .map(|byte| char::from(byte).to_string())
            .collect::<Vec<_>>();
        let cache = self.extend_path_cache(
            None,
            &initials,
            beam_width,
            MAX_ABBREVIATION_EDGE_CANDIDATES,
            true,
            false,
        )?;
        let mut results = results_from_cache(&cache, beam_width);
        retain_diverse_decode_results(&mut results, top_k);
        Ok(results)
    }

    /// Finds dictionary-backed multi-syllable words at the start of a decoded sentence.
    ///
    /// Prefixes that exactly match the decoded winner are ordered from longest to shortest, then
    /// bounded same-reading alternatives follow. This makes the first partial-commit choice keep
    /// as much of the already decoded sentence as a real dictionary entry can prove, without ever
    /// exposing a Beam-composed string as a prefix candidate.
    pub fn query_decoded_prefix_terms(
        &self,
        decoded_text: &str,
        normalized_pinyin: &str,
        max_syllables: usize,
        top_k: usize,
    ) -> io::Result<Vec<PrefixCandidate>> {
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        if !(2..=MAX_PREFIX_WORD_SYLLABLES).contains(&max_syllables) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("prefix-word syllables must be between 2 and {MAX_PREFIX_WORD_SYLLABLES}"),
            ));
        }
        let syllables = normalized_pinyin
            .split_ascii_whitespace()
            .collect::<Vec<_>>();
        if decoded_text.is_empty() || syllables.len() <= 2 {
            return Ok(Vec::new());
        }

        let maximum = max_syllables.min(syllables.len() - 1);
        let mut matched = Vec::<PrefixCandidate>::new();
        let mut alternatives = Vec::<PrefixCandidate>::new();
        for syllable_count in (2..=maximum).rev() {
            let key = syllables[..syllable_count].join(" ");
            let Some(hit) = self.find_key_hit(&key, MAX_TOP_K)? else {
                continue;
            };
            let entries = self.hit_entries(&hit, MAX_TOP_K)?;
            let mut candidates = Vec::<Candidate>::new();
            for entry in entries {
                let candidate = self.hit_candidate(&entry, &key).0;
                if candidate.term.chars().count() == syllable_count {
                    candidates.push(candidate);
                }
            }
            if !candidates
                .iter()
                .any(|candidate| decoded_text.starts_with(&candidate.term))
            {
                continue;
            }
            let maximum_weight = candidates
                .iter()
                .map(|candidate| candidate.weight)
                .fold(0.0_f32, f32::max);
            candidates.retain(|candidate| {
                decoded_text.starts_with(&candidate.term)
                    || candidate.weight >= maximum_weight * PREFIX_WORD_RELATIVE_WEIGHT_FLOOR
            });
            candidates.sort_by(|left, right| {
                decoded_text
                    .starts_with(&right.term)
                    .cmp(&decoded_text.starts_with(&left.term))
                    .then_with(|| compare_candidate(left, right))
            });
            let consumed_input_bytes = syllables[..syllable_count]
                .iter()
                .map(|syllable| syllable.len())
                .sum();
            for candidate in candidates {
                if matched.iter().chain(&alternatives).any(|current| {
                    current.candidate.stable_id == candidate.stable_id
                        || current.candidate.term == candidate.term
                }) {
                    continue;
                }
                let prefix = PrefixCandidate {
                    candidate,
                    consumed_input_bytes,
                };
                if decoded_text.starts_with(&prefix.candidate.term) {
                    matched.push(prefix);
                } else {
                    alternatives.push(prefix);
                }
            }
        }
        matched.extend(alternatives);
        matched.truncate(top_k);
        Ok(matched)
    }

    /// Returns bounded single-character choices for the first complete raw syllable.
    ///
    /// Longer leading syllables are preferred when continuous pinyin is ambiguous (`jie` before
    /// `ji`). These candidates intentionally consume only the selected raw syllable so the caller
    /// can keep the remainder of the composition alive.
    pub fn query_leading_single_characters(
        &self,
        input: &str,
        top_k: usize,
    ) -> io::Result<Vec<PrefixCandidate>> {
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        let Some(segmented) = self
            .pinyin
            .segment_longest_prefix(input, MAX_SEGMENTATION_PATHS)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
        else {
            return Ok(Vec::new());
        };
        let mut readings = segmented
            .paths
            .iter()
            .filter_map(|path| path.first().cloned())
            .collect::<Vec<_>>();
        readings.sort_by(|left, right| right.len().cmp(&left.len()).then_with(|| left.cmp(right)));
        readings.dedup();

        let mut result = Vec::<PrefixCandidate>::new();
        for reading in readings {
            let Some(hit) = self.find_key_hit(&reading, MAX_TOP_K)? else {
                continue;
            };
            for entry in self.hit_entries(&hit, MAX_TOP_K)? {
                let candidate = self.hit_candidate(&entry, &reading).0;
                if candidate.term.chars().count() != 1
                    || result.iter().any(|current| {
                        current.candidate.stable_id == candidate.stable_id
                            || current.candidate.term == candidate.term
                    })
                {
                    continue;
                }
                result.push(PrefixCandidate {
                    candidate,
                    consumed_input_bytes: reading.len(),
                });
                if result.len() == top_k {
                    return Ok(result);
                }
            }
        }
        Ok(result)
    }

    /// Measures how much of a decoded candidate is covered by non-overlapping dictionary words
    /// spanning at least two syllables. The supplied pinyin is already the exact reading of the
    /// candidate, so recall-only words are valid boundary evidence here even though they remain
    /// ineligible to drive tolerant correction. The result is a bounded product confidence signal:
    /// it distinguishes `你这|些` from a mostly single-character beam such as `你这|洗|饿` without
    /// requiring a language model on the synchronous key path.
    pub fn decoded_lexical_coverage(
        &self,
        decoded_text: &str,
        normalized_pinyin: &str,
    ) -> io::Result<DecodedLexicalCoverage> {
        let syllables = normalized_pinyin
            .split_ascii_whitespace()
            .collect::<Vec<_>>();
        let characters = decoded_text.chars().collect::<Vec<_>>();
        let total_syllables = syllables.len();
        if total_syllables == 0 || characters.len() != total_syllables {
            return Ok(DecodedLexicalCoverage {
                covered_syllables: 0,
                total_syllables,
            });
        }

        let mut best = vec![0_usize; total_syllables + 1];
        for end in 1..=total_syllables {
            best[end] = best[end - 1];
            let minimum_start = end.saturating_sub(self.metadata.max_key_syllables);
            for start in minimum_start..end.saturating_sub(1) {
                let span = end - start;
                let key = syllables[start..end].join(" ");
                let Some(hit) = self.find_key_hit(&key, MAX_EDGE_CANDIDATES)? else {
                    continue;
                };
                let matched = self.hit_entries(&hit, MAX_EDGE_CANDIDATES)?.iter().any(|entry| {
                    entry.term.chars().eq(characters[start..end].iter().copied())
                });
                if matched {
                    best[end] = best[end].max(best[start] + span);
                }
            }
        }
        Ok(DecodedLexicalCoverage {
            covered_syllables: best[total_syllables],
            total_syllables,
        })
    }

    fn query_paths(&self, paths: &[Vec<String>], top_k: usize) -> io::Result<Vec<Candidate>> {
        let mut candidates = Vec::<Candidate>::new();
        let single_path = paths.len() == 1;
        let limit = if single_path { top_k } else { MAX_TOP_K };
        for path in paths {
            let key = path.join(" ");
            let Some(hit) = self.find_key_hit(&key, limit)? else {
                continue;
            };
            // A single reading has no cross-segmentation duplicates, so its already sorted entry
            // prefix can stop at Top-K. Ambiguous readings still scan their bounded per-key
            // prefixes before merging so duplicate terms cannot leave the final pool underfilled.
            for entry in self.hit_entries(&hit, limit)? {
                let candidate = self.hit_candidate(&entry, &key).0;
                if let Some(current) = candidates
                    .iter_mut()
                    .find(|current| current.term == candidate.term)
                {
                    if candidate.weight > current.weight {
                        *current = candidate;
                    }
                } else {
                    candidates.push(candidate);
                }
            }
        }
        candidates.sort_by(compare_candidate);
        candidates.truncate(top_k);
        Ok(candidates)
    }

    pub fn suggest(
        &self,
        input: &str,
        top_k: usize,
        beam_width: usize,
    ) -> io::Result<Vec<Candidate>> {
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        validate_limit(beam_width, MAX_BEAM_WIDTH, "beam-width")?;

        let paths = self.segment(input, MAX_SEGMENTATION_PATHS)?;
        let mut candidates = self.query_paths(&paths, top_k)?;
        if candidates.len() == top_k {
            return Ok(candidates);
        }

        for decoded in self.decode_paths(&paths, top_k, beam_width)? {
            if candidates
                .iter()
                .any(|candidate| candidate.term == decoded.text)
            {
                continue;
            }
            candidates.push(Candidate {
                stable_id: stable_candidate_id(&decoded.text, &decoded.pinyin),
                term: decoded.text,
                pinyin: decoded.pinyin,
                weight: decoded.score,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: decoded.lexical_coverage,
                terms: decoded.terms,
                term_pinyin: decoded.term_pinyin,
            });
            if candidates.len() == top_k {
                break;
            }
        }
        Ok(candidates)
    }

    /// Resolves an exact dictionary reading, or falls back to sentence decoding when no exact
    /// entry exists. Unlike calling `query` followed by `suggest`, this performs the exact lookup
    /// only once.
    pub fn query_or_decode(
        &self,
        input: &str,
        top_k: usize,
        beam_width: usize,
    ) -> io::Result<Vec<Candidate>> {
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        validate_limit(beam_width, MAX_BEAM_WIDTH, "beam-width")?;
        let paths = self.segment(input, MAX_SEGMENTATION_PATHS)?;
        let candidates = self.query_paths(&paths, top_k)?;
        if !candidates.is_empty() {
            return Ok(candidates);
        }
        self.decode_paths(&paths, top_k, beam_width).map(|decoded| {
            decoded
                .into_iter()
                .map(|result| Candidate {
                    stable_id: stable_candidate_id(&result.text, &result.pinyin),
                    term: result.text,
                    pinyin: result.pinyin,
                    weight: result.score,
                    score_kind: CandidateScoreKind::DecoderLogScore,
                    source_role: LexiconLayerRole::Trusted,
                    lexical_coverage: result.lexical_coverage,
                    terms: result.terms,
                    term_pinyin: result.term_pinyin,
                })
                .collect()
        })
    }

    /// Resolves the longest leading substring that can produce candidates.
    ///
    /// The unconsumed suffix is an incomplete active syllable and remains visible as raw preedit.
    /// Keeping this policy in the lexicon layer prevents callers from accidentally performing a
    /// second exact lookup or decoding more than one segmentable prefix.
    pub fn query_or_decode_longest_prefix(
        &self,
        input: &str,
        top_k: usize,
        beam_width: usize,
    ) -> io::Result<Option<CandidateResolution>> {
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        validate_limit(beam_width, MAX_BEAM_WIDTH, "beam-width")?;
        let Some(segmented) = self
            .pinyin
            .segment_longest_prefix(input, MAX_SEGMENTATION_PATHS)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?
        else {
            return Ok(None);
        };
        let candidates = self.query_paths(&segmented.paths, top_k)?;
        if !candidates.is_empty() {
            return Ok(Some(CandidateResolution {
                consumed_input_bytes: segmented.consumed_input_bytes,
                candidates,
                kind: CandidateResolutionKind::Exact,
                correction: None,
                correction_cost: 0,
                correction_count: 0,
            }));
        }
        let candidates = self
            .decode_paths(&segmented.paths, top_k, beam_width)?
            .into_iter()
            .map(|result| Candidate {
                stable_id: stable_candidate_id(&result.text, &result.pinyin),
                term: result.text,
                pinyin: result.pinyin,
                weight: result.score,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: result.lexical_coverage,
                terms: result.terms,
                term_pinyin: result.term_pinyin,
            })
            .collect::<Vec<_>>();
        Ok((!candidates.is_empty()).then_some(CandidateResolution {
            consumed_input_bytes: segmented.consumed_input_bytes,
            candidates,
            kind: CandidateResolutionKind::Decoded,
            correction: None,
            correction_cost: 0,
            correction_count: 0,
        }))
    }

    /// Offline data tools use this reverse lookup. The product key path must
    /// use `query`/`decode`, because this method intentionally performs a full
    /// validated entry scan and has no synchronous latency guarantee.
    #[must_use]
    pub fn pronunciations(&self, term: &str) -> Vec<Candidate> {
        self.pronunciations_checked(term).unwrap_or_default()
    }

    pub fn pronunciations_checked(&self, term: &str) -> io::Result<Vec<Candidate>> {
        let mut result = Vec::new();
        self.for_each_key_and_entries(&mut |key, entries| {
            for entry in entries {
                if entry.term == term {
                    result.push(self.hit_candidate(entry, key).0);
                }
            }
            Ok(true)
        })?;
        result.sort_by(compare_candidate);
        Ok(result)
    }

    /// Builds the reverse lookup once for bulk offline data generation.
    ///
    /// `pronunciations_checked` deliberately avoids retaining another full
    /// in-memory index for product use. Dataset builders that query many terms
    /// must call this method once rather than performing one validated full
    /// lexicon scan per token.
    pub fn pronunciation_index(&self) -> io::Result<BTreeMap<String, Vec<Candidate>>> {
        let mut result = BTreeMap::<String, Vec<Candidate>>::new();
        self.for_each_key_and_entries(&mut |key, entries| {
            for entry in entries {
                let candidate = self.hit_candidate(entry, key).0;
                result
                    .entry(candidate.term.clone())
                    .or_default()
                    .push(candidate);
            }
            Ok(true)
        })?;
        for values in result.values_mut() {
            values.sort_by(compare_candidate);
        }
        Ok(result)
    }

    /// Offline tools use this full validated scan to compare immutable
    /// lexicon builds. The product key path must not call it.
    pub fn statistics(&self) -> io::Result<LexiconStatistics> {
        let mut term_character_counts = BTreeMap::<usize, usize>::new();
        let mut pinyin_syllable_counts = BTreeMap::<usize, usize>::new();
        self.for_each_key_and_entries(&mut |key, entries| {
            let syl_cnt = key.split_ascii_whitespace().count();
            *pinyin_syllable_counts.entry(syl_cnt).or_default() += entries.len();
            for entry in entries {
                *term_character_counts
                    .entry(entry.term.chars().count())
                    .or_default() += 1;
            }
            Ok(true)
        })?;
        Ok(LexiconStatistics {
            entries: self.metadata.entry_count,
            keys: self.metadata.key_count,
            syllables: self.metadata.syllable_count,
            term_character_counts,
            pinyin_syllable_counts,
        })
    }

    /// Builds bounded entries for a separate initials-only runtime lexicon.
    ///
    /// This is an offline packaging operation. Every retained surface must align one Chinese
    /// character to one complete pinyin syllable; entries sharing the same initials key are
    /// capped by source frequency so the runtime index remains compact and predictable.
    pub fn abbreviation_entries(
        &self,
        max_word_syllables: usize,
        top_per_key: usize,
        minimum_weight: f32,
    ) -> io::Result<Vec<SourceEntry>> {
        if !(1..=MAX_ABBREVIATION_WORD_SYLLABLES).contains(&max_word_syllables) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "abbreviation word syllables must be between 1 and {MAX_ABBREVIATION_WORD_SYLLABLES}"
                ),
            ));
        }
        validate_limit(top_per_key, MAX_ABBREVIATION_KEY_CANDIDATES, "top-per-key")?;
        if !minimum_weight.is_finite() || minimum_weight < 0.0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "minimum abbreviation weight must be finite and non-negative",
            ));
        }
        if top_per_key == 0 {
            return Ok(Vec::new());
        }

        let mut groups = BTreeMap::<String, Vec<SourceEntry>>::new();
        self.for_each_key_and_entries(&mut |key, entries| {
            let syllables = key.split_ascii_whitespace().collect::<Vec<_>>();
            if syllables.is_empty() || syllables.len() > max_word_syllables {
                return Ok(true);
            }
            let abbreviation = syllables
                .iter()
                .filter_map(|syllable| syllable.chars().next())
                .map(|initial| initial.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            if abbreviation.split_ascii_whitespace().count() != syllables.len() {
                return Ok(true);
            }
            let values = groups.entry(abbreviation.clone()).or_default();
            for entry in entries {
                if !entry.trusted_for_correction {
                    continue;
                }
                if entry.term.chars().count() != syllables.len()
                    || entry.weight < minimum_weight
                {
                    continue;
                }
                let incoming = SourceEntry {
                    term: format!("{}{ABBREVIATION_METADATA_SEPARATOR}{key}", entry.term),
                    pinyin: abbreviation.clone(),
                    weight: entry.weight,
                };
                if let Some(current) = values.iter_mut().find(|value| value.term == incoming.term) {
                    current.weight = current.weight.max(incoming.weight);
                    continue;
                }
                values.push(incoming);
                values.sort_by(compare_source_entry);
                values.truncate(top_per_key);
            }
            Ok(true)
        })?;
        Ok(groups.into_values().flatten().collect())
    }

    /// Audits direct term membership with one sequential pass over the compact entry table.
    ///
    /// This is an offline quality operation, not part of the synchronous decode path.  It avoids
    /// building a second runtime term index while still distinguishing lexical OOV from phrases
    /// that the sentence generator can compose successfully.
    pub fn existing_terms(&self, wanted: &BTreeSet<String>) -> io::Result<BTreeSet<String>> {
        let mut found = BTreeSet::<String>::new();
        if wanted.is_empty() {
            return Ok(found);
        }
        self.for_each_key_and_entries(&mut |_key, entries| {
            for entry in entries {
                if wanted.contains(entry.term) {
                    found.insert(entry.term.to_owned());
                    if found.len() == wanted.len() {
                        return Ok(false);
                    }
                }
            }
            Ok(true)
        })?;
        Ok(found)
    }

    pub fn decode(
        &self,
        input: &str,
        top_k: usize,
        beam_width: usize,
    ) -> io::Result<Vec<DecodeResult>> {
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        validate_limit(beam_width, MAX_BEAM_WIDTH, "beam-width")?;
        let paths = self.segment(input, MAX_SEGMENTATION_PATHS)?;
        self.decode_paths(&paths, top_k, beam_width)
    }

    /// `decode` over at most `max_paths` segmentations of `input` (`decode` takes up to
    /// `MAX_SEGMENTATION_PATHS`; the interactive decoder keeps 8).
    pub fn decode_bounded(
        &self,
        input: &str,
        top_k: usize,
        beam_width: usize,
        max_paths: usize,
    ) -> io::Result<Vec<DecodeResult>> {
        validate_limit(top_k, MAX_TOP_K, "top-k")?;
        validate_limit(beam_width, MAX_BEAM_WIDTH, "beam-width")?;
        let paths = self.segment(input, max_paths.clamp(1, MAX_SEGMENTATION_PATHS))?;
        self.decode_paths(&paths, top_k, beam_width)
    }

    fn decode_paths(
        &self,
        paths: &[Vec<String>],
        top_k: usize,
        beam_width: usize,
    ) -> io::Result<Vec<DecodeResult>> {
        let mut best = BTreeMap::<DecodePathIdentity, DecodeResult>::new();
        let minimum_syllables = paths.iter().map(Vec::len).min().unwrap_or_default();
        for path in paths {
            let path_cost = extra_segmentation_cost(path.len(), minimum_syllables);
            for mut result in self.decode_path(path, beam_width)? {
                result.score -= path_cost;
                let identity = DecodePathIdentity::from(&result);
                match best.get(&identity) {
                    Some(current) if current.score >= result.score => {}
                    _ => {
                        best.insert(identity, result);
                    }
                }
            }
        }
        let mut results = best.into_values().collect::<Vec<_>>();
        results.sort_by(compare_decode_result);
        let repeated_rescues = repeated_progressive_recall(
            self,
            paths,
            MAX_REPEATED_PROGRESSIVE_RESCUES.min(top_k),
            true,
        )?;
        let rescue_limit = if top_k >= MIN_PAIRWISE_ALTERNATE_RECALL_TOP_K {
            top_k / 2
        } else {
            0
        };
        let rescues = IncrementalDecoder::default().pairwise_alternate_recall(
            self,
            &results,
            rescue_limit,
            true,
        )?;
        retain_diverse_decode_results(&mut results, top_k);
        let mut identities = results
            .iter()
            .map(DecodePathIdentity::from)
            .collect::<BTreeSet<_>>();
        let unique_repeated_rescues = repeated_rescues
            .into_iter()
            .filter(|result| identities.insert(DecodePathIdentity::from(result)))
            .collect::<Vec<_>>();
        let unique_pairwise_rescues = rescues
            .into_iter()
            .filter(|result| identities.insert(DecodePathIdentity::from(result)))
            .take(rescue_limit)
            .collect::<Vec<_>>();
        if !unique_repeated_rescues.is_empty() || !unique_pairwise_rescues.is_empty() {
            results.truncate(
                top_k.saturating_sub(unique_repeated_rescues.len() + unique_pairwise_rescues.len()),
            );
            results.extend(unique_repeated_rescues);
            results.extend(unique_pairwise_rescues);
            results.sort_by(compare_decode_result);
        }
        Ok(results)
    }

    fn decode_path(&self, path: &[String], beam_width: usize) -> io::Result<Vec<DecodeResult>> {
        let cache =
            self.extend_path_cache(None, path, beam_width, MAX_EDGE_CANDIDATES, false, true)?;
        Ok(results_from_cache(&cache, beam_width))
    }

    fn extend_path_cache(
        &self,
        previous: Option<&PathDecodeCache>,
        path: &[String],
        beam_width: usize,
        edge_candidate_limit: usize,
        abbreviation_metadata: bool,
        recall_only_is_lexical_evidence: bool,
    ) -> io::Result<PathDecodeCache> {
        self.extend_path_cache_scored(
            previous,
            path,
            beam_width,
            edge_candidate_limit,
            abbreviation_metadata,
            recall_only_is_lexical_evidence,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn extend_path_cache_scored(
        &self,
        previous: Option<&PathDecodeCache>,
        path: &[String],
        beam_width: usize,
        edge_candidate_limit: usize,
        abbreviation_metadata: bool,
        recall_only_is_lexical_evidence: bool,
        completion_scoring: bool,
    ) -> io::Result<PathDecodeCache> {
        let input_bytes = path.iter().map(String::len).sum::<usize>();
        let transitions_enabled = !abbreviation_metadata
            && recall_only_is_lexical_evidence
            && self
                .word_transition_model
                .as_ref()
                .is_some_and(|model| input_bytes >= model.minimum_input_bytes());
        let previous = previous.filter(|cache| {
            cache.transitions_enabled == transitions_enabled
                && cache.completion_scoring == completion_scoring
        });
        let common_prefix =
            previous.map_or(0, |cache| common_syllable_prefix(&cache.syllables, path));
        let mut states = previous.map_or_else(
            || {
                vec![Arc::new(vec![BeamState {
                    score: 0.0,
                    ids: Vec::new(),
                    terms: Vec::new(),
                    term_pinyin: Vec::new(),
                    covered_syllables: 0,
                    trusted_covered_syllables: 0,
                }])]
            },
            |cache| cache.states[..=common_prefix].to_vec(),
        );
        states.resize_with(path.len() + 1, || Arc::new(Vec::new()));
        let mut key = String::with_capacity(MAX_KEY_BYTES);
        for end in common_prefix + 1..=path.len() {
            let minimum_start = end.saturating_sub(self.metadata.max_key_syllables);
            let mut next_states = Vec::<PendingBeamState<'_>>::new();
            for start in minimum_start..end {
                if states[start].is_empty() {
                    continue;
                }
                key.clear();
                for (i, syllable) in path[start..end].iter().enumerate() {
                    if i > 0 {
                        key.push(' ');
                    }
                    key.push_str(syllable);
                }
                let Some(hit) = self.find_key_hit(&key, edge_candidate_limit)? else {
                    continue;
                };
                let entries = self.hit_entries(&hit, edge_candidate_limit)?;
                let mut edges = Vec::with_capacity(entries.len());
                for record in entries {
                    let text = record.term;
                    let role = if record.trusted_for_correction {
                        LexiconLayerRole::Trusted
                    } else {
                        LexiconLayerRole::RecallOnly
                    };
                    let (term, reading, id) = if abbreviation_metadata {
                        let Some((term, reading)) =
                            text.split_once(ABBREVIATION_METADATA_SEPARATOR)
                        else {
                            continue;
                        };
                        (term, reading, stable_candidate_id(term, reading))
                    } else {
                        (text, key.as_str(), stable_candidate_id(text, &key))
                    };
                    #[cfg(feature = "calibration")]
                    let boundary_reward = self.multi_syllable_reward;
                    #[cfg(not(feature = "calibration"))]
                    let boundary_reward = MULTI_SYLLABLE_REWARD;
                    edges.push(BeamEdge {
                        id,
                        score: record.weight.max(0.0001).ln()
                            + boundary_reward * (end - start).saturating_sub(1) as f32
                            - WORD_COST,
                        term: Arc::from(term),
                        reading: Arc::from(reading),
                        role,
                    });
                }
                for state in states[start].iter() {
                    let previous_frame = simile_frame_bonus(&state.terms);
                    for edge in &edges {
                        let mut score = state.score;
                        score += edge.score;
                        if completion_scoring
                            && let Some(model) = &self.word_transition_model
                            && let Some(previous) = state.terms.last()
                        {
                            let bonus = model.completion_bonus(previous, edge.term.as_ref());
                            if bonus.is_finite() {
                                score += bonus.clamp(0.0, 3.0);
                            }
                        }
                        if transitions_enabled
                            && let Some(model) = &self.word_transition_model
                            && let Some(previous) = state.terms.last()
                        {
                            if model.supports_signed_transition() {
                                let prev2 = state
                                    .terms
                                    .len()
                                    .checked_sub(2)
                                    .map(|idx| state.terms[idx].as_ref());
                                let bonus =
                                    model.transition_score(prev2, Some(previous), &edge.term);
                                if bonus.is_finite() {
                                    score += bonus.clamp(-4.0, 5.0);
                                }
                            } else {
                                let bonus = model.bonus(previous, &edge.term);
                                if bonus.is_finite() {
                                    score += bonus.clamp(0.0, 3.0);
                                }
                            }
                        }
                        #[cfg(feature = "calibration")]
                        if !edge.role.is_trusted() {
                            score -= self.recall_only_long_term_penalty
                                * (end - start).saturating_sub(2) as f32;
                        }
                        let next_frame = if state.terms.len() >= 2
                            && edge.term.as_ref() == "似的"
                            && state.terms[..state.terms.len() - 1].iter().any(|term| {
                                matches!(
                                    term.as_ref(),
                                    "像" | "好像" | "就像" | "仿佛" | "如同" | "犹如"
                                )
                            }) {
                            4.0
                        } else {
                            0.0
                        };
                        score += next_frame - previous_frame;
                        let covered = if end - start >= 2 { end - start } else { 0 };
                        let mut next = PendingBeamState::Extended {
                            parent: state,
                            edge: edge.clone(),
                            score,
                            covered: state.covered_syllables + covered,
                            trusted_covered: state.trusted_covered_syllables
                                + if edge.role.is_trusted() { covered } else { 0 },
                        };
                        // The bridge reads the predecessor's final modifier. Most expansions
                        // cannot qualify, so they do not need owned path vectors before pruning.
                        if state.terms.len() >= 2
                            && state.terms.last().is_some_and(|modifier| {
                                modifier.ends_with('的')
                                    && (2..=4).contains(&modifier.chars().count())
                            })
                            && {
                                let head = state.terms.len() - 2;
                                let head_syllables = state.term_pinyin[head]
                                    .split_ascii_whitespace()
                                    .count();
                                let tail_syllables = edge.reading.split_ascii_whitespace().count();
                                head_syllables >= 2
                                    && tail_syllables >= 2
                                    && head_syllables + tail_syllables <= 6
                                    && state.terms[head].chars().count() == head_syllables
                                    && edge.term.chars().count() == tail_syllables
                            }
                        {
                            let owned = next.materialize();
                            if let Some(bridged) =
                                self.modifier_bridge_candidate(&owned, transitions_enabled)?
                            {
                                if bridged.ids == owned.ids {
                                    next = PendingBeamState::Ready(bridged);
                                } else {
                                    next_states.push(PendingBeamState::Ready(bridged));
                                }
                            }
                        }
                        next_states.push(next);
                    }
                }
            }
            let selected = select_pending_beam_states(next_states, beam_width);
            states[end] = Arc::new(selected);
        }
        Ok(PathDecodeCache {
            syllables: path.to_vec(),
            states,
            recall_only_is_lexical_evidence,
            transitions_enabled,
            completion_scoring,
        })
    }

    fn find_key_hit(&self, wanted: &str, limit: usize) -> io::Result<Option<KeyHit<'_>>> {
        if let Some(v5) = &self.v5 {
            if let Some(slice) = v5.lookup_one_syllable_slice(wanted) {
                return Ok(Some(KeyHit::V5Slice(slice)));
            }
            return v5
                .lookup_key(self.storage.bytes(), wanted, limit)
                .map(|opt| opt.map(KeyHit::V5Owned));
        }
        self.find_key(wanted).map(|opt| opt.map(KeyHit::V4))
    }

    fn hit_entries<'h>(&'h self, hit: &'h KeyHit<'_>, limit: usize) -> io::Result<Vec<HitEntry<'h>>> {
        match hit {
            KeyHit::V4(record) => {
                let scan = record.entry_count.min(limit);
                let bytes = self.storage.bytes();
                let mut out = Vec::with_capacity(scan);
                for index in record.first_entry..record.first_entry + scan {
                    let rec = format::entry_record(bytes, &self.metadata, index)?;
                    let term = format::entry_term(bytes, &self.metadata, rec)?;
                    out.push(HitEntry {
                        term,
                        weight: rec.weight,
                        trusted_for_correction: rec.trusted_for_correction,
                    });
                }
                Ok(out)
            }
            KeyHit::V5Slice(slice) => Ok(slice
                .iter()
                .take(limit)
                .map(|e| HitEntry {
                    term: e.term.as_str(),
                    weight: e.weight,
                    trusted_for_correction: e.trusted_for_correction,
                })
                .collect()),
            KeyHit::V5Owned(vec) => Ok(vec
                .iter()
                .take(limit)
                .map(|e| HitEntry {
                    term: e.term.as_str(),
                    weight: e.weight,
                    trusted_for_correction: e.trusted_for_correction,
                })
                .collect()),
        }
    }

    fn hit_candidate(&self, record: &HitEntry<'_>, key: &str) -> (Candidate, LexiconLayerRole) {
        let source_role = if record.trusted_for_correction {
            LexiconLayerRole::Trusted
        } else {
            LexiconLayerRole::RecallOnly
        };
        (
            Candidate {
                stable_id: stable_candidate_id(record.term, key),
                term: record.term.to_owned(),
                pinyin: key.to_owned(),
                weight: record.weight,
                score_kind: CandidateScoreKind::LexiconFrequency,
                source_role,
                lexical_coverage: whole_lexical_coverage(key),
                terms: vec![record.term.to_owned()],
                term_pinyin: vec![key.to_owned()],
            },
            source_role,
        )
    }

    fn for_each_key_and_entries(
        &self,
        f: &mut dyn FnMut(&str, &[HitEntry<'_>]) -> io::Result<bool>,
    ) -> io::Result<()> {
        if let Some(v5) = &self.v5 {
            return v5.for_each_key(self.storage.bytes(), &mut |key, slice| {
                let views: Vec<HitEntry<'_>> = slice
                    .iter()
                    .map(|e| HitEntry {
                        term: e.term.as_str(),
                        weight: e.weight,
                        trusted_for_correction: e.trusted_for_correction,
                    })
                    .collect();
                f(key, &views)
            });
        }
        let bytes = self.storage.bytes();
        for key_index in 0..self.metadata.key_count {
            let krec = self.key_record(key_index)?;
            let key = self.key_text(krec)?;
            let mut views = Vec::with_capacity(krec.entry_count);
            for index in krec.first_entry..krec.first_entry + krec.entry_count {
                let erec = format::entry_record(bytes, &self.metadata, index)?;
                let term = format::entry_term(bytes, &self.metadata, erec)?;
                views.push(HitEntry {
                    term,
                    weight: erec.weight,
                    trusted_for_correction: erec.trusted_for_correction,
                });
            }
            if !f(key, &views)? {
                break;
            }
        }
        Ok(())
    }

    fn find_key(&self, wanted: &str) -> io::Result<Option<KeyRecord>> {
        for index in self.key_lookup.candidate_indices(wanted) {
            let record = self.key_record(index)?;
            if self.key_text(record)? == wanted {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }

    fn key_record(&self, index: usize) -> io::Result<KeyRecord> {
        format::key_record(self.storage.bytes(), &self.metadata, index)
    }

    fn key_text(&self, record: KeyRecord) -> io::Result<&str> {
        format::key_text(self.storage.bytes(), &self.metadata, record)
    }

    pub fn export_tsv(&self, out_path: &Path) -> io::Result<usize> {
        use std::io::Write;
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut writer = std::io::BufWriter::new(std::fs::File::create(out_path)?);
        let mut count = 0_usize;
        self.for_each_key_and_entries(&mut |key, entries| {
            for entry in entries {
                let role = if entry.trusted_for_correction {
                    "trusted"
                } else {
                    "recall_only"
                };
                writeln!(writer, "{key}\t{}\t{}\t{role}", entry.term, entry.weight)?;
                count += 1;
            }
            Ok(true)
        })?;
        writer.flush()?;
        Ok(count)
    }

    /// Preserve a dictionary-supported relation across one attributive modifier.
    /// The relation and replacement word must already exist with trusted readings;
    /// neither a target sentence nor an unobserved word is manufactured here.
    fn modifier_bridge_candidate(
        &self,
        state: &BeamState,
        transitions_enabled: bool,
    ) -> io::Result<Option<BeamState>> {
        if state.terms.len() < 3 {
            return Ok(None);
        }
        let tail = state.terms.len() - 1;
        let head = tail - 2;
        let modifier = &state.terms[tail - 1];
        if !modifier.ends_with('的') || !(2..=4).contains(&modifier.chars().count()) {
            return Ok(None);
        }
        let head_syllables = state.term_pinyin[head].split_ascii_whitespace().count();
        let tail_syllables = state.term_pinyin[tail].split_ascii_whitespace().count();
        if head_syllables < 2
            || tail_syllables < 2
            || head_syllables + tail_syllables > 6
            || state.terms[head].chars().count() != head_syllables
            || state.terms[tail].chars().count() != tail_syllables
        {
            return Ok(None);
        }
        let key = format!("{} {}", state.term_pinyin[head], state.term_pinyin[tail]);
        let Some(pair_hit) = self.find_key_hit(&key, 8)? else {
            return Ok(None);
        };
        let Some(head_hit) = self.find_key_hit(&state.term_pinyin[head], 16)? else {
            return Ok(None);
        };
        let heads = self
            .hit_entries(&head_hit, 16)?
            .into_iter()
            .map(|entry| self.hit_candidate(&entry, &state.term_pinyin[head]))
            .collect::<Vec<_>>();
        let Some((old, old_role)) = heads
            .iter()
            .find(|(entry, _)| entry.term == state.terms[head].as_ref())
        else {
            return Ok(None);
        };
        if !old_role.is_trusted() {
            return Ok(None);
        }
        for pair_entry in self.hit_entries(&pair_hit, 8)? {
            let (pair, role) = self.hit_candidate(&pair_entry, &key);
            if !role.is_trusted()
                || pair.term.chars().count() != head_syllables + tail_syllables
                || !pair.term.ends_with(state.terms[tail].as_ref())
            {
                continue;
            }
            let replacement = pair.term.chars().take(head_syllables).collect::<String>();
            let Some((new, _new_role)) = heads
                .iter()
                .find(|(entry, role)| entry.term == replacement && role.is_trusted())
            else {
                continue;
            };
            let mut result = state.clone();
            result.score += new.weight.max(0.0001).ln() - old.weight.max(0.0001).ln() + 3.0;
            if transitions_enabled && let Some(model) = &self.word_transition_model {
                if head > 0 {
                    result.score += model
                        .bonus(&state.terms[head - 1], &new.term)
                        .clamp(0.0, 3.0)
                        - model
                            .bonus(&state.terms[head - 1], &old.term)
                            .clamp(0.0, 3.0);
                }
                result.score += model.bonus(&new.term, modifier).clamp(0.0, 3.0)
                    - model.bonus(&old.term, modifier).clamp(0.0, 3.0);
            }
            result.ids[head] = new.stable_id;
            result.terms[head] = Arc::from(new.term.as_str());
            return Ok(Some(result));
        }
        Ok(None)
    }

}

fn common_syllable_prefix(left: &[String], right: &[String]) -> usize {
    left.iter()
        .zip(right)
        .take_while(|(left, right)| left == right)
        .count()
}

fn extra_segmentation_cost(syllables: usize, minimum_syllables: usize) -> f32 {
    syllables.saturating_sub(minimum_syllables) as f32 * EXTRA_SEGMENTED_SYLLABLE_COST
}

fn term_boundary_syllable_ends<T: AsRef<str>>(term_pinyin: &[T]) -> Vec<usize> {
    let mut syllable_end = 0;
    term_pinyin
        .iter()
        .map(|reading| {
            syllable_end += reading.as_ref().split_ascii_whitespace().count();
            syllable_end
        })
        .collect()
}

fn same_decode_path(left: &DecodeResult, right: &DecodeResult) -> bool {
    left.text == right.text && left.pinyin == right.pinyin && left.term_pinyin == right.term_pinyin
}

fn is_repeated_progressive_frame(terms: &[String], term_pinyin: &[String]) -> bool {
    terms.len() == 4
        && term_pinyin.len() == 4
        && terms[0] == terms[2]
        && terms[1] == "着"
        && terms[3] == "着"
        && term_pinyin[0] == term_pinyin[2]
        && term_pinyin[1] == "zhe"
        && term_pinyin[3] == "zhe"
}

fn repeated_progressive_recall(
    lexicon: &Lexicon,
    paths: &[Vec<String>],
    limit: usize,
    recall_only_is_lexical_evidence: bool,
) -> io::Result<Vec<DecodeResult>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut results = Vec::<DecodeResult>::new();
    for path in paths {
        if path.len() != 4 || path[0] != path[2] || path[1] != "zhe" || path[3] != "zhe" {
            continue;
        }
        let Some(head_hit) =
            lexicon.find_key_hit(&path[0], MAX_REPEATED_PROGRESSIVE_HEAD_CANDIDATES)?
        else {
            continue;
        };
        let Some(particle_hit) = lexicon.find_key_hit("zhe", MAX_TOP_K)? else {
            continue;
        };
        let particle = lexicon
            .hit_entries(&particle_hit, MAX_TOP_K)?
            .into_iter()
            .map(|e| lexicon.hit_candidate(&e, "zhe"))
            .find(|(candidate, role)| candidate.term == "着" && role.is_trusted());
        let Some((particle, particle_role)) = particle else {
            continue;
        };
        let evidence_key = format!("{} mei {}", path[0], path[0]);
        let Some(evidence_hit) = lexicon.find_key_hit(&evidence_key, MAX_TOP_K)? else {
            continue;
        };
        let evidence = lexicon
            .hit_entries(&evidence_hit, MAX_TOP_K)?
            .into_iter()
            .map(|e| lexicon.hit_candidate(&e, &evidence_key))
            .filter(|(_, role)| role.is_trusted())
            .collect::<Vec<_>>();
        for entry in lexicon.hit_entries(&head_hit, MAX_REPEATED_PROGRESSIVE_HEAD_CANDIDATES)? {
            let (head, head_role) = lexicon.hit_candidate(&entry, &path[0]);
            if head.term.chars().count() != 1 || !head_role.is_trusted() {
                continue;
            }
            let evidence_term = format!("{}没{}", head.term, head.term);
            let Some((verb_evidence, _)) = evidence
                .iter()
                .find(|(candidate, _)| candidate.term == evidence_term)
            else {
                continue;
            };
            let terms = vec![
                head.term.clone(),
                particle.term.clone(),
                head.term.clone(),
                particle.term.clone(),
            ];
            let total_syllables = path.len();
            let covered_syllables = if recall_only_is_lexical_evidence
                && (!head_role.is_trusted() || !particle_role.is_trusted())
            {
                total_syllables
            } else {
                0
            };
            results.push(DecodeResult {
                text: terms.concat(),
                score: 2.0 * (particle.weight.max(0.0001).ln() - WORD_COST)
                    + verb_evidence.weight.max(0.0001).ln()
                    + REPEATED_PROGRESSIVE_FRAME_BONUS,
                candidate_ids: vec![
                    head.stable_id,
                    particle.stable_id,
                    head.stable_id,
                    particle.stable_id,
                ],
                terms,
                term_pinyin: path.clone(),
                pinyin: path.join(" "),
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables,
                    total_syllables,
                },
                trusted_lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: 0,
                    total_syllables,
                },
            });
        }
    }
    results.sort_by(compare_decode_result);
    results.dedup_by(|left, right| same_decode_path(left, right));
    results.truncate(limit);
    Ok(results)
}

fn build_pairwise_alternate_result(
    seed: &DecodeResult,
    edges: &[Vec<RecallEdgeChoice>],
    left_index: usize,
    left: &RecallEdgeChoice,
    right_index: usize,
    right: &RecallEdgeChoice,
    recall_only_is_lexical_evidence: bool,
) -> DecodeResult {
    let mut terms = seed.terms.clone();
    let mut candidate_ids = seed.candidate_ids.clone();
    terms[left_index] = left.candidate.term.clone();
    candidate_ids[left_index] = left.candidate.stable_id;
    terms[right_index] = right.candidate.term.clone();
    candidate_ids[right_index] = right.candidate.stable_id;

    let base_grammar =
        grammatical_frame_bonus(&seed.terms, &seed.term_pinyin) + simile_frame_bonus(&seed.terms);
    let mut score = seed.score - base_grammar;
    for (index, replacement) in [(left_index, left), (right_index, right)] {
        let base_weight = edges[index][0].candidate.weight.max(0.0001);
        score += replacement.candidate.weight.max(0.0001).ln() - base_weight.ln();
    }
    score += grammatical_frame_bonus(&terms, &seed.term_pinyin) + simile_frame_bonus(&terms);

    let mut covered_syllables = 0;
    let mut trusted_covered_syllables = 0;
    for (index, reading) in seed.term_pinyin.iter().enumerate() {
        let syllables = reading.split_ascii_whitespace().count();
        if syllables < 2 {
            continue;
        }
        let role = if index == left_index {
            left.role
        } else if index == right_index {
            right.role
        } else {
            edges[index][0].role
        };
        if role.is_trusted() || recall_only_is_lexical_evidence {
            covered_syllables += syllables;
        }
        if role.is_trusted() {
            trusted_covered_syllables += syllables;
        }
    }
    let total_syllables = seed.pinyin.split_ascii_whitespace().count();
    DecodeResult {
        text: terms.concat(),
        score,
        candidate_ids,
        terms,
        term_pinyin: seed.term_pinyin.clone(),
        pinyin: seed.pinyin.clone(),
        lexical_coverage: DecodedLexicalCoverage {
            covered_syllables,
            total_syllables,
        },
        trusted_lexical_coverage: DecodedLexicalCoverage {
            covered_syllables: trusted_covered_syllables,
            total_syllables,
        },
    }
}

#[cfg(test)]
fn retain_diverse_beam_states(states: &mut Vec<BeamState>, limit: usize) {
    states.sort_by(|left, right| right.score.total_cmp(&left.score));
    if states.len() <= limit {
        return;
    }

    let family_limit = MAX_RETAINED_TERM_BOUNDARY_FAMILIES.min(limit);
    let mut boundary_families = BTreeSet::<Vec<usize>>::new();
    let mut prefix_family_counts = BTreeMap::<(Vec<usize>, Vec<u64>), usize>::new();
    let mut prefixes_per_boundary = BTreeMap::<Vec<usize>, usize>::new();
    let mut reserved = BTreeSet::<usize>::new();
    for (index, state) in states.iter().enumerate() {
        // Boundary positions alone merge unrelated lexical prefixes. At a sentence tail that can
        // let `other-prefix|high-frequency-word` consume the alternate reserved for
        // `intended-prefix|semantic-competitor`. Include the already-selected prefix term IDs so
        // every retained prefix/boundary family gets a bounded pair of tail interpretations.
        let boundary = term_boundary_syllable_ends(&state.term_pinyin);
        if !boundary_families.contains(&boundary) && boundary_families.len() == family_limit {
            continue;
        }
        boundary_families.insert(boundary.clone());
        let family = (
            boundary.clone(),
            state
                .ids
                .get(..state.ids.len().saturating_sub(1))
                .unwrap_or_default()
                .to_vec(),
        );
        if !prefix_family_counts.contains_key(&family) {
            let prefix_count = prefixes_per_boundary.entry(boundary).or_default();
            if *prefix_count == MAX_RETAINED_PREFIX_FAMILIES_PER_BOUNDARY {
                continue;
            }
            *prefix_count += 1;
        }
        let count = prefix_family_counts.entry(family).or_default();
        if *count < MAX_RETAINED_STATES_PER_PREFIX_BOUNDARY_FAMILY {
            reserved.insert(index);
            *count += 1;
            if reserved.len() == limit {
                break;
            }
        }
    }

    let mut retained = Vec::with_capacity(limit);
    for index in &reserved {
        retained.push(states[*index].clone());
    }
    for (index, state) in states.iter().enumerate() {
        if retained.len() == limit {
            break;
        }
        if !reserved.contains(&index) {
            retained.push(state.clone());
        }
    }
    retained.sort_by(|left, right| right.score.total_cmp(&left.score));
    *states = retained;
}

fn retain_diverse_decode_results(results: &mut Vec<DecodeResult>, limit: usize) {
    // A surface form can have several word-boundary representations but shares one stable ID.
    // Keep the score winner plus the representation with the strongest lexical coverage. Merely
    // keeping the top two scores lets two fragmented paths evict a lower-scored intact word path,
    // leaving semantic reranking and the product layer no canonical representation to choose.
    let mut by_surface = BTreeMap::<String, Vec<DecodeResult>>::new();
    for result in std::mem::take(results) {
        by_surface
            .entry(result.text.clone())
            .or_default()
            .push(result);
    }
    for mut surface in by_surface.into_values() {
        surface.sort_by(compare_decode_result);
        let coverage_index = surface
            .iter()
            .enumerate()
            .max_by(|left, right| compare_decode_result_coverage(left.1, right.1))
            .map_or(0, |(index, _)| index);
        results.push(surface[0].clone());
        if surface.len() > 1 {
            let alternate_index = if coverage_index == 0 {
                1
            } else {
                coverage_index
            };
            results.push(surface[alternate_index].clone());
        }
    }
    results.sort_by(compare_decode_result);
    if results.len() <= limit {
        return;
    }

    let family_limit = MAX_RETAINED_TERM_BOUNDARY_FAMILIES.min(limit);
    let mut families = BTreeSet::<DecodeBoundaryFamily>::new();
    let mut surface_counts = BTreeMap::<String, usize>::new();
    let mut reserved = BTreeSet::<usize>::new();
    for (index, result) in results.iter().enumerate() {
        if surface_counts
            .get(&result.text)
            .copied()
            .unwrap_or_default()
            >= MAX_RETAINED_PATHS_PER_SURFACE
        {
            continue;
        }
        let family = DecodeBoundaryFamily {
            pinyin: result.pinyin.clone(),
            syllable_ends: term_boundary_syllable_ends(&result.term_pinyin),
        };
        if families.insert(family) {
            reserved.insert(index);
            *surface_counts.entry(result.text.clone()).or_default() += 1;
            if families.len() == family_limit {
                break;
            }
        }
    }

    let mut retained = Vec::with_capacity(limit);
    for index in &reserved {
        retained.push(results[*index].clone());
    }
    for (index, result) in results.iter().enumerate() {
        if retained.len() == limit {
            break;
        }
        if reserved.contains(&index)
            || surface_counts
                .get(&result.text)
                .copied()
                .unwrap_or_default()
                >= MAX_RETAINED_PATHS_PER_SURFACE
        {
            continue;
        }
        retained.push(result.clone());
        *surface_counts.entry(result.text.clone()).or_default() += 1;
    }
    retained.sort_by(compare_decode_result);
    *results = retained;
}

fn compare_decode_result_coverage(left: &DecodeResult, right: &DecodeResult) -> Ordering {
    let left_coverage = left.lexical_coverage;
    let right_coverage = right.lexical_coverage;
    (left_coverage.covered_syllables * right_coverage.total_syllables)
        .cmp(&(right_coverage.covered_syllables * left_coverage.total_syllables))
        .then_with(|| right.terms.len().cmp(&left.terms.len()))
        .then_with(|| left.score.total_cmp(&right.score))
}

fn simile_frame_bonus<T: AsRef<str>>(terms: &[T]) -> f32 {
    if terms.len() >= 3
        && terms.last().is_some_and(|term| term.as_ref() == "似的")
        && terms[..terms.len() - 2].iter().any(|term| {
            matches!(
                term.as_ref(),
                "像" | "好像" | "就像" | "仿佛" | "如同" | "犹如"
            )
        })
    {
        4.0
    } else {
        0.0
    }
}

fn exact_path_has_structural_support(result: &DecodeResult) -> bool {
    let trusted = result.trusted_lexical_coverage;
    if trusted.total_syllables > 0
        && trusted.covered_syllables * COHERENT_DECODE_COVERAGE_DENOMINATOR
            >= trusted.total_syllables * COHERENT_DECODE_COVERAGE_NUMERATOR
    {
        return true;
    }
    // Avoid treating a valid lexical phrase with ordinary function words as broken pinyin.
    // Recall-only words can justify keeping an exact reading, but never authorize a correction.
    // This only closes the global typo search; bounded final-syllable correction still runs.
    let coverage = result.lexical_coverage;
    if coverage.covered_syllables == 0 || result.terms.len() != result.term_pinyin.len() {
        return false;
    }
    let grammatical = result
        .terms
        .iter()
        .zip(&result.term_pinyin)
        .filter(|(term, reading)| {
            reading.split_ascii_whitespace().count() == 1
                && matches!(
                    term.as_str(),
                    "这" | "那"
                        | "我"
                        | "你"
                        | "他"
                        | "她"
                        | "它"
                        | "的"
                        | "地"
                        | "得"
                        | "是"
                        | "有"
                        | "在"
                        | "了"
                        | "着"
                        | "过"
                        | "和"
                        | "与"
                        | "或"
                        | "及"
                        | "而"
                        | "也"
                        | "都"
                        | "就"
                        | "还"
                        | "不"
                        | "没"
                        | "吗"
                        | "呢"
                        | "吧"
                )
        })
        .count();
    coverage.total_syllables > 0
        && (coverage.covered_syllables + grammatical) * COHERENT_DECODE_COVERAGE_DENOMINATOR
            >= coverage.total_syllables * COHERENT_DECODE_COVERAGE_NUMERATOR
}

fn grammatical_frame_bonus<T: AsRef<str>>(terms: &[T], term_pinyin: &[T]) -> f32 {
    if terms.len() < 2 || terms.len() != term_pinyin.len() {
        return 0.0;
    }
    let first = terms.first().map(AsRef::as_ref);
    let last = terms.last().map(AsRef::as_ref);
    let is_negation =
        first.is_some_and(|term| matches!(term, "不" | "没" | "未" | "别" | "莫" | "勿"));
    let is_particle = last
        .is_some_and(|term| matches!(term, "了" | "过" | "着" | "吗" | "呢" | "吧" | "啊" | "呀"));
    let has_negated_lexical_predicate = terms.len() >= 3
        && term_pinyin[1..term_pinyin.len() - 1]
            .iter()
            .any(|reading| reading.as_ref().split_ascii_whitespace().count() >= 2);
    let has_productive_head = term_pinyin[..term_pinyin.len() - 1]
        .iter()
        .any(|reading| reading.as_ref().split_ascii_whitespace().count() >= 2);
    if is_negation && is_particle && has_negated_lexical_predicate {
        NEGATED_PREDICATE_FRAME_BONUS
    } else if is_particle && has_productive_head {
        PRODUCTIVE_PARTICLE_FRAME_BONUS
    } else {
        0.0
    }
}

fn results_from_cache(cache: &PathDecodeCache, limit: usize) -> Vec<DecodeResult> {
    let pinyin = cache.syllables.join(" ");
    let mut results = cache
        .states
        .last()
        .into_iter()
        .flat_map(|frontier| frontier.iter())
        .map(|state| DecodeResult {
            text: state.terms.iter().map(AsRef::as_ref).collect(),
            score: state.score + grammatical_frame_bonus(&state.terms, &state.term_pinyin),
            candidate_ids: state.ids.clone(),
            terms: state.terms.iter().map(ToString::to_string).collect(),
            term_pinyin: state.term_pinyin.iter().map(ToString::to_string).collect(),
            pinyin: pinyin.clone(),
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: if cache.recall_only_is_lexical_evidence {
                    state.covered_syllables
                } else {
                    state.trusted_covered_syllables
                },
                total_syllables: cache.syllables.len(),
            },
            trusted_lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: state.trusted_covered_syllables,
                total_syllables: cache.syllables.len(),
            },
        })
        .collect::<Vec<_>>();
    retain_diverse_decode_results(&mut results, limit);
    results
}

fn retain_best_cache(caches: &mut Vec<PathDecodeCache>, cache: PathDecodeCache) {
    caches.push(cache);
    caches.sort_by(|left, right| right.best_score().total_cmp(&left.best_score()));
    caches.truncate(MAX_FRONTIER_CACHED_SEGMENTATIONS);
}

fn compare_decode_result(left: &DecodeResult, right: &DecodeResult) -> Ordering {
    right
        .score
        .total_cmp(&left.score)
        .then_with(|| left.terms.len().cmp(&right.terms.len()))
        .then_with(|| left.text.cmp(&right.text))
}

fn whole_lexical_coverage(pinyin: &str) -> DecodedLexicalCoverage {
    let total_syllables = pinyin.split_ascii_whitespace().count();
    DecodedLexicalCoverage {
        covered_syllables: if total_syllables >= 2 {
            total_syllables
        } else {
            0
        },
        total_syllables,
    }
}

pub fn write(path: &Path, entries: &[SourceEntry]) -> io::Result<()> {
    format::write_file(path, entries)
}

pub fn write_layered(path: &Path, entries: &[LayeredSourceEntry]) -> io::Result<()> {
    format::write_layered_file(path, entries)
}

pub fn encode(entries: &[SourceEntry]) -> io::Result<Vec<u8>> {
    format::encode(entries)
}

pub fn encode_layered(entries: &[LayeredSourceEntry]) -> io::Result<Vec<u8>> {
    format::encode_layered(entries)
}

/// Re-encodes a compiled lexicon in the compact version-4 layout; see [`COMPACT_FORMAT_VERSION`].
pub fn compact(bytes: &[u8]) -> io::Result<Vec<u8>> {
    format::compact(bytes)
}

/// Encodes entries directly in the homophone-Huffman version-5 layout (`CNIMELX5`).
pub fn encode_v5(entries: &[SourceEntry]) -> io::Result<Vec<u8>> {
    format_v5::encode_v5(entries)
}

/// Encodes layered entries directly in the homophone-Huffman version-5 layout (`CNIMELX5`).
pub fn encode_layered_v5(entries: &[LayeredSourceEntry]) -> io::Result<Vec<u8>> {
    format_v5::encode_layered_v5(entries)
}

/// Re-encodes any v2/v3/v4 lexicon into the homophone-Huffman version-5 layout (`CNIMELX5`).
pub fn compact_v5(bytes: &[u8]) -> io::Result<Vec<u8>> {
    format_v5::compact_to_v5(bytes)
}

fn pinyin_key_hash(key: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    // FNV supplies deterministic byte mixing; this finalizer distributes the short ASCII keys
    // evenly across a power-of-two open-addressed table.
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    hash ^ (hash >> 33)
}

#[must_use]
pub fn stable_candidate_id(term: &str, pinyin: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in b"CNIME-LX2"
        .iter()
        .copied()
        .chain([0])
        .chain(term.as_bytes().iter().copied())
        .chain([0x1f])
        .chain(pinyin.as_bytes().iter().copied())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn compare_candidate(left: &Candidate, right: &Candidate) -> Ordering {
    format::candidate_order(left.weight, &left.term, right.weight, &right.term)
        .then_with(|| left.pinyin.cmp(&right.pinyin))
}

fn compare_source_entry(left: &SourceEntry, right: &SourceEntry) -> Ordering {
    format::candidate_order(left.weight, &left.term, right.weight, &right.term)
}

fn compare_tolerant_choice(
    left_path: &TolerantSegmentation,
    left_candidate: &Candidate,
    right_path: &TolerantSegmentation,
    right_candidate: &Candidate,
) -> Ordering {
    tolerant_candidate_score(right_path, right_candidate)
        .total_cmp(&tolerant_candidate_score(left_path, left_candidate))
        .then_with(|| left_path.total_cost.cmp(&right_path.total_cost))
        .then_with(|| {
            left_path
                .corrections
                .len()
                .cmp(&right_path.corrections.len())
        })
        .then_with(|| compare_correction_sequences(&left_path.corrections, &right_path.corrections))
        .then_with(|| compare_candidate(left_candidate, right_candidate))
        .then_with(|| left_path.syllables.len().cmp(&right_path.syllables.len()))
        .then_with(|| left_path.syllables.cmp(&right_path.syllables))
}

fn tolerant_candidate_score(path: &TolerantSegmentation, candidate: &Candidate) -> f32 {
    let edit_penalty = path.corrections.len() as f32 * JOINT_EDIT_LOG_PENALTY_PER_CORRECTION;
    candidate.weight.max(f32::MIN_POSITIVE).ln() - edit_penalty
}

fn compare_correction_sequences(left: &[PinyinCorrection], right: &[PinyinCorrection]) -> Ordering {
    left.iter()
        .zip(right)
        .map(|(left, right)| {
            left.cost
                .cmp(&right.cost)
                .then_with(|| left.kind.cmp(&right.kind))
                .then_with(|| left.input_start.cmp(&right.input_start))
                .then_with(|| left.input_end.cmp(&right.input_end))
                .then_with(|| left.typed.cmp(&right.typed))
                .then_with(|| left.corrected_syllable.cmp(&right.corrected_syllable))
        })
        .find(|ordering| !ordering.is_eq())
        .unwrap_or_else(|| left.len().cmp(&right.len()))
}

#[cfg(test)]
fn corrected_beats_exact(corrected: &CandidateResolution, exact: &CandidateResolution) -> bool {
    let exact_top_incomplete = exact.candidates.first().is_some_and(|candidate| {
        candidate.lexical_coverage.covered_syllables < candidate.lexical_coverage.total_syllables
    });
    corrected_beats_exact_with_incomplete(corrected, exact, exact_top_incomplete)
}

fn corrected_beats_exact_with_incomplete(
    corrected: &CandidateResolution,
    exact: &CandidateResolution,
    exact_top_incomplete: bool,
) -> bool {
    if corrected.correction_count == 0 {
        return false;
    }
    let (Some(corrected_top), Some(exact_top)) =
        (corrected.candidates.first(), exact.candidates.first())
    else {
        return false;
    };
    let edit_penalty =
        f32::from(corrected.correction_cost) / 100.0 * JOINT_EDIT_LOG_PENALTY_PER_100;
    match (corrected.kind, exact.kind) {
        (CandidateResolutionKind::Exact, CandidateResolutionKind::Decoded) => {
            let direct_edit_penalty = f32::from(corrected.correction_cost) / 100.0
                * EXACT_TO_DECODED_EDIT_LOG_PENALTY_PER_100;
            let bounded_final_completion = corrected.correction_count == 1
                && corrected.correction.as_ref().is_some_and(|correction| {
                    correction.kind == CorrectionKind::MissingLetter
                        && correction.input_end == corrected.consumed_input_bytes
                })
                && exact_top_incomplete
                && !decoded_exact_has_zero_edit_final_syllable_tail(corrected, exact);
            corrected.correction_count == 1
                && (bounded_final_completion
                    || (corrected_top.weight > 0.0
                        && corrected_top.weight.ln() - direct_edit_penalty
                            > exact_top.weight + EXACT_TO_DECODED_MIN_LOG_MARGIN))
        }
        (CandidateResolutionKind::Decoded, CandidateResolutionKind::Decoded) => {
            corrected_top.weight - edit_penalty
                > exact_top.weight + CORRECTED_DECODED_MIN_LOG_MARGIN
        }
        (CandidateResolutionKind::Exact, CandidateResolutionKind::Exact)
            if corrected_top.weight > 0.0 && exact_top.weight > 0.0 =>
        {
            corrected_top.weight.ln() - edit_penalty > exact_top.weight.ln()
        }
        _ => false,
    }
}

fn decoded_exact_has_zero_edit_final_syllable_tail(
    corrected: &CandidateResolution,
    exact: &CandidateResolution,
) -> bool {
    let Some(correction) = corrected.correction.as_ref() else {
        return false;
    };
    if exact.kind != CandidateResolutionKind::Decoded
        || exact.correction_count != 0
        || correction.kind != CorrectionKind::MissingLetter
        || correction.input_end != exact.consumed_input_bytes
    {
        return false;
    }
    exact.candidates.iter().take(8).any(|candidate| {
        (2..=3).contains(&candidate.lexical_coverage.total_syllables)
            && candidate.term_pinyin.last().is_some_and(|reading| {
                reading
                    .split_ascii_whitespace()
                    .eq([correction.typed.as_str()])
            })
            && candidate
                .terms
                .last()
                .is_some_and(|term| term.chars().count() == 1)
    })
}

fn merge_competing_resolutions(
    corrected: CandidateResolution,
    exact: &CandidateResolution,
    top_k: usize,
    exact_top_incomplete: bool,
) -> CandidateResolution {
    let corrected_wins =
        corrected_beats_exact_with_incomplete(&corrected, exact, exact_top_incomplete);
    let (mut primary, secondary) = if corrected_wins {
        (corrected, exact)
    } else {
        (exact.clone(), &corrected)
    };
    let mut alternatives = secondary
        .candidates
        .iter()
        .filter(|candidate| {
            !primary.candidates.iter().any(|current| {
                current.stable_id == candidate.stable_id || current.term == candidate.term
            })
        })
        .take(2)
        .cloned()
        .collect::<Vec<_>>();
    let primary_limit = top_k.saturating_sub(alternatives.len());
    primary.candidates.truncate(primary_limit);
    primary.candidates.append(&mut alternatives);
    primary
}

fn validate_limit(value: usize, maximum: usize, name: &str) -> io::Result<()> {
    if !(1..=maximum).contains(&value) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} must be between 1 and {maximum}"),
        ));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests;
