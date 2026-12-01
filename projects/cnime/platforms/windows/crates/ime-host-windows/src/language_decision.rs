//! Primary-column complete-candidate decision with character-language evidence.
//!
//! The bounded rule layers run first; this layer then compares every admitted complete candidate
//! and complete zero-edit recall candidates on one scale: the path's own dictionary score
//! (re-read from the lexicon, identical for every source) plus the language log probability after
//! the editor context. It only reorders or fills complete slots; partial selections, consumption
//! bytes, IDs and candidates removed by earlier admission layers are preserved or respected.
use std::collections::{HashMap, HashSet};
use std::io;

use ime_lexicon::{
    Candidate, CandidateScoreKind, LanguageGuidedOptions, Lexicon, LexiconLayerRole,
    stable_candidate_id,
};

use crate::character_language::RequestContinuationScorer;
use crate::decision_ranker;
use crate::product_candidates::{ProductDecodeCandidate, candidate_reading_matches_raw_pinyin};
use crate::pronoun_agreement;

pub(crate) const MAX_HOMEPAGE_COMPLETE: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Parameters {
    /// Weight of the language log probability relative to the lexical path score.
    pub language_weight: f64,
    /// Weight of preceding-clause cue association for dictionary words.
    pub association_weight: f64,
    /// Minimum combined-score advantage before a different candidate becomes first.
    pub promotion_margin: f64,
    /// The same advantage for single dictionary-entry inputs (homophone word lists).
    pub exact_promotion_margin: f64,
    /// Extra advantage a candidate needs over any competitor with more multi-syllable word
    /// coverage, so character evidence cannot simply favor fragmented single characters.
    pub fragmentation_margin: f64,
    /// Extra advantage for replacing only the first characters without an editor context, where
    /// the language evidence is a sentence-start prior rather than a continuation.
    pub head_margin_without_context: f64,
    /// A recalled candidate is considered only within this distance of the first candidate.
    pub admission_window: f64,
    /// The replaced first stays on the homepage as a fallback unless the new first leads it by
    /// at least this much.
    pub fallback_window: f64,
    /// A recalled candidate may replace an already admitted complete candidate only when it is
    /// better by at least this much.
    pub displacement_margin: f64,
    /// Without an editor context, single dictionary-entry inputs shorter than this keep their
    /// dictionary order.
    pub exact_minimum_syllables_without_context: usize,
    pub guided_minimum_syllables: usize,
    pub guided_beam_width: usize,
    pub guided_edge_limit: usize,
    pub guided_language_weight: f32,
    pub guided_top_k: usize,
    /// Homophone substitution recall: this many best-scored complete candidates have each word
    /// replaced by other dictionary words of the same reading. Zero disables the recall.
    #[serde(default)]
    pub substitution_bases: usize,
    /// Same-reading dictionary words tried per word position, in dictionary-weight order.
    #[serde(default)]
    pub substitution_alternates: usize,
    /// The best single substitutions that are substituted once more (two words replaced).
    #[serde(default)]
    pub substitution_second: usize,
    /// Weight of the neural character language model log probability; zero disables it.
    #[serde(default)]
    pub neural_weight: f64,
    /// Candidates scored by the neural model per request (best by the n-gram evidence).
    #[serde(default = "default_neural_top_k")]
    pub neural_top_k: usize,
    /// With a value, only this many best candidates (plus the first) must fit the edge budget; the
    /// next ones up to `neural_top_k` join while the scoring tree stays within it. `None` scores
    /// exactly `neural_top_k` (the request keeps the n-gram decision when they do not fit).
    #[serde(default)]
    pub neural_base_k: Option<usize>,
    /// Most candidate characters (distinct prefixes) in one neural scoring tree. A longer request
    /// keeps the n-gram decision, which bounds the cost of long inputs (scoring fewer of their
    /// candidates instead was worse on validation and dropped a long reported sentence). Validation
    /// is flat from 80 up; 128 also covers the 19-character reported sentence (a 114-character
    /// tree), whose n-gram-only decision lost the right word after finance adaptation (docs/98).
    #[serde(default = "default_neural_edge_budget")]
    pub neural_edge_budget: usize,
    /// Editor-context characters the neural model reads before the candidates (at most the 64 it
    /// was trained with); fewer shorten the scoring tree of requests with a long context.
    #[serde(default = "default_neural_context_tokens")]
    pub neural_context_tokens: usize,
    /// With the neural model, a first choice the n-gram-only parameters would promote stands
    /// unless the neural decision's own first leads it by at least this much; `None` (JSON
    /// `null`) disables the guard.
    #[serde(default = "default_neural_override_margin")]
    pub neural_override_margin: Option<f64>,
    /// Composed complete alternatives more than this below the first on the decision scale
    /// leave the list (`alternative_window.rs`); `None` (JSON `null`) keeps them.
    #[serde(default)]
    pub alternative_window: Option<f64>,
    /// For a short input the window above is narrower (`alternative_window.rs`, docs/142);
    /// `None` uses `alternative_window` for every length.
    #[serde(default)]
    pub composition_window: Option<crate::alternative_window::CompositionWindow>,
    /// At most this many composed complete alternatives stay (the best on the decision scale);
    /// `None` keeps all of them.
    #[serde(default)]
    pub composition_limit: Option<usize>,
    /// Composed rows after the first stay only while the decision ranker scores them close to the
    /// first (`alternative_window.rs`, docs/146); `None` leaves them to the windows.
    #[serde(default)]
    pub composition_ranker: Option<crate::alternative_window::CompositionRanker>,
    /// After a dictionary-word first, a composed alternative stays only within this distance of
    /// the first (it competes with the word); `None` leaves them to the other rules.
    #[serde(default)]
    pub word_first_composition_window: Option<f64>,
    /// Single dictionary words more than this below the first on the decision scale move after
    /// every other candidate; `None` keeps their place.
    #[serde(default)]
    pub word_window: Option<f64>,
    /// After the window rules, the dictionary-word alternatives (and optionally the compositions)
    /// are ordered on the decision scale among the rows they occupy (`alternative_window.rs`,
    /// docs/118); `None` keeps the dictionary order.
    #[serde(default)]
    pub alternative_order: Option<crate::alternative_window::AlternativeOrder>,
    /// After an editor context, the first-syllable characters are ordered by their frequency and
    /// the language evidence among the rows they occupy (docs/118); `None` keeps the frequency
    /// order.
    #[serde(default)]
    pub character_order: Option<crate::alternative_window::CharacterOrder>,
    /// After a Han context, a one-syllable input's first follows the decision scale among its
    /// homophone characters (docs/130); `None` keeps the dictionary first. The lone ta keeps its
    /// pronoun rule either way.
    #[serde(default)]
    pub single_syllable: Option<SingleSyllable>,
    /// Without an editor context, a single dictionary-entry input shorter than
    /// `exact_minimum_syllables_without_context` (a two-syllable homophone word list) may change its
    /// first by this rule (docs/132); `None` keeps the dictionary order.
    #[serde(default)]
    pub held_exact: Option<HeldExact>,
    /// An input that is exactly a dictionary entry yields its first to a clearly better text from
    /// outside its own rows (docs/143); `None` judges it as a word list only.
    #[serde(default)]
    pub exact_yield: Option<ExactYield>,
    /// One-character entries the guided recall cannot reach join it as characters standing alone
    /// (docs/145); `None` leaves the recall as it is. Read once at start-up from the enhanced
    /// mode's parameters: the lexicon serves both modes.
    #[serde(default)]
    pub standalone_terms: Option<StandaloneTerms>,
    /// Weight of the pronoun agreement penalty (`pronoun_agreement.rs`); zero disables it.
    #[serde(default)]
    pub pronoun_weight: f64,
    /// Lead a candidate needs over a first it differs from only in pronouns (他/她/它), instead of
    /// the promotion margins; it also lets a lone ta after a Han context change its first.
    /// `None` keeps the ordinary margins and the lone ta's dictionary order.
    #[serde(default)]
    pub pronoun_promotion_margin: Option<f64>,
    /// Largest penalty of one pronoun position.
    #[serde(default = "default_pronoun_cap")]
    pub pronoun_cap: f64,
    /// Evidence gap below which a pronoun position pays nothing (only the excess is paid).
    #[serde(default)]
    pub pronoun_dead_zone: f64,
    /// The best-scored complete candidates whose pronouns are swapped into the candidate pool, so
    /// every pronoun variant of them is judged; zero adds none.
    #[serde(default)]
    pub pronoun_swap_bases: usize,
    /// The learned correction of the first (`decision_ranker.rs`) with this mode's model from the
    /// language model file; `None` (or a file without the model) keeps the rules' first.
    #[serde(default)]
    pub decision_ranker: Option<decision_ranker::Mode>,
    /// Candidates of the decoder first's segmentation scored by the conditional pinyin-to-character
    /// model (docs/112, best by the n-gram evidence plus the first); zero leaves it out.
    #[serde(default)]
    pub p2c_top_k: usize,
    /// B2 (docs/112): sentences the pinyin-to-character lattice proposes for the decoder first's
    /// segmentation join the pool as their own source; zero proposes none.
    #[serde(default)]
    pub p2c_generate: usize,
    /// Characters kept per lattice position.
    #[serde(default = "default_p2c_lattice_width")]
    pub p2c_lattice_width: usize,
    /// Weight of the character 4-gram when the lattice characters are joined into sentences.
    #[serde(default = "default_p2c_lattice_language_weight")]
    pub p2c_lattice_language_weight: f64,
    /// A first the pinyin-to-character model floors only because its homophone sets lack a
    /// reading the dictionary has (docs/133: 嗯 for en) is not judged by the model: the request is
    /// decided as if the model had not run, and the one-syllable rule does what this says. `None`
    /// keeps the floor.
    #[serde(default)]
    pub p2c_gap: Option<P2cGap>,
    /// The document text right of the caret chooses among the complete rows (docs/139). `None`
    /// leaves it unread.
    #[serde(default)]
    pub right_context: Option<RightContext>,
    /// Post-ranker logit weight of `PhrasePlausibilityModel` when comparing multi-word composed
    /// candidates (`terms.len() >= 2`, docs/164); zero disables promotion/guard adjustments.
    #[serde(default)]
    pub plausibility_weight: f64,
    /// Minimum `(ranker_score + plausibility_weight * plausibility)` advantage required for
    /// `PhrasePlausibilityModel` to promote a composed candidate over the ranker's choice.
    #[serde(default = "default_plausibility_promotion_margin")]
    pub plausibility_promotion_margin: f64,
    /// Minimum raw plausibility lead (`cand_plaus - base_plaus`) before `PhrasePlausibilityModel`
    /// may promote or guard a composed candidate.
    #[serde(default = "default_plausibility_min_gain")]
    pub plausibility_min_gain: f64,
    /// Maximum multi-word composed candidates scored per request in one batched ORT call.
    #[serde(default = "default_plausibility_top_k")]
    pub plausibility_top_k: usize,
}

/// The right-context decision (docs/139): when Han text follows the caret in the document, every
/// complete row is also scored by how well that text continues it, and the best row moves first
/// when it leads the shipped first by `margin`. The rows keep their decision-scale terms with the
/// mode's own weights; `language_weight` and `neural_weight` weigh the log probability of the
/// first Han characters right of the caret after the left context and the row.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RightContext {
    /// Weight of the character 4-gram's continuation into the right text.
    pub language_weight: f64,
    /// Weight of the neural model's continuation into the right text; zero leaves the model out
    /// (the base mode), with a weight the rule abstains when the model cannot score the request.
    pub neural_weight: f64,
    /// Lead a row needs over the shipped first.
    pub margin: f64,
}

/// The one-syllable rule when the pinyin-to-character model cannot judge the dictionary first
/// (docs/133); the other decisions lose the model's scores either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) enum P2cGap {
    /// The characters are compared without the model's term.
    Abstain,
    /// The dictionary first stays.
    Hold,
}

/// Smallest one-character dictionary weight that makes a character a reading of its syllable for
/// [`P2cGap`]: the shipped model then misses 嗯 for en and eng, 哟 for you and 谌 for shen.
const P2C_GAP_MINIMUM_WEIGHT: f32 = 1000.0;

/// The one-syllable decision (docs/130): the homophone characters are compared after the editor
/// context and the converted prefix, and the best moves first when it leads the dictionary first
/// on the decision scale by `margin`.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SingleSyllable {
    /// Lead a character needs over the dictionary first.
    pub margin: f64,
    /// The neural model's evidence takes part when the mode has it (with the mode's weight).
    #[serde(default)]
    pub neural: bool,
    /// Weight of the conditional pinyin-to-character log probability; zero leaves it out. With a
    /// weight, only the characters the model scored compete.
    #[serde(default)]
    pub p2c_weight: f64,
}

/// The held word-list decision (docs/132): without an editor context, a short single
/// dictionary-entry input keeps its dictionary order under the other rules (the language evidence
/// is only a sentence-start prior there). Its best complete dictionary word still moves first when
/// it leads the dictionary first by `margin` on the lexical score plus `language_weight` x the
/// language score plus `model_weight` x the mode's model score (the neural model in the enhanced
/// mode, the pinyin-to-character model in the base mode).
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HeldExact {
    pub language_weight: f64,
    /// Zero leaves the model out; with a weight, only words the model scored compete.
    pub model_weight: f64,
    pub margin: f64,
}

/// When an input is exactly a dictionary entry, a text from outside the entry's own rows (a
/// composed sentence such as 没生成 for the entries 煤生成 and 酶生成) takes the first only with
/// this lead on the decision scale over the best of those rows (docs/143).
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExactYield {
    /// The lead needed after a Han context.
    pub margin: f64,
    /// The lead needed without one, where only the sentence-start prior judges the text; `None`
    /// leaves such inputs to their word list.
    #[serde(default)]
    pub margin_without_context: Option<f64>,
    /// Without a Han context, inputs of fewer syllables stay with their word list.
    pub minimum_syllables_without_context: usize,
    /// The text that takes the first must read well by itself, not only better than the entry
    /// (docs/147). `None` asks nothing more than the lead.
    #[serde(default)]
    pub fluency: Option<Fluency>,
    /// The entry the text replaced stays in the list, as the second row.
    #[serde(default)]
    pub keeps_entry: bool,
    /// Inside the entry's own list (docs/149): from this many syllables, a composed row replaces a
    /// first that is a trusted dictionary entry of the whole reading (looked up by its text, in
    /// whatever representation the row arrived) only under this same rule: never without a Han
    /// context, after one only with `margin` and the trusted fluency floor. Entries still compete
    /// among themselves as before. `None` leaves those rows to the word-list rules (a 2-point lead).
    #[serde(default)]
    pub composed_rows_minimum_syllables: Option<usize>,
}

/// Floors on the language score per syllable of the text that would replace a dictionary entry
/// (docs/147). A lead says the text beats the entry; against a rare name nearly any string of
/// common characters does (留学一 led 刘学义 by 16, 朝露丝 led 赵露思 by 9). The texts that were
/// right to take the first (电影也 for 电影业, 是多想 for 十多项) read well themselves: a median
/// of -3.6 a syllable against -7.0 for the texts that replaced a name.
///
/// An entry of the untrusted layer after a Han context yields on the lead alone, as before: that
/// is the case the rule was written for (煤生成 and 酶生成 under 没生成), and a floor that keeps
/// 没生成 after 日报 周报 (-5.97 a syllable) lost it after 文件 (-6.91).
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fluency {
    /// Against a trusted entry, after a Han context.
    pub trusted: f64,
    /// Against a trusted entry without a Han context; `None` leaves such an entry its first.
    #[serde(default)]
    pub trusted_without_context: Option<f64>,
    /// Against an entry of the untrusted layer without a Han context.
    pub untrusted_without_context: f64,
}

/// One-character entries the guided recall cannot reach join it as characters standing alone
/// (docs/145): the recall reads the twelve heaviest entries of a syllable, and a one-character
/// entry's weight counts the character inside words too, so 酶 or 膜, words of their own, were
/// never an edge. The lexicon gets the rule once, at start-up (`Lexicon::set_standalone_extension`
/// with the characters of `standalone_characters.rs`); it only adds edges and results.
#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StandaloneTerms {
    /// Least measured change of the logarithm of a character's weight for it to be added.
    pub minimum_change: f64,
    /// Most the logarithm of an added character's weight may rise.
    pub increase_cap: f64,
    /// Most entries of one syllable that are added.
    pub edges: usize,
    /// Most paths holding an added entry that one recall returns after its own.
    pub results: usize,
}

const fn default_p2c_lattice_width() -> usize {
    8
}

const fn default_p2c_lattice_language_weight() -> f64 {
    0.5
}

/// Partial sentences kept while the lattice is joined.
const P2C_BEAM: usize = 16;
/// Lattice log probability of a character outside its position's homophone set (the model floor).
const LATTICE_FLOOR: f64 = -20.0;
/// Longest dictionary term tried when a proposed sentence is split into words.
const P2C_MAX_TERM: usize = 8;

const fn default_pronoun_cap() -> f64 {
    4.0
}

const fn default_neural_top_k() -> usize {
    8
}

const fn default_neural_edge_budget() -> usize {
    128
}

const fn default_neural_context_tokens() -> usize {
    64
}

const fn default_neural_override_margin() -> Option<f64> {
    Some(1.0)
}

const fn default_plausibility_promotion_margin() -> f64 {
    0.8
}

const fn default_plausibility_min_gain() -> f64 {
    1.5
}

const fn default_plausibility_top_k() -> usize {
    10
}

pub(crate) const DEFAULT_PARAMETERS: Parameters = Parameters {
    // Selected on validation bundles only (long, short, context-word and lyrics validation).
    language_weight: 1.0,
    association_weight: 1.0,
    promotion_margin: 2.0,
    exact_promotion_margin: 2.0,
    fragmentation_margin: 3.0,
    head_margin_without_context: 0.0,
    admission_window: 6.0,
    fallback_window: 6.0,
    displacement_margin: 3.0,
    exact_minimum_syllables_without_context: 3,
    guided_minimum_syllables: 3,
    guided_beam_width: 16,
    guided_edge_limit: 12,
    guided_language_weight: 1.0,
    guided_top_k: 8,
    substitution_bases: 0,
    substitution_alternates: 0,
    substitution_second: 0,
    neural_weight: 0.0,
    neural_top_k: 8,
    neural_base_k: None,
    neural_edge_budget: 128,
    neural_context_tokens: 64,
    neural_override_margin: None,
    // The smallest window without a top-three loss on the five in-domain validation sets
    // (docs/105): 13 moves 367 of their 3,168 non-target homepage alternatives; 9 moves 551 and
    // loses 1, 7 moves 676 and loses 3, and a user-reported long sentence (实验基地…) needs 12.6.
    alternative_window: Some(13.0),
    // The gap between compositions grows with the input, so 13 is loose for a few syllables
    // (docs/142): of the composed alternatives on the first page of the simulated commits one in
    // nine is the wanted text, and beyond a gap of 6 almost none (0.1 of 7.3 per 1,000 commits,
    // against a quarter of the unwanted ones). The long sentences that set 13 keep it: the
    // window is 1.5 per syllable, never under 6, so seven syllables still reach 10.5 (已经开讲
    // 的课程 needs 9.4) and nine or more the full 13 (实验基地… needs 12.6).
    composition_window: Some(crate::alternative_window::CompositionWindow {
        floor: 6.0,
        per_syllable: 1.5,
    }),
    // The candidate-list rules of docs/108, chosen on the same validation sets with every rule
    // off in the traced replay: no top-three loss in either mode, the homepage targets not fewer,
    // and the fewest other complete rows on the homepage. Two composed alternatives keep the
    // sentence alternatives (one or none lose 69 or 273 top-three targets); compositions after a
    // word first stay within 1 (驾驶的 after 佳士得 leads it); a word window of 17 loses one target.
    composition_limit: Some(2),
    composition_ranker: None,
    word_first_composition_window: Some(1.0),
    word_window: Some(20.0),
    alternative_order: None,
    character_order: None,
    single_syllable: None,
    held_exact: None,
    exact_yield: None,
    standalone_terms: None,
    // Pronoun agreement is only selected with the generation's base and enhanced parameters
    // below; these fallback parameters (no neural model) keep it off.
    pronoun_weight: 0.0,
    pronoun_promotion_margin: None,
    pronoun_cap: 4.0,
    pronoun_dead_zone: 0.0,
    pronoun_swap_bases: 0,
    decision_ranker: None,
    p2c_top_k: 0,
    p2c_generate: 0,
    p2c_lattice_width: 8,
    p2c_lattice_language_weight: 0.5,
    p2c_gap: None,
    right_context: None,
    plausibility_weight: 0.0,
    plausibility_promotion_margin: 0.8,
    plausibility_min_gain: 1.5,
    plausibility_top_k: 10,
};

/// The right-context rule of the enhanced mode (docs/139), chosen on simulated commits with a Han
/// character directly right of the caret (sim-dev, improvements - 3 x regressions per 1,000 such
/// commits): +25.7 with the true right text, +4.7 when the right text is the sentence after next
/// and -0.5 when it is unrelated text. Margins 4-6 and neural weights 0.5-1.0 are within noise of
/// each other; a neural weight of 0.75 was best on the mix but leaves the reported case
/// (jiekou in front of 文档) 0.2 short of the margin.
const RIGHT_CONTEXT_ENHANCED: RightContext = RightContext {
    language_weight: 1.0,
    neural_weight: 1.0,
    margin: 5.0,
};

/// The same rule in the base mode, on the 4-gram alone: +18.5 / +1.9 / -1.2 on the same sets.
const RIGHT_CONTEXT_BASE: RightContext = RightContext {
    language_weight: 1.25,
    neural_weight: 0.0,
    margin: 6.0,
};

/// Ordering after the first in both modes (docs/118), selected on the 13 validation sets (whole-input
/// target rank and segment-typing cost, improvements - 3 x regressions). The dictionary words move
/// on the decision scale only past a row they lead by 5 (4-6 tied on rank, 5 best on segments): a
/// direct sort mostly swapped near-tied homophones and 他/她/它 (every direct variant failed).
/// Compositions stay behind the words; with them ordered too the rank gained more, but compositions
/// took first-page rows from real words.
const ALTERNATIVE_ORDER: crate::alternative_window::AlternativeOrder =
    crate::alternative_window::AlternativeOrder {
        margin: 5.0,
        compositions: false,
        across_runs: true,
        hold_short_exact: false,
        converted_prefix: false,
    };

/// The first-syllable characters follow the context including the part already converted while
/// typing in segments (docs/118); with the editor context alone they got worse.
const CHARACTER_ORDER: crate::alternative_window::CharacterOrder =
    crate::alternative_window::CharacterOrder { converted_prefix: true };

/// A one-syllable input after a Han context takes its first from the context (docs/130): the P2C
/// scores at weight 1 in the base mode and at 0.5 with the neural scores in the enhanced mode,
/// selected on the 4,012 one-character cases split from the in-domain validation set (first fixes
/// - 3 x breaks). Splitting every character there types most of them inside a word, which people
/// type whole: on the user's own one-character choices margin 1 lost (3 fixes, 5 breaks), so the
/// margin is the largest validation score among those not below zero there (1-8 swept; 5 and 8
/// passed). The loss alone asks for ln 3 and the prior against typing the rest of a word alone
/// adds about ln 7; the user's choices asked for more.
const SINGLE_SYLLABLE_BASE: SingleSyllable = SingleSyllable {
    margin: 5.0,
    neural: false,
    p2c_weight: 1.0,
};

const SINGLE_SYLLABLE_ENHANCED: SingleSyllable = SingleSyllable {
    margin: 5.0,
    neural: true,
    p2c_weight: 0.5,
};

/// The held two-syllable word lists without a context (docs/132), one setting for both modes,
/// selected on the no-context two-syllable words of the validation sentences (first fixes - 3 x
/// breaks, weighted by occurrences): +29 in each mode without a break, the best of a grid whose
/// break-free settings lie on a ridge (margin about 6.4 x the language weight). Handing these lists
/// to the ordinary rules and the decision ranker instead lost 72 and 55 occurrences to
/// sentence-start words (一件 for 意见, 即使 for 及时).
const HELD_EXACT: HeldExact = HeldExact {
    language_weight: 1.25,
    model_weight: 0.25,
    margin: 8.0,
};

