mod abbreviation_order;
mod alternative_window;
mod app_container;
mod ascii_adjacency;
mod bound_characters;
mod candidate_path;
mod character_language;
mod completion_policy;
mod context_session;
mod daily_use_log;
mod decision_ranker;
mod engine_current;
mod input_config_store;
mod language_decision;
mod mixed_abbreviation;
mod mixed_english;
mod packed_asset;
mod primary_personalization;
mod product_candidates;
mod pronoun_agreement;
mod quantity_syntax;
mod repeated_key;
mod right_context;
mod sentence_language;
mod settings_window;
mod speed_readout;
mod standalone_characters;
mod status_bar;
mod supervisor;
mod typing_speed;
mod typo_repair;
mod word_associations;
mod world_names;

use product_candidates::*;
pub mod user_data_store;

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ascii_adjacency::promote_ascii_neighbor;
use candidate_path::{
    ACTIVE_DECODER_RECALL_BUDGET, CandidateCorrectionPath, CandidateRecallLedger,
};
use cnime_ftrl::{
    CandidateGenerationFeatures, EndBoundaryIndex, ExactContextCandidate, ExactContextIndex,
    Model as FtrlModel, read_model, select_exact_context_candidate,
};
use cnime_phrase_index::batch::{ProductNextwordRuntime, ProductPrediction};
use context_session::{ContextSessionStore, ContextSessionView};
use daily_use_log::{DailyUseCandidatePath, DailyUseObservation, DailyUseRecorder};
use ime_context::{ContextFeaturesV2, surface_recency_distance};
use ime_ipc_protocol::{
    CANDIDATE_FEEDBACK_PROTOCOL_MINOR, CAPABILITY_CANDIDATE_FEEDBACK, CAPABILITY_CONTEXT_SESSION,
    CAPABILITY_DECODE, CAPABILITY_FRONTEND_STATUS, CAPABILITY_HEALTH, CAPABILITY_INPUT_CONFIG,
    CAPABILITY_PARTIAL_DECODE_CANDIDATES, CAPABILITY_RANK, CAPABILITY_SHUTDOWN,
    CAPABILITY_TYPING_STATS, CONTEXT_SESSION_PROTOCOL_MINOR, CandidateFeedbackOutcome,
    CandidateFeedbackRequestPayload, CandidateFeedbackResponsePayload, ContextSnapshotPayload,
    ContextSnapshotSource, DECODER_SCHEMA_VERSION, DecodeCandidatePayload, DecodeCorrectionKind,
    DecodeRequestPayload, DecodeResolutionKind, DecodeResponsePayload, DecodeStatus,
    FRONTEND_STATUS_PROTOCOL_MINOR, Frame, FrontendCommandPayload, FrontendStatusPayload, Health,
    Hello, HelloAck, INPUT_CONFIG_PROTOCOL_MINOR, InputConfigCommand, InputConfigSnapshot,
    LEXICON_SCHEMA_VERSION, MAX_FRAME_BYTES, MIN_COMPATIBLE_PROTOCOL_MINOR, MessageKind,
    PARTIAL_DECODE_CANDIDATES_PROTOCOL_MINOR, PROTOCOL_MINOR, RankRequestPayload,
    RankResponsePayload, RankScorePayload, RequestSequence,
};
use ime_ipc_windows::{
    ClientIdentity, MAX_PIPE_INSTANCES, PipeClient, PipeServer, TransportError,
    random_session_nonce,
};
use ime_lexicon::{
    Candidate, CandidateResolution, CandidateResolutionKind, CorrectionKind, DEFAULT_BEAM_WIDTH,
    IncrementalDecoder, Lexicon, LexiconLayerRole, PinyinCorrection, TolerancePolicy,
    stable_candidate_id,
};
use ime_model_api::{
    CandidateScore, MAX_RANK_DEADLINE_MS, PoolIdentity, RankCandidate, RankRequest,
    WholeCandidatePool,
};
use ime_model_ort::{ModelIdentity, ModelPackagePaths, OrtRanker};
use ime_types::{
    CANDIDATE_PAGE_SIZE, CandidateId, ContextEpoch, ContextId, Generation,
    MAX_CANDIDATES as MAX_UI_CANDIDATES,
};
use ime_user_data::{LearningOutcome, UserData};
use input_config_store::InputConfigStore;
use user_data_store::UserDataStore;
use windows::Win32::System::Threading::GetCurrentProcessId;

const HOST_BUILD_ID: [u8; 16] = *b"CNIME-M04-HOST01";
const PERSISTENT_WAIT: Duration = Duration::from_millis(u32::MAX as u64);
const PERSISTENT_CONNECTION_POLL: Duration = Duration::from_millis(200);
const CORRECTION_FTRL_MIN_CONFIDENCE: f64 = 0.90;
const CORRECTION_FTRL_MIN_DELTA: f64 = 0.50;
const COMPOSITION_FTRL_MIN_FUSED_DELTA: f64 = 0.05;
const COMPOSITION_FTRL_MIN_CROSS_BOUNDARY_PRIORITY_DELTA: f64 = 1.0;
const COMPOSITION_FTRL_MAX_BASE_LOG_SCORE_GAP: f32 = 1.75;
const COMPOSITION_FTRL_MAX_ALTERNATE_BOUNDARY_BASE_LOG_SCORE_GAP: f32 = 5.0;
const COMPOSITION_FTRL_MAX_PAIRWISE_RECALL_BASE_LOG_SCORE_GAP: f32 = 8.0;
const COMPOSITION_PAIRWISE_TAIL_MIN_PROBABILITY: f64 = 0.55;
const COMPOSITION_PAIRWISE_TAIL_MIN_MARGIN: f64 = 0.001;
const COMPOSITION_FTRL_BASE_GAP_PENALTY: f64 = 0.25;
const MAX_COMPOSITION_RERANK_CANDIDATES: usize = 16;
const MAX_CONTEXTUAL_FULL_CANDIDATES: usize = 32;
const MAX_HEAD_BOUNDARY_SHADOW_CANDIDATES: usize = 16;
const MAX_HEAD_BOUNDARY_PROMOTED_POOL_INDEX: usize = 3;
const HEAD_BOUNDARY_MIN_GAIN: f64 = 0.0;
const HEAD_BOUNDARY_MIN_GAIN_ADVANTAGE: f64 = 0.30;
const HEAD_BOUNDARY_MAX_BASE_SCORE_GAP: f32 = 0.75;
const MAX_COMPOSITION_FULL_COVERAGE_ANCHOR_RANK: usize = 4;
const MAX_PRODUCT_WHOLE_CANDIDATES: usize = 8;
const MIN_PRODUCT_TRUSTED_EXACT_WHOLES: usize = 3;
const MAX_PRODUCT_QUALIFIED_EXACT_TAIL_WHOLES: usize = 3;
// Keep the complete protocol-bounded direct lookup for a single syllable so common homophones
// below the first page remain reachable with candidate paging.
const MAX_PRODUCT_SINGLE_SYLLABLE_CANDIDATES: usize = MAX_UI_CANDIDATES;
const MAX_PRODUCT_CORRECTED_CANDIDATES: usize = 3;
const MAX_PRODUCT_PREFIX_CANDIDATES: usize = 2;
// First-page rows an exact phrase leaves to the leading characters of its first syllable before
// its prefix words (docs/116).
const EXACT_PAGE_LEADING_SINGLES: usize = 3;
const MAX_PRODUCT_SINGLE_CANDIDATES: usize = 4;
const MAX_PRODUCT_SEMANTIC_SINGLE_LOOKUP: usize = 64;
// Keep the compact homepage legible: at most three complete compositions, followed by partial
// selection candidates. Independently learned positive word-transition evidence may qualify a
// lower-frequency same-boundary head, but never replaces the protected homepage winner.
const MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES: usize = 3;
const MAX_PRODUCT_ASSOCIATION_HOMEPAGE_CANDIDATES: usize = 2;
const MAX_PRODUCT_ASSOCIATION_HOMEPAGE_BASE_LOG_SCORE_GAP: f32 = 2.5;
// A dictionary hit is a recall fact, not automatically a first-page recommendation. Multi-syllable
// homophones need both modern-frequency evidence and support relative to the strongest exact word.
// The current semantic/context winner is exempt so document context can recover a niche term.
const MIN_PRODUCT_HOMEPAGE_WHOLE_WEIGHT: f32 = 10_000.0;
const MIN_PRODUCT_HOMEPAGE_WHOLE_RELATIVE_WEIGHT: f32 = 0.03;
// Recall-only means that imported data cannot suppress typo correction or outrank trusted data on
// its raw scale. Separately, an arbitrary Top-3 cutoff must not hide every lower-frequency exact
// word, including trusted ones. Admit a small calibrated exact-word tail on the first page while
// retaining a hard count bound; imported entries additionally need same-layer relative support.
const MIN_PRODUCT_HOMEPAGE_RECALL_ONLY_WEIGHT: f32 = 5_000.0;
const MIN_PRODUCT_HOMEPAGE_RECALL_ONLY_RELATIVE_WEIGHT: f32 = 0.20;
const MIN_DECODED_LEXICAL_COVERAGE_NUMERATOR: usize = 2;
const MIN_DECODED_LEXICAL_COVERAGE_DENOMINATOR: usize = 3;
const MIN_ALTERNATE_BOUNDARY_COVERAGE_NUMERATOR: usize = 3;
const MIN_ALTERNATE_BOUNDARY_COVERAGE_DENOMINATOR: usize = 4;
const MAX_PRODUCT_ALTERNATE_BOUNDARY_FAMILIES: usize = 2;
const MAX_PRODUCT_ALTERNATE_BOUNDARY_LOG_SCORE_GAP: f32 = 5.0;
const MAX_PRODUCT_DECODED_FULL_WORD_ALTERNATES: usize = 4;
const MAX_PRODUCT_DECODED_FULL_WORD_ALTERNATE_LOG_SCORE_GAP: f32 = 1.0;
// A complete lexical chain on the less-fragmented pinyin path may challenge a productive
// particle path that exists only after splitting one intact syllable (`gua` -> `gu a`). Keep the
// window narrower than the general alternate-boundary model allowance: this is a structural
// ambiguity safeguard, not permission for a deep low-frequency homophone to replace the decoder.
const MAX_PRODUCT_COMPLETE_PARTICLE_BOUNDARY_LOG_SCORE_GAP: f32 = 1.25;
const MAX_PRODUCT_SAME_BOUNDARY_FINAL_SINGLE_ALTERNATES: usize = 3;
const MAX_PRODUCT_SAME_BOUNDARY_FINAL_SINGLE_ALTERNATE_LOG_SCORE_GAP: f32 = 2.0;
const END_BOUNDARY_ALTERNATE_LOG_ODDS_WEIGHT: f64 = 0.72;
const END_BOUNDARY_ALTERNATE_MIN_LOG_ODDS: f64 = 0.0;
const END_BOUNDARY_ALTERNATE_MAX_BASE_LOG_SCORE_GAP: f32 = 2.0;
const NEXTWORD_PREDICTION_LIMIT_PER_SPAN: usize = 32;
const MAX_NEXTWORD_RERANK_CANDIDATES: usize = 5;
const MAX_NEXTWORD_BASE_LOG_SCORE_GAP: f64 = 1.25;
const MAX_NEXTWORD_PROMOTED_RANK: usize = 3;
const MIN_NEXTWORD_RANK_ADVANTAGE: usize = 2;
const RECENT_DAILY_USE_DECODES: usize = 256;
const MAX_ABBREVIATION_INPUT_BYTES: usize = 32;
const MAX_ABBREVIATION_FINAL_CANDIDATES: usize = 32;
const MAX_ABBREVIATION_PREFIX_INITIALS: usize = 3;

/// Request ids of structured-ranking records traced for training (`CNIME_TRACE_STRUCTURED_DATASET`).
/// The structured context model no longer runs in the service (docs/104).
static NEXT_STRUCTURED_TRACE_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
pub(crate) static QUANTITY_SYNTAX: std::sync::OnceLock<quantity_syntax::QuantitySyntax> =
    std::sync::OnceLock::new();
/// Neural character language model for the primary decision (ONNX Runtime, one session).
static PRIMARY_NEURAL: std::sync::OnceLock<Mutex<ime_model_ort::NeuralLanguageModel>> =
    std::sync::OnceLock::new();
/// The neural model is used regardless of the user's enhanced-model preference: a scoped
/// neural experiment, or `CNIME_TEST_ENHANCED_MODEL` on an isolated test endpoint.
static PRIMARY_NEURAL_FORCED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_NEXTWORD_RERANK_OFF` on an isolated test endpoint: the nextword promotion after a
/// left context is skipped (an ablation; tokenization and completion keep the runtime).
static NEXTWORD_RERANK_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_REPEATED_KEY_OFF` on an isolated test endpoint: no repeated-key rewrite (docs/132).
static REPEATED_KEY_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_EXACT_POOLS` on an isolated test endpoint: after a Han context, an input that is
/// exactly one dictionary entry is judged like a decoded one, with the decoder's other paths in
/// the pool (an experiment, docs/132).
static EXACT_POOLS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_TRAILING_SPACE_BOUNDARY` on an isolated test endpoint: spaces after Chinese text
/// stay in the left context and end the sentence there, as before docs/143 (an ablation).
static TRAILING_SPACE_BOUNDARY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_ENTRY_IDENTITY` on an isolated test endpoint (docs/149 experiment A, not adopted:
/// an entry's own score can be lower than its composed path's, 其他优点 lost to 其他有点): when the
/// decoder's winner of an exact input is a trusted dictionary entry below the homepage weight, it
/// keeps its own one-term representation instead of the same-text composed path.
static ENTRY_IDENTITY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// A trusted dictionary entry of at least this many syllables that is the decoder's winner of an
/// exact input keeps the win without the homepage weight (docs/149 rule B4; 0 = off). Long entries
/// mostly carry a placeholder weight (85 or 100), not a frequency, so the homepage weight let the
/// best composition take the first (吉伊卡哇 to 记忆卡哇, 以家人之名 to 一家人知名): from four
/// syllables 1,045 more of the 150,000 most viewed names come first, at 0.18 broken per 1,000
/// simulated commits (偶像剧是 to 偶像剧式 after 看). `CNIME_TEST_DECODER_ENTRY_OFF` on an isolated
/// test endpoint turns it off, `CNIME_TEST_DECODER_ENTRY3` starts it at three syllables.
static DECODER_ENTRY_SYLLABLES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(DECODER_ENTRY_MINIMUM_SYLLABLES);
const DECODER_ENTRY_MINIMUM_SYLLABLES: usize = 4;
/// `CNIME_TEST_ENTRY_HOLDS` on an isolated test endpoint (docs/149 experiment C, not adopted):
/// without a Han context, the language decision does not replace a trusted dictionary entry that
/// is the first of an exact input, in its own representation, by a composed text.
pub(crate) static ENTRY_HOLDS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_ENTRY_SCORE` on an isolated test endpoint (docs/149 experiment A′, not adopted): in
/// the language decision, a complete row whose text is a dictionary entry of its whole reading
/// keeps the higher of its composed path score and its entry score.
pub(crate) static ENTRY_SCORE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_ENTRY_YIELD_RULE_OFF` on an isolated test endpoint: the yield rule for composed rows
/// against an entry first (docs/149, `ExactYield::composed_rows_minimum_syllables`) is off, as
/// before docs/149 (an ablation).
pub(crate) static ENTRY_YIELD_RULE_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// The user's own words inside a longer input (docs/150; 5 since 11-19, 0 = off): 1 = where the
/// decoder's first reads an own word's syllables over whole terms (不|链库 for 连库 in bulianku),
/// that path with the word in place of those terms is the user's own choice too; 2 = the same,
/// except where the replaced span is one trusted dictionary word of the homepage weight (其中 for
/// 期中); 3 = the same, except where the span's reading has any such word other than the own one;
/// 4 = as 2, and a two-syllable word replaces only one weak dictionary word, or single characters
/// where the dictionary has no word of that reading; 5 = as 4, and the rest of the sentence comes
/// from the pool path that reads best with the words in place, not only from the first.
/// `CNIME_TEST_OWN_TERM_SPANS=<mode>` on an isolated test endpoint.
static OWN_TERM_SPANS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(5);
/// Pool paths that may carry the user's words in mode 5 (docs/150).
const MAX_OWN_SPAN_VARIANTS: usize = 16;
/// `CNIME_TEST_VOWEL_REWRITE` on an isolated test endpoint: the repeated-vowel rule (rule B′,
/// docs/132) applies whenever the repaired first keeps a word across the deleted letter, and the
/// trace records both firsts' language scores so that a margin can be chosen offline.
static VOWEL_REWRITE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_RESPLIT_PREDICTIONS` on an isolated test endpoint: word-extension predictions that
/// split a typed complete syllable are kept, as before rule C (docs/132).
static RESPLIT_PREDICTIONS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_ABBREVIATION_HOMEPAGE` on an isolated test endpoint: an abbreviation is organized
/// like a decoded composition again (three complete rows), as before rule D (docs/132).
static ABBREVIATION_HOMEPAGE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_ABBREVIATION_ORDER_OFF` on an isolated test endpoint: abbreviation candidates keep
/// the abbreviation lexicon's order after a Han context, as before rule S′ (docs/132).
static ABBREVIATION_ORDER_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_TYPO_TRACE` on an isolated test endpoint: for an input with one mistyped key
/// (rule T, docs/132), the trace records every repair with its features and its own decode, so
/// that the choice can be made offline. Use it with `CNIME_TEST_TYPO_REPAIR_OFF`, so that the
/// response and the trace's typed-input row are the typed input's own decode.
static TYPO_TRACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_TYPO_REPAIR_OFF` on an isolated test endpoint: no repair of one mistyped key, as
/// before rule T (docs/132).
static TYPO_REPAIR_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_SUBWORD_LEARNING_OFF` on an isolated test endpoint: disables learning of
/// dictionary-attested `2..=4`-syllable sub-terms assembled across partial selections.
static SUBWORD_LEARNING_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_COMPLETION_CONTEXT_OFF` on an isolated test endpoint: disables context-aware
/// ordering of direct `LexiconFrequency` word completions.
static COMPLETION_CONTEXT_ORDER_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_SOFT_TYPO_OFF` on an isolated test endpoint: disables soft-gated repair of
/// accidental-valid-syllable typos.
static SOFT_TYPO_REPAIR_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_SERVED_PREFIX_WORDS_OFF` on an isolated test endpoint: a first-page prefix word that
/// a complete row of the page already gives keeps its row, as before docs/159 (an ablation).
static SERVED_PREFIX_WORDS_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_FALLBACK_RANKER_RESCUE_OFF` on an isolated test endpoint: disables rescuing a
/// replaced composed first via `ranker_gap` past `fallback_window`, as before docs/161 (an ablation).
/// Words of the reading looked up past the first page's two for such a row (docs/159).
const MAX_SERVED_PREFIX_WORD_LOOKUP: usize = 6;
/// Conditional pinyin-to-character model for the decision ranker (docs/112).
static PRIMARY_P2C: std::sync::OnceLock<Mutex<ime_model_ort::PinyinToCharacterModel>> =
    std::sync::OnceLock::new();
/// Distilled multi-word phrase plausibility judge (docs/164).
static PHRASE_PLAUSIBILITY: std::sync::OnceLock<Mutex<ime_model_ort::PhrasePlausibilityModel>> =
    std::sync::OnceLock::new();
static PRIMARY_LANGUAGE: std::sync::OnceLock<character_language::CharacterLanguageModel> =
    std::sync::OnceLock::new();
static LANGUAGE_DECISION_PARAMETERS: std::sync::OnceLock<language_decision::Parameters> =
    std::sync::OnceLock::new();
/// Decision parameters while the enhanced (neural) model is off.
static BASE_DECISION_PARAMETERS: std::sync::OnceLock<language_decision::Parameters> =
    std::sync::OnceLock::new();

#[derive(Clone, Debug)]
struct ObservedCandidate {
    stable_id: u64,
    text: String,
    consumed_input_bytes: usize,
    before_nextword_rank: usize,
    before_personalization_rank: usize,
    shown_rank: usize,
}

#[derive(Clone, Debug)]
struct ObservedDecode {
    composition_generation: u64,
    learning_epoch: u64,
    feedback_recorded: bool,
    observation_recorded: bool,
    primary_auto_rerank_paused: bool,
    reranked_top1: String,
    session_nonce: u64,
    context_id: u64,
    engine_generation: String,
    raw_pinyin: String,
    converted_prefix: String,
    left_context_chars: usize,
    document_context: String,
    context_semantic_tokens: Vec<String>,
    context_source: String,
    context_snapshot_chars: usize,
    context_immediate_chars: usize,
    context_recent_clause_chars: usize,
    context_model_suffix_chars: usize,
    context_character_backoff_chars: usize,
    context_topic_feature_count: usize,
    context_content_epoch_current: bool,
    context_feature_schema: String,
    context_normalized_clause_chars: usize,
    context_unit_count: usize,
    context_ascii_runs: usize,
    context_numeric_runs: usize,
    context_sentence_boundary_found: bool,
    contextual_full_candidate_count: usize,
    decode_elapsed_us: u64,
    head_boundary_shadow_ranking: Vec<u64>,
    head_boundary_promoted: bool,
    resolution: String,
    correction: String,
    candidates: Vec<ObservedCandidate>,
    decoder_top1: String,
    before_nextword_top1: String,
    before_personalization_top1: String,
    shown_top1: String,
    composition_promoted: bool,
    exact_context_promoted: bool,
    nextword_promoted: bool,
    personalization_changed_top1: bool,
    surface_recency_promoted: bool,
    recall_ledger: CandidateRecallLedger,
    composed_sub_terms: Vec<(u64, Vec<ComposedTerm>)>,
}

struct PersonalizationState {
    writer: Option<mpsc::SyncSender<PersonalizationWrite>>,
    writer_thread: Option<JoinHandle<()>>,
    snapshot: Arc<RwLock<PersonalizationSnapshots>>,
    learning_enabled: bool,
    learning_epoch: Arc<AtomicU64>,
    daily_use_recorder: Option<DailyUseRecorder>,
    recent_decodes: Arc<Mutex<VecDeque<ObservedDecode>>>,
    composition_chains: Mutex<VecDeque<CompositionChain>>,
    recent_commits: Mutex<VecDeque<CommitTrace>>,
}

/// One decode of one composition, as feedback names it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CommitToken {
    session_nonce: u64,
    context_id: u64,
    composition_generation: u64,
}

/// A recent complete selection. When the same pinyin is typed again in the same place shortly
/// after, with the text before it unchanged, the user deleted that commit and whatever came
/// after it in that field: it was a mistake, and what they taught is taken back.
struct CommitTrace {
    token: CommitToken,
    raw_pinyin: String,
    document_context: String,
    committed: Instant,
    /// The learning the commit was chosen with, to rank its retype as if it never happened.
    before: Arc<UserData>,
}

impl CommitTrace {
    fn retyped_by(
        &self,
        session_nonce: u64,
        context_id: u64,
        composition_generation: u64,
        raw_pinyin: &str,
        document_context: &str,
    ) -> bool {
        self.token.session_nonce == session_nonce
            && self.token.context_id == context_id
            && composition_generation > self.token.composition_generation
            && self.raw_pinyin == raw_pinyin
            && self.document_context == document_context
            && self.committed.elapsed() <= RETYPE_WINDOW
    }
}

const RETYPE_WINDOW: Duration = Duration::from_secs(30);
/// How long learning may stay only in memory before it is written (see the writer thread).
const LEARNING_SAVE_INTERVAL: Duration = Duration::from_secs(30);
/// Requests after which learning is written even inside the interval.
const LEARNING_SAVE_REQUESTS: usize = 64;
/// A slip is often deleted together with the word or two typed after it (docs/126).
const MAX_RETRACTABLE_COMMITS: usize = 4;

/// Parts the user selected so far in one composition (割 for geyin, before 引 is chosen).
struct CompositionChain {
    session_nonce: u64,
    context_id: u64,
    /// The converted prefix the next decode of this composition must carry.
    expected_prefix: String,
    text: String,
    pinyin: Vec<String>,
    /// Multi-character parts chosen among rows covering the same input. They are learned only
    /// when the composition completes, with that commit, so deleting the commit takes them back
    /// too and an abandoned composition teaches nothing (docs/155 review).
    partial_choices: Vec<(u64, ChoiceFeedback)>,
}

/// A word the user built from at least two selected parts in one composition.
#[derive(Clone, Debug, PartialEq)]
struct ComposedTerm {
    text: String,
    pinyin: String,
}

/// What completing a composition teaches besides its final selection.
#[derive(Default)]
struct ChainLearning {
    terms: Vec<ComposedTerm>,
    partial_choices: Vec<(u64, ChoiceFeedback)>,
}

impl ChainLearning {
    fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.partial_choices.is_empty()
    }
}

const MAX_COMPOSITION_CHAINS: usize = 16;

fn is_han_character(character: char) -> bool {
    matches!(character as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

/// Whether `text` read `pinyin` is a trusted entry of `lexicon` (not a recall-only one).
fn trusted_lexicon_entry(lexicon: &Lexicon, text: &str, pinyin: &str) -> bool {
    const SCANNED_ENTRIES: usize = 64;
    lexicon
        .query_dictionary_key(pinyin, SCANNED_ENTRIES)
        .is_ok_and(|candidates| {
            candidates
                .iter()
                .any(|candidate| candidate.term == text && candidate.source_role.is_trusted())
        })
}

/// Dictionary words the user built from whole parts of one composition (个人 from 偏|个|人|想),
/// learned with the whole word when the composition completes. A window must start and end on
/// part boundaries and span at least two parts: one that cuts through a part the user chose
/// (重过 from 体重|过重, 确是 from 的确|是) was never built by the user, and learning it replaced
/// everyday firsts (zhongguo → 重过; docs/155 review). Only trusted entries that the lexical
/// admission accepts for learning qualify.
#[allow(clippy::too_many_arguments)]
fn collect_composed_sub_terms(
    lexicon: &Lexicon,
    personalization: &PersonalizationState,
    session_nonce: u64,
    context_id: u64,
    converted_prefix: &str,
    raw_pinyin: &str,
    candidates: &[ProductDecodeCandidate],
    recall_ledger: &CandidateRecallLedger,
) -> Vec<(u64, Vec<ComposedTerm>)> {
    if converted_prefix.is_empty() {
        return Vec::new();
    }
    let Some((chain_text, chain_parts)) =
        personalization.matching_chain(session_nonce, context_id, converted_prefix)
    else {
        return Vec::new();
    };
    let chain_chars: Vec<char> = chain_text.chars().collect();
    let mut chain_syllables: Vec<&str> = Vec::with_capacity(chain_chars.len());
    // Syllable offsets where each chosen part begins, then where the chain ends.
    let mut part_starts = vec![0_usize];
    for part in &chain_parts {
        chain_syllables.extend(part.split_ascii_whitespace());
        part_starts.push(chain_syllables.len());
    }
    if chain_chars.is_empty() || chain_chars.len() != chain_syllables.len() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for choice in candidates {
        if choice.consumed_input_bytes != raw_pinyin.len() {
            continue;
        }
        let term = &choice.candidate.term;
        if term.is_empty() || !term.chars().all(is_han_character) {
            continue;
        }
        let Some(path) = recall_ledger.selected(choice.candidate.stable_id).filter(|path| {
            path.correction.count == 0
                || path.normalized_pinyin.replace(' ', "") == raw_pinyin
        }) else {
            continue;
        };
        let tail_syls: Vec<&str> = path.normalized_pinyin.split_ascii_whitespace().collect();
        let tail_chars: Vec<char> = term.chars().collect();
        if tail_chars.len() != tail_syls.len() {
            continue;
        }
        let total = chain_chars.len() + tail_chars.len();
        if total < 3 {
            continue;
        }
        let mut chars = Vec::with_capacity(total);
        chars.extend_from_slice(&chain_chars);
        chars.extend_from_slice(&tail_chars);
        let mut syllables = Vec::with_capacity(total);
        syllables.extend_from_slice(&chain_syllables);
        syllables.extend_from_slice(&tail_syls);
        // The final selection is one more part.
        let mut boundaries = part_starts.clone();
        boundaries.push(total);
        let mut sub_terms: Vec<ComposedTerm> = Vec::new();
        for (index, &start) in boundaries.iter().enumerate() {
            for &end in boundaries.iter().skip(index + 2) {
                if !(2..=4).contains(&(end - start)) || (start == 0 && end == total) {
                    continue;
                }
                let sub_text: String = chars[start..end].iter().collect();
                let sub_pinyin = syllables[start..end].join(" ");
                if sub_terms
                    .iter()
                    .any(|existing| existing.text == sub_text && existing.pinyin == sub_pinyin)
                {
                    continue;
                }
                if trusted_lexicon_entry(lexicon, &sub_text, &sub_pinyin)
                    && QUANTITY_SYNTAX
                        .get()
                        .is_none_or(|syntax| syntax.allows_learned_lexical_term(&sub_text))
                {
                    sub_terms.push(ComposedTerm {
                        text: sub_text,
                        pinyin: sub_pinyin,
                    });
                }
            }
        }
        if !sub_terms.is_empty() {
            out.push((choice.candidate.stable_id, sub_terms));
        }
    }
    out
}

struct PersonalizationSnapshots {
    enabled: Arc<UserData>,
    manual: Arc<UserData>,
}
impl PersonalizationSnapshots {
    fn new(data: &UserData) -> Self {
        let manual = Arc::new(data.manual_dictionary_snapshot());
        let mut enabled = data.clone();
        enabled.set_learning_enabled(true);
        Self {
            enabled: Arc::new(enabled),
            manual,
        }
    }
    fn publish(target: &RwLock<Self>, data: &UserData) {
        let next = Self::new(data);
        *target
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
    }
}

struct CandidateFeedbackWrite {
    stable_id: u64,
    learning_epoch: u64,
    /// False when only `composed` is learned (a partial or first-row final selection).
    record_selection: bool,
    contextual: Option<ContextualFeedback>,
    composed: Vec<ComposedTerm>,
    choice: Option<ChoiceFeedback>,
    /// The composition's earlier multi-character parts (see [`CompositionChain`]).
    partial_choices: Vec<(u64, ChoiceFeedback)>,
    commit: CommitToken,
    reply: mpsc::SyncSender<CandidateFeedbackOutcome>,
}
enum PersonalizationWrite {
    Feedback(Box<CandidateFeedbackWrite>),
    Clear(mpsc::SyncSender<io::Result<()>>),
    Undo(mpsc::SyncSender<io::Result<bool>>),
    /// Takes back what this commit taught, if it was the last thing learned.
    Retract(CommitToken),
}

/// A selection among the candidates covering the same input, for the user's long-term choice
/// counts (docs/126).
struct ChoiceFeedback {
    with_context: bool,
    rivals: Vec<u64>,
    /// The selection was not shown first.
    correction: bool,
}

/// What one complete or multi-character partial selection teaches.
struct SelectionFeedback {
    is_complete: bool,
    contextual: Option<ContextualFeedback>,
    choice: ChoiceFeedback,
}

const MAX_CHOICE_RIVALS: usize = 16;

struct ContextualFeedback {
    context: String,
    semantic_tokens: Vec<String>,
    raw_pinyin: String,
    selected_text: String,
    selected_pinyin: String,
    selected_is_composed_path: bool,
    rejected_top_text: Option<String>,
}

impl PersonalizationState {
    fn open_configured(
        path: &std::path::Path,
        learning_enabled: bool,
        daily_use_log: Option<&std::path::Path>,
    ) -> io::Result<Self> {
        let daily_use_recorder = daily_use_log.map(DailyUseRecorder::open).transpose()?;
        let path = path.to_owned();
        let snapshot = Arc::new(RwLock::new(PersonalizationSnapshots::new(
            &UserData::default(),
        )));
        let writer_snapshot = Arc::clone(&snapshot);
        let learning_epoch = Arc::new(AtomicU64::new(0));
        let writer_epoch = Arc::clone(&learning_epoch);
        let recent_decodes = Arc::new(Mutex::new(VecDeque::<ObservedDecode>::with_capacity(
            RECENT_DAILY_USE_DECODES,
        )));
        let writer_recent = Arc::clone(&recent_decodes);
        let (writer, requests) = mpsc::sync_channel::<PersonalizationWrite>(64);
        let (initialized_tx, initialized_rx) = mpsc::sync_channel(1);
        let writer_thread = thread::Builder::new()
            .name("cnime-personalization-writer".to_owned())
            .spawn(move || {
                let mut store = match UserDataStore::open(path) {
                    Ok(store) => store,
                    Err(error) => {
                        let _ = initialized_tx.send(Err(error));
                        return;
                    }
                };
                PersonalizationSnapshots::publish(&writer_snapshot, store.data());
                if initialized_tx.send(Ok(())).is_err() {
                    return;
                }
                // The learning from before each of the last few learned commits, oldest first:
                // an undo restores the newest, a retyped commit takes back itself and all
                // learned after it.
                let mut retractable: VecDeque<(CommitToken, UserData)> = VecDeque::new();
                // Learning lives in memory, where ranking reads it. The snapshot is written like a
                // periodic database save: once the oldest unwritten change is
                // `LEARNING_SAVE_INTERVAL` old or `LEARNING_SAVE_REQUESTS` requests came in
                // since the last save, when the writer stops, and at once for what the user asks
                // (clearing, undo). A crash loses at most that much learning; the IME is never
                // kept waiting on a write.
                let mut unsaved_since: Option<Instant> = None;
                let mut requests_since_save = 0_usize;
                let save = |store: &mut UserDataStore,
                            unsaved_since: &mut Option<Instant>,
                            requests_since_save: &mut usize| {
                    match store.flush() {
                        Ok(()) => {
                            *unsaved_since = None;
                            *requests_since_save = 0;
                        }
                        // Kept in memory; tried again after another interval.
                        Err(error) => {
                            eprintln!("learning could not be written: {error}");
                            *unsaved_since = Some(Instant::now());
                        }
                    }
                };
                loop {
                    if store.has_unwritten_learning() {
                        let since = *unsaved_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= LEARNING_SAVE_INTERVAL
                            || requests_since_save >= LEARNING_SAVE_REQUESTS
                        {
                            save(&mut store, &mut unsaved_since, &mut requests_since_save);
                        }
                    } else {
                        unsaved_since = None;
                        requests_since_save = 0;
                    }
                    let received = match unsaved_since {
                        Some(since) => requests
                            .recv_timeout(LEARNING_SAVE_INTERVAL.saturating_sub(since.elapsed())),
                        None => requests
                            .recv()
                            .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
                    };
                    let request = match received {
                        Ok(request) => {
                            requests_since_save += 1;
                            request
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            save(&mut store, &mut unsaved_since, &mut requests_since_save);
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let request = match request {
                        PersonalizationWrite::Feedback(request) => *request,
                        PersonalizationWrite::Retract(commit) => {
                            // Unlike an undo the user asks for, the decodes since stay
                            // learnable: the retyped composition is the one being corrected.
                            // What was learned after it in the same field was deleted with it;
                            // learning elsewhere since keeps everything.
                            let same_field = |learned: &CommitToken| {
                                learned.session_nonce == commit.session_nonce
                                    && learned.context_id == commit.context_id
                            };
                            let first = retractable.iter().position(|(learned, _)| {
                                same_field(learned)
                                    && learned.composition_generation
                                        >= commit.composition_generation
                            });
                            if let Some(index) = first
                                && retractable
                                    .range(index..)
                                    .all(|(learned, _)| same_field(learned))
                                && let Some((_, previous)) =
                                    retractable.split_off(index).pop_front()
                            {
                                match store.restore_learning_from(&previous) {
                                    Ok(()) => {
                                        PersonalizationSnapshots::publish(
                                            &writer_snapshot,
                                            store.data(),
                                        );
                                        println!(
                                            "learning_retracted generation={}",
                                            commit.composition_generation
                                        );
                                    }
                                    Err(error) => {
                                        eprintln!("retyped commit could not be retracted: {error}");
                                    }
                                }
                            }
                            continue;
                        }
                        PersonalizationWrite::Clear(reply) => {
                            let result = store.clear_learned();
                            if result.is_ok() {
                                writer_epoch.fetch_add(1, Ordering::AcqRel);
                                for decode in writer_recent
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .iter_mut()
                                {
                                    decode.feedback_recorded = true;
                                }
                                PersonalizationSnapshots::publish(&writer_snapshot, store.data());
                                retractable.clear();
                            }
                            let _ = reply.send(result);
                            continue;
                        }
                        PersonalizationWrite::Undo(reply) => {
                            // An undo the user asks for is written before it is confirmed.
                            let result = if let Some((_, previous)) = retractable.back() {
                                store
                                    .restore_learning_from(previous)
                                    .and_then(|()| store.flush())
                                    .map(|()| true)
                            } else {
                                Ok(false)
                            };
                            if matches!(result, Ok(true)) {
                                writer_epoch.fetch_add(1, Ordering::AcqRel);
                                for decode in writer_recent
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                                    .iter_mut()
                                {
                                    decode.feedback_recorded = true;
                                }
                                PersonalizationSnapshots::publish(&writer_snapshot, store.data());
                                retractable.clear();
                            }
                            let _ = reply.send(result);
                            continue;
                        }
                    };
                    let enabled = if ime_preferences_windows::active() {
                        ime_preferences_windows::current()
                            .preferences
                            .privacy
                            .learning
                    } else {
                        learning_enabled
                    };
                    if !enabled || request.learning_epoch != writer_epoch.load(Ordering::Acquire) {
                        let _ = request
                            .reply
                            .send(CandidateFeedbackOutcome::SuppressedDisabled);
                        continue;
                    }
                    let time_bucket = current_learning_time_bucket();
                    if let Err(error) = store.set_learning_enabled(true) {
                        eprintln!("learning preference could not be persisted: {error}");
                        let _ = request.reply.send(CandidateFeedbackOutcome::PersistFailed);
                        continue;
                    }
                    let before = store.data().clone();
                    let persisted = match request.contextual.as_ref() {
                        _ if !request.record_selection => Ok(LearningOutcome::UnknownEntry),
                        Some(feedback) => store.record_candidate_selection_with_context(
                            request.stable_id,
                            time_bucket,
                            &feedback.context,
                            &feedback.semantic_tokens,
                            &feedback.raw_pinyin,
                            &feedback.selected_text,
                            &feedback.selected_pinyin,
                            feedback.selected_is_composed_path,
                            feedback.rejected_top_text.as_deref(),
                        ),
                        None => store.record_candidate_selection(request.stable_id, time_bucket),
                    };
                    let persisted = match persisted {
                        Ok(mut outcome) if !request.composed.is_empty() => {
                            let mut err = None;
                            for term in &request.composed {
                                match store.record_composed_term(
                                    time_bucket,
                                    &term.text,
                                    &term.pinyin,
                                ) {
                                    Ok(LearningOutcome::Updated) => {
                                        outcome = LearningOutcome::Updated;
                                    }
                                    Ok(_) => {}
                                    Err(error) => {
                                        err = Some(error);
                                        break;
                                    }
                                }
                            }
                            match err {
                                Some(error) => Err(error),
                                None => Ok(outcome),
                            }
                        }
                        other => other,
                    };
                    // A first row the user kept counts only where their own choices already
                    // compete: elsewhere accepting our default is no evidence it was right.
                    let persisted = match (persisted, request.choice.as_ref()) {
                        (Ok(outcome), Some(choice))
                            if choice.correction
                                || std::iter::once(&request.stable_id)
                                    .chain(&choice.rivals)
                                    .any(|&id| {
                                        store.data().candidate_choice_count(
                                            id,
                                            choice.with_context,
                                            time_bucket,
                                            false,
                                        ) > 0.0
                                    }) =>
                        {
                            store
                                .record_candidate_choice(
                                    request.stable_id,
                                    choice.with_context,
                                    time_bucket,
                                )
                                .map(|counted| {
                                    if counted == LearningOutcome::Updated {
                                        counted
                                    } else {
                                        outcome
                                    }
                                })
                        }
                        (persisted, _) => persisted,
                    };
                    // The composition's earlier parts, under the same rule, with this commit.
                    let persisted = persisted.and_then(|mut outcome| {
                        for (part_id, part) in &request.partial_choices {
                            let competes = part.correction
                                || std::iter::once(part_id).chain(&part.rivals).any(|&id| {
                                    store.data().candidate_choice_count(
                                        id,
                                        part.with_context,
                                        time_bucket,
                                        false,
                                    ) > 0.0
                                });
                            if competes
                                && store.record_candidate_choice(
                                    *part_id,
                                    part.with_context,
                                    time_bucket,
                                )? == LearningOutcome::Updated
                            {
                                outcome = LearningOutcome::Updated;
                            }
                        }
                        Ok(outcome)
                    });
                    let kept_first = request
                        .choice
                        .as_ref()
                        .is_some_and(|choice| !choice.correction);
                    let outcome = match persisted {
                        Ok(outcome) => {
                            PersonalizationSnapshots::publish(&writer_snapshot, store.data());
                            if outcome == LearningOutcome::Updated {
                                if retractable.len() == MAX_RETRACTABLE_COMMITS {
                                    retractable.pop_front();
                                }
                                retractable.push_back((request.commit, before));
                            }
                            match outcome {
                                LearningOutcome::Updated => CandidateFeedbackOutcome::Updated,
                                LearningOutcome::SuppressedDisabled
                                | LearningOutcome::SuppressedPrivate => {
                                    CandidateFeedbackOutcome::SuppressedDisabled
                                }
                                LearningOutcome::UnknownEntry if kept_first => {
                                    CandidateFeedbackOutcome::SuppressedDisabled
                                }
                                LearningOutcome::UnknownEntry => {
                                    CandidateFeedbackOutcome::UnknownCandidate
                                }
                            }
                        }
                        Err(error) => {
                            eprintln!("candidate feedback persistence failed: {error}");
                            CandidateFeedbackOutcome::PersistFailed
                        }
                    };
                    let _ = request.reply.send(outcome);
                }
                if let Err(error) = store.flush() {
                    eprintln!("learning could not be written before the writer stopped: {error}");
                }
            })?;
        initialized_rx
            .recv()
            .map_err(|_| io::Error::other("personalization writer stopped during startup"))??;
        Ok(Self {
            writer: Some(writer),
            writer_thread: Some(writer_thread),
            snapshot,
            learning_enabled,
            learning_epoch,
            daily_use_recorder,
            recent_decodes,
            composition_chains: Mutex::new(VecDeque::with_capacity(MAX_COMPOSITION_CHAINS)),
            recent_commits: Mutex::new(VecDeque::new()),
        })
    }

    fn snapshot(&self) -> Arc<UserData> {
        let snapshots = self
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(if self.learning_enabled() {
            &snapshots.enabled
        } else {
            &snapshots.manual
        })
    }

    /// The learning one decode is ranked with. A retype of a recent commit is ranked as if that
    /// commit had not been learned, rather than offering the deleted word again; observing the
    /// decode then takes it back.
    fn decode_snapshot(
        &self,
        session_nonce: u64,
        context_id: u64,
        composition_generation: u64,
        raw_pinyin: &str,
        document_context: &str,
    ) -> Arc<UserData> {
        if self.learning_enabled()
            && let Some(before) = self
                .recent_commits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .rev()
                .find(|trace| {
                    trace.retyped_by(
                        session_nonce,
                        context_id,
                        composition_generation,
                        raw_pinyin,
                        document_context,
                    )
                })
                .map(|trace| Arc::clone(&trace.before))
        {
            return before;
        }
        self.snapshot()
    }

    fn learning_enabled(&self) -> bool {
        if ime_preferences_windows::active() {
            ime_preferences_windows::current()
                .preferences
                .privacy
                .learning
        } else {
            self.learning_enabled
        }
    }
    fn clear_learning(&self) -> io::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.writer
            .as_ref()
            .ok_or_else(|| io::Error::other("学习服务未启动"))?
            .send(PersonalizationWrite::Clear(reply))
            .map_err(|_| io::Error::other("学习服务已停止"))?;
        response
            .recv()
            .map_err(|_| io::Error::other("学习服务未返回结果"))?
    }
    fn undo_learning(&self) -> io::Result<bool> {
        let (reply, response) = mpsc::sync_channel(1);
        self.writer
            .as_ref()
            .ok_or_else(|| io::Error::other("学习服务未启动"))?
            .send(PersonalizationWrite::Undo(reply))
            .map_err(|_| io::Error::other("学习服务已停止"))?;
        response
            .recv()
            .map_err(|_| io::Error::other("学习服务未返回结果"))?
    }

    fn record_candidate_selection(
        &self,
        session_nonce: u64,
        context_id: u64,
        composition_generation: u64,
        stable_id: u64,
    ) -> CandidateFeedbackOutcome {
        if !self.learning_enabled() {
            return CandidateFeedbackOutcome::SuppressedDisabled;
        }
        let (reply, response) = mpsc::sync_channel(1);
        let Some(writer) = self.writer.as_ref() else {
            return CandidateFeedbackOutcome::PersistFailed;
        };
        let learning_epoch = self.learning_epoch.load(Ordering::Acquire);
        let chain =
            self.composed_term(session_nonce, context_id, composition_generation, stable_id);
        let commit = CommitToken {
            session_nonce,
            context_id,
            composition_generation,
        };
        let (record_selection, contextual, choice) =
            match self.contextual_feedback(commit, learning_epoch, stable_id) {
                // A multi-character part waits on its composition chain and is learned with the
                // commit that completes it (docs/155 review).
                Ok(selection) if !selection.is_complete => {
                    self.attach_partial_choice(session_nonce, context_id, stable_id, selection.choice);
                    return CandidateFeedbackOutcome::UnknownCandidate;
                }
                Ok(selection) => (
                    selection.choice.correction,
                    selection.contextual,
                    Some(selection.choice),
                ),
                // A part is no ranking evidence of its own; the word the parts built still is.
                Err(_) if !chain.is_empty() => (false, None, None),
                Err(outcome) => return outcome,
            };
        if writer
            .send(PersonalizationWrite::Feedback(Box::new(
                CandidateFeedbackWrite {
                    stable_id,
                    learning_epoch,
                    record_selection,
                    contextual,
                    composed: chain.terms,
                    choice,
                    partial_choices: chain.partial_choices,
                    commit,
                    reply,
                },
            )))
            .is_err()
        {
            return CandidateFeedbackOutcome::PersistFailed;
        }
        response
            .recv()
            .unwrap_or(CandidateFeedbackOutcome::PersistFailed)
    }

    fn matching_chain(
        &self,
        session_nonce: u64,
        context_id: u64,
        prefix: &str,
    ) -> Option<(String, Vec<String>)> {
        if prefix.is_empty() {
            return None;
        }
        let chains = self
            .composition_chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        chains
            .iter()
            .rev()
            .find(|chain| {
                chain.session_nonce == session_nonce
                    && chain.context_id == context_id
                    && chain.expected_prefix == prefix
            })
            .map(|chain| (chain.text.clone(), chain.pinyin.clone()))
    }

    /// A multi-character part's choice, kept on the chain the part just extended.
    fn attach_partial_choice(
        &self,
        session_nonce: u64,
        context_id: u64,
        stable_id: u64,
        choice: ChoiceFeedback,
    ) {
        let mut chains = self
            .composition_chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(chain) = chains
            .iter_mut()
            .rev()
            .find(|chain| chain.session_nonce == session_nonce && chain.context_id == context_id)
        {
            chain.partial_choices.push((stable_id, choice));
        }
    }

    /// Chains the parts the user selects inside one composition: a selection covering only the
    /// front of the pinyin (割 for geyin) is remembered against the prefix the next decode of the
    /// same context must carry; the selection that completes the pinyin (引 for yin after 割)
    /// returns the whole word, the dictionary words built from whole parts and the parts' choices.
    /// Corrected or abbreviated readings, non-Han parts and prefixes this chain did not build end
    /// the chain.
    fn composed_term(
        &self,
        session_nonce: u64,
        context_id: u64,
        composition_generation: u64,
        stable_id: u64,
    ) -> ChainLearning {
        let Some((prefix, raw_bytes, consumed, text, pinyin, attested_sub_terms)) = (|| {
            let recent = self
                .recent_decodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let decode = recent.iter().rev().find(|decode| {
                decode.session_nonce == session_nonce
                    && decode.context_id == context_id
                    && decode.composition_generation == composition_generation
            })?;
            let selected = decode
                .candidates
                .iter()
                .find(|candidate| candidate.stable_id == stable_id)?;
            // A part read exactly as typed is uncorrected even when the decode of the whole
            // input corrected another stretch (了 of leshui beside 泪水; docs/116).
            let typed = decode
                .raw_pinyin
                .get(..selected.consumed_input_bytes)
                .unwrap_or_default();
            let path = decode.recall_ledger.selected(stable_id).filter(|path| {
                path.correction.count == 0 || path.normalized_pinyin.replace(' ', "") == typed
            });
            let attested = decode
                .composed_sub_terms
                .iter()
                .find(|(id, _)| *id == stable_id)
                .map(|(_, terms)| terms.clone())
                .unwrap_or_default();
            Some((
                decode.converted_prefix.clone(),
                decode.raw_pinyin.len(),
                selected.consumed_input_bytes,
                selected.text.clone(),
                path.map(|path| path.normalized_pinyin.clone()),
                attested,
            ))
        })() else {
            return ChainLearning::default();
        };
        let mut chains = self
            .composition_chains
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = chains
            .iter()
            .position(|chain| {
                chain.session_nonce == session_nonce && chain.context_id == context_id
            })
            .and_then(|index| chains.remove(index))
            .filter(|chain| chain.expected_prefix == prefix);
        let Some(pinyin) = pinyin.filter(|pinyin| {
            !text.is_empty()
                && text.chars().all(is_han_character)
                && pinyin.split_ascii_whitespace().count() == text.chars().count()
        }) else {
            return ChainLearning::default();
        };
        let mut chain = match previous {
            Some(chain) => chain,
            None if prefix.is_empty() => CompositionChain {
                session_nonce,
                context_id,
                expected_prefix: String::new(),
                text: String::new(),
                pinyin: Vec::new(),
                partial_choices: Vec::new(),
            },
            None => return ChainLearning::default(),
        };
        chain.text.push_str(&text);
        chain.pinyin.push(pinyin);
        if consumed < raw_bytes {
            chain.expected_prefix = format!("{prefix}{text}");
            if chains.len() == MAX_COMPOSITION_CHAINS {
                chains.pop_front();
            }
            chains.push_back(chain);
            return ChainLearning::default();
        }
        if chain.pinyin.len() < 2 {
            return ChainLearning::default();
        }
        let mut learned = ChainLearning {
            terms: Vec::new(),
            partial_choices: std::mem::take(&mut chain.partial_choices),
        };
        // The store keeps built words of two to eight characters (docs/114).
        if chain.text.chars().count() <= 8 {
            learned.terms.push(ComposedTerm {
                text: chain.text,
                pinyin: chain.pinyin.join(" "),
            });
        }
        for sub in attested_sub_terms {
            if !learned
                .terms
                .iter()
                .any(|existing| existing.text == sub.text && existing.pinyin == sub.pinyin)
            {
                learned.terms.push(sub);
            }
        }
        learned
    }

    fn contextual_feedback(
        &self,
        commit: CommitToken,
        learning_epoch: u64,
        stable_id: u64,
    ) -> Result<SelectionFeedback, CandidateFeedbackOutcome> {
        let mut recent = self
            .recent_decodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let decode = recent
            .iter_mut()
            .rev()
            .find(|decode| {
                decode.session_nonce == commit.session_nonce
                    && decode.context_id == commit.context_id
                    && decode.composition_generation == commit.composition_generation
            })
            .ok_or(CandidateFeedbackOutcome::UnknownCandidate)?;
        if decode.feedback_recorded || decode.learning_epoch != learning_epoch {
            return Err(CandidateFeedbackOutcome::UnknownCandidate);
        }
        let selected = decode
            .candidates
            .iter()
            .find(|candidate| candidate.stable_id == stable_id)
            .ok_or(CandidateFeedbackOutcome::UnknownCandidate)?;
        let is_complete = selected.consumed_input_bytes == decode.raw_pinyin.len();
        let is_multichar_partial = !is_complete
            && selected.text.chars().count() >= 2
            && selected.text.chars().all(is_han_character);
        if !is_complete && !is_multichar_partial {
            return Err(CandidateFeedbackOutcome::UnknownCandidate);
        }
        let target_consumed = selected.consumed_input_bytes;
        let same_span_correction = decode
            .candidates
            .iter()
            .take_while(|candidate| candidate.stable_id != stable_id)
            .any(|candidate| candidate.consumed_input_bytes == target_consumed);
        let correction = if is_complete {
            selected.shown_rank > 1
        } else {
            same_span_correction
        };
        let choice = ChoiceFeedback {
            with_context: !decode.document_context.is_empty(),
            rivals: decode
                .candidates
                .iter()
                .filter(|candidate| {
                    candidate.consumed_input_bytes == target_consumed
                        && candidate.stable_id != stable_id
                })
                .take(MAX_CHOICE_RIVALS)
                .map(|candidate| candidate.stable_id)
                .collect(),
            correction,
        };
        if is_complete && !decode.document_context.is_empty() {
            let mut commits = self
                .recent_commits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if commits.len() == MAX_RETRACTABLE_COMMITS {
                commits.pop_front();
            }
            commits.push_back(CommitTrace {
                token: commit,
                raw_pinyin: decode.raw_pinyin.clone(),
                document_context: decode.document_context.clone(),
                committed: Instant::now(),
                before: self.snapshot(),
            });
        }
        if !is_complete || !correction {
            // Accepting our own default (or a partial span's top choice) teaches no contextual
            // correction; it only updates long-term choice counts where choices already compete.
            decode.feedback_recorded = true;
            return Ok(SelectionFeedback {
                is_complete,
                contextual: None,
                choice,
            });
        }
        let rejected_top = decode
            .candidates
            .first()
            .ok_or(CandidateFeedbackOutcome::UnknownCandidate)?;
        let selected_path = decode
            .recall_ledger
            .selected(stable_id)
            .ok_or(CandidateFeedbackOutcome::UnknownCandidate)?;
        let feedback = (!decode.document_context.is_empty()).then(|| ContextualFeedback {
            context: decode.document_context.clone(),
            semantic_tokens: decode.context_semantic_tokens.clone(),
            raw_pinyin: decode.raw_pinyin.clone(),
            selected_text: selected.text.clone(),
            selected_pinyin: selected_path.normalized_pinyin.clone(),
            // Repeated selections of a decoder-built path become a learned word; words outside
            // the system's lexical admission (verb phrases and the like) are not collected.
            selected_is_composed_path: selected_path.terms.len() > 1
                && QUANTITY_SYNTAX
                    .get()
                    .is_some_and(|syntax| syntax.allows_learned_lexical_term(&selected.text)),
            rejected_top_text: (selected.shown_rank > 1
                && rejected_top.consumed_input_bytes == decode.raw_pinyin.len())
            .then(|| rejected_top.text.clone()),
        });
        decode.feedback_recorded = true;
        Ok(SelectionFeedback {
            is_complete: true,
            contextual: feedback,
            choice,
        })
    }

    fn observe_decode(&self, mut decode: ObservedDecode) {
        if ime_preferences_windows::active() {
            let config = ime_preferences_windows::current();
            if !config.preferences.privacy.learning && !config.preferences.privacy.observations {
                return;
            }
        }
        let retyped = {
            let mut commits = self
                .recent_commits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let same_field = |trace: &CommitTrace| {
                trace.token.session_nonce == decode.session_nonce
                    && trace.token.context_id == decode.context_id
            };
            let found = commits.iter().rposition(|trace| {
                trace.retyped_by(
                    decode.session_nonce,
                    decode.context_id,
                    decode.composition_generation,
                    &decode.raw_pinyin,
                    &decode.document_context,
                )
            });
            found.and_then(|index| {
                // The commits after it in this field were deleted with it.
                let mut later = commits.split_off(index);
                let retyped = later.pop_front()?.token;
                commits.extend(later.into_iter().filter(|trace| !same_field(trace)));
                Some(retyped)
            })
        };
        if let Some(token) = retyped
            && let Some(writer) = self.writer.as_ref()
        {
            // Never wait on the writer here; a full queue only loses this retraction.
            let _ = writer.try_send(PersonalizationWrite::Retract(token));
        }
        let mut recent = self
            .recent_decodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        decode.feedback_recorded = recent.iter().any(|previous| {
            previous.session_nonce == decode.session_nonce
                && previous.context_id == decode.context_id
                && previous.composition_generation == decode.composition_generation
                && previous.feedback_recorded
        });
        decode.observation_recorded = recent.iter().any(|previous| {
            previous.session_nonce == decode.session_nonce
                && previous.context_id == decode.context_id
                && previous.composition_generation == decode.composition_generation
                && previous.observation_recorded
        });
        if recent.len() == RECENT_DAILY_USE_DECODES {
            recent.pop_front();
        }
        recent.push_back(decode);
    }

    fn record_daily_use_selection(
        &self,
        session_nonce: u64,
        context_id: u64,
        source_generation: u64,
        stable_id: u64,
    ) {
        let Some(recorder) = self.daily_use_recorder.as_ref() else {
            return;
        };
        let observation = {
            let mut recent = self
                .recent_decodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(decode) = recent.iter_mut().rev().find(|decode| {
                decode.session_nonce == session_nonce
                    && decode.context_id == context_id
                    && decode.composition_generation == source_generation
                    && decode
                        .candidates
                        .iter()
                        .any(|candidate| candidate.stable_id == stable_id)
            }) else {
                return;
            };
            if decode.observation_recorded {
                return;
            }
            decode.observation_recorded = true;
            let Some(selected) = decode
                .candidates
                .iter()
                .find(|candidate| candidate.stable_id == stable_id)
            else {
                return;
            };
            let input_bytes = decode.raw_pinyin.len();
            let complete_candidate_count = decode
                .candidates
                .iter()
                .filter(|candidate| candidate.consumed_input_bytes == input_bytes)
                .count();
            let selected_complete_rank = if selected.consumed_input_bytes == input_bytes {
                decode
                    .candidates
                    .iter()
                    .filter(|candidate| candidate.consumed_input_bytes == input_bytes)
                    .position(|candidate| candidate.stable_id == stable_id)
                    .map_or(0, |rank| rank + 1)
            } else {
                0
            };
            let selected_path = decode.recall_ledger.selected(stable_id);
            let head_boundary_shadow_selected_rank = decode
                .head_boundary_shadow_ranking
                .iter()
                .position(|candidate_id| *candidate_id == stable_id)
                .map_or(0, |rank| rank + 1);
            DailyUseObservation {
                primary_auto_rerank_paused: decode.primary_auto_rerank_paused,
                reranked_top1: decode.reranked_top1.clone(),
                schema: "cnime-daily-use-observation-v6".to_owned(),
                recorded_unix_ms: current_unix_ms(),
                engine_generation: decode.engine_generation.clone(),
                raw_pinyin: decode.raw_pinyin.clone(),
                input_bytes,
                left_context_chars: decode.left_context_chars,
                document_context: decode.document_context.clone(),
                context_source: decode.context_source.clone(),
                context_snapshot_chars: decode.context_snapshot_chars,
                context_immediate_chars: decode.context_immediate_chars,
                context_recent_clause_chars: decode.context_recent_clause_chars,
                context_model_suffix_chars: decode.context_model_suffix_chars,
                context_character_backoff_chars: decode.context_character_backoff_chars,
                context_topic_feature_count: decode.context_topic_feature_count,
                context_content_epoch_current: decode.context_content_epoch_current,
                context_feature_schema: decode.context_feature_schema.clone(),
                context_normalized_clause_chars: decode.context_normalized_clause_chars,
                context_unit_count: decode.context_unit_count,
                context_semantic_token_count: decode.context_semantic_tokens.len(),
                context_ascii_runs: decode.context_ascii_runs,
                context_numeric_runs: decode.context_numeric_runs,
                context_sentence_boundary_found: decode.context_sentence_boundary_found,
                contextual_full_candidate_count: decode.contextual_full_candidate_count,
                source_group_hash: private_source_group_hash(
                    decode.session_nonce,
                    decode.context_id,
                ),
                decode_elapsed_us: decode.decode_elapsed_us,
                // The structured context model no longer runs (docs/104); the v6 schema keeps the
                // fields so older records and readers stay comparable.
                structured_shadow_submitted: false,
                structured_shadow_available: false,
                structured_shadow_top1_stable_id: 0,
                structured_shadow_selected_rank: 0,
                structured_shadow_inference_us: 0,
                head_boundary_shadow_available: !decode.head_boundary_shadow_ranking.is_empty(),
                head_boundary_shadow_top1_stable_id: decode
                    .head_boundary_shadow_ranking
                    .first()
                    .copied()
                    .unwrap_or(0),
                head_boundary_shadow_selected_rank,
                head_boundary_promoted: decode.head_boundary_promoted,
                resolution: decode.resolution.clone(),
                correction: decode.correction.clone(),
                candidate_count: decode.candidates.len(),
                selected_stable_id: selected.stable_id,
                selected_text: selected.text.clone(),
                selected_consumed_input_bytes: selected.consumed_input_bytes,
                composition_end_observed: true,
                complete_candidate_count,
                selected_complete_rank,
                selected_before_nextword_rank: selected.before_nextword_rank,
                selected_before_personalization_rank: selected.before_personalization_rank,
                selected_shown_rank: selected.shown_rank,
                decoder_top1: decode.decoder_top1.clone(),
                before_nextword_top1: decode.before_nextword_top1.clone(),
                before_personalization_top1: decode.before_personalization_top1.clone(),
                shown_top1: decode.shown_top1.clone(),
                composition_promoted: decode.composition_promoted,
                exact_context_promoted: decode.exact_context_promoted,
                surface_recency_promoted: decode.surface_recency_promoted,
                nextword_promoted: decode.nextword_promoted,
                personalization_changed_top1: decode.personalization_changed_top1,
                personalization_learning_enabled: self.learning_enabled(),
                recall_budget: decode.recall_ledger.decoder_recall_budget(),
                generation_recall_count: decode.recall_ledger.paths().len(),
                selected_generation_rank: selected_path.map_or(0, |path| path.generation_rank),
                selected_decoder_rank: selected_path
                    .and_then(|path| path.decoder_rank)
                    .unwrap_or(0),
                selected_product_rank: selected_path
                    .and_then(|path| path.product_rank)
                    .unwrap_or(0),
                selected_in_top64: selected_path.is_some_and(|path| path.generation_rank <= 64),
                selected_in_top128: selected_path.is_some_and(|path| path.generation_rank <= 128),
                selected_path_terms: selected_path.map_or_else(Vec::new, |path| path.terms.clone()),
                selected_path_readings: selected_path
                    .map_or_else(Vec::new, |path| path.term_pinyin.clone()),
                selected_correction_cost: selected_path.map_or(0, |path| path.correction.cost),
                selected_correction_count: selected_path.map_or(0, |path| path.correction.count),
                selected_lexical_covered_syllables: selected_path
                    .map_or(0, |path| path.lexical_covered_syllables),
                selected_total_syllables: selected_path.map_or(0, |path| path.total_syllables),
                candidate_paths: decode
                    .recall_ledger
                    .paths()
                    .iter()
                    .map(|path| DailyUseCandidatePath {
                        stable_id: path.stable_id,
                        text: path.text.clone(),
                        normalized_pinyin: path.normalized_pinyin.clone(),
                        word_boundary_after: path.word_boundary_after(),
                        base_score: path.base_score,
                        generation_rank: path.generation_rank,
                        decoder_rank: path.decoder_rank.unwrap_or_default(),
                        product_rank: path.product_rank.unwrap_or_default(),
                        consumed_input_bytes: path.consumed_input_bytes,
                        lexical_covered_syllables: path.lexical_covered_syllables,
                        total_syllables: path.total_syllables,
                        term_count: path.terms.len(),
                        correction_kind: path.correction.kind.clone(),
                        correction_cost: path.correction.cost,
                        correction_count: path.correction.count,
                    })
                    .collect(),
            }
        };
        recorder.try_record(observation);
    }
}

impl Drop for PersonalizationState {
    fn drop(&mut self) {
        self.writer.take();
        if let Some(writer_thread) = self.writer_thread.take() {
            let _ = writer_thread.join();
        }
    }
}

fn current_learning_time_bucket() -> u32 {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() / 86_400);
    u32::try_from(days).unwrap_or(u32::MAX)
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

fn private_source_group_hash(session_nonce: u64, context_id: u64) -> u64 {
    let mut hash = 0xCBF2_9CE4_8422_2325_u64;
    for byte in session_nonce
        .to_le_bytes()
        .into_iter()
        .chain(context_id.to_le_bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash.max(1)
}

fn capabilities_for_minor(capabilities: u64, protocol_minor: u16) -> u64 {
    let mut negotiated = capabilities;
    if protocol_minor == 0 {
        negotiated &= !(CAPABILITY_DECODE | ime_ipc_protocol::CAPABILITY_DOCUMENT_RIGHT_CONTEXT);
    }
    if protocol_minor < PARTIAL_DECODE_CANDIDATES_PROTOCOL_MINOR {
        negotiated &= !CAPABILITY_PARTIAL_DECODE_CANDIDATES;
    }
    if protocol_minor < CANDIDATE_FEEDBACK_PROTOCOL_MINOR {
        negotiated &= !CAPABILITY_CANDIDATE_FEEDBACK;
    }
    if protocol_minor < INPUT_CONFIG_PROTOCOL_MINOR {
        negotiated &= !CAPABILITY_INPUT_CONFIG;
    }
    if protocol_minor < FRONTEND_STATUS_PROTOCOL_MINOR {
        negotiated &= !CAPABILITY_FRONTEND_STATUS;
    }
    if protocol_minor < ime_ipc_protocol::CONTEXT_RANK_PROTOCOL_MINOR {
        negotiated &= !ime_ipc_protocol::CAPABILITY_CONTEXT_RANK;
    }
    if protocol_minor < CONTEXT_SESSION_PROTOCOL_MINOR {
        negotiated &= !CAPABILITY_CONTEXT_SESSION;
    }
    negotiated
}

fn process_context_snapshot_update(
    frame: &Frame,
    sessions: &mut ContextSessionStore,
) -> Result<(), Box<dyn Error>> {
    let snapshot = ContextSnapshotPayload::decode(&frame.payload)?;
    let disposition = sessions
        .update(frame.header.context_id, &snapshot)
        .map_err(io::Error::other)?;
    if std::env::var_os("CNIME_TRACE_CONTEXT_SESSION").is_some() {
        if let Some(view) = sessions.view(frame.header.context_id) {
            eprintln!(
                "context_session context_id={} epoch={} revision={} source={:?} recent_chars={} immediate_chars={} topic_features={} resets={} update={:?}",
                frame.header.context_id,
                view.context_epoch,
                view.revision,
                view.source,
                view.recent_text.chars().count(),
                view.immediate_suffix.chars().count(),
                view.topic_sketch.len(),
                view.reset_count,
                disposition,
            );
        } else {
            eprintln!(
                "context_session context_id={} update={:?}",
                frame.header.context_id, disposition
            );
        }
    }
    Ok(())
}

fn create_data_server(
    endpoint_scope: Option<&str>,
    first_instance: bool,
) -> Result<PipeServer, TransportError> {
    match (endpoint_scope, first_instance) {
        (Some(scope), true) => PipeServer::create_scoped_current_user(scope),
        (Some(scope), false) => PipeServer::create_additional_scoped_current_user(scope),
        (None, true) => PipeServer::create_current_user(),
        (None, false) => PipeServer::create_additional_current_user(),
    }
}

fn create_control_server(endpoint_scope: Option<&str>) -> Result<PipeServer, TransportError> {
    endpoint_scope.map_or_else(
        PipeServer::create_control_current_user,
        PipeServer::create_control_scoped_current_user,
    )
}

fn connect_data_client(
    endpoint_scope: Option<&str>,
    timeout: Duration,
) -> Result<PipeClient, TransportError> {
    endpoint_scope.map_or_else(
        || PipeClient::connect_current_user(timeout),
        |scope| PipeClient::connect_scoped_current_user(scope, timeout),
    )
}

fn connect_control_client(
    endpoint_scope: Option<&str>,
    timeout: Duration,
) -> Result<PipeClient, TransportError> {
    endpoint_scope.map_or_else(
        || PipeClient::connect_control_current_user(timeout),
        |scope| PipeClient::connect_control_scoped_current_user(scope, timeout),
    )
}

fn main() {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    let result = if supervisor::requested(&arguments) {
        supervisor::run(&arguments)
    } else if let Some(result) = packed_asset::command(&arguments) {
        result
    } else {
        run(arguments.into_iter())
    };
    if let Err(error) = result {
        eprintln!("ime-host-windows error: {error}");
        std::process::exit(1);
    }
}

/// Opts the service out of execution-speed power throttling. Without a visible window Windows may
/// treat it as background work and, on hybrid CPUs, run it on efficiency cores, where requests took
/// about twice as long (docs/103); high QoS keeps typing latency on the performance cores. A failure
/// only costs speed, so it is logged and startup continues.
fn request_high_qos() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetProcessInformation,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: the pointer and size describe a live PROCESS_POWER_THROTTLING_STATE.
    let result = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    match result {
        Ok(()) => println!("qos=high"),
        Err(error) => println!("qos_error={error}"),
    }
}

/// The per-user scheduled task starts the service with Task Scheduler's default priority 7, the
/// background profile: below-normal CPU class, memory priority 2 and low I/O priority. Windows trims
/// and repurposes such pages first, so after a pause the next keystroke had to fault thousands of
/// lexicon and model pages back in, at low I/O priority (45-150 ms decodes, docs/104). Raise all
/// three to normal, as for any interactive program; a priority deliberately set higher is kept.
/// A failure only costs speed, so it is logged and startup continues.
fn request_interactive_priority() {
    use std::ffi::c_void;
    use windows::Win32::Foundation::{HANDLE, NTSTATUS};
    use windows::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass, GetProcessInformation,
        IDLE_PRIORITY_CLASS, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_NORMAL,
        NORMAL_PRIORITY_CLASS, ProcessMemoryPriority, SetPriorityClass, SetProcessInformation,
    };
    // PROCESSINFOCLASS ProcessIoPriority and IO_PRIORITY_HINT IoPriorityNormal (winternl/wdm).
    const PROCESS_IO_PRIORITY: i32 = 33;
    const IO_PRIORITY_NORMAL: u32 = 2;
    windows::core::link!("ntdll.dll" "system" fn NtQueryInformationProcess(process: HANDLE, class: i32, information: *mut c_void, length: u32, returned: *mut u32) -> NTSTATUS);
    windows::core::link!("ntdll.dll" "system" fn NtSetInformationProcess(process: HANDLE, class: i32, information: *const c_void, length: u32) -> NTSTATUS);

    // SAFETY: the pseudo handle always refers to this process and needs no cleanup.
    let process = unsafe { GetCurrentProcess() };

    // SAFETY: the handle is valid; the call only reads the priority class.
    let class = unsafe { GetPriorityClass(process) };
    let background_class = match class {
        value if value == IDLE_PRIORITY_CLASS.0 => Some("idle"),
        value if value == BELOW_NORMAL_PRIORITY_CLASS.0 => Some("below_normal"),
        _ => None,
    };
    let cpu = match background_class {
        // SAFETY: the handle is valid and NORMAL_PRIORITY_CLASS is a documented class.
        Some(name) => match unsafe { SetPriorityClass(process, NORMAL_PRIORITY_CLASS) } {
            Ok(()) => format!("{name}->normal"),
            Err(error) => format!("error:{error}"),
        },
        None => "kept".to_owned(),
    };

    let size = std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32;
    let mut current = MEMORY_PRIORITY_INFORMATION::default();
    // SAFETY: the pointer and size describe a writable MEMORY_PRIORITY_INFORMATION.
    let read = unsafe {
        GetProcessInformation(
            process,
            ProcessMemoryPriority,
            (&raw mut current).cast(),
            size,
        )
    };
    let memory = match read {
        Ok(()) if current.MemoryPriority.0 < MEMORY_PRIORITY_NORMAL.0 => {
            let normal = MEMORY_PRIORITY_INFORMATION {
                MemoryPriority: MEMORY_PRIORITY_NORMAL,
            };
            // SAFETY: the pointer and size describe a live MEMORY_PRIORITY_INFORMATION.
            match unsafe {
                SetProcessInformation(
                    process,
                    ProcessMemoryPriority,
                    (&raw const normal).cast(),
                    size,
                )
            } {
                Ok(()) => format!("{}->{}", current.MemoryPriority.0, MEMORY_PRIORITY_NORMAL.0),
                Err(error) => format!("error:{error}"),
            }
        }
        Ok(()) => "kept".to_owned(),
        Err(error) => format!("error:{error}"),
    };

    let mut io_priority = 0_u32;
    let mut returned = 0_u32;
    // SAFETY: the buffer is a writable u32, the size of an IO_PRIORITY_HINT.
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            PROCESS_IO_PRIORITY,
            (&raw mut io_priority).cast(),
            4,
            &raw mut returned,
        )
    };
    let io = if status.0 < 0 {
        format!("error:0x{:08X}", status.0)
    } else if io_priority < IO_PRIORITY_NORMAL {
        let normal = IO_PRIORITY_NORMAL;
        // SAFETY: the buffer is a live u32 holding IoPriorityNormal; lowering or restoring the
        // normal I/O priority of the calling process needs no privilege.
        let status = unsafe {
            NtSetInformationProcess(process, PROCESS_IO_PRIORITY, (&raw const normal).cast(), 4)
        };
        if status.0 < 0 {
            format!("error:0x{:08X}", status.0)
        } else {
            format!("{io_priority}->{IO_PRIORITY_NORMAL}")
        }
    } else {
        "kept".to_owned()
    };
    println!("priority=interactive cpu={cpu} memory={memory} io={io}");
}

/// Keeps the loaded lexicon and models in RAM (docs/134). When system commit runs out, Windows
/// trims working sets while it grows the page file; a trimmed Host then faults its pages back in
/// from a disk busy with page-file writes, and one keystroke's decode took seconds (11-05). A
/// hard minimum working set of what is resident once loading finishes stops the memory manager
/// from trimming the Host below it. That RAM stays taken while the Host runs, so this applies
/// only where at least 16 GiB of physical memory is installed and to at most 1 GiB, and
/// `CNIME_HOST_KEEP_RESIDENT=0` turns it off. An explicit EmptyWorkingSet call still bypasses it.
fn keep_loaded_engine_resident() {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::SystemInformation::{
        GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;
    const MIB: usize = 1024 * 1024;
    const MAXIMUM_RESIDENT: usize = 1024 * MIB;
    const QUOTA_LIMITS_HARDWS_MIN_ENABLE: u32 = 0x1;
    const QUOTA_LIMITS_HARDWS_MAX_DISABLE: u32 = 0x8;
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    windows::core::link!("kernel32.dll" "system" fn K32GetProcessMemoryInfo(process: HANDLE, counters: *mut ProcessMemoryCounters, size: u32) -> i32);
    windows::core::link!("kernel32.dll" "system" fn SetProcessWorkingSetSizeEx(process: HANDLE, minimum: usize, maximum: usize, flags: u32) -> i32);

    if std::env::var("CNIME_HOST_KEEP_RESIDENT").is_ok_and(|value| value.trim() == "0") {
        println!("resident=off reason=disabled");
        return;
    }
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure is writable and carries its own size.
    if let Err(error) = unsafe { GlobalMemoryStatusEx(&raw mut status) } {
        println!("resident=off reason=memory_status_error error={error}");
        return;
    }
    let physical_mb = status.ullTotalPhys / MIB as u64;
    let mut installed_kb = 0_u64;
    // SAFETY: the output is writable.
    let installed = unsafe { GetPhysicallyInstalledSystemMemory(&raw mut installed_kb) }
        .ok()
        .map(|()| installed_kb.saturating_mul(1024));
    if !enough_memory_to_stay_resident(installed, status.ullTotalPhys) {
        println!(
            "resident=off reason=small_ram physical_mb={physical_mb} installed_mb={}",
            installed.map_or_else(
                || "unknown".to_owned(),
                |bytes| (bytes / MIB as u64).to_string()
            )
        );
        return;
    }
    // SAFETY: the pseudo handle always refers to this process and needs no cleanup.
    let process = unsafe { GetCurrentProcess() };
    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    // SAFETY: the counters are writable and `cb` states their size.
    if unsafe { K32GetProcessMemoryInfo(process, &raw mut counters, counters.cb) } == 0 {
        println!(
            "resident=off reason=working_set_unknown error={}",
            std::io::Error::last_os_error()
        );
        return;
    }
    let minimum = (counters.working_set_size / MIB * MIB).min(MAXIMUM_RESIDENT);
    if minimum < 64 * MIB {
        println!("resident=off reason=nothing_loaded working_set_mb={}", counters.working_set_size / MIB);
        return;
    }
    // SAFETY: plain sizes for this process; the maximum is advisory once disabled.
    let applied = unsafe {
        SetProcessWorkingSetSizeEx(
            process,
            minimum,
            minimum + 256 * MIB,
            QUOTA_LIMITS_HARDWS_MIN_ENABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE,
        )
    };
    if applied == 0 {
        println!(
            "resident=off reason=set_failed minimum_mb={} error={}",
            minimum / MIB,
            std::io::Error::last_os_error()
        );
    } else {
        println!(
            "resident=on minimum_mb={} working_set_mb={} physical_mb={physical_mb}",
            minimum / MIB,
            counters.working_set_size / MIB
        );
    }
}

/// Whether the machine has the 16 GiB that [`keep_loaded_engine_resident`] asks for. Windows
/// reports less than what is installed, because firmware and integrated graphics keep some back:
/// 16 GB shows as about 15.8 GiB, or 13.9 where graphics take 2 GB. The installed size comes from
/// the firmware tables instead. Where they give nothing usable, the visible size stands in, with
/// 1 GiB allowed for what was kept back.
fn enough_memory_to_stay_resident(installed: Option<u64>, visible: u64) -> bool {
    const GIB: u64 = 1024 * 1024 * 1024;
    let physical = match installed {
        Some(installed) if installed >= visible => installed,
        _ => visible.saturating_add(GIB),
    };
    physical >= 16 * GIB
}

fn run(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    let options = Options::parse(arguments)?;
    if let (Some(input), Some(output)) = (
        options.daily_use_export.as_deref(),
        options.daily_use_export_output.as_deref(),
    ) {
        return daily_use_log::export_structured_cases(input, output).map_err(Into::into);
    }
    if let Some(path) = options.daily_use_report.as_deref() {
        return daily_use_log::print_report(path).map_err(Into::into);
    }
    if options.shutdown_existing {
        return shutdown_existing(&options);
    }
    if options.status_bar_preview {
        return status_bar::run_preview();
    }
    request_high_qos();
    request_interactive_priority();
    let startup_begin = Instant::now();
    let startup_tracing = std::env::var_os("CNIME_TRACE_STARTUP").is_some();
    let trace_startup = |stage: &str| {
        if startup_tracing {
            eprintln!(
                "trace=startup stage={stage} elapsed_us={}",
                startup_begin.elapsed().as_micros()
            );
        }
    };
    let resolved_engine = options
        .engine_current
        .as_deref()
        .map(engine_current::load)
        .transpose()?;
    if let Some(engine) = resolved_engine.as_ref() {
        mixed_english::initialize_from_paths(&engine.english_tokens, &engine.english_associations)?;
        ascii_adjacency::initialize_from_path(&engine.ascii_adjacency)?;
        world_names::initialize_from_path(&engine.world_names)?;
    }
    trace_startup("validated-assets");
    // Production activation is the optional, hash-validated asset in the selected generation.
    // An arbitrary command-line file remains restricted to an isolated test endpoint.
    let syntax_path = options.syntax_frame_experiment.as_deref().or_else(|| {
        resolved_engine
            .as_ref()
            .and_then(|engine| engine.quantity_syntax.as_deref())
    });
    if let Some(path) = syntax_path {
        let model = quantity_syntax::QuantitySyntax::load(path)?;
        model.validate_lexicon(
            resolved_engine
                .as_ref()
                .map(|engine| engine.lexicon_sha256.as_str()),
        )?;
        QUANTITY_SYNTAX
            .set(model)
            .map_err(|_| "quantity syntax already initialized")?;
        println!(
            "quantity_syntax={} activation={}",
            path.display(),
            if options.syntax_frame_experiment.is_some() {
                "scoped-experiment"
            } else {
                "validated-generation"
            }
        );
    }
    // Same activation rule as the syntax asset: production uses the validated generation file;
    // an arbitrary model or parameter file is accepted only on an isolated test endpoint.
    let language_path = options.primary_language_experiment.as_deref().or_else(|| {
        resolved_engine
            .as_ref()
            .and_then(|engine| engine.primary_language.as_deref())
    });
    if let Some(path) = language_path {
        let model = character_language::CharacterLanguageModel::load(path)?;
        PRIMARY_LANGUAGE
            .set(model)
            .map_err(|_| "primary language model already initialized")?;
        println!(
            "primary_language={} activation={}",
            path.display(),
            if options.primary_language_experiment.is_some() {
                "scoped-experiment"
            } else {
                "validated-generation"
            }
        );
    }
    // The neural model refines the decision above. A scoped experiment must load (a replay must
    // not silently measure the n-gram decision); the validated generation's model is optional
    // and a model that cannot load leaves the n-gram decision in place.
    let neural_paths = match options.primary_neural_experiment.as_deref() {
        Some(directory) => Some((
            directory.join("primary-neural.onnx"),
            directory.join("primary-neural-vocab.json"),
            "scoped-experiment",
        )),
        None => resolved_engine
            .as_ref()
            .and_then(|engine| engine.primary_neural.as_ref())
            .map(|neural| {
                (
                    neural.model.clone(),
                    neural.vocabulary.clone(),
                    "validated-generation",
                )
            }),
    };
    if let Some((model_path, vocabulary_path, activation)) = neural_paths {
        let runtime = &resolved_engine
            .as_ref()
            .ok_or("the neural language model needs the engine's ONNX Runtime")?
            .model_paths
            .runtime;
        let threads = options.primary_neural_threads.unwrap_or(2);
        match ime_model_ort::NeuralLanguageModel::load(
            runtime,
            &model_path,
            &vocabulary_path,
            threads,
        ) {
            Ok(model) => {
                PRIMARY_NEURAL
                    .set(Mutex::new(model))
                    .map_err(|_| "primary neural model already initialized")?;
                // Production follows the user's enhanced-model preference per request.
                let forced = options.primary_neural_experiment.is_some()
                    || (options.endpoint_scope.is_some()
                        && std::env::var_os("CNIME_TEST_ENHANCED_MODEL").is_some());
                PRIMARY_NEURAL_FORCED.store(forced, std::sync::atomic::Ordering::Relaxed);
                println!(
                    "primary_neural={} activation={activation} enabled={} threads={threads}",
                    model_path.display(),
                    if forced { "forced" } else { "preference" }
                );
            }
            Err(error) if options.primary_neural_experiment.is_some() => {
                return Err(error.into());
            }
            Err(error) => {
                println!("primary_neural_error={error} activation={activation}");
            }
        }
    }
    // The pinyin-to-character model feeds the decision ranker; like the neural model, a scoped
    // experiment must load, and the validated generation's model is optional.
    // A scoped experiment reads the right-to-left graph from its directory when present; a
    // validated generation only uses the one its manifest validated.
    let p2c_paths = match options.primary_p2c_experiment.as_deref() {
        Some(directory) => Some((
            directory.join("primary-p2c.onnx"),
            directory.join("primary-p2c-vocab.json"),
            Some(directory.join("primary-p2c-r2l.onnx")).filter(|path| path.is_file()),
            "scoped-experiment",
        )),
        None => resolved_engine
            .as_ref()
            .and_then(|engine| Some((engine.primary_p2c.as_ref()?, engine)))
            .map(|(p2c, engine)| {
                (
                    p2c.model.clone(),
                    p2c.vocabulary.clone(),
                    engine.primary_p2c_reverse.clone(),
                    "validated-generation",
                )
            }),
    };
    if let Some((model_path, vocabulary_path, reverse_path, activation)) = p2c_paths {
        let runtime = &resolved_engine
            .as_ref()
            .ok_or("the pinyin-to-character model needs the engine's ONNX Runtime")?
            .model_paths
            .runtime;
        let threads = options.primary_neural_threads.unwrap_or(2);
        match ime_model_ort::PinyinToCharacterModel::load(
            runtime,
            &model_path,
            &vocabulary_path,
            threads,
        )
        .and_then(|mut model| {
            // The right-to-left and lattice (B2) graphs are optional.
            if let Some(reverse) = &reverse_path {
                model.load_reverse(reverse, threads)?;
            }
            let lattice = model_path.with_file_name("primary-p2c-lattice.onnx");
            if lattice.is_file() {
                model.load_lattice(&lattice, threads)?;
            }
            Ok(model)
        }) {
            Ok(model) => {
                let (reverse, lattice) = (model.has_reverse(), model.has_lattice());
                PRIMARY_P2C
                    .set(Mutex::new(model))
                    .map_err(|_| "primary pinyin-to-character model already initialized")?;
                println!(
                    "primary_p2c={} activation={activation} threads={threads} r2l={reverse} lattice={lattice}",
                    model_path.display()
                );
            }
            Err(error) if options.primary_p2c_experiment.is_some() => return Err(error.into()),
            Err(error) => println!("primary_p2c_error={error} activation={activation}"),
        }
    }
    // Optional distilled multi-word phrase plausibility judge (docs/164); shares primary-neural-vocab.json.
    let plausibility_paths = match options.phrase_plausibility_experiment.as_deref() {
        Some(model_path) => {
            let vocab = options
                .primary_neural_experiment
                .as_deref()
                .map(|dir| dir.join("primary-neural-vocab.json"))
                .or_else(|| {
                    resolved_engine
                        .as_ref()
                        .and_then(|engine| engine.primary_neural.as_ref())
                        .map(|neural| neural.vocabulary.clone())
                })
                .unwrap_or_else(|| model_path.with_file_name("primary-neural-vocab.json"));
            Some((model_path.to_path_buf(), vocab, "scoped-experiment"))
        }
        None => resolved_engine.as_ref().and_then(|engine| {
            Some((
                engine.phrase_plausibility.clone()?,
                engine.primary_neural.as_ref()?.vocabulary.clone(),
                "validated-generation",
            ))
        }),
    };
    if let Some((model_path, vocabulary_path, activation)) = plausibility_paths {
        let runtime = &resolved_engine
            .as_ref()
            .ok_or("the phrase plausibility model needs the engine's ONNX Runtime")?
            .model_paths
            .runtime;
        match ime_model_ort::PhrasePlausibilityModel::load(
            runtime,
            &model_path,
            &vocabulary_path,
            1,
        ) {
            Ok(model) => {
                PHRASE_PLAUSIBILITY
                    .set(Mutex::new(model))
                    .map_err(|_| "phrase plausibility model already initialized")?;
                println!(
                    "phrase_plausibility={} activation={activation} threads=1",
                    model_path.display()
                );
            }
            Err(error) if options.phrase_plausibility_experiment.is_some() => {
                return Err(error.into());
            }
            Err(error) => println!("phrase_plausibility_error={error} activation={activation}"),
        }
    }
    // A generation with the enhanced model also ships the finance-adapted 4-gram, whose base-model
    // parameters apply while the user keeps the enhanced model off. An experiment file sets both.
    let (decision_parameters, base_parameters) =
        match options.language_decision_experiment.as_deref() {
            Some(path) => {
                let parameters =
                    serde_json::from_slice::<language_decision::Parameters>(&std::fs::read(path)?)?;
                (parameters, parameters)
            }
            None if PRIMARY_NEURAL.get().is_some() => (
                language_decision::NEURAL_PARAMETERS,
                language_decision::BASE_MODEL_PARAMETERS,
            ),
            None => (
                language_decision::DEFAULT_PARAMETERS,
                language_decision::DEFAULT_PARAMETERS,
            ),
        };
    // On an isolated test endpoint `CNIME_TEST_P2C_GAP_OFF` gives the base mode the model's floor
    // again (as before docs/133) and `CNIME_TEST_P2C_GAP_HOLD` keeps a one-syllable dictionary
    // first the model cannot judge.
    let mut base_parameters = base_parameters;
    if options.endpoint_scope.is_some() {
        if std::env::var_os("CNIME_TEST_P2C_GAP_OFF").is_some() {
            base_parameters.p2c_gap = None;
        } else if std::env::var_os("CNIME_TEST_P2C_GAP_HOLD").is_some() {
            base_parameters.p2c_gap = Some(language_decision::P2cGap::Hold);
        }
    }
    decision_parameters.validate()?;
    base_parameters.validate()?;
    LANGUAGE_DECISION_PARAMETERS
        .set(decision_parameters)
        .map_err(|_| "language decision parameters already initialized")?;
    BASE_DECISION_PARAMETERS
        .set(base_parameters)
        .map_err(|_| "base decision parameters already initialized")?;
    trace_startup("primary-language");
    let correction_ranker = resolved_engine
        .as_ref()
        .and_then(|engine| engine.correction_ranker.as_deref())
        .map(read_model)
        .transpose()?;
    trace_startup("correction-ranker");
    let composition_ranker = resolved_engine
        .as_ref()
        .and_then(|engine| engine.composition_ranker.as_deref())
        .map(read_model)
        .transpose()?;
    trace_startup("composition-ranker");
    let exact_context_ranker = resolved_engine
        .as_ref()
        .and_then(|engine| engine.exact_context_ranker.as_deref())
        .map(read_model)
        .transpose()?;
    trace_startup("exact-ranker");
    let exact_context_index = resolved_engine
        .as_ref()
        .and_then(|engine| engine.exact_context_index.as_deref())
        .map(ExactContextIndex::read)
        .transpose()?;
    let end_boundary_index = resolved_engine
        .as_ref()
        .and_then(|engine| engine.end_boundary_index.as_deref())
        .map(EndBoundaryIndex::read)
        .transpose()?;
    let nextword_runtime = resolved_engine
        .as_ref()
        .and_then(|engine| engine.nextword.as_ref())
        .map(|runtime| {
            ProductNextwordRuntime::open_with_tokenizer(
                &runtime.index,
                &runtime.ranker,
                &runtime.calibration,
                &runtime.ranker_sha256,
                runtime.tokenizer.as_deref(),
            )
            .map(Arc::new)
        })
        .transpose()?;
    let abbreviation_lexicon = resolved_engine
        .as_ref()
        .and_then(|engine| engine.abbreviation_lexicon.as_deref())
        .map(|path| Lexicon::open(path).map(Arc::new))
        .transpose()?;
    trace_startup("nextword-and-abbreviation");
    if options.validate_engine_current {
        let resolved = resolved_engine
            .as_ref()
            .ok_or("--validate-engine-current requires --engine-current")?;
        let nextword_probe = nextword_runtime
            .as_ref()
            .map(|runtime| {
                runtime.predict("bank-query", &["公司".to_owned(), "账户".to_owned()], 2, 3)
            })
            .transpose()?
            .map_or(0, |values| values.len());
        println!(
            "status=passed generation={} lexicon={} abbreviation_lexicon={} runtime={} model={} product_ranker={} correction_ranker={} composition_ranker={} exact_context_ranker={} exact_context_index={} end_boundary_index={} nextword={} nextword_probe_candidates={}",
            resolved.generation_id,
            resolved.lexicon.display(),
            resolved
                .abbreviation_lexicon
                .as_deref()
                .map_or_else(|| "none".to_owned(), |path| path.display().to_string()),
            resolved.model_paths.runtime.display(),
            resolved.model_paths.model.display(),
            if resolved.product_ranker_enabled {
                "enabled"
            } else {
                "shadow-only"
            },
            resolved
                .correction_ranker
                .as_deref()
                .map_or_else(|| "none".to_owned(), |path| path.display().to_string()),
            resolved
                .composition_ranker
                .as_deref()
                .map_or_else(|| "none".to_owned(), |path| path.display().to_string()),
            resolved
                .exact_context_ranker
                .as_deref()
                .map_or_else(|| "none".to_owned(), |path| path.display().to_string()),
            exact_context_index.as_ref().map_or_else(
                || "none".to_owned(),
                |index| format!("ready:entries={}", index.len())
            ),
            end_boundary_index.as_ref().map_or_else(
                || "none".to_owned(),
                |index| format!("ready:entries={}", index.len())
            ),
            nextword_runtime.as_ref().map_or_else(
                || "none".to_owned(),
                |runtime| format!(
                    "ready:mmap={}:features={}:schema={}:tokenizer_vocab={}",
                    runtime.mapped_bytes(),
                    runtime.ranker_feature_count(),
                    runtime.ranker_feature_schema(),
                    runtime.tokenizer_vocabulary_size()
                )
            ),
            nextword_probe,
        );
        return Ok(());
    }
    let personalization = options
        .user_data_store
        .as_deref()
        .map(|path| {
            PersonalizationState::open_configured(
                path,
                options.personalization_learning,
                options.daily_use_log.as_deref(),
            )
        })
        .transpose()?
        .map(Arc::new);
    let input_config = options
        .input_config
        .as_deref()
        .map(InputConfigStore::open)
        .transpose()?
        .map(|mut store| {
            if store.recovered_corruption() {
                eprintln!("input configuration was corrupt and has been quarantined");
            }
            if options.endpoint_scope.is_none() || store.has_preferences() {
                store.enable_runtime();
            }
            Arc::new(Mutex::new(store))
        });
    let engine_generation = resolved_engine
        .as_ref()
        .map(|engine| engine.generation_id.clone());
    let engine_generation_id = resolved_engine
        .as_ref()
        .map(|engine| engine.generation_id_bytes);
    let mut lexicon = resolved_engine
        .as_ref()
        .map(|engine| Lexicon::open(&engine.lexicon).map(Arc::new))
        .transpose()?;
    // One-character entries the guided recall cannot reach (docs/145): the lexicon serves both
    // modes, so the enhanced mode's parameters decide.
    if let Some((rule, reach)) = LANGUAGE_DECISION_PARAMETERS.get().and_then(|parameters| {
        Some((parameters.standalone_terms?, parameters.guided_edge_limit))
    }) && let Some(lexicon) = lexicon.as_mut()
    {
        let characters = standalone_characters::characters(&rule);
        println!(
            "standalone_terms=on minimum_change={} increase_cap={} edges={} results={} reach={reach} characters={}",
            rule.minimum_change,
            rule.increase_cap,
            rule.edges,
            rule.results,
            characters.len()
        );
        Arc::get_mut(lexicon)
            .ok_or("the system lexicon is already shared")?
            .set_standalone_extension(Some(ime_lexicon::StandaloneExtension {
                characters,
                reach,
                edges: rule.edges,
                results: rule.results,
            }));
    }
    trace_startup("system-lexicon");
    NEXTWORD_RERANK_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_NEXTWORD_RERANK_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    REPEATED_KEY_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_REPEATED_KEY_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    EXACT_POOLS.store(
        options.endpoint_scope.is_some() && std::env::var_os("CNIME_TEST_EXACT_POOLS").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    TRAILING_SPACE_BOUNDARY.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_TRAILING_SPACE_BOUNDARY").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ENTRY_IDENTITY.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_ENTRY_IDENTITY").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ENTRY_HOLDS.store(
        options.endpoint_scope.is_some() && std::env::var_os("CNIME_TEST_ENTRY_HOLDS").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ENTRY_SCORE.store(
        options.endpoint_scope.is_some() && std::env::var_os("CNIME_TEST_ENTRY_SCORE").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ENTRY_YIELD_RULE_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_ENTRY_YIELD_RULE_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    DECODER_ENTRY_SYLLABLES.store(
        if options.endpoint_scope.is_none() {
            DECODER_ENTRY_MINIMUM_SYLLABLES
        } else if std::env::var_os("CNIME_TEST_DECODER_ENTRY_OFF").is_some() {
            0
        } else if std::env::var_os("CNIME_TEST_DECODER_ENTRY3").is_some() {
            3
        } else {
            DECODER_ENTRY_MINIMUM_SYLLABLES
        },
        std::sync::atomic::Ordering::Relaxed,
    );
    VOWEL_REWRITE.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_VOWEL_REWRITE").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    OWN_TERM_SPANS.store(
        options
            .endpoint_scope
            .as_ref()
            .and_then(|_| std::env::var("CNIME_TEST_OWN_TERM_SPANS").ok())
            .and_then(|mode| mode.parse::<u8>().ok())
            .filter(|mode| *mode <= 5)
            .unwrap_or(5),
        std::sync::atomic::Ordering::Relaxed,
    );
    RESPLIT_PREDICTIONS.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_RESPLIT_PREDICTIONS").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ABBREVIATION_HOMEPAGE.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_ABBREVIATION_HOMEPAGE").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ABBREVIATION_ORDER_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_ABBREVIATION_ORDER_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    TYPO_TRACE.store(
        options.endpoint_scope.is_some() && std::env::var_os("CNIME_TEST_TYPO_TRACE").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    TYPO_REPAIR_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_TYPO_REPAIR_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    SUBWORD_LEARNING_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SUBWORD_LEARNING_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    COMPLETION_CONTEXT_ORDER_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_COMPLETION_CONTEXT_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    mixed_abbreviation::MIXED_ABBREVIATION_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_MIXED_ABBREVIATION_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    SOFT_TYPO_REPAIR_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SOFT_TYPO_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    world_names::WORLD_NAMES_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_WORLD_NAMES_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    world_names::WORLD_NAMES_TOP1_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_WORLD_NAMES_TOP1_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    SERVED_PREFIX_WORDS_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SERVED_PREFIX_WORDS_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    alternative_window::FALLBACK_RANKER_RESCUE_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_FALLBACK_RANKER_RESCUE_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    alternative_window::SINGLE_SENTENCE_STAGE1_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SINGLE_SENTENCE_STAGE1_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    alternative_window::PHRASE_PLAUSIBILITY_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_PHRASE_PLAUSIBILITY_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    if let (Some(lexicon), Some(runtime)) = (lexicon.as_mut(), nextword_runtime.as_ref())
        && let Some(lexicon) = Arc::get_mut(lexicon)
        && !(options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SENTENCE_TRANSITIONS_OFF").is_some())
    {
        lexicon.set_word_transition_model(Arc::new(
            sentence_language::SentenceLanguageModel::with_associations(
                Arc::clone(runtime),
                QUANTITY_SYNTAX
                    .get()
                    .and_then(|syntax| syntax.word_associations()),
            ),
        ));
    }
    let selected_model_paths = resolved_engine
        .as_ref()
        .filter(|engine| engine.product_ranker_enabled)
        .map(|engine| &engine.model_paths)
        .or(options.model_paths.as_ref());
    let mut ranker = selected_model_paths
        .map(|paths| {
            OrtRanker::load(
                paths,
                ModelIdentity {
                    model_id: "cnime/transformer-int8".to_owned(),
                    model_version: "0.1.1".to_owned(),
                },
                2,
            )
        })
        .transpose()?;
    // The structured context model only fed the retired right-hand comparison column and its
    // shadow observations; it is no longer loaded or run (docs/104). Installed tasks and packages
    // may still name its files, which are accepted and ignored.
    if options.structured_model_paths.is_some()
        || resolved_engine
            .as_ref()
            .is_some_and(|engine| engine.structured_model_paths.is_some())
    {
        println!("structured_shadow=disabled");
    }
    let mut supported_capabilities = if ranker.is_some() {
        CAPABILITY_HEALTH | CAPABILITY_RANK
    } else {
        CAPABILITY_HEALTH
    };
    if lexicon.is_some() && engine_generation_id.is_some() {
        // Older TIP clients must not use legacy Rank replies to bypass the paused
        // primary ordering. Standalone rank-only probes keep their original capability.
        supported_capabilities &= !CAPABILITY_RANK;
        // CAPABILITY_CONTEXT_RANK is no longer offered: without it TIPs never poll for the
        // retired context-model column, and Decode always returns ticket 0.
        // A client that is granted CAPABILITY_DOCUMENT_RIGHT_CONTEXT may send the text right of
        // the caret with a Decode request (docs/139).
        supported_capabilities |= CAPABILITY_DECODE
            | CAPABILITY_PARTIAL_DECODE_CANDIDATES
            | CAPABILITY_CONTEXT_SESSION
            | ime_ipc_protocol::CAPABILITY_DOCUMENT_RIGHT_CONTEXT;
    }
    if personalization.is_some() {
        supported_capabilities |= CAPABILITY_CANDIDATE_FEEDBACK;
    }
    if options.persistent {
        trace_startup("before-listeners");
        supported_capabilities |= CAPABILITY_SHUTDOWN;
        return run_persistent(
            options,
            PersistentRuntime {
                ranker,
                lexicon,
                abbreviation_lexicon,
                correction_ranker: correction_ranker.map(Arc::new),
                composition_ranker: composition_ranker.map(Arc::new),
                exact_context_ranker: exact_context_ranker.map(Arc::new),
                exact_context_index: exact_context_index.map(Arc::new),
                end_boundary_index: end_boundary_index.map(Arc::new),
                nextword_runtime,
                personalization,
                input_config,
                supported_capabilities,
                engine_generation,
                engine_generation_id,
            },
        );
    }
    let mut server = create_data_server(options.endpoint_scope.as_deref(), true)?;
    println!(
        "ready pipe={} session={} connections={} expected_client_pid={} capabilities={} engine_generation={}",
        server.endpoint().pipe_name,
        server.endpoint().session_id,
        options.connections,
        options
            .expected_client_pid
            .map_or_else(|| "any".to_owned(), |pid| pid.to_string()),
        supported_capabilities,
        engine_generation.as_deref().unwrap_or("none"),
    );

    let mut connection_index = 0_u32;
    while connection_index < options.connections {
        let client = server.accept(options.accept_timeout)?;
        let hello_frame = server.read_frame(options.io_timeout)?;
        if hello_frame.header.kind != MessageKind::Hello
            || hello_frame.header.session_nonce != 0
            || hello_frame.header.request_id != 0
            || hello_frame.header.context_id != 0
            || hello_frame.header.generation != 0
        {
            return Err("invalid Hello frame header".into());
        }
        let hello = Hello::decode(&hello_frame.payload)?;
        if hello.process_id != client.process_id || hello.session_id != client.session_id {
            return Err("Hello identity does not match kernel pipe identity".into());
        }
        if options
            .expected_client_pid
            .is_some_and(|expected| client.process_id != expected)
        {
            println!(
                "ignored pid={} expected_client_pid={}",
                client.process_id,
                options.expected_client_pid.unwrap_or_default()
            );
            server.disconnect()?;
            continue;
        }

        let nonce = random_session_nonce()?;
        let selected_minor = hello_frame.header.protocol_minor;
        let negotiated_max = hello.max_frame_bytes.min(MAX_FRAME_BYTES as u32);
        let session_capabilities = capabilities_for_minor(supported_capabilities, selected_minor);
        let ack = HelloAck {
            status: 0,
            selected_minor,
            max_frame_bytes: negotiated_max,
            capabilities: hello.capabilities & session_capabilities,
            session_nonce: nonce,
            // SAFETY: this Win32 function has no pointer preconditions.
            process_id: unsafe { GetCurrentProcessId() },
            session_id: server.endpoint().session_id,
            build_id: HOST_BUILD_ID,
            engine_generation_id,
        };
        let ack_frame = Frame::new_with_minor(
            selected_minor,
            MessageKind::HelloAck,
            ack.encode_for_minor(selected_minor)?,
            nonce,
            0,
            0,
            0,
        )?;
        server.write_frame(&ack_frame, options.io_timeout)?;
        let negotiated_capabilities = ack.capabilities;

        let mut sequence = RequestSequence::new_with_minor(nonce, selected_minor)?;
        let mut decoder = IncrementalDecoder::default();
        let mut context_sessions = ContextSessionStore::default();
        let mut health_count = 0_u32;
        let mut rank_count = 0_u32;
        let mut decode_count = 0_u32;
        loop {
            let frame = server.read_frame(options.io_timeout)?;
            sequence.accept(&frame.header)?;
            match frame.header.kind {
                MessageKind::Health => {
                    let health = Health::decode(&frame.payload)?;
                    let response = Frame::new_with_minor(
                        selected_minor,
                        MessageKind::HealthAck,
                        health.encode().to_vec(),
                        nonce,
                        frame.header.request_id,
                        frame.header.context_id,
                        frame.header.generation,
                    )?;
                    server.write_frame(&response, options.io_timeout)?;
                    health_count = health_count.saturating_add(1);
                }
                MessageKind::RankRequest if negotiated_capabilities & CAPABILITY_RANK != 0 => {
                    let ranker = ranker
                        .as_mut()
                        .ok_or("rank capability was negotiated without a model")?;
                    let response = process_rank_request(&frame, nonce, selected_minor, ranker)?;
                    server.write_frame(&response, options.io_timeout)?;
                    rank_count = rank_count.saturating_add(1);
                }
                MessageKind::DecodeRequest if negotiated_capabilities & CAPABILITY_DECODE != 0 => {
                    let lexicon = lexicon
                        .as_deref()
                        .ok_or("decode capability was negotiated without a lexicon")?;
                    let generation = engine_generation_id
                        .ok_or("decode capability was negotiated without a generation")?;
                    let context_view = context_sessions.view(frame.header.context_id);
                    let response = process_decode_request(
                        &frame,
                        nonce,
                        selected_minor,
                        lexicon,
                        abbreviation_lexicon.as_deref(),
                        &mut decoder,
                        DecodeModels {
                            engine_generation_id: generation,
                            correction_ranker: correction_ranker.as_ref(),
                            composition_ranker: composition_ranker.as_ref(),
                            exact_context_ranker: exact_context_ranker.as_ref(),
                            exact_context_index: exact_context_index.as_ref(),
                            end_boundary_index: end_boundary_index.as_ref(),
                            nextword_runtime: nextword_runtime.as_deref(),
                            personalization: personalization.as_deref(),
                            context_session: context_view.as_ref(),
                        },
                    )?;
                    server.write_frame(&response, options.io_timeout)?;
                    decode_count = decode_count.saturating_add(1);
                }
                MessageKind::ContextSnapshotUpdate
                    if negotiated_capabilities & CAPABILITY_CONTEXT_SESSION != 0 =>
                {
                    process_context_snapshot_update(&frame, &mut context_sessions)?;
                }
                MessageKind::CandidateFeedbackRequest
                    if negotiated_capabilities & CAPABILITY_CANDIDATE_FEEDBACK != 0 =>
                {
                    let personalization = personalization
                        .as_deref()
                        .ok_or("candidate feedback negotiated without a user data store")?;
                    let response = process_candidate_feedback_request(
                        &frame,
                        nonce,
                        selected_minor,
                        personalization,
                    )?;
                    server.write_frame(&response, options.io_timeout)?;
                }
                MessageKind::Cancel if frame.payload.is_empty() => break,
                _ => return Err("unexpected post-handshake message".into()),
            }
        }
        server.disconnect()?;
        println!(
            "connection={} client_pid={} health={} rank={} decode={} status=passed",
            connection_index + 1,
            client.process_id,
            health_count,
            rank_count,
            decode_count,
        );
        connection_index = connection_index.saturating_add(1);
    }
    println!("status=passed");
    Ok(())
}

struct PersistentRuntime {
    ranker: Option<OrtRanker>,
    lexicon: Option<Arc<Lexicon>>,
    abbreviation_lexicon: Option<Arc<Lexicon>>,
    correction_ranker: Option<Arc<FtrlModel>>,
    composition_ranker: Option<Arc<FtrlModel>>,
    exact_context_ranker: Option<Arc<FtrlModel>>,
    exact_context_index: Option<Arc<ExactContextIndex>>,
    end_boundary_index: Option<Arc<EndBoundaryIndex>>,
    nextword_runtime: Option<Arc<ProductNextwordRuntime>>,
    personalization: Option<Arc<PersonalizationState>>,
    input_config: Option<Arc<Mutex<InputConfigStore>>>,
    supported_capabilities: u64,
    engine_generation: Option<String>,
    engine_generation_id: Option<[u8; 32]>,
}

fn run_persistent(options: Options, runtime: PersistentRuntime) -> Result<(), Box<dyn Error>> {
    let PersistentRuntime {
        ranker,
        lexicon,
        abbreviation_lexicon,
        correction_ranker,
        composition_ranker,
        exact_context_ranker,
        exact_context_index,
        end_boundary_index,
        nextword_runtime,
        personalization,
        input_config,
        supported_capabilities,
        engine_generation,
        engine_generation_id,
    } = runtime;
    let ranker = Arc::new(Mutex::new(ranker));
    // Accepting clients and executing the engine are separate concerns. Connections stay
    // available at the transport layer while expensive Decode work remains bounded, matching the
    // proven broker pattern used by mature Windows IMEs.
    let decode_gate = Arc::new(Mutex::new(()));
    let shutting_down = Arc::new(AtomicBool::new(false));
    let mut frontend_registry = status_bar::FrontendRegistry::default();
    let desktop_surface = options.endpoint_scope.is_none();
    if desktop_surface && let Some(store) = &input_config {
        let directory = options
            .input_config
            .as_ref()
            .and_then(|p| p.parent())
            .unwrap_or(std::path::Path::new("."))
            .to_owned();
        let speed = typing_speed::TypingSpeed::open(Some(
            directory.join("stats").join("typing-speed-v1.json"),
        ));
        frontend_registry.attach_typing_speed(speed.clone());
        let settings_personalization = personalization.clone();
        let actions: Arc<settings_window::ActionHandler> = Arc::new(move |action| {
            use settings_window::DataAction;
            match action {
                DataAction::UndoLearning => {
                    let restored = settings_personalization
                        .as_ref()
                        .ok_or_else(|| io::Error::other("学习存储不可用"))?
                        .undo_learning()?;
                    Ok(if restored {
                        "已撤销上次学习，手动词条保持不变"
                    } else {
                        "当前会话没有可撤销的学习记录"
                    }
                    .into())
                }
                DataAction::ClearLearning => {
                    settings_personalization
                        .as_ref()
                        .ok_or_else(|| io::Error::other("学习存储不可用"))?
                        .clear_learning()?;
                    Ok("学习记录已清空".into())
                }
                DataAction::ClearObservations => {
                    settings_personalization
                        .as_ref()
                        .and_then(|p| p.daily_use_recorder.as_ref())
                        .ok_or_else(|| io::Error::other("观察记录服务不可用"))?
                        .clear()?;
                    Ok("观察记录已清空".into())
                }
                DataAction::ExportObservations(path) => {
                    settings_personalization
                        .as_ref()
                        .and_then(|p| p.daily_use_recorder.as_ref())
                        .ok_or_else(|| io::Error::other("观察记录服务不可用"))?
                        .export_encrypted(path)?;
                    Ok("加密记录已导出".into())
                }
                DataAction::ClearTypingStats => {
                    speed.clear()?;
                    Ok("测速记录已清空".into())
                }
                DataAction::TypingStatsSummary => Ok(speed.summary().settings_line()),
                DataAction::Diagnostics => {
                    let config = ime_preferences_windows::current();
                    Ok(format!(
                        "宿主进程：{}\n配置版本：{}\n个性化学习：{}\n观察记录：{}\n",
                        std::process::id(),
                        config.revision,
                        config.preferences.privacy.learning,
                        config.preferences.privacy.observations
                    ))
                }
            }
        });
        let service = Arc::new(settings_window::SettingsService {
            config: Arc::clone(store),
            actions: Some(actions),
            generation: engine_generation.clone().unwrap_or_else(|| "开发版".into()),
            directory,
        });
        frontend_registry.attach_settings(
            Arc::clone(store),
            Arc::new(move || {
                settings_window::open(Arc::clone(&service));
            }),
            Arc::new(settings_window::close_owned),
            Arc::new(settings_window::translate_message),
        );
    }
    let mut status_bar = if desktop_surface {
        match status_bar::StatusBarHandle::start(frontend_registry.clone()) {
            Ok(handle) => Some(handle),
            Err(error) => {
                eprintln!("status bar unavailable; input remains active: {error}");
                None
            }
        }
    } else {
        None
    };
    let data_shared = Arc::new(DataEndpointShared {
        ranker,
        decode_gate,
        lexicon,
        abbreviation_lexicon,
        correction_ranker,
        composition_ranker,
        exact_context_ranker,
        exact_context_index,
        end_boundary_index,
        nextword_runtime,
        personalization,
        shutting_down: Arc::clone(&shutting_down),
        expected_client_pid: options.expected_client_pid,
        io_timeout: options.io_timeout,
        supported_capabilities,
        endpoint_scope: options.endpoint_scope.clone(),
        engine_generation_id,
        next_connection_id: AtomicU64::new(1),
    });
    let control_endpoint = ControlEndpoint {
        io_timeout: options.io_timeout,
        endpoint_scope: options.endpoint_scope.clone(),
        engine_generation_id,
        input_config,
        frontend_registry,
        shutting_down: Arc::clone(&shutting_down),
        allow_shutdown: true,
        admit: None,
    };
    let listener = create_data_server(options.endpoint_scope.as_deref(), true)?;
    let control_listener = create_control_server(options.endpoint_scope.as_deref())?;
    let control_pipe_name = control_listener.endpoint().pipe_name.clone();
    let desktop_control = control_endpoint.clone();
    let control_handle = thread::Builder::new()
        .name("cnime-host-control".to_owned())
        .spawn(move || {
            let endpoint_scope = desktop_control.endpoint_scope.clone();
            run_control_listener(
                control_listener,
                &|| create_control_server(endpoint_scope.as_deref()),
                &desktop_control,
            )
            .map_err(|error| error.to_string())
        })?;
    // TIPs inside AppContainers (Windows Search, Xbox Game Bar, Store apps) reach the Host only
    // through the AppContainer endpoints (docs/158). A failure there leaves desktop input intact.
    let app_container_endpoints =
        app_container::start(&options, &data_shared, &control_endpoint, supported_capabilities);
    keep_loaded_engine_resident();
    println!(
        "ready pipe={} control_pipe={} session={} mode=persistent pipe_instance_limit={} connection_model=shared-per-tip-process expected_client_pid={} capabilities={} engine_generation={} tray=disabled-rime-compatible status_bar={}",
        listener.endpoint().pipe_name,
        control_pipe_name,
        listener.endpoint().session_id,
        MAX_PIPE_INSTANCES,
        options
            .expected_client_pid
            .map_or_else(|| "any".to_owned(), |pid| pid.to_string()),
        supported_capabilities,
        engine_generation.as_deref().unwrap_or("none"),
        if status_bar.is_some() {
            "hosted"
        } else {
            "disabled"
        },
    );

    let data_scope = options.endpoint_scope.clone();
    let data_result = run_data_listener(
        &data_shared,
        listener,
        &|| create_data_server(data_scope.as_deref(), false),
        supported_capabilities,
        None,
    );

    if data_result.is_err() {
        shutting_down.store(true, Ordering::Release);
        let _wake_control =
            connect_control_client(options.endpoint_scope.as_deref(), options.io_timeout);
    }
    let control_result = control_handle
        .join()
        .map_err(|_| "control listener thread panicked".to_owned())?;
    shutting_down.store(true, Ordering::Release);
    app_container::stop(app_container_endpoints, &options, options.io_timeout);
    if let Some(handle) = status_bar.as_mut() {
        handle.stop();
    }
    data_result?;
    control_result.map_err(Box::<dyn Error>::from)?;
    println!("status=shutdown");
    Ok(())
}

/// What every data connection shares, whichever endpoint accepted it.
struct DataEndpointShared {
    ranker: Arc<Mutex<Option<OrtRanker>>>,
    decode_gate: Arc<Mutex<()>>,
    lexicon: Option<Arc<Lexicon>>,
    abbreviation_lexicon: Option<Arc<Lexicon>>,
    correction_ranker: Option<Arc<FtrlModel>>,
    composition_ranker: Option<Arc<FtrlModel>>,
    exact_context_ranker: Option<Arc<FtrlModel>>,
    exact_context_index: Option<Arc<ExactContextIndex>>,
    end_boundary_index: Option<Arc<EndBoundaryIndex>>,
    nextword_runtime: Option<Arc<ProductNextwordRuntime>>,
    personalization: Option<Arc<PersonalizationState>>,
    shutting_down: Arc<AtomicBool>,
    expected_client_pid: Option<u32>,
    io_timeout: Duration,
    supported_capabilities: u64,
    endpoint_scope: Option<String>,
    engine_generation_id: Option<[u8; 32]>,
    next_connection_id: AtomicU64,
}

/// Accepts data clients on one endpoint until shutdown. `create_instance` arms the next pipe
/// instance; `capabilities` is what this endpoint may offer, so the AppContainer endpoint can
/// withhold Shutdown; `admit` sees every client first and may turn it away. The endpoint name is
/// held throughout: the next instance exists before a connected one is handed over, and a
/// turned-away client's instance is reused.
fn run_data_listener(
    shared: &Arc<DataEndpointShared>,
    mut listener: PipeServer,
    create_instance: &dyn Fn() -> Result<PipeServer, TransportError>,
    capabilities: u64,
    admit: Option<&ClientAdmission>,
) -> Result<(), Box<dyn Error>> {
    let (finished_tx, finished_rx) = mpsc::channel::<(u64, String)>();
    let mut connections = BTreeMap::<u64, JoinHandle<()>>::new();
    'data: loop {
        reap_finished_connections(&finished_rx, &mut connections, false)?;
        let client = loop {
            match listener.accept(PERSISTENT_WAIT) {
                Ok(client) => break client,
                Err(_) if shared.shutting_down.load(Ordering::Acquire) => {
                    break 'data Ok(());
                }
                Err(error) if error.is_recoverable_listener_accept_error() => {
                    eprintln!("data listener recovered transient peer disconnect: {error}");
                    listener = create_instance()?;
                }
                Err(error) => break 'data Err(Box::<dyn Error>::from(error)),
            }
        };
        if shared.shutting_down.load(Ordering::Acquire) {
            break Ok(());
        }
        if admit.is_some_and(|admit| !admit(&client)) {
            if listener.reset().is_err() {
                listener = create_instance()?;
            }
            continue;
        }
        let connection_id = shared.next_connection_id.fetch_add(1, Ordering::Relaxed);
        let connected_server = listener;
        let connection = Arc::clone(shared);
        let finished_tx = finished_tx.clone();
        let handle = thread::Builder::new()
            .name(format!("cnime-host-client-{connection_id}"))
            .spawn(move || {
                let result = serve_persistent_connection(
                    connected_server,
                    client,
                    PersistentConnectionContext {
                        expected_client_pid: connection.expected_client_pid,
                        io_timeout: connection.io_timeout,
                        supported_capabilities: connection.supported_capabilities & capabilities,
                        endpoint_scope: connection.endpoint_scope.as_deref(),
                        engine_generation_id: connection.engine_generation_id,
                        ranker: &connection.ranker,
                        decode_gate: &connection.decode_gate,
                        lexicon: connection.lexicon.as_deref(),
                        abbreviation_lexicon: connection.abbreviation_lexicon.as_deref(),
                        correction_ranker: connection.correction_ranker.as_deref(),
                        composition_ranker: connection.composition_ranker.as_deref(),
                        exact_context_ranker: connection.exact_context_ranker.as_deref(),
                        exact_context_index: connection.exact_context_index.as_deref(),
                        end_boundary_index: connection.end_boundary_index.as_deref(),
                        nextword_runtime: connection.nextword_runtime.as_deref(),
                        personalization: connection.personalization.as_deref(),
                        shutting_down: &connection.shutting_down,
                    },
                );
                // A connection the Host itself ended with an error is reported at once: the
                // listener only reaps finished connections when it runs out of pipe instances,
                // so the reason a client lost its pipe used to stay out of the log (docs/143).
                // A client that simply went away is the ordinary end and stays quiet.
                let departed = result.as_ref().err().is_some_and(|error| {
                    error
                        .downcast_ref::<ime_ipc_windows::TransportError>()
                        .is_some_and(ime_ipc_windows::TransportError::is_transient_peer_disconnect)
                });
                let status = match result {
                    Ok(()) => "passed".to_owned(),
                    Err(error) => format!("failed:{error}"),
                };
                if status != "passed" && !departed {
                    println!("connection={connection_id} status={status}");
                }
                let _ = finished_tx.send((connection_id, status));
            })?;
        connections.insert(connection_id, handle);
        let next_listener = loop {
            match create_instance() {
                Ok(listener) => break Some(listener),
                Err(error) if error.is_pipe_capacity_exhausted() => {
                    // This is the Windows kernel ceiling (currently 255), not the old
                    // eight-client software gate. Reap one closed client and immediately arm
                    // the next accept instead of terminating the host.
                    reap_finished_connections(&finished_rx, &mut connections, true)?;
                    if shared.shutting_down.load(Ordering::Acquire) {
                        break None;
                    }
                }
                Err(error) => return Err(Box::<dyn Error>::from(error)),
            }
        };
        let Some(next_listener) = next_listener else {
            break Ok(());
        };
        listener = next_listener;
    }
}

/// Which clients an endpoint serves, beyond the user and session checks of the pipe itself. The
/// AppContainer endpoints serve every client and use it to note which containers connected.
type ClientAdmission = Arc<dyn Fn(&ClientIdentity) -> bool + Send + Sync>;

/// What a control endpoint serves with. The AppContainer endpoint sets `allow_shutdown` to false.
#[derive(Clone)]
struct ControlEndpoint {
    io_timeout: Duration,
    endpoint_scope: Option<String>,
    engine_generation_id: Option<[u8; 32]>,
    input_config: Option<Arc<Mutex<InputConfigStore>>>,
    frontend_registry: status_bar::FrontendRegistry,
    shutting_down: Arc<AtomicBool>,
    allow_shutdown: bool,
    admit: Option<ClientAdmission>,
}

/// Serves the single-instance control endpoint. The one instance is disconnected and reused
/// after every client instead of being closed and created again: closing it left the name absent
/// for a moment (every 200 ms with a TIP's status updates), long enough for another process that
/// may create pipes there to take it, after which creating it again failed and control stopped
/// for good (docs/156). `create` is only the fallback for an instance that cannot be reset.
fn run_control_listener(
    mut listener: PipeServer,
    create: &dyn Fn() -> Result<PipeServer, TransportError>,
    endpoint: &ControlEndpoint,
) -> Result<(), Box<dyn Error>> {
    let shutting_down = endpoint.shutting_down.as_ref();
    loop {
        let client = match listener.accept(PERSISTENT_WAIT) {
            Ok(client) => client,
            Err(_) if shutting_down.load(Ordering::Acquire) => return Ok(()),
            Err(error) if error.is_recoverable_listener_accept_error() => {
                eprintln!("control listener recovered transient peer disconnect: {error}");
                if listener.reset().is_err() {
                    // The control endpoint has a single instance, so the broken one has to be
                    // gone before its replacement can be created.
                    drop(listener);
                    listener = create()?;
                }
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        if shutting_down.load(Ordering::Acquire) {
            return Ok(());
        }
        if endpoint.admit.as_ref().is_some_and(|admit| !admit(&client)) {
            if listener.reset().is_err() {
                drop(listener);
                listener = create()?;
            }
            continue;
        }
        let served = serve_control_connection(
            &mut listener,
            client,
            endpoint.io_timeout,
            ControlConnectionContext {
                endpoint_scope: endpoint.endpoint_scope.as_deref(),
                engine_generation_id: endpoint.engine_generation_id,
                input_config: endpoint.input_config.as_deref(),
                frontend_registry: &endpoint.frontend_registry,
                shutting_down,
                allow_shutdown: endpoint.allow_shutdown,
            },
        );
        // Served or not, the instance goes back to listening for the next client.
        if listener.reset().is_err() {
            drop(listener);
            listener = create()?;
        }
        match served {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(error) => {
                eprintln!("control connection rejected: {error}");
            }
        }
        if shutting_down.load(Ordering::Acquire) {
            return Ok(());
        }
    }
}

struct ControlConnectionContext<'a> {
    endpoint_scope: Option<&'a str>,
    engine_generation_id: Option<[u8; 32]>,
    input_config: Option<&'a Mutex<InputConfigStore>>,
    frontend_registry: &'a status_bar::FrontendRegistry,
    shutting_down: &'a AtomicBool,
    allow_shutdown: bool,
}

fn serve_control_connection(
    server: &mut PipeServer,
    client: ClientIdentity,
    io_timeout: Duration,
    context: ControlConnectionContext<'_>,
) -> Result<bool, Box<dyn Error>> {
    let ControlConnectionContext {
        endpoint_scope,
        engine_generation_id,
        input_config,
        frontend_registry,
        shutting_down,
        allow_shutdown,
    } = context;
    let hello_frame = server.read_frame(io_timeout)?;
    if hello_frame.header.kind != MessageKind::Hello
        || hello_frame.header.session_nonce != 0
        || hello_frame.header.request_id != 0
        || hello_frame.header.context_id != 0
        || hello_frame.header.generation != 0
    {
        return Err("invalid control Hello frame header".into());
    }
    let hello = Hello::decode(&hello_frame.payload)?;
    if hello.process_id != client.process_id || hello.session_id != client.session_id {
        return Err("control Hello identity does not match kernel pipe identity".into());
    }

    let nonce = random_session_nonce()?;
    let selected_minor = hello_frame.header.protocol_minor;
    // An AppContainer endpoint serves a sandboxed shell's TIP, which never stops the Host.
    let control_capabilities = CAPABILITY_HEALTH
        | if allow_shutdown { CAPABILITY_SHUTDOWN } else { 0 }
        | if input_config.is_some() && selected_minor >= INPUT_CONFIG_PROTOCOL_MINOR {
            CAPABILITY_INPUT_CONFIG
        } else {
            0
        }
        | if selected_minor >= FRONTEND_STATUS_PROTOCOL_MINOR {
            CAPABILITY_FRONTEND_STATUS
        } else {
            0
        }
        | if frontend_registry.counts_typing() && selected_minor >= FRONTEND_STATUS_PROTOCOL_MINOR {
            CAPABILITY_TYPING_STATS
        } else {
            0
        };
    let ack = HelloAck {
        status: 0,
        selected_minor,
        max_frame_bytes: hello.max_frame_bytes.min(MAX_FRAME_BYTES as u32),
        capabilities: hello.capabilities & control_capabilities,
        session_nonce: nonce,
        // SAFETY: this Win32 function has no pointer preconditions.
        process_id: unsafe { GetCurrentProcessId() },
        session_id: server.endpoint().session_id,
        build_id: HOST_BUILD_ID,
        engine_generation_id,
    };
    let ack_frame = Frame::new_with_minor(
        selected_minor,
        MessageKind::HelloAck,
        ack.encode_for_minor(selected_minor)?,
        nonce,
        0,
        0,
        0,
    )?;
    server.write_frame(&ack_frame, io_timeout)?;

    let mut sequence = RequestSequence::new_with_minor(nonce, selected_minor)?;
    let frame = server.read_frame(io_timeout)?;
    sequence.accept(&frame.header)?;
    let shutdown_requested = match frame.header.kind {
        MessageKind::Health if ack.capabilities & CAPABILITY_HEALTH != 0 => {
            let health = Health::decode(&frame.payload)?;
            let response = Frame::new_with_minor(
                selected_minor,
                MessageKind::HealthAck,
                health.encode().to_vec(),
                nonce,
                frame.header.request_id,
                frame.header.context_id,
                frame.header.generation,
            )?;
            server.write_frame(&response, io_timeout)?;
            false
        }
        MessageKind::ShutdownRequest
            if ack.capabilities & CAPABILITY_SHUTDOWN != 0 && frame.payload.is_empty() =>
        {
            let response = Frame::new_with_minor(
                selected_minor,
                MessageKind::ShutdownAck,
                Vec::new(),
                nonce,
                frame.header.request_id,
                frame.header.context_id,
                frame.header.generation,
            )?;
            server.write_frame(&response, io_timeout)?;
            shutting_down.store(true, Ordering::Release);
            let _wake_listener = connect_data_client(endpoint_scope, io_timeout);
            true
        }
        MessageKind::InputConfigGet
            if ack.capabilities & CAPABILITY_INPUT_CONFIG != 0 && frame.payload.is_empty() =>
        {
            let snapshot = input_config
                .ok_or("input configuration negotiated without a store")?
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot()?;
            write_input_config_snapshot(
                server,
                selected_minor,
                nonce,
                &frame,
                snapshot,
                io_timeout,
            )?;
            false
        }
        MessageKind::InputConfigUpdate if ack.capabilities & CAPABILITY_INPUT_CONFIG != 0 => {
            let command = InputConfigCommand::decode(&frame.payload)?;
            let mut store = input_config
                .ok_or("input configuration negotiated without a store")?
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let snapshot = if command.field == ime_ipc_protocol::InputConfigField::Mode {
                if let Some(app) = settings_client_application(client.process_id) {
                    store.remember_application_mode(app, command.enabled)?
                } else {
                    store.snapshot()?
                }
            } else {
                store.apply(command)?
            };
            drop(store);
            write_input_config_snapshot(
                server,
                selected_minor,
                nonce,
                &frame,
                snapshot,
                io_timeout,
            )?;
            false
        }
        MessageKind::FrontendStatusUpdate if ack.capabilities & CAPABILITY_FRONTEND_STATUS != 0 => {
            let (status, typing) = if ack.capabilities & CAPABILITY_TYPING_STATS != 0 {
                FrontendStatusPayload::decode_with_typing(&frame.payload)?
            } else {
                (FrontendStatusPayload::decode(&frame.payload)?, None)
            };
            let command = frontend_registry
                .apply_status_with_typing(client.process_id, status, typing)
                .map_err(std::io::Error::other)?;
            write_frontend_command(
                server,
                selected_minor,
                nonce,
                &frame,
                command,
                io_timeout,
            )?;
            false
        }
        _ => return Err("non-management message on control endpoint".into()),
    };
    // DisconnectNamedPipe discards unread response bytes. Wait, within the existing IO budget, for
    // the one-shot control client to consume the response and close its end before disconnecting.
    let _ = server.read_frame(io_timeout);
    server.disconnect()?;
    Ok(shutdown_requested)
}

fn settings_client_application(process_id: u32) -> Option<String> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }.ok()?;
    let mut text = vec![0_u16; 32_768];
    let mut length = text.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(text.as_mut_ptr()),
            &raw mut length,
        )
    };
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(process) };
    result.ok()?;
    std::path::Path::new(&String::from_utf16_lossy(&text[..length as usize]))
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
}

fn write_frontend_command(
    server: &mut PipeServer,
    protocol_minor: u16,
    nonce: u64,
    request: &Frame,
    command: FrontendCommandPayload,
    io_timeout: Duration,
) -> Result<(), Box<dyn Error>> {
    let response = Frame::new_with_minor(
        protocol_minor,
        MessageKind::FrontendCommand,
        command.encode()?.to_vec(),
        nonce,
        request.header.request_id,
        request.header.context_id,
        request.header.generation,
    )?;
    server.write_frame(&response, io_timeout)?;
    Ok(())
}

fn write_input_config_snapshot(
    server: &mut PipeServer,
    protocol_minor: u16,
    nonce: u64,
    request: &Frame,
    snapshot: InputConfigSnapshot,
    io_timeout: Duration,
) -> Result<(), Box<dyn Error>> {
    let response = Frame::new_with_minor(
        protocol_minor,
        MessageKind::InputConfigSnapshot,
        snapshot.encode_for_minor(protocol_minor)?.to_vec(),
        nonce,
        request.header.request_id,
        request.header.context_id,
        request.header.generation,
    )?;
    server.write_frame(&response, io_timeout)?;
    Ok(())
}

fn reap_finished_connections(
    finished_rx: &mpsc::Receiver<(u64, String)>,
    connections: &mut BTreeMap<u64, JoinHandle<()>>,
    wait_for_one: bool,
) -> Result<(), Box<dyn Error>> {
    let first = if wait_for_one {
        Some(finished_rx.recv()?)
    } else {
        finished_rx.try_recv().ok()
    };
    let Some((connection_id, status)) = first else {
        return Ok(());
    };
    finish_connection(connection_id, status, connections);
    while let Ok((connection_id, status)) = finished_rx.try_recv() {
        finish_connection(connection_id, status, connections);
    }
    Ok(())
}

fn finish_connection(
    connection_id: u64,
    status: String,
    connections: &mut BTreeMap<u64, JoinHandle<()>>,
) {
    if let Some(handle) = connections.remove(&connection_id) {
        let joined = handle.join().is_ok();
        println!("connection={connection_id} status={status} joined={joined}");
    }
}

struct PersistentConnectionContext<'a> {
    expected_client_pid: Option<u32>,
    io_timeout: Duration,
    supported_capabilities: u64,
    endpoint_scope: Option<&'a str>,
    engine_generation_id: Option<[u8; 32]>,
    ranker: &'a Mutex<Option<OrtRanker>>,
    decode_gate: &'a Mutex<()>,
    lexicon: Option<&'a Lexicon>,
    abbreviation_lexicon: Option<&'a Lexicon>,
    correction_ranker: Option<&'a FtrlModel>,
    composition_ranker: Option<&'a FtrlModel>,
    exact_context_ranker: Option<&'a FtrlModel>,
    exact_context_index: Option<&'a ExactContextIndex>,
    end_boundary_index: Option<&'a EndBoundaryIndex>,
    nextword_runtime: Option<&'a ProductNextwordRuntime>,
    personalization: Option<&'a PersonalizationState>,
    shutting_down: &'a AtomicBool,
}

fn serve_persistent_connection(
    mut server: PipeServer,
    client: ClientIdentity,
    context: PersistentConnectionContext<'_>,
) -> Result<(), Box<dyn Error>> {
    let PersistentConnectionContext {
        expected_client_pid,
        io_timeout,
        supported_capabilities,
        endpoint_scope,
        engine_generation_id,
        ranker,
        decode_gate,
        lexicon,
        abbreviation_lexicon,
        correction_ranker,
        composition_ranker,
        exact_context_ranker,
        exact_context_index,
        end_boundary_index,
        nextword_runtime,
        personalization,
        shutting_down,
    } = context;
    let hello_frame = server.read_frame(io_timeout)?;
    if hello_frame.header.kind != MessageKind::Hello
        || hello_frame.header.session_nonce != 0
        || hello_frame.header.request_id != 0
        || hello_frame.header.context_id != 0
        || hello_frame.header.generation != 0
    {
        return Err("invalid Hello frame header".into());
    }
    let hello = Hello::decode(&hello_frame.payload)?;
    if hello.process_id != client.process_id || hello.session_id != client.session_id {
        return Err("Hello identity does not match kernel pipe identity".into());
    }
    if expected_client_pid.is_some_and(|expected| client.process_id != expected) {
        server.disconnect()?;
        return Ok(());
    }

    let nonce = random_session_nonce()?;
    let selected_minor = hello_frame.header.protocol_minor;
    let negotiated_max = hello.max_frame_bytes.min(MAX_FRAME_BYTES as u32);
    let session_capabilities = capabilities_for_minor(supported_capabilities, selected_minor);
    let ack = HelloAck {
        status: 0,
        selected_minor,
        max_frame_bytes: negotiated_max,
        capabilities: hello.capabilities & session_capabilities,
        session_nonce: nonce,
        // SAFETY: this Win32 function has no pointer preconditions.
        process_id: unsafe { GetCurrentProcessId() },
        session_id: server.endpoint().session_id,
        build_id: HOST_BUILD_ID,
        engine_generation_id,
    };
    let ack_frame = Frame::new_with_minor(
        selected_minor,
        MessageKind::HelloAck,
        ack.encode_for_minor(selected_minor)?,
        nonce,
        0,
        0,
        0,
    )?;
    server.write_frame(&ack_frame, io_timeout)?;

    let mut sequence = RequestSequence::new_with_minor(nonce, selected_minor)?;
    let mut decoder = IncrementalDecoder::default();
    let mut context_sessions = ContextSessionStore::default();
    loop {
        let frame = match server.read_frame(PERSISTENT_CONNECTION_POLL) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) if shutting_down.load(Ordering::Acquire) => break,
            Err(TransportError::Timeout) => continue,
            Err(error) => return Err(error.into()),
        };
        sequence.accept(&frame.header)?;
        match frame.header.kind {
            MessageKind::Health => {
                let health = Health::decode(&frame.payload)?;
                let response = Frame::new_with_minor(
                    selected_minor,
                    MessageKind::HealthAck,
                    health.encode().to_vec(),
                    nonce,
                    frame.header.request_id,
                    frame.header.context_id,
                    frame.header.generation,
                )?;
                server.write_frame(&response, io_timeout)?;
            }
            MessageKind::RankRequest if ack.capabilities & CAPABILITY_RANK != 0 => {
                let mut guard = ranker
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let ranker = guard
                    .as_mut()
                    .ok_or("rank capability was negotiated without a model")?;
                let response = process_rank_request(&frame, nonce, selected_minor, ranker)?;
                drop(guard);
                server.write_frame(&response, io_timeout)?;
            }
            MessageKind::DecodeRequest if ack.capabilities & CAPABILITY_DECODE != 0 => {
                let lexicon =
                    lexicon.ok_or("decode capability was negotiated without a lexicon")?;
                let generation = engine_generation_id
                    .ok_or("decode capability was negotiated without a generation")?;
                let gate = decode_gate
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let context_view = context_sessions.view(frame.header.context_id);
                let response = process_decode_request(
                    &frame,
                    nonce,
                    selected_minor,
                    lexicon,
                    abbreviation_lexicon,
                    &mut decoder,
                    DecodeModels {
                        engine_generation_id: generation,
                        correction_ranker,
                        composition_ranker,
                        exact_context_ranker,
                        exact_context_index,
                        end_boundary_index,
                        nextword_runtime,
                        personalization,
                        context_session: context_view.as_ref(),
                    },
                )?;
                drop(gate);
                server.write_frame(&response, io_timeout)?;
            }
            MessageKind::ContextSnapshotUpdate
                if ack.capabilities & CAPABILITY_CONTEXT_SESSION != 0 =>
            {
                process_context_snapshot_update(&frame, &mut context_sessions)?;
            }
            MessageKind::CandidateFeedbackRequest
                if ack.capabilities & CAPABILITY_CANDIDATE_FEEDBACK != 0 =>
            {
                let personalization = personalization
                    .ok_or("candidate feedback negotiated without a user data store")?;
                let response = process_candidate_feedback_request(
                    &frame,
                    nonce,
                    selected_minor,
                    personalization,
                )?;
                server.write_frame(&response, io_timeout)?;
            }
            MessageKind::ShutdownRequest
                if ack.capabilities & CAPABILITY_SHUTDOWN != 0 && frame.payload.is_empty() =>
            {
                let response = Frame::new_with_minor(
                    selected_minor,
                    MessageKind::ShutdownAck,
                    Vec::new(),
                    nonce,
                    frame.header.request_id,
                    frame.header.context_id,
                    frame.header.generation,
                )?;
                server.write_frame(&response, io_timeout)?;
                shutting_down.store(true, Ordering::Release);
                let _wake_listener = connect_data_client(endpoint_scope, io_timeout);
                let _wake_control = connect_control_client(endpoint_scope, io_timeout);
                break;
            }
            MessageKind::Cancel if frame.payload.is_empty() => break,
            _ => return Err("unexpected post-handshake message".into()),
        }
    }
    server.disconnect()?;
    Ok(())
}

fn shutdown_existing(options: &Options) -> Result<(), Box<dyn Error>> {
    match shutdown_existing_via(options, true) {
        Ok(()) => Ok(()),
        Err(control_error) => {
            eprintln!("control shutdown unavailable, trying legacy data endpoint: {control_error}");
            shutdown_existing_via(options, false)
        }
    }
}

fn shutdown_existing_via(
    options: &Options,
    use_control_endpoint: bool,
) -> Result<(), Box<dyn Error>> {
    let mut failures = Vec::new();
    for protocol_minor in (MIN_COMPATIBLE_PROTOCOL_MINOR..=PROTOCOL_MINOR).rev() {
        match shutdown_existing_at_minor(options, use_control_endpoint, protocol_minor) {
            Ok(()) => return Ok(()),
            Err(error) => failures.push(format!("minor={protocol_minor}:{error}")),
        }
    }
    Err(format!(
        "all compatible shutdown handshakes failed: {}",
        failures.join(", ")
    )
    .into())
}

fn shutdown_existing_at_minor(
    options: &Options,
    use_control_endpoint: bool,
    protocol_minor: u16,
) -> Result<(), Box<dyn Error>> {
    let client = if use_control_endpoint {
        connect_control_client(options.endpoint_scope.as_deref(), options.accept_timeout)?
    } else {
        connect_data_client(options.endpoint_scope.as_deref(), options.accept_timeout)?
    };
    let hello = Hello {
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        capabilities: CAPABILITY_HEALTH | CAPABILITY_SHUTDOWN,
        process_id: std::process::id(),
        session_id: client.endpoint().session_id,
        build_id: HOST_BUILD_ID,
    };
    let hello_frame = Frame::new_with_minor(
        protocol_minor,
        MessageKind::Hello,
        hello.encode()?.to_vec(),
        0,
        0,
        0,
        0,
    )?;
    client.write_frame(&hello_frame, options.io_timeout)?;
    let ack_frame = client.read_frame(options.io_timeout)?;
    if ack_frame.header.kind != MessageKind::HelloAck || ack_frame.header.request_id != 0 {
        return Err("invalid shutdown HelloAck frame header".into());
    }
    let ack = HelloAck::decode_for_minor(&ack_frame.payload, protocol_minor)?;
    if ack.status != 0
        || ack.selected_minor != protocol_minor
        || ack_frame.header.protocol_minor != ack.selected_minor
        || ack.session_nonce == 0
        || ack.session_nonce != ack_frame.header.session_nonce
        || ack.process_id != client.server().process_id
        || ack.session_id != client.endpoint().session_id
        || ack.capabilities & CAPABILITY_SHUTDOWN == 0
    {
        return Err("host did not negotiate the shutdown capability".into());
    }
    let request = Frame::new_with_minor(
        ack.selected_minor,
        MessageKind::ShutdownRequest,
        Vec::new(),
        ack.session_nonce,
        1,
        0,
        0,
    )?;
    client.write_frame(&request, options.io_timeout)?;
    let response = client.read_frame(options.io_timeout)?;
    if response.header.kind != MessageKind::ShutdownAck
        || response.header.session_nonce != ack.session_nonce
        || response.header.request_id != 1
        || response.header.context_id != 0
        || response.header.generation != 0
        || response.header.protocol_minor != ack.selected_minor
        || !response.payload.is_empty()
    {
        return Err("invalid shutdown acknowledgement".into());
    }
    println!(
        "status=shutdown_requested server_pid={} endpoint={}",
        ack.process_id,
        if use_control_endpoint {
            "control"
        } else {
            "legacy_data"
        }
    );
    Ok(())
}

fn process_candidate_feedback_request(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    personalization: &PersonalizationState,
) -> Result<Frame, Box<dyn Error>> {
    if protocol_minor < CANDIDATE_FEEDBACK_PROTOCOL_MINOR {
        return Err("candidate feedback requires protocol minor 3".into());
    }
    let request = CandidateFeedbackRequestPayload::decode(&frame.payload)?;
    // TSF sends the successfully applied document action's generation. Core advances
    // it once when committing/selecting; bind learning to the preceding decode.
    let outcome = if let Some(source_generation) = frame.header.generation.checked_sub(1) {
        personalization.record_daily_use_selection(
            nonce,
            frame.header.context_id,
            source_generation,
            request.stable_id,
        );
        personalization.record_candidate_selection(
            nonce,
            frame.header.context_id,
            source_generation,
            request.stable_id,
        )
    } else {
        CandidateFeedbackOutcome::UnknownCandidate
    };
    Frame::new_with_minor(
        protocol_minor,
        MessageKind::CandidateFeedbackResponse,
        CandidateFeedbackResponsePayload { outcome }
            .encode()
            .to_vec(),
        nonce,
        frame.header.request_id,
        frame.header.context_id,
        frame.header.generation,
    )
    .map_err(Into::into)
}

fn resolve_abbreviation(
    abbreviation_lexicon: &Lexicon,
    raw_pinyin: &str,
) -> io::Result<Option<CandidateResolution>> {
    if !(2..=MAX_ABBREVIATION_INPUT_BYTES).contains(&raw_pinyin.len())
        || !raw_pinyin.bytes().all(|byte| byte.is_ascii_lowercase())
    {
        return Ok(None);
    }
    let initials = raw_pinyin
        .bytes()
        .map(|byte| char::from(byte).to_string())
        .collect::<Vec<_>>();
    let whole_key = initials.join(" ");
    let whole_entries = abbreviation_lexicon
        .query_abbreviation_key(&whole_key, MAX_ABBREVIATION_FINAL_CANDIDATES)?;
    if !whole_entries.is_empty() {
        return Ok(Some(abbreviation_resolution(
            whole_entries,
            initials.len(),
            initials.len(),
        )));
    }
    for prefix_len in (2..=initials.len().min(MAX_ABBREVIATION_PREFIX_INITIALS)).rev() {
        let prefix_key = initials[..prefix_len].join(" ");
        let prefix_entries = abbreviation_lexicon
            .query_abbreviation_key(&prefix_key, MAX_ABBREVIATION_FINAL_CANDIDATES)?;
        if !prefix_entries.is_empty() {
            return Ok(Some(abbreviation_resolution(
                prefix_entries,
                initials.len(),
                prefix_len,
            )));
        }
    }
    Ok(None)
}

fn abbreviation_resolution(
    entries: Vec<Candidate>,
    total_initials: usize,
    consumed_initials: usize,
) -> CandidateResolution {
    let candidates = entries
        .into_iter()
        .map(|entry| Candidate {
            stable_id: stable_candidate_id(&entry.term, &entry.pinyin),
            term: entry.term.clone(),
            pinyin: entry.pinyin.clone(),
            weight: entry.weight,
            score_kind: entry.score_kind,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: consumed_initials,
                total_syllables: total_initials,
            },
            terms: vec![entry.term],
            term_pinyin: vec![entry.pinyin],
        })
        .collect();
    CandidateResolution {
        consumed_input_bytes: consumed_initials,
        candidates,
        // This is an exact abbreviation-key hit, but the raw request is not a full-pinyin
        // dictionary key. Keep it in the decoded product tier so downstream code never queries
        // the ordinary lexicon with initials such as `zg`.
        kind: CandidateResolutionKind::Decoded,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    }
}

#[derive(Clone, Copy)]
struct DecodeModels<'a> {
    engine_generation_id: [u8; 32],
    correction_ranker: Option<&'a FtrlModel>,
    composition_ranker: Option<&'a FtrlModel>,
    exact_context_ranker: Option<&'a FtrlModel>,
    exact_context_index: Option<&'a ExactContextIndex>,
    end_boundary_index: Option<&'a EndBoundaryIndex>,
    nextword_runtime: Option<&'a ProductNextwordRuntime>,
    personalization: Option<&'a PersonalizationState>,
    context_session: Option<&'a ContextSessionView>,
}

impl DecodeModels<'_> {
    #[cfg(test)]
    fn empty(engine_generation_id: [u8; 32]) -> Self {
        mixed_english::initialize_test_fixture();
        ascii_adjacency::initialize_test_fixture();
        world_names::initialize_test_fixture();
        Self {
            engine_generation_id,
            correction_ranker: None,
            composition_ranker: None,
            exact_context_ranker: None,
            exact_context_index: None,
            end_boundary_index: None,
            nextword_runtime: None,
            personalization: None,
            context_session: None,
        }
    }
}

fn decode_immediate_context<'a>(
    payload: &'a DecodeRequestPayload,
    context_session: Option<&'a ContextSessionView>,
) -> &'a str {
    let Some(session) = context_session else {
        return left_context_without_trailing_spaces(payload.left_context.as_str());
    };
    if session.source == ContextSnapshotSource::SensitiveBaseOnly {
        return "";
    }
    left_context_without_trailing_spaces(if session.content_epoch == payload.context_epoch {
        session.immediate_suffix.as_str()
    } else {
        payload.left_context.as_str()
    })
}

/// The left context without the spaces typed after Chinese text (docs/143). A space there
/// separates items (日报 周报 没生成); it does not start a sentence. Left in the context it hid the
/// text before it from every context rule and from both language models, which then judged the
/// input as a sentence start. A context that does not end "Han character, then spaces" is
/// returned as it is, so a space after a Latin word or a digit still counts.
fn left_context_without_trailing_spaces(context: &str) -> &str {
    if TRAILING_SPACE_BOUNDARY.load(std::sync::atomic::Ordering::Relaxed) {
        return context;
    }
    let trimmed = context.trim_end_matches([' ', '\u{3000}']);
    if trimmed.len() != context.len() && language_decision::context_has_han_tail(trimmed) {
        trimmed
    } else {
        context
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DecodeContextDiagnostics {
    source: &'static str,
    snapshot_chars: usize,
    immediate_chars: usize,
    recent_clause_chars: usize,
    model_suffix_chars: usize,
    character_backoff_chars: usize,
    topic_feature_count: usize,
    content_epoch_current: bool,
}

fn decode_context_diagnostics(
    payload: &DecodeRequestPayload,
    context_session: Option<&ContextSessionView>,
    immediate_context: &str,
    context_features: &ContextFeaturesV2,
) -> DecodeContextDiagnostics {
    let content_epoch_current =
        context_session.is_some_and(|session| session.content_epoch == payload.context_epoch);
    let source = match context_session {
        Some(session) if session.source == ContextSnapshotSource::SensitiveBaseOnly => {
            "sensitive-base-only"
        }
        Some(_) if content_epoch_current => "snapshot-current",
        Some(_) if payload.left_context.is_empty() => "snapshot-stale-empty",
        Some(_) => "legacy-fallback-stale-snapshot",
        None if payload.left_context.is_empty() => "none",
        None => "legacy-suffix",
    };
    let immediate_chars = immediate_context.chars().count();
    DecodeContextDiagnostics {
        source,
        snapshot_chars: context_session.map_or(0, |session| session.recent_text.chars().count()),
        immediate_chars,
        recent_clause_chars: context_features.recent_clause_chars(),
        model_suffix_chars: immediate_chars.min(8),
        character_backoff_chars: immediate_chars.min(2),
        topic_feature_count: context_session.map_or(0, |session| session.topic_sketch.len()),
        content_epoch_current,
    }
}

fn select_recurrent_context_candidate(
    candidates: &[Candidate],
    document_context: &str,
) -> Option<u64> {
    let base = candidates.first()?;
    let base_distance = surface_recency_distance(document_context, &base.term);
    let full_surface = candidates
        .iter()
        .enumerate()
        .skip(1)
        .filter_map(|(index, candidate)| {
            surface_recency_distance(document_context, &candidate.term)
                .map(|distance| (index, candidate.stable_id, distance))
        })
        .min_by_key(|(index, _, distance)| (*distance, *index));
    if let Some((_, selected_id, selected_distance)) = full_surface {
        return (!base_distance.is_some_and(|distance| distance <= selected_distance))
            .then_some(selected_id);
    }

    // Productive `A着A着` recall creates several homophonic verb heads. Reusing the same head
    // character from the recent document is strong local cohesion (for example a preceding
    // compound ending in A), while the complete repeated surface naturally has not appeared yet.
    // Keep this fallback restricted to the structural frame so ordinary single-character
    // recency cannot reorder unrelated sentence candidates.
    let base_head = decoded_candidate_has_repeated_progressive_frame(base)
        .then(|| base.terms.first())
        .flatten()?;
    let base_head_distance = single_character_recency_distance(document_context, base_head);
    let (_, selected_id, selected_distance) = candidates
        .iter()
        .enumerate()
        .skip(1)
        .filter(|(_, candidate)| decoded_candidate_has_repeated_progressive_frame(candidate))
        .filter_map(|(index, candidate)| {
            let head = candidate.terms.first()?;
            single_character_recency_distance(document_context, head)
                .map(|distance| (index, candidate.stable_id, distance))
        })
        .min_by_key(|(index, _, distance)| (*distance, *index))?;
    (!base_head_distance.is_some_and(|distance| distance <= selected_distance))
        .then_some(selected_id)
}

fn single_character_recency_distance(context: &str, candidate: &str) -> Option<usize> {
    let mut characters = candidate.chars();
    let wanted = characters.next()?;
    if characters.next().is_some() || wanted.is_control() {
        return None;
    }
    context
        .chars()
        .rev()
        .position(|character| character == wanted)
}

fn process_decode_request(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    lexicon: &Lexicon,
    abbreviation_lexicon: Option<&Lexicon>,
    decoder: &mut IncrementalDecoder,
    models: DecodeModels<'_>,
) -> Result<Frame, Box<dyn Error>> {
    if frame.header.context_id == 0 || frame.header.generation == 0 {
        return Err("decode frame has a zero context or composition generation".into());
    }
    let started = Instant::now();
    let payload = DecodeRequestPayload::decode(&frame.payload)?;
    let immediate_context = decode_immediate_context(&payload, models.context_session);
    let sensitive_base_only = models
        .context_session
        .is_some_and(|session| session.source == ContextSnapshotSource::SensitiveBaseOnly);
    // One accidentally repeated key (docs/132): the whole decode runs on the repaired input, so it
    // is ranked like clean typing, and the consumed bytes are mapped back to what was typed.
    let rewriting = !REPEATED_KEY_OFF.load(std::sync::atomic::Ordering::Relaxed)
        && payload.right_context.is_empty()
        && (sensitive_base_only
            || !ime_preferences_windows::active()
            || configured_phrase_candidates(
                &payload.raw_pinyin,
                usize::from(payload.max_candidates),
                &ime_preferences_windows::current(),
            )
            .is_empty());
    let decode = |raw: Option<&str>, decoder: &mut IncrementalDecoder| {
        let view_payload = raw.map(|raw| DecodeRequestPayload {
            raw_pinyin: raw.to_owned(),
            ..payload.clone()
        });
        decode_view(
            frame,
            nonce,
            protocol_minor,
            view_payload.as_ref().unwrap_or(&payload),
            lexicon,
            abbreviation_lexicon,
            decoder,
            models,
        )
    };
    let rewrite = rewriting
        .then(|| repeated_key::rewrite(lexicon, &payload.raw_pinyin))
        .flatten();
    let mut view = match rewrite.as_ref() {
        Some(rewrite) => {
            // Within the lexicon's own repair length the typed input is decoded too: the
            // comparison column keeps what the reranking chain made of it (the lexicon's repair),
            // and only the primary list comes from the repaired input.
            let literal = (payload.raw_pinyin.len()
                <= ime_lexicon::MAX_SYNCHRONOUS_TOLERANT_INPUT_BYTES)
                .then(|| decode(None, decoder))
                .transpose()?;
            let mut view = decode(Some(&rewrite.corrected), decoder)?;
            if repeated_key::has_complete_candidate(&view.response, rewrite.corrected.len()) {
                rewrite.map_back(lexicon, &mut view.response);
                if let Some(literal) = literal.as_ref().filter(|literal| {
                    repeated_key::has_complete_candidate(
                        &literal.response,
                        payload.raw_pinyin.len(),
                    )
                }) {
                    view.response.rerank_preview = literal
                        .response
                        .rerank_preview
                        .clone()
                        .map(|preview| repeated_key::rank_in(preview, &view.response.candidates));
                }
                println!(
                    "repeated_key_rewrite request_id={}",
                    frame.header.request_id
                );
                view
            } else {
                match literal {
                    Some(literal) => literal,
                    None => decode(None, decoder)?,
                }
            }
        }
        None => {
            let mut literal = decode(None, decoder)?;
            // Both repairs below rewrite what was typed: the user's 错拼纠正 setting turns them off
            // with the lexicon's own tolerance (docs/155 review).
            let repairing = rewriting && typo_correction_enabled();
            // One mistyped key (rule T, docs/132): the chosen repair is decoded like clean typing.
            let typo = (repairing && !TYPO_REPAIR_OFF.load(std::sync::atomic::Ordering::Relaxed))
                .then(|| {
                    typo_repair_view(
                        &payload,
                        &format!("{immediate_context}{}", payload.converted_prefix),
                        lexicon,
                        decoder,
                        &literal,
                        |raw, decoder| decode(Some(raw), decoder),
                    )
                })
                .transpose()?
                .flatten();
            if let Some(view) = typo {
                println!("typo_repair_rewrite request_id={}", frame.header.request_id);
                literal = view;
            } else if repairing
                && !TYPO_REPAIR_OFF.load(std::sync::atomic::Ordering::Relaxed)
                && !SOFT_TYPO_REPAIR_OFF.load(std::sync::atomic::Ordering::Relaxed)
                // A literal first the user chose before (by picking it back over a repair) is
                // what they type; it is not repaired again.
                && !literal.response.candidates.first().is_some_and(|first| {
                    models.personalization.is_some_and(|personalization| {
                        user_chose(
                            &personalization.snapshot(),
                            first.stable_id,
                            current_learning_time_bucket(),
                        )
                    })
                })
                && let Some(soft) = soft_typo_repair_view(
                    &payload,
                    &format!("{immediate_context}{}", payload.converted_prefix),
                    lexicon,
                    decoder,
                    &literal,
                    |raw, decoder| decode(Some(raw), decoder),
                )?
            {
                println!("soft_typo_rewrite request_id={}", frame.header.request_id);
                literal = soft;
            }
            let vowel = (rewriting && VOWEL_REWRITE.load(std::sync::atomic::Ordering::Relaxed))
                .then(|| {
                    literal
                        .first_reading
                        .as_ref()
                        .filter(|_| literal.response.correction == DecodeCorrectionKind::None)
                        .and_then(|first| repeated_key::vowel_rewrite(&payload.raw_pinyin, first))
                })
                .flatten();
            match vowel {
                Some(rewrite) => {
                    let mut view = decode(Some(&rewrite.corrected), decoder)?;
                    let kept = repeated_key::has_complete_candidate(
                        &view.response,
                        rewrite.corrected.len(),
                    ) && view.response.correction == DecodeCorrectionKind::None
                        && view
                            .first_reading
                            .as_ref()
                            .is_some_and(|first| rewrite.joins_a_word(first));
                    if kept {
                        if let (Some(model), Some(before), Some(after)) = (
                            PRIMARY_LANGUAGE.get(),
                            literal.first_reading.as_ref(),
                            view.first_reading.as_ref(),
                        ) {
                            // Test endpoints only (the switch): the trace carries the input.
                            let context = format!("{immediate_context}{}", payload.converted_prefix);
                            let mut cache = std::collections::HashMap::new();
                            let literal_score = model.score_after(&context, &before.text, &mut cache);
                            let rewrite_score = model.score_after(&context, &after.text, &mut cache);
                            println!(
                                "trace=repeated_vowel {}",
                                serde_json::json!({
                                    "raw": payload.raw_pinyin,
                                    "context": immediate_context,
                                    "literal": before.text,
                                    "rewrite": after.text,
                                    "literal_lp": literal_score.log_probability,
                                    "rewrite_lp": rewrite_score.log_probability,
                                    "unknown": literal_score.unknown_characters
                                        || rewrite_score.unknown_characters,
                                })
                            );
                        }
                        rewrite.map_back(lexicon, &mut view.response);
                        view.response.rerank_preview = literal
                            .response
                            .rerank_preview
                            .clone()
                            .map(|preview| repeated_key::rank_in(preview, &view.response.candidates));
                        println!(
                            "repeated_vowel_rewrite request_id={}",
                            frame.header.request_id
                        );
                        view
                    } else {
                        literal
                    }
                }
                None => literal,
            }
        }
    };
    if let (Some(observed), Some(personalization)) = (view.observed.take(), models.personalization)
    {
        personalization.observe_decode(observed);
    }
    if TYPO_TRACE.load(std::sync::atomic::Ordering::Relaxed)
        && rewriting
        && rewrite.is_none()
        && typo_repair::broken(lexicon, &payload.raw_pinyin)
    {
        // Test endpoints only (the switch): the trace carries the input.
        trace_typo_repairs(
            &payload,
            &format!("{immediate_context}{}", payload.converted_prefix),
            lexicon,
            decoder,
            &view.response,
            |raw, decoder| decode(Some(raw), decoder),
        )?;
    }
    let mut response = view.response;
    response.elapsed_us = elapsed_us(started);
    if std::env::var_os("CNIME_TRACE_DECODE").as_deref() == Some(std::ffi::OsStr::new("1")) {
        println!(
            "trace=decode request_id={} context_id={} generation={} input_bytes={} context_chars={} prefix_chars={} candidates={} status={:?} elapsed_us={}",
            frame.header.request_id,
            frame.header.context_id,
            frame.header.generation,
            payload.raw_pinyin.len(),
            immediate_context.chars().count(),
            payload.converted_prefix.chars().count(),
            response.candidates.len(),
            response.status,
            response.elapsed_us,
        );
    }
    Frame::new_with_minor(
        protocol_minor,
        MessageKind::DecodeResponse,
        response.encode_for_minor(protocol_minor)?,
        nonce,
        frame.header.request_id,
        frame.header.context_id,
        frame.header.generation,
    )
    .map_err(Into::into)
}

/// Rule T (docs/132): the decode of the chosen repair of one mistyped key, mapped back to the
/// typed input, or `None` to keep the typed input's own decode. It applies when the typed input
/// is broken (`typo_repair::broken`) and its own decode has no complete row or only the lexicon's
/// own repair. Each repair is read by the lexicon alone (`typo_repair::FEATURE_PATHS`,
/// `FEATURE_BEAM`) and scored by the character model after the context less its edit cost; the
/// best is decoded in full, and so is the second when it is within `SECOND_DECODE_GAP`, the two
/// then compared on their own first complete rows.
fn typo_repair_view(
    payload: &DecodeRequestPayload,
    context: &str,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &DecodeView,
    mut decode: impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
) -> Result<Option<DecodeView>, Box<dyn Error>> {
    let raw = payload.raw_pinyin.as_str();
    let literal_complete = repeated_key::has_complete_candidate(&literal.response, raw.len());
    if (literal_complete
        && literal.response.correction == DecodeCorrectionKind::None
        && !literal.is_mixed_abbreviation)
        || !typo_repair::broken(lexicon, raw)
    {
        return Ok(None);
    }
    let Some(model) = PRIMARY_LANGUAGE.get() else {
        return Ok(None);
    };
    let repairs = typo_repair::repairs(lexicon, raw);
    if repairs.is_empty() {
        return Ok(None);
    }
    let mut cache = std::collections::HashMap::new();
    let mut language = |text: &str| model.score_after(context, text, &mut cache).log_probability;
    let mut scored = repairs
        .iter()
        .filter_map(|repair| {
            let best = lexicon
                .decode_bounded(
                    &repair.corrected,
                    1,
                    typo_repair::FEATURE_BEAM,
                    typo_repair::FEATURE_PATHS,
                )
                .ok()?
                .into_iter()
                .next()?;
            Some((typo_repair::score(language(&best.text), repair.edit), repair))
        })
        .collect::<Vec<_>>();
    // Highest first; equal scores keep the repairs' own order (cheapest edit first).
    scored.sort_by(|left, right| right.0.total_cmp(&left.0));
    let mut best: Option<(f64, &typo_repair::Repair, DecodeView)> = None;
    let leader = scored.first().map(|(score, _)| *score);
    for (score, repair) in scored.into_iter().take(2) {
        if leader.is_some_and(|leader| leader - score >= typo_repair::SECOND_DECODE_GAP) {
            break;
        }
        let view = decode(&repair.corrected, decoder)?;
        let Some(text) = view
            .response
            .candidates
            .iter()
            .find(|candidate| usize::from(candidate.consumed_input_bytes) == repair.corrected.len())
            .map(|candidate| candidate.text.clone())
        else {
            continue;
        };
        let full = typo_repair::score(language(&text), repair.edit);
        if best.as_ref().is_none_or(|(kept, _, _)| full > *kept) {
            best = Some((full, repair, view));
        }
    }
    let Some((rep_score, repair, mut view)) = best else {
        return Ok(None);
    };
    if literal.is_mixed_abbreviation {
        let Some(lit_text) = literal.response.candidates.iter().find_map(|c| {
            (usize::from(c.consumed_input_bytes) == raw.len()).then(|| c.text.clone())
        }) else {
            return Ok(None);
        };
        let Some(rep_text) = view.response.candidates.iter().find_map(|c| {
            (usize::from(c.consumed_input_bytes) == repair.corrected.len()).then(|| c.text.clone())
        }) else {
            return Ok(None);
        };
        if rep_text == lit_text {
            return Ok(None);
        }
        // Either reading outside the model's characters leaves nothing to compare.
        let mut unknown_cache = std::collections::HashMap::new();
        if [&lit_text, &rep_text]
            .iter()
            .any(|text| model.score_after(context, text, &mut unknown_cache).unknown_characters)
        {
            return Ok(None);
        }
        const MIXED_VS_TYPO_INIT_PENALTY: f64 = 7.5;
        let lit_score =
            language(&lit_text) - MIXED_VS_TYPO_INIT_PENALTY * (literal.mixed_abbr_tokens as f64);
        let trailing_extra_on_single_init = matches!(repair.edit, typo_repair::Edit::Extra)
            && repair.position + 1 == raw.len()
            && literal.mixed_abbr_tokens == 1;
        let margin = if trailing_extra_on_single_init { 3.0 } else { 0.0 };
        if rep_score < lit_score + margin {
            return Ok(None);
        }
    }
    if !repair.map_back(lexicon, raw.len(), &mut view.response) {
        return Ok(None);
    }
    if literal_complete {
        // The comparison column keeps what the reranking chain made of the typed input (the
        // lexicon's own repair), as for one repeated key.
        view.response.rerank_preview = literal
            .response
            .rerank_preview
            .clone()
            .map(|preview| repeated_key::rank_in(preview, &view.response.candidates));
    }
    Ok(Some(view))
}

const SOFT_TYPO_MIN_INPUT_BYTES: usize = 6;
const SOFT_TYPO_MAX_INPUT_BYTES: usize = 24;
const SOFT_TYPO_MAX_PER_CHAR_LP: f64 = -3.6;
const SOFT_TYPO_PREFILTER_MARGIN: f64 = 1.5;
const SOFT_TYPO_PROMOTE_MARGIN: f64 = 3.0;
const SOFT_TYPO_EMPTY_SHORT_PROMOTE_MARGIN: f64 = 6.5;
/// Repairs given a full lexicon decode per keystroke, cheapest edits first, and the time they may
/// take together: each costs about a millisecond and the input already split (docs/155 review).
const SOFT_TYPO_MAX_REPAIRS: usize = 24;
const SOFT_TYPO_PREFILTER_BUDGET: Duration = Duration::from_millis(8);

/// Soft-gated single-key repair for "accidental-valid-syllable" typos whose literal decode is
/// complete and uncorrected, yet highly fragmented and implausible (`henbangxixie -> 很棒谢谢`).
///
/// Only finished `Decoded` input is repaired (not a completion still being typed), never a first
/// the user's own learning put there or one the character model cannot score, and only within
/// the single-syllable fragments: a word the reading already has is not an accidental split.
fn soft_typo_repair_view(
    payload: &DecodeRequestPayload,
    context: &str,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &DecodeView,
    mut decode: impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
) -> Result<Option<DecodeView>, Box<dyn Error>> {
    let raw = payload.raw_pinyin.as_str();
    if !(SOFT_TYPO_MIN_INPUT_BYTES..=SOFT_TYPO_MAX_INPUT_BYTES).contains(&raw.len())
        || !raw.bytes().all(|byte| byte.is_ascii_lowercase())
        || literal.is_mixed_abbreviation
        || literal.response.correction != DecodeCorrectionKind::None
        || literal.response.resolution != DecodeResolutionKind::Decoded
        || !repeated_key::has_complete_candidate(&literal.response, raw.len())
        || literal.observed.as_ref().is_some_and(|observed| {
            observed.personalization_changed_top1
                || observed.exact_context_promoted
                || observed.surface_recency_promoted
        })
    {
        return Ok(None);
    }
    let Some(first_reading) = literal.first_reading.as_ref() else {
        return Ok(None);
    };
    let extra_classifier = |num: &str, clf: &str| {
        QUANTITY_SYNTAX
            .get()
            .is_some_and(|syntax| syntax.is_quantity_classifier(num, clf))
    };
    let (total_syls, lit_single_terms, win_first, win_last) = typo_repair::soft_typo_window(
        raw,
        &first_reading.text,
        &first_reading.term_pinyin,
        extra_classifier,
    );
    if total_syls < 3 || lit_single_terms < 2 {
        return Ok(None);
    }
    let Some(model) = PRIMARY_LANGUAGE.get() else {
        return Ok(None);
    };
    let mut cache = std::collections::HashMap::new();
    let lit_score = model.score_after(context, &first_reading.text, &mut cache);
    let lit_chars = first_reading.text.chars().count().max(1) as f64;
    // A literal the model cannot score is not implausible for it (character_language.rs).
    if lit_score.unknown_characters
        || lit_score.log_probability / lit_chars > SOFT_TYPO_MAX_PER_CHAR_LP
    {
        return Ok(None);
    }
    let (_, fragments) = typo_repair::soft_typo_fragments(
        raw,
        &first_reading.text,
        &first_reading.term_pinyin,
        extra_classifier,
    );
    let mut repairs = typo_repair::repairs_in_range(lexicon, raw, win_first, win_last);
    repairs.retain(|repair| typo_repair::touches_only_fragments(repair, &fragments));
    repairs.sort_by_key(|repair| (repair.edit.cost(), repair.position));
    repairs.truncate(SOFT_TYPO_MAX_REPAIRS);
    if repairs.is_empty() {
        return Ok(None);
    }
    let prefilter_started = Instant::now();
    let mut best_prefilter: Option<(f64, &typo_repair::Repair)> = None;
    for repair in &repairs {
        if prefilter_started.elapsed() > SOFT_TYPO_PREFILTER_BUDGET {
            break;
        }
        let Ok(mut results) = lexicon.decode_bounded(
            &repair.corrected,
            1,
            typo_repair::FEATURE_BEAM,
            typo_repair::FEATURE_PATHS,
        ) else {
            continue;
        };
        let Some(best) = (!results.is_empty()).then(|| results.swap_remove(0)) else {
            continue;
        };
        let (_, rep_single_terms, _, _) = typo_repair::soft_typo_window(
            &repair.corrected,
            &best.text,
            &best.term_pinyin,
            extra_classifier,
        );
        if rep_single_terms >= lit_single_terms {
            continue;
        }
        let s = model.score_after(context, &best.text, &mut cache);
        if s.unknown_characters {
            continue;
        }
        let adj = typo_repair::score(s.log_probability, repair.edit);
        if adj - lit_score.log_probability >= SOFT_TYPO_PREFILTER_MARGIN
            && best_prefilter.is_none_or(|(kept, _)| adj > kept)
        {
            best_prefilter = Some((adj, repair));
        }
    }
    let Some((_, repair)) = best_prefilter else {
        return Ok(None);
    };
    let mut rep_view = decode(&repair.corrected, decoder)?;
    let Some(rep_first) = rep_view.first_reading.as_ref() else {
        return Ok(None);
    };
    if rep_first.text == first_reading.text
        || !repeated_key::has_complete_candidate(&rep_view.response, repair.corrected.len())
    {
        return Ok(None);
    }
    let (_, rep_single_full, _, _) = typo_repair::soft_typo_window(
        &repair.corrected,
        &rep_first.text,
        &rep_first.term_pinyin,
        extra_classifier,
    );
    let rep_chars = rep_first.text.chars().count();
    let short_empty_ctx = context.trim().is_empty() && lit_chars <= 4.0;
    let required_margin = if short_empty_ctx {
        if rep_chars == 3 && rep_single_full > 0 {
            return Ok(None);
        }
        SOFT_TYPO_EMPTY_SHORT_PROMOTE_MARGIN
    } else {
        SOFT_TYPO_PROMOTE_MARGIN
    };
    if rep_single_full >= lit_single_terms {
        return Ok(None);
    }
    let full_score = model.score_after(context, &rep_first.text, &mut cache);
    if full_score.unknown_characters
        || typo_repair::score(full_score.log_probability, repair.edit) - lit_score.log_probability
            < required_margin
    {
        return Ok(None);
    }
    if !repair.map_back(lexicon, raw.len(), &mut rep_view.response) {
        return Ok(None);
    }
    if let Some(lit_top) = literal
        .response
        .candidates
        .first()
        .filter(|c| usize::from(c.consumed_input_bytes) == raw.len())
    {
        typo_repair::preserve_literal_second_row(
            &mut rep_view.response,
            lit_top,
            usize::from(payload.max_candidates),
            candidate_page_size(),
        );
    }
    observe_shown_rows(&mut rep_view, literal);
    rep_view.response.rerank_preview = literal
        .response
        .rerank_preview
        .clone()
        .map(|preview| repeated_key::rank_in(preview, &rep_view.response.candidates));
    Ok(Some(rep_view))
}

/// Makes a repaired view's observed decode describe the rows actually shown after the literal
/// first was put back second: that row (from the literal decode) joins the observed candidates
/// and the recall ledger, read as typed, and every row carries the rank it is shown at. Choosing
/// the literal then teaches like choosing any row, instead of leaving the repair unteachable
/// (docs/155 review).
fn observe_shown_rows(repaired: &mut DecodeView, literal: &DecodeView) {
    let (Some(observed), Some(literal_observed)) =
        (repaired.observed.as_mut(), literal.observed.as_ref())
    else {
        return;
    };
    let complete = observed.raw_pinyin.len();
    let literal_complete = literal_observed.raw_pinyin.len();
    let mut shown = Vec::with_capacity(repaired.response.candidates.len());
    for (index, row) in repaired.response.candidates.iter().enumerate() {
        if let Some(existing) = observed
            .candidates
            .iter()
            .find(|candidate| candidate.stable_id == row.stable_id)
        {
            let mut kept = existing.clone();
            kept.shown_rank = index + 1;
            shown.push(kept);
        } else if let Some(adopted) = literal_observed.candidates.iter().find(|candidate| {
            candidate.stable_id == row.stable_id
                && candidate.consumed_input_bytes == literal_complete
        }) {
            let mut adopted = adopted.clone();
            adopted.consumed_input_bytes = complete;
            adopted.shown_rank = index + 1;
            if let Some(path) = literal_observed.recall_ledger.selected(row.stable_id) {
                observed.recall_ledger.adopt(path, complete);
            }
            shown.push(adopted);
        }
    }
    observed.candidates = shown;
}

/// Rule T (docs/132), test endpoints only: every repair of a broken input with the features a
/// choice could use (the lexicon's own best reading of it and the character model's score of
/// that reading after the context) and the first complete row of its full decode.
fn trace_typo_repairs(
    payload: &DecodeRequestPayload,
    context: &str,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &DecodeResponsePayload,
    mut decode: impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let first_complete = |response: &DecodeResponsePayload, bytes: usize| {
        response
            .candidates
            .iter()
            .find(|candidate| usize::from(candidate.consumed_input_bytes) == bytes)
            .map(|candidate| candidate.text.clone())
    };
    let started = Instant::now();
    let repairs = typo_repair::repairs(lexicon, &payload.raw_pinyin);
    let generated_us = elapsed_us(started);
    let mut cache = std::collections::HashMap::new();
    let mut rows = Vec::new();
    let mut feature_us = 0_u64;
    let mut decode_us = 0_u64;
    for repair in &repairs {
        let feature_started = Instant::now();
        let best = lexicon.decode(&repair.corrected, 1, 8).ok().and_then(|mut results| {
            (!results.is_empty()).then(|| results.swap_remove(0))
        });
        let language = |text: &str, cache: &mut std::collections::HashMap<u64, f64>| {
            PRIMARY_LANGUAGE
                .get()
                .map(|model| model.score_after(context, text, cache))
        };
        let best_language = best.as_ref().and_then(|best| language(&best.text, &mut cache));
        feature_us += elapsed_us(feature_started);
        let decode_started = Instant::now();
        let view = decode(&repair.corrected, decoder)?;
        decode_us += elapsed_us(decode_started);
        let product = first_complete(&view.response, repair.corrected.len());
        let product_language = product
            .as_ref()
            .and_then(|text| language(text, &mut cache));
        // Cheaper feature decodes (segmentations, beam), each timed on its own.
        let variants = [(8_usize, 8_usize), (8, 4), (4, 4), (2, 4), (1, 4)]
            .iter()
            .map(|&(paths, beam)| {
                let variant_started = Instant::now();
                let best = lexicon
                    .decode_bounded(&repair.corrected, 1, beam, paths)
                    .ok()
                    .and_then(|mut results| (!results.is_empty()).then(|| results.swap_remove(0)));
                let score = best.as_ref().and_then(|best| language(&best.text, &mut cache));
                serde_json::json!({
                    "paths": paths,
                    "beam": beam,
                    "text": best.as_ref().map(|best| best.text.clone()),
                    "lp": score.as_ref().map(|score| score.log_probability),
                    "us": elapsed_us(variant_started),
                })
            })
            .collect::<Vec<_>>();
        rows.push(serde_json::json!({
            "variants": variants,
            "corrected": repair.corrected,
            "edit": repair.edit.name(),
            "position": repair.position,
            "cost": repair.edit.cost(),
            "lex_text": best.as_ref().map(|best| best.text.clone()),
            "lex_score": best.as_ref().map(|best| best.score),
            "lex_covered": best.as_ref().map(|best| best.lexical_coverage.covered_syllables),
            "lex_total": best.as_ref().map(|best| best.lexical_coverage.total_syllables),
            "lex_lp": best_language.as_ref().map(|score| score.log_probability),
            "lex_unknown": best_language.as_ref().map(|score| score.unknown_characters),
            "product": product,
            "product_lp": product_language.as_ref().map(|score| score.log_probability),
            "product_correction": format!("{:?}", view.response.correction),
            "product_us": view.response.elapsed_us,
        }));
    }
    println!(
        "trace=typo_repair {}",
        serde_json::json!({
            "raw": payload.raw_pinyin,
            "context": context,
            "stop": lexicon.exact_prefix_bytes(&payload.raw_pinyin),
            "literal": first_complete(literal, payload.raw_pinyin.len()),
            "literal_correction": format!("{:?}", literal.correction),
            "repairs": rows,
            "generated_us": generated_us,
            "feature_us": feature_us,
            "decode_us": decode_us,
        })
    );
    Ok(())
}

/// One decode of one reading of the composition: the response and the learning observation that
/// goes with it, which the caller records only for the decode it keeps.
struct DecodeView {
    response: DecodeResponsePayload,
    observed: Option<ObservedDecode>,
    /// The first complete candidate's reading, for the repeated-vowel rule (docs/132).
    first_reading: Option<repeated_key::Reading>,
    is_mixed_abbreviation: bool,
    mixed_abbr_tokens: usize,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn decode_view(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    payload: &DecodeRequestPayload,
    lexicon: &Lexicon,
    abbreviation_lexicon: Option<&Lexicon>,
    decoder: &mut IncrementalDecoder,
    models: DecodeModels<'_>,
) -> Result<DecodeView, Box<dyn Error>> {
    let DecodeModels {
        engine_generation_id,
        correction_ranker,
        composition_ranker,
        exact_context_ranker,
        exact_context_index,
        end_boundary_index,
        nextword_runtime,
        personalization,
        context_session,
    } = models;
    let started = Instant::now();
    let mut observed = None;
    let mut first_reading = None;
    let mut is_mixed_abbreviation = false;
    let mut mixed_abbr_tokens = 0_usize;
    let sensitive_base_only = context_session
        .is_some_and(|session| session.source == ContextSnapshotSource::SensitiveBaseOnly);
    // The wire suffix can be empty when the current application transiently rejects a TSF range
    // read. Reuse the bounded in-memory suffix only when it was captured in this exact context
    // epoch; older retained text remains available as weak input inertia, never as a strong
    // grammatical continuation across a focus/window transition.
    let immediate_context = decode_immediate_context(payload, context_session);
    // One version of the user's learning for the whole decode.
    let user_data = personalization.map(|personalization| {
        personalization.decode_snapshot(
            nonce,
            frame.header.context_id,
            frame.header.generation,
            &payload.raw_pinyin,
            immediate_context,
        )
    });
    let context_features = ContextFeaturesV2::extract(immediate_context);
    let context_diagnostics = decode_context_diagnostics(
        &payload,
        context_session,
        immediate_context,
        &context_features,
    );
    let custom_candidates = if !sensitive_base_only && ime_preferences_windows::active() {
        configured_phrase_candidates(
            &payload.raw_pinyin,
            usize::from(payload.max_candidates),
            &ime_preferences_windows::current(),
        )
    } else {
        Vec::new()
    };
    let response = if payload
        .expected_engine_generation_id
        .is_some_and(|expected| expected != engine_generation_id)
    {
        DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::GenerationUnavailable,
            resolution: DecodeResolutionKind::None,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: payload.context_epoch,
            elapsed_us: elapsed_us(started),
            engine_generation_id,
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 0,
            candidates: Vec::new(),
        }
    } else if !custom_candidates.is_empty() {
        DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Exact,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: payload.context_epoch,
            elapsed_us: elapsed_us(started),
            engine_generation_id,
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: payload.raw_pinyin.len() as u16,
            candidates: custom_candidates,
        }
    } else {
        let resolution_started = Instant::now();
        let product_limit = usize::from(payload.max_candidates);
        let mut resolution = decoder.resolve_with_policy(
            lexicon,
            &payload.raw_pinyin,
            product_limit,
            DEFAULT_BEAM_WIDTH,
            runtime_tolerance_policy(),
        )?;
        if resolution.is_none()
            && let Some(abbreviation_lexicon) = abbreviation_lexicon
            && let Some(mut abbreviation) =
                resolve_abbreviation(abbreviation_lexicon, &payload.raw_pinyin)?
        {
            // Rule S′ (docs/132): after a Han context the character model orders the entries.
            if !sensitive_base_only
                && !ABBREVIATION_ORDER_OFF.load(std::sync::atomic::Ordering::Relaxed)
                && abbreviation.consumed_input_bytes == payload.raw_pinyin.len()
                && let Some(model) = PRIMARY_LANGUAGE.get()
            {
                let context = format!("{immediate_context}{}", payload.converted_prefix);
                if language_decision::context_has_han_tail(&context) {
                    let mut cache = std::collections::HashMap::new();
                    let language = abbreviation
                        .candidates
                        .iter()
                        .map(|candidate| {
                            model
                                .score_after(&context, &candidate.term, &mut cache)
                                .log_probability
                        })
                        .collect::<Vec<_>>();
                    abbreviation_order::order(&mut abbreviation.candidates, &language);
                }
            }
            resolution = Some(abbreviation);
        }
        let mut mixed_request = mixed_english::MixedEnglishRequest::new(lexicon);
        let mut mixed_prefix_candidates: Vec<(Candidate, usize)> = Vec::new();
        let mut saved_partial_candidates: Vec<(Candidate, usize)> = Vec::new();
        // The tolerant reading kept beside accepted mixed rows, with its own correction.
        let mut mixed_corrected_row: Option<(u64, CandidateCorrectionPath)> = None;
        if !mixed_abbreviation::MIXED_ABBREVIATION_OFF
            .load(std::sync::atomic::Ordering::Relaxed)
            && !mixed_english::is_english_word(&payload.raw_pinyin)
        {
            let mixed_context = format!("{immediate_context}{}", payload.converted_prefix);
            let incomplete_or_missing = resolution.is_none()
                || resolution.as_ref().is_some_and(|r| {
                    r.consumed_input_bytes < payload.raw_pinyin.len() && r.correction_count == 0
                });
            let has_complete_mixed_english = if incomplete_or_missing
                && !sensitive_base_only
                && payload.raw_pinyin.len() >= 8
            {
                let mut probe = Vec::new();
                let merge = mixed_request.merge(
                    &payload.raw_pinyin,
                    immediate_context,
                    product_limit,
                    &mut probe,
                )?;
                merge.inserted > 0
                    && probe
                        .iter()
                        .any(|c| c.consumed_input_bytes == payload.raw_pinyin.len())
            } else {
                false
            };
            let multi_correction = !sensitive_base_only
                && resolution.as_ref().is_some_and(|r| {
                    r.consumed_input_bytes == payload.raw_pinyin.len() && r.correction_count >= 2
                });
            if incomplete_or_missing
                && !has_complete_mixed_english
                && let Some(mut mixed) = mixed_abbreviation::resolve(
                    lexicon,
                    abbreviation_lexicon,
                    &payload.raw_pinyin,
                    &mixed_context,
                    PRIMARY_LANGUAGE.get(),
                    product_limit,
                )?
            {
                if let Some(prev) = resolution.as_ref()
                    && prev.consumed_input_bytes < payload.raw_pinyin.len()
                {
                    saved_partial_candidates.extend(
                        prev.candidates
                            .iter()
                            .take(4)
                            .cloned()
                            .map(|c| (c, prev.consumed_input_bytes)),
                    );
                }
                let has_partials =
                    !mixed.prefix_candidates.is_empty() || !saved_partial_candidates.is_empty();
                // Leave the first page room for the words the user can take one at a time.
                mixed.resolution.candidates.truncate(if has_partials {
                    3
                } else {
                    MAX_PRODUCT_WHOLE_CANDIDATES
                });
                is_mixed_abbreviation = true;
                mixed_abbr_tokens = mixed.abbr_tokens;
                mixed_prefix_candidates = mixed.prefix_candidates;
                resolution = Some(mixed.resolution);
            } else if multi_correction
                && let Some(mut mixed) = mixed_abbreviation::resolve(
                    lexicon,
                    abbreviation_lexicon,
                    &payload.raw_pinyin,
                    &mixed_context,
                    PRIMARY_LANGUAGE.get(),
                    product_limit,
                )?
                && let Some(prev) = resolution.as_ref()
                && let Some(tol_top) = prev.candidates.first()
                && let Some(mixed_top) = mixed.resolution.candidates.first()
            {
                const MIXED_VS_MULTICORR_INIT_COST: f64 = 0.8;
                const MULTICORR_EDIT_COST: f64 = 2.5;
                // Only a character model that can score both readings may overturn the
                // corrected one; a reading it cannot score is no evidence either way.
                let accept = PRIMARY_LANGUAGE.get().is_some_and(|model| {
                    let mut cache = std::collections::HashMap::new();
                    let s_mixed = model.score_after(&mixed_context, &mixed_top.term, &mut cache);
                    let s_tol = model.score_after(&mixed_context, &tol_top.term, &mut cache);
                    !s_mixed.unknown_characters
                        && !s_tol.unknown_characters
                        && s_mixed.log_probability
                            - MIXED_VS_MULTICORR_INIT_COST * (mixed.abbr_tokens as f64)
                            > s_tol.log_probability
                                - MULTICORR_EDIT_COST * (prev.correction_count as f64)
                });
                if accept {
                    let has_partials = !mixed.prefix_candidates.is_empty();
                    mixed.resolution.candidates.truncate(if has_partials {
                        3
                    } else {
                        MAX_PRODUCT_WHOLE_CANDIDATES - 1
                    });
                    if !mixed
                        .resolution
                        .candidates
                        .iter()
                        .any(|c| c.term == tol_top.term)
                    {
                        // The corrected reading stays last: on the mixed rows' scale, so a later
                        // sort by weight cannot lift it, and learned as the correction it is.
                        let floor = mixed
                            .resolution
                            .candidates
                            .iter()
                            .map(|c| c.weight)
                            .fold(f32::INFINITY, f32::min);
                        let mut corrected = tol_top.clone();
                        corrected.weight = if floor.is_finite() { floor - 1.0 } else { -1.0 };
                        corrected.score_kind = ime_lexicon::CandidateScoreKind::DecoderLogScore;
                        mixed_corrected_row = Some((
                            corrected.stable_id,
                            CandidateCorrectionPath {
                                kind: prev.correction.as_ref().map_or_else(
                                    || "none".to_owned(),
                                    |correction| {
                                        format!("{:?}", correction.kind).to_ascii_lowercase()
                                    },
                                ),
                                cost: prev.correction_cost,
                                count: prev.correction_count,
                            },
                        ));
                        mixed.resolution.candidates.push(corrected);
                    }
                    is_mixed_abbreviation = true;
                    mixed_abbr_tokens = mixed.abbr_tokens;
                    mixed_prefix_candidates = mixed.prefix_candidates;
                    resolution = Some(mixed.resolution);
                }
            }
        }
        let resolution_elapsed_us = elapsed_us(resolution_started);
        match resolution {
            Some(mut resolution) => {
                let mut tail_predictions = if sensitive_base_only {
                    Vec::new()
                } else {
                    decoder.compatible_tail_predictions().to_vec()
                };
                // Rule C (docs/132): a prediction may lengthen the last typed syllable or add new
                // ones, but it does not split a syllable the user typed in full (yue -> yu er).
                if !RESPLIT_PREDICTIONS.load(std::sync::atomic::Ordering::Relaxed) {
                    tail_predictions.retain(|candidate| {
                        !completion_policy::splits_a_typed_syllable(
                            &payload.raw_pinyin,
                            &candidate.pinyin,
                            |text| {
                                lexicon
                                    .segment(text, 8)
                                    .is_ok_and(|paths| paths.iter().any(|path| path.len() == 1))
                            },
                        )
                    });
                }
                let personal_term_ids = match user_data.as_ref() {
                    Some(user) if !sensitive_base_only => {
                        let mut own = merge_user_terms_into_resolution(user, &mut resolution)?;
                        let context = format!("{immediate_context}{}", payload.converted_prefix);
                        let mut cache = std::collections::HashMap::new();
                        splice_own_terms_into_resolution(
                            lexicon,
                            user,
                            &payload.raw_pinyin,
                            &mut resolution,
                            &mut own,
                            OWN_TERM_SPANS.load(std::sync::atomic::Ordering::Relaxed),
                            &mut |text| {
                                PRIMARY_LANGUAGE.get().map(|model| {
                                    model.score_after(&context, text, &mut cache).log_probability
                                        as f32
                                })
                            },
                        )?;
                        own
                    }
                    _ => HashSet::new(),
                };
                let is_abbreviation_resolution = is_mixed_abbreviation
                    || product_candidates::is_abbreviation_input(&payload.raw_pinyin, &resolution);
                // Widen only a genuinely ambiguous exact decode, reusing the bounded beam caches
                // already built by the normal resolver. This preserves the historical correction
                // and ranking cost while allowing a strong alternate segmentation below wire K.
                let exact_full_input_can_use_cached_compositions = resolution.kind
                    == CandidateResolutionKind::Exact
                    && resolution.correction_count == 0
                    && resolution.consumed_input_bytes == payload.raw_pinyin.len()
                    && resolution.candidates.first().is_some_and(|candidate| {
                        candidate.pinyin.split_ascii_whitespace().count() >= 2
                    });
                let exact_cached_recall_candidates = if exact_full_input_can_use_cached_compositions
                {
                    cached_recall_for_resolution(
                        decoder,
                        &payload.raw_pinyin,
                        &resolution,
                        ACTIVE_DECODER_RECALL_BUDGET,
                    )
                } else {
                    Vec::new()
                };
                let mut hidden_candidates = if !is_abbreviation_resolution
                    && resolution.kind == CandidateResolutionKind::Decoded
                    && resolution.correction_count == 0
                    && resolution.consumed_input_bytes == payload.raw_pinyin.len()
                    && decoder.has_cached_competing_segmentations()
                {
                    decoder
                        .cached_best_segmentation_candidates()
                        .into_iter()
                        .filter(|candidate| {
                            candidate_reading_matches_raw_pinyin(candidate, &payload.raw_pinyin)
                                && !resolution
                                    .candidates
                                    .iter()
                                    .any(|current| same_candidate_path(current, candidate))
                        })
                        .collect()
                } else if exact_full_input_can_use_cached_compositions {
                    exact_cached_recall_candidates
                        .iter()
                        .cloned()
                        .filter(|candidate| {
                            !resolution
                                .candidates
                                .iter()
                                .any(|current| same_candidate_path(current, candidate))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                resolution.candidates.append(&mut hidden_candidates);
                // Freeze the input to the primary list before any model/context reranking.
                // The independent copy below remains available for the comparison column.
                let baseline_resolution = resolution.clone();
                trace_candidate_stage("generated", &payload.raw_pinyin, &resolution.candidates);
                let decoder_top1 = resolution
                    .candidates
                    .first()
                    .map_or_else(String::new, |candidate| candidate.term.clone());
                let decoder_top1_stable_id = resolution
                    .candidates
                    .first()
                    .map(|candidate| candidate.stable_id);
                let mut recall_candidates = resolution.candidates.clone();
                for candidate in cached_recall_for_resolution(
                    decoder,
                    &payload.raw_pinyin,
                    &resolution,
                    ACTIVE_DECODER_RECALL_BUDGET,
                )
                .into_iter()
                {
                    if recall_candidates.len() == ACTIVE_DECODER_RECALL_BUDGET {
                        break;
                    }
                    if !recall_candidates
                        .iter()
                        .any(|current| same_candidate_path(current, &candidate))
                    {
                        recall_candidates.push(candidate);
                    }
                }
                recall_candidates.truncate(ACTIVE_DECODER_RECALL_BUDGET);
                let contextual_full_candidates = contextual_full_candidate_pool(
                    &recall_candidates,
                    &payload.raw_pinyin,
                    MAX_CONTEXTUAL_FULL_CANDIDATES,
                );
                let contextual_full_candidate_count = contextual_full_candidates.len();
                let head_boundary_scores = if sensitive_base_only {
                    Vec::new()
                } else {
                    composition_ranker.map_or_else(Vec::new, |ranker| {
                        rank_head_boundary_candidates(
                            ranker,
                            context_features.normalized_clause(),
                            &contextual_full_candidates,
                        )
                    })
                };
                let head_boundary_shadow_ranking = head_boundary_scores
                    .iter()
                    .map(|score| score.stable_id)
                    .collect::<Vec<_>>();
                let head_boundary_shadow_top1_stable_id =
                    head_boundary_shadow_ranking.first().copied().unwrap_or(0);
                let head_boundary_winner = (!sensitive_base_only
                    && resolution.kind == CandidateResolutionKind::Decoded
                    && resolution.correction_count == 0
                    && resolution.consumed_input_bytes == payload.raw_pinyin.len())
                .then(|| {
                    select_head_boundary_promotion(
                        &contextual_full_candidates,
                        &head_boundary_scores,
                        exact_context_index,
                        context_features.normalized_clause(),
                    )
                })
                .flatten();
                for candidate in &contextual_full_candidates {
                    if !resolution.candidates.iter().any(|current| {
                        current.stable_id == candidate.stable_id
                            || same_candidate_path(current, candidate)
                    }) {
                        resolution.candidates.push(candidate.clone());
                    }
                }
                let document_context = context_session
                    .map_or(payload.left_context.as_str(), |session| {
                        session.recent_text.as_str()
                    });
                let context_semantic_tokens = nextword_runtime.map_or_else(
                    || {
                        ContextFeaturesV2::extract(document_context)
                            .units()
                            .to_vec()
                    },
                    |runtime| runtime.tokenize_context(document_context),
                );
                let recurrent_context_winner = (!sensitive_base_only)
                    .then(|| {
                        select_recurrent_context_candidate(
                            &contextual_full_candidates,
                            document_context,
                        )
                    })
                    .flatten();
                let recall_correction = CandidateCorrectionPath {
                    kind: resolution.correction.as_ref().map_or_else(
                        || "none".to_owned(),
                        |correction| format!("{:?}", correction.kind).to_ascii_lowercase(),
                    ),
                    cost: resolution.correction_cost,
                    count: resolution.correction_count,
                };
                if !tail_predictions.is_empty() {
                    trace_candidate_stage("predicted", &payload.raw_pinyin, &tail_predictions);
                    recall_candidates.truncate(
                        ACTIVE_DECODER_RECALL_BUDGET.saturating_sub(tail_predictions.len()),
                    );
                    recall_candidates.extend(tail_predictions.iter().cloned());
                }
                let mut recall_ledger = CandidateRecallLedger::from_decoder_candidates(
                    &payload.raw_pinyin,
                    &recall_candidates,
                    resolution.consumed_input_bytes,
                    recall_correction,
                );
                if let Some((stable_id, correction)) = mixed_corrected_row.as_ref() {
                    recall_ledger.set_correction(*stable_id, correction);
                }
                let pairwise_recall_candidate_ids = resolution
                    .candidates
                    .iter()
                    .filter(|candidate| {
                        decoder.is_pairwise_alternate_candidate(candidate.stable_id)
                    })
                    .map(|candidate| candidate.stable_id)
                    .collect::<Vec<_>>();
                // Preserve every boundary path in the recall ledger, then give semantic/product
                // decoded ranking one canonical item per stable surface: the best score with the
                // strongest lexical representation that preserves the leading word anchor. This
                // prevents duplicate IDs and fragmented suffixes from hiding an intact exact word
                // without turning an unrelated resegmentation into the semantic candidate.
                let association_backed_candidate_ids =
                    if resolution.kind == CandidateResolutionKind::Decoded {
                        if let Some(ranker) = composition_ranker {
                            canonicalize_candidate_representations_by(
                                &mut resolution.candidates,
                                |candidate| {
                                    composition_score_components(ranker, candidate)
                                        .map(|components| components.word)
                                },
                            )
                        } else {
                            canonicalize_candidate_representations(&mut resolution.candidates)
                        }
                    } else {
                        Vec::new()
                    };
                let repeated_letter_fast_correction = resolution
                    .correction
                    .as_ref()
                    .is_some_and(is_repeated_letter_fast_correction);
                let semantic_winner = if recurrent_context_winner.is_some() {
                    recurrent_context_winner
                } else if head_boundary_winner.is_some() {
                    head_boundary_winner
                } else if repeated_letter_fast_correction {
                    decoder_top1_stable_id
                } else if is_abbreviation_resolution {
                    resolution
                        .candidates
                        .first()
                        .map(|candidate| candidate.stable_id)
                } else if sensitive_base_only {
                    None
                } else {
                    composition_ranker.and_then(|ranker| {
                        rerank_decoded_compositions_with_association_support(
                            ranker,
                            &mut resolution,
                            &association_backed_candidate_ids,
                            &pairwise_recall_candidate_ids,
                        )
                    })
                };
                let composition_promoted = recurrent_context_winner.is_none()
                    && head_boundary_winner.is_none()
                    && !repeated_letter_fast_correction
                    && semantic_winner.is_some();
                let exact_context_promoted = if recurrent_context_winner.is_none()
                    && head_boundary_winner.is_none()
                    && !sensitive_base_only
                    && let Some(ranker) = exact_context_ranker
                {
                    rerank_exact_context(
                        ranker,
                        composition_ranker,
                        exact_context_index,
                        immediate_context,
                        &payload.raw_pinyin,
                        &mut resolution,
                    )
                } else {
                    false
                };
                // Freeze the winner only after structural and guarded context reranking have had
                // their chance. Exact input therefore keeps the core Top-1 when no model qualifies,
                // while a qualified contextual winner cannot be replaced later by mixed score scales
                // in the product homepage tier.
                let protected_decoder_winner = recurrent_context_winner
                    .or(head_boundary_winner)
                    .or_else(|| {
                        if repeated_letter_fast_correction {
                            decoder_top1_stable_id
                        } else if is_abbreviation_resolution
                            || resolution.correction_count != 0
                            || resolution.consumed_input_bytes != payload.raw_pinyin.len()
                        {
                            None
                        } else if resolution.kind == CandidateResolutionKind::Exact {
                            resolution
                                .candidates
                                .first()
                                .map(|candidate| candidate.stable_id)
                        } else if resolution.kind == CandidateResolutionKind::Decoded {
                            decoder_top1_stable_id
                        } else {
                            None
                        }
                    });
                if !sensitive_base_only && let Some(ranker) = correction_ranker {
                    rerank_corrected_generation(
                        ranker,
                        immediate_context,
                        &payload.raw_pinyin,
                        &mut resolution,
                    );
                }
                let association_homepage_candidate_ids = if !sensitive_base_only
                    && resolution.kind == CandidateResolutionKind::Decoded
                    && resolution.correction_count == 0
                    && resolution.consumed_input_bytes == payload.raw_pinyin.len()
                {
                    composition_ranker.map_or_else(Vec::new, |ranker| {
                        association_supported_homepage_head_candidates(
                            ranker,
                            &resolution,
                            &payload.raw_pinyin,
                            protected_decoder_winner,
                        )
                    })
                } else {
                    Vec::new()
                };
                trace_candidate_stage("reranked", &payload.raw_pinyin, &resolution.candidates);
                let mut resolution_kind = match resolution.kind {
                    CandidateResolutionKind::Exact => DecodeResolutionKind::Exact,
                    CandidateResolutionKind::Decoded => DecodeResolutionKind::Decoded,
                    CandidateResolutionKind::Completion => DecodeResolutionKind::Completion,
                };
                let (correction, correction_start, correction_end, corrected_syllable) =
                    resolution.correction.as_ref().map_or(
                        (DecodeCorrectionKind::None, 0, 0, String::new()),
                        |correction| {
                            let kind = match correction.kind {
                                CorrectionKind::KeyboardNeighbor => {
                                    DecodeCorrectionKind::KeyboardNeighbor
                                }
                                // Protocol v1 exposes only the original correction taxonomy.
                                // Preserve wire compatibility while the decoder keeps the richer
                                // internal edit type for scoring and tests.
                                CorrectionKind::TransposedLetters => {
                                    DecodeCorrectionKind::KeyboardNeighbor
                                }
                                CorrectionKind::MissingLetter => {
                                    DecodeCorrectionKind::MissingLetter
                                }
                                CorrectionKind::ExtraLetter => DecodeCorrectionKind::MissingLetter,
                                CorrectionKind::FuzzyInitial => DecodeCorrectionKind::FuzzyInitial,
                                CorrectionKind::FuzzyFinal => DecodeCorrectionKind::FuzzyFinal,
                            };
                            (
                                kind,
                                u16::try_from(correction.input_start).unwrap_or(u16::MAX),
                                u16::try_from(correction.input_end).unwrap_or(u16::MAX),
                                correction.corrected_syllable.clone(),
                            )
                        },
                    );
                let selection_started = Instant::now();
                static TRACE_SELECTION: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                let mut phase_start = TRACE_SELECTION
                    .get_or_init(|| {
                        std::env::var_os("CNIME_TRACE_SELECTION_TIMING").as_deref()
                            == Some(std::ffi::OsStr::new("1"))
                    })
                    .then(Instant::now);
                let mut phase_times = Vec::<(&str, u64)>::new();
                macro_rules! selection_phase {
                    ($name:literal) => {
                        if let Some(begin) = phase_start {
                            phase_times.push(($name, elapsed_us(begin) as u64));
                            phase_start = Some(Instant::now());
                        }
                    };
                }
                let mut product_candidates = product_decode_candidates_with_semantic_winner(
                    lexicon,
                    &payload.raw_pinyin,
                    &resolution,
                    product_limit,
                    semantic_winner,
                    protected_decoder_winner,
                    end_boundary_index,
                )?;
                if is_mixed_abbreviation {
                    append_mixed_abbreviation_partials(
                        &mut product_candidates,
                        &mixed_prefix_candidates,
                        &saved_partial_candidates,
                        product_limit,
                    );
                }
                selection_phase!("product-build");
                for stable_id in &association_homepage_candidate_ids {
                    if let Some(candidate) = resolution
                        .candidates
                        .iter()
                        .find(|candidate| candidate.stable_id == *stable_id)
                    {
                        // Add the evidence-backed complete candidate to the bounded product pool;
                        // homepage organization below will place it after the protected winner and
                        // before partial selection candidates.
                        push_product_decode_candidate(
                            &mut product_candidates,
                            candidate.clone(),
                            resolution.consumed_input_bytes,
                            product_limit,
                        );
                    }
                }
                // Rule D (docs/132): an abbreviation is a list of whole entries, not a composition
                // followed by its prefix words and characters, so it keeps every entry that
                // product_candidates admitted instead of the composition homepage's three.
                if resolution.kind == CandidateResolutionKind::Decoded
                    && resolution.correction_count == 0
                    && resolution.consumed_input_bytes == payload.raw_pinyin.len()
                    && (!is_abbreviation_resolution
                        || ABBREVIATION_HOMEPAGE.load(std::sync::atomic::Ordering::Relaxed))
                {
                    append_supported_interior_homophones(
                        lexicon,
                        &payload.raw_pinyin,
                        &resolution,
                        product_limit,
                        &mut product_candidates,
                    )?;
                    organize_decoded_product_homepage(
                        &mut product_candidates,
                        resolution.consumed_input_bytes,
                        &association_homepage_candidate_ids,
                    );
                }
                selection_phase!("product-organize");
                for (index, choice) in product_candidates.iter().enumerate() {
                    recall_ledger.record_product_candidate(
                        &choice.candidate,
                        choice.consumed_input_bytes,
                        index + 1,
                    );
                }
                if std::env::var_os("CNIME_TRACE_RECALL_LEDGER").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
                {
                    for path in recall_ledger.paths() {
                        println!(
                            "trace=recall_ledger raw={} generation_rank={} decoder_rank={} product_rank={} candidate={} terms={} readings={} correction={} correction_cost={} coverage={}/{}",
                            recall_ledger.raw_pinyin(),
                            path.generation_rank,
                            path.decoder_rank.unwrap_or_default(),
                            path.product_rank.unwrap_or_default(),
                            path.text,
                            path.terms.join("|"),
                            path.term_pinyin.join("|"),
                            path.correction.kind,
                            path.correction.cost,
                            path.lexical_covered_syllables,
                            path.total_syllables,
                        );
                    }
                }
                // Training-path trace only (opt-in environment variable); the structured context
                // model itself no longer runs in the service (docs/104).
                if !sensitive_base_only
                    && recall_ledger.paths().len() >= 2
                    && candidate_path::trace_training_request(
                        recall_ledger.raw_pinyin(),
                        frame.header.context_id,
                    )
                {
                    let request_id = NEXT_STRUCTURED_TRACE_REQUEST_ID
                        .fetch_add(1, Ordering::Relaxed)
                        .max(1);
                    let document_context = context_features.shadow_context();
                    if let Ok(request) = recall_ledger.structured_rank_request(
                        request_id,
                        &document_context,
                        ime_model_api::MAX_STRUCTURED_CANDIDATES,
                        MAX_RANK_DEADLINE_MS,
                    ) {
                        println!(
                            "{}",
                            recall_ledger
                                .runtime_training_record(&request, frame.header.context_id)
                        );
                    }
                }
                selection_phase!("ledger-shadow");
                trace_product_candidate_stage("product", &payload.raw_pinyin, &product_candidates);
                let before_nextword_top1 = product_candidate_top1(&product_candidates);
                let nextword_promoted = if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && !NEXTWORD_RERANK_OFF.load(std::sync::atomic::Ordering::Relaxed)
                    && let Some(runtime) = nextword_runtime
                {
                    rerank_nextword_candidates(
                        runtime,
                        immediate_context,
                        &payload.raw_pinyin,
                        &resolution,
                        &mut product_candidates,
                    )
                } else {
                    false
                };
                selection_phase!("nextword");
                let mixed_english = if sensitive_base_only {
                    mixed_english::MixedEnglishMerge::default()
                } else {
                    mixed_request.merge(
                        &payload.raw_pinyin,
                        immediate_context,
                        product_limit,
                        &mut product_candidates,
                    )?
                };
                if mixed_english.inserted > 0
                    && std::env::var_os("CNIME_TRACE_DECODE").as_deref()
                        == Some(std::ffi::OsStr::new("1"))
                {
                    println!(
                        "trace=mixed_english generated={} inserted={} promoted_top1={}",
                        mixed_english.generated,
                        mixed_english.inserted,
                        mixed_english.promoted_top1,
                    );
                }
                selection_phase!("mixed-english");
                let before_personalization_top1 = product_candidate_top1(&product_candidates);
                if !sensitive_base_only && let Some(user) = user_data.as_ref() {
                    rerank_personalized_candidates(
                        user,
                        resolution.consumed_input_bytes,
                        current_learning_time_bucket(),
                        document_context,
                        &context_semantic_tokens,
                        &payload.raw_pinyin,
                        &mut product_candidates,
                    );
                }
                selection_phase!("rerank-learning");
                let reranked_top1 = product_candidate_top1(&product_candidates);
                let personalization_changed_top1 = reranked_top1 != before_personalization_top1;
                append_product_leading_homophones(
                    lexicon,
                    &payload.raw_pinyin,
                    &resolution,
                    product_limit,
                    &mut product_candidates,
                )?;
                selection_phase!("leading-alternates");
                let mut primary_candidates = baseline_product_candidates_in_request(
                    lexicon,
                    &payload.raw_pinyin,
                    &baseline_resolution,
                    product_limit,
                    !sensitive_base_only,
                    &mut mixed_request,
                )?;
                if is_mixed_abbreviation {
                    append_mixed_abbreviation_partials(
                        &mut primary_candidates,
                        &mixed_prefix_candidates,
                        &saved_partial_candidates,
                        product_limit,
                    );
                }
                // The user's own word for the whole reading leads the list even where a sentence
                // frame (a final 的, say) chose another decoded first (docs/116).
                if baseline_resolution.correction_count == 0
                    && let Some(own) = baseline_resolution.candidates.first().filter(|candidate| {
                        personal_term_ids.contains(&candidate.stable_id)
                            && candidate_reading_matches_raw_pinyin(candidate, &payload.raw_pinyin)
                    })
                    && primary_candidates
                        .first()
                        .is_none_or(|choice| choice.candidate.stable_id != own.stable_id)
                {
                    primary_candidates.retain(|choice| choice.candidate.stable_id != own.stable_id);
                    primary_candidates.insert(
                        0,
                        ProductDecodeCandidate {
                            candidate: own.clone(),
                            consumed_input_bytes: payload.raw_pinyin.len(),
                        },
                    );
                    primary_candidates.truncate(product_limit);
                }
                selection_phase!("primary-build");
                let mut primary_seen_ids = HashSet::<u64>::new();
                note_primary_ids(&mut primary_seen_ids, &primary_candidates);
                let baseline_first = primary_identity(&primary_candidates);
                let baseline_primary_ids = primary_candidates
                    .iter()
                    .map(|choice| choice.candidate.stable_id)
                    .collect::<HashSet<_>>();
                let mut display_admission_acted = false;
                let syntax_promoted = !sensitive_base_only
                    && !is_abbreviation_resolution
                    && baseline_resolution.correction_count <= 1
                    && QUANTITY_SYNTAX.get().is_some_and(|syntax| {
                        syntax.reorder(
                            &mut primary_candidates,
                            &recall_candidates,
                            payload.raw_pinyin.len(),
                            product_limit,
                        )
                    });
                selection_phase!("quantity-reorder");
                note_primary_ids(&mut primary_seen_ids, &primary_candidates);
                if syntax_promoted {
                    println!(
                        "quantity_syntax_promoted request_id={} generation={}",
                        frame.header.request_id, frame.header.generation
                    );
                }
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && baseline_resolution.correction_count <= 1
                    && let Some(syntax) = QUANTITY_SYNTAX.get()
                {
                    let admission =
                        syntax.admit_display(&mut primary_candidates, payload.raw_pinyin.len());
                    let prefix_added = admission.prefix_eligible
                        && product_candidates::insert_admitted_sentence_prefix(
                            lexicon,
                            &payload.raw_pinyin,
                            &baseline_resolution,
                            &mut primary_candidates,
                            product_limit,
                        )?;
                    display_admission_acted = admission.rejected > 0 || prefix_added;
                    if admission.rejected > 0 || prefix_added {
                        println!(
                            "candidate_display_admission request_id={} rejected={} prefix_added={}",
                            frame.header.request_id, admission.rejected, prefix_added
                        );
                    }
                }
                selection_phase!("display-admission");
                note_primary_ids(&mut primary_seen_ids, &primary_candidates);
                if !sensitive_base_only && !is_abbreviation_resolution {
                    let completion_context = format!("{immediate_context}{}", payload.converted_prefix);
                    let use_completion_context =
                        !COMPLETION_CONTEXT_ORDER_OFF.load(std::sync::atomic::Ordering::Relaxed)
                            && language_decision::context_has_han_tail(&completion_context);
                    let mut completion_lang_cache = std::collections::HashMap::new();
                    let completion_model = use_completion_context
                        .then(|| PRIMARY_LANGUAGE.get())
                        .flatten();
                    let mut completion_scorer = completion_model.map(|model| {
                        move |text: &str| {
                            let score = model.score_after(
                                &completion_context,
                                text,
                                &mut completion_lang_cache,
                            );
                            (score.log_probability, usize::from(score.unknown_characters))
                        }
                    });
                    let completion_applied = if let Some(associations) = QUANTITY_SYNTAX
                        .get()
                        .and_then(|syntax| syntax.word_associations())
                    {
                        completion_policy::apply_with_context(
                            lexicon,
                            &payload.raw_pinyin,
                            &baseline_resolution,
                            &mut primary_candidates,
                            &tail_predictions,
                            &associations,
                            product_limit,
                            completion_scorer
                                .as_mut()
                                .map(|f| f as &mut dyn FnMut(&str) -> (f64, usize)),
                        )?
                    } else {
                        false
                    };
                    if completion_applied {
                        println!(
                            "completion_presentation request_id={} candidates={}",
                            frame.header.request_id,
                            primary_candidates.len()
                        );
                        resolution_kind = if completion_policy::selected_is_prediction(
                            &payload.raw_pinyin,
                            &primary_candidates,
                        ) {
                            DecodeResolutionKind::Completion
                        } else {
                            DecodeResolutionKind::Decoded
                        };
                    } else if resolution_kind == DecodeResolutionKind::Completion
                        && let Some(scorer) = completion_scorer.as_mut()
                    {
                        completion_policy::promote_direct_completion_by_context(
                            &payload.raw_pinyin,
                            &mut primary_candidates,
                            |text| scorer(text),
                        );
                    }
                }
                selection_phase!("completion");
                note_primary_ids(&mut primary_seen_ids, &primary_candidates);
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && let Some(syntax) = QUANTITY_SYNTAX.get()
                    && syntax.reorder_head(
                        lexicon,
                        &mut primary_candidates,
                        &baseline_resolution,
                        &payload.raw_pinyin,
                        immediate_context,
                        product_limit,
                    )?
                {
                    println!(
                        "head_syntax_promoted request_id={}",
                        frame.header.request_id
                    );
                }
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && let Some(syntax) = QUANTITY_SYNTAX.get()
                    && syntax.reorder_exact_source(
                        &mut primary_candidates,
                        &baseline_resolution,
                        &payload.raw_pinyin,
                        immediate_context,
                    )
                {
                    println!(
                        "exact_source_calibrated request_id={}",
                        frame.header.request_id
                    );
                }
                note_primary_ids(&mut primary_seen_ids, &primary_candidates);
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && let Some(syntax) = QUANTITY_SYNTAX.get()
                {
                    let rejected = syntax.admit_default_candidates(
                        &mut primary_candidates,
                        &baseline_resolution,
                        &payload.raw_pinyin,
                        immediate_context,
                    );
                    if rejected > 0 {
                        println!(
                            "default_candidate_admission request_id={} rejected={}",
                            frame.header.request_id, rejected
                        );
                    }
                }
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && let Some(syntax) = QUANTITY_SYNTAX.get()
                    && syntax.recover_composition(
                        lexicon,
                        &mut primary_candidates,
                        &baseline_resolution,
                        &payload.raw_pinyin,
                        immediate_context,
                        product_limit,
                    )?
                {
                    println!(
                        "composition_evidence_recovered request_id={}",
                        frame.header.request_id
                    );
                }
                selection_phase!("primary-admission");
                note_primary_ids(&mut primary_seen_ids, &primary_candidates);
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && let Some(syntax) = QUANTITY_SYNTAX.get()
                    && syntax.decide_paths(
                        lexicon,
                        &mut primary_candidates,
                        &baseline_resolution,
                        &payload.raw_pinyin,
                        immediate_context,
                        product_limit,
                    )?
                {
                    println!(
                        "primary_path_decision request_id={}",
                        frame.header.request_id
                    );
                }
                selection_phase!("primary-path-decision");
                // Candidates an evidence layer inserted after the baseline build carry that
                // layer's own support; the alternative window does not judge them.
                let evidence_admitted_ids = primary_candidates
                    .iter()
                    .map(|choice| choice.candidate.stable_id)
                    .filter(|stable_id| !baseline_primary_ids.contains(stable_id))
                    .collect::<HashSet<_>>();
                let mut evidence_first = false;
                let mut ranker_view = None;
                // Whether an earlier layer fixed the first or the page; stays set when the
                // language decision does not judge this request at all.
                let mut decision_locked = true;
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && resolution_kind != DecodeResolutionKind::Completion
                    && baseline_resolution.correction_count == 0
                    && baseline_resolution.consumed_input_bytes == payload.raw_pinyin.len()
                    && matches!(
                        baseline_resolution.kind,
                        CandidateResolutionKind::Decoded | CandidateResolutionKind::Exact
                    )
                    && let Some(model) = PRIMARY_LANGUAGE.get()
                {
                    // A word the user added, learned or built from its parts is the user's own
                    // choice for this reading: the model does not replace it (docs/116).
                    let personal_first = primary_candidates.first().is_some_and(|choice| {
                        choice.consumed_input_bytes == payload.raw_pinyin.len()
                            && personal_term_ids.contains(&choice.candidate.stable_id)
                    });
                    let locks = language_decision::Locks {
                        first: primary_identity(&primary_candidates) != baseline_first
                            || personal_first,
                        homepage: display_admission_acted,
                    };
                    decision_locked = locks.first || locks.homepage;
                    (evidence_first, ranker_view) = apply_primary_language_decision(
                        model,
                        lexicon,
                        &payload.raw_pinyin,
                        immediate_context,
                        &payload.converted_prefix,
                        &baseline_resolution,
                        &recall_candidates,
                        &primary_seen_ids,
                        locks,
                        product_limit,
                        frame.header.request_id,
                        &mut primary_candidates,
                    )?;
                }
                selection_phase!("primary-language-decision");
                let before_primary_personalization = product_candidate_top1(&primary_candidates);
                let primary_context_tokens = nextword_runtime.map_or_else(
                    || context_features.units().to_vec(),
                    |runtime| runtime.tokenize_context(immediate_context),
                );
                let primary_user = user_data.clone().unwrap_or_default();
                let primary_promotion = if !sensitive_base_only && !is_abbreviation_resolution {
                    // The exact-context ranker does not read the converted prefix or the decision
                    // scale, so it does not override a character or held word first chosen from
                    // them; the user's own learning still does (docs/130, docs/132).
                    primary_personalization::apply(
                        &mut primary_candidates,
                        &baseline_resolution,
                        &payload.raw_pinyin,
                        immediate_context,
                        &primary_context_tokens,
                        &primary_user,
                        current_learning_time_bucket(),
                        exact_context_ranker.filter(|_| !evidence_first),
                        composition_ranker.filter(|_| !evidence_first),
                        QUANTITY_SYNTAX.get(),
                    )
                } else {
                    primary_personalization::Promotion::None
                };
                if primary_promotion != primary_personalization::Promotion::None {
                    println!(
                        "primary_evidence_promoted request_id={} source={primary_promotion:?}",
                        frame.header.request_id
                    );
                }
                selection_phase!("primary-learning");
                // A page the display admission built already holds its sentence prefix (我导出 of
                // 我导出一份); like the language decision's homepage lock, leave that page alone.
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && !display_admission_acted
                    && baseline_resolution.correction_count == 0
                    && baseline_resolution.kind == CandidateResolutionKind::Decoded
                    && primary_identity(&primary_candidates) != baseline_first
                    && product_candidates::refresh_partial_rows_for_new_first(
                        lexicon,
                        &payload.raw_pinyin,
                        &mut primary_candidates,
                        product_limit,
                    )?
                {
                    println!(
                        "primary_partial_rows_refreshed request_id={}",
                        frame.header.request_id
                    );
                }
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && baseline_resolution.correction_count == 0
                    && matches!(
                        baseline_resolution.kind,
                        CandidateResolutionKind::Decoded | CandidateResolutionKind::Exact
                    )
                    && let Some(model) = PRIMARY_LANGUAGE.get()
                {
                    let bucket = current_learning_time_bucket();
                    apply_alternative_window(
                        model,
                        lexicon,
                        &payload.raw_pinyin,
                        immediate_context,
                        &payload.converted_prefix,
                        baseline_resolution.kind == CandidateResolutionKind::Exact,
                        baseline_first.map(|(stable_id, _)| stable_id),
                        &evidence_admitted_ids,
                        |candidate| {
                            personal_term_ids.contains(&candidate.stable_id)
                                || primary_user.candidate_boost(candidate.stable_id, false) > 0.0
                                || primary_user.contextual_candidate_boost_with_tokens(
                                    bucket,
                                    immediate_context,
                                    &primary_context_tokens,
                                    &payload.raw_pinyin,
                                    &candidate.term,
                                    false,
                                ) > 0.0
                        },
                        // Text right of the caret may still choose among these rows (docs/139).
                        ranker_view.as_ref().filter(|_| {
                            right_context::head(&payload.document_right_context).is_empty()
                        }),
                        product_limit,
                        frame.header.request_id,
                        &mut primary_candidates,
                    )?;
                }
                selection_phase!("alternative-window");
                // Text the document already holds right of the caret (jiekou typed in front of
                // 文档) chooses among the complete rows the language decision judged (docs/139).
                // It does not replace a first an earlier layer locked or the user's own choice: a
                // word the user added, or one their learning or a literal phrase just put first.
                if !sensitive_base_only
                    && !decision_locked
                    && payload.right_context.is_empty()
                    && !payload.document_right_context.is_empty()
                    && !matches!(
                        primary_promotion,
                        primary_personalization::Promotion::Literal
                            | primary_personalization::Promotion::ContextLearning
                            | primary_personalization::Promotion::GlobalLearning
                    )
                    && primary_candidates
                        .first()
                        .is_some_and(|choice| {
                            !personal_term_ids.contains(&choice.candidate.stable_id)
                        })
                    && let Some(model) = PRIMARY_LANGUAGE.get()
                    && apply_right_context(
                        model,
                        lexicon,
                        &payload.raw_pinyin,
                        &format!("{immediate_context}{}", payload.converted_prefix),
                        &payload.document_right_context,
                        baseline_resolution.kind == CandidateResolutionKind::Exact,
                        product_limit,
                        frame.header.request_id,
                        &mut primary_candidates,
                    )?
                {
                    println!(
                        "right_context_promoted request_id={}",
                        frame.header.request_id
                    );
                    // The prefix rows follow the new first, as after any other promotion.
                    if !display_admission_acted
                        && baseline_resolution.kind == CandidateResolutionKind::Decoded
                        && product_candidates::refresh_partial_rows_for_new_first(
                            lexicon,
                            &payload.raw_pinyin,
                            &mut primary_candidates,
                            product_limit,
                        )?
                    {
                        println!(
                            "primary_partial_rows_refreshed request_id={}",
                            frame.header.request_id
                        );
                    }
                }
                selection_phase!("right-context");
                // Explicit ASCII inside the composition (jishiGB, PPTzuohaole) is chosen together
                // with the pinyin beside it; only the first row can change. This runs before the
                // comparison payload records primary ranks.
                let ascii_language_context =
                    format!("{immediate_context}{}", payload.converted_prefix);
                let mut ascii_language_cache = std::collections::HashMap::new();
                let mut ascii_language = |text: &str| {
                    PRIMARY_LANGUAGE.get().and_then(|model| {
                        let score = model.score_after(
                            &ascii_language_context,
                            text,
                            &mut ascii_language_cache,
                        );
                        (!score.unknown_characters).then_some(score.log_probability as f32)
                    })
                };
                if !sensitive_base_only
                    && promote_ascii_neighbor(
                        &payload.converted_prefix,
                        &payload.right_context,
                        payload.raw_pinyin.len(),
                        &mut primary_candidates,
                        Some(&mut ascii_language),
                    )
                {
                    println!(
                        "ascii_neighbor_promoted request_id={}",
                        frame.header.request_id
                    );
                }
                if !sensitive_base_only && !is_abbreviation_resolution {
                    let world_index = world_names::global_index();
                    let world_context = format!("{immediate_context}{}", payload.converted_prefix);
                    let bucket = current_learning_time_bucket();
                    let outcome = world_names::apply(
                        world_index,
                        &payload.raw_pinyin,
                        &world_context,
                        baseline_resolution.kind,
                        resolution_kind,
                        usize::from(baseline_resolution.correction_count),
                        decision_locked,
                        primary_promotion,
                        // The evidence the alternative window keeps, plus any single choice of the
                        // row over others: one correction back to a first already holds it
                        // (the global boost needs two selections).
                        |candidate| {
                            personal_term_ids.contains(&candidate.stable_id)
                                || user_chose(&primary_user, candidate.stable_id, bucket)
                                || primary_user.contextual_candidate_boost_with_tokens(
                                    bucket,
                                    immediate_context,
                                    &primary_context_tokens,
                                    &payload.raw_pinyin,
                                    &candidate.term,
                                    false,
                                ) > 0.0
                        },
                        PRIMARY_LANGUAGE.get(),
                        product_limit,
                        candidate_page_size(),
                        &mut primary_candidates,
                    );
                    if outcome != world_names::ApplyOutcome::None {
                        println!(
                            "world_name_applied request_id={} outcome={outcome:?}",
                            frame.header.request_id
                        );
                        if outcome == world_names::ApplyOutcome::Promoted
                            && !display_admission_acted
                            && baseline_resolution.kind == CandidateResolutionKind::Decoded
                        {
                            let _ = product_candidates::refresh_partial_rows_for_new_first(
                                lexicon,
                                &payload.raw_pinyin,
                                &mut primary_candidates,
                                product_limit,
                            )?;
                        }
                    }
                }
                // The first page's other prefix word offers a word no complete row of the page
                // gives (docs/159). Like the refresh of the partial rows, it leaves a page the
                // display admission built alone.
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && !display_admission_acted
                    && baseline_resolution.correction_count == 0
                    && baseline_resolution.kind == CandidateResolutionKind::Decoded
                    && !SERVED_PREFIX_WORDS_OFF.load(std::sync::atomic::Ordering::Relaxed)
                {
                    let replaced = product_candidates::replace_served_prefix_words(
                        lexicon,
                        &payload.raw_pinyin,
                        &mut primary_candidates,
                        candidate_page_size(),
                        |candidate| personal_term_ids.contains(&candidate.stable_id),
                    )?;
                    if replaced > 0 {
                        println!(
                            "served_prefix_words_replaced request_id={} count={replaced}",
                            frame.header.request_id
                        );
                    }
                }
                // A repeated text leaves before the comparison preview is built: the preview's ranks
                // index the response's candidates, and removing a row afterwards shifted every
                // rank behind it, so the response failed its own validation ("rerank primary
                // mapping") and the client lost its pipe (qingeyezai, docs/143).
                let repeated = product_candidates::keep_first_of_each_text(&mut primary_candidates);
                let rerank_preview = (!sensitive_base_only)
                    .then(|| rerank_comparison_payload(&primary_candidates, &product_candidates));
                product_candidates = primary_candidates;
                if repeated > 0 {
                    println!(
                        "duplicate_candidate_text_removed request_id={} count={repeated}",
                        frame.header.request_id
                    );
                }
                let consumed_input_bytes = u16::try_from(
                    product_candidates
                        .iter()
                        .map(|choice| choice.consumed_input_bytes)
                        .fold(baseline_resolution.consumed_input_bytes, usize::max),
                )?;
                let shown_top1 = product_candidate_top1(&product_candidates);
                if protocol_minor < PARTIAL_DECODE_CANDIDATES_PROTOCOL_MINOR {
                    product_candidates.retain(|choice| {
                        choice.consumed_input_bytes == usize::from(consumed_input_bytes)
                    });
                    if product_candidates.is_empty()
                        && let Some(candidate) = baseline_resolution.candidates.first()
                    {
                        product_candidates.push(ProductDecodeCandidate {
                            candidate: candidate.clone(),
                            consumed_input_bytes: baseline_resolution.consumed_input_bytes,
                        });
                    }
                }
                selection_phase!("preview-and-compat");
                if !sensitive_base_only && let Some(personalization) = personalization {
                    // Only the baseline column is actionable; record actual displayed ranks.
                    recall_ledger.clear_product_ranks();
                    for (index, choice) in product_candidates.iter().enumerate() {
                        recall_ledger.record_product_candidate(
                            &choice.candidate,
                            choice.consumed_input_bytes,
                            index + 1,
                        );
                    }
                    let observed_candidates = product_candidates
                        .iter()
                        .enumerate()
                        .map(|(shown_index, choice)| ObservedCandidate {
                            stable_id: choice.candidate.stable_id,
                            text: choice.candidate.term.clone(),
                            consumed_input_bytes: choice.consumed_input_bytes,
                            before_nextword_rank: shown_index + 1,
                            before_personalization_rank: shown_index + 1,
                            shown_rank: shown_index + 1,
                        })
                        .collect::<Vec<_>>();
                    let composed_sub_terms = if SUBWORD_LEARNING_OFF.load(Ordering::Relaxed) {
                        Vec::new()
                    } else {
                        collect_composed_sub_terms(
                            lexicon,
                            personalization,
                            nonce,
                            frame.header.context_id,
                            &payload.converted_prefix,
                            &payload.raw_pinyin,
                            &product_candidates,
                            &recall_ledger,
                        )
                    };
                    observed = Some(ObservedDecode {
                        composition_generation: frame.header.generation,
                        learning_epoch: personalization.learning_epoch.load(Ordering::Acquire),
                        feedback_recorded: false,
                        observation_recorded: false,
                        primary_auto_rerank_paused: false,
                        reranked_top1: reranked_top1.clone(),
                        session_nonce: nonce,
                        context_id: frame.header.context_id,
                        engine_generation: bytes_to_upper_hex(&engine_generation_id),
                        raw_pinyin: payload.raw_pinyin.clone(),
                        converted_prefix: payload.converted_prefix.clone(),
                        left_context_chars: immediate_context.chars().count(),
                        document_context: immediate_context.to_owned(),
                        context_semantic_tokens: primary_context_tokens,
                        context_source: context_diagnostics.source.to_owned(),
                        context_snapshot_chars: context_diagnostics.snapshot_chars,
                        context_immediate_chars: context_diagnostics.immediate_chars,
                        context_recent_clause_chars: context_diagnostics.recent_clause_chars,
                        context_model_suffix_chars: context_diagnostics.model_suffix_chars,
                        context_character_backoff_chars: context_diagnostics
                            .character_backoff_chars,
                        context_topic_feature_count: context_diagnostics.topic_feature_count,
                        context_content_epoch_current: context_diagnostics.content_epoch_current,
                        context_feature_schema: context_features.schema().to_owned(),
                        context_normalized_clause_chars: context_features
                            .normalized_clause()
                            .chars()
                            .count(),
                        context_unit_count: context_features.units().len(),
                        context_ascii_runs: context_features.ascii_runs(),
                        context_numeric_runs: context_features.numeric_runs(),
                        context_sentence_boundary_found: context_features.sentence_boundary_found(),
                        contextual_full_candidate_count,
                        decode_elapsed_us: elapsed_us(started),
                        head_boundary_shadow_ranking,
                        resolution: format!("{resolution_kind:?}").to_ascii_lowercase(),
                        correction: format!("{correction:?}").to_ascii_lowercase(),
                        decoder_top1: decoder_top1.clone(),
                        before_nextword_top1: shown_top1.clone(),
                        before_personalization_top1: before_primary_personalization,
                        shown_top1: shown_top1.clone(),
                        composition_promoted: false,
                        exact_context_promoted: matches!(
                            primary_promotion,
                            primary_personalization::Promotion::ContextModel
                                | primary_personalization::Promotion::CorpusContext
                                | primary_personalization::Promotion::Literal
                        ),
                        head_boundary_promoted: false,
                        nextword_promoted: false,
                        personalization_changed_top1: primary_promotion.personal(),
                        surface_recency_promoted: false,
                        candidates: observed_candidates,
                        recall_ledger,
                        composed_sub_terms,
                    });
                }
                selection_phase!("observe");
                if phase_start.is_some() {
                    println!(
                        "trace=selection_timing request_id={} phases={}",
                        frame.header.request_id,
                        serde_json::to_string(&phase_times)?
                    );
                }
                let selection_elapsed_us = elapsed_us(selection_started);
                first_reading = product_candidates
                    .iter()
                    .find(|choice| choice.consumed_input_bytes == payload.raw_pinyin.len())
                    .map(|choice| repeated_key::Reading {
                        text: choice.candidate.term.clone(),
                        pinyin: choice.candidate.pinyin.clone(),
                        term_pinyin: choice.candidate.term_pinyin.clone(),
                    });
                let candidates = product_candidates
                    .into_iter()
                    .enumerate()
                    .map(|(index, choice)| {
                        Ok(DecodeCandidatePayload {
                            stable_id: choice.candidate.stable_id,
                            text: choice.candidate.term,
                            score: choice.candidate.weight,
                            base_rank: u8::try_from(index)?,
                            consumed_input_bytes: u16::try_from(choice.consumed_input_bytes)?,
                        })
                    })
                    .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
                if std::env::var_os("CNIME_TRACE_DECODE").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
                {
                    println!(
                        "trace=decode_stages request_id={} resolve_us={} selection_us={} decoder_top1={} product_top1={} nextword_top1={} shown_top1={} surface_recency={} composition={} exact_context={} head_boundary={} nextword={} personalization={} head_boundary_shadow_top1_stable_id={} primary_order={} reranked_top1={}",
                        frame.header.request_id,
                        resolution_elapsed_us,
                        selection_elapsed_us,
                        decoder_top1,
                        before_nextword_top1,
                        before_personalization_top1,
                        shown_top1,
                        recurrent_context_winner.is_some(),
                        composition_promoted,
                        exact_context_promoted,
                        head_boundary_winner.is_some(),
                        nextword_promoted,
                        personalization_changed_top1,
                        head_boundary_shadow_top1_stable_id,
                        if QUANTITY_SYNTAX.get().is_some() {
                            "quantity-syntax"
                        } else {
                            "baseline"
                        },
                        reranked_top1,
                    );
                }
                DecodeResponsePayload {
                    rerank_preview,
                    context_rank_ticket: 0,
                    status: DecodeStatus::Ready,
                    resolution: resolution_kind,
                    correction,
                    correction_start,
                    correction_end,
                    corrected_syllable,
                    context_epoch: payload.context_epoch,
                    elapsed_us: elapsed_us(started),
                    engine_generation_id,
                    lexicon_schema: LEXICON_SCHEMA_VERSION,
                    decoder_schema: DECODER_SCHEMA_VERSION,
                    consumed_input_bytes,
                    candidates,
                }
            }
            None => DecodeResponsePayload {
                rerank_preview: None,
                context_rank_ticket: 0,
                status: DecodeStatus::NoCandidates,
                resolution: DecodeResolutionKind::None,
                correction: DecodeCorrectionKind::None,
                correction_start: 0,
                correction_end: 0,
                corrected_syllable: String::new(),
                context_epoch: payload.context_epoch,
                elapsed_us: elapsed_us(started),
                engine_generation_id,
                lexicon_schema: LEXICON_SCHEMA_VERSION,
                decoder_schema: DECODER_SCHEMA_VERSION,
                consumed_input_bytes: 0,
                candidates: Vec::new(),
            },
        }
    };
    Ok(DecodeView {
        response,
        observed,
        first_reading,
        is_mixed_abbreviation,
        mixed_abbr_tokens,
    })
}

fn append_mixed_abbreviation_partials(
    candidates: &mut Vec<ProductDecodeCandidate>,
    prefix_candidates: &[(Candidate, usize)],
    saved_partials: &[(Candidate, usize)],
    product_limit: usize,
) {
    let abbr_limit = product_limit.min(MAX_PRODUCT_WHOLE_CANDIDATES);
    candidates.truncate(abbr_limit);
    for (cand, consumed) in prefix_candidates.iter().chain(saved_partials.iter()) {
        push_product_decode_candidate(candidates, cand.clone(), *consumed, abbr_limit);
    }
}

fn configured_phrase_candidates(
    raw: &str,
    limit: usize,
    config: &ime_preferences_windows::Configuration,
) -> Vec<DecodeCandidatePayload> {
    let mut candidates: Vec<DecodeCandidatePayload> = Vec::new();
    if limit == 0 {
        return candidates;
    }
    for phrase in &config.preferences.phrases {
        let code: String = phrase
            .code
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '\'')
            .collect();
        if code != raw || candidates.iter().any(|c| c.text == phrase.text) {
            continue;
        }
        let mut id = 0xcbf29ce484222325_u64;
        for byte in code.bytes().chain([0]).chain(phrase.text.bytes()) {
            id = (id ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        candidates.push(DecodeCandidatePayload {
            stable_id: id.max(1),
            text: phrase.text.clone(),
            score: 1.0,
            base_rank: candidates.len() as u8,
            consumed_input_bytes: raw.len() as u16,
        });
        if candidates.len() >= limit {
            break;
        }
    }
    candidates
}

/// The user picked this candidate over others at least once (a choice count, with or without
/// context), or selected it often enough for the global boost.
fn user_chose(user: &UserData, stable_id: u64, bucket: u32) -> bool {
    user.candidate_choice_count(stable_id, true, bucket, false) > 0.0
        || user.candidate_choice_count(stable_id, false, bucket, false) > 0.0
        || user.candidate_boost(stable_id, false) > 0.0
}

/// The user's 错拼纠正 setting (on when no settings are published).
fn typo_correction_enabled() -> bool {
    !ime_preferences_windows::active()
        || ime_preferences_windows::current()
            .preferences
            .general
            .correction
}

fn runtime_tolerance_policy() -> TolerancePolicy {
    if !ime_preferences_windows::active() {
        return TolerancePolicy::joint_v1();
    }
    let settings = ime_preferences_windows::current();
    let general = &settings.preferences.general;
    let policy = if general.correction {
        TolerancePolicy::joint_v1()
    } else {
        TolerancePolicy::disabled()
    };
    policy.with_fuzzy(general.fuzzy_initials, general.fuzzy_finals)
}

/// Returns the stable IDs of the user's own words (added or learned, not imported) now in the
/// resolution; the primary column keeps such a word first once it is there (docs/116).
fn merge_user_terms_into_resolution(
    user_data: &UserData,
    resolution: &mut CandidateResolution,
) -> io::Result<HashSet<u64>> {
    let readings = resolution
        .candidates
        .iter()
        // A complete decode can have more syllables than a stored personal term,
        // including alternate zero-edit segmentations of a shorter sentence.
        // Such paths remain valid base candidates; they only skip this optional lookup.
        .filter(|candidate| {
            candidate.pinyin.len() <= ime_user_data::MAX_PINYIN_BYTES
                && candidate.pinyin.split_ascii_whitespace().count()
                    <= ime_user_data::MAX_PINYIN_SYLLABLES
        })
        .map(|candidate| (candidate.pinyin.clone(), ()))
        .collect::<BTreeMap<_, ()>>();
    let base_anchor = resolution
        .candidates
        .first()
        .map_or(0.0, |candidate| candidate.weight);
    let mut changed = false;
    let mut own = HashSet::new();
    for reading in readings.keys().take(8) {
        for ranked in user_data.query(reading, 16, false)? {
            let syllables = ranked.entry.pinyin.split_ascii_whitespace().count();
            let stable_id = stable_candidate_id(&ranked.entry.text, &ranked.entry.pinyin);
            let boosted_weight = base_anchor + ranked.score;
            if ranked.entry.origin != ime_user_data::TermOrigin::Imported {
                own.insert(stable_id);
            }
            if ranked.entry.origin == ime_user_data::TermOrigin::Learned {
                // Automatic memory must not replace an existing word path. Lexical admission
                // applies when repeated decoder paths are collected (contextual_feedback); a word
                // the user built from its parts is offered as built (docs/114). A decoded path with
                // the learned text keeps its own segmentation and takes the preference a new
                // learned word gets; skipping it left 偏|个人|向 deep in the pool (docs/116).
                if let Some(existing) = resolution
                    .candidates
                    .iter_mut()
                    .filter(|c| c.stable_id == stable_id)
                    .max_by(|left, right| {
                        left.lexical_coverage
                            .covered_syllables
                            .cmp(&right.lexical_coverage.covered_syllables)
                            .then_with(|| left.weight.total_cmp(&right.weight))
                    })
                {
                    existing.weight = existing.weight.max(boosted_weight);
                    existing.source_role = LexiconLayerRole::Trusted;
                    existing.lexical_coverage = ime_lexicon::DecodedLexicalCoverage {
                        covered_syllables: syllables,
                        total_syllables: syllables,
                    };
                    changed = true;
                    continue;
                }
            }
            if let Some(existing) = resolution.candidates.iter_mut().find(|candidate| {
                candidate.stable_id == stable_id
                    || (candidate.term == ranked.entry.text
                        && candidate.pinyin == ranked.entry.pinyin)
            }) {
                existing.weight = existing.weight.max(boosted_weight);
                existing.source_role = LexiconLayerRole::Trusted;
                existing.terms = vec![ranked.entry.text.clone()];
                existing.term_pinyin = vec![ranked.entry.pinyin.clone()];
                existing.lexical_coverage = ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: syllables,
                    total_syllables: syllables,
                };
                changed = true;
                continue;
            }
            resolution.candidates.push(Candidate {
                stable_id,
                term: ranked.entry.text.clone(),
                pinyin: ranked.entry.pinyin.clone(),
                weight: boosted_weight,
                score_kind: resolution.candidates.first().map_or(
                    ime_lexicon::CandidateScoreKind::LexiconFrequency,
                    |candidate| candidate.score_kind,
                ),
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: syllables,
                    total_syllables: syllables,
                },
                terms: vec![ranked.entry.text],
                term_pinyin: vec![ranked.entry.pinyin],
            });
            changed = true;
        }
    }
    if changed {
        resolution.candidates.sort_by(|left, right| {
            right
                .weight
                .total_cmp(&left.weight)
                .then_with(|| left.term.cmp(&right.term))
                .then_with(|| left.stable_id.cmp(&right.stable_id))
        });
    }
    Ok(own)
}

/// docs/150: a word of the user's own (added or learned, not imported) inside a longer input. The
/// lookup above only meets a word whose reading is the whole input, so 连库 built for lianku was
/// not offered in bulianku (不恋苦 first) or xianbulianku (先不连哭). Where the decoder's first reads
/// the word's syllables over whole terms (不|链库), that path with the word in their place (不|连库)
/// becomes the user's own choice as well. A first that is a dictionary entry of the whole input,
/// or reads the syllables inside a longer word (连裤袜 for 连库), is left as it is.
fn splice_own_terms_into_resolution(
    lexicon: &Lexicon,
    user_data: &UserData,
    raw_pinyin: &str,
    resolution: &mut CandidateResolution,
    own: &mut HashSet<u64>,
    mode: u8,
    language: &mut dyn FnMut(&str) -> Option<f32>,
) -> io::Result<()> {
    if mode == 0
        || resolution.kind != CandidateResolutionKind::Decoded
        || resolution.correction_count != 0
        || resolution.consumed_input_bytes != raw_pinyin.len()
    {
        return Ok(());
    }
    let Some(first) = resolution.candidates.first().cloned() else {
        return Ok(());
    };
    if own.contains(&first.stable_id)
        || first.terms.len() < 2
        || first.terms.len() != first.term_pinyin.len()
    {
        return Ok(());
    }
    let counts = first
        .term_pinyin
        .iter()
        .map(|reading| reading.split_ascii_whitespace().count())
        .collect::<Vec<_>>();
    let mut bounds = vec![0_usize];
    for count in &counts {
        bounds.push(bounds[bounds.len() - 1] + count);
    }
    // Spans of whole terms, longest first: a longer own word wins over a shorter one inside it.
    let mut spans = Vec::new();
    for start in 0..first.terms.len() {
        for end in start + 1..=first.terms.len() {
            let syllables = bounds[end] - bounds[start];
            if (start, end) != (0, first.terms.len())
                && (2..=ime_user_data::MAX_PINYIN_SYLLABLES).contains(&syllables)
            {
                spans.push((start, end, syllables));
            }
        }
    }
    spans.sort_by(|left, right| right.2.cmp(&left.2).then(left.0.cmp(&right.0)));
    let mut taken = vec![false; first.terms.len()];
    let mut replacements = Vec::new();
    for (start, end, _) in spans {
        if taken[start..end].iter().any(|taken| *taken) {
            continue;
        }
        let reading = first.term_pinyin[start..end].join(" ");
        if reading.len() > ime_user_data::MAX_PINYIN_BYTES {
            continue;
        }
        let Some(word) = user_data
            .query(&reading, 4, false)?
            .into_iter()
            .find(|ranked| ranked.entry.origin != ime_user_data::TermOrigin::Imported)
        else {
            continue;
        };
        let text = first.terms[start..end].concat();
        if word.entry.text != text {
            let strong = |term: &str| -> io::Result<bool> {
                Ok(lexicon
                    .query_dictionary_key(&reading, 16)?
                    .iter()
                    .any(|entry| {
                        entry.term == term
                            && entry.source_role.is_trusted()
                            && entry.weight >= MIN_PRODUCT_HOMEPAGE_WHOLE_WEIGHT
                    }))
            };
            let guarded = match mode {
                2 => end - start == 1 && strong(&text)?,
                3 => lexicon
                    .query_dictionary_key(&reading, 16)?
                    .iter()
                    .any(|entry| {
                        entry.term != word.entry.text
                            && entry.source_role.is_trusted()
                            && entry.weight >= MIN_PRODUCT_HOMEPAGE_WHOLE_WEIGHT
                    }),
                // A two-syllable word stands only for one weak dictionary word (链库), or for single
                // characters where the dictionary has no word of that reading at all: two characters
                // the first reads apart are mostly a word boundary (海|的 is not 还得).
                4 | 5 if bounds[end] - bounds[start] == 2 => {
                    if end - start == 1 {
                        strong(&text)?
                    } else {
                        !lexicon.query_dictionary_key(&reading, 1)?.is_empty()
                    }
                }
                4 | 5 => end - start == 1 && strong(&text)?,
                _ => false,
            };
            if guarded {
                continue;
            }
            replacements.push((start, end, word));
        }
        taken[start..end].iter_mut().for_each(|taken| *taken = true);
    }
    if replacements.is_empty() {
        return Ok(());
    }
    let score = replacements
        .iter()
        .map(|(_, _, word)| word.score)
        .fold(0.0_f32, f32::max);
    // The words stay where the first reads them: as input byte spans, so that another path of the
    // pool with term boundaries at the same bytes and the same readings can carry them too.
    let byte_bounds = |path: &Candidate| {
        let mut out = vec![0_usize];
        for reading in &path.term_pinyin {
            out.push(out[out.len() - 1] + reading.bytes().filter(|b| *b != b' ').count());
        }
        out
    };
    let first_bytes = byte_bounds(&first);
    let wanted = replacements
        .iter()
        .map(|(start, end, word)| (first_bytes[*start], first_bytes[*end], word))
        .collect::<Vec<_>>();
    let variant = |path: &Candidate| -> Option<(Vec<String>, Vec<String>, usize)> {
        if path.terms.len() != path.term_pinyin.len() || path.pinyin != first.pinyin {
            return None;
        }
        let bytes = byte_bounds(path);
        let mut terms = Vec::with_capacity(path.terms.len());
        let mut term_pinyin = Vec::with_capacity(path.terms.len());
        let mut covered = path.lexical_coverage.covered_syllables;
        let mut index = 0;
        while index < path.terms.len() {
            if let Some((_, end_byte, word)) = wanted.iter().find(|(start, ..)| *start == bytes[index]) {
                let end = bytes.iter().position(|b| b == end_byte)?;
                if path.term_pinyin[index..end].join(" ") != word.entry.pinyin {
                    return None;
                }
                let replaced_words = path.term_pinyin[index..end]
                    .iter()
                    .map(|reading| reading.split_ascii_whitespace().count())
                    .filter(|count| *count >= 2)
                    .sum::<usize>();
                covered = covered.saturating_sub(replaced_words)
                    + word.entry.pinyin.split_ascii_whitespace().count();
                terms.push(word.entry.text.clone());
                term_pinyin.push(word.entry.pinyin.clone());
                index = end;
            } else {
                if wanted
                    .iter()
                    .any(|(start, end, _)| bytes[index] < *start && *start < bytes[index + 1]
                        || bytes[index] < *end && *end < bytes[index + 1])
                {
                    return None;
                }
                terms.push(path.terms[index].clone());
                term_pinyin.push(path.term_pinyin[index].clone());
                index += 1;
            }
        }
        (term_pinyin.len() < path.term_pinyin.len()
            || terms.iter().zip(&path.terms).any(|(a, b)| a != b))
        .then_some((terms, term_pinyin, covered))
    };
    // Mode 5: the rest of the sentence is not frozen to the decoder's first. Every path of the pool
    // that reads the words at the same place carries them, and the character model picks the one
    // that reads best (三口齐活, not the first's 三口齐或).
    let (terms, term_pinyin, covered) = if mode == 5 {
        let mut best: Option<(f32, (Vec<String>, Vec<String>, usize))> = None;
        let mut seen = HashSet::new();
        for path in resolution.candidates.iter().take(MAX_OWN_SPAN_VARIANTS) {
            let Some(built) = variant(path) else {
                continue;
            };
            let text = built.0.concat();
            if !seen.insert(text.clone()) {
                continue;
            }
            let Some(fit) = language(&text) else {
                best.get_or_insert((f32::NEG_INFINITY, built));
                break;
            };
            if best.as_ref().is_none_or(|(score, _)| fit > *score) {
                best = Some((fit, built));
            }
        }
        match best.or_else(|| variant(&first).map(|built| (0.0, built))) {
            Some((_, built)) => built,
            None => return Ok(()),
        }
    } else {
        match variant(&first) {
            Some(built) => built,
            None => return Ok(()),
        }
    };
    let text = terms.concat();
    let pinyin = first.pinyin.clone();
    let stable_id = stable_candidate_id(&text, &pinyin);
    let weight = first.weight + score;
    let lexical_coverage = ime_lexicon::DecodedLexicalCoverage {
        covered_syllables: covered.min(first.lexical_coverage.total_syllables),
        total_syllables: first.lexical_coverage.total_syllables,
    };
    if let Some(existing) = resolution
        .candidates
        .iter_mut()
        .find(|candidate| {
            candidate.stable_id == stable_id
                || (candidate.term == text && candidate.pinyin == pinyin)
        })
    {
        existing.weight = existing.weight.max(weight);
        existing.source_role = LexiconLayerRole::Trusted;
        existing.terms = terms;
        existing.term_pinyin = term_pinyin;
        existing.lexical_coverage = lexical_coverage;
        own.insert(existing.stable_id);
    } else {
        resolution.candidates.push(Candidate {
            stable_id,
            term: text,
            pinyin,
            weight,
            score_kind: first.score_kind,
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage,
            terms,
            term_pinyin,
        });
        own.insert(stable_id);
    }
    resolution.candidates.sort_by(|left, right| {
        right
            .weight
            .total_cmp(&left.weight)
            .then_with(|| left.term.cmp(&right.term))
            .then_with(|| left.stable_id.cmp(&right.stable_id))
    });
    Ok(())
}

fn rerank_personalized_candidates(
    user_data: &UserData,
    whole_input_bytes: usize,
    current_bucket: u32,
    document_context: &str,
    semantic_context_tokens: &[String],
    raw_pinyin: &str,
    candidates: &mut [ProductDecodeCandidate],
) {
    // Preserve the product homepage gate: a weak whole-input dictionary hit that was deliberately
    // placed after escape hatches must not drift back to the first page merely because the
    // personalization store is open. Explicit personal/context evidence may promote it again.
    let first_escape_hatch = candidates
        .iter()
        .position(|choice| choice.consumed_input_bytes != whole_input_bytes)
        .unwrap_or(candidates.len());
    let tiers = candidates
        .iter()
        .enumerate()
        .map(|(index, choice)| {
            let is_whole = choice.consumed_input_bytes == whole_input_bytes;
            let personal_score =
                user_data.candidate_boost_at(choice.candidate.stable_id, current_bucket, false)
                    + user_data.contextual_candidate_boost_with_tokens(
                        current_bucket,
                        document_context,
                        semantic_context_tokens,
                        raw_pinyin,
                        &choice.candidate.term,
                        false,
                    );
            let domain_score = user_data.global_domain_candidate_boost(
                current_bucket,
                &choice.candidate.term,
                false,
            ) + user_data.context_domain_candidate_boost(
                document_context,
                &choice.candidate.term,
                false,
            ) + user_data.context_surface_candidate_boost(
                document_context,
                &choice.candidate.term,
                false,
            );
            let score = personal_score + domain_score;
            let tier = if is_whole && (index < first_escape_hatch || personal_score > 0.0) {
                0_u8
            } else if is_whole {
                2_u8
            } else {
                1_u8
            };
            (choice.candidate.stable_id, (tier, score))
        })
        .collect::<BTreeMap<_, _>>();
    candidates.sort_by(|left, right| {
        let left_tier = tiers
            .get(&left.candidate.stable_id)
            .copied()
            .unwrap_or((1, 0.0));
        let right_tier = tiers
            .get(&right.candidate.stable_id)
            .copied()
            .unwrap_or((1, 0.0));
        left_tier
            .0
            .cmp(&right_tier.0)
            .then_with(|| right_tier.1.total_cmp(&left_tier.1))
    });
}

#[derive(Clone, Copy, Debug)]
struct NextwordEvidence {
    span: u8,
    rank: usize,
    heuristic_score: f64,
}

#[derive(Clone, Copy, Debug)]
struct NextwordMorphologyEvidence {
    prefix_chars: usize,
    rank: usize,
    heuristic_score: f64,
}

fn best_nextword_evidence(
    predictions: &[ProductPrediction],
    candidate: &Candidate,
) -> Option<NextwordEvidence> {
    let mut prefixes = Vec::<(String, u8)>::new();
    let mut prefix = String::new();
    for (index, term) in candidate.terms.iter().take(3).enumerate() {
        prefix.push_str(term);
        if prefix.chars().count() >= 2 {
            prefixes.push((prefix.clone(), u8::try_from(index + 1).unwrap_or(3)));
        }
    }
    predictions
        .iter()
        .filter(|prediction| {
            prediction.term == candidate.term
                || prefixes
                    .iter()
                    .any(|(prefix, span)| prediction.term == *prefix && prediction.span == *span)
        })
        .map(|prediction| NextwordEvidence {
            span: prediction.span,
            rank: prediction.rank,
            heuristic_score: prediction.heuristic_score,
        })
        .min_by(|left, right| {
            left.rank
                .cmp(&right.rank)
                .then_with(|| right.heuristic_score.total_cmp(&left.heuristic_score))
                .then_with(|| left.span.cmp(&right.span))
        })
}

fn best_nextword_morphology_evidence(
    predictions: &[ProductPrediction],
    candidate: &Candidate,
) -> Option<NextwordMorphologyEvidence> {
    let leading = candidate.terms.first()?;
    let leading_chars = leading.chars().collect::<Vec<_>>();
    if !(2..=4).contains(&leading_chars.len()) {
        return None;
    }
    predictions
        .iter()
        .filter(|prediction| prediction.span == 1 && prediction.term != *leading)
        .filter_map(|prediction| {
            let predicted_chars = prediction.term.chars().collect::<Vec<_>>();
            if predicted_chars.len() != leading_chars.len() {
                return None;
            }
            let prefix_chars = leading_chars
                .iter()
                .zip(&predicted_chars)
                .take_while(|(left, right)| left == right)
                .count();
            (prefix_chars > 0).then_some(NextwordMorphologyEvidence {
                prefix_chars,
                rank: prediction.rank,
                heuristic_score: prediction.heuristic_score,
            })
        })
        .max_by(|left, right| {
            left.prefix_chars
                .cmp(&right.prefix_chars)
                .then_with(|| right.rank.cmp(&left.rank))
                .then_with(|| left.heuristic_score.total_cmp(&right.heuristic_score))
        })
}

fn select_nextword_morphology_index(
    predictions: &[ProductPrediction],
    resolution_kind: CandidateResolutionKind,
    whole_input_bytes: usize,
    candidates: &[ProductDecodeCandidate],
) -> Option<usize> {
    let eligible = candidates
        .iter()
        .enumerate()
        .filter(|(_, choice)| choice.consumed_input_bytes == whole_input_bytes)
        .take(MAX_NEXTWORD_RERANK_CANDIDATES)
        .collect::<Vec<_>>();
    let (base_index, base) = *eligible.first()?;
    if base_index != 0 {
        return None;
    }
    let base_log_score = product_candidate_log_score(resolution_kind, &base.candidate);
    let base_evidence = best_nextword_morphology_evidence(predictions, &base.candidate);
    eligible
        .into_iter()
        .skip(1)
        .filter_map(|(index, choice)| {
            let evidence = best_nextword_morphology_evidence(predictions, &choice.candidate)?;
            let base_gap =
                base_log_score - product_candidate_log_score(resolution_kind, &choice.candidate);
            if evidence.rank > 32 || base_gap > MAX_NEXTWORD_BASE_LOG_SCORE_GAP {
                return None;
            }
            let beats_base = base_evidence.is_none_or(|base| {
                evidence.prefix_chars > base.prefix_chars
                    || (evidence.prefix_chars == base.prefix_chars
                        && evidence.rank.saturating_add(MIN_NEXTWORD_RANK_ADVANTAGE) <= base.rank)
            });
            beats_base.then_some((index, evidence))
        })
        .max_by(|left, right| {
            left.1
                .prefix_chars
                .cmp(&right.1.prefix_chars)
                .then_with(|| right.1.rank.cmp(&left.1.rank))
                .then_with(|| left.1.heuristic_score.total_cmp(&right.1.heuristic_score))
        })
        .map(|(index, _)| index)
}

fn product_candidate_log_score(
    _resolution_kind: CandidateResolutionKind,
    candidate: &Candidate,
) -> f64 {
    candidate.base_log_score()
}

fn select_nextword_promotion_index(
    predictions: &[ProductPrediction],
    resolution_kind: CandidateResolutionKind,
    whole_input_bytes: usize,
    candidates: &[ProductDecodeCandidate],
) -> Option<usize> {
    let eligible = candidates
        .iter()
        .enumerate()
        .filter(|(_, choice)| choice.consumed_input_bytes == whole_input_bytes)
        .take(MAX_NEXTWORD_RERANK_CANDIDATES)
        .collect::<Vec<_>>();
    let (base_index, base) = *eligible.first()?;
    if base_index != 0 {
        return None;
    }
    let base_log_score = product_candidate_log_score(resolution_kind, &base.candidate);
    let base_evidence = best_nextword_evidence(predictions, &base.candidate);

    eligible
        .into_iter()
        .skip(1)
        .filter_map(|(index, choice)| {
            let evidence = best_nextword_evidence(predictions, &choice.candidate)?;
            let base_gap =
                base_log_score - product_candidate_log_score(resolution_kind, &choice.candidate);
            if evidence.rank > MAX_NEXTWORD_PROMOTED_RANK
                || base_gap > MAX_NEXTWORD_BASE_LOG_SCORE_GAP
            {
                return None;
            }
            let beats_base = base_evidence.map_or(evidence.rank == 1, |base| {
                evidence.rank.saturating_add(MIN_NEXTWORD_RANK_ADVANTAGE) <= base.rank
            });
            beats_base.then_some((index, evidence))
        })
        .min_by(|left, right| {
            left.1
                .rank
                .cmp(&right.1.rank)
                .then_with(|| right.1.heuristic_score.total_cmp(&left.1.heuristic_score))
                .then_with(|| left.0.cmp(&right.0))
        })
        .map(|(index, _)| index)
}

fn rerank_nextword_candidates(
    runtime: &ProductNextwordRuntime,
    left_context: &str,
    raw_pinyin: &str,
    resolution: &CandidateResolution,
    candidates: &mut Vec<ProductDecodeCandidate>,
) -> bool {
    if left_context.is_empty()
        || resolution.correction_count != 0
        || resolution.kind == CandidateResolutionKind::Completion
        || resolution.consumed_input_bytes != raw_pinyin.len()
        || candidates.len() < 2
    {
        return false;
    }
    let context_tokens = runtime.tokenize_context(left_context);
    if context_tokens.is_empty() {
        return false;
    }
    let predictions = match runtime.predict_all(
        "general",
        &context_tokens,
        NEXTWORD_PREDICTION_LIMIT_PER_SPAN,
    ) {
        Ok(predictions) => predictions,
        Err(error) => {
            if std::env::var_os("CNIME_TRACE_NEXTWORD").as_deref()
                == Some(std::ffi::OsStr::new("1"))
            {
                eprintln!("trace=nextword status=skipped error={error}");
            }
            return false;
        }
    };
    let exact_selected_index = select_nextword_promotion_index(
        &predictions,
        resolution.kind,
        resolution.consumed_input_bytes,
        candidates,
    );
    let morphology_context = ContextFeaturesV2::extract(left_context);
    let morphology_context_is_clean =
        morphology_context.ascii_runs() == 0 && morphology_context.numeric_runs() == 0;
    let calibrated_morphology_index = (exact_selected_index.is_none()
        && morphology_context_is_clean)
        .then(|| {
            select_nextword_morphology_index(
                &predictions,
                resolution.kind,
                resolution.consumed_input_bytes,
                candidates,
            )
        })
        .flatten();
    let direct_morphology_index = calibrated_morphology_index.and_then(|_| {
        runtime
            .continuation_scores(&context_tokens)
            .ok()
            .and_then(|evidence| {
                select_nextword_morphology_index(
                    &evidence,
                    resolution.kind,
                    resolution.consumed_input_bytes,
                    candidates,
                )
            })
    });
    let selected_index = exact_selected_index.or_else(|| {
        let calibrated = calibrated_morphology_index?;
        (direct_morphology_index == Some(calibrated)).then_some(calibrated)
    });
    let tracing =
        std::env::var_os("CNIME_TRACE_NEXTWORD").as_deref() == Some(std::ffi::OsStr::new("1"));
    if tracing {
        let matched = candidates
            .iter()
            .filter(|choice| choice.consumed_input_bytes == resolution.consumed_input_bytes)
            .take(MAX_NEXTWORD_RERANK_CANDIDATES)
            .filter_map(|choice| {
                best_nextword_evidence(&predictions, &choice.candidate).map(|evidence| {
                    format!(
                        "{}:{}:{}:{:.4}",
                        choice.candidate.term,
                        evidence.span,
                        evidence.rank,
                        evidence.heuristic_score
                    )
                })
            })
            .collect::<Vec<_>>();
        println!(
            "trace=nextword status={} context_tokens={} matched={} morphology_calibrated={} morphology_direct={} candidate_terms={}",
            if selected_index.is_some() {
                "selected"
            } else {
                "no-promotion"
            },
            context_tokens.join("|"),
            matched.join("|"),
            calibrated_morphology_index.map_or(0, |index| index + 1),
            direct_morphology_index.map_or(0, |index| index + 1),
            candidates
                .iter()
                .take(MAX_NEXTWORD_RERANK_CANDIDATES)
                .map(|choice| format!(
                    "{}:[{}]",
                    choice.candidate.term,
                    choice.candidate.terms.join("/")
                ))
                .collect::<Vec<_>>()
                .join("|")
        );
    }
    let Some(selected_index) = selected_index else {
        return false;
    };
    let selected = candidates.remove(selected_index);
    if tracing {
        println!(
            "trace=nextword status=promoted context_tokens={} candidate={}",
            context_tokens.join("|"),
            selected.candidate.term
        );
    }
    candidates.insert(0, selected);
    true
}

fn probability_logit(probability: f64) -> f64 {
    let bounded = probability.clamp(1e-9, 1.0 - 1e-9);
    (bounded / (1.0 - bounded)).ln()
}

fn generation_probability(ranker: &FtrlModel, context: &str, pinyin: &str, candidate: &str) -> f64 {
    ranker.score_generation(CandidateGenerationFeatures {
        context,
        raw_pinyin: pinyin,
        candidate,
        base_weight: 1.0,
        base_rank: 1,
        input_mode: "exact",
        correction_kind: "none",
        correction_cost: 0,
        correction_count: 0,
        segment_count: 1,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct HeadBoundaryScore {
    stable_id: u64,
    first_character: char,
    base_index: usize,
    gain: f64,
}

fn rank_head_boundary_candidates(
    ranker: &FtrlModel,
    normalized_context: &str,
    candidates: &[Candidate],
) -> Vec<HeadBoundaryScore> {
    if normalized_context.is_empty() || candidates.len() < 2 {
        return Vec::new();
    }
    let mut scored = candidates
        .iter()
        .take(MAX_HEAD_BOUNDARY_SHADOW_CANDIDATES)
        .enumerate()
        .filter_map(|(base_index, candidate)| {
            let first_character = candidate.term.chars().next()?;
            let mut syllables = candidate.pinyin.split_ascii_whitespace();
            let first_pinyin = syllables.next()?;
            // One-syllable homophones already have dedicated Exact ranking and can contain dozens
            // of characters. This shadow is for sentence/word-chain heads; skipping that unrelated
            // hot path keeps foreground decode latency stable.
            syllables.next()?;
            let gain = ranker.head_boundary_gain(normalized_context, first_pinyin, first_character);
            gain.is_finite().then_some(HeadBoundaryScore {
                stable_id: candidate.stable_id,
                first_character,
                base_index,
                gain,
            })
        })
        .collect::<Vec<_>>();
    if scored
        .iter()
        .map(|score| score.first_character)
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        < 2
    {
        return Vec::new();
    }
    scored.sort_by(|left, right| {
        right
            .gain
            .total_cmp(&left.gain)
            .then_with(|| left.base_index.cmp(&right.base_index))
    });
    scored
}

fn select_head_boundary_promotion(
    candidates: &[Candidate],
    ranked: &[HeadBoundaryScore],
    context_index: Option<&ExactContextIndex>,
    normalized_context: &str,
) -> Option<u64> {
    let base = candidates.first()?;
    let base_score = ranked.iter().find(|score| score.base_index == 0)?;
    let selected_score = ranked.first()?;
    if selected_score.base_index == 0
        || selected_score.base_index > MAX_HEAD_BOUNDARY_PROMOTED_POOL_INDEX
        || selected_score.gain < HEAD_BOUNDARY_MIN_GAIN
        || selected_score.gain - base_score.gain < HEAD_BOUNDARY_MIN_GAIN_ADVANTAGE
    {
        return None;
    }
    let selected = candidates.get(selected_score.base_index)?;
    if base.pinyin != selected.pinyin
        || base.term_pinyin != selected.term_pinyin
        || base.weight - selected.weight > HEAD_BOUNDARY_MAX_BASE_SCORE_GAP
        || !same_surface_after_first_character(&base.term, &selected.term)
        || !context_index?.supports(
            normalized_context,
            &selected_score.first_character.to_string(),
        )
    {
        return None;
    }
    Some(selected.stable_id)
}

fn same_surface_after_first_character(left: &str, right: &str) -> bool {
    let mut left = left.chars();
    let mut right = right.chars();
    left.next().is_some()
        && right.next().is_some()
        && left.clone().next().is_some()
        && right.clone().next().is_some()
        && left.eq(right)
}

#[derive(Clone, Copy, Debug)]
struct ContextualExactGuardEvidence {
    gain: f64,
    guard_probability: f64,
    primary_probability: f64,
}

fn select_contextual_exact_guard_from_evidence(
    candidates: &[Candidate],
    evidence: &[Option<ContextualExactGuardEvidence>],
) -> Option<usize> {
    if candidates.len() < 2 || candidates.len() != evidence.len() {
        return None;
    }
    let base = candidates.first()?;
    let base_evidence = evidence.first().copied().flatten()?;
    let base_log_weight = base.base_log_score();
    candidates
        .iter()
        .zip(evidence)
        .enumerate()
        .skip(1)
        .take(MAX_COMPOSITION_RERANK_CANDIDATES.saturating_sub(1))
        .filter_map(|(index, (candidate, evidence))| {
            let evidence = (*evidence)?;
            let base_gap = (base_log_weight - candidate.base_log_score()).max(0.0);
            if base_gap > f64::from(COMPOSITION_FTRL_MAX_BASE_LOG_SCORE_GAP) {
                return None;
            }
            let score = evidence.gain - COMPOSITION_FTRL_BASE_GAP_PENALTY * base_gap;
            let score_delta = score - base_evidence.gain;
            (evidence.gain.is_finite()
                && score_delta.is_finite()
                && evidence.gain > 0.0
                && evidence.gain > base_evidence.gain
                && evidence.guard_probability > base_evidence.guard_probability
                && evidence.primary_probability > base_evidence.primary_probability
                && score_delta >= COMPOSITION_FTRL_MIN_FUSED_DELTA)
                .then_some((index, score))
        })
        .max_by(|left, right| {
            left.1
                .total_cmp(&right.1)
                .then_with(|| right.0.cmp(&left.0))
        })
        .map(|(index, _)| index)
}

fn select_contextual_exact_guard_candidate(
    primary_ranker: &FtrlModel,
    guard_ranker: &FtrlModel,
    left_context: &str,
    raw_pinyin: &str,
    candidates: &[Candidate],
) -> Option<usize> {
    let base = candidates.first()?;
    if base.source_role != LexiconLayerRole::Trusted
        || !candidate_is_direct_dictionary_term(base)
        || !candidate_reading_matches_raw_pinyin(base, raw_pinyin)
    {
        return None;
    }
    let evidence = candidates
        .iter()
        .map(|candidate| {
            (candidate.source_role == LexiconLayerRole::Trusted
                && candidate_is_direct_dictionary_term(candidate)
                && candidate_reading_matches_raw_pinyin(candidate, raw_pinyin))
            .then(|| {
                let guard_probability =
                    generation_probability(guard_ranker, left_context, raw_pinyin, &candidate.term);
                let guard_prior =
                    generation_probability(guard_ranker, "", raw_pinyin, &candidate.term);
                ContextualExactGuardEvidence {
                    gain: probability_logit(guard_probability) - probability_logit(guard_prior),
                    guard_probability,
                    primary_probability: generation_probability(
                        primary_ranker,
                        left_context,
                        raw_pinyin,
                        &candidate.term,
                    ),
                }
            })
        })
        .collect::<Vec<_>>();
    select_contextual_exact_guard_from_evidence(candidates, &evidence)
}

fn rerank_exact_context(
    ranker: &FtrlModel,
    guard_ranker: Option<&FtrlModel>,
    context_index: Option<&ExactContextIndex>,
    left_context: &str,
    raw_pinyin: &str,
    resolution: &mut CandidateResolution,
) -> bool {
    if left_context.is_empty()
        || resolution.kind != CandidateResolutionKind::Exact
        || resolution.correction_count != 0
        || resolution.candidates.len() < 2
    {
        return false;
    }
    let candidates = resolution
        .candidates
        .iter()
        .map(|candidate| ExactContextCandidate {
            term: &candidate.term,
            base_log_score: candidate.base_log_score(),
        })
        .collect::<Vec<_>>();
    let selected_index = select_exact_context_candidate(
        ranker,
        guard_ranker,
        context_index,
        left_context,
        raw_pinyin,
        &candidates,
    );
    let selected_index = if selected_index > 0 {
        selected_index
    } else {
        guard_ranker
            .and_then(|guard| {
                select_contextual_exact_guard_candidate(
                    ranker,
                    guard,
                    left_context,
                    raw_pinyin,
                    &resolution.candidates,
                )
            })
            .unwrap_or(0)
    };
    if selected_index > 0 {
        let selected = resolution.candidates.remove(selected_index);
        resolution.candidates.insert(0, selected);
        true
    } else {
        false
    }
}

/// Scores only the evidence contributed by a candidate's internal word context.
///
/// Subtracting the empty-context logit removes global word frequency and homophone priors already
/// represented by the lexicon score. This lets `重启 -> 机器` beat `重启 -> 极其` without making
/// `机器` win for every `ji qi` context.
#[cfg(test)]
fn contextual_composition_score(ranker: &FtrlModel, candidate: &Candidate) -> Option<f64> {
    let scores = composition_score_components(ranker, candidate)?;
    Some(scores.best(candidate.term.chars().count() >= 4))
}

#[derive(Clone, Copy, Debug)]
struct CompositionScoreComponents {
    word: f64,
    character: Option<f64>,
}

impl CompositionScoreComponents {
    fn best(self, character_backoff_enabled: bool) -> f64 {
        self.character
            .filter(|_| character_backoff_enabled)
            .map_or(self.word, |character| self.word.max(self.word + character))
    }
}

fn calibrated_composition_delta(
    base: CompositionScoreComponents,
    candidate: CompositionScoreComponents,
    same_term_boundaries: bool,
    same_word_transition_count: bool,
    character_backoff_enabled: bool,
    base_gap: f64,
) -> Option<f64> {
    let evidence_delta = if same_term_boundaries {
        (candidate.word - base.word)
            .max(candidate.best(character_backoff_enabled) - base.best(character_backoff_enabled))
    } else if character_backoff_enabled {
        // Character transitions cover the same emitted sentence regardless of its word
        // boundaries, so they are the invariant evidence for a cross-boundary comparison. Word
        // transitions may assist only when both paths contain the same number of transitions.
        let character_delta = candidate.character? - base.character?;
        if character_delta <= 0.0 {
            return None;
        }
        if same_word_transition_count {
            character_delta.max(candidate.word - base.word)
        } else {
            character_delta
        }
    } else {
        return None;
    };
    Some(evidence_delta - COMPOSITION_FTRL_BASE_GAP_PENALTY * base_gap.max(0.0))
}

fn composition_score_components(
    ranker: &FtrlModel,
    candidate: &Candidate,
) -> Option<CompositionScoreComponents> {
    if candidate.terms.len() < 2
        || candidate.terms.len() != candidate.term_pinyin.len()
        || candidate
            .terms
            .iter()
            .zip(&candidate.term_pinyin)
            .any(|(term, pinyin)| term.is_empty() || pinyin.is_empty())
    {
        return None;
    }
    // External editor context belongs to the calibrated context rankers. This scorer deliberately
    // measures only transitions inside the active composition.
    let mut context = String::new();
    let mut score = 0.0_f64;
    let mut scored_segments = 0_usize;
    for (term, pinyin) in candidate.terms.iter().zip(&candidate.term_pinyin) {
        if !context.is_empty() {
            let contextual = generation_probability(ranker, &context, pinyin, term);
            let prior = generation_probability(ranker, "", pinyin, term);
            let contribution = probability_logit(contextual) - probability_logit(prior);
            score += contribution;
            scored_segments += 1;
        }
        context.push_str(term);
    }
    let word_score = (scored_segments > 0 && score.is_finite()).then_some(score)?;
    let character = contextual_character_score(ranker, candidate);
    (word_score.is_finite() && character.is_none_or(f64::is_finite)).then_some(
        CompositionScoreComponents {
            word: word_score,
            character,
        },
    )
}

fn composition_tail_probability(ranker: &FtrlModel, candidate: &Candidate) -> Option<f64> {
    if candidate.terms.len() < 2 || candidate.terms.len() != candidate.term_pinyin.len() {
        return None;
    }
    let tail_index = candidate.terms.len() - 1;
    let context = candidate.terms[..tail_index].concat();
    let probability = generation_probability(
        ranker,
        &context,
        &candidate.term_pinyin[tail_index],
        &candidate.terms[tail_index],
    );
    probability.is_finite().then_some(probability)
}

fn contextual_character_score(ranker: &FtrlModel, candidate: &Candidate) -> Option<f64> {
    let mut context = String::new();
    let mut score = 0.0_f64;
    let mut scored_characters = 0_usize;
    for (term, reading) in candidate.terms.iter().zip(&candidate.term_pinyin) {
        let characters = term.chars().collect::<Vec<_>>();
        let syllables = reading.split_whitespace().collect::<Vec<_>>();
        if characters.len() != syllables.len() || characters.is_empty() {
            context.push_str(term);
            continue;
        }
        for (character, syllable) in characters.into_iter().zip(syllables) {
            let candidate_character = character.to_string();
            if !context.is_empty() {
                let contextual =
                    generation_probability(ranker, &context, syllable, &candidate_character);
                let prior = generation_probability(ranker, "", syllable, &candidate_character);
                score += probability_logit(contextual) - probability_logit(prior);
                scored_characters += 1;
            }
            context.push(character);
        }
    }
    (scored_characters > 0 && score.is_finite()).then_some(score)
}

fn select_composition_rerank_candidate(
    candidates: &[Candidate],
    scores: &[Option<f64>],
    base_index: usize,
) -> Option<(usize, f64)> {
    let base = candidates.get(base_index)?;
    // Most cross-boundary candidates use the ordinary semantic gate. A bounded dangerous shape
    // needs stronger evidence: consuming a leading single syllable into the first word while
    // splitting a multi-syllable tail down to one syllable (`这|指标 -> 这只|表`). The inverse
    // movement (`清晰|说 -> 请|细说`) is a useful grammatical resegmentation and stays eligible.
    let cross_boundary_selection = scores
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != base_index)
        .filter(|(index, _)| candidates[*index].term_pinyin != base.term_pinyin)
        // Let each word-boundary family enter semantic competition through its strongest decoder
        // representative. Otherwise a noisy transition feature can select a lower-frequency
        // homophone inside the alternate family before that family has even earned the boundary
        // change.
        .filter(|(index, _)| {
            !candidates.iter().enumerate().any(|(other_index, other)| {
                other_index != *index
                    && other.term_pinyin == candidates[*index].term_pinyin
                    && (other.weight > candidates[*index].weight
                        || (other.weight == candidates[*index].weight && other_index < *index))
            })
        })
        .filter_map(|(index, score)| {
            let score = (*score)?;
            let minimum_score =
                if short_cross_boundary_requires_strong_evidence(&candidates[index], base) {
                    COMPOSITION_FTRL_MIN_CROSS_BOUNDARY_PRIORITY_DELTA
                } else {
                    COMPOSITION_FTRL_MIN_FUSED_DELTA
                };
            (score >= minimum_score).then_some((index, score))
        })
        .max_by(|left, right| {
            left.1
                .total_cmp(&right.1)
                .then_with(|| right.0.cmp(&left.0))
        });
    let same_boundary_selection = scores
        .iter()
        .enumerate()
        .filter(|(index, _)| candidates[*index].term_pinyin == base.term_pinyin)
        .filter_map(|(index, score)| score.map(|score| (index, score)))
        .max_by(|left, right| {
            left.1
                .total_cmp(&right.1)
                .then_with(|| right.0.cmp(&left.0))
        });
    cross_boundary_selection.or(same_boundary_selection)
}

fn association_supported_same_head_alternate(
    candidate: &Candidate,
    base: &Candidate,
    candidate_components: CompositionScoreComponents,
    base_components: CompositionScoreComponents,
    has_alternate_boundary_support: bool,
) -> Option<f64> {
    if !same_head_association_shape(candidate, base, has_alternate_boundary_support) {
        return None;
    }
    let relation_delta = candidate_components.word - base_components.word;
    (candidate_components.word > 0.0
        && relation_delta.is_finite()
        && relation_delta >= COMPOSITION_FTRL_MIN_FUSED_DELTA)
        .then_some(relation_delta)
}

fn association_supported_homepage_head_candidate(
    candidate: &Candidate,
    base: &Candidate,
    components: CompositionScoreComponents,
    raw_pinyin: &str,
) -> Option<f64> {
    let base_gap = base.weight - candidate.weight;
    let same_leading_head_substitution = candidate.term_pinyin == base.term_pinyin
        && candidate.terms.len() == base.terms.len()
        // This escape hatch is only for a single-syllable head followed by one intact lexical
        // predicate (`踢|不平`). Longer sentence chains already have contextual boundary ranking;
        // admitting their head homophones here would reintroduce surfaces such as
        // `着|候选词|进行` merely because a later transition is frequent.
        && candidate.terms.len() == 2
        && candidate.terms[0] != base.terms[0]
        && candidate.terms[0].chars().count() == 1
        && base.terms[0].chars().count() == 1
        && candidate.terms[1..] == base.terms[1..];
    (candidate.stable_id != base.stable_id
        && candidate.term != base.term
        && candidate.source_role == LexiconLayerRole::Trusted
        && same_leading_head_substitution
        && decoded_candidate_is_coherent(candidate)
        && candidate_reading_matches_raw_pinyin(candidate, raw_pinyin)
        && base_gap.is_finite()
        && base_gap >= 0.0
        && base_gap <= MAX_PRODUCT_ASSOCIATION_HOMEPAGE_BASE_LOG_SCORE_GAP
        && components.word.is_finite()
        && components.word >= COMPOSITION_FTRL_MIN_FUSED_DELTA)
        .then_some(components.word)
}

fn association_supported_homepage_head_candidates(
    ranker: &FtrlModel,
    resolution: &CandidateResolution,
    raw_pinyin: &str,
    protected_base_id: Option<u64>,
) -> Vec<u64> {
    let Some(base) = protected_base_id
        .and_then(|stable_id| {
            resolution
                .candidates
                .iter()
                .find(|candidate| candidate.stable_id == stable_id)
        })
        .or_else(|| resolution.candidates.first())
    else {
        return Vec::new();
    };
    let mut supported = resolution
        .candidates
        .iter()
        .enumerate()
        .filter_map(|(index, candidate)| {
            association_supported_homepage_head_candidate(
                candidate,
                base,
                composition_score_components(ranker, candidate)?,
                raw_pinyin,
            )
            .map(|score| (candidate.stable_id, score, index))
        })
        .collect::<Vec<_>>();
    supported.sort_by(|left, right| {
        right
            .1
            .total_cmp(&left.1)
            .then_with(|| left.2.cmp(&right.2))
    });
    supported.truncate(MAX_PRODUCT_ASSOCIATION_HOMEPAGE_CANDIDATES);
    supported
        .into_iter()
        .map(|(stable_id, _, _)| stable_id)
        .collect()
}

fn note_primary_ids(seen: &mut HashSet<u64>, candidates: &[ProductDecodeCandidate]) {
    seen.extend(candidates.iter().map(|choice| choice.candidate.stable_id));
}

fn primary_identity(candidates: &[ProductDecodeCandidate]) -> Option<(u64, usize)> {
    candidates
        .first()
        .map(|choice| (choice.candidate.stable_id, choice.consumed_input_bytes))
}

/// Pinyin-to-character scoring for one decision. A failed run is reported and the candidates stay
/// unscored.
struct P2cAdapter(&'static Mutex<ime_model_ort::PinyinToCharacterModel>);

impl language_decision::P2cScorer for P2cAdapter {
    fn score(
        &self,
        context: &str,
        syllables: &[&str],
        candidates: &[&str],
    ) -> Option<Vec<(f64, usize)>> {
        let mut model = self.0.lock().ok()?;
        if !model.knows_syllables(syllables) {
            return None;
        }
        match model.score(context, syllables, candidates) {
            Ok(values) => Some(
                values
                    .into_iter()
                    .map(|value| (f64::from(value.log_probability), value.floored))
                    .collect(),
            ),
            Err(error) => {
                eprintln!("primary_p2c_error={error}");
                None
            }
        }
    }

    fn score_reverse(
        &self,
        context: &str,
        syllables: &[&str],
        candidates: &[&str],
    ) -> Option<Vec<(f64, usize)>> {
        let mut model = self.0.lock().ok()?;
        if !model.knows_syllables(syllables) {
            return None;
        }
        match model.score_reverse(context, syllables, candidates) {
            Ok(values) => values.map(|values| {
                values
                    .into_iter()
                    .map(|value| (f64::from(value.log_probability), value.floored))
                    .collect()
            }),
            Err(error) => {
                eprintln!("primary_p2c_r2l_error={error}");
                None
            }
        }
    }

    fn knows_characters(&self, text: &str) -> bool {
        self.0
            .lock()
            .is_ok_and(|model| model.knows_characters(text))
    }

    fn lattice(&self, context: &str, syllables: &[&str]) -> Option<language_decision::Lattice> {
        let mut model = self.0.lock().ok()?;
        if !model.knows_syllables(syllables) {
            return None;
        }
        match model.lattice(context, syllables) {
            Ok(lattice) => lattice.map(|positions| {
                positions
                    .into_iter()
                    .map(|choices| {
                        choices
                            .into_iter()
                            .map(|(character, value)| (character, f64::from(value)))
                            .collect()
                    })
                    .collect()
            }),
            Err(error) => {
                eprintln!("primary_p2c_lattice_error={error}");
                None
            }
        }
    }
}

/// Neural scoring for one decision. A failed run is reported and the decision falls back to the
/// n-gram-only parameters for that request.
struct NeuralAdapter(&'static Mutex<ime_model_ort::NeuralLanguageModel>);

impl language_decision::NeuralScorer for NeuralAdapter {
    fn score(&self, context: &str, candidates: &[&str], context_tokens: usize) -> Option<Vec<f64>> {
        let mut model = self.0.lock().ok()?;
        match model.score(context, candidates, context_tokens) {
            Ok(values) => Some(values.into_iter().map(f64::from).collect()),
            Err(error) => {
                eprintln!("primary_neural_error={error}");
                None
            }
        }
    }
}

struct PlausibilityAdapter(&'static Mutex<ime_model_ort::PhrasePlausibilityModel>);

impl language_decision::PlausibilityScorer for PlausibilityAdapter {
    fn score(
        &self,
        context: &str,
        items: &[ime_model_ort::PhrasePlausibilityItem<'_>],
    ) -> Option<Vec<f64>> {
        let mut model = self.0.lock().ok()?;
        match model.score(context, items) {
            Ok(values) => Some(values.into_iter().map(f64::from).collect()),
            Err(error) => {
                eprintln!("phrase_plausibility_error={error}");
                None
            }
        }
    }
}

/// Decision parameters of this request and whether the enhanced (neural) model takes part. The
/// enhanced model follows the user's switch, on by default; when off the base model decides alone.
fn active_decision_parameters() -> (language_decision::Parameters, bool) {
    let enhanced = PRIMARY_NEURAL.get().is_some()
        && (PRIMARY_NEURAL_FORCED.load(std::sync::atomic::Ordering::Relaxed)
            || (ime_preferences_windows::active()
                && ime_preferences_windows::current()
                    .preferences
                    .general
                    .enhanced_model));
    let parameters = if enhanced {
        &LANGUAGE_DECISION_PARAMETERS
    } else {
        &BASE_DECISION_PARAMETERS
    }
    .get()
    .copied()
    .unwrap_or(language_decision::DEFAULT_PARAMETERS);
    (parameters, enhanced)
}

/// Rows on one candidate page: the user's setting, and five rows where no settings apply (a test
/// endpoint).
fn candidate_page_size() -> usize {
    if ime_preferences_windows::active() {
        usize::from(
            ime_preferences_windows::current()
                .preferences
                .appearance
                .page_size,
        )
    } else {
        5
    }
}

/// Complete alternatives are trimmed and ordered on the decision scale (alternative_window.rs).
/// Runs after the personal ranking, so the first and the user's learned candidates stay;
/// `evidence` holds the candidates an earlier evidence layer inserted and `ranker` the decision
/// ranker's judgement of this request, when the decision kept it for this layer: the composed rows
/// it scores far below the first move to the second candidate page (docs/146).
#[allow(clippy::too_many_arguments)]
fn apply_alternative_window(
    model: &character_language::CharacterLanguageModel,
    lexicon: &Lexicon,
    raw_pinyin: &str,
    context: &str,
    converted_prefix: &str,
    exact_resolution: bool,
    fallback: Option<u64>,
    evidence: &HashSet<u64>,
    learned: impl Fn(&Candidate) -> bool,
    ranker: Option<&language_decision::RankerView>,
    product_limit: usize,
    request_id: u64,
    primary: &mut Vec<ProductDecodeCandidate>,
) -> Result<(), Box<dyn Error>> {
    let (parameters, _) = active_decision_parameters();
    let tracing = std::env::var_os("CNIME_TRACE_LANGUAGE_DECISION").as_deref()
        == Some(std::ffi::OsStr::new("1"));
    if parameters.alternative_window.is_none()
        && parameters.composition_limit.is_none()
        && parameters.composition_ranker.is_none()
        && parameters.word_window.is_none()
        && parameters.alternative_order.is_none()
        && parameters.character_order.is_none()
        && !tracing
    {
        return Ok(());
    }
    let minimum_syllables = lexicon
        .segment(raw_pinyin, ime_lexicon::MAX_SEGMENTATION_PATHS)
        .ok()
        .and_then(|paths| paths.iter().map(Vec::len).min())
        .unwrap_or(0);
    let request = language_decision::Request {
        lexicon,
        raw_pinyin,
        context,
        exact_resolution,
        minimum_syllables,
        product_limit,
    };
    let scorer = character_language::RequestContinuationScorer::new(model);
    let mut trace = String::new();
    let outcome = alternative_window::organize_complete_alternatives(
        &request,
        &scorer,
        primary,
        &parameters,
        fallback,
        evidence,
        learned,
        converted_prefix,
        ranker.map(|ranker| alternative_window::Confidence {
            ranker,
            page_size: candidate_page_size(),
        }),
        tracing.then_some(&mut trace),
    )?;
    if tracing && !trace.is_empty() {
        println!("trace=alternative_window request_id={request_id} {trace}");
    }
    if !outcome.removed.is_empty()
        || !outcome.later.is_empty()
        || !outcome.moved.is_empty()
        || outcome.ordered > 0
    {
        println!(
            "primary_alternative_window request_id={request_id} removed={} later={} moved={} ordered={}",
            outcome.removed.len(),
            outcome.later.len(),
            outcome.moved.len(),
            outcome.ordered
        );
    }
    Ok(())
}

/// The Han text right of the caret chooses among the complete rows (right_context.rs). `context`
/// is everything left of the rows. Returns whether the first changed.
#[allow(clippy::too_many_arguments)]
fn apply_right_context(
    model: &character_language::CharacterLanguageModel,
    lexicon: &Lexicon,
    raw_pinyin: &str,
    context: &str,
    document_right_context: &str,
    exact_resolution: bool,
    product_limit: usize,
    request_id: u64,
    primary: &mut [ProductDecodeCandidate],
) -> Result<bool, Box<dyn Error>> {
    let (parameters, enhanced) = active_decision_parameters();
    if parameters.right_context.is_none() || right_context::head(document_right_context).is_empty()
    {
        return Ok(false);
    }
    let minimum_syllables = lexicon
        .segment(raw_pinyin, ime_lexicon::MAX_SEGMENTATION_PATHS)
        .ok()
        .and_then(|paths| paths.iter().map(Vec::len).min())
        .unwrap_or(0);
    let request = language_decision::Request {
        lexicon,
        raw_pinyin,
        context,
        exact_resolution,
        minimum_syllables,
        product_limit,
    };
    let scorer = character_language::RequestContinuationScorer::new(model);
    let neural = PRIMARY_NEURAL.get().filter(|_| enhanced).map(NeuralAdapter);
    let tracing = std::env::var_os("CNIME_TRACE_LANGUAGE_DECISION").as_deref()
        == Some(std::ffi::OsStr::new("1"));
    let mut trace = String::new();
    let promoted = right_context::promote(
        &request,
        &scorer,
        neural
            .as_ref()
            .map(|adapter| adapter as &dyn language_decision::NeuralScorer),
        &parameters,
        document_right_context,
        primary,
        tracing.then_some(&mut trace),
    )?;
    if tracing && !trace.is_empty() {
        println!("trace=right_context request_id={request_id} {trace}");
    }
    Ok(promoted)
}

/// Language-model decision for complete primary candidates. Candidates that an earlier
/// admission layer removed from this request are vetoed and cannot be recalled again.
/// Returns whether the one-syllable rule chose the first from the context (docs/130) or the held
/// word-list rule chose it from the decision scale (docs/132), and the decision ranker's judgement
/// for the alternative window (docs/146).
#[allow(clippy::too_many_arguments)]
fn apply_primary_language_decision(
    model: &character_language::CharacterLanguageModel,
    lexicon: &Lexicon,
    raw_pinyin: &str,
    context: &str,
    converted_prefix: &str,
    baseline: &CandidateResolution,
    recall: &[Candidate],
    seen_ids: &HashSet<u64>,
    locks: language_decision::Locks,
    product_limit: usize,
    request_id: u64,
    primary: &mut Vec<ProductDecodeCandidate>,
) -> Result<(bool, Option<language_decision::RankerView>), Box<dyn Error>> {
    let (parameters, enhanced) = active_decision_parameters();
    let vetoed = seen_ids
        .iter()
        .copied()
        .filter(|id| {
            !primary
                .iter()
                .any(|choice| choice.candidate.stable_id == *id)
        })
        .collect::<HashSet<_>>();
    let minimum_syllables = lexicon
        .segment(raw_pinyin, ime_lexicon::MAX_SEGMENTATION_PATHS)
        .ok()
        .and_then(|paths| paths.iter().map(Vec::len).min())
        .unwrap_or(0);
    let exact_resolution = baseline.kind == CandidateResolutionKind::Exact
        && !(EXACT_POOLS.load(std::sync::atomic::Ordering::Relaxed)
            && language_decision::context_has_han_tail(context));
    let request = language_decision::Request {
        lexicon,
        raw_pinyin,
        context,
        exact_resolution,
        minimum_syllables,
        product_limit,
    };
    let scorer = character_language::RequestContinuationScorer::new(model);
    let syllables = baseline
        .candidates
        .first()
        .filter(|candidate| candidate_reading_matches_raw_pinyin(candidate, raw_pinyin))
        .map(|candidate| {
            candidate
                .pinyin
                .split_ascii_whitespace()
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let guided = if !exact_resolution {
        language_decision::guided_recall(&request, &scorer, &syllables, &parameters)?
    } else {
        Vec::new()
    };
    let tracing = std::env::var_os("CNIME_TRACE_LANGUAGE_DECISION").as_deref()
        == Some(std::ffi::OsStr::new("1"));
    let mut trace = String::new();
    let neural = PRIMARY_NEURAL.get().filter(|_| enhanced).map(NeuralAdapter);
    // The parameters decide whether the model takes part (`p2c_top_k`), in either mode.
    let p2c = PRIMARY_P2C.get().map(P2cAdapter);
    let plausibility = PHRASE_PLAUSIBILITY.get().map(PlausibilityAdapter);
    let decision = language_decision::decide_yielding_with_plausibility(
        &request,
        &scorer,
        primary,
        recall,
        &guided,
        |open| language_decision::guided_recall(open, &scorer, &syllables, &parameters),
        &vetoed,
        locks,
        &parameters,
        neural
            .as_ref()
            .map(|adapter| adapter as &dyn language_decision::NeuralScorer),
        p2c.as_ref()
            .map(|adapter| adapter as &dyn language_decision::P2cScorer),
        plausibility
            .as_ref()
            .map(|adapter| adapter as &dyn language_decision::PlausibilityScorer),
        converted_prefix,
        tracing.then_some(&mut trace),
    )?;
    if tracing && !trace.is_empty() {
        println!("trace=language_decision request_id={request_id} {trace}");
    }
    if decision.changed() {
        println!(
            "primary_language_decision request_id={request_id} promoted={} admitted={} dropped={}",
            decision.promoted.is_some(),
            decision.admitted.len(),
            decision.dropped.len()
        );
    }
    Ok((
        decision.single_syllable || decision.held_exact,
        decision.ranker,
    ))
}

fn organize_decoded_product_homepage(
    candidates: &mut Vec<ProductDecodeCandidate>,
    full_consumed_input_bytes: usize,
    association_homepage_candidate_ids: &[u64],
) {
    let mut complete = Vec::<ProductDecodeCandidate>::new();
    let mut partial = Vec::<ProductDecodeCandidate>::new();
    for candidate in std::mem::take(candidates) {
        if candidate.consumed_input_bytes == full_consumed_input_bytes {
            complete.push(candidate);
        } else {
            partial.push(candidate);
        }
    }

    let mut organized = Vec::<ProductDecodeCandidate>::with_capacity(
        MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES + partial.len(),
    );
    if !complete.is_empty() {
        organized.push(complete.remove(0));
    }
    for stable_id in association_homepage_candidate_ids {
        if organized.len() == MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES {
            break;
        }
        if let Some(index) = complete
            .iter()
            .position(|candidate| candidate.candidate.stable_id == *stable_id)
        {
            organized.push(complete.remove(index));
        }
    }
    for candidate in complete {
        if organized.len() == MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES {
            break;
        }
        organized.push(candidate);
    }
    organized.extend(partial);
    *candidates = organized;
}

fn same_head_association_shape(
    candidate: &Candidate,
    base: &Candidate,
    has_alternate_boundary_support: bool,
) -> bool {
    has_alternate_boundary_support
        && candidate.stable_id != base.stable_id
        && candidate.term != base.term
        && candidate.source_role == LexiconLayerRole::Trusted
        && base.source_role == LexiconLayerRole::Trusted
        && candidate.terms.len() == 2
        && base.terms.len() == 2
        && candidate.term_pinyin.len() == 2
        && candidate.term_pinyin == base.term_pinyin
        && candidate.terms[0] == base.terms[0]
        && candidate.term_pinyin[0].split_ascii_whitespace().count() == 1
        && candidate.term_pinyin[1].split_ascii_whitespace().count() >= 2
        && lexical_coverage_is_not_worse(candidate, base)
        && base.weight - candidate.weight
            <= COMPOSITION_FTRL_MAX_ALTERNATE_BOUNDARY_BASE_LOG_SCORE_GAP
}

fn short_cross_boundary_consumes_leading_singleton(
    candidate: &Candidate,
    base: &Candidate,
) -> bool {
    candidate.lexical_coverage.total_syllables <= 4
        && candidate.term_pinyin.len() == 2
        && base.term_pinyin.len() == 2
        && base.term_pinyin[0].split_ascii_whitespace().count() == 1
        && base.term_pinyin[1].split_ascii_whitespace().count() >= 2
        && candidate.term_pinyin[0].split_ascii_whitespace().count() >= 2
        && candidate.term_pinyin[1].split_ascii_whitespace().count() == 1
}

fn short_cross_boundary_requires_strong_evidence(candidate: &Candidate, base: &Candidate) -> bool {
    short_cross_boundary_consumes_leading_singleton(candidate, base)
        || (candidate.lexical_coverage.total_syllables <= 4
            && candidate.term_pinyin.len() == 2
            && base.term_pinyin.len() == 2
            && base.term_pinyin[0].split_ascii_whitespace().count() >= 2
            && base.term_pinyin[1].split_ascii_whitespace().count() == 1
            && candidate.term_pinyin[0].split_ascii_whitespace().count() == 1
            && candidate.term_pinyin[1].split_ascii_whitespace().count() >= 2
            && base.weight - candidate.weight <= COMPOSITION_FTRL_MAX_BASE_LOG_SCORE_GAP)
}

fn composition_rerank_base_index(candidates: &[Candidate]) -> usize {
    if let Some(index) = candidates
        .iter()
        .position(decoded_candidate_has_grammatical_frame)
    {
        return index;
    }
    if let Some(index) = candidates
        .iter()
        .position(decoded_candidate_has_repeated_progressive_frame)
    {
        return index;
    }
    if let Some(index) = candidates
        .iter()
        .take(MAX_COMPOSITION_FULL_COVERAGE_ANCHOR_RANK)
        .position(decoded_candidate_has_productive_suffix_frame)
    {
        let productive = &candidates[index];
        if let Some(complete_index) = candidates
            .iter()
            .take(MAX_COMPOSITION_FULL_COVERAGE_ANCHOR_RANK)
            .position(|candidate| {
                decoded_candidate_is_less_fragmented_complete_chain(candidate, productive)
            })
        {
            return complete_index;
        }
        return index;
    }
    // A long decoder Top-1 with at least 4/5 lexical coverage already has enough structural
    // evidence to anchor its leading character. Searching deeper for any fully covered path can
    // otherwise replace `全|选拔|出来` with an unrelated homophone family merely because every
    // syllable in that alternative happens to belong to a dictionary word.
    if candidates.first().is_some_and(|candidate| {
        candidate.lexical_coverage.total_syllables > 4
            && decoded_candidate_has_strong_lexical_coverage(candidate)
    }) {
        return 0;
    }
    let minimum_syllables = candidates
        .iter()
        .map(|candidate| candidate.lexical_coverage.total_syllables)
        .filter(|syllables| *syllables > 0)
        .min()
        .unwrap_or_default();
    candidates
        .iter()
        .take(MAX_COMPOSITION_FULL_COVERAGE_ANCHOR_RANK)
        .position(|candidate| {
            let coverage = candidate.lexical_coverage;
            coverage.total_syllables == minimum_syllables
                && coverage.covered_syllables == coverage.total_syllables
        })
        .or_else(|| {
            candidates.iter().position(|candidate| {
                candidate.lexical_coverage.total_syllables == minimum_syllables
                    && decoded_candidate_is_coherent(candidate)
            })
        })
        .or_else(|| candidates.iter().position(decoded_candidate_is_coherent))
        .unwrap_or(0)
}

#[cfg(test)]
fn rerank_decoded_compositions(
    ranker: &FtrlModel,
    resolution: &mut CandidateResolution,
) -> Option<u64> {
    rerank_decoded_compositions_with_association_support(ranker, resolution, &[], &[])
}

fn rerank_decoded_compositions_with_association_support(
    ranker: &FtrlModel,
    resolution: &mut CandidateResolution,
    association_backed_candidate_ids: &[u64],
    pairwise_recall_candidate_ids: &[u64],
) -> Option<u64> {
    if resolution.kind != CandidateResolutionKind::Decoded
        || resolution.correction_count != 0
        || resolution.candidates.len() < 2
    {
        return None;
    }
    // A score-only decoder Top-1 can be a locally frequent but weakly covered word salad. Preserve
    // a bounded closed-class grammatical frame first. Otherwise, within the least-fragmented
    // syllable path, prefer a head-window fully covered sentence as the semantic anchor, then fall
    // back to its first coherent partial-coverage sentence. This avoids both a wrong lexical
    // prefix and a deep or longer alternative segmentation that only looks complete.
    let structural_index = composition_rerank_base_index(&resolution.candidates);
    // Coverage or a terminal particle alone cannot establish a much weaker, more fragmented
    // syllable reading as the reference for later comparisons. Same-reading lexical anchors
    // retain their existing structural protections.
    let base_index = if structural_choice_is_bounded(
        &resolution.candidates[structural_index],
        resolution.candidates.first(),
    ) {
        structural_index
    } else {
        0
    };
    let base = &resolution.candidates[base_index];
    let components = resolution
        .candidates
        .iter()
        .enumerate()
        .map(|(index, candidate)| {
            let same_term_boundaries = candidate.term_pinyin == base.term_pinyin;
            let has_alternate_boundary_support =
                association_backed_candidate_ids.contains(&candidate.stable_id);
            let has_pairwise_recall_support = decoded_candidate_allows_pairwise_recall(base)
                && pairwise_recall_candidate_ids.contains(&candidate.stable_id)
                && is_same_boundary_pairwise_term_substitution(candidate, base);
            let max_base_gap = if has_pairwise_recall_support {
                COMPOSITION_FTRL_MAX_PAIRWISE_RECALL_BASE_LOG_SCORE_GAP
            } else if same_head_association_shape(candidate, base, has_alternate_boundary_support)
                || (!same_term_boundaries
                    && ((decoded_candidate_has_boundary_evidence(candidate)
                        && lexical_coverage_is_not_worse(candidate, base))
                        || decoded_candidate_has_grammatical_frame(candidate)))
            {
                COMPOSITION_FTRL_MAX_ALTERNATE_BOUNDARY_BASE_LOG_SCORE_GAP
            } else {
                COMPOSITION_FTRL_MAX_BASE_LOG_SCORE_GAP
            };
            if (index >= MAX_COMPOSITION_RERANK_CANDIDATES
                && index != base_index
                && !has_pairwise_recall_support)
                || base.weight - candidate.weight > max_base_gap
                // A semantic model may assign a large transition gain to a fluent-looking
                // fragment chain even when it came from splitting one complete syllable
                // (`mao` -> `ma o`). Do not let a longer zero-edit segmentation with weaker
                // lexical coverage displace the intact path. A real split such as `xi an` is
                // still eligible when its dictionary-backed coverage is at least as strong.
                || decoded_candidate_has_weaker_fragmented_syllable_path(candidate, base)
                || decoded_candidate_folds_particle_after_splitting_word(candidate, base)
                // A one-character homophone substitution inside otherwise identical term
                // boundaries has no segmentation evidence for the model to add. Preserve the
                // decoder's stronger prior (`之前|有|选项` over `之前|又|选项`, and likewise at
                // the tail) instead of letting a noisy transition feature reverse it.
                || (index != base_index
                    && base.weight > candidate.weight
                    && (is_same_boundary_single_character_substitution(candidate, base)
                        || is_same_boundary_leading_lexical_substitution(candidate, base)))
                || (candidate.lexical_coverage.covered_syllables
                    < base.lexical_coverage.covered_syllables
                    && !decoded_candidate_has_grammatical_frame(candidate))
                || (index != base_index
                    && decoded_candidate_has_productive_suffix_frame(base)
                    && !decoded_candidate_has_productive_suffix_frame(candidate))
                // Sentence particles are productive only at the active composition boundary.
                // Once more pinyin follows, a path such as `全选|吧|出来` is not a grammatical
                // alternative to `全|选拔|出来`, regardless of its learned transition score.
                || decoded_candidate_has_nonterminal_sentence_particle(candidate)
                || (!same_term_boundaries && !preserves_long_leading_anchor(base, candidate))
            {
                None
            } else {
                composition_score_components(ranker, candidate)
            }
        })
        .collect::<Vec<_>>();
    let base_components = components.get(base_index).copied().flatten()?;
    let character_backoff_enabled = base.term.chars().count() >= 3;
    let scores = resolution
        .candidates
        .iter()
        .zip(&components)
        .map(|(candidate, components)| {
            let components = components.as_ref()?;
            let base_gap = f64::from((base.weight - candidate.weight).max(0.0));
            calibrated_composition_delta(
                base_components,
                *components,
                candidate.term_pinyin == base.term_pinyin,
                candidate.terms.len() == base.terms.len(),
                character_backoff_enabled,
                base_gap,
            )
        })
        .collect::<Vec<_>>();
    // When two candidates preserve the same leading word and pinyin boundary, raw decoder scores
    // mostly reflect standalone tail frequency. Use the composition model's conditional lift to
    // recover a tail that is specifically associated with that head. This is deliberately bounded
    // to a trusted one-syllable head plus a multi-syllable tail, so the learned relation improves
    // ordinary phrases without opening a general low-frequency homophone override.
    let associated_same_head_selection = resolution
        .candidates
        .iter()
        .zip(&components)
        .enumerate()
        .filter(|(index, _)| *index != base_index)
        .filter_map(|(index, (candidate, components))| {
            association_supported_same_head_alternate(
                candidate,
                base,
                (*components)?,
                base_components,
                association_backed_candidate_ids.contains(&candidate.stable_id),
            )
            .map(|score| (index, score))
        })
        .max_by(|left, right| {
            left.1
                .total_cmp(&right.1)
                .then_with(|| right.0.cmp(&left.0))
        });
    let mut pairwise_tail_candidates = resolution
        .candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            decoded_candidate_allows_pairwise_recall(base)
                && pairwise_recall_candidate_ids.contains(&candidate.stable_id)
                && is_same_boundary_pairwise_term_substitution(candidate, base)
        })
        .filter_map(|(index, candidate)| {
            let score = scores.get(index).copied().flatten()?;
            (score >= COMPOSITION_FTRL_MIN_FUSED_DELTA).then(|| {
                composition_tail_probability(ranker, candidate)
                    .map(|tail_probability| (index, score, tail_probability))
            })?
        })
        .collect::<Vec<_>>();
    pairwise_tail_candidates.sort_by(|left, right| {
        right
            .2
            .total_cmp(&left.2)
            .then_with(|| right.1.total_cmp(&left.1))
            .then_with(|| left.0.cmp(&right.0))
    });
    let pairwise_tail_selection = pairwise_tail_candidates.first().and_then(|best| {
        let runner_up = pairwise_tail_candidates
            .get(1)
            .map_or(0.0, |candidate| candidate.2);
        (best.2 >= COMPOSITION_PAIRWISE_TAIL_MIN_PROBABILITY
            && best.2 - runner_up >= COMPOSITION_PAIRWISE_TAIL_MIN_MARGIN)
            .then_some((best.0, best.1))
    });
    if std::env::var_os("CNIME_TRACE_COMPOSITION").as_deref() == Some(std::ffi::OsStr::new("1")) {
        for (candidate, score) in resolution.candidates.iter().zip(&scores) {
            let pairwise = pairwise_recall_candidate_ids.contains(&candidate.stable_id);
            let tail_probability = pairwise
                .then(|| composition_tail_probability(ranker, candidate))
                .flatten();
            println!(
                "trace=composition candidate={} terms={} readings={} base_score={:.6} fused_delta={} pairwise={} tail_probability={}",
                candidate.term,
                candidate.terms.join("|"),
                candidate.term_pinyin.join("|"),
                candidate.weight,
                score.map_or_else(|| "excluded".to_owned(), |value| format!("{value:.6}")),
                pairwise,
                tail_probability.map_or_else(|| "none".to_owned(), |value| format!("{value:.6}")),
            );
        }
    }
    // A strong cross-boundary path represents evidence unavailable inside the decoder's original
    // boundary family. Prefer that path before comparing same-boundary homophones; otherwise a
    // locally plausible tail (for example `次`) can mask a coherent alternate phrase (`一个词`).
    let calibrated_selection =
        select_composition_rerank_candidate(&resolution.candidates, &scores, base_index);
    let (mut selected_index, selected_score) = if let Some(pairwise) = pairwise_tail_selection {
        pairwise
    } else {
        match (associated_same_head_selection, calibrated_selection) {
            (Some(_associated), Some(calibrated))
                if calibrated.0 != base_index
                    && calibrated.1 >= COMPOSITION_FTRL_MIN_CROSS_BOUNDARY_PRIORITY_DELTA =>
            {
                calibrated
            }
            (Some(associated), _) => associated,
            (None, Some(calibrated)) => calibrated,
            (None, None) => (base_index, 0.0),
        }
    };
    let promotes_semantic_alternate = selected_index != base_index
        && selected_index > 0
        && selected_score >= COMPOSITION_FTRL_MIN_FUSED_DELTA;
    if selected_index != base_index && !promotes_semantic_alternate {
        selected_index = base_index;
    }
    let promotes_quality_anchor = selected_index == base_index && base_index > 0;
    if promotes_quality_anchor || promotes_semantic_alternate {
        let stable_id = resolution.candidates[selected_index].stable_id;
        let selected = resolution.candidates.remove(selected_index);
        resolution.candidates.insert(0, selected);
        Some(stable_id)
    } else {
        None
    }
}

fn rerank_corrected_generation(
    ranker: &FtrlModel,
    left_context: &str,
    raw_pinyin: &str,
    resolution: &mut CandidateResolution,
) {
    if resolution.correction_count == 0 || resolution.candidates.len() < 2 {
        return;
    }
    let Some(correction) = resolution.correction.as_ref() else {
        return;
    };
    if is_repeated_letter_fast_correction(correction) {
        return;
    }
    let (input_mode, correction_kind) = match correction.kind {
        CorrectionKind::KeyboardNeighbor => ("typo", "keyboard-neighbor"),
        CorrectionKind::TransposedLetters => ("typo", "transposition"),
        CorrectionKind::MissingLetter => ("typo", "missing-letter"),
        CorrectionKind::ExtraLetter => ("typo", "extra-letter"),
        CorrectionKind::FuzzyInitial => ("correction", "fuzzy-initial"),
        CorrectionKind::FuzzyFinal => ("correction", "fuzzy-final"),
    };
    let decoded_log_scores = resolution
        .candidates
        .iter()
        .any(|candidate| candidate.weight < 0.0);
    let maximum_log_score = resolution
        .candidates
        .iter()
        .map(|candidate| candidate.weight)
        .fold(f32::NEG_INFINITY, f32::max);
    let correction_cost = resolution.correction_cost;
    let correction_count = resolution.correction_count;
    let scored = resolution
        .candidates
        .iter()
        .enumerate()
        .map(|(base_index, candidate)| {
            let base_weight = if decoded_log_scores {
                (candidate.weight - maximum_log_score).exp()
            } else {
                candidate.weight
            };
            ranker.score_generation(CandidateGenerationFeatures {
                context: left_context,
                raw_pinyin,
                candidate: &candidate.term,
                base_weight,
                base_rank: base_index + 1,
                input_mode,
                correction_kind,
                correction_cost,
                correction_count,
                segment_count: candidate.pinyin.split_ascii_whitespace().count().max(1),
            })
        })
        .collect::<Vec<_>>();
    let Some((selected_index, selected_score)) =
        scored.iter().copied().enumerate().max_by(|left, right| {
            left.1
                .total_cmp(&right.1)
                .then_with(|| right.0.cmp(&left.0))
        })
    else {
        return;
    };
    let base_score = scored[0];
    if selected_index > 0
        && selected_score >= CORRECTION_FTRL_MIN_CONFIDENCE
        && selected_score - base_score >= CORRECTION_FTRL_MIN_DELTA
    {
        let selected = resolution.candidates.remove(selected_index);
        resolution.candidates.insert(0, selected);
    }
}

fn is_repeated_letter_fast_correction(correction: &PinyinCorrection) -> bool {
    if correction.kind != CorrectionKind::ExtraLetter
        || correction.typed.len() != correction.corrected_syllable.len() + 1
    {
        return false;
    }
    let typed = correction.typed.as_bytes();
    (1..typed.len()).any(|index| {
        if typed[index] != typed[index - 1] {
            return false;
        }
        let mut corrected = typed.to_vec();
        corrected.remove(index);
        corrected == correction.corrected_syllable.as_bytes()
    })
}

fn elapsed_us(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

fn process_rank_request(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    ranker: &mut OrtRanker,
) -> Result<Frame, Box<dyn Error>> {
    if frame.header.context_id == 0 || frame.header.generation == 0 {
        return Err("rank frame has a zero context or generation".into());
    }
    let payload = RankRequestPayload::decode(&frame.payload)?;
    let input_bytes = payload
        .normalized_pinyin
        .bytes()
        .filter(u8::is_ascii_lowercase)
        .count();
    let candidates = payload
        .candidates
        .into_iter()
        .map(|candidate| {
            Ok(RankCandidate::new(
                CandidateId(candidate.stable_id),
                candidate.text,
                candidate.base_score,
                candidate.base_rank,
                usize::from(candidate.consumed_input_bytes),
            )?)
        })
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let pool = WholeCandidatePool::new(
        PoolIdentity {
            context_id: ContextId(frame.header.context_id),
            context_epoch: ContextEpoch(payload.context_epoch),
            generation: Generation(frame.header.generation),
            pool_revision: payload.pool_revision,
        },
        payload.normalized_pinyin,
        input_bytes,
        usize::from(payload.syllable_count),
        candidates,
    )?;
    let request = RankRequest::from_pool(
        frame.header.request_id,
        &pool,
        payload.left_context,
        payload.deadline_ms,
    )?;
    let context_chars = request.left_context().chars().count();
    let syllable_count = request.syllable_count();
    let candidate_count = request.candidates().len();
    let response = ranker.rank(&request)?;
    if std::env::var_os("CNIME_TRACE_RANK").as_deref() == Some(std::ffi::OsStr::new("1")) {
        let selected_base_rank = response
            .scores()
            .iter()
            .max_by(|left, right| left.score.total_cmp(&right.score))
            .and_then(|selected| {
                request
                    .candidates()
                    .iter()
                    .find(|candidate| candidate.stable_id() == selected.stable_id)
            })
            .map(RankCandidate::base_rank);
        println!(
            "trace=rank request_id={} context_id={} generation={} context_chars={} syllables={} candidates={} selected_base_rank={}",
            frame.header.request_id,
            frame.header.context_id,
            frame.header.generation,
            context_chars,
            syllable_count,
            candidate_count,
            selected_base_rank.map_or(-1, i16::from),
        );
    }
    let response_payload = RankResponsePayload {
        context_epoch: response.identity().pool.context_epoch.0,
        pool_revision: response.identity().pool.pool_revision,
        model_id: response.model_id().to_owned(),
        model_version: response.model_version().to_owned(),
        inference_us: response.inference_us(),
        scores: response
            .scores()
            .iter()
            .map(|score: &CandidateScore| RankScorePayload {
                stable_id: score.stable_id.0,
                score: score.score,
            })
            .collect(),
    };
    Frame::new_with_minor(
        protocol_minor,
        MessageKind::RankResponse,
        response_payload.encode()?,
        nonce,
        frame.header.request_id,
        frame.header.context_id,
        frame.header.generation,
    )
    .map_err(Into::into)
}

struct Options {
    connections: u32,
    persistent: bool,
    shutdown_existing: bool,
    validate_engine_current: bool,
    endpoint_scope: Option<String>,
    syntax_frame_experiment: Option<PathBuf>,
    primary_language_experiment: Option<PathBuf>,
    primary_neural_experiment: Option<PathBuf>,
    /// ONNX Runtime intra-op threads of the neural model; test endpoints only (latency studies).
    primary_neural_threads: Option<usize>,
    /// Directory with primary-p2c.onnx and primary-p2c-vocab.json (docs/112); test endpoints only.
    primary_p2c_experiment: Option<PathBuf>,
    /// Path to phrase-plausibility.onnx (docs/164); test endpoints only.
    phrase_plausibility_experiment: Option<PathBuf>,
    language_decision_experiment: Option<PathBuf>,
    expected_client_pid: Option<u32>,
    accept_timeout: Duration,
    io_timeout: Duration,
    model_paths: Option<ModelPackagePaths>,
    structured_model_paths: Option<ModelPackagePaths>,
    engine_current: Option<PathBuf>,
    user_data_store: Option<PathBuf>,
    input_config: Option<PathBuf>,
    daily_use_log: Option<PathBuf>,
    daily_use_report: Option<PathBuf>,
    daily_use_export: Option<PathBuf>,
    daily_use_export_output: Option<PathBuf>,
    personalization_learning: bool,
    status_bar_preview: bool,
}

impl Options {
    fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let mut options = Self {
            connections: 1,
            persistent: false,
            shutdown_existing: false,
            validate_engine_current: false,
            endpoint_scope: None,
            syntax_frame_experiment: None,
            primary_language_experiment: None,
            primary_neural_experiment: None,
            primary_neural_threads: None,
            primary_p2c_experiment: None,
            phrase_plausibility_experiment: None,
            language_decision_experiment: None,
            expected_client_pid: None,
            accept_timeout: Duration::from_secs(10),
            io_timeout: Duration::from_millis(500),
            model_paths: None,
            structured_model_paths: None,
            engine_current: None,
            user_data_store: None,
            input_config: None,
            daily_use_log: None,
            daily_use_report: None,
            daily_use_export: None,
            daily_use_export_output: None,
            personalization_learning: true,
            status_bar_preview: false,
        };
        let mut runtime = None;
        let mut model = None;
        let mut config = None;
        let mut vocab = None;
        let mut structured_runtime = None;
        let mut structured_model = None;
        let mut structured_config = None;
        let mut structured_vocab = None;
        while let Some(argument) = arguments.next() {
            let value = arguments
                .next()
                .ok_or_else(|| format!("missing value for {argument}"))?;
            match argument.as_str() {
                "--connections" => options.connections = value.parse()?,
                "--persistent" => options.persistent = value.parse()?,
                "--shutdown-existing" => options.shutdown_existing = value.parse()?,
                "--validate-engine-current" => options.validate_engine_current = value.parse()?,
                "--test-endpoint-scope" => options.endpoint_scope = Some(value),
                "--syntax-frame-experiment" => {
                    options.syntax_frame_experiment = Some(PathBuf::from(value))
                }
                "--primary-language-experiment" => {
                    options.primary_language_experiment = Some(PathBuf::from(value))
                }
                "--language-decision-experiment" => {
                    options.language_decision_experiment = Some(PathBuf::from(value))
                }
                "--primary-neural-experiment" => {
                    options.primary_neural_experiment = Some(PathBuf::from(value))
                }
                "--primary-neural-threads" => options.primary_neural_threads = Some(value.parse()?),
                "--primary-p2c-experiment" => {
                    options.primary_p2c_experiment = Some(PathBuf::from(value))
                }
                "--phrase-plausibility-experiment" => {
                    options.phrase_plausibility_experiment = Some(PathBuf::from(value))
                }
                "--engine-current" => options.engine_current = Some(PathBuf::from(value)),
                "--user-data-store" => options.user_data_store = Some(PathBuf::from(value)),
                "--input-config" => options.input_config = Some(PathBuf::from(value)),
                "--daily-use-log" => options.daily_use_log = Some(PathBuf::from(value)),
                "--daily-use-report" => options.daily_use_report = Some(PathBuf::from(value)),
                "--daily-use-export" => options.daily_use_export = Some(PathBuf::from(value)),
                "--daily-use-export-output" => {
                    options.daily_use_export_output = Some(PathBuf::from(value));
                }
                "--personalization-learning" => options.personalization_learning = value.parse()?,
                "--status-bar-preview" => options.status_bar_preview = value.parse()?,
                "--expected-client-pid" => options.expected_client_pid = Some(value.parse()?),
                "--accept-timeout-ms" => {
                    options.accept_timeout = Duration::from_millis(value.parse()?)
                }
                "--io-timeout-ms" => options.io_timeout = Duration::from_millis(value.parse()?),
                "--runtime" => runtime = Some(PathBuf::from(value)),
                "--model" => model = Some(PathBuf::from(value)),
                "--config" => config = Some(PathBuf::from(value)),
                "--vocab" => vocab = Some(PathBuf::from(value)),
                "--structured-runtime" => structured_runtime = Some(PathBuf::from(value)),
                "--structured-model" => structured_model = Some(PathBuf::from(value)),
                "--structured-config" => structured_config = Some(PathBuf::from(value)),
                "--structured-vocab" => structured_vocab = Some(PathBuf::from(value)),
                _ => return Err(format!("unknown argument: {argument}").into()),
            }
        }
        if options.connections == 0 {
            return Err("--connections must be positive".into());
        }
        if options.syntax_frame_experiment.is_some() && options.endpoint_scope.is_none() {
            return Err("syntax frame experiments require a private test endpoint".into());
        }
        if (options.primary_language_experiment.is_some()
            || options.primary_neural_experiment.is_some()
            || options.primary_neural_threads.is_some()
            || options.primary_p2c_experiment.is_some()
            || options.phrase_plausibility_experiment.is_some()
            || options.language_decision_experiment.is_some())
            && options.endpoint_scope.is_none()
        {
            return Err("language experiments require a private test endpoint".into());
        }
        if options.expected_client_pid == Some(0) {
            return Err("--expected-client-pid must be positive".into());
        }
        if options
            .endpoint_scope
            .as_ref()
            .is_some_and(|scope| scope.is_empty() || scope.len() > 128)
        {
            return Err("--test-endpoint-scope must contain 1..=128 UTF-8 bytes".into());
        }
        let export_requested =
            options.daily_use_export.is_some() || options.daily_use_export_output.is_some();
        if export_requested {
            if options.daily_use_export.is_none() || options.daily_use_export_output.is_none() {
                return Err(
                    "--daily-use-export and --daily-use-export-output must be provided together"
                        .into(),
                );
            }
            if options.connections != 1
                || options.persistent
                || options.shutdown_existing
                || options.validate_engine_current
                || options.endpoint_scope.is_some()
                || options.expected_client_pid.is_some()
                || options.accept_timeout != Duration::from_secs(10)
                || options.io_timeout != Duration::from_millis(500)
                || options.engine_current.is_some()
                || options.user_data_store.is_some()
                || options.input_config.is_some()
                || options.daily_use_log.is_some()
                || options.daily_use_report.is_some()
                || !options.personalization_learning
                || options.status_bar_preview
                || runtime.is_some()
                || model.is_some()
                || config.is_some()
                || vocab.is_some()
                || structured_runtime.is_some()
                || structured_model.is_some()
                || structured_config.is_some()
                || structured_vocab.is_some()
            {
                return Err("--daily-use-export must be used alone with its output path".into());
            }
        }
        if options.shutdown_existing
            && (options.persistent
                || options.validate_engine_current
                || options.expected_client_pid.is_some()
                || options.user_data_store.is_some()
                || options.input_config.is_some()
                || options.daily_use_log.is_some()
                || options.daily_use_report.is_some()
                || !options.personalization_learning
                || options.status_bar_preview
                || runtime.is_some()
                || model.is_some()
                || config.is_some()
                || vocab.is_some()
                || structured_runtime.is_some()
                || structured_model.is_some()
                || structured_config.is_some()
                || structured_vocab.is_some())
        {
            return Err("--shutdown-existing cannot be combined with server/model options".into());
        }
        if options.validate_engine_current
            && (options.engine_current.is_none()
                || options.persistent
                || options.expected_client_pid.is_some()
                || options.user_data_store.is_some()
                || options.input_config.is_some()
                || options.daily_use_log.is_some()
                || options.daily_use_report.is_some()
                || !options.personalization_learning
                || options.status_bar_preview
                || runtime.is_some()
                || model.is_some()
                || config.is_some()
                || vocab.is_some()
                || structured_runtime.is_some()
                || structured_model.is_some()
                || structured_config.is_some()
                || structured_vocab.is_some())
        {
            return Err(
                "--validate-engine-current requires only --engine-current and timeout/test-scope options"
                    .into(),
            );
        }
        if options.engine_current.is_some()
            && (runtime.is_some() || model.is_some() || config.is_some() || vocab.is_some())
        {
            return Err("--engine-current cannot be combined with explicit model paths".into());
        }
        if options.input_config.is_some() && !options.persistent {
            return Err("--input-config requires --persistent true".into());
        }
        if options.status_bar_preview
            && (options.connections != 1
                || options.persistent
                || options.shutdown_existing
                || options.validate_engine_current
                || options.endpoint_scope.is_some()
                || options.expected_client_pid.is_some()
                || options.engine_current.is_some()
                || options.user_data_store.is_some()
                || options.input_config.is_some()
                || options.daily_use_log.is_some()
                || options.daily_use_report.is_some()
                || !options.personalization_learning
                || runtime.is_some()
                || model.is_some()
                || config.is_some()
                || vocab.is_some()
                || structured_runtime.is_some()
                || structured_model.is_some()
                || structured_config.is_some()
                || structured_vocab.is_some())
        {
            return Err("--status-bar-preview must be used alone".into());
        }
        if options.daily_use_log.is_some()
            && (!options.persistent || options.user_data_store.is_none())
        {
            return Err("--daily-use-log requires --persistent true and --user-data-store".into());
        }
        if !options.personalization_learning && options.user_data_store.is_none() {
            return Err("--personalization-learning false requires --user-data-store".into());
        }
        if options.daily_use_report.is_some()
            && (options.connections != 1
                || options.persistent
                || options.expected_client_pid.is_some()
                || options.engine_current.is_some()
                || options.user_data_store.is_some()
                || options.input_config.is_some()
                || options.daily_use_log.is_some()
                || options.daily_use_export.is_some()
                || options.daily_use_export_output.is_some()
                || !options.personalization_learning
                || options.endpoint_scope.is_some()
                || options.accept_timeout != Duration::from_secs(10)
                || options.io_timeout != Duration::from_millis(500)
                || runtime.is_some()
                || model.is_some()
                || config.is_some()
                || vocab.is_some()
                || structured_runtime.is_some()
                || structured_model.is_some()
                || structured_config.is_some()
                || structured_vocab.is_some())
        {
            return Err("--daily-use-report must be used alone".into());
        }
        options.model_paths = match (runtime, model, config, vocab) {
            (None, None, None, None) => None,
            (Some(runtime), Some(model), Some(config), Some(vocab)) => Some(ModelPackagePaths {
                runtime,
                model,
                config,
                vocab,
            }),
            _ => {
                return Err(
                    "--runtime, --model, --config and --vocab must be provided together".into(),
                );
            }
        };
        options.structured_model_paths = match (
            structured_runtime,
            structured_model,
            structured_config,
            structured_vocab,
        ) {
            (None, None, None, None) => None,
            (Some(runtime), Some(model), Some(config), Some(vocab)) => Some(ModelPackagePaths {
                runtime,
                model,
                config,
                vocab,
            }),
            _ => {
                return Err("--structured-runtime, --structured-model, --structured-config and --structured-vocab must be provided together".into());
            }
        };
        Ok(options)
    }
}

#[cfg(test)]
mod tests;