/// An exact dictionary input yields to a composed text (docs/143), one setting for both modes,
/// chosen on traced replays with the rule at margin 0 (every leading text from outside the
/// entry's rows taken, the lead recorded). After a Han context a lead of 6 fixed 15 firsts of the
/// 4,000 held-out multi-word requests and 11 of the 1,768 validation sentences without breaking
/// one in the enhanced mode (12 and 10 in the base mode), and 1.2-1.3 per 1,000 simulated
/// word-by-word commits (one break in the base mode's development set); at 4 each mode still
/// broke firsts. Without a Han context only the sentence-start prior judges the text: two-syllable
/// inputs never changed (their word lists stay held, docs/132), and from three syllables a lead of
/// 8 fixed 6 and 7 held-out firsts and 0.1-0.2 per 1,000 simulated commits without a break in
/// either mode (at 6 one break in each mode's simulated test set). Changes among the entry's own
/// rows were a wash in the pools-open switch of docs/132 (13 fixed, 4 broken), so those stay with
/// the word-list rules.
///
/// docs/147 measured the rule on names, which those sets hardly hold: of the listed names among
/// the 150,000 most viewed Chinese Wikipedia names, 2,867 lost their first place when typed alone
/// and 5.7% when typed after a short context, most of them leaving the list. On the margin-0
/// replays the floors of `FLUENCY` keep 16 of the 21 held-out firsts the rule fixed in the
/// enhanced mode (13 of 19 in the basic one), 10 and 9 of the 11 validation sentences and 1.0-1.4
/// of the 1.0-1.5 per 1,000 simulated commits, and leave 176 of 12,000 names after a context and
/// 235 of 82,570 typed alone without their first (123 and 159 in the basic mode); the entry a
/// text replaces stays second.
///
/// docs/149 (buyudazuozhan): a long trusted entry with a placeholder weight (85 or 100, 1.32 million
/// entries of three syllables and more) has no homepage confidence, so the product rows stand a
/// same-text composed path in for it (捕鱼|大|作战) and 不与|大作战 took its first on a 2-point lead.
/// The rule's own floors for those rows, from four syllables, kept 捕鱼大作战 first after five
/// contexts and 386 of the 150,000 most viewed names alone (3 lost, unlisted spellings), 43 and 67
/// names after a context, with 1 held-out first fixed and 1 broken and no simulated commit broken;
/// from two syllables it broke short continuations after a context (个群 to 鸽群, 觉了 to 绝了).
const EXACT_YIELD: ExactYield = ExactYield {
    margin: 6.0,
    margin_without_context: Some(8.0),
    minimum_syllables_without_context: 3,
    fluency: Some(FLUENCY),
    keeps_entry: true,
    composed_rows_minimum_syllables: Some(4),
};

/// Chosen on the margin-0 replays of docs/143 and docs/147 (`yield_rules.py`).
const FLUENCY: Fluency = Fluency {
    trusted: -5.5,
    trusted_without_context: None,
    untrusted_without_context: -6.5,
};

/// The standalone extension (docs/145), selected on the 4,000 held-out multi-word requests with
/// the validation sentences, the release gate and the simulated commits as gates. From a change
/// of 1 (the character stands alone e times as often as its weight says) with eight edges a
/// syllable: 12 held-out firsts fixed and 1 broken in the enhanced mode, 11 and 1 in the base mode
/// (咯晚安 for 罗晚安 after 晚安, which both language models prefer), no validation first moved and
/// no simulated commit broken. From a change of 0 the validation sentences broke as often as they
/// were fixed (2 and 2); four edges fixed two fewer firsts, a cap of 3 one fewer.
const STANDALONE_TERMS: StandaloneTerms = StandaloneTerms {
    minimum_change: 1.0,
    increase_cap: 6.0,
    edges: 8,
    results: 4,
};

/// Composed rows after the first (docs/146). A composed alternative the ranker scores more than 1
/// below the first was the wanted text about once in thirteen (three in ten inside that margin),
/// on the simulated commits and on the held-out requests, in both modes alike; the row's
/// structure, how it differs from the first, the input's length, and a model trained on all of
/// these with every other gap separated no better. The first a promotion replaced stays on the
/// first page three times as far: within 3 the simulated commits kept nine in ten of the wanted
/// ones and half of the others (已经部署 behind a promoted 已经不熟 lies 2.0 to 2.4 below).
const COMPOSITION_RANKER: crate::alternative_window::CompositionRanker =
    crate::alternative_window::CompositionRanker {
        margin: 1.0,
        replaced_margin: Some(3.0),
        single_sentence_maximum_syllables: Some(6),
        plausibility_prune_threshold: Some(-0.15),
        plausibility_prune_gap: 1.6,
    };

/// Parameters when the neural character model is loaded: the finance-adapted model trained with
/// the lyrics (docs/98). Selected jointly with the override margin on the five in-domain v2
/// validation sets only; the report cases and finance validation only gated (no report case and
/// no finance top-1/top-3 below the n-gram-only decision). With this model the guard cost 19 or
/// more validation points and was not needed by either gate, so it is off. Scoring up to 16
/// candidates within the edge budget (`neural_base_k`) was neutral with this model in the Host
/// replay (docs/106: in-domain top-1 1441 -> 1437, top-3 1634 -> 1636), so it stays at 8.
///
/// Pronoun agreement (docs/110), selected on the pronoun and in-domain validation sets (objective
/// pronoun fixes - 3 x breaks plus the in-domain top-1/top-3 gains - 3 x losses) with the report,
/// meeting, user-context, daily-typing and context-validation cases as gates: weight 4, dead zone
/// 1.5 and pronoun margin 1 (0.5 in the base mode); weights 1.5-6 and dead zones 1-2 were swept.
///
/// The learned correction of the first (docs/111) uses the generation's enhanced-mode model.
pub(crate) const NEURAL_PARAMETERS: Parameters = Parameters {
    language_weight: 1.0,
    promotion_margin: 2.5,
    neural_weight: 0.75,
    neural_top_k: 8,
    neural_edge_budget: 128,
    neural_override_margin: None,
    pronoun_weight: 4.0,
    pronoun_promotion_margin: Some(1.0),
    pronoun_dead_zone: 1.5,
    pronoun_swap_bases: 3,
    decision_ranker: Some(decision_ranker::Mode::Enhanced),
    alternative_order: Some(ALTERNATIVE_ORDER),
    character_order: Some(CHARACTER_ORDER),
    single_syllable: Some(SINGLE_SYLLABLE_ENHANCED),
    held_exact: Some(HELD_EXACT),
    exact_yield: Some(EXACT_YIELD),
    standalone_terms: Some(STANDALONE_TERMS),
    composition_ranker: Some(COMPOSITION_RANKER),
    right_context: Some(RIGHT_CONTEXT_ENHANCED),
    plausibility_weight: 0.5,
    ..DEFAULT_PARAMETERS
};

/// Parameters of the base model (n-gram decision) when the generation ships the finance-adapted
/// 4-gram with the optional enhanced model, and the user has not enabled it (docs/101). Selected on
/// the five in-domain v2 validation sets with the report and release-quality cases as gates; the
/// “已开奖了” cases are an accepted regression of the base mode (fixed by the enhanced model).
///
/// The base mode's decision ranker also reads the conditional pinyin-to-character scores of up to
/// 16 candidates of the first's segmentation (docs/112; the model is used only when the generation
/// ships it). The enhanced mode keeps docs/111: there the scores added less than the selection
/// threshold, the neural model already carrying most of their evidence.
///
/// The model's homophone sets came from pypinyin, which reads 嗯 only as n and ng: with a Han
/// context the base mode turned 嗯 into 恩 (and 嗯嗯 into 恩恩) on the model's floor alone. Such a
/// first is decided without the model (docs/133); the enhanced mode, whose neural model knows 嗯,
/// keeps the floor.
pub(crate) const BASE_MODEL_PARAMETERS: Parameters = Parameters {
    language_weight: 1.25,
    promotion_margin: 2.5,
    displacement_margin: 4.0,
    pronoun_weight: 4.0,
    pronoun_promotion_margin: Some(0.5),
    pronoun_dead_zone: 1.5,
    pronoun_swap_bases: 3,
    decision_ranker: Some(decision_ranker::Mode::Base),
    p2c_top_k: 16,
    alternative_order: Some(ALTERNATIVE_ORDER),
    character_order: Some(CHARACTER_ORDER),
    single_syllable: Some(SINGLE_SYLLABLE_BASE),
    held_exact: Some(HELD_EXACT),
    exact_yield: Some(EXACT_YIELD),
    standalone_terms: Some(STANDALONE_TERMS),
    composition_ranker: Some(COMPOSITION_RANKER),
    p2c_gap: Some(P2cGap::Abstain),
    right_context: Some(RIGHT_CONTEXT_BASE),
    plausibility_weight: 0.5,
    ..DEFAULT_PARAMETERS
};

/// Neural character language model used by the decision layer. `None` means the model could not
/// score this request; the decision then uses the n-gram-only parameters.
pub(crate) trait NeuralScorer {
    /// Log probability of each candidate after the last `context_tokens` of the context.
    fn score(&self, context: &str, candidates: &[&str], context_tokens: usize) -> Option<Vec<f64>>;
}

/// Distilled multi-word phrase plausibility judge (docs/164). Scores only composed candidates
/// (`terms.len() >= 2`) in a single batched pass; `None` abstains cleanly.
pub(crate) trait PlausibilityScorer {
    fn score(
        &self,
        context: &str,
        items: &[ime_model_ort::PhrasePlausibilityItem<'_>],
    ) -> Option<Vec<f64>>;
}

/// Per syllable position, every character of its homophone set with its log probability (descending).
pub(crate) type Lattice = Vec<Vec<(char, f64)>>;

/// Conditional pinyin-to-character model (docs/112). `None` means it could not score the request.
pub(crate) trait P2cScorer {
    /// Log probability of each candidate (all read as `syllables`) after the context, and how
    /// many of its characters got the model's floor.
    fn score(
        &self,
        context: &str,
        syllables: &[&str],
        candidates: &[&str],
    ) -> Option<Vec<(f64, usize)>>;

    /// Every character of each syllable position's homophone set with its log probability
    /// (descending); `None` when the model has no lattice.
    fn lattice(&self, _context: &str, _syllables: &[&str]) -> Option<Lattice> {
        None
    }

    /// The same as `score` from the right-to-left model (each candidate read from its end); `None`
    /// when the generation has no such model.
    fn score_reverse(
        &self,
        _context: &str,
        _syllables: &[&str],
        _candidates: &[&str],
    ) -> Option<Vec<(f64, usize)>> {
        None
    }

    /// Whether every character of `text` is in the model's vocabulary (a character outside it
    /// gets the floor for that reason).
    fn knows_characters(&self, _text: &str) -> bool {
        true
    }
}

impl Parameters {
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        let finite = [
            self.language_weight,
            self.association_weight,
            self.promotion_margin,
            self.exact_promotion_margin,
            self.fragmentation_margin,
            self.head_margin_without_context,
            self.admission_window,
            self.fallback_window,
            self.displacement_margin,
            f64::from(self.guided_language_weight),
            self.neural_weight,
            self.neural_override_margin.unwrap_or(0.0),
            self.alternative_window.unwrap_or(0.0),
            self.composition_window.map_or(0.0, |rule| rule.floor),
            self.composition_window
                .map_or(0.0, |rule| rule.per_syllable),
            self.word_window.unwrap_or(0.0),
            self.word_first_composition_window.unwrap_or(0.0),
            self.composition_ranker.map_or(0.0, |rule| rule.margin),
            self.composition_ranker
                .and_then(|rule| rule.replaced_margin)
                .unwrap_or(0.0),
            self.alternative_order.map_or(0.0, |order| order.margin),
            self.single_syllable.map_or(0.0, |rule| rule.margin),
            self.single_syllable.map_or(0.0, |rule| rule.p2c_weight),
            self.held_exact.map_or(0.0, |rule| rule.language_weight),
            self.held_exact.map_or(0.0, |rule| rule.model_weight),
            self.held_exact.map_or(0.0, |rule| rule.margin),
            self.exact_yield.map_or(0.0, |rule| rule.margin),
            self.standalone_terms.map_or(0.0, |rule| rule.minimum_change),
            self.standalone_terms.map_or(0.0, |rule| rule.increase_cap),
            self.exact_yield
                .and_then(|rule| rule.margin_without_context)
                .unwrap_or(0.0),
            self.right_context.map_or(0.0, |rule| rule.language_weight),
            self.right_context.map_or(0.0, |rule| rule.neural_weight),
            self.right_context.map_or(0.0, |rule| rule.margin),
            self.pronoun_weight,
            self.pronoun_promotion_margin.unwrap_or(0.0),
            self.pronoun_cap,
            self.pronoun_dead_zone,
            self.p2c_lattice_language_weight,
            self.plausibility_weight,
            self.plausibility_promotion_margin,
            self.plausibility_min_gain,
            self.composition_ranker
                .map_or(0.0, |rule| rule.plausibility_prune_gap),
        ];
        if finite
            .iter()
            .any(|value| !value.is_finite() || *value < 0.0)
            || self.plausibility_weight > 8.0
            || self.plausibility_promotion_margin > 64.0
            || self.plausibility_min_gain > 16.0
            || self.plausibility_top_k > ime_model_ort::MAX_PLAUSIBILITY_CANDIDATES
            || self.language_weight > 8.0
            || self.neural_weight > 8.0
            || self.pronoun_weight > 8.0
            || self.pronoun_cap > 16.0
            || self.pronoun_dead_zone > 8.0
            || self
                .pronoun_promotion_margin
                .is_some_and(|margin| margin > 64.0)
            || self.pronoun_swap_bases > 8
            || self.p2c_top_k > 32
            || self.p2c_generate > P2C_BEAM
            || !(1..=32).contains(&self.p2c_lattice_width)
            || self.p2c_lattice_language_weight > 8.0
            || self
                .neural_override_margin
                .is_some_and(|margin| margin > 64.0)
            || self.alternative_window.is_some_and(|window| window > 64.0)
            || self
                .composition_window
                .is_some_and(|rule| rule.floor > 64.0 || rule.per_syllable > 64.0)
            || self.word_window.is_some_and(|window| window > 64.0)
            || self
                .alternative_order
                .is_some_and(|order| order.margin > 64.0)
            || self
                .single_syllable
                .is_some_and(|rule| rule.margin > 64.0 || rule.p2c_weight > 8.0)
            || self.held_exact.is_some_and(|rule| {
                rule.language_weight > 8.0 || rule.model_weight > 8.0 || rule.margin > 64.0
            })
            || self.standalone_terms.is_some_and(|rule| {
                !(0.0..=12.0).contains(&rule.minimum_change)
                    || !(0.0..=12.0).contains(&rule.increase_cap)
                    || !(1..=16).contains(&rule.edges)
                    || !(1..=8).contains(&rule.results)
            })
            || self.exact_yield.is_some_and(|rule| {
                rule.margin > 64.0
                    || rule
                        .margin_without_context
                        .is_some_and(|margin| margin > 64.0)
                    || !(2..=32).contains(&rule.minimum_syllables_without_context)
            })
            || self.right_context.is_some_and(|rule| {
                rule.language_weight > 8.0 || rule.neural_weight > 8.0 || rule.margin > 64.0
            })
            || self
                .word_first_composition_window
                .is_some_and(|window| window > 64.0)
            || self.composition_limit.is_some_and(|limit| limit > 64)
            || self.composition_ranker.is_some_and(|rule| {
                rule.margin > 64.0
                    || rule.replaced_margin.is_some_and(|margin| margin > 64.0)
                    || rule
                        .single_sentence_maximum_syllables
                        .is_some_and(|maximum| maximum > 32)
                    || rule.plausibility_prune_gap > 16.0
                    || rule
                        .plausibility_prune_threshold
                        .is_some_and(|floor| !floor.is_finite() || !(-16.0..=16.0).contains(&floor))
            })
            || !(1..=16).contains(&self.neural_top_k)
            || self
                .neural_base_k
                .is_some_and(|base| base == 0 || base > self.neural_top_k)
            || !(2..=512).contains(&self.neural_edge_budget)
            || !(1..=64).contains(&self.neural_context_tokens)
            || self.admission_window > 32.0
            || !(2..=32).contains(&self.exact_minimum_syllables_without_context)
            || !(2..=32).contains(&self.guided_minimum_syllables)
            || !(1..=64).contains(&self.guided_beam_width)
            || !(1..=32).contains(&self.guided_edge_limit)
            || !(1..=32).contains(&self.guided_top_k)
            || self.substitution_bases > 8
            || self.substitution_alternates > 32
            || self.substitution_second > 16
        {
            return Err("invalid language decision parameters");
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Primary,
    Recall,
    Guided,
    Substitution,
    /// A scored candidate with one pronoun swapped (他/她/它).
    Pronoun,
    /// A sentence the pinyin-to-character lattice proposed (docs/112).
    P2c,
}

impl Source {
    /// Position in the decision ranker's source features.
    fn index(self) -> usize {
        match self {
            Self::Primary => 0,
            Self::Recall => 1,
            Self::Guided => 2,
            Self::Substitution => 3,
            Self::Pronoun => 4,
            // No source feature of its own: all source indicators zero.
            Self::P2c => 5,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Recall => "recall",
            Self::Guided => "guided",
            Self::Substitution => "substitution",
            Self::Pronoun => "pronoun",
            Self::P2c => "p2c",
        }
    }
}

#[derive(Clone, Debug)]
struct Scored {
    candidate: Candidate,
    source: Source,
    primary_rank: Option<usize>,
    lexical: f64,
    language: f64,
    association: f64,
    unknown: bool,
    /// Multi-syllable word coverage of the surface's best-scoring segmentation.
    covered: usize,
    /// Neural character language model log probability (0 when the model is not used).
    neural: f64,
    /// Pronoun agreement penalty, at most 0 (0 without pronouns or when not computed).
    pronoun: f64,
    /// Conditional pinyin-to-character log probability and floored characters; `None` for
    /// candidates of another segmentation or when the model did not run.
    p2c: Option<(f64, usize)>,
    /// Sum of the lattice (non-autoregressive) log probabilities of the characters, for candidates
    /// of the decoder first's segmentation when the lattice ran.
    lattice: Option<f64>,
    /// The right-to-left model's log probability of the candidates `p2c` scored (when the
    /// generation ships that model).
    p2c_r2l: Option<f64>,
}

impl Scored {
    fn combined(&self, parameters: &Parameters) -> f64 {
        self.listing(parameters) + parameters.pronoun_weight * self.pronoun
    }
    /// The decision scale without the pronoun agreement term: the pronoun evidence only chooses
    /// the first, so the other homepage rows (a pronoun variant such as the replaced 他怀上了
    /// among them) are admitted and ordered as before.
    fn listing(&self, parameters: &Parameters) -> f64 {
        self.lexical
            + parameters.language_weight * self.language
            + parameters.association_weight * self.association
            + parameters.neural_weight * self.neural
    }
    fn covered(&self) -> usize {
        self.covered
    }
}

pub(crate) struct Request<'a> {
    pub lexicon: &'a Lexicon,
    pub raw_pinyin: &'a str,
    pub context: &'a str,
    pub exact_resolution: bool,
    pub minimum_syllables: usize,
    pub product_limit: usize,
}

/// Decisions an earlier evidence layer made in this request, which this layer must keep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Locks {
    /// A rule layer changed the first candidate after the baseline build.
    pub first: bool,
    /// The display-admission layer deliberately limited the complete homepage.
    pub homepage: bool,
}

/// How the decision ranker scored the judged candidates, for the layers after the decision
/// (docs/146).
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RankerView {
    /// The text the decision put first.
    pub first: String,
    /// How far below that first the ranker scores each judged text (negative when above it).
    pub gaps: HashMap<String, f64>,
    /// Distilled phrase plausibility scores of multi-word composed candidates (docs/164).
    pub plausibility: HashMap<String, f64>,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Outcome {
    pub promoted: Option<(String, String)>,
    pub admitted: Vec<String>,
    pub dropped: Vec<String>,
    pub reordered: bool,
    /// The one-syllable rule moved its best character first (docs/130).
    pub single_syllable: bool,
    /// The held word-list rule moved its best word first (docs/132).
    pub held_exact: bool,
    /// The first of a judged decoded request comes from outside the primary rows: its lead on the
    /// decision scale over the best primary row (docs/143).
    pub outside_lead: Option<f64>,
    /// That first ends with one character that cannot stand alone as a word (候选|资).
    pub outside_stranded: bool,
    /// That first's own language score (docs/147).
    pub outside_language: Option<f64>,
    /// The ranker's scores against the first, when it judged the request and a later layer reads
    /// them (`composition_ranker`).
    pub ranker: Option<RankerView>,
}

impl Outcome {
    pub(crate) fn changed(&self) -> bool {
        self.promoted.is_some()
            || !self.admitted.is_empty()
            || !self.dropped.is_empty()
            || self.reordered
    }
}

pub(crate) fn han(character: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&character) || ('\u{4e00}'..='\u{9fff}').contains(&character)
}

pub(crate) fn context_has_han_tail(context: &str) -> bool {
    context.chars().next_back().is_some_and(han)
}

/// One dictionary entry of the whole reading (not a composed path).
fn whole_entry(candidate: &Candidate) -> bool {
    candidate.terms.len() == 1 && candidate.terms[0] == candidate.term
}

/// Which complete rows of the request are dictionary entries of the whole reading, with the
/// entry's trust (docs/149).
#[derive(Debug, Default)]
struct EntryFacts {
    /// Composed rows scored as their own entry (experiment `CNIME_TEST_ENTRY_SCORE`, not adopted).
    scored: HashMap<String, bool>,
    /// Every complete row whose text is an entry, whatever its representation (the composed-rows
    /// part of the yield rule, `ExactYield::composed_rows_minimum_syllables`).
    whole: HashMap<String, bool>,
}

/// The rule's minimum syllables for composed rows against an entry first (docs/149), unless the
/// test endpoint turned the rule off (`CNIME_TEST_ENTRY_YIELD_RULE_OFF`).
fn composed_rows_minimum(parameters: &Parameters) -> Option<usize> {
    parameters
        .exact_yield
        .and_then(|rule| rule.composed_rows_minimum_syllables)
        .filter(|_| !crate::ENTRY_YIELD_RULE_OFF.load(std::sync::atomic::Ordering::Relaxed))
}

/// Whether `challenger`, a composed text, may not replace the first `base` of an exact input.
/// The yield rule for composed rows (docs/149, `ExactYield::composed_rows_minimum_syllables`): when
/// the base's text is a trusted entry of the whole reading and the input is long enough, the
/// docs/147 yield rule applies — never without a Han context; after one only with the rule's lead
/// on the decision scale and the challenger's own language score per syllable at the trusted
/// floor. Experiment `CNIME_TEST_ENTRY_HOLDS` (C, not adopted): never without a Han context when
/// the base is a trusted entry in its own representation (or scored as one).
fn entry_holds(
    context: &str,
    base: &Scored,
    challenger: &Scored,
    facts: &EntryFacts,
    parameters: &Parameters,
) -> bool {
    let term = &challenger.candidate.term;
    if whole_entry(&challenger.candidate)
        || facts.scored.contains_key(term)
        || facts.whole.contains_key(term)
    {
        return false;
    }
    let han_context = context_has_han_tail(context);
    let base_trusted_entry = (whole_entry(&base.candidate)
        && base.candidate.source_role.is_trusted())
        || facts.scored.get(&base.candidate.term) == Some(&true);
    if crate::ENTRY_HOLDS.load(std::sync::atomic::Ordering::Relaxed)
        && !han_context
        && base_trusted_entry
    {
        return true;
    }
    if let Some(minimum) = composed_rows_minimum(parameters)
        && facts.whole.get(&base.candidate.term) == Some(&true)
        && base.candidate.lexical_coverage.total_syllables >= minimum
    {
        if !han_context {
            return true;
        }
        let Some(rule) = parameters.exact_yield else {
            return false;
        };
        let lead = challenger.combined(parameters) - base.combined(parameters);
        let syllables = challenger.candidate.lexical_coverage.total_syllables.max(1) as f64;
        let fluent = rule
            .fluency
            .is_none_or(|fluency| challenger.language / syllables >= fluency.trusted);
        return !(lead >= rule.margin && fluent);
    }
    false
}

/// Same-length texts that differ only within their first two characters.
fn head_only_substitution(base: &str, challenger: &str) -> bool {
    let (base, challenger) = (
        base.chars().collect::<Vec<_>>(),
        challenger.chars().collect::<Vec<_>>(),
    );
    base.len() == challenger.len()
        && base.len() > 2
        && base[2..] == challenger[2..]
        && base[..2] != challenger[..2]
}

/// Complete recall paths ordered by lexical score plus language continuation. Each returned
/// candidate carries its own dictionary path score; the language score is never stored in it.
pub(crate) fn guided_recall(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    syllables: &[String],
    parameters: &Parameters,
) -> io::Result<Vec<Candidate>> {
    if syllables.len() < parameters.guided_minimum_syllables {
        return Ok(Vec::new());
    }
    let results = request.lexicon.decode_language_guided(
        syllables,
        request.context,
        scorer,
        LanguageGuidedOptions {
            beam_width: parameters.guided_beam_width,
            edge_limit: parameters.guided_edge_limit,
            language_weight: parameters.guided_language_weight,
            top_k: parameters.guided_top_k,
        },
    )?;
    Ok(results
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
        .collect())
}

/// The dictionary score of one segmentation of a candidate, or `None` when the candidate is not
/// a Han dictionary path for this input.
pub(crate) fn representation_score(
    request: &Request<'_>,
    candidate: &Candidate,
) -> io::Result<Option<f64>> {
    if candidate.term.is_empty()
        || !candidate.term.chars().all(han)
        || candidate.terms.concat() != candidate.term
        || !candidate_reading_matches_raw_pinyin(candidate, request.raw_pinyin)
    {
        return Ok(None);
    }
    Ok(request
        .lexicon
        .path_lexical_score(
            &candidate.terms,
            &candidate.term_pinyin,
            request.minimum_syllables,
        )?
        .map(f64::from))
}

/// Score a surface with its best known segmentation; language and association depend only on
/// the text. Different sources can carry different segmentations of the same text.
fn score(
    best: &HashMap<String, (f64, usize)>,
    scorer: &RequestContinuationScorer<'_>,
    context: &str,
    clause: &str,
    text: &str,
) -> Option<(f64, usize, f64, f64, bool)> {
    let &(lexical, covered) = best.get(text)?;
    let language = scorer.score_after(context, text);
    Some((
        lexical,
        covered,
        language.log_probability,
        scorer.association(text, clause),
        language.unknown_characters,
    ))
}

/// A recalled (not yet admitted) candidate must not rank above an admitted candidate with more
/// word coverage unless it leads that candidate by the fragmentation margin.
fn dominates_better_covered_primary(
    candidate: &Scored,
    scored: &[Scored],
    parameters: &Parameters,
) -> bool {
    candidate.source == Source::Primary
        || scored.iter().all(|other| {
            other.source != Source::Primary
                || other.covered() <= candidate.covered()
                || candidate.combined(parameters) - other.combined(parameters)
                    >= parameters.fragmentation_margin
        })
}

/// Score the best `neural_top_k` candidates by unit-weight n-gram evidence (plus the current
/// first) with the neural model in one call; every other candidate gets the weakest scored value,
/// so it cannot win through the neural term. With `neural_base_k`, only the best base candidates
/// must fit the edge budget and later ones join while the tree stays within it. Returns the scoring
/// tree's candidate characters, or `None` when the request has a single candidate, its required
/// tree exceeds the edge budget, or the model cannot score it.
fn apply_neural(
    model: &dyn NeuralScorer,
    context: &str,
    scored: &mut [Scored],
    parameters: &Parameters,
) -> Option<usize> {
    if scored.len() < 2 {
        return None;
    }
    let evidence = |item: &Scored| {
        item.lexical + item.language + item.association + parameters.pronoun_weight * item.pronoun
    };
    let mut order = (0..scored.len()).collect::<Vec<_>>();
    order.sort_by(|left, right| {
        evidence(&scored[*right])
            .total_cmp(&evidence(&scored[*left]))
            .then_with(|| left.cmp(right))
    });
    let base = parameters
        .neural_base_k
        .map_or(parameters.neural_top_k, |base| {
            base.min(parameters.neural_top_k)
        });
    let mut chosen = order.iter().copied().take(base).collect::<Vec<_>>();
    if !chosen.contains(&0) {
        chosen.push(0);
    }
    let text_prefixes = |index: usize| {
        let text = scored[index].candidate.term.as_str();
        text.char_indices()
            .map(move |(at, character)| &text[..at + character.len_utf8()])
    };
    let mut nodes = chosen
        .iter()
        .flat_map(|index| text_prefixes(*index))
        .collect::<HashSet<_>>();
    if nodes.len() > parameters.neural_edge_budget {
        return None;
    }
    for index in order
        .iter()
        .copied()
        .skip(base)
        .take(parameters.neural_top_k - base)
    {
        let added = text_prefixes(index)
            .filter(|prefix| !nodes.contains(prefix))
            .collect::<Vec<_>>();
        if !chosen.contains(&index) && nodes.len() + added.len() <= parameters.neural_edge_budget {
            nodes.extend(added);
            chosen.push(index);
        }
    }
    chosen.sort_unstable();
    let prefixes = nodes.len();
    let texts = chosen
        .iter()
        .map(|index| scored[*index].candidate.term.as_str())
        .collect::<Vec<_>>();
    let values = model.score(context, &texts, parameters.neural_context_tokens)?;
    if values.len() != chosen.len() || values.iter().any(|value| !value.is_finite()) {
        return None;
    }
    let floor = values.iter().copied().fold(f64::INFINITY, f64::min);
    for item in scored.iter_mut() {
        item.neural = floor;
    }
    for (index, value) in chosen.into_iter().zip(values) {
        scored[index].neural = value;
    }
    Some(prefixes)
}

/// Whether the pinyin-to-character model floored the first only for a reading its homophone sets
/// lack (docs/133): some character got the floor, yet every character is in the model's
/// vocabulary and a one-character dictionary entry of its syllable weighing at least
/// `P2C_GAP_MINIMUM_WEIGHT`. The dictionary's tolerated misreadings (束 for su in 结束) are no such
/// entry and a character outside the vocabulary keeps its floor, so the model still judges both.
fn p2c_cannot_judge(
    request: &Request<'_>,
    model: &dyn P2cScorer,
    first: &Scored,
) -> io::Result<bool> {
    if first.p2c.is_none_or(|(_, floored)| floored == 0)
        || !model.knows_characters(&first.candidate.term)
    {
        return Ok(false);
    }
    let characters = first.candidate.term.chars().collect::<Vec<_>>();
    let syllables = first
        .candidate
        .pinyin
        .split_ascii_whitespace()
        .collect::<Vec<_>>();
    if characters.len() != syllables.len() {
        return Ok(false);
    }
    for (character, syllable) in characters.into_iter().zip(syllables) {
        let mut buffer = [0; 4];
        let weight = request
            .lexicon
            .term_weight(character.encode_utf8(&mut buffer), syllable)?;
        if weight.is_none_or(|weight| weight < P2C_GAP_MINIMUM_WEIGHT) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Score the decoder first and the best `p2c_top_k` candidates of its segmentation (same reading,
/// by unit-weight n-gram evidence) with the conditional pinyin-to-character model in one call.
/// Candidates of other segmentations stay unscored: the model is conditioned on the syllables, so
/// a different split is not comparable (bei du o fen makes 被度哦分 easy). Returns how many were
/// scored, or `None` when the model could not run.
fn apply_p2c(
    model: &dyn P2cScorer,
    context: &str,
    scored: &mut [Scored],
    parameters: &Parameters,
) -> Option<usize> {
    let reading = scored.first()?.candidate.pinyin.clone();
    let syllables = reading.split_ascii_whitespace().collect::<Vec<_>>();
    let span = syllables.len();
    if span == 0 || span > 16 {
        return None;
    }
    let evidence = |item: &Scored| {
        item.lexical + item.language + item.association + parameters.pronoun_weight * item.pronoun
    };
    let same = |index: &usize| {
        let item = &scored[*index];
        item.candidate.pinyin == reading && item.candidate.term.chars().count() == span
    };
    // Lattice sentences always take part (their best evidence is this score), then the best of
    // the others by the n-gram evidence.
    let generated = (1..scored.len())
        .filter(|index| same(index) && scored[*index].source == Source::P2c)
        .collect::<Vec<_>>();
    let mut order = (1..scored.len())
        .filter(|index| same(index) && scored[*index].source != Source::P2c)
        .collect::<Vec<_>>();
    order.sort_by(|left, right| {
        evidence(&scored[*right])
            .total_cmp(&evidence(&scored[*left]))
            .then_with(|| left.cmp(right))
    });
    let mut chosen = vec![0];
    chosen.extend(generated);
    chosen.extend(order);
    chosen.truncate(parameters.p2c_top_k.max(1));
    chosen.sort_unstable();
    let texts = chosen
        .iter()
        .map(|index| scored[*index].candidate.term.as_str())
        .collect::<Vec<_>>();
    let values = model.score(context, &syllables, &texts)?;
    if values.len() != chosen.len() || values.iter().any(|(value, _)| !value.is_finite()) {
        return None;
    }
    // The right-to-left model scores the same candidates; it is optional.
    let reverse = model
        .score_reverse(context, &syllables, &texts)
        .filter(|reverse| {
            reverse.len() == chosen.len() && reverse.iter().all(|(value, _)| value.is_finite())
        });
    for (position, (index, value)) in chosen.iter().zip(values).enumerate() {
        scored[*index].p2c = Some(value);
        scored[*index].p2c_r2l = reverse.as_ref().map(|reverse| reverse[position].0);
    }
    Some(chosen.len())
}

/// B2 (docs/112): the pinyin-to-character lattice of the decoder first's segmentation keeps the
/// best characters of every syllable; joined by their lattice log probability plus the weighted
/// character 4-gram (a beam of `P2C_BEAM`), the best `p2c_generate` sentences join the pool as
/// `Source::P2c` when the lexicon can split them into dictionary words of that reading. They are
/// re-scored from the lexicon like every other source and become first only through the
/// ordinary rules or the decision ranker.
#[allow(clippy::too_many_arguments)]
fn generate_p2c_candidates(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    clause: &str,
    syllables: &[String],
    lattice: &[Vec<(char, f64)>],
    primary: &[ProductDecodeCandidate],
    best: &mut HashMap<String, (f64, usize)>,
    scored: &mut Vec<Scored>,
    vetoed: &HashSet<u64>,
    parameters: &Parameters,
) -> io::Result<()> {
    let syllables = syllables.iter().map(String::as_str).collect::<Vec<_>>();
    let mut beams = vec![(String::new(), 0.0_f64)];
    for options in lattice {
        let mut expanded = Vec::with_capacity(beams.len() * parameters.p2c_lattice_width);
        for (prefix, value) in &beams {
            let history = format!("{}{prefix}", request.context);
            for (character, lattice_value) in options.iter().take(parameters.p2c_lattice_width) {
                let next = scorer.score_after(&history, character.encode_utf8(&mut [0; 4]));
                expanded.push((
                    format!("{prefix}{character}"),
                    value
                        + lattice_value
                        + parameters.p2c_lattice_language_weight * next.log_probability,
                ));
            }
        }
        expanded.sort_by(|left, right| {
            right
                .1
                .total_cmp(&left.1)
                .then_with(|| left.0.cmp(&right.0))
        });
        expanded.truncate(P2C_BEAM);
        beams = expanded;
    }
    let mut known = primary
        .iter()
        .map(|choice| choice.candidate.term.clone())
        .chain(scored.iter().map(|item| item.candidate.term.clone()))
        .collect::<HashSet<_>>();
    let mut weights = WeightCache::new();
    for (text, _) in beams.into_iter().take(parameters.p2c_generate) {
        if known.contains(&text) {
            continue;
        }
        let Some(variant) = split_into_words(request.lexicon, &text, &syllables, &mut weights)?
        else {
            continue;
        };
        admit_substitution(
            request,
            scorer,
            clause,
            best,
            scored,
            &mut known,
            &mut weights,
            vetoed,
            variant,
            Source::P2c,
        )?;
    }
    Ok(())
}

/// The lattice of the decoder first's segmentation: its syllables and, per position, every
/// character of the homophone set with its log probability (descending).
fn first_lattice(
    model: &dyn P2cScorer,
    context: &str,
    scored: &[Scored],
) -> Option<(Vec<String>, Lattice)> {
    let syllables = scored
        .first()?
        .candidate
        .pinyin
        .split_ascii_whitespace()
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if syllables.is_empty() || syllables.len() > 16 {
        return None;
    }
    let readings = syllables.iter().map(String::as_str).collect::<Vec<_>>();
    let positions = model.lattice(context, &readings)?;
    (positions.len() == syllables.len() && positions.iter().all(|options| !options.is_empty()))
        .then_some((syllables, positions))
}

/// Lattice score of every candidate of the decoder first's segmentation: the sum of its
/// characters' lattice log probabilities, the floor of the scoring model for a character outside
/// its position's homophone set.
fn apply_lattice(syllables: &[String], positions: &[Vec<(char, f64)>], scored: &mut [Scored]) {
    let reading = syllables.join(" ");
    let tables = positions
        .iter()
        .map(|options| options.iter().copied().collect::<HashMap<_, _>>())
        .collect::<Vec<_>>();
    for item in scored.iter_mut() {
        if item.candidate.pinyin != reading || item.candidate.term.chars().count() != tables.len() {
            continue;
        }
        item.lattice = Some(
            item.candidate
                .term
                .chars()
                .zip(&tables)
                .map(|(character, table)| table.get(&character).copied().unwrap_or(LATTICE_FLOOR))
                .sum(),
        );
    }
}

/// A dictionary path of `text` read as `syllables`: the fewest terms (longer dictionary words),
/// ties to the larger summed log weight; `None` when some character has no entry of its reading.
fn split_into_words(
    lexicon: &Lexicon,
    text: &str,
    syllables: &[&str],
    weights: &mut WeightCache,
) -> io::Result<Option<Candidate>> {
    let characters = text.chars().collect::<Vec<_>>();
    let span = characters.len();
    if span != syllables.len() {
        return Ok(None);
    }
    // For each prefix length: (terms, negative summed log weight, start of the last term).
    let mut paths = vec![None::<(usize, f64, usize)>; span + 1];
    paths[0] = Some((0, 0.0, 0));
    for end in 1..=span {
        for start in end.saturating_sub(P2C_MAX_TERM)..end {
            let Some((terms, cost, _)) = paths[start] else {
                continue;
            };
            let term = characters[start..end].iter().collect::<String>();
            let reading = syllables[start..end].join(" ");
            let key = (term, reading);
            let weight = match weights.get(&key) {
                Some(weight) => *weight,
                None => {
                    let weight = lexicon.term_weight(&key.0, &key.1)?;
                    weights.insert(key, weight);
                    weight
                }
            };
            let Some(weight) = weight else {
                continue;
            };
            let path = (terms + 1, cost - f64::from(weight.max(1.0e-4)).ln(), start);
            if paths[end].is_none_or(|current| {
                path.0 < current.0 || (path.0 == current.0 && path.1 < current.1)
            }) {
                paths[end] = Some(path);
            }
        }
    }
    if paths[span].is_none() {
        return Ok(None);
    }
    let (mut terms, mut readings) = (Vec::new(), Vec::new());
    let mut end = span;
    while end > 0 {
        let (_, _, start) = paths[end].expect("every reached prefix has a path");
        terms.push(characters[start..end].iter().collect::<String>());
        readings.push(syllables[start..end].join(" "));
        end = start;
    }
    terms.reverse();
    readings.reverse();
    let covered = readings
        .iter()
        .map(|reading| reading.split_ascii_whitespace().count())
        .filter(|count| *count > 1)
        .sum();
    let pinyin = syllables.join(" ");
    Ok(Some(Candidate {
        stable_id: stable_candidate_id(text, &pinyin),
        term: text.to_owned(),
        pinyin,
        weight: 0.0,
        score_kind: CandidateScoreKind::DecoderLogScore,
        source_role: LexiconLayerRole::Trusted,
        lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
            covered_syllables: covered,
            total_syllables: span,
        },
        terms,
        term_pinyin: readings,
    }))
}

/// Entry weights read during one request, keyed by (term, reading).
type WeightCache = HashMap<(String, String), Option<f32>>;

/// The bounded beams can drop a path that differs from a kept one by a single homophone word
/// (validation: 82% of non-Traditional recall misses were within two characters of a scored
/// candidate). Variants of the best-scored complete candidates replace one word, then two, by
/// other dictionary words of the same reading. Each variant is re-scored from the lexicon like
/// every other source and still has to win through the ordinary promotion and admission margins.
#[allow(clippy::too_many_arguments)]
fn expand_homophone_substitutions(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    clause: &str,
    primary: &[ProductDecodeCandidate],
    best: &mut HashMap<String, (f64, usize)>,
    scored: &mut Vec<Scored>,
    vetoed: &HashSet<u64>,
    parameters: &Parameters,
) -> io::Result<()> {
    if parameters.substitution_bases == 0 || parameters.substitution_alternates == 0 {
        return Ok(());
    }
    let mut known = scored
        .iter()
        .map(|item| item.candidate.term.clone())
        .chain(primary.iter().map(|choice| choice.candidate.term.clone()))
        .collect::<HashSet<_>>();
    let mut alternates = HashMap::<String, Vec<String>>::new();
    let mut weights = WeightCache::new();
    let bases = descending(scored, parameters, |item| item.combined(parameters))
        .into_iter()
        .filter(|index| !scored[*index].unknown)
        .take(parameters.substitution_bases)
        .map(|index| scored[index].candidate.clone())
        .collect::<Vec<_>>();
    let mut singles = Vec::<usize>::new();
    for base in &bases {
        for variant in
            substitute_one_word(request, base, &mut alternates, &mut weights, parameters)?
        {
            if let Some(index) = admit_substitution(
                request,
                scorer,
                clause,
                best,
                scored,
                &mut known,
                &mut weights,
                vetoed,
                variant,
                Source::Substitution,
            )? {
                singles.push(index);
            }
        }
    }
    singles.sort_by(|left, right| {
        scored[*right]
            .combined(parameters)
            .total_cmp(&scored[*left].combined(parameters))
            .then_with(|| left.cmp(right))
    });
    let seeds = singles
        .into_iter()
        .filter(|index| !scored[*index].unknown)
        .take(parameters.substitution_second)
        .map(|index| scored[index].candidate.clone())
        .collect::<Vec<_>>();
    for seed in &seeds {
        for variant in
            substitute_one_word(request, seed, &mut alternates, &mut weights, parameters)?
        {
            admit_substitution(
                request,
                scorer,
                clause,
                best,
                scored,
                &mut known,
                &mut weights,
                vetoed,
                variant,
                Source::Substitution,
            )?;
        }
    }
    Ok(())
}

/// Every path that replaces exactly one word of `base` by another dictionary word of the same
/// reading. Alternatives come in dictionary-weight order; their weights seed the request cache.
fn substitute_one_word(
    request: &Request<'_>,
    base: &Candidate,
    alternates: &mut HashMap<String, Vec<String>>,
    weights: &mut WeightCache,
    parameters: &Parameters,
) -> io::Result<Vec<Candidate>> {
    let mut variants = Vec::new();
    if base.terms.len() != base.term_pinyin.len() {
        return Ok(variants);
    }
    for (position, reading) in base.term_pinyin.iter().enumerate() {
        if !alternates.contains_key(reading) {
            let syllables = reading.split_ascii_whitespace().count();
            let mut terms = Vec::new();
            // Entries of one reading are stored in descending weight order, so the first
            // occurrence of a term carries its largest weight.
            for entry in request
                .lexicon
                .query_dictionary_key(reading, parameters.substitution_alternates + 1)?
            {
                weights
                    .entry((entry.term.clone(), reading.clone()))
                    .or_insert(Some(entry.weight));
                if entry.term.chars().count() == syllables
                    && entry.term.chars().all(han)
                    && !terms.contains(&entry.term)
                {
                    terms.push(entry.term);
                }
            }
            alternates.insert(reading.clone(), terms);
        }
        for term in alternates[reading]
            .iter()
            .filter(|term| **term != base.terms[position])
            .take(parameters.substitution_alternates)
        {
            let mut terms = base.terms.clone();
            terms[position] = term.clone();
            let text = terms.concat();
            variants.push(Candidate {
                stable_id: stable_candidate_id(&text, &base.pinyin),
                term: text,
                pinyin: base.pinyin.clone(),
                weight: 0.0,
                score_kind: CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: base.lexical_coverage,
                terms,
                term_pinyin: base.term_pinyin.clone(),
            });
        }
    }
    Ok(variants)
}

/// Score a substitution variant like any recalled path and add it; returns its index.
#[allow(clippy::too_many_arguments)]
fn admit_substitution(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    clause: &str,
    best: &mut HashMap<String, (f64, usize)>,
    scored: &mut Vec<Scored>,
    known: &mut HashSet<String>,
    weights: &mut WeightCache,
    vetoed: &HashSet<u64>,
    variant: Candidate,
    source: Source,
) -> io::Result<Option<usize>> {
    if vetoed.contains(&variant.stable_id)
        || known.contains(&variant.term)
        || !variant.term.chars().all(han)
        || variant.terms.concat() != variant.term
        || !candidate_reading_matches_raw_pinyin(&variant, request.raw_pinyin)
    {
        return Ok(None);
    }
    known.insert(variant.term.clone());
    let lexicon = request.lexicon;
    let Some(lexical) = lexicon.path_lexical_score_with(
        &variant.terms,
        &variant.term_pinyin,
        request.minimum_syllables,
        |term, reading| {
            let key = (term.to_owned(), reading.to_owned());
            if let Some(weight) = weights.get(&key) {
                return Ok(*weight);
            }
            let weight = lexicon.term_weight(term, reading)?;
            weights.insert(key, weight);
            Ok(weight)
        },
    )?
    else {
        return Ok(None);
    };
    best.entry(variant.term.clone()).or_insert((
        f64::from(lexical),
        variant.lexical_coverage.covered_syllables,
    ));
    let Some((lexical, covered, language, association, unknown)) =
        score(best, scorer, request.context, clause, &variant.term)
    else {
        return Ok(None);
    };
    scored.push(Scored {
        candidate: variant,
        source,
        primary_rank: None,
        lexical,
        language,
        association,
        unknown,
        covered,
        neural: 0.0,
        pronoun: 0.0,
        p2c: None,
        lattice: None,
        p2c_r2l: None,
    });
    Ok(Some(scored.len() - 1))
}

/// Pronoun agreement (`pronoun_agreement.rs`): every scored candidate gets its penalty; with
/// `swaps`, the best-scored candidates' pronoun variants join the pool like other recalled paths
/// (re-read from the lexicon, still subject to every admission margin), so the evidence can pick
/// 她怀上了 even when the beams only kept 他怀上了.
#[allow(clippy::too_many_arguments)]
fn apply_pronoun_agreement(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    clause: &str,
    primary: &[ProductDecodeCandidate],
    best: &mut HashMap<String, (f64, usize)>,
    scored: &mut Vec<Scored>,
    vetoed: &HashSet<u64>,
    parameters: &Parameters,
    swaps: bool,
) -> io::Result<()> {
    let mut cache = pronoun_agreement::SwapCache::new();
    let mut positions = Vec::with_capacity(scored.len());
    for item in scored.iter_mut() {
        let found = pronoun_agreement::pronoun_positions(
            request.lexicon,
            request.context,
            &item.candidate,
            &mut cache,
        )?;
        item.pronoun = pronoun_agreement::penalty(
            scorer,
            request.context,
            &item.candidate.term,
            &found,
            parameters.pronoun_dead_zone,
            parameters.pronoun_cap,
            &mut cache,
        );
        positions.push(found);
    }
    if !swaps || parameters.pronoun_swap_bases == 0 {
        return Ok(());
    }
    let mut known = scored
        .iter()
        .map(|item| item.candidate.term.clone())
        .chain(primary.iter().map(|choice| choice.candidate.term.clone()))
        .collect::<HashSet<_>>();
    let mut weights = WeightCache::new();
    let bases = descending(scored, parameters, |item| item.combined(parameters))
        .into_iter()
        .filter(|index| !scored[*index].unknown && !positions[*index].is_empty())
        .take(parameters.pronoun_swap_bases)
        .collect::<Vec<_>>();
    for base in bases {
        let variants =
            pronoun_agreement::swapped_variants(&scored[base].candidate, &positions[base]);
        for variant in variants {
            if let Some(index) = admit_substitution(
                request,
                scorer,
                clause,
                best,
                scored,
                &mut known,
                &mut weights,
                vetoed,
                variant,
                Source::Pronoun,
            )? {
                let found = pronoun_agreement::pronoun_positions(
                    request.lexicon,
                    request.context,
                    &scored[index].candidate,
                    &mut cache,
                )?;
                scored[index].pronoun = pronoun_agreement::penalty(
                    scorer,
                    request.context,
                    &scored[index].candidate.term,
                    &found,
                    parameters.pronoun_dead_zone,
                    parameters.pronoun_cap,
                    &mut cache,
                );
            }
        }
    }
    Ok(())
}

/// A lone ta after a Han context (the homophone list of one syllable): its 他/她/它 rows are
/// compared on the decision scale with the agreement evidence of the context (no neural call),
/// and the best moves to the front when it leads the dictionary first by the pronoun margin.
fn decide_lone_pronoun(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    primary: &mut Vec<ProductDecodeCandidate>,
    locks: Locks,
    parameters: &Parameters,
    trace: Option<&mut String>,
) -> io::Result<Outcome> {
    let mut outcome = Outcome::default();
    let full = request.raw_pinyin.len();
    let lone = |choice: &ProductDecodeCandidate| lone_pronoun(choice, full);
    let Some(margin) = parameters.pronoun_promotion_margin else {
        return Ok(outcome);
    };
    if parameters.pronoun_weight <= 0.0
        || !request.exact_resolution
        || locks.first
        || locks.homepage
        || !context_has_han_tail(request.context)
        || !primary.first().is_some_and(lone)
    {
        return Ok(outcome);
    }
    let left = request.context.chars().collect::<Vec<_>>();
    let Some(evidence) = pronoun_agreement::evidence(scorer, &left, &[]) else {
        return Ok(outcome);
    };
    let strongest = evidence.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let mut rows = Vec::new();
    for (rank, choice) in primary.iter().enumerate() {
        if !lone(choice) {
            continue;
        }
        let Some(lexical) = representation_score(request, &choice.candidate)? else {
            continue;
        };
        let language = scorer.score_after(request.context, &choice.candidate.term);
        if language.unknown_characters {
            continue;
        }
        let class = choice
            .candidate
            .term
            .chars()
            .next()
            .and_then(pronoun_agreement::pronoun_index)
            .unwrap_or(0);
        let pronoun = pronoun_agreement::position_penalty(
            evidence[class] - strongest,
            parameters.pronoun_dead_zone,
            parameters.pronoun_cap,
        );
        let score = lexical
            + parameters.language_weight * language.log_probability
            + parameters.pronoun_weight * pronoun;
        rows.push((rank, lexical, language.log_probability, pronoun, score));
    }
    if let Some(trace) = trace {
        *trace = serde_json::json!({
            "raw": request.raw_pinyin,
            "context": request.context,
            "exact": request.exact_resolution,
            "lone_pronoun": true,
            "primary": primary.iter().map(|choice| serde_json::json!({
                "text": choice.candidate.term, "consumed": choice.consumed_input_bytes})).collect::<Vec<_>>(),
            "candidates": rows.iter().map(|(rank, lexical, language, pronoun, _)| serde_json::json!({
                "text": primary[*rank].candidate.term,
                "source": "primary",
                "primary_rank": rank,
                "lexical": lexical,
                "language": language,
                "association": 0.0,
                "unknown": false,
                "covered": 1,
                "neural": 0.0,
                "pronoun": pronoun,
                "terms": 1,
            })).collect::<Vec<_>>(),
        })
        .to_string();
    }
    let Some(&(_, _, _, first_pronoun, first)) = rows.iter().find(|row| row.0 == 0) else {
        return Ok(outcome);
    };
    // Only a pronoun the agreement evidence supports over the first may move ahead of it.
    let Some(&(rank, _, _, _, score)) = rows
        .iter()
        .filter(|row| row.0 == 0 || row.3 > first_pronoun)
        .max_by(|left, right| {
            left.4
                .total_cmp(&right.4)
                .then_with(|| right.0.cmp(&left.0))
        })
    else {
        return Ok(outcome);
    };
    if rank != 0 && score - first >= margin {
        outcome.promoted = Some((
            primary[0].candidate.term.clone(),
            primary[rank].candidate.term.clone(),
        ));
        let moved = primary.remove(rank);
        primary.insert(0, moved);
        outcome.reordered = true;
    }
    Ok(outcome)
}

/// A complete row that is one pronoun character (他/她/它).
fn lone_pronoun(choice: &ProductDecodeCandidate, full: usize) -> bool {
    let mut characters = choice.candidate.term.chars();
    choice.consumed_input_bytes == full
        && characters
            .next()
            .and_then(pronoun_agreement::pronoun_index)
            .is_some()
        && characters.next().is_none()
}

/// A one-syllable input after a Han context (docs/130): its homophone characters are compared on
/// the decision scale after the context and the converted prefix (the dictionary score plus the
/// language and association evidence, and the neural and pinyin-to-character evidence when the
/// rule asks for them), and the best moves to the front when it leads the dictionary first by the
/// rule's margin. The replaced first becomes the second row; the other rows keep their order.
/// With the rule off the comparison is only traced.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn decide_single_syllable(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    primary: &mut Vec<ProductDecodeCandidate>,
    locks: Locks,
    parameters: &Parameters,
    neural: Option<&dyn NeuralScorer>,
    p2c: Option<&dyn P2cScorer>,
    converted_prefix: &str,
    trace: Option<&mut String>,
) -> io::Result<Outcome> {
    let mut outcome = Outcome::default();
    let rule = parameters.single_syllable;
    if rule.is_none() && trace.is_none() {
        return Ok(outcome);
    }
    let full = request.raw_pinyin.len();
    // After a partial selection the next character follows the converted text, not the editor
    // context alone (docs/118: ordering by the editor context alone made the characters worse).
    let context = format!("{}{converted_prefix}", request.context);
    if !request.exact_resolution
        || locks.first
        || locks.homepage
        || !context_has_han_tail(&context)
    {
        return Ok(outcome);
    }
    let clause = crate::character_language::association_clause(&context);
    let mut scored = Vec::<Scored>::new();
    for (rank, choice) in primary.iter().enumerate() {
        let mut characters = choice.candidate.term.chars();
        if choice.consumed_input_bytes != full
            || characters.next().is_none()
            || characters.next().is_some()
        {
            continue;
        }
        let Some(lexical) = representation_score(request, &choice.candidate)? else {
            continue;
        };
        let language = scorer.score_after(&context, &choice.candidate.term);
        scored.push(Scored {
            candidate: choice.candidate.clone(),
            source: Source::Primary,
            primary_rank: Some(rank),
            lexical,
            language: language.log_probability,
            association: scorer.association(&choice.candidate.term, &clause),
            unknown: language.unknown_characters,
            covered: 0,
            neural: 0.0,
            pronoun: 0.0,
            p2c: None,
            lattice: None,
            p2c_r2l: None,
        });
    }
    // The dictionary first must be judged: it is what a challenger has to beat.
    if scored.len() < 2
        || scored
            .first()
            .is_none_or(|first| first.primary_rank != Some(0) || first.unknown)
    {
        return Ok(outcome);
    }
    // The evidence a rule variant may use is computed for the trace as well.
    let tracing = trace.is_some();
    let wants_neural = rule.is_none_or(|rule| rule.neural) && parameters.neural_weight > 0.0;
    let neural_applied = neural
        .filter(|_| wants_neural)
        .and_then(|model| apply_neural(model, &context, &mut scored, parameters))
        .is_some();
    let mut p2c_weight = rule.map_or(0.0, |rule| rule.p2c_weight);
    let p2c_scored = p2c
        .filter(|_| p2c_weight > 0.0 || tracing)
        .and_then(|model| {
            apply_p2c(
                model,
                &context,
                &mut scored,
                &Parameters {
                    p2c_top_k: 32,
                    ..*parameters
                },
            )
        });
    // A dictionary first the model cannot judge (docs/133) is compared without it, or kept.
    let gap = match (parameters.p2c_gap, p2c) {
        (Some(gap), Some(model))
            if p2c_scored.is_some() && p2c_cannot_judge(request, model, &scored[0])? =>
        {
            Some(gap)
        }
        _ => None,
    };
    if gap.is_some() {
        for item in &mut scored {
            item.p2c = None;
        }
        p2c_weight = 0.0;
    }
    let neural_weight = if neural_applied && rule.is_some_and(|rule| rule.neural) {
        parameters.neural_weight
    } else {
        0.0
    };
    let score = |item: &Scored| {
        item.lexical
            + parameters.language_weight * item.language
            + parameters.association_weight * item.association
            + neural_weight * item.neural
            + p2c_weight * item.p2c.map_or(0.0, |(value, _)| value)
    };
    let eligible = |item: &Scored| !item.unknown && (p2c_weight <= 0.0 || item.p2c.is_some());
    let first_score = score(&scored[0]);
    let best = (1..scored.len())
        .filter(|index| eligible(&scored[*index]))
        .max_by(|left, right| {
            score(&scored[*left])
                .total_cmp(&score(&scored[*right]))
                .then_with(|| right.cmp(left))
        });
    let promoted = best.filter(|best| {
        gap != Some(P2cGap::Hold)
            && rule.is_some_and(|rule| score(&scored[*best]) - first_score >= rule.margin)
    });
    if let Some(trace) = trace {
        *trace = serde_json::json!({
            "raw": request.raw_pinyin,
            "context": request.context,
            "converted_prefix": converted_prefix,
            "exact": request.exact_resolution,
            "single_syllable": true,
            "rule": rule,
            "neural_applied": neural_applied,
            "p2c_scored": p2c_scored,
            "p2c_gap": gap,
            "candidates": scored.iter().map(|item| serde_json::json!({
                "text": item.candidate.term,
                "primary_rank": item.primary_rank,
                "lexical": item.lexical,
                "language": item.language,
                "association": item.association,
                "unknown": item.unknown,
                "neural": item.neural,
                "p2c": item.p2c.map(|(value, _)| value),
                "p2c_floored": item.p2c.map(|(_, floored)| floored),
            })).collect::<Vec<_>>(),
            "promoted": promoted.map(|index| scored[index].candidate.term.clone()),
        })
        .to_string();
    }
    let Some(best) = promoted else {
        return Ok(outcome);
    };
    let Some(position) = scored[best].primary_rank else {
        return Ok(outcome);
    };
    let moved = primary.remove(position);
    primary.insert(0, moved);
    outcome.promoted = Some((
        scored[0].candidate.term.clone(),
        scored[best].candidate.term.clone(),
    ));
    outcome.reordered = true;
    outcome.single_syllable = true;
    Ok(outcome)
}

/// Decide the primary complete candidates. Returns what changed; `trace` receives one JSON
/// object with every scored candidate when requested. `converted_prefix` is the text a partial
/// selection already converted; only the one-syllable decision reads it after the context.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn decide(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    primary: &mut Vec<ProductDecodeCandidate>,
    recall: &[Candidate],
    guided: &[Candidate],
    vetoed: &HashSet<u64>,
    locks: Locks,
    parameters: &Parameters,
    neural: Option<&dyn NeuralScorer>,
    p2c: Option<&dyn P2cScorer>,
    converted_prefix: &str,
    trace: Option<&mut String>,
) -> io::Result<Outcome> {
    decide_with_plausibility(
        request,
        scorer,
        primary,
        recall,
        guided,
        vetoed,
        locks,
        parameters,
        neural,
        p2c,
        None,
        converted_prefix,
        trace,
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn decide_with_plausibility(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    primary: &mut Vec<ProductDecodeCandidate>,
    recall: &[Candidate],
    guided: &[Candidate],
    vetoed: &HashSet<u64>,
    locks: Locks,
    parameters: &Parameters,
    neural: Option<&dyn NeuralScorer>,
    p2c: Option<&dyn P2cScorer>,
    plausibility: Option<&dyn PlausibilityScorer>,
    converted_prefix: &str,
    trace: Option<&mut String>,
) -> io::Result<Outcome> {
    let full = request.raw_pinyin.len();
    let mut outcome = Outcome::default();
    let Some(first) = primary.first() else {
        return Ok(outcome);
    };
    let syllables = first.candidate.pinyin.split_ascii_whitespace().count();
    if first.consumed_input_bytes != full {
        return Ok(outcome);
    }
    if syllables < 2 {
        if lone_pronoun(first, full) {
            return decide_lone_pronoun(request, scorer, primary, locks, parameters, trace);
        }
        return decide_single_syllable(
            request,
            scorer,
            primary,
            locks,
            parameters,
            neural,
            p2c,
            converted_prefix,
            trace,
        );
    }
    let held_by_dictionary = request.exact_resolution
        && !context_has_han_tail(request.context)
        && syllables < parameters.exact_minimum_syllables_without_context;
    let clause = crate::character_language::association_clause(request.context);
    let use_pools = !held_by_dictionary && !request.exact_resolution;
    let mut best = HashMap::<String, (f64, usize)>::new();
    let primary_complete = primary
        .iter()
        .filter(|choice| choice.consumed_input_bytes == full)
        .map(|choice| &choice.candidate);
    let pool_candidates = recall
        .iter()
        .chain(guided)
        .filter(|candidate| use_pools && !vetoed.contains(&candidate.stable_id));
    for candidate in primary_complete.chain(pool_candidates) {
        if let Some(lexical) = representation_score(request, candidate)? {
            let covered = candidate.lexical_coverage.covered_syllables;
            best.entry(candidate.term.clone())
                .and_modify(|entry| {
                    if lexical > entry.0 {
                        *entry = (lexical, covered);
                    }
                })
                .or_insert((lexical, covered));
        }
    }
    // The yield rule for composed rows (docs/149) needs to know which complete rows are entries of
    // the whole reading. Experiment `CNIME_TEST_ENTRY_SCORE` (not adopted: it moved firsts among
    // three-syllable entries, 出嫁了 over 出家了): a complete row whose text is itself an entry is
    // also scored as that one entry and keeps the higher of the two scores (捕鱼大作战: 24.44 as the
    // entry, 19.14 as 捕鱼|大|作战); the decision ranker reads such texts as one-term rows.
    let mut entry_facts = EntryFacts::default();
    let entry_score = crate::ENTRY_SCORE.load(std::sync::atomic::Ordering::Relaxed);
    let entry_yield_rule = composed_rows_minimum(parameters).is_some_and(|minimum| syllables >= minimum);
    let composed_rows = primary.iter().any(|choice| {
        choice.consumed_input_bytes == full && choice.candidate.terms.len() >= 2
    });
    if (entry_score || entry_yield_rule) && composed_rows {
        let entries = request
            .lexicon
            .query(request.raw_pinyin, ime_lexicon::MAX_TOP_K)?;
        for choice in primary
            .iter()
            .filter(|choice| choice.consumed_input_bytes == full)
        {
            let candidate = &choice.candidate;
            if !candidate.term.chars().all(han)
                || !candidate_reading_matches_raw_pinyin(candidate, request.raw_pinyin)
            {
                continue;
            }
            let Some(entry) = entries.iter().find(|entry| {
                entry.term == candidate.term && entry.pinyin == candidate.pinyin
            }) else {
                continue;
            };
            let trusted = entry.source_role.is_trusted();
            if entry_yield_rule {
                entry_facts.whole.insert(candidate.term.clone(), trusted);
            }
            if !entry_score || candidate.terms.len() < 2 {
                continue;
            }
            let Some(score) = request.lexicon.path_lexical_score(
                std::slice::from_ref(&candidate.term),
                std::slice::from_ref(&candidate.pinyin),
                request.minimum_syllables,
            )?
            else {
                continue;
            };
            let score = f64::from(score);
            let total = candidate.lexical_coverage.total_syllables;
            let entry = best
                .entry(candidate.term.clone())
                .or_insert((f64::NEG_INFINITY, 0));
            if score > entry.0 {
                *entry = (score, total);
                entry_facts.scored.insert(candidate.term.clone(), trusted);
            }
        }
    }
    let mut scored = Vec::<Scored>::new();
    let mut unscored_complete = Vec::<(usize, ProductDecodeCandidate)>::new();
    for (rank, choice) in primary.iter().enumerate() {
        if choice.consumed_input_bytes != full {
            continue;
        }
        let features = representation_score(request, &choice.candidate)?.and_then(|_| {
            score(
                &best,
                scorer,
                request.context,
                &clause,
                &choice.candidate.term,
            )
        });
        match features {
            Some((lexical, covered, language, association, unknown)) => scored.push(Scored {
                candidate: choice.candidate.clone(),
                source: Source::Primary,
                primary_rank: Some(rank),
                lexical,
                language,
                association,
                unknown,
                covered,
                neural: 0.0,
                pronoun: 0.0,
                p2c: None,
                lattice: None,
                p2c_r2l: None,
            }),
            None => unscored_complete.push((rank, choice.clone())),
        }
    }
    let base_scored = scored
        .first()
        .is_some_and(|first| first.primary_rank == Some(0));
    // An explicitly referenced literal keeps the first choice, like the exact-source layer.
    let literal = primary.iter().any(|choice| {
        choice.consumed_input_bytes == full
            && crate::quantity_syntax::explicit_reference(request.context, &choice.candidate.term)
    });
    let first_locked = locks.first || literal;
    // A held word list is judged only by its own rule (docs/132), when no earlier layer decided it.
    let held_rule = parameters
        .held_exact
        .filter(|_| held_by_dictionary && base_scored && !locks.homepage && !first_locked);
    // Lattice sentences admitted and the wall time of the generation, for the trace only.
    let mut generation_cost = None;
    // The pinyin-to-character lattice of the decoder first's segmentation (B2): it proposes new
    // sentences and scores every candidate of that segmentation for the decision ranker.
    let lattice = if base_scored && use_pools && parameters.p2c_generate > 0 {
        p2c.and_then(|model| first_lattice(model, request.context, &scored))
    } else {
        None
    };
    if base_scored && use_pools {
        let pools = recall
            .iter()
            .map(|candidate| (Source::Recall, candidate))
            .chain(guided.iter().map(|candidate| (Source::Guided, candidate)));
        for (source, candidate) in pools {
            if vetoed.contains(&candidate.stable_id)
                || primary
                    .iter()
                    .any(|choice| choice.candidate.term == candidate.term)
                || scored
                    .iter()
                    .any(|item| item.candidate.term == candidate.term)
                || representation_score(request, candidate)?.is_none()
            {
                continue;
            }
            if let Some((lexical, covered, language, association, unknown)) =
                score(&best, scorer, request.context, &clause, &candidate.term)
            {
                scored.push(Scored {
                    candidate: candidate.clone(),
                    source,
                    primary_rank: None,
                    lexical,
                    language,
                    association,
                    unknown,
                    covered,
                    neural: 0.0,
                    pronoun: 0.0,
                    p2c: None,
                    lattice: None,
                    p2c_r2l: None,
                });
            }
        }
        expand_homophone_substitutions(
            request,
            scorer,
            &clause,
            primary,
            &mut best,
            &mut scored,
            vetoed,
            parameters,
        )?;
        if let Some((syllables, positions)) = &lattice {
            let started = std::time::Instant::now();
            let before = scored.len();
            generate_p2c_candidates(
                request,
                scorer,
                &clause,
                syllables,
                positions,
                primary,
                &mut best,
                &mut scored,
                vetoed,
                parameters,
            )?;
            generation_cost = Some((scored.len() - before, started.elapsed().as_micros()));
        }
    }
    // Pronoun agreement penalties (also traced with a zero weight); pronoun variants of the best
    // candidates join the pool only when the evidence takes part and the model has its section.
    if (parameters.pronoun_weight > 0.0 || trace.is_some()) && scorer.has_pronoun_model() {
        apply_pronoun_agreement(
            request,
            scorer,
            &clause,
            primary,
            &mut best,
            &mut scored,
            vetoed,
            parameters,
            base_scored && use_pools && parameters.pronoun_weight > 0.0,
        )?;
    }
    // Neural evidence for the best candidates by the n-gram features; without a usable model the
    // n-gram-only parameters apply, so a missing or failing model keeps the previous behavior.
    // With the model, an optional guard lets the n-gram-only decision keep its first choice.
    let ngram_only = Parameters {
        language_weight: DEFAULT_PARAMETERS.language_weight,
        promotion_margin: DEFAULT_PARAMETERS.promotion_margin,
        neural_weight: 0.0,
        ..*parameters
    };
    let requested = parameters;
    let mut parameters = parameters;
    let mut neural_applied = false;
    // Scoring-tree size and wall time of the neural call, for the trace only.
    let mut neural_cost = None;
    if parameters.neural_weight > 0.0 {
        if let Some(model) = neural.filter(|_| {
            base_scored && (!held_by_dictionary || held_rule.is_some()) && !locks.homepage
        }) {
            let started = std::time::Instant::now();
            let prefixes = apply_neural(model, request.context, &mut scored, parameters);
            neural_cost = Some((prefixes, started.elapsed().as_micros()));
            neural_applied = prefixes.is_some();
        }
        if !neural_applied {
            parameters = &ngram_only;
        }
    }
    let guard =
        (neural_applied && parameters.neural_override_margin.is_some()).then_some(&ngram_only);
    // Conditional pinyin-to-character scores of the first's segmentation; the trace records
    // them, and only the decision ranker reads them.
    let mut p2c_cost = None;
    if let Some((syllables, positions)) = &lattice {
        apply_lattice(syllables, positions, &mut scored);
    }
    let p2c = p2c.filter(|_| {
        requested.p2c_top_k > 0
            && base_scored
            && (!held_by_dictionary || held_rule.is_some())
            && !locks.homepage
    });
    if let Some(model) = p2c {
        let started = std::time::Instant::now();
        let scored_count = apply_p2c(model, request.context, &mut scored, requested);
        p2c_cost = Some((scored_count, started.elapsed().as_micros()));
    }
    // A first the model cannot judge (docs/133): the request is decided as if it had not run.
    let mut p2c_abstained = false;
    if let (Some(_), Some(model)) = (requested.p2c_gap, p2c)
        && let Some(first) = scored.first()
        && p2c_cannot_judge(request, model, first)?
    {
        for item in &mut scored {
            item.p2c = None;
            item.p2c_r2l = None;
            item.lattice = None;
        }
        p2c_abstained = true;
    }
    let held_first =
        held_rule.and_then(|rule| held_exact_challenger(&scored, rule, neural_applied));
    // The rules' first (an index into `scored`) and, in a homophone word list, the parameters
    // that chose it; the learned ranker may then replace it.
    let judged = base_scored && !held_by_dictionary && !locks.homepage && !first_locked;
    let (rule_first, rule_parameters) = if !judged {
        (0, parameters)
    } else if request.exact_resolution {
        // A guarded n-gram promotion in a homophone word list keeps its whole order.
        let chosen = match guard {
            Some(guard)
                if keeps_ngram_first(
                    &scored,
                    parameters,
                    exact_challenger(request.context, &scored, parameters, &entry_facts)
                        .unwrap_or(0),
                    exact_challenger(request.context, &scored, guard, &entry_facts),
                ) =>
            {
                guard
            }
            _ => parameters,
        };
        (
            exact_challenger(request.context, &scored, chosen, &entry_facts).unwrap_or(0),
            chosen,
        )
    } else {
        let mut top = promotion_choice(request.context, &scored, parameters);
        // A guarded n-gram promotion only fixes the first; the other slots use every feature.
        if let Some(guard) = guard {
            let guarded = promotion_choice(request.context, &scored, guard);
            if keeps_ngram_first(&scored, parameters, top, Some(guarded)) {
                top = guarded;
            }
        }
        (top, parameters)
    };
    let ranked = if judged {
        ranked_first(
            request,
            scorer,
            &scored,
            requested,
            neural_applied,
            rule_first,
            &entry_facts,
        )
    } else {
        None
    };
    let stage1_active = !crate::alternative_window::SINGLE_SENTENCE_STAGE1_OFF
        .load(std::sync::atomic::Ordering::Relaxed);
    let plausibility_active = !crate::alternative_window::PHRASE_PLAUSIBILITY_OFF
        .load(std::sync::atomic::Ordering::Relaxed);
    let guarded = {
        let chosen = ranked
            .as_ref()
            .map_or(rule_first, |(_, choice)| choice.first);
        if judged && !request.exact_resolution && stage1_active {
            guard_full_covered_primary_first(
                request.context,
                &scored,
                requested,
                ranked.as_ref().map(|(_, choice)| choice.scores.as_slice()),
                chosen,
                crate::QUANTITY_SYNTAX.get(),
            )
        } else {
            chosen
        }
    };
    let wants_plausibility = plausibility_active
        && !request.exact_resolution
        && base_scored
        && !held_by_dictionary
        && !locks.homepage
        && (scored[guarded].candidate.terms.len() >= 2 || trace.is_some())
        && (requested.plausibility_weight > 0.0
            || requested
                .composition_ranker
                .and_then(|rule| rule.plausibility_prune_threshold)
                .is_some()
            || trace.is_some());
    let (plausibility_scores, plausibility_cost) = if let Some(model) =
        plausibility.filter(|_| wants_plausibility && requested.plausibility_top_k > 0)
    {
        let started = std::time::Instant::now();
        let map = apply_plausibility(
            model,
            request.context,
            &scored,
            parameters,
            ranked.as_ref().map(|(_, choice)| choice.scores.as_slice()),
            requested.plausibility_top_k,
            Some(guarded),
            crate::QUANTITY_SYNTAX.get(),
            trace.is_some(),
        );
        let count = (!map.is_empty()).then_some(map.len());
        (map, Some((count, started.elapsed().as_micros())))
    } else {
        (HashMap::new(), None)
    };
    let first = if judged
        && !request.exact_resolution
        && plausibility_active
        && requested.plausibility_weight > 0.0
        && !plausibility_scores.is_empty()
    {
        refine_first_with_plausibility(
            request.context,
            &scored,
            requested,
            ranked.as_ref().map(|(_, choice)| choice.scores.as_slice()),
            &plausibility_scores,
            guarded,
            crate::QUANTITY_SYNTAX.get(),
        )
    } else {
        guarded
    };
    outcome.ranker = if requested.composition_ranker.is_some() {
        match &ranked {
            Some((_, choice)) => Some(RankerView {
                first: scored[first].candidate.term.clone(),
                gaps: scored
                    .iter()
                    .zip(&choice.scores)
                    .map(|(item, score)| {
                        (item.candidate.term.clone(), choice.scores[first] - score)
                    })
                    .collect(),
                plausibility: plausibility_scores.clone(),
            }),
            None if !plausibility_scores.is_empty() => Some(RankerView {
                first: scored[first].candidate.term.clone(),
                gaps: HashMap::new(),
                plausibility: plausibility_scores.clone(),
            }),
            None => None,
        }
    } else {
        None
    };
    // How far a first from outside the primary rows leads the best of them (docs/143).
    outcome.outside_lead = (judged
        && !request.exact_resolution
        && scored[first].source != Source::Primary)
        .then(|| {
            let own = scored
                .iter()
                .filter(|item| item.source == Source::Primary && !item.unknown)
                .map(|item| item.combined(parameters))
                .fold(f64::NEG_INFINITY, f64::max);
            scored[first].combined(parameters) - own
        })
        .filter(|lead| lead.is_finite());
    outcome.outside_stranded = outcome.outside_lead.is_some()
        && crate::bound_characters::ends_stranded(&scored[first].candidate.terms);
    outcome.outside_language = outcome.outside_lead.map(|_| scored[first].language);
    if let Some(trace) = trace {
        let rows = scored
            .iter()
            .map(|item| {
                serde_json::json!({
                    "text": item.candidate.term,
                    "source": item.source.label(),
                    "primary_rank": item.primary_rank,
                    "lexical": item.lexical,
                    "language": item.language,
                    "association": item.association,
                    "unknown": item.unknown,
                    "covered": item.covered(),
                    "neural": item.neural,
                    "p2c": item.p2c.map(|(value, _)| value),
                    "p2c_floored": item.p2c.map(|(_, floored)| floored),
                    "lattice": item.lattice,
                    "p2c_r2l": item.p2c_r2l,
                    "plausibility": plausibility_scores.get(&item.candidate.term),
                    "pronoun": item.pronoun,
                    "terms": item.candidate.terms.len(),
                    "syllables": item.candidate.lexical_coverage.total_syllables,
                })
            })
            .collect::<Vec<_>>();
        *trace = serde_json::json!({
            "raw": request.raw_pinyin,
            "context": request.context,
            "exact": request.exact_resolution,
            "held_by_dictionary": held_by_dictionary,
            "base_scored": base_scored,
            "first_locked": first_locked,
            "homepage_locked": locks.homepage,
            "neural_applied": neural_applied,
            "p2c_scored": p2c_cost.and_then(|(count, _)| count),
            "p2c_abstained": p2c_abstained,
            "p2c_generated": generation_cost.map(|(count, _)| count),
            "p2c_generate_us": generation_cost.map(|(_, elapsed)| elapsed),
            "p2c_us": p2c_cost.map(|(_, elapsed)| elapsed),
            "neural_prefixes": neural_cost.and_then(|(prefixes, _)| prefixes),
            "neural_us": neural_cost.map(|(_, elapsed)| elapsed),
            "plausibility_scored": plausibility_cost.and_then(|(count, _)| count),
            "plausibility_us": plausibility_cost.map(|(_, elapsed)| elapsed),
            "primary": primary.iter().map(|choice| serde_json::json!({
                "text": choice.candidate.term, "consumed": choice.consumed_input_bytes})).collect::<Vec<_>>(),
            "unscored_complete": unscored_complete.len(),
            "vetoed": vetoed.len(),
            "candidates": rows,
            "rule_first": judged.then_some(rule_first),
            "ranker": ranked.as_ref().map(|(mode, choice)| serde_json::json!({
                "mode": mode.label(), "scores": choice.scores, "first": choice.first})),
            "held_rule": held_rule.is_some(),
            "held_first": held_first,
            "entry_scored": entry_facts.scored.keys().collect::<Vec<_>>(),
            "entry_whole": entry_facts.whole.keys().collect::<Vec<_>>(),
            "outside_lead": outcome.outside_lead,
            "outside_stranded": outcome.outside_stranded,
        })
        .to_string();
    }
    if let Some(challenger) = held_first {
        // Only the first moves; the other rows keep their order for the later layers.
        let Some(position) = scored[challenger].primary_rank else {
            return Ok(outcome);
        };
        let moved = primary.remove(position);
        primary.insert(0, moved);
        outcome.promoted = Some((
            scored[0].candidate.term.clone(),
            scored[challenger].candidate.term.clone(),
        ));
        outcome.reordered = true;
        outcome.held_exact = true;
        return Ok(outcome);
    }
    if !base_scored || held_by_dictionary || locks.homepage {
        return Ok(outcome);
    }

    if request.exact_resolution {
        if first_locked {
            return Ok(outcome);
        }
        return Ok(promote_exact_word(
            primary,
            &scored,
            rule_parameters,
            first,
            outcome,
        ));
    }

    let top = first;
    if top != 0 {
        outcome.promoted = Some((
            scored[0].candidate.term.clone(),
            scored[top].candidate.term.clone(),
        ));
    }
    let top_score = scored[top].listing(parameters);

    // Remaining complete slots use an ordering score in which a recalled candidate that is less
    // covered than an admitted one pays the fragmentation margin: it may be shown, but only ranks
    // above better-covered admitted candidates with a clear lead. Admitted candidates stay unless
    // a recalled one beats the weakest replaceable one by the displacement margin; candidates the
    // model cannot judge (unknown characters, unscored sources) are never replaced.
    let best_primary_cover = scored
        .iter()
        .filter(|item| item.source == Source::Primary)
        .map(Scored::covered)
        .max()
        .unwrap_or(0);
    let ordering = |item: &Scored| {
        item.listing(parameters)
            - if item.source != Source::Primary && item.covered() < best_primary_cover {
                parameters.fragmentation_margin
            } else {
                0.0
            }
    };
    let mut kept = scored
        .iter()
        .enumerate()
        .filter(|(index, item)| *index != top && item.source == Source::Primary)
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    // Unscored complete candidates the model cannot judge keep their place: those already on the
    // complete homepage stay there, those listed after partial selections stay after them.
    let first_partial = primary
        .iter()
        .position(|choice| choice.consumed_input_bytes != full)
        .unwrap_or(primary.len());
    let (unscored_head, unscored_tail): (Vec<_>, Vec<_>) = unscored_complete
        .into_iter()
        .partition(|(rank, _)| *rank < first_partial);
    let unscored_tail = unscored_tail
        .into_iter()
        .map(|(rank, _)| rank)
        .collect::<HashSet<_>>();
    // The layer reorders and fills; it never leaves fewer complete rows ahead of the partial
    // selections than the earlier layers already showed.
    let shown_complete = primary[..first_partial]
        .iter()
        .filter(|choice| choice.consumed_input_bytes == full)
        .count();
    let capacity = MAX_HOMEPAGE_COMPLETE
        .max(shown_complete)
        .saturating_sub(1 + unscored_head.len());
    // The replaced first stays selectable on the homepage as the conservative fallback while
    // the new first does not lead it decisively.
    let protected = (top != 0
        && top_score - scored[0].listing(parameters) < parameters.fallback_window)
        .then_some(0);
    let top_full_covered = stage1_active
        && scored[top].candidate.lexical_coverage.total_syllables >= 2
        && scored[top].covered() == scored[top].candidate.lexical_coverage.total_syllables;
    let mut recalled = descending(&scored, parameters, ordering)
        .into_iter()
        .filter(|index| {
            let item = &scored[*index];
            *index != top
                && item.source != Source::Primary
                && !item.unknown
                && item.listing(parameters) >= top_score - parameters.admission_window
                && !(top_full_covered
                    && item.covered() < scored[top].covered()
                    && crate::QUANTITY_SYNTAX.get().is_some_and(|syntax| {
                        syntax.is_unsupported_fragmented_phrase(
                            &item.candidate.term,
                            &item.candidate.terms,
                            request.context,
                        )
                    }))
        })
        .collect::<Vec<_>>();
    recalled.reverse();
    // A promoted recall or a late-appended complete item can exceed the homepage capacity; the
    // weakest replaceable candidates leave first.
    while kept.len() > capacity {
        let Some(position) = weakest_replaceable(&kept, &scored, ordering, protected) else {
            break;
        };
        let weakest = kept.remove(position);
        outcome.dropped.push(scored[weakest].candidate.term.clone());
    }
    while let Some(candidate) = recalled.pop() {
        if kept.len() < capacity {
            kept.push(candidate);
            outcome
                .admitted
                .push(scored[candidate].candidate.term.clone());
            continue;
        }
        let Some(position) = weakest_replaceable(&kept, &scored, ordering, protected) else {
            break;
        };
        let weakest = kept[position];
        if ordering(&scored[candidate]) - ordering(&scored[weakest])
            < parameters.displacement_margin
        {
            break;
        }
        kept[position] = candidate;
        outcome
            .admitted
            .push(scored[candidate].candidate.term.clone());
        if scored[weakest].source == Source::Primary {
            outcome.dropped.push(scored[weakest].candidate.term.clone());
        } else {
            outcome
                .admitted
                .retain(|term| *term != scored[weakest].candidate.term);
        }
    }
    kept.sort_by(|left, right| {
        ordering(&scored[*right])
            .total_cmp(&ordering(&scored[*left]))
            .then_with(|| left.cmp(right))
    });

    let mut ordered = vec![ProductDecodeCandidate {
        candidate: scored[top].candidate.clone(),
        consumed_input_bytes: full,
    }];
    ordered.extend(kept.iter().map(|index| ProductDecodeCandidate {
        candidate: scored[*index].candidate.clone(),
        consumed_input_bytes: full,
    }));
    ordered.extend(unscored_head.into_iter().map(|(_, choice)| choice));
    ordered.extend(
        primary
            .iter()
            .enumerate()
            .filter(|(rank, choice)| {
                choice.consumed_input_bytes != full || unscored_tail.contains(rank)
            })
            .map(|(_, choice)| choice.clone()),
    );
    ordered.truncate(request.product_limit.max(1));
    outcome.reordered = identities(primary) != identities(&ordered);
    *primary = ordered;
    Ok(outcome)
}

/// `decide` for an input that may be exactly a dictionary entry (docs/143). Such an input used to
/// be judged among its own dictionary rows only, so a composed sentence never reached the decision:
/// mei sheng cheng offered the entries 煤生成 and 酶生成 and never 没生成. With the parameters'
/// `exact_yield` rule the input is first judged like a decoded one, with the decoder's other paths
/// and the guided recall (`open_guided`) in the pool. A first from outside the entry's own rows is
/// kept when it leads the best of them by the rule's margin and does not end with a character that
/// cannot stand alone (候选|资 led 候选字 by 8 after 输入法的, because the n-gram scores the start of
/// 候选资格: a dictionary entry is a complete unit, and what replaces it must be one too);
/// otherwise the attempt is dropped and the input is judged as the word list it is, exactly as
/// without the rule. The trace of either decision notes the attempt under `exact_yield`.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn decide_yielding(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    primary: &mut Vec<ProductDecodeCandidate>,
    recall: &[Candidate],
    guided: &[Candidate],
    open_guided: impl FnOnce(&Request<'_>) -> io::Result<Vec<Candidate>>,
    vetoed: &HashSet<u64>,
    locks: Locks,
    parameters: &Parameters,
    neural: Option<&dyn NeuralScorer>,
    p2c: Option<&dyn P2cScorer>,
    converted_prefix: &str,
    trace: Option<&mut String>,
) -> io::Result<Outcome> {
    decide_yielding_with_plausibility(
        request,
        scorer,
        primary,
        recall,
        guided,
        open_guided,
        vetoed,
        locks,
        parameters,
        neural,
        p2c,
        None,
        converted_prefix,
        trace,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn decide_yielding_with_plausibility(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    primary: &mut Vec<ProductDecodeCandidate>,
    recall: &[Candidate],
    guided: &[Candidate],
    open_guided: impl FnOnce(&Request<'_>) -> io::Result<Vec<Candidate>>,
    vetoed: &HashSet<u64>,
    locks: Locks,
    parameters: &Parameters,
    neural: Option<&dyn NeuralScorer>,
    p2c: Option<&dyn P2cScorer>,
    plausibility: Option<&dyn PlausibilityScorer>,
    converted_prefix: &str,
    mut trace: Option<&mut String>,
) -> io::Result<Outcome> {
    let full = request.raw_pinyin.len();
    let entry = primary
        .first()
        .filter(|first| first.consumed_input_bytes == full)
        .cloned();
    let syllables = entry.as_ref().map_or(0, |first| {
        first.candidate.pinyin.split_ascii_whitespace().count()
    });
    let context = context_has_han_tail(request.context);
    let rule = parameters.exact_yield.filter(|_| {
        request.exact_resolution && !locks.first && !locks.homepage && syllables >= 2
    });
    // The floor the replacing text's language score per syllable has to reach (docs/147):
    // `None` asks for no floor, `Some(None)` means this entry does not yield at all.
    let floor = rule.and_then(|rule| rule.fluency).and_then(|fluency| {
        let trusted = entry
            .as_ref()
            .is_some_and(|first| first.candidate.source_role.is_trusted());
        match (trusted, context) {
            (true, true) => Some(Some(fluency.trusted)),
            (true, false) => Some(fluency.trusted_without_context),
            (false, true) => None,
            (false, false) => Some(Some(fluency.untrusted_without_context)),
        }
    });
    let margin = rule
        .and_then(|rule| {
            if context {
                Some(rule.margin)
            } else {
                rule.margin_without_context
                    .filter(|_| syllables >= rule.minimum_syllables_without_context)
            }
        })
        .filter(|_| floor != Some(None));
    let Some(margin) = margin else {
        return decide_with_plausibility(
            request,
            scorer,
            primary,
            recall,
            guided,
            vetoed,
            locks,
            parameters,
            neural,
            p2c,
            plausibility,
            converted_prefix,
            trace,
        );
    };
    let open = Request {
        lexicon: request.lexicon,
        raw_pinyin: request.raw_pinyin,
        context: request.context,
        exact_resolution: false,
        minimum_syllables: request.minimum_syllables,
        product_limit: request.product_limit,
    };
    let open_guided = open_guided(&open)?;
    let mut attempt = primary.clone();
    let mut attempt_trace = String::new();
    let outcome = decide_with_plausibility(
        &open,
        scorer,
        &mut attempt,
        recall,
        &open_guided,
        vetoed,
        locks,
        parameters,
        neural,
        p2c,
        plausibility,
        converted_prefix,
        trace.is_some().then_some(&mut attempt_trace),
    )?;
    let lead = outcome.outside_lead;
    let stranded = outcome.outside_stranded;
    let floor = floor.flatten();
    let language = outcome
        .outside_language
        .map(|language| language / syllables.max(1) as f64);
    let fluent = floor.is_none_or(|floor| language.is_some_and(|language| language >= floor));
    let note = |text: &str, taken: bool| -> String {
        match serde_json::from_str::<serde_json::Value>(text) {
            Ok(serde_json::Value::Object(mut fields)) => {
                fields.insert(
                    "exact_yield".to_owned(),
                    serde_json::json!({
                        "lead": lead, "margin": margin, "stranded": stranded,
                        "language": language, "floor": floor, "taken": taken}),
                );
                serde_json::Value::Object(fields).to_string()
            }
            _ => text.to_owned(),
        }
    };
    if lead.is_some_and(|lead| lead >= margin) && !stranded && fluent {
        if let Some(entry) = entry.filter(|_| rule.is_some_and(|rule| rule.keeps_entry)) {
            keep_entry_second(&mut attempt, entry, full);
        }
        *primary = attempt;
        if let Some(trace) = trace {
            *trace = note(&attempt_trace, true);
        }
        return Ok(outcome);
    }
    let outcome = decide_with_plausibility(
        request,
        scorer,
        primary,
        recall,
        guided,
        vetoed,
        locks,
        parameters,
        neural,
        p2c,
        plausibility,
        converted_prefix,
        trace.as_deref_mut(),
    )?;
    if let Some(trace) = trace {
        *trace = note(trace, false);
    }
    Ok(outcome)
}

/// The dictionary entry a text from outside its rows replaced stays the second row (docs/147).
/// The open decision keeps the replaced first only while the new first leads it by less than the
/// fallback window; past that, recalled compositions took its row, and a name such as 刘学义 left
/// the list for 留学一, 流血一 and 留学以. When it left, it takes its row back from the last of
/// the complete rows that lead the list, so the page holds as many complete rows as before.
fn keep_entry_second(
    list: &mut Vec<ProductDecodeCandidate>,
    entry: ProductDecodeCandidate,
    full: usize,
) {
    let same = |choice: &ProductDecodeCandidate| {
        choice.consumed_input_bytes == full
            && choice.candidate.stable_id == entry.candidate.stable_id
    };
    match list.iter().position(same) {
        Some(0 | 1) => {}
        Some(position) => {
            let row = list.remove(position);
            list.insert(1, row);
        }
        None if list.is_empty() => {}
        None => {
            let leading = list
                .iter()
                .position(|choice| choice.consumed_input_bytes != full)
                .unwrap_or(list.len());
            if leading > 1 {
                list.remove(leading - 1);
            }
            list.insert(1, entry);
        }
    }
}

fn identities(candidates: &[ProductDecodeCandidate]) -> Vec<(u64, usize)> {
    candidates
        .iter()
        .map(|choice| (choice.candidate.stable_id, choice.consumed_input_bytes))
        .collect()
}

/// Guards a 100%-covered multi-word `scored[0]` (such as 建好|仓库 or 尽力|掰开) against a
/// fragmented non-primary challenger that `QuantitySyntax` flags as an unsupported fragmented
/// phrase (间|好|仓库, 见|好|仓库, 尽力|白|开; docs/163): never without a Han context, and only
/// with `replaced_margin` (3.0) on the decision ranker after one.
fn guard_full_covered_primary_first(
    context: &str,
    scored: &[Scored],
    parameters: &Parameters,
    ranker_scores: Option<&[f64]>,
    chosen: usize,
    syntax: Option<&crate::quantity_syntax::QuantitySyntax>,
) -> usize {
    if chosen == 0 {
        return 0;
    }
    let base = &scored[0];
    let total = base.candidate.lexical_coverage.total_syllables;
    if base.primary_rank != Some(0)
        || base.unknown
        || total < 2
        || base.covered() != total
        || base.candidate.terms.len() < 2
    {
        return chosen;
    }
    let Some(rule) = parameters.composition_ranker else {
        return chosen;
    };
    let challenger = &scored[chosen];
    if challenger.source == Source::Primary || challenger.covered() >= total {
        return chosen;
    }
    let unsupported = syntax.is_some_and(|syntax| {
        syntax.is_unsupported_fragmented_phrase(
            &challenger.candidate.term,
            &challenger.candidate.terms,
            context,
        )
    });
    if !unsupported {
        return chosen;
    }
    if !context_has_han_tail(context) {
        return 0;
    }
    let required = rule.replaced_margin.unwrap_or(rule.margin);
    let allowed = ranker_scores
        .and_then(|scores| {
            scores
                .get(chosen)
                .zip(scores.first())
                .map(|(cand, first)| cand - first >= required)
        })
        .unwrap_or(false);
    if allowed { chosen } else { 0 }
}

/// Scores up to `top_k` multi-word composed candidates (`terms.len() >= 2`) in one batched ORT
/// pass of `PhrasePlausibilityModel` when at least one eligible challenger or full-covered Page-2
/// homophone sibling can consume the score (docs/164). Single-term dictionary entries are never scored.
#[allow(clippy::too_many_arguments)]
fn apply_plausibility(
    model: &dyn PlausibilityScorer,
    context: &str,
    scored: &[Scored],
    parameters: &Parameters,
    ranker_scores: Option<&[f64]>,
    top_k: usize,
    must_include: Option<usize>,
    syntax: Option<&crate::quantity_syntax::QuantitySyntax>,
    trace_enabled: bool,
) -> HashMap<String, f64> {
    let limit = top_k.min(ime_model_ort::MAX_PLAUSIBILITY_CANDIDATES);
    if limit < 2 {
        return HashMap::new();
    }
    let eligible = |item: &Scored| {
        item.candidate.terms.len() >= 2
            && !item.unknown
            && item.candidate.term.chars().count()
                <= ime_model_ort::MAX_PLAUSIBILITY_CANDIDATE_CHARS
    };
    let mut chosen = Vec::<usize>::with_capacity(limit);
    if let Some(idx) = must_include
        && idx < scored.len()
        && eligible(&scored[idx])
    {
        chosen.push(idx);
    }
    for (index, item) in scored.iter().enumerate() {
        if item.source == Source::Primary
            && eligible(item)
            && !chosen.contains(&index)
            && chosen.len() < limit
        {
            chosen.push(index);
        }
    }
    for index in descending(scored, parameters, |item| item.combined(parameters)) {
        if chosen.len() >= limit {
            break;
        }
        if eligible(&scored[index]) && !chosen.contains(&index) {
            chosen.push(index);
        }
    }
    if chosen.len() < 2 {
        return HashMap::new();
    }
    if !trace_enabled {
        let Some(cur) = must_include.filter(|&idx| idx < scored.len()) else {
            return HashMap::new();
        };
        if scored[cur].candidate.terms.len() < 2 {
            return HashMap::new();
        }
        let cur_chars = scored[cur].candidate.term.chars().count();
        let cur_cov = scored[cur].covered();
        let any_p2c = scored.iter().any(|item| item.p2c.is_some());
        let cur_has_p2c = scored[cur].p2c.is_some();
        let has_refine_challenger = parameters.plausibility_weight > 0.0
            && ranker_scores.is_some_and(|scores| {
                cur < scores.len()
                    && chosen.iter().copied().any(|index| {
                        index != cur
                            && index < scores.len()
                            && scored[index].candidate.term.chars().count() == cur_chars
                            && scored[index].covered() >= cur_cov
                            && !(any_p2c && scored[index].p2c.is_some() != cur_has_p2c)
                            && scores[index] - scores[cur] >= -PLAUSIBILITY_MAX_RANKER_DEFICIT
                            && !crate::bound_characters::ends_stranded(
                                &scored[index].candidate.terms,
                            )
                            && !pronoun_agreement::pronoun_only_difference(
                                context,
                                &scored[cur].candidate.term,
                                &scored[index].candidate.term,
                            )
                            && !syntax.is_some_and(|s| {
                                s.is_unsupported_fragmented_phrase(
                                    &scored[index].candidate.term,
                                    &scored[index].candidate.terms,
                                    context,
                                )
                            })
                    })
            });
        let first_syllables = scored[cur].candidate.lexical_coverage.total_syllables;
        let has_page2_target = parameters
            .composition_ranker
            .and_then(|rule| rule.plausibility_prune_threshold)
            .is_some()
            && crate::alternative_window::multi_syllable_coverage(&scored[cur].candidate)
                == first_syllables
            && chosen.iter().copied().any(|index| {
                index != cur
                    && scored[index].source == Source::Primary
                    && crate::alternative_window::multi_syllable_coverage(&scored[index].candidate)
                        == first_syllables
                    && !pronoun_agreement::pronoun_only_difference(
                        context,
                        &scored[cur].candidate.term,
                        &scored[index].candidate.term,
                    )
            });
        if !has_refine_challenger && !has_page2_target {
            return HashMap::new();
        }
    }
    let items = chosen
        .iter()
        .map(|&index| {
            let cand = &scored[index].candidate;
            ime_model_ort::PhrasePlausibilityItem {
                text: &cand.term,
                terms: &cand.terms,
                stats: crate::quantity_syntax::QuantitySyntax::plausibility_stat_features(
                    syntax, context, &cand.term, &cand.terms,
                ),
            }
        })
        .collect::<Vec<_>>();
    let Some(values) = model.score(context, &items) else {
        return HashMap::new();
    };
    if values.len() != chosen.len() {
        return HashMap::new();
    }
    chosen
        .into_iter()
        .zip(values)
        .map(|(index, value)| (scored[index].candidate.term.clone(), value))
        .collect()
}

/// Plausibility ceiling above which the current first is already an acceptable phrase and is never
/// overridden by `PhrasePlausibilityModel` (sparing valid competing phrases such as 已配置好 vs
/// 以配置好 or 在签署 vs 在前述, docs/164).
const PLAUSIBILITY_IMPLAUSIBLE_CEILING: f64 = -0.45;
const PLAUSIBILITY_CHALLENGER_FLOOR: f64 = 0.35;
const PLAUSIBILITY_MAX_RANKER_DEFICIT: f64 = 0.55;

/// Rescues rank 1 when the post-ranker composed choice `current` (`terms.len() >= 2`) is itself
/// implausible (`< PLAUSIBILITY_IMPLAUSIBLE_CEILING`) and another same-length multi-word candidate
/// is clearly plausible (`>= PLAUSIBILITY_CHALLENGER_FLOOR`), leads by `plausibility_min_gain`,
/// stays within `PLAUSIBILITY_MAX_RANKER_DEFICIT` on the ranker, and wins by
/// `plausibility_promotion_margin` on `ranker_score + w * plaus` (docs/164).
///
/// Single dictionary entries (`terms.len() == 1`), already-plausible firsts, syllable-splitting
/// resegmentations and pronoun-only variants are never touched.
fn refine_first_with_plausibility(
    context: &str,
    scored: &[Scored],
    parameters: &Parameters,
    ranker_scores: Option<&[f64]>,
    plausibility: &HashMap<String, f64>,
    current: usize,
    syntax: Option<&crate::quantity_syntax::QuantitySyntax>,
) -> usize {
    let w = parameters.plausibility_weight;
    if w <= 0.0 {
        return current;
    }
    let Some(scores) = ranker_scores else {
        return current;
    };
    if current >= scores.len() || scored[current].candidate.terms.len() < 2 {
        return current;
    }
    let Some(&cur_p) = plausibility.get(&scored[current].candidate.term) else {
        return current;
    };
    if cur_p >= PLAUSIBILITY_IMPLAUSIBLE_CEILING {
        return current;
    }
    let cur_chars = scored[current].candidate.term.chars().count();
    let cur_cov = scored[current].covered();
    let cur_fused = scores[current] + w * cur_p;
    let any_p2c = scored.iter().any(|item| item.p2c.is_some());
    let cur_has_p2c = scored[current].p2c.is_some();
    let mut best = current;
    let mut best_fused = cur_fused;
    for (index, item) in scored.iter().enumerate() {
        if index == current
            || index >= scores.len()
            || item.unknown
            || item.candidate.terms.len() < 2
            || item.candidate.term.chars().count() != cur_chars
            || item.covered() < cur_cov
            || (any_p2c && item.p2c.is_some() != cur_has_p2c)
            || scores[index] - scores[current] < -PLAUSIBILITY_MAX_RANKER_DEFICIT
            || crate::bound_characters::ends_stranded(&item.candidate.terms)
            || pronoun_agreement::pronoun_only_difference(
                context,
                &scored[current].candidate.term,
                &item.candidate.term,
            )
            || syntax.is_some_and(|s| {
                s.is_unsupported_fragmented_phrase(
                    &item.candidate.term,
                    &item.candidate.terms,
                    context,
                )
            })
        {
            continue;
        }
        let Some(&cand_p) = plausibility.get(&item.candidate.term) else {
            continue;
        };
        if cand_p < PLAUSIBILITY_CHALLENGER_FLOOR
            || cand_p - cur_p < parameters.plausibility_min_gain
        {
            continue;
        }
        let fused = scores[index] + w * cand_p;
        if fused - cur_fused >= parameters.plausibility_promotion_margin && fused > best_fused {
            best = index;
            best_fused = fused;
        }
    }
    best
}

/// The learned correction of the rules' first `rule_first` (`decision_ranker.rs`) with the model
/// of the parameters' mode, when they select one and the language model file carries it.
/// `parameters` are the mode's own parameters (the scale the model was trained with), also when
/// a request without neural evidence is decided with the n-gram-only parameters.
fn ranked_first(
    request: &Request<'_>,
    scorer: &RequestContinuationScorer<'_>,
    scored: &[Scored],
    parameters: &Parameters,
    neural_applied: bool,
    rule_first: usize,
    entry_facts: &EntryFacts,
) -> Option<(decision_ranker::Mode, decision_ranker::Choice)> {
    let mode = parameters.decision_ranker?;
    let model = scorer.decision_ranker()?.model(mode)?;
    let items = scored
        .iter()
        .map(|item| decision_ranker::Item {
            lexical: item.lexical,
            language: item.language,
            association: item.association,
            neural: item.neural,
            pronoun: item.pronoun,
            current: item.combined(parameters),
            covered: item.covered(),
            terms: if entry_facts.scored.contains_key(&item.candidate.term) {
                1
            } else {
                item.candidate.terms.len()
            },
            unknown: item.unknown,
            source: item.source.index(),
            primary_rank: item.primary_rank,
            p2c: item.p2c,
            lattice: item.lattice,
            p2c_r2l: item.p2c_r2l,
        })
        .collect::<Vec<_>>();
    let facts = decision_ranker::Facts {
        has_context: context_has_han_tail(request.context),
        context_characters: request.context.chars().count(),
        exact: request.exact_resolution,
        raw_characters: request.raw_pinyin.chars().count(),
        neural_applied,
    };
    // Candidates the model cannot judge never become first. A homophone word list keeps its own
    // rows; without a Han context only its complete dictionary words may move up, as with
    // `exact_challenger` (a composed row such as 一保存的 has only the sentence-start prior), while
    // after one a composed continuation (了卷, 吗不) may. A model that reads the pinyin-to-character
    // scores only moves between candidates of the rules' first's kind: those scores exist for the
    // decoder first's segmentation only and are not comparable across segmentations, so after the
    // rules chose 的高价 (de gao jia) they must not pull the first back to 的高级啊 (de gao ji a).
    let word = |item: &Scored| {
        let total = item.candidate.lexical_coverage.total_syllables;
        item.covered() == total && total >= 2
    };
    let judged_by_p2c = model.reads_p2c() && scored.iter().any(|item| item.p2c.is_some());
    let rule_first_judged = scored[rule_first].p2c.is_some();
    let eligible = |index: usize| {
        let item = &scored[index];
        (!judged_by_p2c || item.p2c.is_some() == rule_first_judged)
            && (index == 0
                || (!item.unknown
                    && (!request.exact_resolution
                        || (item.source == Source::Primary
                            && (facts.has_context || word(item))
                            && !entry_holds(request.context, &scored[0], item, entry_facts, parameters)))))
    };
    Some((mode, model.choose(&items, &facts, rule_first, eligible)))
}

/// The pronoun margin when `challenger` differs from `base` only in pronouns (他/她/它) and the
/// agreement evidence supports it (a smaller penalty): the dictionary first of such a pair is a
/// frequency pick that the agreement evidence should settle. Without that support the ordinary
/// margins apply, so the lower margin never lets n-gram noise alone swap a pronoun (validation:
/// 19 of 45 such swaps were wrong).
fn pronoun_margin(
    context: &str,
    base: &Scored,
    challenger: &Scored,
    parameters: &Parameters,
) -> Option<f64> {
    parameters
        .pronoun_promotion_margin
        .filter(|_| parameters.pronoun_weight > 0.0 && challenger.pronoun > base.pronoun)
        .filter(|_| {
            pronoun_agreement::pronoun_only_difference(
                context,
                &base.candidate.term,
                &challenger.candidate.term,
            )
        })
}

/// First choice of a composed input: the best-scored candidate that leads the current first by
/// the promotion margin (plus the fragmentation margin when it is less covered; the pronoun
/// margin alone when they differ only in pronouns) and, if it was recalled, also leads every
/// better-covered admitted candidate by the fragmentation margin. Returns its index in `scored`;
/// 0 keeps the current first.
fn promotion_choice(context: &str, scored: &[Scored], parameters: &Parameters) -> usize {
    let base = &scored[0];
    if base.unknown {
        return 0;
    }
    let smallest = parameters
        .pronoun_promotion_margin
        .filter(|_| parameters.pronoun_weight > 0.0)
        .map_or(parameters.promotion_margin, |margin| {
            margin.min(parameters.promotion_margin)
        });
    for index in descending(scored, parameters, |item| item.combined(parameters)) {
        if index == 0 {
            break;
        }
        let challenger = &scored[index];
        let lead = challenger.combined(parameters) - base.combined(parameters);
        if lead < smallest {
            break;
        }
        let required = pronoun_margin(context, base, challenger, parameters).unwrap_or_else(|| {
            parameters.promotion_margin
                + if challenger.covered() < base.covered() {
                    parameters.fragmentation_margin
                } else {
                    0.0
                }
                + if !context_has_han_tail(context)
                    && head_only_substitution(&base.candidate.term, &challenger.candidate.term)
                {
                    parameters.head_margin_without_context
                } else {
                    0.0
                }
        });
        if !challenger.unknown
            && lead >= required
            && dominates_better_covered_primary(challenger, scored, parameters)
        {
            return index;
        }
    }
    0
}

/// With neural evidence and a guard margin, a first choice the n-gram-only decision would promote
/// (`guarded`) stands unless the neural decision's own `first` leads it by that margin. Validation: the
/// neural order gains mostly where the n-gram evidence kept the first, while overturning an
/// n-gram promotion by a near tie caused the visible report regressions (docs/97).
fn keeps_ngram_first(
    scored: &[Scored],
    parameters: &Parameters,
    first: usize,
    guarded: Option<usize>,
) -> bool {
    let Some(margin) = parameters.neural_override_margin else {
        return false;
    };
    guarded.is_some_and(|guarded| {
        guarded != 0
            && guarded != first
            && scored[first].combined(parameters) - scored[guarded].combined(parameters) < margin
    })
}

fn descending(
    scored: &[Scored],
    _parameters: &Parameters,
    key: impl Fn(&Scored) -> f64,
) -> Vec<usize> {
    let mut order = (0..scored.len()).collect::<Vec<_>>();
    order.sort_by(|left, right| {
        key(&scored[*right])
            .total_cmp(&key(&scored[*left]))
            .then_with(|| left.cmp(right))
    });
    order
}

fn weakest_replaceable(
    kept: &[usize],
    scored: &[Scored],
    ordering: impl Fn(&Scored) -> f64,
    protected: Option<usize>,
) -> Option<usize> {
    kept.iter()
        .enumerate()
        .filter(|(_, index)| !scored[**index].unknown && Some(**index) != protected)
        .min_by(|(_, left), (_, right)| {
            ordering(&scored[**left])
                .total_cmp(&ordering(&scored[**right]))
                .then_with(|| right.cmp(left))
        })
        .map(|(position, _)| position)
}

/// A single dictionary-entry input is a homophone list in dictionary order. The language model
/// may only move one dictionary word of the list (`challenger`, an index into `scored` chosen by
/// `exact_challenger` or the decision ranker; 0 keeps the list) to the front; all other rows,
/// including composed fallbacks deeper in the list, keep their order.
fn promote_exact_word(
    primary: &mut Vec<ProductDecodeCandidate>,
    scored: &[Scored],
    parameters: &Parameters,
    challenger: usize,
    mut outcome: Outcome,
) -> Outcome {
    if challenger == 0 {
        return outcome;
    }
    let base = &scored[0];
    let challenger = &scored[challenger];
    let total = |item: &Scored| item.candidate.lexical_coverage.total_syllables;
    let Some(position) = challenger.primary_rank else {
        return outcome;
    };
    // The replaced first also yields to the other homepage dictionary words that clearly beat
    // it; everything else keeps its dictionary order.
    let yielding = scored
        .iter()
        .filter(|item| {
            item.primary_rank
                .is_some_and(|rank| rank > 0 && rank < MAX_HOMEPAGE_COMPLETE && rank != position)
                && !item.unknown
                && item.covered() == total(item)
                && item.combined(parameters) - base.combined(parameters)
                    >= parameters.exact_promotion_margin
        })
        .filter_map(|item| item.primary_rank)
        .max()
        .unwrap_or(0);
    let moved = primary.remove(position);
    primary.insert(0, moved);
    if yielding > 0 {
        // Once the old first (now at index 1) is removed, a yielding word that preceded the
        // promoted challenger is back at its original rank, and one that followed it sits one
        // slot earlier. Insert the old first directly after it.
        let old_first = primary.remove(1);
        let target = if yielding < position {
            yielding + 1
        } else {
            yielding
        };
        primary.insert(target.min(primary.len()), old_first);
    }
    outcome.promoted = Some((
        base.candidate.term.clone(),
        challenger.candidate.term.clone(),
    ));
    outcome.reordered = true;
    outcome
}

/// The word a held word list moves first (docs/132), as an index into `scored`: the best complete
/// dictionary word of the list's own reading length by the rule's score, when it leads the
/// dictionary first (itself a complete word) by the rule's margin. The model score is the neural
/// one when the model ran, else the pinyin-to-character one; with a model weight, a word without
/// it does not compete, and a first without it keeps the list.
fn held_exact_challenger(scored: &[Scored], rule: HeldExact, neural_applied: bool) -> Option<usize> {
    let total = |item: &Scored| item.candidate.lexical_coverage.total_syllables;
    let base = scored.first()?;
    let whole_word = |item: &Scored| {
        item.source == Source::Primary
            && item.primary_rank.is_some()
            && !item.unknown
            && item.covered() == total(item)
            && total(item) == total(base)
    };
    let value = |item: &Scored| {
        let language = item.lexical + rule.language_weight * item.language;
        if rule.model_weight == 0.0 {
            return Some(language);
        }
        let model = if neural_applied {
            Some(item.neural)
        } else {
            item.p2c.map(|(value, _)| value)
        };
        model.map(|model| language + rule.model_weight * model)
    };
    if base.primary_rank != Some(0) || !whole_word(base) || total(base) < 2 {
        return None;
    }
    let base_value = value(base)?;
    let mut best: Option<(usize, f64)> = None;
    for (index, item) in scored.iter().enumerate().skip(1) {
        if !whole_word(item) {
            continue;
        }
        let Some(candidate) = value(item) else {
            continue;
        };
        // Ties keep the earlier (dictionary-order) word.
        if best.map_or(true, |(_, leader)| candidate > leader) {
            best = Some((index, candidate));
        }
    }
    let (index, leader) = best?;
    (leader - base_value >= rule.margin).then_some(index)
}

/// The complete dictionary word `promote_exact_word` moves to the front, as an index into
/// `scored`: the best-scored one, if it leads the current first by the exact promotion margin
/// (the pronoun margin for a pronoun variant of the first, such as 她们 for 他们).
fn exact_challenger(
    context: &str,
    scored: &[Scored],
    parameters: &Parameters,
    facts: &EntryFacts,
) -> Option<usize> {
    let base = &scored[0];
    if base.unknown {
        return None;
    }
    let total = |item: &Scored| item.candidate.lexical_coverage.total_syllables;
    let (index, challenger) = scored
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, item)| {
            !item.unknown
                && item.source == Source::Primary
                && item.covered() == total(item)
                && total(item) >= 2
                && !entry_holds(context, base, item, facts, parameters)
        })
        .max_by(|(_, left), (_, right)| {
            left.combined(parameters)
                .total_cmp(&right.combined(parameters))
                .then_with(|| right.primary_rank.cmp(&left.primary_rank))
        })?;
    let required = pronoun_margin(context, base, challenger, parameters)
        .unwrap_or(parameters.exact_promotion_margin);
    (challenger.combined(parameters) - base.combined(parameters) >= required).then_some(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::character_language::CharacterLanguageModel;
    use crate::character_language::tests::{bigram_fixture, with_file};
    use ime_lexicon::{DecodedLexicalCoverage, SourceEntry};

    const CHARACTERS: &str = "三散列合并有又坏怀了裂";

    fn lexicon() -> Lexicon {
        let entries = [
            ("三", "san", 3_000_000.0),
            ("散", "san", 400_000.0),
            ("散列", "san lie", 5_000.0),
            ("列", "lie", 200_000.0),
            ("合并", "he bing", 800.0),
            ("有怀", "you huai", 20_000.0),
            ("了", "le", 1_000_000.0),
            ("又坏了", "you huai le", 500.0),
            ("又怀了", "you huai le", 1_000.0),
            ("有", "you", 2_000_000.0),
            ("裂", "lie", 100_000.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap()
    }

    fn path(parts: &[(&str, &str)]) -> Candidate {
        let term = parts.iter().map(|(term, _)| *term).collect::<String>();
        let pinyin = parts
            .iter()
            .map(|(_, pinyin)| *pinyin)
            .collect::<Vec<_>>()
            .join(" ");
        let covered = parts
            .iter()
            .map(|(_, pinyin)| pinyin.split_ascii_whitespace().count())
            .filter(|syllables| *syllables >= 2)
            .sum();
        Candidate {
            stable_id: stable_candidate_id(&term, &pinyin),
            lexical_coverage: DecodedLexicalCoverage {
                covered_syllables: covered,
                total_syllables: pinyin.split_ascii_whitespace().count(),
            },
            term,
            pinyin,
            weight: 0.0,
            score_kind: CandidateScoreKind::DecoderLogScore,
            source_role: LexiconLayerRole::Trusted,
            terms: parts.iter().map(|(term, _)| (*term).to_owned()).collect(),
            term_pinyin: parts
                .iter()
                .map(|(_, pinyin)| (*pinyin).to_owned())
                .collect(),
        }
    }

    fn choice(candidate: Candidate, consumed_input_bytes: usize) -> ProductDecodeCandidate {
        ProductDecodeCandidate {
            candidate,
            consumed_input_bytes,
        }
    }

    fn texts(primary: &[ProductDecodeCandidate]) -> Vec<&str> {
        primary
            .iter()
            .map(|choice| choice.candidate.term.as_str())
            .collect()
    }

    #[test]
    fn homophone_substitution_recovers_a_one_word_variant_the_beams_dropped() {
        let entries = [
            ("一", "yi", 3_000_000.0),
            ("已", "yi", 900_000.0),
            ("开奖", "kai jiang", 5_000.0),
            ("的", "de", 5_000_000.0),
            ("号码", "hao ma", 20_000.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let base = path(&[
            ("一", "yi"),
            ("开奖", "kai jiang"),
            ("的", "de"),
            ("号码", "hao ma"),
        ]);
        let raw = "yikaijiangdehaoma";
        let substitution = Parameters {
            substitution_bases: 3,
            substitution_alternates: 4,
            substitution_second: 2,
            ..DEFAULT_PARAMETERS
        };
        // A weak language lead only admits the recovered variant after the first; a clear lead
        // promotes it and keeps the replaced first selectable.
        let weak = bigram_fixture("一已开奖的号码", &[("已开", 0.9), ("一开", 0.001)]);
        let clear = bigram_fixture(
            "一已开奖的号码",
            &[("已开", 0.99), ("一开", 0.0001), ("一的", 0.98)],
        );
        for (fixture, parameters, expected) in [
            (&clear, DEFAULT_PARAMETERS, ["一开奖的号码"].as_slice()),
            (
                &weak,
                substitution,
                ["一开奖的号码", "已开奖的号码"].as_slice(),
            ),
            (
                &clear,
                substitution,
                ["已开奖的号码", "一开奖的号码"].as_slice(),
            ),
        ] {
            let mut primary = vec![choice(base.clone(), raw.len())];
            with_file(fixture, |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: raw,
                    context: "",
                    exact_resolution: false,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    &[],
                    &[],
                    &HashSet::new(),
                    Locks::default(),
                    &parameters,
                    None,
                    None,
                    "",
                    None,
                )
                .unwrap();
            });
            assert_eq!(texts(&primary), expected);
        }
    }

    fn pronoun_lexicon() -> Lexicon {
        let entries = [
            ("他", "ta", 17_000_000.0),
            ("她", "ta", 7_800_000.0),
            ("它", "ta", 1_300_000.0),
            ("塔", "ta", 180_000.0),
            ("怀上了", "huai shang le", 1_000.0),
            ("说", "shuo", 9_000_000.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap()
    }

    /// A uniform bigram model with a pronoun section: the right word 怀上 and an earlier 她 favor
    /// 她 (the bias still favors 他).
    fn pronoun_model() -> Vec<u8> {
        crate::character_language::tests::with_pronoun(
            crate::character_language::tests::with_association(
                bigram_fixture("他她它塔怀上了说今天来", &[]),
                &[],
            ),
            [1.0, 0.0, -1.0],
            &[("a2:怀上", [-1.5, 2.0, -0.5]), ("pn:她", [-2.0, 2.5, -0.5])],
        )
    }

    fn pronoun_parameters(weight: f64) -> Parameters {
        Parameters {
            pronoun_weight: weight,
            pronoun_promotion_margin: Some(0.5),
            pronoun_swap_bases: 2,
            ..DEFAULT_PARAMETERS
        }
    }

    #[test]
    fn agreement_evidence_swaps_in_and_promotes_a_pronoun_variant() {
        let lexicon = pronoun_lexicon();
        let raw = "tahuaishangle";
        let base = path(&[("他", "ta"), ("怀上了", "huai shang le")]);
        // Off: no variant is recalled and the dictionary first stays. On: 她怀上了 joins the pool
        // through the pronoun swap and wins by the pronoun margin; 他怀上了 stays selectable.
        for (weight, expected) in [
            (0.0, ["他怀上了"].as_slice()),
            (1.0, ["她怀上了", "他怀上了", "它怀上了"].as_slice()),
        ] {
            let mut primary = vec![choice(base.clone(), raw.len())];
            with_file(&pronoun_model(), |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: raw,
                    context: "",
                    exact_resolution: false,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    &[],
                    &[],
                    &HashSet::new(),
                    Locks::default(),
                    &pronoun_parameters(weight),
                    None,
                    None,
                    "",
                    None,
                )
                .unwrap();
            });
            assert_eq!(texts(&primary), expected, "pronoun weight {weight}");
        }
    }

    #[test]
    fn a_lone_ta_follows_an_earlier_pronoun_of_the_context() {
        let lexicon = pronoun_lexicon();
        let list = || {
            ["他", "她", "它", "塔"]
                .map(|term| choice(path(&[(term, "ta")]), 2))
                .to_vec()
        };
        // The earlier 她 moves 她 first; without a Han context, under a rule lock or with the
        // evidence off, the dictionary order stays.
        for (context, locks, weight, expected) in [
            (
                "她说今天来，说",
                Locks::default(),
                1.0,
                ["她", "他", "它", "塔"],
            ),
            ("", Locks::default(), 1.0, ["他", "她", "它", "塔"]),
            (
                "她说今天来，说",
                Locks {
                    first: true,
                    homepage: false,
                },
                1.0,
                ["他", "她", "它", "塔"],
            ),
            (
                "她说今天来，说",
                Locks::default(),
                0.0,
                ["他", "她", "它", "塔"],
            ),
        ] {
            let mut primary = list();
            with_file(&pronoun_model(), |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: "ta",
                    context,
                    exact_resolution: true,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    &[],
                    &[],
                    &HashSet::new(),
                    locks,
                    &pronoun_parameters(weight),
                    None,
                    None,
                    "",
                    None,
                )
                .unwrap();
            });
            assert_eq!(
                texts(&primary),
                expected,
                "context {context:?} weight {weight}"
            );
        }
    }

    #[test]
    fn the_pronoun_margin_needs_agreement_evidence_for_the_challenger() {
        let lexicon = pronoun_lexicon();
        // The n-gram alone prefers 她 after 说 by a little more than the pronoun margin, but no
        // agreement feature fires: the ordinary promotion margin applies and 他 stays first.
        let model = crate::character_language::tests::with_pronoun(
            crate::character_language::tests::with_association(
                bigram_fixture("他她它塔怀上了说今天来", &[("说她", 0.5), ("说他", 0.05)]),
                &[],
            ),
            [1.0, 0.0, -1.0],
            &[("a2:怀上", [-1.5, 2.0, -0.5])],
        );
        let mut primary = ["他", "她", "它", "塔"]
            .map(|term| choice(path(&[(term, "ta")]), 2))
            .to_vec();
        with_file(&model, |file| {
            let model = CharacterLanguageModel::load(file).unwrap();
            let scorer = RequestContinuationScorer::new(&model);
            let request = Request {
                lexicon: &lexicon,
                raw_pinyin: "ta",
                context: "今天来说",
                exact_resolution: true,
                minimum_syllables: 0,
                product_limit: 9,
            };
            decide(
                &request,
                &scorer,
                &mut primary,
                &[],
                &[],
                &HashSet::new(),
                Locks::default(),
                &pronoun_parameters(1.0),
                None,
                None,
                "",
                None,
            )
            .unwrap();
        });
        assert_eq!(texts(&primary), ["他", "她", "它", "塔"]);
    }

    #[test]
    fn a_held_word_list_moves_a_word_first_only_with_a_clear_lead() {
        let entries = [
            ("公母", "gong mu", 1_500.0),
            ("公墓", "gong mu", 1_000.0),
            ("工木", "gong mu", 500.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let raw = "gongmu";
        let list = || {
            ["公母", "公墓", "工木"]
                .map(|term| choice(path(&[(term, "gong mu")]), raw.len()))
                .to_vec()
        };
        let model = bigram_fixture("公母墓工木", &[("公墓", 0.9), ("公母", 0.0001)]);
        let rule = |margin: f64, model_weight: f64| Parameters {
            held_exact: Some(HeldExact {
                language_weight: 1.0,
                model_weight,
                margin,
            }),
            ..DEFAULT_PARAMETERS
        };
        let held = ["公母", "公墓", "工木"];
        // A clear language lead moves 公墓 first and keeps the other rows in order; a margin it
        // does not reach, the rule off, a model weight without a model or a rule lock keep the
        // dictionary order.
        for (parameters, locks, expected) in [
            (rule(2.0, 0.0), Locks::default(), ["公墓", "公母", "工木"]),
            (rule(30.0, 0.0), Locks::default(), held),
            (DEFAULT_PARAMETERS, Locks::default(), held),
            (rule(2.0, 0.5), Locks::default(), held),
            (
                rule(2.0, 0.0),
                Locks {
                    first: true,
                    homepage: false,
                },
                held,
            ),
        ] {
            let mut primary = list();
            let outcome = with_file(&model, |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: raw,
                    context: "",
                    exact_resolution: true,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    &[],
                    &[],
                    &HashSet::new(),
                    locks,
                    &parameters,
                    None,
                    None,
                    "",
                    None,
                )
                .unwrap()
            });
            assert_eq!(texts(&primary), expected, "{parameters:?} {locks:?}");
            assert_eq!(outcome.held_exact, expected[0] == "公墓");
        }
    }

    struct Case<'a> {
        pairs: &'a [(&'a str, f64)],
        exact: bool,
        context: &'a str,
        raw: &'a str,
        recall: &'a [Candidate],
        vetoed: HashSet<u64>,
        locks: Locks,
        parameters: Parameters,
    }

    fn run(case: Case<'_>, primary: &mut Vec<ProductDecodeCandidate>) -> Outcome {
        let lexicon = lexicon();
        with_file(&bigram_fixture(CHARACTERS, case.pairs), |file| {
            let model = CharacterLanguageModel::load(file).unwrap();
            let scorer = RequestContinuationScorer::new(&model);
            let request = Request {
                lexicon: &lexicon,
                raw_pinyin: case.raw,
                context: case.context,
                exact_resolution: case.exact,
                minimum_syllables: 0,
                product_limit: 9,
            };
            decide(
                &request,
                &scorer,
                primary,
                case.recall,
                &[],
                &case.vetoed,
                case.locks,
                &case.parameters,
                None,
                None,
                "",
                None,
            )
            .unwrap()
        })
    }

    fn columns_primary() -> Vec<ProductDecodeCandidate> {
        vec![
            choice(path(&[("散列", "san lie"), ("合并", "he bing")]), 12),
            choice(path(&[("散列", "san lie")]), 6),
            choice(path(&[("散", "san")]), 3),
        ]
    }

    fn columns_recall() -> Vec<Candidate> {
        vec![path(&[("三", "san"), ("列", "lie"), ("合并", "he bing")])]
    }

    /// Records each call and gives the i-th candidate -1 - i (one floored character for 三).
    struct RecordingP2c(std::cell::RefCell<Vec<(String, Vec<String>, Vec<String>)>>);

    impl P2cScorer for RecordingP2c {
        fn score(
            &self,
            context: &str,
            syllables: &[&str],
            candidates: &[&str],
        ) -> Option<Vec<(f64, usize)>> {
            self.0.borrow_mut().push((
                context.to_owned(),
                syllables.iter().map(|s| (*s).to_owned()).collect(),
                candidates.iter().map(|c| (*c).to_owned()).collect(),
            ));
            Some(
                candidates
                    .iter()
                    .enumerate()
                    .map(|(index, text)| (-1.0 - index as f64, usize::from(text.starts_with('三'))))
                    .collect(),
            )
        }
    }

    /// A fixed lattice; every candidate scores 0.
    struct LatticeP2c(Lattice);

    impl P2cScorer for LatticeP2c {
        fn score(
            &self,
            _context: &str,
            _syllables: &[&str],
            candidates: &[&str],
        ) -> Option<Vec<(f64, usize)>> {
            Some(vec![(0.0, 0); candidates.len()])
        }

        fn lattice(&self, _context: &str, syllables: &[&str]) -> Option<Lattice> {
            assert_eq!(syllables, ["san", "lie", "he", "bing"]);
            Some(self.0.clone())
        }
    }

    #[test]
    fn lattice_sentences_join_the_pool_with_their_dictionary_split() {
        // 散列合并 is the decoder first; the lattice proposes 三列合并 (三 | 列 | 合并), the known
        // 散列合并, and 叁列合并, which the lexicon cannot split (叁 has no entry).
        let lattice = vec![
            vec![('三', -0.1), ('散', -0.5), ('叁', -0.2)],
            vec![('列', -0.1)],
            vec![('合', -0.1)],
            vec![('并', -0.1)],
        ];
        for (generate, expected) in [(0, None), (8, Some("三列合并"))] {
            let lexicon = lexicon();
            let model = LatticeP2c(lattice.clone());
            let mut primary = columns_primary();
            let mut trace = String::new();
            with_file(&bigram_fixture(CHARACTERS, &[]), |file| {
                let language = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&language);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: "sanliehebing",
                    context: "",
                    exact_resolution: false,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    &[],
                    &[],
                    &HashSet::new(),
                    Locks::default(),
                    &Parameters {
                        p2c_generate: generate,
                        ..DEFAULT_PARAMETERS
                    },
                    None,
                    Some(&model),
                    "",
                    Some(&mut trace),
                )
                .unwrap();
            });
            let trace = serde_json::from_str::<serde_json::Value>(&trace).unwrap();
            let generated = trace["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row["source"] == "p2c")
                .map(|row| {
                    (
                        row["text"].as_str().unwrap().to_owned(),
                        row["terms"].clone(),
                    )
                })
                .collect::<Vec<_>>();
            match expected {
                None => assert!(generated.is_empty()),
                Some(text) => assert_eq!(generated, [(text.to_owned(), 3.into())]),
            }
        }
    }

    #[test]
    fn a_p2c_ranker_does_not_move_the_first_across_segmentations() {
        use crate::character_language::tests::{with_association, with_pronoun, with_ranker};
        use crate::decision_ranker::tests::{Spec, section};
        use crate::decision_ranker::{FEATURES, P2C_FEATURES};
        let entries = [
            ("现在", "xian zai", 5_000.0),
            ("西安", "xi an", 3_000.0),
            ("在", "zai", 9_000.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        // Both models favor the second decoder row (rank_1) by 5 with margin 2; one also reads the
        // P2C features (all zero weights).
        let mut plain = vec![0.0; FEATURES];
        plain[31] = 5.0;
        let mut reading = vec![0.0; FEATURES + P2C_FEATURES];
        reading[31] = 5.0;
        let raw = "xianzai";
        // 现在 (xian zai) has the decoder first's reading and a P2C score; 西安在 (xi an zai) is
        // another segmentation without one.
        for (weights, expected) in [(plain, "西安在"), (reading, "现在")] {
            let model = with_ranker(
                with_pronoun(
                    with_association(bigram_fixture("现在西安", &[]), &[]),
                    [0.0; 3],
                    &[],
                ),
                &section(&[Spec::Logit(0, (2.0, 2.0), 0.0, weights)]),
            );
            let recording = RecordingP2c(std::cell::RefCell::new(Vec::new()));
            let mut primary = vec![
                choice(path(&[("现在", "xian zai")]), raw.len()),
                choice(path(&[("西安", "xi an"), ("在", "zai")]), raw.len()),
            ];
            with_file(&model, |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: raw,
                    context: "",
                    exact_resolution: false,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    &[],
                    &[],
                    &HashSet::new(),
                    Locks::default(),
                    &Parameters {
                        decision_ranker: Some(decision_ranker::Mode::Base),
                        p2c_top_k: 8,
                        ..DEFAULT_PARAMETERS
                    },
                    None,
                    Some(&recording),
                    "",
                    None,
                )
                .unwrap();
            });
            assert_eq!(recording.0.borrow()[0].2, ["现在"]);
            assert_eq!(primary[0].candidate.term, expected);
        }
    }

    #[test]
    fn p2c_scores_the_first_segmentation_and_only_the_trace_reads_it() {
        // 三列合并 shares the first's reading san lie he bing; 散列 + 合 (a shorter composition of
        // another split) is not scored. The decision itself is unchanged by the scores.
        let recall = vec![
            columns_recall()[0].clone(),
            path(&[("散列", "san lie"), ("合并", "he bing")]),
        ];
        for (top_k, expected) in [
            (0, None),
            (1, Some(vec!["散列合并"])),
            (8, Some(vec!["散列合并", "三列合并"])),
        ] {
            let lexicon = lexicon();
            let recording = RecordingP2c(std::cell::RefCell::new(Vec::new()));
            let mut primary = columns_primary();
            let mut trace = String::new();
            with_file(
                &bigram_fixture(CHARACTERS, &[("三列", 0.6), ("散列", 0.05)]),
                |file| {
                    let model = CharacterLanguageModel::load(file).unwrap();
                    let scorer = RequestContinuationScorer::new(&model);
                    let request = Request {
                        lexicon: &lexicon,
                        raw_pinyin: "sanliehebing",
                        context: "今天",
                        exact_resolution: false,
                        minimum_syllables: 0,
                        product_limit: 9,
                    };
                    decide(
                        &request,
                        &scorer,
                        &mut primary,
                        &recall,
                        &[],
                        &HashSet::new(),
                        Locks::default(),
                        &Parameters {
                            p2c_top_k: top_k,
                            ..DEFAULT_PARAMETERS
                        },
                        None,
                        Some(&recording),
                        "",
                        Some(&mut trace),
                    )
                    .unwrap();
                },
            );
            assert_eq!(texts(&primary), ["散列合并", "三列合并", "散列", "散"]);
            let calls = recording.0.into_inner();
            let trace = serde_json::from_str::<serde_json::Value>(&trace).unwrap();
            match expected {
                None => {
                    assert!(calls.is_empty());
                    assert!(trace["p2c_scored"].is_null());
                }
                Some(texts) => {
                    assert_eq!(calls.len(), 1);
                    assert_eq!(calls[0].0, "今天");
                    assert_eq!(calls[0].1, ["san", "lie", "he", "bing"]);
                    assert_eq!(calls[0].2, texts);
                    assert_eq!(trace["p2c_scored"], texts.len());
                    let rows = trace["candidates"].as_array().unwrap();
                    assert_eq!(rows[0]["p2c"], -1.0);
                    if texts.len() == 2 {
                        assert_eq!(
                            (&rows[1]["p2c"], &rows[1]["p2c_floored"]),
                            (&(-2.0).into(), &1.into())
                        );
                    } else {
                        assert!(rows[1]["p2c"].is_null());
                    }
                }
            }
        }
    }

    #[test]
    fn weaker_language_lead_admits_a_less_covered_recall_after_the_first() {
        let recall = columns_recall();
        let mut primary = columns_primary();
        let outcome = run(
            Case {
                pairs: &[("三列", 0.6), ("散列", 0.05)],
                exact: false,
                context: "",
                raw: "sanliehebing",
                recall: &recall,
                vetoed: HashSet::new(),
                locks: Locks::default(),
                parameters: DEFAULT_PARAMETERS,
            },
            &mut primary,
        );
        assert_eq!(outcome.promoted, None);
        assert_eq!(outcome.admitted, ["三列合并"]);
        assert_eq!(texts(&primary), ["散列合并", "三列合并", "散列", "散"]);
        assert_eq!(primary[1].consumed_input_bytes, 12);
        assert_eq!(primary[2].consumed_input_bytes, 6);
    }

    #[test]
    fn the_decision_ranker_replaces_the_rules_first_only_where_the_rules_could() {
        use crate::character_language::tests::{with_association, with_pronoun, with_ranker};
        use crate::decision_ranker::tests::{Spec, section};
        // A base-mode logit that favors recalled candidates (source_recall) and the second row of
        // the decoder list (rank_1) by 5, with margin 2.
        let mut weights = vec![0.0; crate::decision_ranker::FEATURES];
        weights[26] = 5.0;
        weights[31] = 5.0;
        let model = with_ranker(
            with_pronoun(
                with_association(
                    bigram_fixture(CHARACTERS, &[("三列", 0.6), ("散列", 0.05)]),
                    &[],
                ),
                [0.0; 3],
                &[],
            ),
            &section(&[Spec::Logit(0, (2.0, 2.0), 0.0, weights)]),
        );
        let lexicon = lexicon();
        let ranked = Parameters {
            decision_ranker: Some(decision_ranker::Mode::Base),
            ..DEFAULT_PARAMETERS
        };
        let words = || {
            ["又怀了", "又坏了"]
                .map(|term| choice(path(&[(term, "you huai le")]), 9))
                .to_vec()
        };
        let composed = || {
            vec![
                choice(path(&[("又怀了", "you huai le")]), 9),
                choice(path(&[("有怀", "you huai"), ("了", "le")]), 9),
            ]
        };
        // The rules keep 散列合并 and admit 三列合并 second (as without the ranker); the ranker
        // moves the recalled sentence first and the old first stays selectable. A locked first,
        // parameters without the ranker and enhanced-mode parameters (no such model) keep it.
        for (raw, context, exact, locks, parameters, mut primary, expected) in [
            (
                "sanliehebing",
                "",
                false,
                Locks::default(),
                ranked,
                columns_primary(),
                ["三列合并", "散列合并", "散列", "散"].as_slice(),
            ),
            (
                "sanliehebing",
                "",
                false,
                Locks {
                    first: true,
                    homepage: false,
                },
                ranked,
                columns_primary(),
                ["散列合并", "三列合并", "散列", "散"].as_slice(),
            ),
            (
                "sanliehebing",
                "",
                false,
                Locks::default(),
                DEFAULT_PARAMETERS,
                columns_primary(),
                ["散列合并", "三列合并", "散列", "散"].as_slice(),
            ),
            (
                "sanliehebing",
                "",
                false,
                Locks::default(),
                Parameters {
                    decision_ranker: Some(decision_ranker::Mode::Enhanced),
                    ..ranked
                },
                columns_primary(),
                ["散列合并", "三列合并", "散列", "散"].as_slice(),
            ),
            // A homophone word list: the second dictionary word moves to the front; a composed row
            // (有怀 + 了) only after a Han context.
            (
                "youhuaile",
                "",
                true,
                Locks::default(),
                ranked,
                words(),
                ["又坏了", "又怀了"].as_slice(),
            ),
            (
                "youhuaile",
                "",
                true,
                Locks::default(),
                ranked,
                composed(),
                ["又怀了", "有怀了"].as_slice(),
            ),
            (
                "youhuaile",
                "三",
                true,
                Locks::default(),
                ranked,
                composed(),
                ["有怀了", "又怀了"].as_slice(),
            ),
        ] {
            let before = primary[0].candidate.term.clone();
            let recall = columns_recall();
            let mut trace = String::new();
            with_file(&model, |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: raw,
                    context,
                    exact_resolution: exact,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    if exact { &[] } else { &recall },
                    &[],
                    &HashSet::new(),
                    locks,
                    &parameters,
                    None,
                    None,
                    "",
                    Some(&mut trace),
                )
                .unwrap();
            });
            assert_eq!(
                texts(&primary),
                expected,
                "{raw} {locks:?} {:?}",
                parameters.decision_ranker
            );
            let trace = serde_json::from_str::<serde_json::Value>(&trace).unwrap();
            let applied = trace["ranker"]["first"].as_u64() != trace["rule_first"].as_u64()
                && !trace["ranker"].is_null();
            assert_eq!(applied, expected[0] != before, "{trace}");
        }
    }

    #[test]
    fn a_clear_language_lead_promotes_and_keeps_the_old_first_selectable() {
        let recall = columns_recall();
        let mut primary = columns_primary();
        let outcome = run(
            Case {
                pairs: &[("三列", 0.95), ("散列", 0.001)],
                exact: false,
                context: "",
                raw: "sanliehebing",
                recall: &recall,
                vetoed: HashSet::new(),
                locks: Locks::default(),
                parameters: Parameters {
                    language_weight: 3.0,
                    ..DEFAULT_PARAMETERS
                },
            },
            &mut primary,
        );
        assert_eq!(
            outcome.promoted,
            Some(("散列合并".to_owned(), "三列合并".to_owned()))
        );
        assert_eq!(texts(&primary), ["三列合并", "散列合并", "散列", "散"]);
    }

    /// `decide_yielding` on the columns fixture as an exact dictionary input, with its trace.
    fn run_yielding(
        context: &str,
        rule: Option<ExactYield>,
        primary: &mut Vec<ProductDecodeCandidate>,
    ) -> (Outcome, serde_json::Value) {
        let lexicon = lexicon();
        let recall = columns_recall();
        let mut trace = String::new();
        let outcome = with_file(
            &bigram_fixture(CHARACTERS, &[("三列", 0.95), ("散列", 0.001)]),
            |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: "sanliehebing",
                    context,
                    exact_resolution: true,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide_yielding(
                    &request,
                    &scorer,
                    primary,
                    &recall,
                    &[],
                    |_| Ok(Vec::new()),
                    &HashSet::new(),
                    Locks::default(),
                    &Parameters {
                        language_weight: 3.0,
                        exact_yield: rule,
                        ..DEFAULT_PARAMETERS
                    },
                    None,
                    None,
                    "",
                    Some(&mut trace),
                )
                .unwrap()
            },
        );
        (outcome, serde_json::from_str(&trace).unwrap())
    }

    #[test]
    fn an_exact_input_yields_only_to_a_clearly_better_text_from_outside_its_rows() {
        let rule = |margin, without, minimum| {
            Some(ExactYield {
                margin,
                margin_without_context: without,
                minimum_syllables_without_context: minimum,
                fluency: None,
                keeps_entry: false,
                composed_rows_minimum_syllables: None,
            })
        };
        // Without the rule the entry is judged among its own rows: the recalled 三列合并 never joins.
        let mut held = columns_primary();
        let (outcome, trace) = run_yielding("有", None, &mut held);
        assert_eq!(outcome.promoted, None);
        assert_eq!(texts(&held), ["散列合并", "散列", "散"]);
        assert!(trace.get("exact_yield").is_none());

        // After a Han context the recalled sentence takes the first when it leads by the margin...
        let mut primary = columns_primary();
        let (outcome, trace) = run_yielding("有", rule(1.0, None, 3), &mut primary);
        let lead = outcome.outside_lead.unwrap();
        assert!(lead > 1.0);
        assert_eq!(texts(&primary)[..2], ["三列合并", "散列合并"]);
        assert_eq!(trace["exact"], false);
        assert_eq!(trace["exact_yield"]["taken"], true);
        assert_eq!(trace["exact_yield"]["lead"].as_f64(), Some(lead));

        // ... and with a smaller lead the input is judged as the word list it is, as without the rule.
        let mut primary = columns_primary();
        let (outcome, trace) = run_yielding("有", rule(lead + 0.5, None, 3), &mut primary);
        assert_eq!(outcome.outside_lead, None);
        assert!(!outcome.outside_stranded);
        assert_eq!(texts(&primary), texts(&held));
        assert_eq!(trace["exact"], true);
        assert_eq!(trace["exact_yield"]["taken"], false);
        assert_eq!(trace["exact_yield"]["lead"].as_f64(), Some(lead));

        // Without a Han context the rule needs its own margin and enough syllables (four here).
        for (rule, yields) in [
            (rule(1.0, None, 3), false),
            (rule(1.0, Some(1.0), 5), false),
            (rule(1.0, Some(1.0), 4), true),
            (rule(1.0, Some(60.0), 4), false),
        ] {
            let mut primary = columns_primary();
            let (_, trace) = run_yielding("", rule, &mut primary);
            assert_eq!(texts(&primary)[0] == "三列合并", yields, "{rule:?}");
            assert_eq!(
                trace["exact_yield"]["taken"].as_bool().unwrap_or(false),
                yields
            );
        }
    }

    #[test]
    fn a_text_replaces_an_entry_only_when_it_reads_well_itself() {
        use ime_lexicon::LexiconLayerRole::{RecallOnly, Trusted};
        let rule = |fluency| {
            Some(ExactYield {
                margin: 1.0,
                margin_without_context: Some(1.0),
                minimum_syllables_without_context: 4,
                fluency,
                keeps_entry: false,
                composed_rows_minimum_syllables: None,
            })
        };
        // The recalled sentence's own language score per syllable, from a run without floors.
        let mut primary = columns_primary();
        let (outcome, trace) = run_yielding("有", rule(None), &mut primary);
        let language = outcome.outside_language.unwrap() / 4.0;
        assert_eq!(trace["exact_yield"]["language"].as_f64(), Some(language));
        assert_eq!(trace["exact_yield"]["floor"], serde_json::Value::Null);
        assert_eq!(texts(&primary)[0], "三列合并");

        let floors = |trusted, bare, untrusted_bare| {
            Some(Fluency {
                trusted,
                trusted_without_context: bare,
                untrusted_without_context: untrusted_bare,
            })
        };
        let (above, below) = (language + 0.1, language - 0.1);
        for (fluency, role, context, yields) in [
            // After a context a trusted entry goes only to a text that reaches the trusted floor;
            // an entry of the untrusted layer goes on the lead alone.
            (floors(above, None, -99.0), Trusted, "有", false),
            (floors(below, None, -99.0), Trusted, "有", true),
            (floors(above, None, 0.0), RecallOnly, "有", true),
            // Without a context a trusted entry keeps its first unless it has a floor of its own,
            // and an untrusted one needs a text that reaches the untrusted floor.
            (floors(-99.0, None, -99.0), Trusted, "", false),
            (floors(-99.0, Some(-99.0), -99.0), Trusted, "", true),
            (floors(-99.0, Some(0.0), -99.0), Trusted, "", false),
            (floors(-99.0, None, -99.0), RecallOnly, "", true),
            (floors(-99.0, None, 0.0), RecallOnly, "", false),
        ] {
            let mut primary = columns_primary();
            primary[0].candidate.source_role = role;
            let (_, trace) = run_yielding(context, rule(fluency), &mut primary);
            assert_eq!(
                texts(&primary)[0] == "三列合并",
                yields,
                "{fluency:?} {role:?} {context:?}"
            );
            // A trusted entry that never yields is not even attempted.
            let attempted = !(role == Trusted
                && context.is_empty()
                && fluency.is_some_and(|fluency| fluency.trusted_without_context.is_none()));
            assert_eq!(trace.get("exact_yield").is_some(), attempted);
            if attempted {
                assert_eq!(trace["exact_yield"]["taken"], yields);
            }
        }
    }

    #[test]
    fn the_entry_a_text_replaced_stays_the_second_row() {
        let full = 12;
        let row = |term: &str, reading: &str, consumed| choice(path(&[(term, reading)]), consumed);
        let first = || row("留学一", "liu xue yi", full);
        let entry = || row("刘学义", "liu xue yi", full);
        let other = || row("流血一", "liu xue yi", full);
        let third = || row("留学以", "liu xue yi", full);
        let partial = || row("留学", "liu xue", 6);
        let kept = |mut list: Vec<ProductDecodeCandidate>| {
            keep_entry_second(&mut list, entry(), full);
            texts(&list).into_iter().map(str::to_owned).collect::<Vec<_>>()
        };
        // Still listed further down: it moves up, nothing else changes.
        assert_eq!(
            kept(vec![first(), other(), entry(), partial()]),
            ["留学一", "刘学义", "流血一", "留学"]
        );
        assert_eq!(
            kept(vec![first(), entry(), other(), partial()]),
            ["留学一", "刘学义", "流血一", "留学"]
        );
        // Displaced: it takes the row of the last complete row that leads the list.
        assert_eq!(
            kept(vec![first(), other(), third(), partial()]),
            ["留学一", "刘学义", "流血一", "留学"]
        );
        // With no other complete row it is added after the first.
        assert_eq!(kept(vec![first(), partial()]), ["留学一", "刘学义", "留学"]);
        assert_eq!(kept(vec![first()]), ["留学一", "刘学义"]);

        // Through the decision: the compiled rule keeps the entry second.
        let mut primary = columns_primary();
        let rule = ExactYield {
            margin: 1.0,
            margin_without_context: None,
            minimum_syllables_without_context: 3,
            fluency: None,
            keeps_entry: true,
            composed_rows_minimum_syllables: None,
        };
        run_yielding("有", Some(rule), &mut primary);
        assert_eq!(texts(&primary)[..2], ["三列合并", "散列合并"]);
        assert!(EXACT_YIELD.keeps_entry && EXACT_YIELD.fluency.is_some());
    }

    /// docs/149: 捕鱼大作战 (a trusted entry with a placeholder weight) arrives as the composed path
    /// that stood in for it, and 不与|大作战 took its first on the word list's 2-point lead.
    #[test]
    fn composed_rows_replace_a_trusted_entry_first_only_under_the_yield_rule() {
        let item = |candidate: Candidate, lexical: f64, language: f64| Scored {
            candidate,
            source: Source::Primary,
            primary_rank: Some(0),
            lexical,
            language,
            association: 0.0,
            unknown: false,
            covered: 0,
            neural: 0.0,
            pronoun: 0.0,
            p2c: None,
            lattice: None,
            p2c_r2l: None,
        };
        let entry = item(
            path(&[("捕鱼", "bu yu"), ("大", "da"), ("作战", "zuo zhan")]),
            19.1,
            -28.7,
        );
        let composed = |lexical: f64, language: f64| {
            item(
                path(&[("不与", "bu yu"), ("大作战", "da zuo zhan")]),
                lexical,
                language,
            )
        };
        let parameters = Parameters {
            language_weight: 1.0,
            association_weight: 0.0,
            neural_weight: 0.0,
            exact_yield: Some(EXACT_YIELD),
            ..DEFAULT_PARAMETERS
        };
        let mut facts = EntryFacts::default();
        facts.whole.insert("捕鱼大作战".to_owned(), true);
        let holds = |context: &str, challenger: &Scored, facts: &EntryFacts| {
            entry_holds(context, &entry, challenger, facts, &parameters)
        };
        // Without a Han context the entry keeps its first, whatever the lead.
        assert!(holds("", &composed(40.0, -20.0), &facts));
        assert!(holds("推荐一款游戏：", &composed(40.0, -20.0), &facts));
        // After one, the composed text needs the rule's lead (6) and must read well itself (-5.5 a
        // syllable): a lead of 0.6, a fluent lead of 29.6, a lead of 39.6 at -6 a syllable.
        assert!(holds("我最近在玩", &composed(16.0, -25.0), &facts));
        assert!(!holds("我最近在玩", &composed(40.0, -20.0), &facts));
        assert!(holds("我最近在玩", &composed(60.0, -30.0), &facts));
        // Another entry of the reading competes as before.
        let mut both = EntryFacts::default();
        both.whole.insert("捕鱼大作战".to_owned(), true);
        both.whole.insert("不与大作战".to_owned(), true);
        assert!(!holds("", &composed(40.0, -20.0), &both));
        // An untrusted entry, or a text that is no entry, keeps the word-list rules.
        let mut untrusted = EntryFacts::default();
        untrusted.whole.insert("捕鱼大作战".to_owned(), false);
        assert!(!holds("", &composed(40.0, -20.0), &untrusted));
        assert!(!holds("", &composed(40.0, -20.0), &EntryFacts::default()));
        // Inputs shorter than four syllables keep them too (个群 for 鸽群 after 建).
        let short = item(path(&[("出嫁", "chu jia"), ("了", "le")]), 11.2, -16.0);
        let mut short_facts = EntryFacts::default();
        short_facts.whole.insert("出嫁了".to_owned(), true);
        let other = item(path(&[("出", "chu"), ("家", "jia"), ("了", "le")]), 30.0, -10.0);
        assert!(!entry_holds("", &short, &other, &short_facts, &parameters));
        // Parameter sets without the rule keep them as well.
        let without = Parameters {
            exact_yield: Some(ExactYield {
                composed_rows_minimum_syllables: None,
                ..EXACT_YIELD
            }),
            ..parameters
        };
        assert!(!entry_holds("", &entry, &composed(40.0, -20.0), &facts, &without));
        assert_eq!(
            NEURAL_PARAMETERS
                .exact_yield
                .and_then(|rule| rule.composed_rows_minimum_syllables),
            Some(4)
        );
    }

    /// The compiled parameter sets as the JSON an experiment file holds (`--parameters` of
    /// run-language-decision-lab.py):
    /// `cargo test -p ime-host-windows print_compiled_parameters -- --ignored --nocapture`.
    #[test]
    #[ignore = "prints the compiled parameters for experiment files"]
    fn print_compiled_parameters() {
        for (name, parameters) in [
            ("fallback", DEFAULT_PARAMETERS),
            ("enhanced", NEURAL_PARAMETERS),
            ("base", BASE_MODEL_PARAMETERS),
        ] {
            println!(
                "parameters={name} {}",
                serde_json::to_string(&parameters).unwrap()
            );
        }
    }

    #[test]
    fn candidates_removed_by_earlier_admission_are_not_recalled() {
        let recall = columns_recall();
        let mut primary = columns_primary();
        let outcome = run(
            Case {
                pairs: &[("三列", 0.95), ("散列", 0.001)],
                exact: false,
                context: "",
                raw: "sanliehebing",
                recall: &recall,
                vetoed: HashSet::from([recall[0].stable_id]),
                locks: Locks::default(),
                parameters: Parameters {
                    language_weight: 3.0,
                    ..DEFAULT_PARAMETERS
                },
            },
            &mut primary,
        );
        assert!(!outcome.changed());
        assert_eq!(texts(&primary), ["散列合并", "散列", "散"]);
    }

    #[test]
    fn a_promoted_recall_keeps_the_replaced_first_and_late_unscored_rows_in_place() {
        let recall = columns_recall();
        let run_with = |fallback_window: f64| {
            let mut late = path(&[("散列", "san lie"), ("合并", "he bing")]);
            late.term = "Excel合并".to_owned();
            let mut primary = vec![
                choice(path(&[("散列", "san lie"), ("合并", "he bing")]), 12),
                choice(
                    path(&[("三", "san"), ("裂", "lie"), ("合并", "he bing")]),
                    12,
                ),
                choice(
                    path(&[("散", "san"), ("裂", "lie"), ("合并", "he bing")]),
                    12,
                ),
                choice(path(&[("散列", "san lie")]), 6),
                choice(late, 12),
            ];
            let outcome = run(
                Case {
                    pairs: &[
                        ("三列", 0.95),
                        ("散列", 0.001),
                        ("三裂", 0.3),
                        ("散裂", 0.2),
                    ],
                    exact: false,
                    context: "",
                    raw: "sanliehebing",
                    recall: &recall,
                    vetoed: HashSet::new(),
                    locks: Locks::default(),
                    parameters: Parameters {
                        language_weight: 3.0,
                        fallback_window,
                        ..DEFAULT_PARAMETERS
                    },
                },
                &mut primary,
            );
            (outcome, primary)
        };
        // Within the fallback window the replaced first stays on the homepage.
        let (outcome, primary) = run_with(1.0e6);
        assert_eq!(
            outcome.promoted,
            Some(("散列合并".to_owned(), "三列合并".to_owned()))
        );
        let shown = texts(&primary);
        assert_eq!(shown[0], "三列合并");
        assert!(shown[..3].contains(&"散列合并"), "{shown:?}");
        assert_eq!(outcome.dropped.len(), 1);
        assert_eq!(&shown[3..], ["散列", "Excel合并"]);
        // A decisive lead may let it go; the homepage size and late unscored rows still hold.
        let (outcome, primary) = run_with(DEFAULT_PARAMETERS.fallback_window);
        let shown = texts(&primary);
        assert_eq!(shown[0], "三列合并");
        assert_eq!(outcome.dropped.len(), 1);
        assert_eq!(&shown[3..], ["散列", "Excel合并"]);
    }

    #[test]
    fn earlier_rule_decisions_and_literal_references_lock_the_first_choice() {
        let recall = columns_recall();
        let strong = [("三列", 0.95), ("散列", 0.001)];
        let run_with = |locks: Locks, context: &'static str| {
            let mut primary = columns_primary();
            let outcome = run(
                Case {
                    pairs: &strong,
                    exact: false,
                    context,
                    raw: "sanliehebing",
                    recall: &recall,
                    vetoed: HashSet::new(),
                    locks,
                    parameters: Parameters {
                        language_weight: 3.0,
                        ..DEFAULT_PARAMETERS
                    },
                },
                &mut primary,
            );
            (outcome, primary)
        };
        // A rule-chosen first stays first; the recalled reading may still fill a vacant slot.
        let (outcome, primary) = run_with(
            Locks {
                first: true,
                homepage: false,
            },
            "",
        );
        assert_eq!(outcome.promoted, None);
        assert_eq!(texts(&primary)[..2], ["散列合并", "三列合并"]);
        // A deliberately limited homepage is left exactly as it was.
        let (outcome, primary) = run_with(
            Locks {
                first: false,
                homepage: true,
            },
            "",
        );
        assert!(!outcome.changed());
        assert_eq!(texts(&primary), ["散列合并", "散列", "散"]);
        // An explicitly referenced literal keeps the first choice.
        let (outcome, primary) =
            run_with(Locks::default(), "请原样输入这个名称：散列合并。再次输入：");
        assert_eq!(outcome.promoted, None);
        assert_eq!(texts(&primary)[0], "散列合并");
    }

    #[test]
    fn a_surface_is_scored_with_its_best_known_segmentation() {
        // The admitted first carries a fragmented segmentation; the recall pool holds the same
        // text as an intact word path. Without the better segmentation, the frequent `三|列`
        // reading would lead the fragmented first by about two points.
        let recall = vec![path(&[("散列", "san lie"), ("合并", "he bing")])];
        let mut primary = vec![
            choice(
                path(&[("散", "san"), ("列", "lie"), ("合并", "he bing")]),
                12,
            ),
            choice(
                path(&[("三", "san"), ("列", "lie"), ("合并", "he bing")]),
                12,
            ),
            choice(path(&[("散列", "san lie")]), 6),
        ];
        let outcome = run(
            Case {
                pairs: &[],
                exact: false,
                context: "",
                raw: "sanliehebing",
                recall: &recall,
                vetoed: HashSet::new(),
                locks: Locks::default(),
                parameters: DEFAULT_PARAMETERS,
            },
            &mut primary,
        );
        assert_eq!(outcome.promoted, None);
        assert_eq!(texts(&primary)[..2], ["散列合并", "三列合并"]);
        // The displayed first keeps its own identity and representation.
        assert_eq!(primary[0].candidate.terms, ["散", "列", "合并"]);
    }

    fn broken_primary() -> Vec<ProductDecodeCandidate> {
        vec![
            choice(path(&[("有怀", "you huai"), ("了", "le")]), 9),
            choice(path(&[("又坏了", "you huai le")]), 9),
            choice(path(&[("有", "you")]), 3),
            choice(path(&[("又怀了", "you huai le")]), 9),
        ]
    }

    #[test]
    fn exact_words_only_promote_and_the_old_first_yields_to_clearly_better_words() {
        let exact = |pairs| Case {
            pairs,
            exact: true,
            context: "",
            raw: "youhuaile",
            recall: &[],
            vetoed: HashSet::new(),
            locks: Locks::default(),
            parameters: DEFAULT_PARAMETERS,
        };
        let mut primary = broken_primary();
        let outcome = run(
            exact(&[
                ("又怀", 0.65),
                ("又坏", 0.3),
                ("坏了", 0.8),
                ("怀了", 0.5),
                ("有怀", 0.01),
            ]),
            &mut primary,
        );
        assert_eq!(
            outcome.promoted,
            Some(("有怀了".to_owned(), "又怀了".to_owned()))
        );
        assert_eq!(texts(&primary), ["又怀了", "又坏了", "有怀了", "有"]);

        let mut primary = broken_primary();
        run(
            exact(&[
                ("又坏", 0.5),
                ("又怀", 0.2),
                ("坏了", 0.8),
                ("怀了", 0.5),
                ("有怀", 0.01),
            ]),
            &mut primary,
        );
        assert_eq!(texts(&primary), ["又坏了", "有怀了", "有", "又怀了"]);
    }

    struct FixedNeural(&'static [(&'static str, f64)]);

    impl NeuralScorer for FixedNeural {
        fn score(
            &self,
            _context: &str,
            candidates: &[&str],
            _context_tokens: usize,
        ) -> Option<Vec<f64>> {
            candidates
                .iter()
                .map(|text| {
                    self.0
                        .iter()
                        .find(|(known, _)| known == text)
                        .map(|(_, value)| *value)
                })
                .collect()
        }
    }

    #[test]
    fn an_n_gram_promotion_stands_unless_the_neural_first_leads_it_clearly() {
        // The n-gram evidence promotes 又怀了; the neural model prefers 又坏了, by about 0.6
        // (near tie) or 1.6 (clear lead) on the neural scale.
        const NEAR: &[(&str, f64)] = &[("有怀了", -3.0), ("又坏了", 1.45), ("又怀了", 0.0)];
        const CLEAR: &[(&str, f64)] = &[("有怀了", -3.0), ("又坏了", 2.45), ("又怀了", 0.0)];
        let lexicon = lexicon();
        let pairs = [
            ("又怀", 0.65),
            ("又坏", 0.3),
            ("坏了", 0.8),
            ("怀了", 0.5),
            ("有怀", 0.01),
        ];
        let guarded = Parameters {
            language_weight: 0.5,
            promotion_margin: 2.0,
            neural_weight: 1.0,
            neural_override_margin: Some(1.0),
            ..DEFAULT_PARAMETERS
        };
        let unguarded = Parameters {
            neural_override_margin: None,
            ..guarded
        };
        for (exact, values, parameters, expected) in [
            // A word list keeps the whole n-gram order; a composed input only its first.
            (true, NEAR, guarded, ["又怀了", "又坏了", "有怀了", "有"]),
            (true, CLEAR, guarded, ["又坏了", "有怀了", "有", "又怀了"]),
            (false, NEAR, guarded, ["又怀了", "又坏了", "有怀了", "有"]),
            (false, CLEAR, guarded, ["又坏了", "又怀了", "有怀了", "有"]),
            (false, NEAR, unguarded, ["又坏了", "又怀了", "有怀了", "有"]),
        ] {
            let mut primary = broken_primary();
            with_file(&bigram_fixture(CHARACTERS, &pairs), |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: "youhuaile",
                    context: "",
                    exact_resolution: exact,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    &[],
                    &[],
                    &HashSet::new(),
                    Locks::default(),
                    &parameters,
                    Some(&FixedNeural(values)),
                    None,
                    "",
                    None,
                )
                .unwrap();
            });
            assert_eq!(texts(&primary), expected, "exact={exact} {values:?}");
        }
    }

    struct Recording(std::cell::RefCell<Vec<Vec<String>>>);

    impl NeuralScorer for Recording {
        fn score(
            &self,
            _context: &str,
            candidates: &[&str],
            _context_tokens: usize,
        ) -> Option<Vec<f64>> {
            self.0
                .borrow_mut()
                .push(candidates.iter().map(|text| (*text).to_owned()).collect());
            Some(vec![0.0; candidates.len()])
        }
    }

    #[test]
    fn a_scoring_tree_over_the_edge_budget_keeps_the_n_gram_decision() {
        // 有怀了 is first and 又怀了 has the best n-gram evidence. The three texts have 8
        // distinct prefixes; 有怀了 and 又怀了 alone have 6.
        let lexicon = lexicon();
        let pairs = [
            ("又怀", 0.65),
            ("又坏", 0.3),
            ("坏了", 0.8),
            ("怀了", 0.5),
            ("有怀", 0.01),
        ];
        for (budget, top_k, base_k, expected) in [
            (8, 8, None, vec![vec!["有怀了", "又坏了", "又怀了"]]),
            // Over the budget the model is not asked and the n-gram decision holds.
            (7, 8, None, vec![]),
            (6, 1, None, vec![vec!["有怀了", "又怀了"]]),
            // Only the base candidates must fit; later ones join while the tree stays in budget.
            (7, 8, Some(1), vec![vec!["有怀了", "又怀了"]]),
            (8, 8, Some(1), vec![vec!["有怀了", "又坏了", "又怀了"]]),
            (5, 8, Some(1), vec![]),
        ] {
            let recording = Recording(std::cell::RefCell::new(Vec::new()));
            let mut primary = broken_primary();
            with_file(&bigram_fixture(CHARACTERS, &pairs), |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: "youhuaile",
                    context: "",
                    exact_resolution: false,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    &[],
                    &[],
                    &HashSet::new(),
                    Locks::default(),
                    &Parameters {
                        neural_edge_budget: budget,
                        neural_top_k: top_k,
                        neural_base_k: base_k,
                        ..NEURAL_PARAMETERS
                    },
                    Some(&recording),
                    None,
                    "",
                    None,
                )
                .unwrap();
            });
            assert_eq!(
                recording.0.into_inner(),
                expected,
                "budget {budget} base {base_k:?}"
            );
            assert_eq!(texts(&primary)[0], "又怀了");
        }
    }

    #[test]
    fn short_dictionary_words_without_context_and_unscored_firsts_are_left_alone() {
        let pairs = [("三列", 0.95), ("散列", 0.001)];
        let mut words = vec![
            choice(path(&[("散列", "san lie")]), 6),
            choice(path(&[("三", "san"), ("列", "lie")]), 6),
        ];
        let outcome = run(
            Case {
                pairs: &pairs,
                exact: true,
                context: "",
                raw: "sanlie",
                recall: &[],
                vetoed: HashSet::new(),
                locks: Locks::default(),
                parameters: Parameters {
                    language_weight: 3.0,
                    ..DEFAULT_PARAMETERS
                },
            },
            &mut words,
        );
        assert!(!outcome.changed());
        assert_eq!(texts(&words), ["散列", "三列"]);

        let recall = columns_recall();
        let mut mixed = columns_primary();
        mixed[0].candidate.term = "Excel合并".to_owned();
        let outcome = run(
            Case {
                pairs: &pairs,
                exact: false,
                context: "",
                raw: "sanliehebing",
                recall: &recall,
                vetoed: HashSet::new(),
                locks: Locks::default(),
                parameters: DEFAULT_PARAMETERS,
            },
            &mut mixed,
        );
        assert!(!outcome.changed());
        assert_eq!(mixed[0].candidate.term, "Excel合并");
    }

    fn single_syllable_lexicon() -> Lexicon {
        let entries = [
            ("绿", "lv", 3_000_000.0),
            ("率", "lv", 1_000_000.0),
            ("律", "lv", 900_000.0),
            ("准确", "zhun que", 50_000.0),
            ("他", "ta", 17_000_000.0),
            ("她", "ta", 7_800_000.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap()
    }

    #[test]
    fn a_one_syllable_first_follows_the_context_only_by_a_clear_lead() {
        let lexicon = single_syllable_lexicon();
        let model = bigram_fixture("预测准确绿率律他她说今天来", &[("确率", 0.9), ("说她", 0.9)]);
        let rule = |margin: f64| Parameters {
            single_syllable: Some(SingleSyllable {
                margin,
                neural: false,
                p2c_weight: 0.0,
            }),
            ..DEFAULT_PARAMETERS
        };
        let lv = || {
            ["绿", "率", "律"]
                .map(|term| choice(path(&[(term, "lv")]), 2))
                .to_vec()
        };
        let ta = || {
            ["他", "她"]
                .map(|term| choice(path(&[(term, "ta")]), 2))
                .to_vec()
        };
        let locked = Locks {
            first: true,
            homepage: false,
        };
        // 准确 makes 率 the clear continuation: it moves first and 绿 stays second. No rule, no
        // Han context (none, or a sentence end), a rule lock or a lead below the margin keep the
        // dictionary first; a converted prefix counts as context. A lone ta stays with its own
        // pronoun rule (off here), whatever the n-gram says after 说.
        for (context, prefix, list, locks, parameters, expected) in [
            ("预测准确", "", lv(), Locks::default(), rule(1.0), ["率", "绿", "律"].as_slice()),
            ("预测准确", "", lv(), Locks::default(), DEFAULT_PARAMETERS, &["绿", "率", "律"]),
            ("", "", lv(), Locks::default(), rule(1.0), &["绿", "率", "律"]),
            ("预测准确。", "", lv(), Locks::default(), rule(1.0), &["绿", "率", "律"]),
            ("预测", "准确", lv(), Locks::default(), rule(1.0), &["率", "绿", "律"]),
            ("预测准确", "", lv(), locked, rule(1.0), &["绿", "率", "律"]),
            ("预测准确", "", lv(), Locks::default(), rule(30.0), &["绿", "率", "律"]),
            ("今天来说", "", ta(), Locks::default(), rule(0.0), &["他", "她"]),
        ] {
            let mut primary = list;
            let raw = if expected[0] == "他" { "ta" } else { "lv" };
            let mut trace = String::new();
            let outcome = with_file(&model, |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: raw,
                    context,
                    exact_resolution: true,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    &[],
                    &[],
                    &HashSet::new(),
                    locks,
                    &parameters,
                    None,
                    None,
                    prefix,
                    Some(&mut trace),
                )
                .unwrap()
            });
            assert_eq!(
                texts(&primary),
                expected,
                "context {context:?} prefix {prefix:?} rule {:?}",
                parameters.single_syllable
            );
            assert_eq!(outcome.promoted.is_some(), expected[0] == "率");
            assert_eq!(outcome.single_syllable, expected[0] == "率");
            // After a Han context the comparison is traced with or without the rule.
            let judged = raw == "lv"
                && super::context_has_han_tail(&format!("{context}{prefix}"))
                && !locks.first;
            assert_eq!(trace.contains("\"single_syllable\":true"), judged, "{trace}");
        }
    }

    /// The model's homophone sets lack 嗯 for en and 束 for su; 於 is outside its vocabulary.
    struct GapP2c;

    impl P2cScorer for GapP2c {
        fn score(
            &self,
            _context: &str,
            _syllables: &[&str],
            candidates: &[&str],
        ) -> Option<Vec<(f64, usize)>> {
            Some(
                candidates
                    .iter()
                    .map(|text| {
                        let floored = text
                            .chars()
                            .filter(|character| "嗯束於".contains(*character))
                            .count();
                        (-0.1 - 20.0 * floored as f64, floored)
                    })
                    .collect(),
            )
        }

        fn knows_characters(&self, text: &str) -> bool {
            !text.contains('於')
        }
    }

    #[test]
    fn a_first_the_p2c_model_cannot_judge_is_decided_without_it() {
        let entries = [
            ("嗯", "en", 9_000_000.0),
            ("恩", "en", 2_000_000.0),
            ("束", "su", 100.0),
            ("素", "su", 50_000.0),
            ("於", "yu", 45_000.0),
            ("于", "yu", 3_000_000.0),
        ]
        .map(|(term, pinyin, weight)| SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let model = bigram_fixture("好的感嗯恩束素於于", &[("感恩", 0.9)]);
        let rule = |gap| Parameters {
            single_syllable: Some(SingleSyllable {
                margin: 1.0,
                neural: false,
                p2c_weight: 1.0,
            }),
            p2c_gap: gap,
            ..DEFAULT_PARAMETERS
        };
        // The floor alone made 恩 the first after any Han context (docs/133). Without the model 嗯
        // stays unless the context asks for 恩 (感恩); `Hold` keeps it even then. A tolerated
        // misreading (束 for su, a weak entry) and a character outside the vocabulary (於) keep
        // the floor.
        for (context, raw, list, gap, expected, judged) in [
            ("好的", "en", ["嗯", "恩"], None, ["恩", "嗯"], None),
            ("好的", "en", ["嗯", "恩"], Some(P2cGap::Abstain), ["嗯", "恩"], Some("Abstain")),
            ("好的", "en", ["嗯", "恩"], Some(P2cGap::Hold), ["嗯", "恩"], Some("Hold")),
            ("感", "en", ["嗯", "恩"], Some(P2cGap::Abstain), ["恩", "嗯"], Some("Abstain")),
            ("感", "en", ["嗯", "恩"], Some(P2cGap::Hold), ["嗯", "恩"], Some("Hold")),
            ("好的", "su", ["束", "素"], Some(P2cGap::Abstain), ["素", "束"], None),
            ("好的", "yu", ["於", "于"], Some(P2cGap::Abstain), ["于", "於"], None),
        ] {
            let mut primary = list.map(|term| choice(path(&[(term, raw)]), 2)).to_vec();
            let parameters = rule(gap);
            let mut trace = String::new();
            with_file(&model, |file| {
                let model = CharacterLanguageModel::load(file).unwrap();
                let scorer = RequestContinuationScorer::new(&model);
                let request = Request {
                    lexicon: &lexicon,
                    raw_pinyin: raw,
                    context,
                    exact_resolution: true,
                    minimum_syllables: 0,
                    product_limit: 9,
                };
                decide(
                    &request,
                    &scorer,
                    &mut primary,
                    &[],
                    &[],
                    &HashSet::new(),
                    Locks::default(),
                    &parameters,
                    None,
                    Some(&GapP2c),
                    "",
                    Some(&mut trace),
                )
                .unwrap()
            });
            assert_eq!(texts(&primary), expected, "{context} {raw} {gap:?} {trace}");
            let trace: serde_json::Value = serde_json::from_str(&trace).unwrap();
            assert_eq!(trace["p2c_gap"].as_str(), judged, "{trace}");
        }
    }

    #[test]
    fn full_covered_primary_first_is_guarded_against_unsupported_fragmented_recall() {
        let mut full = path(&[("建好", "jian hao"), ("仓库", "cang ku")]);
        full.lexical_coverage.covered_syllables = 4;
        let mut unsupported_frag = path(&[("间", "jian"), ("好", "hao"), ("仓库", "cang ku")]);
        unsupported_frag.lexical_coverage.covered_syllables = 2;
        let mut supported_frag = path(&[("男", "nan"), ("的", "de"), ("仓库", "cang ku")]);
        supported_frag.lexical_coverage.covered_syllables = 2;
        let syntax = crate::quantity_syntax::tests::unsupported_fragment_fixture();
        let scored = vec![
            Scored {
                candidate: full,
                source: Source::Primary,
                primary_rank: Some(0),
                lexical: 15.0,
                language: -30.0,
                association: 0.0,
                unknown: false,
                covered: 4,
                neural: -27.0,
                pronoun: 0.0,
                p2c: None,
                lattice: None,
                p2c_r2l: None,
            },
            Scored {
                candidate: unsupported_frag,
                source: Source::Recall,
                primary_rank: None,
                lexical: 15.8,
                language: -24.0,
                association: 0.0,
                unknown: false,
                covered: 2,
                neural: -28.0,
                pronoun: 0.0,
                p2c: None,
                lattice: None,
                p2c_r2l: None,
            },
            Scored {
                candidate: supported_frag,
                source: Source::Recall,
                primary_rank: None,
                lexical: 15.8,
                language: -24.0,
                association: 0.0,
                unknown: false,
                covered: 2,
                neural: -26.0,
                pronoun: 0.0,
                p2c: None,
                lattice: None,
                p2c_r2l: None,
            },
        ];
        // Unsupported fragment never wins without context, and needs replaced_margin (3.0) with context.
        assert_eq!(
            guard_full_covered_primary_first(
                "",
                &scored,
                &NEURAL_PARAMETERS,
                Some(&[0.65, 5.0, 0.0]),
                1,
                Some(&syntax),
            ),
            0
        );
        assert_eq!(
            guard_full_covered_primary_first(
                "我",
                &scored,
                &NEURAL_PARAMETERS,
                Some(&[0.65, 2.5, 0.0]),
                1,
                Some(&syntax),
            ),
            0
        );
        assert_eq!(
            guard_full_covered_primary_first(
                "我",
                &scored,
                &NEURAL_PARAMETERS,
                Some(&[0.65, 4.0, 0.0]),
                1,
                Some(&syntax),
            ),
            1
        );
        // Supported fragment (配|好|环境, 红色|小|点) is not blocked by R7.
        assert_eq!(
            guard_full_covered_primary_first(
                "",
                &scored,
                &NEURAL_PARAMETERS,
                Some(&[0.65, 0.0, 1.2]),
                2,
                Some(&syntax),
            ),
            2
        );
    }

    #[test]
    fn plausibility_judge_promotes_productive_phrase_and_guards_against_implausible_challenger() {
        let mut wrong_phrase = path(&[("见", "jian"), ("好", "hao"), ("环境", "huan jing")]);
        wrong_phrase.lexical_coverage.covered_syllables = 2;
        let mut right_phrase = path(&[("建好", "jian hao"), ("环境", "huan jing")]);
        right_phrase.lexical_coverage.covered_syllables = 4;
        let mut single_word = path(&[("建好仓库", "jian hao cang ku")]);
        single_word.lexical_coverage.covered_syllables = 4;
        let scored = vec![
            Scored {
                candidate: wrong_phrase,
                source: Source::Primary,
                primary_rank: Some(0),
                lexical: 16.0,
                language: -26.0,
                association: 0.0,
                unknown: false,
                covered: 2,
                neural: -24.0,
                pronoun: 0.0,
                p2c: None,
                lattice: None,
                p2c_r2l: None,
            },
            Scored {
                candidate: right_phrase,
                source: Source::Primary,
                primary_rank: Some(1),
                lexical: 15.0,
                language: -25.0,
                association: 0.0,
                unknown: false,
                covered: 4,
                neural: -22.5,
                pronoun: 0.0,
                p2c: None,
                lattice: None,
                p2c_r2l: None,
            },
            Scored {
                candidate: single_word,
                source: Source::Primary,
                primary_rank: Some(2),
                lexical: 16.0,
                language: -25.0,
                association: 0.0,
                unknown: false,
                covered: 4,
                neural: -23.0,
                pronoun: 0.0,
                p2c: None,
                lattice: None,
                p2c_r2l: None,
            },
        ];
        let plaus = HashMap::from([
            ("见好环境".to_owned(), -0.65),
            ("建好环境".to_owned(), 1.55),
        ]);
        let params = Parameters {
            plausibility_weight: 0.5,
            plausibility_promotion_margin: 0.8,
            plausibility_min_gain: 1.5,
            ..NEURAL_PARAMETERS
        };
        // Implausible first (见好环境 -0.65 < -0.45) is rescued to 建好环境 (+1.55).
        assert_eq!(
            refine_first_with_plausibility(
                "",
                &scored,
                &params,
                Some(&[0.75, 0.65, 0.3]),
                &plaus,
                0,
                None,
            ),
            1
        );
        // Already-plausible first (+1.55 >= -0.45) is never overridden.
        let plaus_both_ok = HashMap::from([
            ("见好环境".to_owned(), 0.2),
            ("建好环境".to_owned(), 2.5),
        ]);
        assert_eq!(
            refine_first_with_plausibility(
                "",
                &scored,
                &params,
                Some(&[0.75, 0.85, 0.3]),
                &plaus_both_ok,
                0,
                None,
            ),
            0
        );
        // Single dictionary entry (idx 2, terms.len() == 1) is never replaced by phrase plausibility.
        assert_eq!(
            refine_first_with_plausibility(
                "",
                &scored,
                &params,
                Some(&[0.2, 0.9, 0.5]),
                &plaus,
                2,
                None,
            ),
            2
        );
    }
}
