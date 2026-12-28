use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::error::Error;
use std::io;
use std::sync::{
    Arc, Mutex, OnceLock, RwLock,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ime_context::ContextFeaturesV2;
use ime_ipc_protocol::*;
use ime_lexicon::{
    Candidate, CandidateResolution, CandidateResolutionKind, CorrectionKind, DEFAULT_BEAM_WIDTH,
    IncrementalDecoder, Lexicon, LexiconLayerRole, TolerancePolicy, stable_candidate_id,
};
use ime_types::MAX_CANDIDATES as MAX_UI_CANDIDATES;
use ime_user_data::{LearningOutcome, UserData};

use crate::abbreviation_order;
#[cfg_attr(not(any(test, feature = "test-fixtures")), allow(unused_imports))]
use crate::ascii_adjacency::{self, promote_ascii_neighbor};
use crate::candidate_path::{
    ACTIVE_DECODER_RECALL_BUDGET, CandidateCorrectionPath, CandidateRecallLedger,
};
use crate::completion_policy;
use crate::context_session::{self, ContextSessionStore, ContextSessionView};
use crate::daily_use::{DailyUseCandidatePath, DailyUseObservation, DailyUseSink};
use crate::lua_ext::HostLuaExtension;
use crate::mixed_abbreviation;
use crate::mixed_english;
use crate::primary_personalization;
use crate::product_candidates::{self, *};
use crate::repeated_key;
use crate::spoken_collocations;
use crate::standalone_characters;
#[cfg(feature = "neural-ort")]
use crate::telemetry::HOST_COMPUTE_TELEMETRY;
use crate::typo_repair;
use crate::classics;
use crate::world_names;

/// Storage backend abstraction for `PersonalizationState`: DPAPI on Windows, Keychain+AES-GCM on
/// macOS, and in-memory for unit tests.
pub trait UserDataBackend {
    fn data(&self) -> &UserData;
    fn has_unwritten_learning(&self) -> bool;
    fn flush(&mut self) -> io::Result<()>;
    fn clear_learned(&mut self) -> io::Result<()>;
    fn restore_learning_from(&mut self, checkpoint: &UserData) -> io::Result<()>;
    fn replace_snapshot(&mut self, restored: UserData) -> io::Result<()>;
    fn set_node_id(&mut self, node_id: [u8; 8]);
    fn record_next_word_pair(
        &mut self,
        prev_word: &str,
        next_word: &str,
        time_bucket: u32,
    ) -> LearningOutcome;
    fn sync_crdt_chunks(
        &mut self,
        incoming_chunks: &[Vec<u8>],
        since_bucket: u32,
    ) -> io::Result<(bool, Vec<Vec<u8>>)>;
    fn set_learning_enabled(&mut self, enabled: bool) -> io::Result<()>;
    #[allow(clippy::too_many_arguments)]
    fn record_candidate_selection_with_context(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
        context: &str,
        semantic_tokens: &[String],
        raw_pinyin: &str,
        selected_text: &str,
        selected_pinyin: &str,
        selected_is_composed_path: bool,
        rejected_top_text: Option<&str>,
    ) -> io::Result<LearningOutcome>;
    fn record_candidate_selection(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome>;
    fn record_composed_term(
        &mut self,
        time_bucket: u32,
        text: &str,
        pinyin: &str,
    ) -> io::Result<LearningOutcome>;
    fn record_candidate_choice(
        &mut self,
        stable_id: u64,
        with_context: bool,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome>;
    fn record_subword_choice(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome>;
}

/// Pure in-memory `UserDataBackend` for headless engine sessions and tests.
pub struct InMemoryUserDataBackend {
    data: UserData,
    dirty: bool,
}

impl InMemoryUserDataBackend {
    pub fn new(mut data: UserData) -> Self {
        data.set_learning_enabled(true);
        Self { data, dirty: false }
    }
}

impl Default for InMemoryUserDataBackend {
    fn default() -> Self {
        Self::new(UserData::default())
    }
}

impl UserDataBackend for InMemoryUserDataBackend {
    fn data(&self) -> &UserData {
        &self.data
    }

    fn has_unwritten_learning(&self) -> bool {
        self.dirty
    }

    fn flush(&mut self) -> io::Result<()> {
        self.dirty = false;
        Ok(())
    }

    fn clear_learned(&mut self) -> io::Result<()> {
        self.data.clear_learned();
        self.dirty = true;
        Ok(())
    }

    fn restore_learning_from(&mut self, checkpoint: &UserData) -> io::Result<()> {
        self.data.restore_learning_from(checkpoint);
        self.dirty = true;
        Ok(())
    }

    fn replace_snapshot(&mut self, mut restored: UserData) -> io::Result<()> {
        let local_node = self.data.node_id();
        if local_node != [0_u8; 8] {
            restored.set_node_id(local_node);
        }
        restored.set_learning_enabled(self.data.learning_enabled());
        self.data = restored;
        self.dirty = true;
        Ok(())
    }

    fn set_node_id(&mut self, node_id: [u8; 8]) {
        self.data.set_node_id(node_id);
        self.dirty = true;
    }

    fn record_next_word_pair(
        &mut self,
        prev_word: &str,
        next_word: &str,
        time_bucket: u32,
    ) -> LearningOutcome {
        let out = self
            .data
            .record_next_word_pair(prev_word, next_word, time_bucket, false);
        if out == LearningOutcome::Updated {
            self.dirty = true;
        }
        out
    }

    fn sync_crdt_chunks(
        &mut self,
        incoming_chunks: &[Vec<u8>],
        since_bucket: u32,
    ) -> io::Result<(bool, Vec<Vec<u8>>)> {
        let changed = if incoming_chunks.is_empty() {
            false
        } else {
            let updated = self.data.apply_sync_chunks(incoming_chunks)?;
            if updated {
                self.dirty = true;
            }
            updated
        };
        let outgoing = self.data.export_sync_chunks(since_bucket, 1024 * 1024)?;
        Ok((changed, outgoing))
    }

    fn set_learning_enabled(&mut self, enabled: bool) -> io::Result<()> {
        self.data.set_learning_enabled(enabled);
        Ok(())
    }

    fn record_candidate_selection_with_context(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
        context: &str,
        semantic_tokens: &[String],
        raw_pinyin: &str,
        selected_text: &str,
        selected_pinyin: &str,
        selected_is_composed_path: bool,
        rejected_top_text: Option<&str>,
    ) -> io::Result<LearningOutcome> {
        let out = self
            .data
            .record_candidate_selection(stable_id, time_bucket, false);
        if out == LearningOutcome::Updated {
            if let Some(rejected_top_text) = rejected_top_text {
                let _ = self.data.record_contextual_correction_with_tokens(
                    time_bucket,
                    context,
                    semantic_tokens,
                    raw_pinyin,
                    selected_text,
                    rejected_top_text,
                    false,
                );
            }
            let _ = self.data.record_new_term_evidence(
                time_bucket,
                context,
                selected_text,
                selected_pinyin,
                selected_is_composed_path,
                false,
            );
            let _ = self
                .data
                .record_global_domain_selection(time_bucket, selected_text, false);
            self.dirty = true;
        }
        Ok(out)
    }

    fn record_candidate_selection(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        let out = self
            .data
            .record_candidate_selection(stable_id, time_bucket, false);
        if out == LearningOutcome::Updated {
            self.dirty = true;
        }
        Ok(out)
    }

    fn record_composed_term(
        &mut self,
        time_bucket: u32,
        text: &str,
        pinyin: &str,
    ) -> io::Result<LearningOutcome> {
        let out = self
            .data
            .record_composed_term(time_bucket, text, pinyin, false);
        if out == LearningOutcome::Updated {
            self.dirty = true;
        }
        Ok(out)
    }

    fn record_candidate_choice(
        &mut self,
        stable_id: u64,
        with_context: bool,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        let out = self
            .data
            .record_candidate_choice(stable_id, with_context, time_bucket, false);
        if out == LearningOutcome::Updated {
            self.dirty = true;
        }
        Ok(out)
    }

    fn record_subword_choice(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        let out = self
            .data
            .record_subword_choice(stable_id, time_bucket, false);
        if out == LearningOutcome::Updated {
            self.dirty = true;
        }
        Ok(out)
    }
}
pub const COMPOSITION_FTRL_MIN_FUSED_DELTA: f64 = 0.05;
pub const COMPOSITION_FTRL_MAX_BASE_LOG_SCORE_GAP: f32 = 1.75;
pub const MAX_COMPOSITION_RERANK_CANDIDATES: usize = 16;
pub const MAX_CONTEXTUAL_FULL_CANDIDATES: usize = 32;
pub const HEAD_BOUNDARY_MAX_BASE_SCORE_GAP: f32 = 0.75;
pub const MAX_PRODUCT_WHOLE_CANDIDATES: usize = 8;
pub const MIN_PRODUCT_TRUSTED_EXACT_WHOLES: usize = 3;
pub const MAX_PRODUCT_QUALIFIED_EXACT_TAIL_WHOLES: usize = 3;
// Keep the complete protocol-bounded direct lookup for a single syllable so common homophones
// below the first page remain reachable with candidate paging.
pub const MAX_PRODUCT_SINGLE_SYLLABLE_CANDIDATES: usize = MAX_UI_CANDIDATES;
pub const MAX_PRODUCT_CORRECTED_CANDIDATES: usize = 3;
pub const MAX_PRODUCT_PREFIX_CANDIDATES: usize = 2;
// First-page rows an exact phrase leaves to the leading characters of its first syllable before
// its prefix words (docs/116).
pub const EXACT_PAGE_LEADING_SINGLES: usize = 3;
pub const MAX_PRODUCT_SINGLE_CANDIDATES: usize = 4;
pub const MAX_PRODUCT_SEMANTIC_SINGLE_LOOKUP: usize = 64;
// Keep the compact homepage legible: at most three complete compositions, followed by partial
// selection candidates. Independently learned positive word-transition evidence may qualify a
// lower-frequency same-boundary head, but never replaces the protected homepage winner.
pub const MAX_PRODUCT_HOMEPAGE_COMPOSITION_CANDIDATES: usize = 3;
// A dictionary hit is a recall fact, not automatically a first-page recommendation. Multi-syllable
// homophones need both modern-frequency evidence and support relative to the strongest exact word.
// The current semantic/context winner is exempt so document context can recover a niche term.
pub const MIN_PRODUCT_HOMEPAGE_WHOLE_WEIGHT: f32 = 10_000.0;
pub const MIN_PRODUCT_HOMEPAGE_WHOLE_RELATIVE_WEIGHT: f32 = 0.03;
// Recall-only means that imported data cannot suppress typo correction or outrank trusted data on
// its raw scale. Separately, an arbitrary Top-3 cutoff must not hide every lower-frequency exact
// word, including trusted ones. Admit a small calibrated exact-word tail on the first page while
// retaining a hard count bound; imported entries additionally need same-layer relative support.
pub const MIN_PRODUCT_HOMEPAGE_RECALL_ONLY_WEIGHT: f32 = 5_000.0;
pub const MIN_PRODUCT_HOMEPAGE_RECALL_ONLY_RELATIVE_WEIGHT: f32 = 0.20;
pub const MIN_DECODED_LEXICAL_COVERAGE_NUMERATOR: usize = 2;
pub const MIN_DECODED_LEXICAL_COVERAGE_DENOMINATOR: usize = 3;
pub const MIN_ALTERNATE_BOUNDARY_COVERAGE_NUMERATOR: usize = 3;
pub const MIN_ALTERNATE_BOUNDARY_COVERAGE_DENOMINATOR: usize = 4;
pub const MAX_PRODUCT_ALTERNATE_BOUNDARY_FAMILIES: usize = 2;
pub const MAX_PRODUCT_ALTERNATE_BOUNDARY_LOG_SCORE_GAP: f32 = 5.0;
pub const MAX_PRODUCT_DECODED_FULL_WORD_ALTERNATES: usize = 4;
pub const MAX_PRODUCT_DECODED_FULL_WORD_ALTERNATE_LOG_SCORE_GAP: f32 = 1.0;
// A complete lexical chain on the less-fragmented pinyin path may challenge a productive
// particle path that exists only after splitting one intact syllable (`gua` -> `gu a`). Keep the
// window narrower than the general alternate-boundary model allowance: this is a structural
// ambiguity safeguard, not permission for a deep low-frequency homophone to replace the decoder.
pub const MAX_PRODUCT_COMPLETE_PARTICLE_BOUNDARY_LOG_SCORE_GAP: f32 = 1.25;
pub const MAX_PRODUCT_SAME_BOUNDARY_FINAL_SINGLE_ALTERNATES: usize = 3;
pub const MAX_PRODUCT_SAME_BOUNDARY_FINAL_SINGLE_ALTERNATE_LOG_SCORE_GAP: f32 = 2.0;
pub const RECENT_DAILY_USE_DECODES: usize = 256;
pub const MAX_ABBREVIATION_INPUT_BYTES: usize = 32;
pub const MAX_ABBREVIATION_FINAL_CANDIDATES: usize = 64;
pub const MAX_ABBREVIATION_PREFIX_INITIALS: usize = 3;

/// Neural character language model for the primary decision (ONNX Runtime, one session).
#[cfg(feature = "neural-ort")]
pub static PRIMARY_NEURAL: std::sync::OnceLock<Mutex<ime_model_ort::NeuralLanguageModel>> =
    std::sync::OnceLock::new();
/// Compact Hybrid Word+Char MKN 3-gram for unified lattice & continuation scoring (`CNIMELM1`).
pub static LATTICE_LM: std::sync::OnceLock<Arc<ime_lexicon::hybrid_lm::HybridLanguageModel>> =
    std::sync::OnceLock::new();
/// Optional `<config_dir>/rules.lua` extension loaded when present in persistent desktop runs.
pub static HOST_LUA_EXTENSION: std::sync::RwLock<Option<Arc<HostLuaExtension>>> =
    std::sync::RwLock::new(None);

pub fn install_host_lua_extension(script: &str) -> Result<(), String> {
    let ext = HostLuaExtension::from_script(script)?;
    *HOST_LUA_EXTENSION
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(ext);
    Ok(())
}

pub fn clear_host_lua_extension() {
    *HOST_LUA_EXTENSION
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
}
/// The neural model is used regardless of the user's enhanced-model preference: a scoped
/// neural experiment, or `CNIME_TEST_ENHANCED_MODEL` on an isolated test endpoint.
pub static PRIMARY_NEURAL_FORCED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// True when `PRIMARY_NEURAL` loaded a large-tier (`>= 16 MiB`) model so Stage-2 selects
/// `EngineWeights::for_large_neural()` while compact models keep `EngineWeights::default()`.
pub static PRIMARY_NEURAL_IS_LARGE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_REPEATED_KEY_OFF` on an isolated test endpoint: no repeated-key rewrite (docs/132).
pub static REPEATED_KEY_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_EXACT_POOLS` on an isolated test endpoint: after a Han context, an input that is
/// exactly one dictionary entry is judged like a decoded one, with the decoder's other paths in
/// the pool (an experiment, docs/132).
pub static EXACT_POOLS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_TRAILING_SPACE_BOUNDARY` on an isolated test endpoint: spaces after Chinese text
/// stay in the left context and end the sentence there, as before docs/143 (an ablation).
pub static TRAILING_SPACE_BOUNDARY: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_ENTRY_IDENTITY` on an isolated test endpoint (docs/149 experiment A, not adopted:
/// an entry's own score can be lower than its composed path's, 其他优点 lost to 其他有点): when the
/// decoder's winner of an exact input is a trusted dictionary entry below the homepage weight, it
/// keeps its own one-term representation instead of the same-text composed path.
pub static ENTRY_IDENTITY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// A trusted dictionary entry of at least this many syllables that is the decoder's winner of an
/// exact input keeps the win without the homepage weight (docs/149 rule B4; 0 = off). Long entries
/// mostly carry a placeholder weight (85 or 100), not a frequency, so the homepage weight let the
/// best composition take the first (吉伊卡哇 to 记忆卡哇, 以家人之名 to 一家人知名): from four
/// syllables 1,045 more of the 150,000 most viewed names come first, at 0.18 broken per 1,000
/// simulated commits (偶像剧是 to 偶像剧式 after 看). `CNIME_TEST_DECODER_ENTRY_OFF` on an isolated
/// test endpoint turns it off, `CNIME_TEST_DECODER_ENTRY3` starts it at three syllables.
pub static DECODER_ENTRY_SYLLABLES: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(DECODER_ENTRY_MINIMUM_SYLLABLES);
pub const DECODER_ENTRY_MINIMUM_SYLLABLES: usize = 4;
/// `CNIME_TEST_ENTRY_HOLDS` on an isolated test endpoint (docs/149 experiment C, not adopted):
/// without a Han context, the language decision does not replace a trusted dictionary entry that
/// is the first of an exact input, in its own representation, by a composed text.
pub static ENTRY_HOLDS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_ENTRY_SCORE` on an isolated test endpoint (docs/149 experiment A′, not adopted): in
/// the language decision, a complete row whose text is a dictionary entry of its whole reading
/// keeps the higher of its composed path score and its entry score.
pub static ENTRY_SCORE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_ENTRY_YIELD_RULE_OFF` on an isolated test endpoint: the yield rule for composed rows
/// against an entry first (docs/149, `ExactYield::composed_rows_minimum_syllables`) is off, as
/// before docs/149 (an ablation).
pub static ENTRY_YIELD_RULE_OFF: std::sync::atomic::AtomicBool =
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
pub static OWN_TERM_SPANS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(5);
/// Pool paths that may carry the user's words in mode 5 (docs/150).
pub const MAX_OWN_SPAN_VARIANTS: usize = 16;
/// `CNIME_TEST_VOWEL_REWRITE` on an isolated test endpoint: the repeated-vowel rule (rule B′,
/// docs/132) applies whenever the repaired first keeps a word across the deleted letter, and the
/// trace records both firsts' language scores so that a margin can be chosen offline.
pub static VOWEL_REWRITE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_RESPLIT_PREDICTIONS` on an isolated test endpoint: word-extension predictions that
/// split a typed complete syllable are kept, as before rule C (docs/132).
pub static RESPLIT_PREDICTIONS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_ABBREVIATION_HOMEPAGE` on an isolated test endpoint: an abbreviation is organized
/// like a decoded composition again (three complete rows), as before rule D (docs/132).
pub static ABBREVIATION_HOMEPAGE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_ABBREVIATION_ORDER_OFF` on an isolated test endpoint: abbreviation candidates keep
/// the abbreviation lexicon's order after a Han context, as before rule S′ (docs/132).
pub static ABBREVIATION_ORDER_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_TYPO_TRACE` on an isolated test endpoint: for an input with one mistyped key
/// (rule T, docs/132), the trace records every repair with its features and its own decode, so
/// that the choice can be made offline. Use it with `CNIME_TEST_TYPO_REPAIR_OFF`, so that the
/// response and the trace's typed-input row are the typed input's own decode.
pub static TYPO_TRACE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_TYPO_REPAIR_OFF` on an isolated test endpoint: no repair of one mistyped key, as
/// before rule T (docs/132).
pub static TYPO_REPAIR_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_SUBWORD_LEARNING_OFF` on an isolated test endpoint: disables learning of
/// dictionary-attested `2..=4`-syllable sub-terms assembled across partial selections.
pub static SUBWORD_LEARNING_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_COMPLETION_CONTEXT_OFF` on an isolated test endpoint: disables context-aware
/// ordering of direct `LexiconFrequency` word completions.
pub static COMPLETION_CONTEXT_ORDER_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_SOFT_TYPO_OFF` on an isolated test endpoint: disables soft-gated repair of
/// accidental-valid-syllable typos.
pub static SOFT_TYPO_REPAIR_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_SERVED_PREFIX_WORDS_OFF` on an isolated test endpoint: a first-page prefix word that
/// a complete row of the page already gives keeps its row, as before docs/159 (an ablation).
pub static SERVED_PREFIX_WORDS_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_CHAT_CARRY_OFF` on an isolated test endpoint: disables cross-send/cross-window
/// soft dialogue carry-over when the current input field is empty.
pub static CHAT_CARRY_OFF: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
/// `CNIME_TEST_NEURAL_WEIGHT` on an isolated test endpoint: overrides `EngineWeights::neural_weight`
/// (stored as `round(weight * 1000.0)`; `0` keeps `EngineWeights::default().neural_weight`).
pub static TEST_NEURAL_WEIGHT_MILLIS: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
/// `CNIME_TEST_PROMOTION_MARGIN` on an isolated test endpoint: overrides `EngineWeights::promotion_margin`
/// (stored as `round(margin * 1000.0) + 1`; `0` keeps `EngineWeights::default().promotion_margin`).
pub static TEST_PROMOTION_MARGIN_MILLIS_PLUS1: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);
/// `CNIME_TEST_NEURAL_TOP_K` on an isolated test endpoint: overrides `EngineWeights::neural_top_k`
/// (`0` keeps `EngineWeights::default().neural_top_k`).
pub static TEST_NEURAL_TOP_K: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
/// `CNIME_TEST_FALLBACK_RANKER_RESCUE_OFF` on an isolated test endpoint: disables rescuing a
/// replaced composed first via `ranker_gap` past `fallback_window`, as before docs/161 (an ablation).
/// Words of the reading looked up past the first page's two for such a row (docs/159).
pub const MAX_SERVED_PREFIX_WORD_LOOKUP: usize = 6;

#[derive(Clone, Copy, Debug)]
pub struct HostTextScore {
    log_probability: f64,
    unknown_characters: bool,
}

pub fn has_host_language_model() -> bool {
    LATTICE_LM.get().is_some()
}

pub fn score_host_text(
    context: &str,
    text: &str,
    _cache: &mut std::collections::HashMap<u64, f64>,
) -> Option<HostTextScore> {
    let lm = LATTICE_LM.get()?;
    let (lp, unknown) = lm.char_continuation_score(context, text);
    Some(HostTextScore {
        log_probability: f64::from(lp),
        unknown_characters: unknown,
    })
}

#[derive(Clone, Debug)]
pub struct ObservedCandidate {
    stable_id: u64,
    text: String,
    consumed_input_bytes: usize,
    before_nextword_rank: usize,
    before_personalization_rank: usize,
    shown_rank: usize,
}

#[derive(Clone, Debug)]
pub struct ObservedDecode {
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
    trusted_subword_overrides: Vec<(u64, u64)>,
}

pub struct PersonalizationState {
    writer: Option<mpsc::SyncSender<PersonalizationWrite>>,
    writer_thread: Option<JoinHandle<()>>,
    snapshot: Arc<RwLock<PersonalizationSnapshots>>,
    learning_enabled: bool,
    learning_epoch: Arc<AtomicU64>,
    pub daily_use_recorder: Option<Arc<dyn DailyUseSink>>,
    pub recent_decodes: Arc<Mutex<VecDeque<ObservedDecode>>>,
    composition_chains: Mutex<VecDeque<CompositionChain>>,
    recent_commits: Mutex<VecDeque<CommitTrace>>,
    ephemeral_demotions: Mutex<VecDeque<EphemeralDemotion>>,
    recent_symbol_decodes: Mutex<VecDeque<(u64, u64, u64, Vec<u64>)>>,
    recent_classics_decodes: Mutex<VecDeque<(u64, u64, u64, Vec<u64>)>>,
}

struct EphemeralDemotion {
    learning_epoch: u64,
    session_nonce: u64,
    context_id: u64,
    raw_pinyin: String,
    document_context: String,
    rejected_stable_id: u64,
    penalty: f32,
    created_at: Instant,
}

/// One decode of one composition, as feedback names it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CommitToken {
    session_nonce: u64,
    context_id: u64,
    composition_generation: u64,
}

/// A recent complete selection. When the same pinyin is typed again in the same place shortly
/// after, with the text before it unchanged, the user deleted that commit and whatever came
/// after it in that field: it was a mistake, and what they taught is taken back.
pub struct CommitTrace {
    token: CommitToken,
    learning_epoch: u64,
    raw_pinyin: String,
    document_context: String,
    committed: Instant,
    chosen_stable_id: u64,
    chosen_shown_rank: usize,
    /// The learning the commit was chosen with, to rank its retype as if it never happened.
    before: Arc<UserData>,
}

impl CommitTrace {
    fn retyped_by(
        &self,
        learning_epoch: u64,
        session_nonce: u64,
        context_id: u64,
        composition_generation: u64,
        raw_pinyin: &str,
        document_context: &str,
    ) -> bool {
        self.learning_epoch == learning_epoch
            && self.token.session_nonce == session_nonce
            && self.token.context_id == context_id
            && composition_generation > self.token.composition_generation
            && self.raw_pinyin == raw_pinyin
            && self.document_context == document_context
            && self.committed.elapsed() <= RETYPE_WINDOW
    }
}

pub const RETYPE_WINDOW: Duration = Duration::from_secs(30);
/// Retyping a just-committed default Top-1 in the same context within this window demotes the
/// rejected choice for the active session without permanently altering global preferences.
pub const INSTANT_RETYPE_DEMOTION_WINDOW: Duration = Duration::from_secs(3);
pub const INSTANT_RETYPE_DEMOTION_PENALTY: f32 = 4.5;
pub const EPHEMERAL_DEMOTION_TTL: Duration = Duration::from_secs(30);
const MAX_EPHEMERAL_DEMOTIONS: usize = 16;
/// How long learning may stay only in memory before it is written (see the writer thread).
pub const LEARNING_SAVE_INTERVAL: Duration = Duration::from_secs(30);
/// Requests after which learning is written even inside the interval.
pub const LEARNING_SAVE_REQUESTS: usize = 64;
/// A slip is often deleted together with the word or two typed after it (docs/126).
pub const MAX_RETRACTABLE_COMMITS: usize = 4;

/// Parts the user selected so far in one composition (割 for geyin, before 引 is chosen).
pub struct CompositionChain {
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
pub struct ComposedTerm {
    text: String,
    pinyin: String,
}

/// What completing a composition teaches besides its final selection.
#[derive(Default)]
pub struct ChainLearning {
    terms: Vec<ComposedTerm>,
    partial_choices: Vec<(u64, ChoiceFeedback)>,
}

impl ChainLearning {
    fn is_empty(&self) -> bool {
        self.terms.is_empty() && self.partial_choices.is_empty()
    }
}

pub const MAX_COMPOSITION_CHAINS: usize = 16;

pub fn is_han_character(character: char) -> bool {
    matches!(character as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

/// Whether `text` read `pinyin` is a trusted entry of `lexicon` (not a recall-only one).
pub fn trusted_lexicon_entry(lexicon: &Lexicon, text: &str, pinyin: &str) -> bool {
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
pub fn collect_composed_sub_terms(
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
                || ime_lexicon::pinyin_matches_raw_input(&path.normalized_pinyin, raw_pinyin)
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
                if trusted_lexicon_entry(lexicon, &sub_text, &sub_pinyin) {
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

pub struct PersonalizationSnapshots {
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

pub struct CandidateFeedbackWrite {
    stable_id: u64,
    learning_epoch: u64,
    /// False when only `composed` is learned (a partial or first-row final selection).
    record_selection: bool,
    contextual: Option<ContextualFeedback>,
    composed: Vec<ComposedTerm>,
    choice: Option<ChoiceFeedback>,
    /// The composition's earlier multi-character parts (see [`CompositionChain`]).
    partial_choices: Vec<(u64, ChoiceFeedback)>,
    /// Optional single-slot 2-char `Trusted` content subword ID chosen over the rejected top path (M3b).
    subword_choice_id: Option<u64>,
    commit: CommitToken,
    reply: mpsc::SyncSender<CandidateFeedbackOutcome>,
}
pub static HOST_USER_DATA_READER: std::sync::OnceLock<Arc<dyn Fn() -> Arc<UserData> + Send + Sync>> =
    std::sync::OnceLock::new();

pub enum PersonalizationWrite {
    Feedback(Box<CandidateFeedbackWrite>),
    RecordNextWordPair {
        prev_word: String,
        next_word: String,
    },
    Clear(mpsc::SyncSender<io::Result<()>>),
    Undo(mpsc::SyncSender<io::Result<bool>>),
    ReplaceSnapshot {
        snapshot: Box<UserData>,
        reply: mpsc::SyncSender<io::Result<()>>,
    },
    /// Takes back what this commit taught, if it was the last thing learned.
    Retract(CommitToken),
    SetNodeId([u8; 8]),
    Flush(mpsc::SyncSender<io::Result<()>>),
    SyncCrdt {
        incoming_chunks: Vec<Vec<u8>>,
        since_bucket: u32,
        reply: mpsc::SyncSender<io::Result<(bool, Vec<Vec<u8>>)>>,
    },
}

/// A selection among the candidates covering the same input, for the user's long-term choice
/// counts (docs/126).
pub struct ChoiceFeedback {
    with_context: bool,
    rivals: Vec<u64>,
    /// The selection was not shown first.
    correction: bool,
}

/// What one complete or multi-character partial selection teaches.
pub struct SelectionFeedback {
    is_complete: bool,
    contextual: Option<ContextualFeedback>,
    choice: ChoiceFeedback,
    subword_choice_id: Option<u64>,
}

pub const MAX_CHOICE_RIVALS: usize = 16;

pub struct ContextualFeedback {
    context: String,
    semantic_tokens: Vec<String>,
    raw_pinyin: String,
    selected_text: String,
    selected_pinyin: String,
    selected_is_composed_path: bool,
    rejected_top_text: Option<String>,
}

/// Extracts the `(selected_term, reading)` of the single differing 2-character content-word slot
/// when a user manually overrides a multi-word Top-1 sentence with a same-segmentation rival
/// (`M3b`). Returns `None` unless both paths share identical `normalized_pinyin` and
/// `term_pinyin` and differ in strictly one 2-char personalizable content-word slot.
fn extract_single_slot_subword_choice<'a>(
    selected_path: &'a crate::candidate_path::StructuredCandidatePath,
    rejected_top_path: &crate::candidate_path::StructuredCandidatePath,
) -> Option<(&'a str, &'a str)> {
    if selected_path.normalized_pinyin != rejected_top_path.normalized_pinyin
        || selected_path.term_pinyin != rejected_top_path.term_pinyin
        || selected_path.terms.len() != rejected_top_path.terms.len()
        || selected_path.terms.len() < 2
        || selected_path.terms.len() != selected_path.term_pinyin.len()
    {
        return None;
    }
    let mut diff_index: Option<usize> = None;
    for (idx, (sel_term, rej_term)) in selected_path
        .terms
        .iter()
        .zip(&rejected_top_path.terms)
        .enumerate()
    {
        if sel_term != rej_term {
            if diff_index.is_some() {
                return None;
            }
            diff_index = Some(idx);
        }
    }
    let idx = diff_index?;
    let sel_term = selected_path.terms[idx].as_str();
    let rej_term = rejected_top_path.terms[idx].as_str();
    let reading = selected_path.term_pinyin[idx].as_str();
    if !ime_engine::is_subword_personalizable_2c(sel_term, reading)
        || rej_term.chars().count() != 2
    {
        return None;
    }
    Some((sel_term, reading))
}

/// Precomputes lexicon-verified `Trusted` single-slot 2-char subword override IDs (`M3b`) for
/// non-Top-1 complete candidates at decode observation time, when `&Lexicon` is in scope.
/// Multi-word decoded `Candidate` paths always carry sentence-level `LexiconLayerRole::Trusted`,
/// so verifying the differing 2-char slot directly via `lexicon.trusted_term_weight` prevents
/// `RecallOnly` or unattested 2-char subwords from ever entering `CNIME|subword-choice|v1|`.
fn collect_trusted_subword_overrides(
    lexicon: &Lexicon,
    raw_pinyin: &str,
    observed_candidates: &[ObservedCandidate],
    recall_ledger: &CandidateRecallLedger,
) -> Vec<(u64, u64)> {
    let Some(rejected_top) = observed_candidates.first() else {
        return Vec::new();
    };
    if rejected_top.consumed_input_bytes != raw_pinyin.len() {
        return Vec::new();
    }
    let Some(rejected_top_path) = recall_ledger.selected(rejected_top.stable_id) else {
        return Vec::new();
    };
    let mut overrides = Vec::new();
    for candidate in observed_candidates.iter().skip(1) {
        if candidate.shown_rank <= 1 || candidate.consumed_input_bytes != raw_pinyin.len() {
            continue;
        }
        let Some(selected_path) = recall_ledger.selected(candidate.stable_id) else {
            continue;
        };
        if selected_path.correction.count != 0 || !selected_path.source_role.is_trusted() {
            continue;
        }
        let Some((sel_term, reading)) =
            extract_single_slot_subword_choice(selected_path, rejected_top_path)
        else {
            continue;
        };
        if lexicon
            .trusted_term_weight(sel_term, reading)
            .ok()
            .flatten()
            .is_some()
        {
            overrides.push((
                candidate.stable_id,
                ime_lexicon::stable_candidate_id(sel_term, reading),
            ));
        }
    }
    overrides
}

impl PersonalizationState {
    pub fn open_in_memory(learning_enabled: bool) -> io::Result<Self> {
        Self::open_with_backend(
            || Ok(Box::new(InMemoryUserDataBackend::default())),
            learning_enabled,
            None,
        )
    }

    pub fn open_with_backend<F>(
        open_backend: F,
        learning_enabled: bool,
        daily_use_recorder: Option<Arc<dyn DailyUseSink>>,
    ) -> io::Result<Self>
    where
        F: FnOnce() -> io::Result<Box<dyn UserDataBackend>> + Send + 'static,
    {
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
                let mut store = match open_backend() {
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
                let save = |store: &mut Box<dyn UserDataBackend>,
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
                            let result = store.clear_learned().and_then(|()| store.flush());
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
                        PersonalizationWrite::ReplaceSnapshot { snapshot, reply } => {
                            let res = store
                                .replace_snapshot(*snapshot)
                                .and_then(|()| store.flush());
                            if res.is_ok() {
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
                            let _ = reply.send(res);
                            continue;
                        }
                        PersonalizationWrite::SetNodeId(node_id) => {
                            store.set_node_id(node_id);
                            continue;
                        }
                        PersonalizationWrite::RecordNextWordPair {
                            prev_word,
                            next_word,
                        } => {
                            if store.record_next_word_pair(
                                &prev_word,
                                &next_word,
                                current_learning_time_bucket(),
                            ) == LearningOutcome::Updated
                            {
                                PersonalizationSnapshots::publish(&writer_snapshot, store.data());
                                if unsaved_since.is_none() {
                                    unsaved_since = Some(Instant::now());
                                }
                                requests_since_save = requests_since_save.saturating_add(1);
                                if requests_since_save >= LEARNING_SAVE_REQUESTS
                                    || unsaved_since
                                        .is_some_and(|s| s.elapsed() >= LEARNING_SAVE_INTERVAL)
                                {
                                    save(&mut store, &mut unsaved_since, &mut requests_since_save);
                                }
                            }
                            continue;
                        }
                        PersonalizationWrite::Flush(reply) => {
                            let res = store.flush();
                            let _ = reply.send(res);
                            continue;
                        }
                        PersonalizationWrite::SyncCrdt {
                            incoming_chunks,
                            since_bucket,
                            reply,
                        } => {
                            let res = store.sync_crdt_chunks(&incoming_chunks, since_bucket);
                            if let Ok((true, _)) = &res {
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
                            let _ = reply.send(res);
                            continue;
                        }
                    };
                    let enabled = if ime_preferences::active() {
                        ime_preferences::current()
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
                        if let Some(sub_id) = request.subword_choice_id
                            && store.record_subword_choice(sub_id, time_bucket)?
                                == LearningOutcome::Updated
                        {
                            outcome = LearningOutcome::Updated;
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
            ephemeral_demotions: Mutex::new(VecDeque::with_capacity(MAX_EPHEMERAL_DEMOTIONS)),
            recent_symbol_decodes: Mutex::new(VecDeque::with_capacity(32)),
            recent_classics_decodes: Mutex::new(VecDeque::with_capacity(32)),
        })
    }

    pub fn snapshot(&self) -> Arc<UserData> {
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

    pub fn full_snapshot(&self) -> Arc<UserData> {
        let snapshots = self
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(&snapshots.enabled)
    }

    pub fn record_next_word_pair(&self, prev_word: &str, next_word: &str) {
        if !self.learning_enabled()
            || prev_word.is_empty()
            || next_word.is_empty()
            || spoken_collocations::is_blunt_slang_blocked(prev_word)
            || spoken_collocations::is_blunt_slang_blocked(next_word)
        {
            return;
        }
        if let Some(writer) = &self.writer {
            let _ = writer.try_send(PersonalizationWrite::RecordNextWordPair {
                prev_word: prev_word.to_owned(),
                next_word: next_word.to_owned(),
            });
        }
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
        sensitive_base_only: bool,
    ) -> (Arc<UserData>, HashMap<u64, f32>) {
        if sensitive_base_only {
            return (Arc::new(UserData::default()), HashMap::new());
        }
        let current_epoch = self.learning_epoch.load(Ordering::Acquire);
        let now = Instant::now();
        let mut retyped_before: Option<Arc<UserData>> = None;
        let mut instant_rejected_id: Option<u64> = None;

        if let Some(trace) = self
            .recent_commits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .rev()
            .find(|trace| {
                trace.retyped_by(
                    current_epoch,
                    session_nonce,
                    context_id,
                    composition_generation,
                    raw_pinyin,
                    document_context,
                )
            })
        {
            if self.learning_enabled() && !document_context.is_empty() {
                retyped_before = Some(Arc::clone(&trace.before));
            }
            if now.saturating_duration_since(trace.committed) <= INSTANT_RETYPE_DEMOTION_WINDOW
                && trace.chosen_shown_rank == 1
                && trace.chosen_stable_id != 0
                && !crate::dynamic_companions::is_dynamic_companion_id(trace.chosen_stable_id)
            {
                instant_rejected_id = Some(trace.chosen_stable_id);
            }
        }

        let penalties = {
            let mut demotions = self
                .ephemeral_demotions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            demotions.retain(|d| {
                d.learning_epoch == current_epoch
                    && now.saturating_duration_since(d.created_at) <= EPHEMERAL_DEMOTION_TTL
            });
            if let Some(rejected_id) = instant_rejected_id {
                if let Some(existing) = demotions.iter_mut().find(|d| {
                    d.session_nonce == session_nonce
                        && d.context_id == context_id
                        && d.raw_pinyin == raw_pinyin
                        && d.document_context == document_context
                        && d.rejected_stable_id == rejected_id
                }) {
                    existing.penalty = INSTANT_RETYPE_DEMOTION_PENALTY;
                    existing.created_at = now;
                } else {
                    if demotions.len() >= MAX_EPHEMERAL_DEMOTIONS {
                        demotions.pop_front();
                    }
                    demotions.push_back(EphemeralDemotion {
                        learning_epoch: current_epoch,
                        session_nonce,
                        context_id,
                        raw_pinyin: raw_pinyin.to_owned(),
                        document_context: document_context.to_owned(),
                        rejected_stable_id: rejected_id,
                        penalty: INSTANT_RETYPE_DEMOTION_PENALTY,
                        created_at: now,
                    });
                }
            }
            let mut out = HashMap::new();
            for d in demotions.iter() {
                if d.session_nonce == session_nonce
                    && d.context_id == context_id
                    && d.raw_pinyin == raw_pinyin
                    && d.document_context == document_context
                {
                    out.entry(d.rejected_stable_id)
                        .and_modify(|p: &mut f32| *p = (*p).max(d.penalty))
                        .or_insert(d.penalty);
                }
            }
            out
        };

        (retyped_before.unwrap_or_else(|| self.snapshot()), penalties)
    }

    pub fn record_ephemeral_demotion(
        &self,
        session_nonce: u64,
        context_id: u64,
        raw_pinyin: &str,
        document_context: &str,
        rejected_stable_id: u64,
    ) {
        if rejected_stable_id == 0
            || raw_pinyin.is_empty()
            || crate::dynamic_companions::is_dynamic_companion_id(rejected_stable_id)
        {
            return;
        }
        let current_epoch = self.learning_epoch.load(Ordering::Acquire);
        let now = Instant::now();
        let mut demotions = self
            .ephemeral_demotions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        demotions.retain(|d| {
            d.learning_epoch == current_epoch
                && now.saturating_duration_since(d.created_at) <= EPHEMERAL_DEMOTION_TTL
        });
        if let Some(existing) = demotions.iter_mut().find(|d| {
            d.session_nonce == session_nonce
                && d.context_id == context_id
                && d.raw_pinyin == raw_pinyin
                && d.document_context == document_context
                && d.rejected_stable_id == rejected_stable_id
        }) {
            existing.penalty = INSTANT_RETYPE_DEMOTION_PENALTY;
            existing.created_at = now;
        } else {
            if demotions.len() >= MAX_EPHEMERAL_DEMOTIONS {
                demotions.pop_front();
            }
            demotions.push_back(EphemeralDemotion {
                learning_epoch: current_epoch,
                session_nonce,
                context_id,
                raw_pinyin: raw_pinyin.to_owned(),
                document_context: document_context.to_owned(),
                rejected_stable_id,
                penalty: INSTANT_RETYPE_DEMOTION_PENALTY,
                created_at: now,
            });
        }
    }

    /// Backdates recorded commit traces for deterministic timeout boundary testing.
    pub fn backdate_recent_commits_for_test(&self, age: Duration) {
        let mut commits = self
            .recent_commits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
        for trace in commits.iter_mut() {
            trace.committed = target;
        }
    }

    pub fn learning_enabled(&self) -> bool {
        if ime_preferences::active() {
            ime_preferences::current()
                .preferences
                .privacy
                .learning
        } else {
            self.learning_enabled
        }
    }
    pub fn clear_learning(&self) -> io::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.writer
            .as_ref()
            .ok_or_else(|| io::Error::other("学习服务未启动"))?
            .send(PersonalizationWrite::Clear(reply))
            .map_err(|_| io::Error::other("学习服务已停止"))?;
        let res = response
            .recv()
            .map_err(|_| io::Error::other("学习服务未返回结果"))?;
        if res.is_ok() {
            self.composition_chains
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            self.recent_commits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            self.recent_symbol_decodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            self.recent_classics_decodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
        res
    }
    pub fn undo_learning(&self) -> io::Result<bool> {
        let (reply, response) = mpsc::sync_channel(1);
        self.writer
            .as_ref()
            .ok_or_else(|| io::Error::other("学习服务未启动"))?
            .send(PersonalizationWrite::Undo(reply))
            .map_err(|_| io::Error::other("学习服务已停止"))?;
        let res = response
            .recv()
            .map_err(|_| io::Error::other("学习服务未返回结果"))?;
        if matches!(res, Ok(true)) {
            self.composition_chains
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            self.recent_commits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            self.recent_symbol_decodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            self.recent_classics_decodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
        res
    }

    pub fn replace_snapshot(&self, snapshot: UserData) -> io::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.writer
            .as_ref()
            .ok_or_else(|| io::Error::other("学习服务未启动"))?
            .send(PersonalizationWrite::ReplaceSnapshot {
                snapshot: Box::new(snapshot),
                reply,
            })
            .map_err(|_| io::Error::other("学习服务已停止"))?;
        let res = response
            .recv()
            .map_err(|_| io::Error::other("学习服务未返回结果"))?;
        if res.is_ok() {
            self.composition_chains
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            self.recent_commits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            self.recent_symbol_decodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
            self.recent_classics_decodes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clear();
        }
        res
    }

    pub(crate) fn observe_symbol_candidates(
        &self,
        session_nonce: u64,
        context_id: u64,
        composition_generation: u64,
        learnable_ids: Vec<u64>,
    ) {
        if !self.learning_enabled() || learnable_ids.is_empty() {
            return;
        }
        let mut recent = self
            .recent_symbol_decodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if recent.len() >= 32 {
            recent.pop_front();
        }
        recent.push_back((session_nonce, context_id, composition_generation, learnable_ids));
    }

    fn take_observed_symbol_selection(
        &self,
        session_nonce: u64,
        context_id: u64,
        composition_generation: u64,
        stable_id: u64,
    ) -> bool {
        let mut recent = self
            .recent_symbol_decodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pos) = recent.iter().rposition(|(n, c, g, ids)| {
            *n == session_nonce
                && *c == context_id
                && *g == composition_generation
                && ids.contains(&stable_id)
        }) else {
            return false;
        };
        recent.remove(pos);
        true
    }

    pub(crate) fn observe_classics_candidates(
        &self,
        session_nonce: u64,
        context_id: u64,
        composition_generation: u64,
        learnable_ids: Vec<u64>,
    ) {
        if !self.learning_enabled() || learnable_ids.is_empty() {
            return;
        }
        let mut recent = self
            .recent_classics_decodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if recent.len() >= 32 {
            recent.pop_front();
        }
        recent.push_back((session_nonce, context_id, composition_generation, learnable_ids));
    }

    fn take_observed_classics_selection(
        &self,
        session_nonce: u64,
        context_id: u64,
        composition_generation: u64,
        stable_id: u64,
    ) -> bool {
        let mut recent = self
            .recent_classics_decodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pos) = recent.iter().rposition(|(n, c, g, ids)| {
            *n == session_nonce
                && *c == context_id
                && *g == composition_generation
                && ids.contains(&stable_id)
        }) else {
            return false;
        };
        recent.remove(pos);
        true
    }

    pub fn set_node_id(&self, node_id: [u8; 8]) {
        if let Some(writer) = &self.writer {
            let _ = writer.send(PersonalizationWrite::SetNodeId(node_id));
        }
    }

    pub fn flush(&self) -> io::Result<()> {
        let (reply, response) = mpsc::sync_channel(1);
        self.writer
            .as_ref()
            .ok_or_else(|| io::Error::other("学习服务未启动"))?
            .send(PersonalizationWrite::Flush(reply))
            .map_err(|_| io::Error::other("学习服务已停止"))?;
        response
            .recv()
            .map_err(|_| io::Error::other("学习服务未返回结果"))?
    }

    pub fn sync_crdt_chunks(
        &self,
        incoming_chunks: &[Vec<u8>],
        since_bucket: u32,
    ) -> io::Result<(bool, Vec<Vec<u8>>)> {
        let (reply, response) = mpsc::sync_channel(1);
        self.writer
            .as_ref()
            .ok_or_else(|| io::Error::other("学习服务未启动"))?
            .send(PersonalizationWrite::SyncCrdt {
                incoming_chunks: incoming_chunks.to_vec(),
                since_bucket,
                reply,
            })
            .map_err(|_| io::Error::other("学习服务已停止"))?;
        response
            .recv()
            .map_err(|_| io::Error::other("学习服务未返回结果"))?
    }

    pub fn record_candidate_selection(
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
        let (record_selection, contextual, choice, subword_choice_id) =
            if chain.is_empty()
                && self.take_observed_classics_selection(
                    session_nonce,
                    context_id,
                    composition_generation,
                    stable_id,
                )
            {
                (
                    true,
                    None,
                    Some(ChoiceFeedback {
                        with_context: false,
                        rivals: Vec::new(),
                        correction: true,
                    }),
                    None,
                )
            } else {
                match self.contextual_feedback(commit, learning_epoch, stable_id) {
                    // A multi-character part waits on its composition chain and is learned with the
                    // commit that completes it (docs/155 review).
                    Ok(selection) if !selection.is_complete => {
                        self.attach_partial_choice(
                            session_nonce,
                            context_id,
                            stable_id,
                            selection.choice,
                        );
                        return CandidateFeedbackOutcome::UnknownCandidate;
                    }
                    Ok(selection) => (
                        selection.choice.correction,
                        selection.contextual,
                        Some(selection.choice),
                        selection.subword_choice_id,
                    ),
                    // A part is no ranking evidence of its own; the word the parts built still is.
                    Err(_) if !chain.is_empty() => (false, None, None, None),
                    Err(_)
                        if chain.is_empty()
                            && self.take_observed_symbol_selection(
                                session_nonce,
                                context_id,
                                composition_generation,
                                stable_id,
                            ) =>
                    {
                        (
                            true,
                            None,
                            Some(ChoiceFeedback {
                                with_context: false,
                                rivals: Vec::new(),
                                correction: true,
                            }),
                            None,
                        )
                    }
                    Err(outcome) => return outcome,
                }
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
                    subword_choice_id,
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
            if ime_types::is_single_consonant_initial_query(&decode.raw_pinyin) {
                return None;
            }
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
        if is_complete
            && !decode.document_context.is_empty()
            && !crate::dynamic_companions::is_dynamic_companion_id(stable_id)
        {
            {
                let mut demotions = self
                    .ephemeral_demotions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                demotions.retain(|d| {
                    !(d.learning_epoch == learning_epoch
                        && d.session_nonce == commit.session_nonce
                        && d.context_id == commit.context_id
                        && d.raw_pinyin == decode.raw_pinyin
                        && d.document_context == decode.document_context
                        && d.rejected_stable_id == stable_id)
                });
            }
            let mut commits = self
                .recent_commits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if commits.len() == MAX_RETRACTABLE_COMMITS {
                commits.pop_front();
            }
            commits.push_back(CommitTrace {
                token: commit,
                learning_epoch,
                raw_pinyin: decode.raw_pinyin.clone(),
                document_context: decode.document_context.clone(),
                committed: Instant::now(),
                chosen_stable_id: stable_id,
                chosen_shown_rank: selected.shown_rank,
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
                subword_choice_id: None,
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
        let subword_choice_id = if selected.shown_rank > 1
            && rejected_top.consumed_input_bytes == decode.raw_pinyin.len()
            && selected_path.correction.count == 0
            && selected_path.source_role.is_trusted()
        {
            decode
                .trusted_subword_overrides
                .iter()
                .find_map(|&(cand_id, sub_id)| (cand_id == stable_id).then_some(sub_id))
        } else {
            None
        };
        let feedback = (!decode.document_context.is_empty()).then(|| ContextualFeedback {
            context: decode.document_context.clone(),
            semantic_tokens: decode.context_semantic_tokens.clone(),
            raw_pinyin: decode.raw_pinyin.clone(),
            selected_text: selected.text.clone(),
            selected_pinyin: selected_path.normalized_pinyin.clone(),
            // Repeated selections of a decoder-built path become a learned word.
            selected_is_composed_path: selected_path.terms.len() > 1,
            rejected_top_text: (selected.shown_rank > 1
                && rejected_top.consumed_input_bytes == decode.raw_pinyin.len())
            .then(|| rejected_top.text.clone()),
        });
        decode.feedback_recorded = true;
        Ok(SelectionFeedback {
            is_complete: true,
            contextual: feedback,
            choice,
            subword_choice_id,
        })
    }

    fn observe_decode(&self, mut decode: ObservedDecode) {
        if ime_preferences::active() {
            let config = ime_preferences::current();
            if !config.preferences.privacy.learning && !config.preferences.privacy.observations {
                return;
            }
        }
        let current_epoch = self.learning_epoch.load(Ordering::Acquire);
        {
            let mut commits = self
                .recent_commits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let same_field = |trace: &CommitTrace| {
                trace.token.session_nonce == decode.session_nonce
                    && trace.token.context_id == decode.context_id
            };
            let found = if decode.document_context.is_empty() {
                None
            } else {
                commits.iter().rposition(|trace| {
                    trace.retyped_by(
                        current_epoch,
                        decode.session_nonce,
                        decode.context_id,
                        decode.composition_generation,
                        &decode.raw_pinyin,
                        &decode.document_context,
                    )
                })
            };
            if let Some(index) = found
                && let Some(writer) = self.writer.as_ref()
                && let Some(token) = commits.get(index).map(|t| t.token)
                && writer.try_send(PersonalizationWrite::Retract(token)).is_ok()
            {
                // The commits after it in this field were deleted with it.
                let mut later = commits.split_off(index);
                let _ = later.pop_front();
                commits.extend(later.into_iter().filter(|trace| !same_field(trace)));
            }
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

pub fn current_learning_time_bucket() -> u32 {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs() / 86_400);
    u32::try_from(days).unwrap_or(u32::MAX)
}

pub fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

pub fn private_source_group_hash(session_nonce: u64, context_id: u64) -> u64 {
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

pub fn capabilities_for_minor(capabilities: u64, protocol_minor: u16) -> u64 {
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
    if protocol_minor < NEXT_WORD_PROTOCOL_MINOR {
        negotiated &= !CAPABILITY_NEXT_WORD;
    }
    if protocol_minor < HOSTED_CANDIDATE_UI_PROTOCOL_MINOR {
        negotiated &= !CAPABILITY_HOSTED_CANDIDATE_UI;
    }
    if protocol_minor < CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
        negotiated &= !CAPABILITY_CANDIDATE_SUBTITLE;
    }
    negotiated
}

fn sanitize_candidate_subtitle(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        if out.len() + ch.len_utf8() > MAX_CANDIDATE_SUBTITLE_UTF8_BYTES {
            break;
        }
        out.push(ch);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == out.len() {
        Some(out)
    } else {
        Some(trimmed.to_owned())
    }
}

pub(crate) struct ClassicsSlashResult {
    pub(crate) candidates: Vec<DecodeCandidatePayload>,
    pub(crate) subtitles: Vec<(u64, String)>,
    pub(crate) classics_ids: Vec<u64>,
    pub(crate) resolution: DecodeResolutionKind,
}

pub(crate) fn resolve_classics_slash_query(
    raw_pinyin: &str,
    max_candidates: usize,
    phrases: &[ime_preferences::Phrase],
    user_snapshot: Option<&UserData>,
    bucket: u32,
) -> Option<ClassicsSlashResult> {
    let subquery = crate::classics::parse_slash_query_with_phrases(raw_pinyin, phrases)?;
    let classics_index = crate::classics::try_global_index()?;
    let cap = max_candidates.min(ime_ipc_protocol::MAX_DECODE_CANDIDATES);
    if cap == 0 {
        return None;
    }
    let (mut cl_cands, cl_subs) = crate::classics::query_slash_candidates(
        classics_index,
        raw_pinyin,
        subquery,
        cap,
        |id| {
            let Some(user) = user_snapshot else {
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
        },
    );

    let consumed = u16::try_from(raw_pinyin.len()).unwrap_or(0);
    let mut combined: Vec<DecodeCandidatePayload> = Vec::new();
    for phrase in phrases {
        if phrase.code == raw_pinyin
            || (raw_pinyin.len() >= 4
                && phrase.code.starts_with('/')
                && phrase.code.eq_ignore_ascii_case(raw_pinyin))
        {
            if combined.len() >= cap || combined.iter().any(|c| c.text == phrase.text) {
                continue;
            }
            combined.push(DecodeCandidatePayload {
                stable_id: crate::symbols::stable_symbol_id(raw_pinyin, &phrase.text),
                text: phrase.text.clone(),
                score: 2000.0,
                base_rank: combined.len() as u8,
                consumed_input_bytes: consumed,
            });
        }
    }

    let mut classics_ids = Vec::with_capacity(cl_cands.len());
    for mut cand in cl_cands.drain(..) {
        if combined.len() >= cap {
            break;
        }
        if combined.iter().any(|c| c.text == cand.text) {
            continue;
        }
        cand.base_rank = combined.len() as u8;
        classics_ids.push(cand.stable_id);
        combined.push(cand);
    }

    if combined.is_empty() {
        return None;
    }

    let subtitles = cl_subs
        .into_iter()
        .filter(|(id, _)| classics_ids.contains(id))
        .filter_map(|(id, sub)| sanitize_candidate_subtitle(Some(&sub)).map(|s| (id, s)))
        .collect();
    let resolution = if crate::symbols::slash_query_has_digit_continuation(raw_pinyin, phrases) {
        DecodeResolutionKind::Completion
    } else {
        DecodeResolutionKind::Exact
    };

    Some(ClassicsSlashResult {
        candidates: combined,
        subtitles,
        classics_ids,
        resolution,
    })
}

pub fn process_context_snapshot_update(
    frame: &Frame,
    sessions: &mut ContextSessionStore,
    dialogue_memory: Option<&Mutex<context_session::RecentDialogueMemory>>,
) -> Result<(), Box<dyn Error>> {
    let snapshot = ContextSnapshotPayload::decode(&frame.payload)?;
    let previous_text = sessions
        .view(frame.header.context_id)
        .map(|view| view.recent_text);
    let disposition = sessions
        .update(frame.header.context_id, &snapshot)
        .map_err(io::Error::other)?;
    if let Some(memory) = dialogue_memory {
        let now = Instant::now();
        match disposition {
            context_session::ContextUpdateDisposition::Appended { .. } => {
                if !spoken_collocations::is_blunt_slang_blocked(&snapshot.text) {
                    memory
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .record_document_snapshot(snapshot.source, &snapshot.text, now);
                }
            }
            context_session::ContextUpdateDisposition::Reset => {
                let text_to_record = if snapshot.text.trim().is_empty() {
                    previous_text.as_deref().unwrap_or("")
                } else {
                    snapshot.text.as_str()
                };
                if !text_to_record.is_empty()
                    && !spoken_collocations::is_blunt_slang_blocked(text_to_record)
                {
                    memory
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .record_document_snapshot(snapshot.source, text_to_record, now);
                }
            }
            _ => {}
        }
    }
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

pub fn process_next_word_request(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    personalization: Option<&PersonalizationState>,
) -> Result<Frame, Box<dyn Error>> {
    if protocol_minor < NEXT_WORD_PROTOCOL_MINOR {
        return Err("next-word request requires protocol minor 11".into());
    }
    let req = NextWordRequestPayload::decode(&frame.payload)?;
    let resp = compute_next_word_response(&req, personalization);
    Frame::new_with_minor(
        protocol_minor,
        MessageKind::NextWordResponse,
        resp.encode_for_minor(protocol_minor)?,
        nonce,
        frame.header.request_id,
        frame.header.context_id,
        frame.header.generation,
    )
    .map_err(Into::into)
}

fn is_open_desktop_next_word_prefix(prev1: &str) -> bool {
    matches!(
        prev1,
        "一个" | "这个" | "那个" | "哪个" | "每个" | "两个" | "几个"
            | "一些" | "这些" | "那些" | "一种" | "这种" | "那种"
            | "都是" | "就是" | "不是" | "也是" | "还是" | "只是" | "而是"
            | "但是" | "可是" | "而且" | "并且" | "或者" | "以及"
            | "如果" | "因为" | "所以" | "虽然"
            | "我们" | "你们" | "他们" | "她们" | "它们" | "自己"
            | "什么" | "怎么" | "没有" | "可以" | "能够" | "应该"
            | "已经" | "正在" | "可能" | "其实" | "然后"
    )
}

/// Shared dual-mode next-word prediction & neural reranking kernel serving both Windows local TIP
/// Named Pipe (`candidates.is_empty()` -> full recall + neural rerank) and Android P2P QUIC
/// datagrams (`!candidates.is_empty()` -> pure neural rerank + PC personal bigram boost).
pub fn compute_next_word_response(
    req: &NextWordRequestPayload,
    personalization: Option<&PersonalizationState>,
) -> NextWordResponsePayload {
    const DESKTOP_MAX_PREDICTIONS: usize = 1;
    const DESKTOP_PERSONAL_HABIT_MIN_BOOST: f32 = 0.85;

    let started = Instant::now();
    let bucket = current_learning_time_bucket();
    let user_data_arc = personalization
        .map(PersonalizationState::snapshot)
        .or_else(|| HOST_USER_DATA_READER.get().map(|f| f()));

    if req.candidates.is_empty() {
        // Full recall + neural rerank mode (Windows desktop TIP).
        let classics_only = req.flags & NEXT_WORD_FLAG_CLASSICS_ONLY != 0;
        let classics_enabled = !ime_preferences::active()
            || ime_preferences::current()
                .preferences
                .general
                .classics_candidates;
        let classics_clause = classics::try_global_index().is_some_and(|idx| {
            idx.contains_clause(&req.prev1) || idx.contains_clause(&req.prev2)
        });
        if !classics_only
            && req.flags & NEXT_WORD_FLAG_RECORD_PAIR != 0
            && !req.prev2.is_empty()
            && !req.prev1.is_empty()
            && req.prev1.chars().count() <= 4
            && req.prev2.chars().count() <= 4
            && !classics_clause
            && !spoken_collocations::is_blunt_slang_blocked(&req.prev1)
            && !spoken_collocations::is_blunt_slang_blocked(&req.prev2)
            && !ime_lexicon::hybrid_lm::is_sentence_final_modal_tail(&req.prev2)
            && let Some(p) = personalization
        {
            p.record_next_word_pair(&req.prev2, &req.prev1);
        }

        if classics_enabled
            && let Some(classics_index) = classics::try_global_index()
        {
            let max_out = usize::from(req.max_candidates).min(DESKTOP_MAX_PREDICTIONS);
            let hits = classics::predict_continuations(
                classics_index,
                &req.prev2,
                &req.prev1,
                &req.left_context,
                max_out.max(1),
            );
            if !hits.is_empty() {
                let entries = hits
                    .into_iter()
                    .take(max_out)
                    .enumerate()
                    .map(|(idx, c)| {
                        let subtitle = sanitize_candidate_subtitle(c.subtitle.as_deref());
                        let mut flags = NEXT_WORD_RESULT_FLAG_CLASSICS;
                        if subtitle.is_some() {
                            flags |= NEXT_WORD_RESULT_FLAG_HAS_SUBTITLE;
                        }
                        NextWordResultEntryPayload {
                            stable_id: c.stable_id,
                            text: c.text,
                            score: 10.0 - (idx as f32) * 0.5,
                            flags,
                            subtitle,
                        }
                    })
                    .collect();
                let inference_us =
                    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
                return NextWordResponsePayload {
                    context_epoch: req.context_epoch,
                    pool_revision: req.pool_revision,
                    inference_us,
                    entries,
                };
            }
        }
        if classics_only {
            return NextWordResponsePayload {
                context_epoch: req.context_epoch,
                pool_revision: req.pool_revision,
                inference_us: u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                entries: Vec::new(),
            };
        }

        let lm = LATTICE_LM.get();
        let (extracted_prev2, extracted_prev1) = if req.prev1.is_empty() || req.prev2.is_empty() {
            lm.map_or((None, None), |m| m.extract_trailing_words(&req.left_context))
        } else {
            (None, None)
        };
        let prev1 = if !req.prev1.is_empty() {
            req.prev1.as_str()
        } else {
            extracted_prev1.as_deref().unwrap_or("")
        };
        let prev2 = if !req.prev2.is_empty() {
            Some(req.prev2.as_str())
        } else {
            extracted_prev2.as_deref()
        };
        if prev1.is_empty() {
            return NextWordResponsePayload {
                context_epoch: req.context_epoch,
                pool_revision: req.pool_revision,
                inference_us: u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                entries: Vec::new(),
            };
        }

        let mut merged: std::collections::HashMap<String, (f32, bool)> =
            std::collections::HashMap::with_capacity(24);
        if let Some(ud) = user_data_arc.as_deref() {
            for (word, boost) in ud.predict_next_word_pairs(prev1, bucket, 16) {
                if boost >= DESKTOP_PERSONAL_HABIT_MIN_BOOST
                    && !spoken_collocations::is_blunt_slang_blocked(&word)
                {
                    // Repeated personal habit sits above generic bigram baseline (-4.0).
                    merged.insert(word, (-2.2 + boost, true));
                }
            }
        }
        let suppress_public_lm = prev1.chars().count() < 2
            || ime_lexicon::hybrid_lm::is_sentence_final_modal_tail(prev1)
            || is_open_desktop_next_word_prefix(prev1)
            || spoken_collocations::is_blunt_slang_blocked(prev1);
        if suppress_public_lm && merged.is_empty() {
            return NextWordResponsePayload {
                context_epoch: req.context_epoch,
                pool_revision: req.pool_revision,
                inference_us: u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                entries: Vec::new(),
            };
        }

        if !suppress_public_lm && let Some(m) = lm {
            for cand in m.predict_next_words(prev2, prev1, 16) {
                if spoken_collocations::is_blunt_slang_blocked(&cand.text) {
                    continue;
                }
                let personal_boost = user_data_arc
                    .as_deref()
                    .map_or(0.0, |ud| ud.next_word_pair_boost(prev1, &cand.text, bucket));
                let has_habit = personal_boost >= DESKTOP_PERSONAL_HABIT_MIN_BOOST;
                let leading_de_fragment = cand.text.starts_with('的')
                    && !matches!(cand.text.as_str(), "的确" | "的话" | "的士");
                if ((cand.text.chars().count() == 1
                    && ime_lexicon::hybrid_lm::NEXT_WORD_STOPWORDS.contains(&cand.text.as_str()))
                    || leading_de_fragment)
                    && !has_habit
                {
                    continue;
                }
                let combined = cand.score + personal_boost;
                merged
                    .entry(cand.text)
                    .and_modify(|(s, fp)| {
                        if combined > *s {
                            *s = combined;
                        }
                        *fp |= has_habit;
                    })
                    .or_insert((combined, has_habit));
            }
        }

        let mut pool: Vec<(String, f32, bool, f32)> = merged
            .into_iter()
            .map(|(text, (score, from_personal))| (text, score, from_personal, 0.0_f32))
            .collect();
        pool.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        pool.truncate(ime_ipc_protocol::MAX_NEXT_WORD_CANDIDATES);

        #[cfg_attr(not(feature = "neural-ort"), allow(unused_mut))]
        let mut used_neural = false;
        #[cfg(feature = "neural-ort")]
        if !pool.is_empty()
            && HOST_COMPUTE_TELEMETRY.has_neural_active()
            && let Some(neural_mtx) = PRIMARY_NEURAL.get()
        {
            let ctx_text = if !req.left_context.is_empty() {
                req.left_context.as_str()
            } else {
                prev1
            };
            let cand_refs: Vec<&str> = pool.iter().map(|(t, _, _, _)| t.as_str()).collect();
            let neural_started = Instant::now();
            if let Ok(mut model) = neural_mtx.lock()
                && let Ok(neural_scores) = model.score_with_first_edge(
                    ctx_text,
                    &cand_refs,
                    ime_model_ort::MAX_NEURAL_CONTEXT_TOKENS,
                )
            {
                let neural_us =
                    u64::try_from(neural_started.elapsed().as_micros()).unwrap_or(u64::MAX);
                HOST_COMPUTE_TELEMETRY.record_inference_sample(neural_us);
                used_neural = true;
                for ((text, score, from_personal, first_edge), (nl, e0)) in
                    pool.iter_mut().zip(neural_scores.into_iter())
                {
                    if nl.is_finite() && e0.is_finite() {
                        let chars = text.chars().count().max(1) as f32;
                        let raw_blend = 0.65 * e0 + 0.35 * (nl / chars);
                        let neural_blend = if *from_personal {
                            raw_blend.max(-2.40)
                        } else {
                            raw_blend
                        };
                        *score += 1.25 * neural_blend;
                        *first_edge = e0;
                    }
                }
                pool.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            }
        }

        // Drop single-char prefix stubs (`共`) when a multi-char extension (`共和国`) scores competitively.
        let snapshot_scores: Vec<(String, f32)> =
            pool.iter().map(|(t, s, _, _)| (t.clone(), *s)).collect();
        pool.retain(|(text, score, from_personal, _)| {
            if *from_personal || text.chars().count() != 1 {
                return true;
            }
            !snapshot_scores.iter().any(|(longer, longer_score)| {
                longer.chars().count() >= 2
                    && longer.starts_with(text.as_str())
                    && *longer_score >= *score - 1.50
            })
        });

        // Apply desktop confidence gate (`0..=1` high-confidence item).
        if used_neural {
            pool.retain(|(_, score, from_personal, first_edge)| {
                *from_personal || (*score >= -1.80 && *first_edge >= -2.50)
            });
        } else {
            pool.retain(|(_, score, from_personal, _)| *from_personal || *score >= -1.60);
        }

        let max_out = usize::from(req.max_candidates).min(DESKTOP_MAX_PREDICTIONS);
        pool.truncate(max_out);
        let entries = pool
            .into_iter()
            .enumerate()
            .map(|(idx, (text, score, from_personal, _))| {
                let mut flags = 0_u8;
                if from_personal {
                    flags |= NEXT_WORD_RESULT_FLAG_PERSONAL;
                }
                if used_neural {
                    flags |= NEXT_WORD_RESULT_FLAG_NEURAL;
                }
                NextWordResultEntryPayload {
                    stable_id: (idx as u64) + 1,
                    text,
                    score,
                    flags,
                    subtitle: None,
                }
            })
            .collect();
        let inference_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        return NextWordResponsePayload {
            context_epoch: req.context_epoch,
            pool_revision: req.pool_revision,
            inference_us,
            entries,
        };
    }

    // Pure neural rerank mode (Android P2P QUIC datagram).
    #[cfg_attr(not(feature = "neural-ort"), allow(unused_mut))]
    let mut scores: Vec<(u64, f32, u8)> = req
        .candidates
        .iter()
        .map(|c| {
            let p_boost = if spoken_collocations::is_blunt_slang_blocked(&req.prev1)
                || spoken_collocations::is_blunt_slang_blocked(&c.text)
            {
                0.0
            } else {
                user_data_arc
                    .as_deref()
                    .filter(|_| !req.prev1.is_empty())
                    .map_or(0.0, |ud| ud.next_word_pair_boost(&req.prev1, &c.text, bucket))
            };
            let flags = if p_boost > 0.01 {
                NEXT_WORD_RESULT_FLAG_PERSONAL
            } else {
                0
            };
            (c.stable_id, c.base_score + p_boost, flags)
        })
        .collect();

    #[cfg(feature = "neural-ort")]
    if HOST_COMPUTE_TELEMETRY.has_neural_active()
        && let Some(neural_mtx) = PRIMARY_NEURAL.get()
        && req.candidates.len() <= ime_model_ort::MAX_NEURAL_CANDIDATES
    {
        let cand_refs: Vec<&str> = req.candidates.iter().map(|c| c.text.as_str()).collect();
        let neural_started = Instant::now();
        if let Ok(mut model) = neural_mtx.lock()
            && let Ok(neural_scores) = model.score_with_first_edge(
                &req.left_context,
                &cand_refs,
                ime_model_ort::MAX_NEURAL_CONTEXT_TOKENS,
            )
        {
            let neural_us =
                u64::try_from(neural_started.elapsed().as_micros()).unwrap_or(u64::MAX);
            HOST_COMPUTE_TELEMETRY.record_inference_sample(neural_us);
            for ((cand, slot), (nl, e0)) in req
                .candidates
                .iter()
                .zip(scores.iter_mut())
                .zip(neural_scores.into_iter())
            {
                if nl.is_finite() && e0.is_finite() {
                    let chars = cand.text.chars().count().max(1) as f32;
                    let neural_blend = 0.65 * e0 + 0.35 * (nl / chars);
                    slot.1 += 1.25 * neural_blend;
                    slot.2 |= NEXT_WORD_RESULT_FLAG_NEURAL;
                }
            }
        }
    }

    let entries = scores
        .into_iter()
        .map(|(stable_id, score, flags)| NextWordResultEntryPayload {
            stable_id,
            text: String::new(), // Compact QUIC datagram: client maps by stable_id.
            score,
            flags,
            subtitle: None,
        })
        .collect();
    let inference_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    NextWordResponsePayload {
        context_epoch: req.context_epoch,
        pool_revision: req.pool_revision,
        inference_us,
        entries,
    }
}

pub fn process_candidate_feedback_request(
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

pub fn resolve_abbreviation(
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
    let mut whole_entries = abbreviation_lexicon
        .query_abbreviation_key(&whole_key, MAX_ABBREVIATION_FINAL_CANDIDATES)?;
    whole_entries.retain(|c| !spoken_collocations::is_blunt_slang_blocked(&c.term));
    if !whole_entries.is_empty() {
        return Ok(Some(abbreviation_resolution(
            whole_entries,
            initials.len(),
            initials.len(),
        )));
    }
    for prefix_len in (2..=initials.len().min(MAX_ABBREVIATION_PREFIX_INITIALS)).rev() {
        let prefix_key = initials[..prefix_len].join(" ");
        let mut prefix_entries = abbreviation_lexicon
            .query_abbreviation_key(&prefix_key, MAX_ABBREVIATION_FINAL_CANDIDATES)?;
        prefix_entries.retain(|c| !spoken_collocations::is_blunt_slang_blocked(&c.term));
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

pub fn abbreviation_resolution(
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

pub(crate) fn parse_single_consonant_initial(
    raw_pinyin: &str,
    converted_prefix: &str,
    right_context: &str,
) -> Option<u8> {
    if !right_context.is_empty() {
        return None;
    }
    match raw_pinyin.as_bytes() {
        [b] if ime_types::is_pinyin_consonant_initial(*b)
            && !converted_prefix
                .chars()
                .next_back()
                .is_some_and(|ch| ch.is_ascii_alphanumeric()) =>
        {
            Some(*b)
        }
        [b, b'\''] if ime_types::is_pinyin_consonant_initial(*b) => Some(*b),
        _ => None,
    }
}

pub(crate) fn resolve_single_consonant_initial(
    lexicon: &Lexicon,
    initial: u8,
    raw_pinyin: &str,
    context: &str,
    sensitive_base_only: bool,
    limit: usize,
) -> io::Result<Option<CandidateResolution>> {
    static STANDALONE_ALL: OnceLock<HashMap<char, ime_lexicon::StandaloneCharacter>> =
        OnceLock::new();
    let standalone = STANDALONE_ALL.get_or_init(|| {
        standalone_characters::characters(&standalone_characters::StandaloneTerms {
            minimum_change: 0.0,
            increase_cap: 4.0,
            edges: 8,
            results: 4,
        })
    });
    let max_candidates = limit.clamp(1, MAX_PRODUCT_SINGLE_SYLLABLE_CANDIDATES);

    let mut trusted_by_char: HashMap<char, (String, f32)> = HashMap::new();
    let mut all_by_char: HashMap<char, (String, f32)> = HashMap::new();
    for &syl in mixed_abbreviation::MANDARIN_SYLLABLES {
        if syl.as_bytes().first() != Some(&initial) {
            continue;
        }
        for entry in lexicon.query_dictionary_key(syl, 32)? {
            let mut chars = entry.term.chars();
            let (Some(ch), None) = (chars.next(), chars.next()) else {
                continue;
            };
            if !standalone_characters::han(ch) {
                continue;
            }
            let lex_ln = entry.weight.max(0.0001).ln();
            let update_map = |map: &mut HashMap<char, (String, f32)>| {
                map.entry(ch)
                    .and_modify(|(best_py, best_ln)| {
                        if lex_ln > *best_ln {
                            *best_ln = lex_ln;
                            *best_py = entry.pinyin.clone();
                        }
                    })
                    .or_insert_with(|| (entry.pinyin.clone(), lex_ln));
            };
            if entry.source_role.is_trusted() {
                update_map(&mut trusted_by_char);
            }
            update_map(&mut all_by_char);
        }
    }

    let pool = if trusted_by_char.is_empty() {
        all_by_char
    } else {
        trusted_by_char
    };
    if pool.is_empty() {
        return Ok(None);
    }

    let lm = LATTICE_LM.get();
    let use_context = !sensitive_base_only
        && lm.is_some()
        && standalone_characters::context_has_han_tail(context);
    let init_tag = format!("init:{}", char::from(initial));

    const CLAUSE_FINAL_PARTICLES: &str = "吧吗呢嘛啦呀呗喽哇咯哟哩嘞";
    let mut scored: Vec<(f64, f32, char, String)> = Vec::with_capacity(pool.len());
    for (ch, (pinyin, lex_ln)) in pool {
        let mut buf = [0_u8; 4];
        let term = ch.encode_utf8(&mut buf);
        if spoken_collocations::is_blunt_slang_blocked(term) {
            continue;
        }
        let standalone_ln = standalone
            .get(&ch)
            .filter(|st| (lex_ln - st.weight_ln).abs() <= 0.75)
            .map_or(lex_ln, |st| lex_ln + st.change.min(2.2));
        let particle_empty_ctx_penalty = if !use_context && CLAUSE_FINAL_PARTICLES.contains(ch) {
            1.2
        } else {
            0.0
        };
        let prior = if let Some(lm) = lm {
            let uni = f64::from(lm.single_word_unigram_log_prob(term).unwrap_or(-14.5));
            0.60 * uni + 0.40 * (f64::from(standalone_ln) - 19.0) - particle_empty_ctx_penalty
        } else {
            f64::from(standalone_ln) - particle_empty_ctx_penalty
        };
        let score = if use_context && let Some(lm) = lm {
            let word_lp = lm.single_word_continuation_log_prob(context, term);
            let (char_lp, char_unk) = lm.char_continuation_score(context, term);
            let char_opt = (!char_unk).then_some(char_lp);
            let ctx_lp = match (word_lp, char_opt) {
                (Some(w), Some(c)) => Some(w.max(c)),
                (Some(w), None) => Some(w),
                (None, Some(c)) => Some(c),
                (None, None) => None,
            };
            if let Some(ctx_lp) = ctx_lp {
                0.75 * f64::from(ctx_lp) + 0.25 * prior
            } else {
                prior - 2.0
            }
        } else {
            prior
        };
        scored.push((score, lex_ln, ch, pinyin));
    }

    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    scored.truncate(max_candidates);
    if scored.is_empty() {
        return Ok(None);
    }

    let candidates = scored
        .into_iter()
        .map(|(score, _lex_ln, ch, pinyin)| {
            let term = ch.to_string();
            Candidate {
                stable_id: stable_candidate_id(&term, &init_tag).max(1),
                term: term.clone(),
                pinyin: pinyin.clone(),
                weight: score as f32,
                score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 1,
                    total_syllables: 1,
                },
                terms: vec![term],
                term_pinyin: vec![pinyin],
            }
        })
        .collect();

    Ok(Some(CandidateResolution {
        consumed_input_bytes: raw_pinyin.len(),
        candidates,
        kind: CandidateResolutionKind::Completion,
        correction: None,
        correction_cost: 0,
        correction_count: 0,
    }))
}

#[derive(Clone, Copy)]
pub struct DecodeModels<'a> {
    pub engine_generation_id: [u8; 32],
    pub personalization: Option<&'a PersonalizationState>,
    pub context_session: Option<&'a ContextSessionView>,
    pub dialogue_memory: Option<&'a Mutex<context_session::RecentDialogueMemory>>,
}

impl DecodeModels<'_> {
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn empty(engine_generation_id: [u8; 32]) -> Self {
        mixed_english::initialize_test_fixture();
        ascii_adjacency::initialize_test_fixture();
        world_names::initialize_test_fixture();
        Self {
            engine_generation_id,
            personalization: None,
            context_session: None,
            dialogue_memory: None,
        }
    }
}

pub fn tokenize_context_units(context: &str) -> Vec<String> {
    ContextFeaturesV2::extract(context).units().to_vec()
}

pub fn decode_immediate_context<'a>(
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
pub fn left_context_without_trailing_spaces(context: &str) -> &str {
    if TRAILING_SPACE_BOUNDARY.load(std::sync::atomic::Ordering::Relaxed) {
        return context;
    }
    let trimmed = context.trim_end_matches([' ', '\u{3000}']);
    if trimmed.len() != context.len() && standalone_characters::context_has_han_tail(trimmed) {
        trimmed
    } else {
        context
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodeContextDiagnostics {
    pub source: &'static str,
    pub snapshot_chars: usize,
    pub immediate_chars: usize,
    pub recent_clause_chars: usize,
    pub model_suffix_chars: usize,
    pub character_backoff_chars: usize,
    pub topic_feature_count: usize,
    pub content_epoch_current: bool,
}

pub fn decode_context_diagnostics(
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

pub fn process_decode_request(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    lexicon: &Lexicon,
    abbreviation_lexicon: Option<&Lexicon>,
    decoder: &mut IncrementalDecoder,
    models: DecodeModels<'_>,
) -> Result<Frame, Box<dyn Error>> {
    process_decode_request_with_classics(
        frame,
        nonce,
        protocol_minor,
        lexicon,
        abbreviation_lexicon,
        decoder,
        models,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn process_decode_request_with_classics(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    lexicon: &Lexicon,
    abbreviation_lexicon: Option<&Lexicon>,
    decoder: &mut IncrementalDecoder,
    models: DecodeModels<'_>,
    classics_enabled_override: Option<bool>,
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
    if payload.raw_pinyin.starts_with('/') {
        let (slash_enabled, full_punct, phrases) = if ime_preferences::active() {
            let cfg = ime_preferences::current();
            (
                cfg.preferences.general.slash_symbols,
                cfg.full_width_punctuation,
                if sensitive_base_only {
                    Vec::new()
                } else {
                    cfg.preferences.phrases.clone()
                },
            )
        } else {
            (true, true, Vec::new())
        };
        let response = if payload
            .expected_engine_generation_id
            .is_some_and(|expected| expected != models.engine_generation_id)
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
                engine_generation_id: models.engine_generation_id,
                lexicon_schema: LEXICON_SCHEMA_VERSION,
                decoder_schema: DECODER_SCHEMA_VERSION,
                consumed_input_bytes: 0,
                candidates: Vec::new(),
                candidate_subtitles: Vec::new(),
            }
        } else if !slash_enabled {
            DecodeResponsePayload {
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
                engine_generation_id: models.engine_generation_id,
                lexicon_schema: LEXICON_SCHEMA_VERSION,
                decoder_schema: DECODER_SCHEMA_VERSION,
                consumed_input_bytes: 0,
                candidates: Vec::new(),
                candidate_subtitles: Vec::new(),
            }
        } else {
            let user_snapshot = if sensitive_base_only {
                None
            } else {
                models.personalization.map(PersonalizationState::snapshot)
            };
            let bucket = current_learning_time_bucket();
            let classics_enabled = classics_enabled_override.unwrap_or_else(|| {
                !ime_preferences::active()
                    || ime_preferences::current()
                        .preferences
                        .general
                        .classics_candidates
            });
            let mut classics_slash_response: Option<DecodeResponsePayload> = None;
            if !sensitive_base_only
                && classics_enabled
                && let Some(hit) = resolve_classics_slash_query(
                    &payload.raw_pinyin,
                    usize::from(payload.max_candidates),
                    &phrases,
                    user_snapshot.as_deref(),
                    bucket,
                )
            {
                if let Some(personalization) = models.personalization
                    && !hit.classics_ids.is_empty()
                {
                    personalization.observe_classics_candidates(
                        nonce,
                        frame.header.context_id,
                        frame.header.generation,
                        hit.classics_ids,
                    );
                }
                let candidate_subtitles = if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
                    hit.subtitles
                } else {
                    Vec::new()
                };
                classics_slash_response = Some(DecodeResponsePayload {
                    rerank_preview: None,
                    context_rank_ticket: 0,
                    status: DecodeStatus::Ready,
                    resolution: hit.resolution,
                    correction: DecodeCorrectionKind::None,
                    correction_start: 0,
                    correction_end: 0,
                    corrected_syllable: String::new(),
                    context_epoch: payload.context_epoch,
                    elapsed_us: elapsed_us(started),
                    engine_generation_id: models.engine_generation_id,
                    lexicon_schema: LEXICON_SCHEMA_VERSION,
                    decoder_schema: DECODER_SCHEMA_VERSION,
                    consumed_input_bytes: u16::try_from(payload.raw_pinyin.len()).unwrap_or(0),
                    candidates: hit.candidates,
                    candidate_subtitles,
                });
            }
            if let Some(classics_resp) = classics_slash_response {
                classics_resp
            } else {
                let (candidates, dyn_subtitles) =
                    crate::symbols::query_slash_candidates_with_subtitles_at(
                        &payload.raw_pinyin,
                        usize::from(payload.max_candidates),
                        full_punct,
                        &phrases,
                        user_snapshot.as_deref(),
                        bucket,
                        !sensitive_base_only,
                        crate::dynamic_companions::LocalDateTimeSnapshot::now(),
                    );
                if !sensitive_base_only
                    && candidates.len() > 1
                    && let Some(personalization) = models.personalization
                {
                    let ids: Vec<u64> = candidates
                        .iter()
                        .skip(1)
                        .map(|c| c.stable_id)
                        .filter(|&id| crate::symbols::is_known_builtin_symbol_id(id))
                        .collect();
                    personalization.observe_symbol_candidates(
                        nonce,
                        frame.header.context_id,
                        frame.header.generation,
                        ids,
                    );
                }
                if candidates.is_empty() {
                    DecodeResponsePayload {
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
                        engine_generation_id: models.engine_generation_id,
                        lexicon_schema: LEXICON_SCHEMA_VERSION,
                        decoder_schema: DECODER_SCHEMA_VERSION,
                        consumed_input_bytes: 0,
                        candidates,
                        candidate_subtitles: Vec::new(),
                    }
                } else {
                    let resolution = if crate::symbols::slash_query_has_digit_continuation(
                        &payload.raw_pinyin,
                        &phrases,
                    ) {
                        DecodeResolutionKind::Completion
                    } else {
                        DecodeResolutionKind::Exact
                    };
                    let candidate_subtitles = if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR
                    {
                        dyn_subtitles
                            .into_iter()
                            .filter_map(|(id, sub)| {
                                sanitize_candidate_subtitle(Some(&sub)).map(|s| (id, s))
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    DecodeResponsePayload {
                        rerank_preview: None,
                        context_rank_ticket: 0,
                        status: DecodeStatus::Ready,
                        resolution,
                        correction: DecodeCorrectionKind::None,
                        correction_start: 0,
                        correction_end: 0,
                        corrected_syllable: String::new(),
                        context_epoch: payload.context_epoch,
                        elapsed_us: elapsed_us(started),
                        engine_generation_id: models.engine_generation_id,
                        lexicon_schema: LEXICON_SCHEMA_VERSION,
                        decoder_schema: DECODER_SCHEMA_VERSION,
                        consumed_input_bytes: payload.raw_pinyin.len() as u16,
                        candidates,
                        candidate_subtitles,
                    }
                }
            }
        };
        return Frame::new_with_minor(
            protocol_minor,
            MessageKind::DecodeResponse,
            response.encode_for_minor(protocol_minor)?,
            nonce,
            frame.header.request_id,
            frame.header.context_id,
            frame.header.generation,
        )
        .map_err(Into::into);
    }
    // One accidentally repeated key (docs/132): the whole decode runs on the repaired input, so it
    // is ranked like clean typing, and the consumed bytes are mapped back to what was typed.
    let rewriting = !REPEATED_KEY_OFF.load(std::sync::atomic::Ordering::Relaxed)
        && payload.right_context.is_empty()
        && (sensitive_base_only
            || !ime_preferences::active()
            || configured_phrase_candidates(
                &payload.raw_pinyin,
                usize::from(payload.max_candidates),
                &ime_preferences::current(),
            )
            .is_empty());
    let decode = |raw: Option<&str>, decoder: &mut IncrementalDecoder| {
        let view_payload = raw.map(|raw| DecodeRequestPayload {
            raw_pinyin: raw.to_owned(),
            ..payload.clone()
        });
        decode_view_with_classics(
            frame,
            nonce,
            protocol_minor,
            view_payload.as_ref().unwrap_or(&payload),
            lexicon,
            abbreviation_lexicon,
            decoder,
            models,
            classics_enabled_override,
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
            let rewrite_top_slang = view
                .response
                .candidates
                .first()
                .is_some_and(|c| spoken_collocations::is_blunt_slang_blocked(&c.text));
            let rewrite_accepted = if !rewrite_top_slang
                && repeated_key::has_complete_candidate(&view.response, rewrite.corrected.len())
            {
                rewrite.map_back(lexicon, &mut view.response);
                retain_non_slang_response_candidates(&mut view.response)
            } else {
                false
            };
            if rewrite_accepted {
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
            } else {
                let user_chose_first = literal.response.candidates.first().is_some_and(|first| {
                    models.personalization.is_some_and(|personalization| {
                        user_chose(
                            &personalization.snapshot(),
                            first.stable_id,
                            current_learning_time_bucket(),
                        )
                    })
                });
                if allows_soft_repair_lanes(sensitive_base_only, repairing, user_chose_first) {
                    let repair_context =
                        format!("{immediate_context}{}", payload.converted_prefix);
                    if let Some(soft) = soft_typo_repair_view(
                        &payload,
                        &repair_context,
                        lexicon,
                        decoder,
                        &literal,
                        |raw, decoder| decode(Some(raw), decoder),
                    )? {
                        println!("soft_typo_rewrite request_id={}", frame.header.request_id);
                        literal = soft;
                    } else {
                        match uv_soft_repair_view(
                            &payload,
                            &repair_context,
                            lexicon,
                            decoder,
                            &mut literal,
                            |raw, decoder| decode(Some(raw), decoder),
                        )? {
                            UvSoftRepairOutcome::Promoted(uv_view) => {
                                println!("uv_soft_rewrite request_id={}", frame.header.request_id);
                                literal = uv_view;
                            }
                            UvSoftRepairOutcome::InjectedSecondary => {
                                println!(
                                    "uv_soft_secondary request_id={}",
                                    frame.header.request_id
                                );
                            }
                            UvSoftRepairOutcome::None => {
                                if let Some(rescued) = context_gated_typo_rescue_view(
                                    &payload,
                                    &repair_context,
                                    lexicon,
                                    decoder,
                                    &literal,
                                    |raw, decoder| decode(Some(raw), decoder),
                                )? {
                                    println!(
                                        "context_typo_rescue_rewrite request_id={}",
                                        frame.header.request_id
                                    );
                                    literal = rescued;
                                }
                            }
                        }
                    }
                }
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
                        && !view
                            .response
                            .candidates
                            .first()
                            .is_some_and(|c| spoken_collocations::is_blunt_slang_blocked(&c.text))
                        && view
                            .first_reading
                            .as_ref()
                            .is_some_and(|first| rewrite.joins_a_word(first));
                    let vowel_accepted = if kept {
                        rewrite.map_back(lexicon, &mut view.response);
                        retain_non_slang_response_candidates(&mut view.response)
                    } else {
                        false
                    };
                    if vowel_accepted {
                        if let (Some(before), Some(after)) = (
                            literal.first_reading.as_ref(),
                            view.first_reading.as_ref(),
                        ) && has_host_language_model()
                        {
                            // Test endpoints only (the switch): the trace carries the input.
                            let context = format!("{immediate_context}{}", payload.converted_prefix);
                            let mut cache = std::collections::HashMap::new();
                            if let (Some(literal_score), Some(rewrite_score)) = (
                                score_host_text(&context, &before.text, &mut cache),
                                score_host_text(&context, &after.text, &mut cache),
                            ) {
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
                        }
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
    if !sensitive_base_only {
        let sym_enabled = !ime_preferences::active()
            || ime_preferences::current()
                .preferences
                .general
                .symbol_candidates;
        let allow_symbol_companions = protocol_minor >= PARTIAL_DECODE_CANDIDATES_PROTOCOL_MINOR
            || usize::from(response.consumed_input_bytes) == payload.raw_pinyin.len();
        if sym_enabled && payload.right_context.is_empty() && allow_symbol_companions {
            let user_snapshot = models.personalization.map(PersonalizationState::snapshot);
            let dyn_subtitles = crate::symbols::inject_pinyin_symbol_companions_with_subtitles_at(
                &payload.raw_pinyin,
                usize::from(payload.max_candidates),
                &mut response,
                user_snapshot.as_deref(),
                current_learning_time_bucket(),
                !sensitive_base_only,
                crate::dynamic_companions::LocalDateTimeSnapshot::now(),
            );
            if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
                for (id, sub) in dyn_subtitles {
                    if let Some(clean) = sanitize_candidate_subtitle(Some(&sub))
                        && !response.candidate_subtitles.iter().any(|(eid, _)| *eid == id)
                    {
                        response.candidate_subtitles.push((id, clean));
                    }
                }
            }
            if response.candidates.len() > 1
                && let Some(personalization) = models.personalization
            {
                let ids: Vec<u64> = response
                    .candidates
                    .iter()
                    .skip(1)
                    .map(|c| c.stable_id)
                    .filter(|&id| crate::symbols::is_known_builtin_symbol_id(id))
                    .collect();
                personalization.observe_symbol_candidates(
                    nonce,
                    frame.header.context_id,
                    frame.header.generation,
                    ids,
                );
            }
        }
        let lua_ext = HOST_LUA_EXTENSION
            .read()
            .ok()
            .and_then(|g| g.clone());
        if let Some(lua_ext) = lua_ext {
            lua_ext.apply_to_decode_response(&payload.raw_pinyin, &immediate_context, &mut response);
        }
    }
    if let (Some(mut observed), Some(personalization)) =
        (view.observed.take(), models.personalization)
    {
        if !response.candidates.is_empty() {
            let previous = std::mem::take(&mut observed.candidates);
            let mut reconciled = Vec::with_capacity(response.candidates.len());
            for (idx, cand) in response.candidates.iter().enumerate() {
                if let Some(mut existing) =
                    previous.iter().find(|o| o.stable_id == cand.stable_id).cloned()
                {
                    existing.shown_rank = idx + 1;
                    reconciled.push(existing);
                } else {
                    reconciled.push(ObservedCandidate {
                        stable_id: cand.stable_id,
                        text: cand.text.clone(),
                        consumed_input_bytes: usize::from(cand.consumed_input_bytes),
                        before_nextword_rank: idx + 1,
                        before_personalization_rank: idx + 1,
                        shown_rank: idx + 1,
                    });
                }
            }
            observed.candidates = reconciled;
            observed.shown_top1 = response.candidates[0].text.clone();
        }
        personalization.observe_decode(observed);
    }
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

/// Filters Tier-2 blunt slang out of a rewritten/corrected `DecodeResponsePayload` while keeping
/// `base_rank`, `candidate_subtitles`, and `NoCandidates` invariants strictly valid for
/// `DecodeResponsePayload::validate_for_minor`. Returns `true` iff at least one candidate survives.
fn retain_non_slang_response_candidates(response: &mut DecodeResponsePayload) -> bool {
    response
        .candidates
        .retain(|c| !spoken_collocations::is_blunt_slang_blocked(&c.text));
    if response.candidates.is_empty() {
        response.status = DecodeStatus::NoCandidates;
        response.resolution = DecodeResolutionKind::None;
        response.correction = DecodeCorrectionKind::None;
        response.correction_start = 0;
        response.correction_end = 0;
        response.corrected_syllable.clear();
        response.consumed_input_bytes = 0;
        response.candidate_subtitles.clear();
        response.rerank_preview = None;
        return false;
    }
    for (idx, cand) in response.candidates.iter_mut().enumerate() {
        cand.base_rank = u8::try_from(idx).unwrap_or(u8::MAX);
    }
    if !response.candidate_subtitles.is_empty() {
        response
            .candidate_subtitles
            .retain(|(id, _)| response.candidates.iter().any(|c| c.stable_id == *id));
    }
    true
}

/// Rule T (docs/132): the decode of the chosen repair of one mistyped key, mapped back to the
/// typed input, or `None` to keep the typed input's own decode. It applies when the typed input
/// is broken (`typo_repair::broken`) and its own decode has no complete row or only the lexicon's
/// own repair. Each repair is read by the lexicon alone (`typo_repair::FEATURE_PATHS`,
/// `FEATURE_BEAM`) and scored by the character model after the context less its edit cost; the
/// best is decoded in full, and so is the second when it is within `SECOND_DECODE_GAP`, the two
/// then compared on their own first complete rows.
pub fn typo_repair_view(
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
    if !has_host_language_model() {
        return Ok(None);
    }
    let repairs = typo_repair::repairs(lexicon, raw);
    if repairs.is_empty() {
        return Ok(None);
    }
    let mut cache = std::collections::HashMap::new();
    let mut language = |text: &str| {
        score_host_text(context, text, &mut cache)
            .map_or(-64.0, |s| s.log_probability)
    };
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
            if spoken_collocations::is_blunt_slang_blocked(&best.text) {
                return None;
            }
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
        // Never overwrite an already-complete single-edit literal decode with a stacked second
        // correction inside `decode(&repair.corrected)` (e.g. `zvpai -> xvpai -> xvlai`).
        if literal_complete && view.response.correction != DecodeCorrectionKind::None {
            continue;
        }
        let Some(text) = view
            .response
            .candidates
            .iter()
            .find(|candidate| usize::from(candidate.consumed_input_bytes) == repair.corrected.len())
            .map(|candidate| candidate.text.clone())
        else {
            continue;
        };
        if spoken_collocations::is_blunt_slang_blocked(&text) {
            continue;
        }
        let full = typo_repair::score(language(&text), repair.edit);
        if best.as_ref().is_none_or(|(kept, _, _)| full > *kept) {
            best = Some((full, repair, view));
        }
    }
    let Some((rep_score, repair, mut view)) = best else {
        return Ok(None);
    };
    // If the literal decode already promoted a full-input English/mixed token to #1
    // (e.g. `teams` -> `Teams`, `obsidian` -> `Obsidian`, `yongworddakai` -> `用Word打开`),
    // only allow typo repair to overwrite it when the repaired reading produces an `Exact`
    // `Trusted` Chinese dictionary word (e.g. `node` -> `你的`, `kafka` -> `卡卡`), never a
    // multi-word fragment (`特阿玛`, `用我热打开`) or a `RecallOnly` transliteration (`波斯蒂安`).
    if literal.response.candidates.first().is_some_and(|c| {
        usize::from(c.consumed_input_bytes) == raw.len()
            && c.text.chars().any(|ch| ch.is_ascii_alphabetic())
    }) {
        let repaired_is_trusted_exact = view.response.resolution == DecodeResolutionKind::Exact
            && view.response.candidates.first().is_some_and(|rep_top| {
                lexicon.query(&repair.corrected, 8).ok().is_some_and(|rows| {
                    rows.iter()
                        .any(|e| e.term == rep_top.text && e.source_role.is_trusted())
                })
            });
        if !repaired_is_trusted_exact {
            return Ok(None);
        }
    }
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
        if [&lit_text, &rep_text].iter().any(|text| {
            score_host_text(context, text, &mut unknown_cache)
                .is_none_or(|s| s.unknown_characters)
        }) {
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
    if !retain_non_slang_response_candidates(&mut view.response) {
        return Ok(None);
    }
    preserve_literal_english_second_row(
        &mut view,
        literal,
        raw.len(),
        usize::from(payload.max_candidates),
    );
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

/// Preserves a full-input English candidate from the literal decode (e.g. `kafka`, `node`, `code`)
/// at rank #2 when a 1-edit Chinese typo repair rewrites the raw input to pure pinyin (`kaka`,
/// `nide`, `cuode`), respecting `max_candidates >= 2`, keeping `candidate_subtitles` valid, and
/// synchronizing `observed` / `recall_ledger` via `observe_shown_rows`.
fn preserve_literal_english_second_row(
    view: &mut DecodeView,
    literal: &DecodeView,
    raw_len: usize,
    max_candidates: usize,
) {
    if max_candidates < 2 {
        return;
    }
    if let Some(en_cand) = literal
        .response
        .candidates
        .iter()
        .find(|c| {
            usize::from(c.consumed_input_bytes) == raw_len
                && c.consumed_input_bytes <= view.response.consumed_input_bytes
                && c.text.chars().any(|ch| ch.is_ascii_alphabetic())
        })
        .cloned()
        && !view
            .response
            .candidates
            .iter()
            .any(|c| c.stable_id == en_cand.stable_id || c.text == en_cand.text)
    {
        typo_repair::preserve_literal_second_row(
            &mut view.response,
            &en_cand,
            max_candidates,
            candidate_page_size(),
        );
        if !view.response.candidate_subtitles.is_empty() {
            let valid_ids: std::collections::HashSet<u64> = view
                .response
                .candidates
                .iter()
                .map(|c| c.stable_id)
                .collect();
            view.response
                .candidate_subtitles
                .retain(|(id, _)| valid_ids.contains(id));
        }
        observe_shown_rows(view, literal);
    }
}

pub const SOFT_TYPO_MIN_INPUT_BYTES: usize = 6;
pub const SOFT_TYPO_MAX_INPUT_BYTES: usize = 24;
pub const SOFT_TYPO_PREFILTER_MARGIN: f64 = 1.5;
pub const SOFT_TYPO_PROMOTE_MARGIN: f64 = 3.0;
pub const SOFT_TYPO_EMPTY_SHORT_PROMOTE_MARGIN: f64 = 6.5;
/// Repairs given a full lexicon decode per keystroke, cheapest edits first, and the time they may
/// take together: each costs about a millisecond and the input already split (docs/155 review).
pub const SOFT_TYPO_MAX_REPAIRS: usize = 24;
pub const SOFT_TYPO_PREFILTER_BUDGET: Duration = Duration::from_millis(8);

/// Single-fragment (`lit_single_terms == 1 && total_syls <= 4`, e.g. `1+2`/`1+3` accidental
/// valid-syllable typos like `杂|排序 -> 再|排序`) strict anti-hijack gates. Sentences with
/// `total_syls >= 5` and a single isolated function/verb character already have `>= 80%`
/// multi-char word coverage and must never enter single-fragment rewriting.
const SOFT_TYPO_SINGLE_FRAG_MAX_SYLLABLES: usize = 4;
const SOFT_TYPO_SINGLE_FRAG_MAX_LIT_PER_CHAR_LP: f64 = -7.0;
const SOFT_TYPO_SINGLE_FRAG_MIN_REP_PER_CHAR_LP: f64 = -6.0;
const SOFT_TYPO_SINGLE_FRAG_PREFILTER_MARGIN: f64 = 1.8;
const SOFT_TYPO_SINGLE_FRAG_MERGE_EMPTY_SHORT_MARGIN: f64 = 2.5;
const SOFT_TYPO_SINGLE_FRAG_MERGE_PROMOTE_MARGIN: f64 = 2.0;
const SOFT_TYPO_SINGLE_FRAG_KEEP_EMPTY_SHORT_MARGIN: f64 = 3.0;
const SOFT_TYPO_SINGLE_FRAG_KEEP_PROMOTE_MARGIN: f64 = 2.2;

/// Layer-3 ambiguous `lu <-> lv` / `nu <-> nv` soft-repair gates.
const UV_SOFT_MIN_INPUT_BYTES: usize = 4;
const UV_SOFT_STRONG_EXACT_WEIGHT: f32 = 20_000.0;
const UV_SOFT_MIN_PROMOTE_EXACT_WEIGHT: f32 = 50_000.0;
const UV_SOFT_DOMINANCE_RATIO: f32 = 10.0;
const UV_SOFT_WEAK_LIT_MIN_LM_DIFF: f64 = 3.6;
const UV_SOFT_DOMINANCE_MIN_LM_DIFF: f64 = 0.5;
const UV_SOFT_MIN_REP_PER_CHAR_LP: f64 = -6.0;
const UV_SOFT_STRONG_LIT_CONTEXT_LM_DIFF: f64 = 4.5;
const UV_SOFT_STRONG_LIT_CONTEXT_REP_PER_CHAR: f64 = -4.5;
const UV_SOFT_SECONDARY_MIN_LM_DIFF: f64 = -1.5;

/// Unified privacy & setting gate for post-decode soft-repair lanes (`SAFE-001`).
///
/// Under `SensitiveBaseOnly` (password / PIN fields), all soft typo rewrites, Layer-3 `u/v`
/// promotion/injection, and context-gated typo rescue are strictly short-circuited.
#[must_use]
pub(crate) fn allows_soft_repair_lanes(
    sensitive_base_only: bool,
    repairing: bool,
    user_chose_first: bool,
) -> bool {
    !sensitive_base_only
        && repairing
        && !TYPO_REPAIR_OFF.load(std::sync::atomic::Ordering::Relaxed)
        && !SOFT_TYPO_REPAIR_OFF.load(std::sync::atomic::Ordering::Relaxed)
        && !user_chose_first
}

/// Outcome of the Layer-3 ambiguous `lu <-> lv` / `nu <-> nv` soft-repair pass.
pub enum UvSoftRepairOutcome {
    None,
    Promoted(DecodeView),
    InjectedSecondary,
}

/// Soft-gated single-key repair for "accidental-valid-syllable" typos whose literal decode is
/// complete and uncorrected, yet highly fragmented and implausible (`henbangxixie -> 很棒谢谢`,
/// or a severely implausible `1+multi` single-fragment reading such as `杂|排序 -> 再|排序`).
///
/// Only finished `Decoded` input is repaired (not a completion still being typed), never a first
/// the user's own learning put there or one the character model cannot score, and only within
/// the single-syllable fragments: a word the reading already has is not an accidental split.
pub fn soft_typo_repair_view(
    payload: &DecodeRequestPayload,
    context: &str,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &DecodeView,
    decode: impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
) -> Result<Option<DecodeView>, Box<dyn Error>> {
    if !has_host_language_model() {
        return Ok(None);
    }
    let mut cache = std::collections::HashMap::new();
    soft_typo_repair_view_with_scorer(
        payload,
        context,
        lexicon,
        decoder,
        literal,
        decode,
        |ctx, text| score_host_text(ctx, text, &mut cache),
    )
}

fn soft_typo_repair_view_with_scorer(
    payload: &DecodeRequestPayload,
    context: &str,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &DecodeView,
    mut decode: impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
    mut score_text: impl FnMut(&str, &str) -> Option<HostTextScore>,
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
    let extra_classifier = |_num: &str, _clf: &str| false;
    let (total_syls, lit_single_terms, win_first, win_last) = typo_repair::soft_typo_window(
        raw,
        &first_reading.text,
        &first_reading.term_pinyin,
        extra_classifier,
    );
    let single_fragment_mode =
        lit_single_terms == 1 && total_syls <= SOFT_TYPO_SINGLE_FRAG_MAX_SYLLABLES;
    if total_syls < 3 || (lit_single_terms < 2 && !single_fragment_mode) {
        return Ok(None);
    }
    let Some(lit_score) = score_text(context, &first_reading.text) else {
        return Ok(None);
    };
    let lit_chars = first_reading.text.chars().count().max(1) as f64;
    let max_per_char_lp = if single_fragment_mode {
        SOFT_TYPO_SINGLE_FRAG_MAX_LIT_PER_CHAR_LP
    } else {
        -5.8
    };
    // A literal the model cannot score is not implausible for it (character_language.rs).
    if lit_score.unknown_characters
        || lit_score.log_probability / lit_chars > max_per_char_lp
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
    let prefilter_margin = if single_fragment_mode {
        SOFT_TYPO_SINGLE_FRAG_PREFILTER_MARGIN
    } else {
        SOFT_TYPO_PREFILTER_MARGIN
    };
    let prefilter_started = Instant::now();
    let mut best_prefilter: Option<(f64, &typo_repair::Repair)> = None;
    for repair in &repairs {
        if prefilter_started.elapsed() > SOFT_TYPO_PREFILTER_BUDGET {
            break;
        }
        let prefilter_top_k = if single_fragment_mode {
            typo_repair::FEATURE_BEAM
        } else {
            1
        };
        let Ok(results) = lexicon.decode_bounded(
            &repair.corrected,
            prefilter_top_k,
            typo_repair::FEATURE_BEAM,
            typo_repair::FEATURE_PATHS,
        ) else {
            continue;
        };
        for best in results {
            if spoken_collocations::is_blunt_slang_blocked(&best.text) {
                continue;
            }
            let (rep_syls, rep_single_terms, _, _) = typo_repair::soft_typo_window(
                &repair.corrected,
                &best.text,
                &best.term_pinyin,
                extra_classifier,
            );
            if single_fragment_mode {
                if rep_syls != total_syls || rep_single_terms > 1 {
                    continue;
                }
            } else if rep_single_terms >= lit_single_terms {
                continue;
            }
            let Some(s) = score_text(context, &best.text) else {
                continue;
            };
            if s.unknown_characters {
                continue;
            }
            if single_fragment_mode {
                let best_chars = best.text.chars().count().max(1) as f64;
                if s.log_probability / best_chars < SOFT_TYPO_SINGLE_FRAG_MIN_REP_PER_CHAR_LP {
                    continue;
                }
            }
            let adj = typo_repair::score(s.log_probability, repair.edit);
            if adj - lit_score.log_probability >= prefilter_margin
                && best_prefilter.is_none_or(|(kept, _)| adj > kept)
            {
                best_prefilter = Some((adj, repair));
            }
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
        || spoken_collocations::is_blunt_slang_blocked(&rep_first.text)
        || rep_view.response.correction != DecodeCorrectionKind::None
        || !matches!(
            rep_view.response.resolution,
            DecodeResolutionKind::Exact | DecodeResolutionKind::Decoded
        )
        || !repeated_key::has_complete_candidate(&rep_view.response, repair.corrected.len())
    {
        return Ok(None);
    }
    let (rep_syls_full, rep_single_full, _, _) = typo_repair::soft_typo_window(
        &repair.corrected,
        &rep_first.text,
        &rep_first.term_pinyin,
        extra_classifier,
    );
    let rep_chars = rep_first.text.chars().count();
    let short_empty_ctx = context.trim().is_empty() && lit_chars <= 4.0;
    let required_margin = if single_fragment_mode {
        if rep_syls_full != total_syls || rep_single_full > 1 {
            return Ok(None);
        }
        if rep_single_full == 0 {
            if short_empty_ctx {
                SOFT_TYPO_SINGLE_FRAG_MERGE_EMPTY_SHORT_MARGIN
            } else {
                SOFT_TYPO_SINGLE_FRAG_MERGE_PROMOTE_MARGIN
            }
        } else if short_empty_ctx {
            SOFT_TYPO_SINGLE_FRAG_KEEP_EMPTY_SHORT_MARGIN
        } else {
            SOFT_TYPO_SINGLE_FRAG_KEEP_PROMOTE_MARGIN
        }
    } else {
        let lattice_extra = 1.5;
        let margin = if short_empty_ctx {
            if rep_chars == 3 && rep_single_full > 0 {
                return Ok(None);
            }
            SOFT_TYPO_EMPTY_SHORT_PROMOTE_MARGIN + lattice_extra
        } else {
            SOFT_TYPO_PROMOTE_MARGIN + lattice_extra
        };
        if rep_single_full >= lit_single_terms {
            return Ok(None);
        }
        margin
    };
    let Some(full_score) = score_text(context, &rep_first.text) else {
        return Ok(None);
    };
    if full_score.unknown_characters
        || (single_fragment_mode
            && full_score.log_probability / (rep_chars.max(1) as f64)
                < SOFT_TYPO_SINGLE_FRAG_MIN_REP_PER_CHAR_LP)
        || typo_repair::score(full_score.log_probability, repair.edit) - lit_score.log_probability
            < required_margin
    {
        return Ok(None);
    }
    if !repair.map_back(lexicon, raw.len(), &mut rep_view.response) {
        return Ok(None);
    }
    if !retain_non_slang_response_candidates(&mut rep_view.response) {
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

fn trusted_exact_reading_weight(lexicon: &Lexicon, reading: &repeated_key::Reading) -> f32 {
    let key = reading.term_pinyin.join(" ");
    let Ok(candidates) = lexicon.query_dictionary_key(&key, 8) else {
        return 0.0;
    };
    candidates
        .into_iter()
        .find(|c| c.term == reading.text && c.source_role == LexiconLayerRole::Trusted)
        .map_or(0.0, |c| c.weight)
}

/// Layer-3 high-confidence soft repair for ambiguous valid `lu <-> lv` / `nu <-> nv` syllables.
///
/// Anti-hijack design:
/// - Fast-exits in nanoseconds unless `raw_pinyin` contains `"lu"`, `"lv"`, `"nu"`, or `"nv"`.
/// - High-weight trusted exact words (e.g. `路口`, `努力`, `录音`, `路线`, `怒火`, `绿色`,
///   `律师`, `女儿`) are never displaced in cold start; when a stronger `u<->v` exact twin exists
///   (e.g. `路由` vs `旅游`), the twin is surfaced at row #2 in cold start and only promotes to
///   Top-1 when active context gives an overwhelming LM advantage (`出去 + luyou -> 旅游`).
/// - Low-weight / obscure exact words or fragmented decodes (e.g. `卢瑟 -> 绿色`, `奴性 -> 女性`,
///   `路行 -> 旅行`, `努尔 -> 女儿`) promote to Top-1 with the literal reading preserved at row #2.
pub fn uv_soft_repair_view(
    payload: &DecodeRequestPayload,
    context: &str,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &mut DecodeView,
    decode: impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
) -> Result<UvSoftRepairOutcome, Box<dyn Error>> {
    if !has_host_language_model() {
        return Ok(UvSoftRepairOutcome::None);
    }
    let mut cache = std::collections::HashMap::new();
    uv_soft_repair_view_with_scorer(
        payload,
        context,
        lexicon,
        decoder,
        literal,
        decode,
        |ctx, text| score_host_text(ctx, text, &mut cache),
    )
}

#[allow(clippy::too_many_lines)]
fn uv_soft_repair_view_with_scorer(
    payload: &DecodeRequestPayload,
    context: &str,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &mut DecodeView,
    mut decode: impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
    mut score_text: impl FnMut(&str, &str) -> Option<HostTextScore>,
) -> Result<UvSoftRepairOutcome, Box<dyn Error>> {
    let raw = payload.raw_pinyin.as_str();
    if !(raw.contains("lu") || raw.contains("lv") || raw.contains("nu") || raw.contains("nv")) {
        return Ok(UvSoftRepairOutcome::None);
    }
    if !(UV_SOFT_MIN_INPUT_BYTES..=SOFT_TYPO_MAX_INPUT_BYTES).contains(&raw.len())
        || !raw.bytes().all(|byte| byte.is_ascii_lowercase())
        || literal.is_mixed_abbreviation
        || literal.response.correction != DecodeCorrectionKind::None
        || !matches!(
            literal.response.resolution,
            DecodeResolutionKind::Exact | DecodeResolutionKind::Decoded
        )
        || !repeated_key::has_complete_candidate(&literal.response, raw.len())
        || literal.observed.as_ref().is_some_and(|observed| {
            observed.personalization_changed_top1
                || observed.exact_context_promoted
                || observed.surface_recency_promoted
        })
    {
        return Ok(UvSoftRepairOutcome::None);
    }
    let Some(first_reading) = literal.first_reading.as_ref() else {
        return Ok(UvSoftRepairOutcome::None);
    };
    let repairs = typo_repair::uv_ambiguous_repairs(lexicon, raw, &first_reading.term_pinyin);
    if repairs.is_empty() {
        return Ok(UvSoftRepairOutcome::None);
    }
    let Some(lit_score) = score_text(context, &first_reading.text) else {
        return Ok(UvSoftRepairOutcome::None);
    };
    if lit_score.unknown_characters {
        return Ok(UvSoftRepairOutcome::None);
    }
    let lit_chars = first_reading.text.chars().count().max(1) as f64;
    let lit_per_char = lit_score.log_probability / lit_chars;
    let lit_exact_w = if literal.response.resolution == DecodeResolutionKind::Exact {
        trusted_exact_reading_weight(lexicon, first_reading)
    } else {
        0.0
    };
    let has_context = !context.trim().is_empty();

    let prefilter_started = Instant::now();
    let mut best_prefilter: Option<(f64, &typo_repair::Repair)> = None;
    for repair in &repairs {
        if prefilter_started.elapsed() > SOFT_TYPO_PREFILTER_BUDGET {
            break;
        }
        let (probe_text, probe_exact_w) = match lexicon.query(&repair.corrected, 1) {
            Ok(mut exact) if !exact.is_empty() && exact[0].source_role == LexiconLayerRole::Trusted => {
                let top = exact.swap_remove(0);
                (top.term, top.weight)
            }
            _ => {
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
                (best.text, 0.0)
            }
        };
        if probe_text == first_reading.text
            || spoken_collocations::is_blunt_slang_blocked(&probe_text)
        {
            continue;
        }
        let Some(probe_score) = score_text(context, &probe_text) else {
            continue;
        };
        if probe_score.unknown_characters {
            continue;
        }
        let probe_chars = probe_text.chars().count().max(1) as f64;
        let probe_per_char = probe_score.log_probability / probe_chars;
        let probe_lm_diff = probe_score.log_probability - lit_score.log_probability;

        let qualifies = if lit_exact_w < UV_SOFT_STRONG_EXACT_WEIGHT {
            let lm_pass = probe_lm_diff >= UV_SOFT_WEAK_LIT_MIN_LM_DIFF - 0.5
                && probe_per_char >= UV_SOFT_MIN_REP_PER_CHAR_LP - 0.5;
            let dominance_pass = probe_exact_w >= UV_SOFT_MIN_PROMOTE_EXACT_WEIGHT
                && probe_exact_w >= lit_exact_w * UV_SOFT_DOMINANCE_RATIO
                && probe_lm_diff >= UV_SOFT_DOMINANCE_MIN_LM_DIFF - 0.2
                && probe_per_char >= UV_SOFT_MIN_REP_PER_CHAR_LP - 0.5;
            lm_pass || dominance_pass
        } else {
            let ctx_promote = has_context
                && probe_lm_diff >= UV_SOFT_STRONG_LIT_CONTEXT_LM_DIFF - 0.5
                && probe_per_char >= UV_SOFT_STRONG_LIT_CONTEXT_REP_PER_CHAR - 0.5;
            let secondary = probe_exact_w >= UV_SOFT_MIN_PROMOTE_EXACT_WEIGHT
                && probe_exact_w > lit_exact_w
                && probe_lm_diff >= UV_SOFT_SECONDARY_MIN_LM_DIFF - 0.3;
            ctx_promote || secondary
        };
        if !qualifies {
            continue;
        }
        let adj = typo_repair::score(probe_score.log_probability, repair.edit);
        if best_prefilter.is_none_or(|(kept, _)| adj > kept) {
            best_prefilter = Some((adj, repair));
        }
    }

    let Some((_, repair)) = best_prefilter else {
        return Ok(UvSoftRepairOutcome::None);
    };
    let mut rep_view = decode(&repair.corrected, decoder)?;
    let Some(rep_first) = rep_view.first_reading.as_ref() else {
        return Ok(UvSoftRepairOutcome::None);
    };
    if rep_first.text == first_reading.text
        || spoken_collocations::is_blunt_slang_blocked(&rep_first.text)
        || rep_view.response.correction != DecodeCorrectionKind::None
        || !matches!(
            rep_view.response.resolution,
            DecodeResolutionKind::Exact | DecodeResolutionKind::Decoded
        )
        || !repeated_key::has_complete_candidate(&rep_view.response, repair.corrected.len())
    {
        return Ok(UvSoftRepairOutcome::None);
    }
    let Some(full_score) = score_text(context, &rep_first.text) else {
        return Ok(UvSoftRepairOutcome::None);
    };
    if full_score.unknown_characters {
        return Ok(UvSoftRepairOutcome::None);
    }
    let rep_chars = rep_first.text.chars().count().max(1) as f64;
    let rep_per_char = full_score.log_probability / rep_chars;
    let lm_diff = full_score.log_probability - lit_score.log_probability;
    let rep_exact_w = if rep_view.response.resolution == DecodeResolutionKind::Exact {
        trusted_exact_reading_weight(lexicon, rep_first)
    } else {
        0.0
    };

    let should_promote = if lit_exact_w < UV_SOFT_STRONG_EXACT_WEIGHT {
        let required_lm_diff = if lit_per_char > UV_SOFT_MIN_REP_PER_CHAR_LP {
            UV_SOFT_STRONG_LIT_CONTEXT_LM_DIFF
        } else {
            UV_SOFT_WEAK_LIT_MIN_LM_DIFF
        };
        let lm_promote = lm_diff >= required_lm_diff && rep_per_char >= UV_SOFT_MIN_REP_PER_CHAR_LP;
        let dominance_promote = rep_exact_w >= UV_SOFT_MIN_PROMOTE_EXACT_WEIGHT
            && rep_exact_w >= lit_exact_w * UV_SOFT_DOMINANCE_RATIO
            && lm_diff >= UV_SOFT_DOMINANCE_MIN_LM_DIFF
            && rep_per_char >= UV_SOFT_MIN_REP_PER_CHAR_LP;
        lm_promote || dominance_promote
    } else {
        has_context
            && lm_diff >= UV_SOFT_STRONG_LIT_CONTEXT_LM_DIFF
            && rep_per_char >= UV_SOFT_STRONG_LIT_CONTEXT_REP_PER_CHAR
    };

    if should_promote {
        if !repair.map_back(lexicon, raw.len(), &mut rep_view.response) {
            return Ok(UvSoftRepairOutcome::None);
        }
        if !retain_non_slang_response_candidates(&mut rep_view.response) {
            return Ok(UvSoftRepairOutcome::None);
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
        return Ok(UvSoftRepairOutcome::Promoted(rep_view));
    }

    let should_inject_secondary = lit_exact_w >= UV_SOFT_STRONG_EXACT_WEIGHT
        && usize::from(payload.max_candidates) >= 2
        && rep_exact_w >= UV_SOFT_MIN_PROMOTE_EXACT_WEIGHT
        && rep_exact_w > lit_exact_w
        && lm_diff >= UV_SOFT_SECONDARY_MIN_LM_DIFF;
    if should_inject_secondary {
        if !repair.map_back(lexicon, raw.len(), &mut rep_view.response) {
            return Ok(UvSoftRepairOutcome::None);
        }
        if let Some(rep_top) = rep_view
            .response
            .candidates
            .first()
            .filter(|c| {
                usize::from(c.consumed_input_bytes) == raw.len()
                    && !spoken_collocations::is_blunt_slang_blocked(&c.text)
            })
            .cloned()
        {
            typo_repair::preserve_literal_second_row(
                &mut literal.response,
                &rep_top,
                usize::from(payload.max_candidates),
                candidate_page_size(),
            );
            observe_shown_rows(literal, &rep_view);
            literal.response.rerank_preview = literal
                .response
                .rerank_preview
                .clone()
                .map(|preview| repeated_key::rank_in(preview, &literal.response.candidates));
            return Ok(UvSoftRepairOutcome::InjectedSecondary);
        }
    }

    Ok(UvSoftRepairOutcome::None)
}

/// Makes a repaired view's observed decode describe the rows actually shown after the literal
/// first was put back second: that row (from the literal decode) joins the observed candidates
/// and the recall ledger, read as typed, and every row carries the rank it is shown at. Choosing
/// the literal then teaches like choosing any row, instead of leaving the repair unteachable
/// (docs/155 review).
pub fn observe_shown_rows(repaired: &mut DecodeView, literal: &DecodeView) {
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

const CONTEXT_TYPO_MAX_REPAIRS: usize = 24;
const CONTEXT_TYPO_BUDGET: Duration = Duration::from_millis(8);
const CONTEXT_COMPLETION_BROKEN_FLOOR: f64 = -4.5;
const CONTEXT_COMPLETION_PREFILTER_MARGIN: f64 = 2.5;
const CONTEXT_COMPLETION_RESCUE_MARGIN: f64 = 4.0;
const EXACT_CONTEXT_MIN_BYTES: usize = 5;
const EXACT_CONTEXT_MAX_BYTES: usize = 14;
const EXACT_CONTEXT_BROKEN_FLOOR: f64 = -5.2;
const EXACT_CONTEXT_DISPLACED_RESCUE_MARGIN: f64 = 3.0;
const EXACT_CONTEXT_UNDISPLACED_RESCUE_MARGIN: f64 = 5.5;
const EXACT_CONTEXT_MIN_LEX_GAIN_DISPLACED: f32 = 2.0;
const EXACT_CONTEXT_MIN_LEX_GAIN_UNDISPLACED: f32 = 5.0;
const EXACT_CONTEXT_ENGINE_SCORE_MARGIN: f32 = 8.0;
const SHORT_STRUCT_MIN_SLOT_WEIGHT: f32 = 0.8;
const SHORT_STRUCT_MIN_BONUS: f32 = 2.5;
const SHORT_STRUCT_RESCUE_MARGIN: f64 = 2.5;
const TYPO_EDIT_COST_WEIGHT: f64 = 4.0;

fn reading_sub_terms(text: &str, term_pinyin: &[String]) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let total_syls: usize = term_pinyin
        .iter()
        .map(|tp| tp.split_ascii_whitespace().count())
        .sum();
    if chars.len() != total_syls || total_syls == 0 {
        return (!text.is_empty()).then(|| vec![text.to_owned()]).unwrap_or_default();
    }
    let mut terms = Vec::with_capacity(term_pinyin.len());
    let mut pos = 0_usize;
    for tp in term_pinyin {
        let count = tp.split_ascii_whitespace().count();
        terms.push(chars[pos..pos + count].iter().collect());
        pos += count;
    }
    terms
}

fn finalize_context_typo_rescue(
    payload: &DecodeRequestPayload,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &DecodeView,
    repair: &typo_repair::Repair,
    decode: &mut impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
) -> Result<Option<DecodeView>, Box<dyn Error>> {
    let mut rep_view = decode(&repair.corrected, decoder)?;
    if rep_view
        .response
        .candidates
        .first()
        .is_some_and(|c| spoken_collocations::is_blunt_slang_blocked(&c.text))
        || !repeated_key::has_complete_candidate(&rep_view.response, repair.corrected.len())
    {
        return Ok(None);
    }
    if !repair.map_back(lexicon, payload.raw_pinyin.len(), &mut rep_view.response) {
        return Ok(None);
    }
    if !retain_non_slang_response_candidates(&mut rep_view.response) {
        return Ok(None);
    }
    if let Some(lit_top) = literal
        .response
        .candidates
        .first()
        .filter(|c| usize::from(c.consumed_input_bytes) <= payload.raw_pinyin.len())
    {
        typo_repair::preserve_literal_second_row(
            &mut rep_view.response,
            lit_top,
            usize::from(payload.max_candidates),
            candidate_page_size(),
        );
        if rep_view
            .response
            .candidates
            .iter()
            .any(|c| c.stable_id == lit_top.stable_id)
            && !rep_view
                .response
                .candidate_subtitles
                .iter()
                .any(|(id, _)| *id == lit_top.stable_id)
            && let Some((_, sub)) = literal
                .response
                .candidate_subtitles
                .iter()
                .find(|(id, _)| *id == lit_top.stable_id)
        {
            rep_view
                .response
                .candidate_subtitles
                .push((lit_top.stable_id, sub.clone()));
        }
        let valid_ids: HashSet<u64> = rep_view
            .response
            .candidates
            .iter()
            .map(|c| c.stable_id)
            .collect();
        rep_view
            .response
            .candidate_subtitles
            .retain(|(id, _)| valid_ids.contains(id));
    }
    observe_shown_rows(&mut rep_view, literal);
    rep_view.response.rerank_preview = literal
        .response
        .rerank_preview
        .clone()
        .map(|preview| repeated_key::rank_in(preview, &rep_view.response.candidates));
    Ok(Some(rep_view))
}

fn try_rescue_completion_tail_typo(
    payload: &DecodeRequestPayload,
    context: &str,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &DecodeView,
    cache: &mut std::collections::HashMap<u64, f64>,
    decode: &mut impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
) -> Result<Option<DecodeView>, Box<dyn Error>> {
    let raw = payload.raw_pinyin.as_str();
    if context.trim().is_empty()
        || !(EXACT_CONTEXT_MIN_BYTES..=SOFT_TYPO_MAX_INPUT_BYTES).contains(&raw.len())
        || literal.response.resolution != DecodeResolutionKind::Completion
        || !has_host_language_model()
        || !lexicon.ends_in_unfinished_syllable(raw)
        || typo_repair::splits(lexicon, raw)
    {
        return Ok(None);
    }
    let Some(lit_top) = literal.response.candidates.first() else {
        return Ok(None);
    };
    let Some(lit_score) = score_host_text(context, &lit_top.text, cache) else {
        return Ok(None);
    };
    let lit_chars = lit_top.text.chars().count().max(1) as f64;
    if lit_score.unknown_characters
        || lit_score.log_probability / lit_chars > CONTEXT_COMPLETION_BROKEN_FLOOR
    {
        return Ok(None);
    }
    let tail_start = raw.len().saturating_sub(3);
    let mut repairs = typo_repair::repairs_in_range_with_options(
        lexicon,
        raw,
        tail_start,
        raw.len(),
        typo_repair::RepairEnumOptions::COMPLETION_TAIL,
    );
    repairs.sort_by_key(|r| (typo_repair::effective_cost(raw, r), r.position));
    repairs.truncate(CONTEXT_TYPO_MAX_REPAIRS);
    if repairs.is_empty() {
        return Ok(None);
    }
    let started = Instant::now();
    let mut best_prefilter: Option<(f64, &typo_repair::Repair)> = None;
    for repair in &repairs {
        if started.elapsed() > CONTEXT_TYPO_BUDGET {
            break;
        }
        let Ok(results) = lexicon.decode_bounded(
            &repair.corrected,
            8,
            typo_repair::FEATURE_BEAM,
            typo_repair::FEATURE_PATHS,
        ) else {
            continue;
        };
        for best in results {
            if best.text == lit_top.text
                || spoken_collocations::is_blunt_slang_blocked(&best.text)
                || !best.terms.last().is_some_and(|t| t.chars().count() >= 2)
            {
                continue;
            }
            let Some(s) = score_host_text(context, &best.text, cache) else {
                continue;
            };
            if s.unknown_characters {
                continue;
            }
            let adj = typo_repair::contextual_score(raw, s.log_probability, repair);
            if adj - lit_score.log_probability >= CONTEXT_COMPLETION_PREFILTER_MARGIN
                && best_prefilter.is_none_or(|(kept, _)| adj > kept)
            {
                best_prefilter = Some((adj, repair));
            }
        }
    }
    let Some((_, repair)) = best_prefilter else {
        return Ok(None);
    };
    let Some(rescued) = finalize_context_typo_rescue(payload, lexicon, decoder, literal, repair, decode)?
    else {
        return Ok(None);
    };
    let Some(rep_top) = rescued.response.candidates.first() else {
        return Ok(None);
    };
    if rep_top.text == lit_top.text {
        return Ok(None);
    }
    let Some(full_score) = score_host_text(context, &rep_top.text, cache) else {
        return Ok(None);
    };
    if full_score.unknown_characters
        || typo_repair::contextual_score(raw, full_score.log_probability, repair)
            - lit_score.log_probability
            < CONTEXT_COMPLETION_RESCUE_MARGIN
    {
        return Ok(None);
    }
    Ok(Some(rescued))
}

fn try_rescue_exact_context_collapse(
    payload: &DecodeRequestPayload,
    context: &str,
    slots: &ime_context::StructuredContextSlots,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &DecodeView,
    cache: &mut std::collections::HashMap<u64, f64>,
    decode: &mut impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
) -> Result<Option<DecodeView>, Box<dyn Error>> {
    let raw = payload.raw_pinyin.as_str();
    if !(EXACT_CONTEXT_MIN_BYTES..=EXACT_CONTEXT_MAX_BYTES).contains(&raw.len())
        || !matches!(
            literal.response.resolution,
            DecodeResolutionKind::Exact | DecodeResolutionKind::Decoded
        )
        || !repeated_key::has_complete_candidate(&literal.response, raw.len())
        || !has_host_language_model()
        || context
            .chars()
            .filter(|&c| is_han_character(c))
            .count()
            < 2
    {
        return Ok(None);
    }
    let Some(lit_first) = literal.first_reading.as_ref() else {
        return Ok(None);
    };
    let lit_terms = reading_sub_terms(&lit_first.text, &lit_first.term_pinyin);
    let lit_struct =
        ime_engine::structured_adjacency::score_candidate(slots, &lit_first.text, &lit_terms);
    if lit_struct >= 1.5 {
        return Ok(None);
    }
    let Some(lit_cand0) = literal.response.candidates.first() else {
        return Ok(None);
    };
    let Some(lit_score) = score_host_text(context, &lit_first.text, cache) else {
        return Ok(None);
    };
    let lit_chars = lit_first.text.chars().count().max(1) as f64;
    if lit_score.unknown_characters
        || (lit_score.log_probability / lit_chars > EXACT_CONTEXT_BROKEN_FLOOR
            && lit_struct > -2.0)
    {
        return Ok(None);
    }
    let lit_bounded = lexicon
        .decode_bounded(
            raw,
            4,
            typo_repair::FEATURE_BEAM,
            typo_repair::FEATURE_PATHS,
        )
        .unwrap_or_default();
    let dict_displaced = lit_bounded
        .first()
        .is_some_and(|top| top.text != lit_first.text);
    // Do not hijack a dictionary-leading Exact word after an open structural particle (的/地/得/了/着/过)
    // purely because generic char n-grams favor high-fanout phrases like `的+相关`.
    let trailing_open_particle = context
        .trim_end()
        .chars()
        .last()
        .is_some_and(|c| matches!(c, '的' | '地' | '得' | '了' | '着' | '过'));
    if literal.response.resolution == DecodeResolutionKind::Exact
        && !dict_displaced
        && trailing_open_particle
    {
        return Ok(None);
    }
    let lit_lex_score = lit_bounded
        .iter()
        .find(|r| r.text == lit_first.text)
        .map_or(0.0_f32, |r| r.score);
    let required_margin = if dict_displaced
        || literal.response.resolution == DecodeResolutionKind::Decoded
    {
        EXACT_CONTEXT_DISPLACED_RESCUE_MARGIN
    } else {
        EXACT_CONTEXT_UNDISPLACED_RESCUE_MARGIN
    };
    let required_lex_gain = if dict_displaced
        || literal.response.resolution == DecodeResolutionKind::Decoded
    {
        EXACT_CONTEXT_MIN_LEX_GAIN_DISPLACED
    } else {
        EXACT_CONTEXT_MIN_LEX_GAIN_UNDISPLACED
    };

    let mut repairs = typo_repair::repairs_in_range(lexicon, raw, 0, raw.len());
    repairs.sort_by_key(|r| (typo_repair::effective_cost(raw, r), r.position));
    repairs.truncate(CONTEXT_TYPO_MAX_REPAIRS);
    if repairs.is_empty() {
        return Ok(None);
    }
    let started = Instant::now();
    let mut best_prefilter: Option<(f64, &typo_repair::Repair)> = None;
    for repair in &repairs {
        if started.elapsed() > CONTEXT_TYPO_BUDGET {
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
        if best.text == lit_first.text
            || spoken_collocations::is_blunt_slang_blocked(&best.text)
            || best.terms.len() != 1
            || best.text.chars().count() < 2
            || best.score - lit_lex_score < required_lex_gain
        {
            continue;
        }
        let Some(s) = score_host_text(context, &best.text, cache) else {
            continue;
        };
        if s.unknown_characters {
            continue;
        }
        let rep_struct =
            ime_engine::structured_adjacency::score_candidate(slots, &best.text, &best.terms);
        let adj = typo_repair::contextual_score(
            raw,
            s.log_probability + f64::from(rep_struct - lit_struct),
            repair,
        );
        if adj - lit_score.log_probability >= required_margin - 1.0
            && best_prefilter.is_none_or(|(kept, _)| adj > kept)
        {
            best_prefilter = Some((adj, repair));
        }
    }
    let Some((_, repair)) = best_prefilter else {
        return Ok(None);
    };
    let Some(rescued) = finalize_context_typo_rescue(payload, lexicon, decoder, literal, repair, decode)?
    else {
        return Ok(None);
    };
    let Some(rep_top) = rescued.response.candidates.first() else {
        return Ok(None);
    };
    if rep_top.text == lit_first.text {
        return Ok(None);
    }
    if lit_cand0.score < 0.0
        && rep_top.score < 0.0
        && rep_top.score - lit_cand0.score < EXACT_CONTEXT_ENGINE_SCORE_MARGIN
    {
        return Ok(None);
    }
    let Some(full_score) = score_host_text(context, &rep_top.text, cache) else {
        return Ok(None);
    };
    if full_score.unknown_characters {
        return Ok(None);
    }
    let rep_terms = rescued
        .first_reading
        .as_ref()
        .map(|r| reading_sub_terms(&r.text, &r.term_pinyin))
        .unwrap_or_else(|| vec![rep_top.text.clone()]);
    let rep_struct =
        ime_engine::structured_adjacency::score_candidate(slots, &rep_top.text, &rep_terms);
    let rep_total = typo_repair::contextual_score(
        raw,
        full_score.log_probability + f64::from(rep_struct - lit_struct),
        repair,
    );
    if rep_total - lit_score.log_probability < required_margin {
        return Ok(None);
    }
    Ok(Some(rescued))
}

fn try_rescue_structured_short_typo(
    payload: &DecodeRequestPayload,
    context: &str,
    slots: &ime_context::StructuredContextSlots,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &DecodeView,
    cache: &mut std::collections::HashMap<u64, f64>,
    decode: &mut impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
) -> Result<Option<DecodeView>, Box<dyn Error>> {
    let raw = payload.raw_pinyin.as_str();
    if !(3..=4).contains(&raw.len())
        || slots.guard != ime_context::AntiTriggerGuard::None
        || slots.active_slots.is_empty()
        || !ime_engine::structured_adjacency::has_any_slot(slots)
    {
        return Ok(None);
    }
    let max_weight = slots
        .active_slots
        .iter()
        .map(|s| s.weight)
        .fold(0.0_f32, f32::max);
    if max_weight < SHORT_STRUCT_MIN_SLOT_WEIGHT {
        return Ok(None);
    }
    let Some(lit_top) = literal.response.candidates.first() else {
        return Ok(None);
    };
    let lit_terms = literal
        .first_reading
        .as_ref()
        .map(|r| reading_sub_terms(&r.text, &r.term_pinyin))
        .unwrap_or_else(|| vec![lit_top.text.clone()]);
    let lit_struct_pos =
        ime_engine::structured_adjacency::positive_only_score(slots, &lit_top.text, &lit_terms);
    if lit_struct_pos >= 1.0 {
        return Ok(None);
    }
    let lit_lex_per_char = lexicon
        .decode_bounded(
            raw,
            1,
            typo_repair::FEATURE_BEAM,
            typo_repair::FEATURE_PATHS,
        )
        .ok()
        .and_then(|v| v.into_iter().next())
        .map_or(-6.0_f64, |r| {
            f64::from(r.score) / (r.text.chars().count().max(1) as f64)
        });
    let has_left_context = !context.trim().is_empty();
    let lit_lm_score = if has_left_context {
        score_host_text(context, &lit_top.text, cache)
    } else {
        None
    };
    if lit_lm_score.is_some_and(|s| s.unknown_characters) {
        return Ok(None);
    }
    let lit_total = lit_lex_per_char
        + f64::from(lit_struct_pos)
        + lit_lm_score.map_or(0.0, |s| s.log_probability);

    let mut repairs = typo_repair::repairs_in_range_with_options(
        lexicon,
        raw,
        0,
        raw.len(),
        typo_repair::RepairEnumOptions::SHORT_STRUCTURED,
    );
    repairs.sort_by_key(|r| (typo_repair::effective_cost(raw, r), r.position));
    repairs.truncate(CONTEXT_TYPO_MAX_REPAIRS);
    if repairs.is_empty() {
        return Ok(None);
    }
    let started = Instant::now();
    let mut best_prefilter: Option<(f64, &typo_repair::Repair)> = None;
    for repair in &repairs {
        if started.elapsed() > CONTEXT_TYPO_BUDGET {
            break;
        }
        let Ok(results) = lexicon.decode_bounded(
            &repair.corrected,
            16,
            typo_repair::FEATURE_BEAM,
            typo_repair::FEATURE_PATHS,
        ) else {
            continue;
        };
        let edit_penalty =
            TYPO_EDIT_COST_WEIGHT * f64::from(typo_repair::effective_cost(raw, repair)) / 100.0;
        for cand in results {
            if cand.text == lit_top.text
                || spoken_collocations::is_blunt_slang_blocked(&cand.text)
                || cand.terms.len() != 1
            {
                continue;
            }
            let rep_struct_pos = ime_engine::structured_adjacency::positive_only_score(
                slots,
                &cand.text,
                &cand.terms,
            );
            if rep_struct_pos < SHORT_STRUCT_MIN_BONUS {
                continue;
            }
            let rep_lm = if has_left_context && has_host_language_model() {
                let Some(s) = score_host_text(context, &cand.text, cache) else {
                    continue;
                };
                if s.unknown_characters {
                    continue;
                }
                s.log_probability
            } else {
                0.0
            };
            let rep_lex_per_char =
                f64::from(cand.score) / (cand.text.chars().count().max(1) as f64);
            let rep_total = rep_lex_per_char + f64::from(rep_struct_pos) + rep_lm - edit_penalty;
            if rep_total - lit_total >= SHORT_STRUCT_RESCUE_MARGIN
                && best_prefilter.is_none_or(|(kept, _)| rep_total > kept)
            {
                best_prefilter = Some((rep_total, repair));
            }
        }
    }
    let Some((_, repair)) = best_prefilter else {
        return Ok(None);
    };
    let Some(rescued) = finalize_context_typo_rescue(payload, lexicon, decoder, literal, repair, decode)?
    else {
        return Ok(None);
    };
    let Some(rep_top) = rescued.response.candidates.first() else {
        return Ok(None);
    };
    if rep_top.text == lit_top.text {
        return Ok(None);
    }
    let rep_terms = rescued
        .first_reading
        .as_ref()
        .map(|r| reading_sub_terms(&r.text, &r.term_pinyin))
        .unwrap_or_else(|| vec![rep_top.text.clone()]);
    let rep_struct_pos =
        ime_engine::structured_adjacency::positive_only_score(slots, &rep_top.text, &rep_terms);
    if rep_struct_pos < SHORT_STRUCT_MIN_BONUS {
        return Ok(None);
    }
    Ok(Some(rescued))
}

pub fn context_gated_typo_rescue_view(
    payload: &DecodeRequestPayload,
    context: &str,
    lexicon: &Lexicon,
    decoder: &mut IncrementalDecoder,
    literal: &DecodeView,
    mut decode: impl FnMut(&str, &mut IncrementalDecoder) -> Result<DecodeView, Box<dyn Error>>,
) -> Result<Option<DecodeView>, Box<dyn Error>> {
    let raw = payload.raw_pinyin.as_str();
    if (context.trim().is_empty() && payload.document_right_context.trim().is_empty())
        || !raw.bytes().all(|byte| byte.is_ascii_lowercase())
        || literal.is_mixed_abbreviation
        || literal.response.correction != DecodeCorrectionKind::None
        || literal.observed.as_ref().is_some_and(|observed| {
            observed.personalization_changed_top1
                || observed.exact_context_promoted
                || observed.surface_recency_promoted
        })
    {
        return Ok(None);
    }
    let mut cache = std::collections::HashMap::new();
    let slots = ime_context::StructuredBoundaryExtractor::extract(
        context,
        &payload.document_right_context,
    );
    if let Some(view) = try_rescue_completion_tail_typo(
        payload,
        context,
        lexicon,
        decoder,
        literal,
        &mut cache,
        &mut decode,
    )? {
        return Ok(Some(view));
    }
    if let Some(view) = try_rescue_exact_context_collapse(
        payload,
        context,
        &slots,
        lexicon,
        decoder,
        literal,
        &mut cache,
        &mut decode,
    )? {
        return Ok(Some(view));
    }
    try_rescue_structured_short_typo(
        payload,
        context,
        &slots,
        lexicon,
        decoder,
        literal,
        &mut cache,
        &mut decode,
    )
}

/// Rule T (docs/132), test endpoints only: every repair of a broken input with the features a
/// choice could use (the lexicon's own best reading of it and the character model's score of
/// that reading after the context) and the first complete row of its full decode.
pub fn trace_typo_repairs(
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
        let language =
            |text: &str, cache: &mut std::collections::HashMap<u64, f64>| {
                score_host_text(context, text, cache)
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
pub struct DecodeView {
    response: DecodeResponsePayload,
    observed: Option<ObservedDecode>,
    /// The first complete candidate's reading, for the repeated-vowel rule (docs/132).
    first_reading: Option<repeated_key::Reading>,
    is_mixed_abbreviation: bool,
    mixed_abbr_tokens: usize,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn decode_view(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    payload: &DecodeRequestPayload,
    lexicon: &Lexicon,
    abbreviation_lexicon: Option<&Lexicon>,
    decoder: &mut IncrementalDecoder,
    models: DecodeModels<'_>,
) -> Result<DecodeView, Box<dyn Error>> {
    decode_view_with_classics(
        frame,
        nonce,
        protocol_minor,
        payload,
        lexicon,
        abbreviation_lexicon,
        decoder,
        models,
        None,
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn decode_view_with_classics(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    payload: &DecodeRequestPayload,
    lexicon: &Lexicon,
    abbreviation_lexicon: Option<&Lexicon>,
    decoder: &mut IncrementalDecoder,
    models: DecodeModels<'_>,
    classics_enabled_override: Option<bool>,
) -> Result<DecodeView, Box<dyn Error>> {
    let DecodeModels {
        engine_generation_id,
        personalization,
        context_session,
        dialogue_memory,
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
    let (user_data, ephemeral_penalties) = if let Some(personalization) = personalization {
        let (ud, penalties) = personalization.decode_snapshot(
            nonce,
            frame.header.context_id,
            frame.header.generation,
            &payload.raw_pinyin,
            immediate_context,
            sensitive_base_only,
        );
        (Some(ud), penalties)
    } else {
        (None, HashMap::new())
    };
    let context_features = ContextFeaturesV2::extract(immediate_context);
    let context_diagnostics = decode_context_diagnostics(
        &payload,
        context_session,
        immediate_context,
        &context_features,
    );
    let custom_candidates = if !sensitive_base_only && ime_preferences::active() {
        configured_phrase_candidates(
            &payload.raw_pinyin,
            usize::from(payload.max_candidates),
            &ime_preferences::current(),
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
            candidate_subtitles: Vec::new(),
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
            candidate_subtitles: Vec::new(),
        }
    } else {
        let resolution_started = Instant::now();
        let product_limit = usize::from(payload.max_candidates);
        let single_initial = parse_single_consonant_initial(
            &payload.raw_pinyin,
            &payload.converted_prefix,
            &payload.right_context,
        );
        let mut resolution = if let Some(initial) = single_initial {
            decoder.reset();
            let context = format!("{immediate_context}{}", payload.converted_prefix);
            resolve_single_consonant_initial(
                lexicon,
                initial,
                &payload.raw_pinyin,
                &context,
                sensitive_base_only,
                product_limit,
            )?
        } else {
            decoder.resolve_with_policy(
                lexicon,
                &payload.raw_pinyin,
                product_limit,
                DEFAULT_BEAM_WIDTH,
                runtime_tolerance_policy(),
            )?
        };
        let classics_enabled = classics_enabled_override.unwrap_or_else(|| {
            !ime_preferences::active()
                || ime_preferences::current()
                    .preferences
                    .general
                    .classics_candidates
        });
        let had_clean_full_pinyin_decode = resolution.as_ref().is_some_and(|r| {
            r.consumed_input_bytes == payload.raw_pinyin.len() && r.correction_count <= 1
        });
        let looks_like_incomplete_full_pinyin = resolution.as_ref().is_some_and(|r| {
            r.correction_count == 0
                && r.consumed_input_bytes < payload.raw_pinyin.len()
                && payload.raw_pinyin.len() - r.consumed_input_bytes <= 2
                && r.candidates
                    .first()
                    .is_some_and(|c| c.pinyin.split_ascii_whitespace().count() >= 2)
        });
        let mut has_whole_modern_abbreviation = false;
        let mut synthesized_classics_abbr = false;
        if single_initial.is_none()
            && resolution.is_none()
            && let Some(abbreviation_lexicon) = abbreviation_lexicon
            && let Some(mut abbreviation) =
                resolve_abbreviation(abbreviation_lexicon, &payload.raw_pinyin)?
        {
            has_whole_modern_abbreviation =
                abbreviation.consumed_input_bytes == payload.raw_pinyin.len();
            // Rule S′ (docs/132): after a Han context the character model orders the entries.
            if !sensitive_base_only
                && !ABBREVIATION_ORDER_OFF.load(std::sync::atomic::Ordering::Relaxed)
                && abbreviation.consumed_input_bytes == payload.raw_pinyin.len()
                && has_host_language_model()
            {
                let context = format!("{immediate_context}{}", payload.converted_prefix);
                if standalone_characters::context_has_han_tail(&context) {
                    let mut cache = std::collections::HashMap::new();
                    let language = abbreviation
                        .candidates
                        .iter()
                        .map(|candidate| {
                            score_host_text(&context, &candidate.term, &mut cache)
                                .map_or(-64.0, |s| s.log_probability)
                        })
                        .collect::<Vec<_>>();
                    abbreviation_order::order(&mut abbreviation.candidates, &language);
                }
            }
            resolution = Some(abbreviation);
        }
        let mixed_lm_scorer = |history: &str, text: &str| -> Option<f32> {
            let lm = LATTICE_LM.get()?;
            if text.chars().count() == 1 {
                return Some(
                    lm.single_word_continuation_log_prob(history, text)
                        .unwrap_or(-12.0),
                );
            }
            let (lp, unknown) = lm.char_continuation_score(history, text);
            (!unknown).then_some(lp)
        };
        let mut mixed_request = if sensitive_base_only {
            mixed_english::MixedEnglishRequest::new(lexicon)
        } else {
            mixed_english::MixedEnglishRequest::with_context(
                lexicon,
                immediate_context,
                &payload.converted_prefix,
                has_host_language_model()
                    .then_some(&mixed_lm_scorer as mixed_english::MixedLanguageScorer<'_>),
            )
        };
        let mut mixed_prefix_candidates: Vec<(Candidate, usize)> = Vec::new();
        let mut saved_partial_candidates: Vec<(Candidate, usize)> = Vec::new();
        // The tolerant reading kept beside accepted mixed rows, with its own correction.
        let mut mixed_corrected_row: Option<(u64, CandidateCorrectionPath)> = None;
        if single_initial.is_none()
            && !mixed_abbreviation::MIXED_ABBREVIATION_OFF
                .load(std::sync::atomic::Ordering::Relaxed)
            && !mixed_english::is_english_word(&payload.raw_pinyin)
        {
            let mixed_context = format!("{immediate_context}{}", payload.converted_prefix);
            let incomplete_or_missing = resolution.is_none()
                || resolution.as_ref().is_some_and(|r| {
                    r.consumed_input_bytes < payload.raw_pinyin.len() && r.correction_count == 0
                });
            let multi_correction = !sensitive_base_only
                && resolution.as_ref().is_some_and(|r| {
                    r.consumed_input_bytes == payload.raw_pinyin.len() && r.correction_count >= 2
                });
            let has_complete_mixed_english = if (incomplete_or_missing || multi_correction)
                && !sensitive_base_only
                && payload.raw_pinyin.len() >= 2
            {
                let mut probe = Vec::new();
                let merge = mixed_request.merge(
                    &payload.raw_pinyin,
                    immediate_context,
                    product_limit,
                    &mut probe,
                )?;
                merge.blocks_mixed_abbreviation
                    && probe
                        .iter()
                        .any(|c| c.consumed_input_bytes == payload.raw_pinyin.len())
            } else {
                false
            };
            let mut mixed_score_cache = std::collections::HashMap::new();
            let mut mixed_scorer = |ctx: &str, text: &str| -> (f64, bool) {
                score_host_text(ctx, text, &mut mixed_score_cache)
                    .map_or((-64.0, true), |s| (s.log_probability, s.unknown_characters))
            };
            if incomplete_or_missing
                && !has_complete_mixed_english
                && let Some(mut mixed) = mixed_abbreviation::resolve(
                    lexicon,
                    abbreviation_lexicon,
                    &payload.raw_pinyin,
                    &mixed_context,
                    has_host_language_model().then_some(&mut mixed_scorer),
                    product_limit,
                )?
            {
                mixed
                    .resolution
                    .candidates
                    .retain(|c| !spoken_collocations::is_blunt_slang_blocked(&c.term));
                mixed
                    .prefix_candidates
                    .retain(|(c, _)| !spoken_collocations::is_blunt_slang_blocked(&c.term));
                if !mixed.resolution.candidates.is_empty() {
                    if let Some(prev) = resolution.as_ref()
                        && prev.consumed_input_bytes < payload.raw_pinyin.len()
                    {
                        saved_partial_candidates.extend(
                            prev.candidates
                                .iter()
                                .filter(|c| !spoken_collocations::is_blunt_slang_blocked(&c.term))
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
                }
            } else if multi_correction
                && !has_complete_mixed_english
                && let Some(mut mixed) = mixed_abbreviation::resolve(
                    lexicon,
                    abbreviation_lexicon,
                    &payload.raw_pinyin,
                    &mixed_context,
                    has_host_language_model().then_some(&mut mixed_scorer),
                    product_limit,
                )?
            {
                mixed
                    .resolution
                    .candidates
                    .retain(|c| !spoken_collocations::is_blunt_slang_blocked(&c.term));
                mixed
                    .prefix_candidates
                    .retain(|(c, _)| !spoken_collocations::is_blunt_slang_blocked(&c.term));
                if let Some(prev) = resolution.as_ref()
                    && let Some(tol_top) = prev.candidates.first()
                    && let Some(mixed_top) = mixed.resolution.candidates.first()
                {
                    const MIXED_VS_MULTICORR_INIT_COST: f64 = 0.8;
                    const MULTICORR_EDIT_COST: f64 = 2.5;
                    // Only a character model that can score both readings may overturn the
                    // corrected one; a reading it cannot score is no evidence either way.
                    let accept = has_host_language_model() && {
                        let mut cache = std::collections::HashMap::new();
                        let s_mixed = score_host_text(&mixed_context, &mixed_top.term, &mut cache);
                        let s_tol = score_host_text(&mixed_context, &tol_top.term, &mut cache);
                        matches!((s_mixed, s_tol), (Some(sm), Some(st))
                            if !sm.unknown_characters
                                && !st.unknown_characters
                                && sm.log_probability
                                    - MIXED_VS_MULTICORR_INIT_COST * (mixed.abbr_tokens as f64)
                                    > st.log_probability
                                        - MULTICORR_EDIT_COST * (prev.correction_count as f64))
                    };
                    if accept {
                        let has_partials = !mixed.prefix_candidates.is_empty();
                        mixed.resolution.candidates.truncate(if has_partials {
                            3
                        } else {
                            MAX_PRODUCT_WHOLE_CANDIDATES - 1
                        });
                        if !spoken_collocations::is_blunt_slang_blocked(&tol_top.term)
                            && !mixed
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
        }
        if resolution.is_none() && !sensitive_base_only {
            resolution =
                mixed_request.synthesize_fallback_resolution(&payload.raw_pinyin, product_limit)?;
        }
        let can_use_classics_abbr = !sensitive_base_only
            && classics_enabled
            && single_initial.is_none()
            && !had_clean_full_pinyin_decode
            && !looks_like_incomplete_full_pinyin
            && (5..=12).contains(&payload.raw_pinyin.len())
            && payload.raw_pinyin.bytes().all(|b| b.is_ascii_lowercase())
            && !mixed_english::is_english_word(&payload.raw_pinyin);
        if resolution.is_none()
            && can_use_classics_abbr
            && let Some(classics_index) = classics::try_global_index()
        {
            let mut abbr_entries = classics_index.lookup_abbr(&payload.raw_pinyin);
            abbr_entries.retain(|e| !spoken_collocations::is_blunt_slang_blocked(e.term));
            if !abbr_entries.is_empty() {
                let bucket = current_learning_time_bucket();
                let mut sorted_hits = abbr_entries;
                sorted_hits.sort_by_key(|e| {
                    let sid = classics::classics_stable_id(e.term, e.pinyin);
                    let is_learned = user_data
                        .as_deref()
                        .is_some_and(|u| user_chose(u, sid, bucket));
                    (
                        if is_learned { 0_u8 } else { 1_u8 },
                        e.tier,
                        if e.is_colloquial_alt { 1_u8 } else { 0_u8 },
                        std::cmp::Reverse(e.popularity),
                        e.entry_id,
                    )
                });
                let candidates: Vec<Candidate> = sorted_hits
                    .into_iter()
                    .take(3)
                    .map(|e| {
                        let n_han = e.term.chars().count();
                        let tier_bonus = match e.tier {
                            1 => 12.0,
                            3 => 9.0,
                            _ => 7.0,
                        };
                        Candidate {
                            stable_id: classics::classics_stable_id(e.term, e.pinyin),
                            term: e.term.to_owned(),
                            pinyin: e.pinyin.to_owned(),
                            weight: tier_bonus + f32::from(e.popularity) / 64.0,
                            score_kind: ime_lexicon::CandidateScoreKind::LexiconFrequency,
                            source_role: LexiconLayerRole::RecallOnly,
                            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                                covered_syllables: n_han,
                                total_syllables: payload.raw_pinyin.len(),
                            },
                            terms: vec![e.term.to_owned()],
                            term_pinyin: vec![e.pinyin.to_owned()],
                        }
                    })
                    .collect();
                synthesized_classics_abbr = true;
                resolution = Some(CandidateResolution {
                    consumed_input_bytes: payload.raw_pinyin.len(),
                    candidates,
                    kind: CandidateResolutionKind::Decoded,
                    correction: None,
                    correction_cost: 0,
                    correction_count: 0,
                });
            }
        }
        let resolution_elapsed_us = elapsed_us(resolution_started);
        // L4 Ch.3 & Ch.4: strip blunt slang from Completion and tolerant (`correction_count > 0`)
        // resolutions before product selection; if empty, cleanly emit `NoCandidates` (`SA-P2-01`).
        if let Some(ref mut r) = resolution
            && (r.correction_count > 0 || r.kind == CandidateResolutionKind::Completion)
        {
            r.candidates
                .retain(|c| !spoken_collocations::is_blunt_slang_blocked(&c.term));
            if r.candidates.is_empty() {
                resolution = None;
            }
        }
        match resolution {
            Some(mut resolution) => {
                let mut tail_predictions = if sensitive_base_only {
                    Vec::new()
                } else {
                    decoder.compatible_tail_predictions().to_vec()
                };
                tail_predictions
                    .retain(|c| !spoken_collocations::is_blunt_slang_blocked(&c.term));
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
                    Some(user) if !sensitive_base_only && single_initial.is_none() => {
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
                                score_host_text(&context, text, &mut cache)
                                    .map(|s| s.log_probability as f32)
                            },
                        )?;
                        own
                    }
                    _ => HashSet::new(),
                };
                let is_abbreviation_resolution = synthesized_classics_abbr
                    || is_mixed_abbreviation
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
                let resolution_kind = match resolution.kind {
                    CandidateResolutionKind::Exact => DecodeResolutionKind::Exact,
                    CandidateResolutionKind::Decoded => DecodeResolutionKind::Decoded,
                    CandidateResolutionKind::Completion => DecodeResolutionKind::Completion,
                };
                let (mut correction, mut correction_start, mut correction_end, mut corrected_syllable) =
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
                let trace_decode_enabled = std::env::var_os("CNIME_TRACE_DECODE").as_deref()
                    == Some(std::ffi::OsStr::new("1"));
                let compute_rerank_preview = !sensitive_base_only
                    && protocol_minor >= ime_ipc_protocol::RERANK_PREVIEW_PROTOCOL_MINOR
                    && (cfg!(test)
                        || trace_decode_enabled
                        || std::env::var_os("CNIME_ENABLE_RERANK_PREVIEW").as_deref()
                            == Some(std::ffi::OsStr::new("1"))
                        || (ime_preferences::active()
                            && ime_preferences::current()
                                .preferences
                                .appearance
                                .diagnostics));
                let head_boundary_shadow_ranking = Vec::new();
                let exact_context_promoted = false;
                let before_nextword_top1 = String::new();
                let before_personalization_top1 = String::new();
                let reranked_top1 = String::new();
                let personalization_changed_top1 = false;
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
                            && !ephemeral_penalties.contains_key(&candidate.stable_id)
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
                            subtitle: None,
                        },
                    );
                    primary_candidates.truncate(product_limit);
                }
                selection_phase!("primary-build");
                // L4 unified rescan (`SA-P2-01`): guarantee zero blunt slang on any non-Ch.1 lane
                // (abbreviation, completion, or corrected decode) before contextual promotion.
                let non_ch1_l4_lane = is_abbreviation_resolution
                    || resolution_kind == DecodeResolutionKind::Completion
                    || baseline_resolution.correction_count > 0;
                if non_ch1_l4_lane {
                    primary_candidates.retain(|choice| {
                        !spoken_collocations::is_blunt_slang_blocked(&choice.candidate.term)
                    });
                }
                let baseline_preview_candidates =
                    compute_rerank_preview.then(|| primary_candidates.clone());
                let baseline_first = primary_identity(&primary_candidates);
                let primary_context_tokens = tokenize_context_units(immediate_context);
                let primary_user = user_data.clone().unwrap_or_default();
                if !sensitive_base_only && !is_abbreviation_resolution {
                    let completion_context =
                        format!("{immediate_context}{}", payload.converted_prefix);
                    let use_completion_context = !COMPLETION_CONTEXT_ORDER_OFF
                        .load(std::sync::atomic::Ordering::Relaxed)
                        && standalone_characters::context_has_han_tail(&completion_context);
                    let mut completion_lang_cache = std::collections::HashMap::new();
                    let mut completion_scorer =
                        (use_completion_context && has_host_language_model())
                            .then_some(())
                            .map(|()| {
                                move |text: &str| {
                                    score_host_text(
                                        &completion_context,
                                        text,
                                        &mut completion_lang_cache,
                                    )
                                    .map_or((-64.0, 1usize), |score| {
                                        (score.log_probability, usize::from(score.unknown_characters))
                                    })
                                }
                            });
                    if resolution_kind == DecodeResolutionKind::Completion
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
                let mut decision_locked = primary_candidates.first().is_some_and(|choice| {
                    choice.consumed_input_bytes == payload.raw_pinyin.len()
                        && choice
                            .candidate
                            .term
                            .chars()
                            .any(|ch| ch.is_ascii_alphabetic())
                });
                let mut ranked_with_engine = false;
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && resolution_kind != DecodeResolutionKind::Completion
                    && baseline_resolution.correction_count == 0
                    && baseline_resolution.consumed_input_bytes == payload.raw_pinyin.len()
                    && matches!(
                        baseline_resolution.kind,
                        CandidateResolutionKind::Decoded | CandidateResolutionKind::Exact
                    )
                    && let Some(hybrid_lm) = LATTICE_LM.get()
                {
                    let before_engine_first = primary_identity(&primary_candidates);
                    let top_penalized = primary_candidates
                        .first()
                        .is_some_and(|c| ephemeral_penalties.contains_key(&c.candidate.stable_id));
                    let personal_first = !top_penalized
                        && primary_candidates.first().is_some_and(|choice| {
                            choice.consumed_input_bytes == payload.raw_pinyin.len()
                                && personal_term_ids.contains(&choice.candidate.stable_id)
                        });
                    let lock_first =
                        !top_penalized && (before_engine_first != baseline_first || personal_first);
                    decision_locked = lock_first;
                    let explicit_literal_in_context =
                        primary_personalization::unique_quoted_literal_index(
                            &primary_candidates,
                            &payload.raw_pinyin,
                            immediate_context,
                        )
                        .is_some();
                    let baseline_pairs: Vec<(Candidate, usize)> = primary_candidates
                        .iter()
                        .map(|c| (c.candidate.clone(), c.consumed_input_bytes))
                        .collect();
                    let (soft_carry_context, soft_carry_weight) = if !sensitive_base_only
                        && !CHAT_CARRY_OFF.load(std::sync::atomic::Ordering::Relaxed)
                        && immediate_context.is_empty()
                        && payload.converted_prefix.is_empty()
                        && let Some(memory) = dialogue_memory
                    {
                        memory
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .active_carry(Instant::now())
                            .unwrap_or_default()
                    } else {
                        (String::new(), 0.0)
                    };
                    let spoken_scorer = (!sensitive_base_only)
                        .then(spoken_collocations::try_global_scorer)
                        .flatten();
                    let ranked_rows = ime_engine::rank_and_format_with_soft_carry(
                        ime_engine::EngineRequest {
                            lexicon,
                            hybrid_lm: hybrid_lm.as_ref(),
                            neural: {
                                #[cfg(feature = "neural-ort")]
                                {
                                    PRIMARY_NEURAL.get()
                                }
                                #[cfg(not(feature = "neural-ort"))]
                                {
                                    None
                                }
                            },
                            user_data: user_data.as_deref(),
                            time_bucket: current_learning_time_bucket(),
                            personal_term_ids: &personal_term_ids,
                            raw_pinyin: &payload.raw_pinyin,
                            context: immediate_context,
                            converted_prefix: &payload.converted_prefix,
                            document_right_context: &payload.document_right_context,
                            baseline: &baseline_resolution,
                            recall_candidates: &recall_candidates,
                            baseline_rows: &baseline_pairs,
                            limit: product_limit,
                            weights: {
                                let mut w = if PRIMARY_NEURAL_IS_LARGE
                                    .load(std::sync::atomic::Ordering::Relaxed)
                                {
                                    ime_engine::EngineWeights::for_large_neural()
                                } else {
                                    ime_engine::EngineWeights::default()
                                };
                                let nw_millis = TEST_NEURAL_WEIGHT_MILLIS
                                    .load(std::sync::atomic::Ordering::Relaxed);
                                if nw_millis > 0 {
                                    w.neural_weight = (nw_millis as f32) / 1000.0;
                                }
                                let pm_p1 = TEST_PROMOTION_MARGIN_MILLIS_PLUS1
                                    .load(std::sync::atomic::Ordering::Relaxed);
                                if pm_p1 > 0 {
                                    w.promotion_margin = ((pm_p1 - 1) as f32) / 1000.0;
                                }
                                let top_k =
                                    TEST_NEURAL_TOP_K.load(std::sync::atomic::Ordering::Relaxed);
                                if top_k > 0 {
                                    w.neural_top_k = top_k;
                                }
                                w
                            },
                            locks_first: lock_first,
                            locks_homepage: false,
                            association_scorer: None,
                            explicit_literal_in_context,
                            ephemeral_penalties: (!ephemeral_penalties.is_empty())
                                .then_some(&ephemeral_penalties),
                            spoken_collocations: spoken_scorer.as_ref().map(|s| {
                                s as &dyn ime_engine::spoken_collocations::SpokenCollocationScorer
                            }),
                        },
                        &soft_carry_context,
                        soft_carry_weight,
                    )?;
                    ranked_with_engine = true;
                    primary_candidates = ranked_rows
                        .into_iter()
                        .map(|(candidate, consumed_input_bytes)| ProductDecodeCandidate {
                            candidate,
                            consumed_input_bytes,
                            subtitle: None,
                        })
                        .collect();
                }
                if !sensitive_base_only && !ranked_with_engine && !ephemeral_penalties.is_empty() {
                    let full_len = payload.raw_pinyin.len();
                    let has_penalized_complete = primary_candidates.iter().any(|choice| {
                        choice.consumed_input_bytes == full_len
                            && ephemeral_penalties.contains_key(&choice.candidate.stable_id)
                    });
                    if has_penalized_complete {
                        let mut complete = Vec::new();
                        let mut partial = Vec::new();
                        for choice in primary_candidates {
                            if choice.consumed_input_bytes == full_len {
                                complete.push(choice);
                            } else {
                                partial.push(choice);
                            }
                        }
                        complete.sort_by(|a, b| {
                            let score_a = a.candidate.base_log_score()
                                - f64::from(
                                    ephemeral_penalties
                                        .get(&a.candidate.stable_id)
                                        .copied()
                                        .unwrap_or(0.0),
                                );
                            let score_b = b.candidate.base_log_score()
                                - f64::from(
                                    ephemeral_penalties
                                        .get(&b.candidate.stable_id)
                                        .copied()
                                        .unwrap_or(0.0),
                                );
                            score_b.total_cmp(&score_a)
                        });
                        complete.extend(partial);
                        primary_candidates = complete;
                    }
                }
                selection_phase!("primary-language-decision");
                let before_primary_personalization = product_candidate_top1(&primary_candidates);
                let top_before_pp_id = primary_candidates.first().map(|c| c.candidate.stable_id);
                let has_mixed_ascii_complete = primary_candidates.iter().any(|choice| {
                    choice.consumed_input_bytes == payload.raw_pinyin.len()
                        && choice
                            .candidate
                            .term
                            .chars()
                            .any(|ch| ch.is_ascii_alphabetic())
                });
                let mut primary_promotion = if !sensitive_base_only
                    && (!is_abbreviation_resolution || has_mixed_ascii_complete)
                {
                    primary_personalization::apply(
                        &mut primary_candidates,
                        &payload.raw_pinyin,
                        immediate_context,
                        &primary_context_tokens,
                        &primary_user,
                        current_learning_time_bucket(),
                    )
                } else {
                    primary_personalization::Promotion::None
                };
                if let Some(prev_top_id) = top_before_pp_id
                    && primary_candidates
                        .first()
                        .is_some_and(|c| {
                            c.candidate.stable_id != prev_top_id
                                && ephemeral_penalties.contains_key(&c.candidate.stable_id)
                        })
                    && let Some(pos) = primary_candidates
                        .iter()
                        .position(|c| c.candidate.stable_id == prev_top_id)
                {
                    let restored = primary_candidates.remove(pos);
                    primary_candidates.insert(0, restored);
                    primary_promotion = primary_personalization::Promotion::None;
                }
                if primary_promotion != primary_personalization::Promotion::None {
                    println!(
                        "primary_evidence_promoted request_id={} source={primary_promotion:?}",
                        frame.header.request_id
                    );
                }
                selection_phase!("primary-learning");
                if !sensitive_base_only
                    && !is_abbreviation_resolution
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
                selection_phase!("right-context");
                // Explicit ASCII inside the composition (jishiGB, PPTzuohaole) is chosen together
                // with the pinyin beside it; only the first row can change. This runs before the
                // comparison payload records primary ranks.
                let ascii_language_context =
                    format!("{immediate_context}{}", payload.converted_prefix);
                let mut ascii_language_cache = std::collections::HashMap::new();
                let mut ascii_language = |text: &str| {
                    score_host_text(&ascii_language_context, text, &mut ascii_language_cache)
                        .and_then(|score| {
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
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && let Some(world_index) = world_names::try_global_index()
                {
                    let world_context = format!("{immediate_context}{}", payload.converted_prefix);
                    let bucket = current_learning_time_bucket();
                    let mut world_score_cache = std::collections::HashMap::new();
                    let mut world_scorer = |ctx: &str, text: &str| -> (f64, bool) {
                        score_host_text(ctx, text, &mut world_score_cache)
                            .map_or((-64.0, true), |s| (s.log_probability, s.unknown_characters))
                    };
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
                        has_host_language_model().then_some(&mut world_scorer),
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
                let mut classics_injected_ids: Vec<u64> = Vec::new();
                if !sensitive_base_only
                    && !is_abbreviation_resolution
                    && classics_enabled
                    && let Some(classics_index) = classics::try_global_index()
                {
                    let classics_context =
                        format!("{immediate_context}{}", payload.converted_prefix);
                    let bucket = current_learning_time_bucket();
                    let mut classics_score_cache = std::collections::HashMap::new();
                    let mut classics_scorer = |ctx: &str, text: &str| -> (f64, bool) {
                        score_host_text(ctx, text, &mut classics_score_cache)
                            .map_or((-64.0, true), |s| (s.log_probability, s.unknown_characters))
                    };
                    let (outcome, injected) = classics::apply(
                        classics_index,
                        &payload.raw_pinyin,
                        &classics_context,
                        baseline_resolution.kind,
                        resolution_kind,
                        usize::from(baseline_resolution.correction_count),
                        decision_locked,
                        primary_promotion,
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
                        has_host_language_model().then_some(&mut classics_scorer),
                        product_limit,
                        candidate_page_size(),
                        &mut primary_candidates,
                    );
                    if outcome != classics::ApplyOutcome::None {
                        classics_injected_ids = injected;
                        if outcome == classics::ApplyOutcome::Promoted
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
                if can_use_classics_abbr
                    && (is_abbreviation_resolution
                        || synthesized_classics_abbr
                        || baseline_resolution.consumed_input_bytes < payload.raw_pinyin.len()
                        || baseline_resolution.correction_count >= 2)
                    && let Some(classics_index) = classics::try_global_index()
                {
                    let classics_context =
                        format!("{immediate_context}{}", payload.converted_prefix);
                    let bucket = current_learning_time_bucket();
                    let (outcome, injected) = classics::apply_abbr(
                        classics_index,
                        &payload.raw_pinyin,
                        &classics_context,
                        has_whole_modern_abbreviation,
                        is_mixed_abbreviation,
                        decision_locked,
                        primary_promotion,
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
                        product_limit,
                        candidate_page_size(),
                        &mut primary_candidates,
                    );
                    for id in injected {
                        if !classics_injected_ids.contains(&id) {
                            classics_injected_ids.push(id);
                        }
                    }
                    if outcome == classics::ApplyOutcome::Promoted {
                        correction = DecodeCorrectionKind::None;
                        correction_start = 0;
                        correction_end = 0;
                        corrected_syllable.clear();
                    }
                }
                // The first page's other prefix word offers a word no complete row of the page
                // gives (docs/159).
                if !sensitive_base_only
                    && !is_abbreviation_resolution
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
                let repeated = product_candidates::keep_first_of_each_text(&mut primary_candidates);
                let rerank_preview = baseline_preview_candidates.map(|baseline_preview| {
                    rerank_comparison_payload(&primary_candidates, &baseline_preview)
                });
                let mut product_candidates = primary_candidates;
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
                        && !(non_ch1_l4_lane
                            && spoken_collocations::is_blunt_slang_blocked(&candidate.term))
                    {
                        product_candidates.push(ProductDecodeCandidate {
                            candidate: candidate.clone(),
                            consumed_input_bytes: baseline_resolution.consumed_input_bytes,
                            subtitle: None,
                        });
                    }
                }
                selection_phase!("preview-and-compat");
                if !sensitive_base_only && let Some(personalization) = personalization {
                    if !classics_injected_ids.is_empty() {
                        personalization.observe_classics_candidates(
                            nonce,
                            frame.header.context_id,
                            frame.header.generation,
                            classics_injected_ids.clone(),
                        );
                    }
                    // Only the baseline column is actionable; record actual displayed ranks.
                    recall_ledger.clear_product_ranks();
                    for (index, choice) in product_candidates.iter().enumerate() {
                        if classics_injected_ids.contains(&choice.candidate.stable_id) {
                            continue;
                        }
                        recall_ledger.record_product_candidate(
                            &choice.candidate,
                            choice.consumed_input_bytes,
                            index + 1,
                        );
                    }
                    let observed_candidates = product_candidates
                        .iter()
                        .enumerate()
                        .filter(|(_, choice)| {
                            !classics_injected_ids.contains(&choice.candidate.stable_id)
                        })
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
                    let trusted_subword_overrides = collect_trusted_subword_overrides(
                        lexicon,
                        &payload.raw_pinyin,
                        &observed_candidates,
                        &recall_ledger,
                    );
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
                            primary_personalization::Promotion::Literal
                        ),
                        head_boundary_promoted: false,
                        nextword_promoted: false,
                        personalization_changed_top1: primary_promotion.personal(),
                        surface_recency_promoted: false,
                        candidates: observed_candidates,
                        recall_ledger,
                        composed_sub_terms,
                        trusted_subword_overrides,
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
                let candidate_subtitles = if protocol_minor >= CANDIDATE_SUBTITLE_PROTOCOL_MINOR {
                    product_candidates
                        .iter()
                        .filter_map(|choice| {
                            sanitize_candidate_subtitle(choice.subtitle.as_deref())
                                .map(|sub| (choice.candidate.stable_id, sub))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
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
                if !sensitive_base_only && let Some(memory) = dialogue_memory {
                    let observed_pairs: Vec<(u64, String)> = candidates
                        .iter()
                        .filter(|c| {
                            !classics_injected_ids.contains(&c.stable_id)
                                && !spoken_collocations::is_blunt_slang_blocked(&c.text)
                        })
                        .take(16)
                        .map(|c| (c.stable_id, c.text.clone()))
                        .collect();
                    memory
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .observe_served_candidates(&observed_pairs);
                }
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
                        false,
                        false,
                        exact_context_promoted,
                        false,
                        false,
                        personalization_changed_top1,
                        0,
                        "lattice-lm",
                        reranked_top1,
                    );
                }
                if candidates.is_empty() {
                    observed = None;
                    first_reading = None;
                    DecodeResponsePayload {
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
                        candidate_subtitles: Vec::new(),
                    }
                } else {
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
                        candidate_subtitles,
                    }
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
                candidate_subtitles: Vec::new(),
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

pub fn append_mixed_abbreviation_partials(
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

pub fn configured_phrase_candidates(
    raw: &str,
    limit: usize,
    config: &ime_preferences::Configuration,
) -> Vec<DecodeCandidatePayload> {
    let mut candidates: Vec<DecodeCandidatePayload> = Vec::new();
    if limit == 0 || raw.is_empty() || raw.len() > MAX_DECODE_PINYIN_BYTES {
        return candidates;
    }
    let consumed_bytes = u16::try_from(raw.len()).unwrap_or(0);
    for phrase in &config.preferences.phrases {
        if raw.starts_with('/') {
            if !phrase.code.starts_with('/') || phrase.code != raw {
                continue;
            }
        } else if phrase.code.starts_with('/') {
            continue;
        } else {
            let code: String = phrase
                .code
                .chars()
                .filter(|c| !c.is_whitespace() && *c != '\'')
                .collect();
            if code != raw {
                continue;
            }
        }
        if candidates.iter().any(|c| c.text == phrase.text) {
            continue;
        }
        let mut id = 0xcbf29ce484222325_u64;
        for byte in raw.bytes().chain([0]).chain(phrase.text.bytes()) {
            id = (id ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        candidates.push(DecodeCandidatePayload {
            stable_id: id.max(1),
            text: phrase.text.clone(),
            score: 1.0,
            base_rank: candidates.len() as u8,
            consumed_input_bytes: consumed_bytes,
        });
        if candidates.len() >= limit {
            break;
        }
    }
    candidates
}

/// The user picked this candidate over others at least once (a choice count, with or without
/// context), or selected it often enough for the global boost.
pub fn user_chose(user: &UserData, stable_id: u64, bucket: u32) -> bool {
    user.candidate_choice_count(stable_id, true, bucket, false) > 0.0
        || user.candidate_choice_count(stable_id, false, bucket, false) > 0.0
        || user.candidate_boost(stable_id, false) > 0.0
}

/// The user's 错拼纠正 setting (on when no settings are published).
pub fn typo_correction_enabled() -> bool {
    !ime_preferences::active()
        || ime_preferences::current()
            .preferences
            .general
            .correction
}

pub fn runtime_tolerance_policy() -> TolerancePolicy {
    if !ime_preferences::active() {
        return TolerancePolicy::joint_v1();
    }
    let settings = ime_preferences::current();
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
pub fn merge_user_terms_into_resolution(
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
            !candidate.pinyin.is_empty()
                && candidate.pinyin.len() <= ime_user_data::MAX_PINYIN_BYTES
                && candidate
                    .pinyin
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b == b' ')
                && candidate
                    .pinyin
                    .split_ascii_whitespace()
                    .all(|s| (1..=6).contains(&s.len()))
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
pub fn splice_own_terms_into_resolution(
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
        || first.pinyin.starts_with("mixed")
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

pub fn primary_identity(candidates: &[ProductDecodeCandidate]) -> Option<(u64, usize)> {
    candidates
        .first()
        .map(|choice| (choice.candidate.stable_id, choice.consumed_input_bytes))
}

/// Rows on one candidate page: the user's setting, and five rows where no settings apply (a test
/// endpoint).
pub fn candidate_page_size() -> usize {
    if ime_preferences::active() {
        usize::from(
            ime_preferences::current()
                .preferences
                .appearance
                .page_size,
        )
    } else {
        5
    }
}

pub fn organize_decoded_product_homepage(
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

pub fn elapsed_us(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_ipc_protocol::{
        DECODER_SCHEMA_VERSION, DecodeCandidatePayload, DecodeCorrectionKind, DecodeRequestPayload,
        DecodeResolutionKind, DecodeResponsePayload, DecodeStatus, LEXICON_SCHEMA_VERSION,
    };

    fn make_payload(raw_pinyin: &str) -> DecodeRequestPayload {
        DecodeRequestPayload {
            context_epoch: 1,
            deadline_ms: 50,
            max_candidates: 5,
            raw_pinyin: raw_pinyin.to_owned(),
            left_context: String::new(),
            converted_prefix: String::new(),
            right_context: String::new(),
            document_right_context: String::new(),
            expected_engine_generation_id: None,
        }
    }

    fn make_view(
        raw: &str,
        text: &str,
        term_pinyin: &[&str],
        resolution: DecodeResolutionKind,
    ) -> DecodeView {
        let pinyin = term_pinyin.join(" ");
        let consumed = u16::try_from(raw.len()).expect("raw fits u16");
        let cand = DecodeCandidatePayload {
            stable_id: stable_candidate_id(text, &pinyin),
            text: text.to_owned(),
            score: 1.0,
            base_rank: 0,
            consumed_input_bytes: consumed,
        };
        DecodeView {
            response: DecodeResponsePayload {
                rerank_preview: None,
                context_rank_ticket: 0,
                status: DecodeStatus::Ready,
                resolution,
                correction: DecodeCorrectionKind::None,
                correction_start: 0,
                correction_end: 0,
                corrected_syllable: String::new(),
                context_epoch: 1,
                elapsed_us: 0,
                engine_generation_id: [1; 32],
                lexicon_schema: LEXICON_SCHEMA_VERSION,
                decoder_schema: DECODER_SCHEMA_VERSION,
                consumed_input_bytes: consumed,
                candidates: vec![cand],
                candidate_subtitles: Vec::new(),
            },
            observed: None,
            first_reading: Some(repeated_key::Reading {
                text: text.to_owned(),
                pinyin,
                term_pinyin: term_pinyin.iter().map(|s| (*s).to_owned()).collect(),
            }),
            is_mixed_abbreviation: false,
            mixed_abbr_tokens: 0,
        }
    }

    #[test]
    fn soft_typo_single_fragment_repairs_1plus2_and_guards_normal_phrases() {
        let entries = [
            ("杂", "za", 50.0),
            ("咋", "za", 40.0),
            ("再", "zai", 500.0),
            ("大", "da", 500.0),
            ("代", "dai", 400.0),
            ("新", "xin", 500.0),
            ("心", "xin", 400.0),
            ("排序", "pai xu", 400.0),
            ("一下", "yi xia", 400.0),
            ("方案", "fang an", 400.0),
            ("把", "ba", 500.0),
            ("事", "shi", 400.0),
            ("处理好", "chu li hao", 400.0),
            ("过去", "guo qu", 400.0),
            ("帮", "bang", 400.0),
            ("把手", "ba shou", 300.0),
            ("吧", "ba", 400.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode"))
            .expect("open lexicon");
        let mut decoder = IncrementalDecoder::default();

        let score_of = |_ctx: &str, text: &str| -> Option<HostTextScore> {
            let lp = match text {
                "杂排序" => -24.79,
                "咋排序" => -24.32,
                "再排序" => -16.57,
                "咋排序一下" => -35.03,
                "再排序一下" => -27.27,
                "大排序" => -20.96,
                "代排序" => -24.45,
                "新方案" => -15.48,
                "心方案" => -22.40,
                "把事处理好" => -29.15,
                "过去帮把手吧" => -27.00,
                _ => -40.0,
            };
            Some(HostTextScore {
                log_probability: lp,
                unknown_characters: false,
            })
        };

        // 1+2 (`杂|排序` -> `再|排序`, rep_single_full == 1): repairs to 再排序 with 杂排序 at row #2.
        let payload = make_payload("zapaixu");
        let lit = make_view(
            "zapaixu",
            "杂排序",
            &["za", "pai xu"],
            DecodeResolutionKind::Decoded,
        );
        let repaired = soft_typo_repair_view_with_scorer(
            &payload,
            "",
            &lex,
            &mut decoder,
            &lit,
            |raw, _| {
                assert_eq!(raw, "zaipaixu");
                Ok(make_view(
                    raw,
                    "再排序",
                    &["zai", "pai xu"],
                    DecodeResolutionKind::Decoded,
                ))
            },
            score_of,
        )
        .expect("soft repair result")
        .expect("zapaixu should repair to 再排序");
        assert_eq!(repaired.response.candidates[0].text, "再排序");
        assert_eq!(repaired.response.candidates[0].consumed_input_bytes, 7);
        assert_eq!(repaired.response.candidates[1].text, "杂排序");
        assert_eq!(repaired.response.candidates[1].consumed_input_bytes, 7);

        // Syllable-count conservation: a `single_fragment_mode` repair that changes syllable count
        // (`rep_syls != total_syls`) must be rejected.
        let dropped = soft_typo_repair_view_with_scorer(
            &payload,
            "",
            &lex,
            &mut decoder,
            &lit,
            |raw, _| {
                Ok(make_view(
                    raw,
                    "排序",
                    &["pai xu"],
                    DecodeResolutionKind::Decoded,
                ))
            },
            |_ctx, text| {
                let lp = match text {
                    "杂排序" => -24.79,
                    "再排序" => -16.57,
                    "排序" => -9.0,
                    _ => -40.0,
                };
                Some(HostTextScore {
                    log_probability: lp,
                    unknown_characters: false,
                })
            },
        )
        .expect("syllable drop check");
        assert!(
            dropped.is_none(),
            "single_fragment_mode must reject repairs that change syllable count"
        );

        // Normal `1+2` phrases and 5+ syllable sentences with 1 single-char term (`>= 80%` multi-char
        // word coverage, including `basidiguanenglasi` & `tilaobanbeiheiguo`) must never be hijacked.
        for (raw, text, tp) in [
            ("dapaixu", "大排序", &["da", "pai xu"][..]),
            ("xinfangan", "新方案", &["xin", "fang an"][..]),
            ("bashichulihao", "把事处理好", &["ba", "shi", "chu li hao"][..]),
            (
                "guoqubangbashouba",
                "过去帮把手吧",
                &["guo qu", "bang", "ba shou", "ba"][..],
            ),
            (
                "basidiguanenglasi",
                "拔丝地瓜能拉丝",
                &["ba si", "di gua", "neng", "la si"][..],
            ),
            (
                "tilaobanbeiheiguo",
                "替老板背黑锅",
                &["ti", "lao ban", "bei hei guo"][..],
            ),
        ] {
            let p = make_payload(raw);
            let l = make_view(raw, text, tp, DecodeResolutionKind::Decoded);
            let out = soft_typo_repair_view_with_scorer(
                &p,
                "",
                &lex,
                &mut decoder,
                &l,
                |_, _| panic!("guard phrase {raw} must not invoke repair decode"),
                |_ctx, s| {
                    // Even with artificially poor LM scores on 5+ syllable sentences, the
                    // `total_syls <= 4` structural bound must short-circuit before scoring.
                    let lp = match s {
                        "拔丝地瓜能拉丝" => -52.0,
                        "替老板背黑锅" => -46.0,
                        _ => score_of(_ctx, s).map_or(-40.0, |v| v.log_probability),
                    };
                    Some(HostTextScore {
                        log_probability: lp,
                        unknown_characters: false,
                    })
                },
            )
            .expect("guard check");
            assert!(out.is_none(), "guard phrase {raw} ({text}) must not be repaired");
        }
    }

    #[test]
    fn uv_soft_repair_promotes_weak_literals_injects_secondary_and_guards_exact_words() {
        let entries = [
            ("卢瑟", "lu se", 124.0),
            ("绿色", "lv se", 500_424.0),
            ("奴性", "nu xing", 3_945.0),
            ("女性", "nv xing", 500_648.0),
            ("路行", "lu xing", 10_500.0),
            ("旅行", "lv xing", 332_080.0),
            ("努尔", "nu er", 6_505.0),
            ("女儿", "nv er", 99_998.0),
            ("路由", "lu you", 148_632.0),
            ("旅游", "lv you", 500_976.0),
            ("路口", "lu kou", 256_908.0),
            ("绿", "lv", 500.0),
            ("口", "kou", 500.0),
            ("努力", "nu li", 500_976.0),
            ("女", "nv", 500.0),
            ("力", "li", 500.0),
            ("录音", "lu yin", 320_232.0),
            ("绿荫", "lv yin", 17_455.0),
            ("路线", "lu xian", 421_312.0),
            ("绿线", "lv xian", 6_305.0),
            ("怒火", "nu huo", 38_465.0),
            ("火", "huo", 500.0),
            ("律师", "lv shi", 500_408.0),
            ("炉石", "lu shi", 9_999.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode"))
            .expect("open lexicon");
        let mut decoder = IncrementalDecoder::default();

        let score_of = |ctx: &str, text: &str| -> Option<HostTextScore> {
            let lp = match (ctx, text) {
                ("", "卢瑟") => -14.31,
                ("", "绿色") => -9.46,
                ("", "奴性") => -21.87,
                ("", "女性") => -9.87,
                ("", "路行") => -15.79,
                ("", "旅行") => -10.40,
                ("", "努尔") => -10.94,
                ("", "女儿") => -10.07,
                ("", "路由") => -8.97,
                ("", "旅游") => -9.81,
                ("出去", "路由") => -11.67,
                ("出去", "旅游") => -5.31,
                ("路由器", "路由") => -14.12,
                ("路由器", "旅游") => -13.00,
                ("", "路口") => -13.91,
                ("", "绿口") => -20.13,
                ("", "努力") => -10.03,
                ("", "女力") => -20.54,
                ("", "录音") => -11.08,
                ("", "绿荫") => -20.55,
                ("", "路线") => -10.00,
                ("", "绿线") => -15.81,
                ("", "怒火") => -11.79,
                ("", "女火") => -20.59,
                ("", "律师") => -11.27,
                ("", "炉石") => -20.43,
                _ => -24.0,
            };
            Some(HostTextScore {
                log_probability: lp,
                unknown_characters: false,
            })
        };

        // Weak-literal targets promote to Top-1 with literal preserved at row #2.
        for (raw, lit_text, lit_py, rep_raw, rep_text, rep_py) in [
            ("luse", "卢瑟", "lu se", "lvse", "绿色", "lv se"),
            ("nuxing", "奴性", "nu xing", "nvxing", "女性", "nv xing"),
            ("luxing", "路行", "lu xing", "lvxing", "旅行", "lv xing"),
            ("nuer", "努尔", "nu er", "nver", "女儿", "nv er"),
        ] {
            let p = make_payload(raw);
            let mut lit = make_view(raw, lit_text, &[lit_py], DecodeResolutionKind::Exact);
            let outcome = uv_soft_repair_view_with_scorer(
                &p,
                "",
                &lex,
                &mut decoder,
                &mut lit,
                |corrected, _| {
                    assert_eq!(corrected, rep_raw);
                    Ok(make_view(
                        corrected,
                        rep_text,
                        &[rep_py],
                        DecodeResolutionKind::Exact,
                    ))
                },
                score_of,
            )
            .expect("uv repair");
            match outcome {
                UvSoftRepairOutcome::Promoted(view) => {
                    assert_eq!(view.response.candidates[0].text, rep_text, "raw={raw}");
                    assert_eq!(
                        usize::from(view.response.candidates[0].consumed_input_bytes),
                        raw.len()
                    );
                    assert_eq!(view.response.candidates[1].text, lit_text, "raw={raw}");
                }
                _ => panic!("expected Promoted for {raw}"),
            }
        }

        // High-weight `luyou` (`路由`): cold start keeps #1 `路由` and surfaces #2 `旅游`.
        let p_luyou = make_payload("luyou");
        let mut lit_luyou = make_view("luyou", "路由", &["lu you"], DecodeResolutionKind::Exact);
        let cold = uv_soft_repair_view_with_scorer(
            &p_luyou,
            "",
            &lex,
            &mut decoder,
            &mut lit_luyou,
            |corrected, _| {
                assert_eq!(corrected, "lvyou");
                Ok(make_view(
                    corrected,
                    "旅游",
                    &["lv you"],
                    DecodeResolutionKind::Exact,
                ))
            },
            score_of,
        )
        .expect("luyou cold");
        assert!(matches!(cold, UvSoftRepairOutcome::InjectedSecondary));
        assert_eq!(lit_luyou.response.candidates[0].text, "路由");
        assert_eq!(lit_luyou.response.candidates[1].text, "旅游");
        assert_eq!(lit_luyou.response.candidates[1].consumed_input_bytes, 5);

        // `出去 + luyou` promotes `旅游` to #1 with `路由` preserved at #2.
        let mut lit_luyou_ctx =
            make_view("luyou", "路由", &["lu you"], DecodeResolutionKind::Exact);
        let travel = uv_soft_repair_view_with_scorer(
            &p_luyou,
            "出去",
            &lex,
            &mut decoder,
            &mut lit_luyou_ctx,
            |corrected, _| {
                Ok(make_view(
                    corrected,
                    "旅游",
                    &["lv you"],
                    DecodeResolutionKind::Exact,
                ))
            },
            score_of,
        )
        .expect("luyou travel ctx");
        match travel {
            UvSoftRepairOutcome::Promoted(view) => {
                assert_eq!(view.response.candidates[0].text, "旅游");
                assert_eq!(view.response.candidates[1].text, "路由");
            }
            _ => panic!("expected Promoted for 出去 + luyou"),
        }

        // `路由器 + luyou` keeps `路由` #1 (never hijacks networking context).
        let mut lit_luyou_net =
            make_view("luyou", "路由", &["lu you"], DecodeResolutionKind::Exact);
        let net = uv_soft_repair_view_with_scorer(
            &p_luyou,
            "路由器",
            &lex,
            &mut decoder,
            &mut lit_luyou_net,
            |corrected, _| {
                Ok(make_view(
                    corrected,
                    "旅游",
                    &["lv you"],
                    DecodeResolutionKind::Exact,
                ))
            },
            score_of,
        )
        .expect("luyou net ctx");
        assert!(matches!(net, UvSoftRepairOutcome::InjectedSecondary));
        assert_eq!(lit_luyou_net.response.candidates[0].text, "路由");

        // Guard exact words must NEVER promote or inject over Top-1 (skipped in prefilter).
        for (raw, text, py) in [
            ("lukou", "路口", "lu kou"),
            ("nuli", "努力", "nu li"),
            ("luyin", "录音", "lu yin"),
            ("luxian", "路线", "lu xian"),
            ("nuhuo", "怒火", "nu huo"),
            ("lvse", "绿色", "lv se"),
            ("lvshi", "律师", "lv shi"),
            ("nver", "女儿", "nv er"),
            ("lvxing", "旅行", "lv xing"),
        ] {
            let p = make_payload(raw);
            let mut lit = make_view(raw, text, &[py], DecodeResolutionKind::Exact);
            let out = uv_soft_repair_view_with_scorer(
                &p,
                "",
                &lex,
                &mut decoder,
                &mut lit,
                |_, _| panic!("guard {raw} must be skipped in prefilter"),
                score_of,
            )
            .expect("guard uv");
            assert!(matches!(out, UvSoftRepairOutcome::None), "guard {raw} failed");
            assert_eq!(lit.response.candidates[0].text, text);
        }
    }

    #[test]
    fn sensitive_base_only_short_circuits_all_soft_repair_lanes() {
        assert!(!allows_soft_repair_lanes(true, true, false));
        assert!(!allows_soft_repair_lanes(false, false, false));
        assert!(!allows_soft_repair_lanes(false, true, true));
        assert!(allows_soft_repair_lanes(false, true, false));
    }

    #[test]
    fn soft_typo_repair_rejects_stacked_correction_and_completion_decode() {
        let entries = [
            ("杂", "za", 50.0),
            ("再", "zai", 500.0),
            ("排序", "pai xu", 400.0),
            ("再排序", "zai pai xu", 500.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode"))
            .expect("open lexicon");
        let mut decoder = IncrementalDecoder::default();
        let score_of = |_ctx: &str, text: &str| -> Option<HostTextScore> {
            let lp = match text {
                "杂排序" => -24.79,
                "再排序" => -16.57,
                _ => -40.0,
            };
            Some(HostTextScore {
                log_probability: lp,
                unknown_characters: false,
            })
        };
        let payload = make_payload("zapaixu");
        let lit = make_view(
            "zapaixu",
            "杂排序",
            &["za", "pai xu"],
            DecodeResolutionKind::Decoded,
        );

        // 1. Stacked second correction (`correction != None`, even with `resolution = Exact`).
        let stacked = soft_typo_repair_view_with_scorer(
            &payload,
            "",
            &lex,
            &mut decoder,
            &lit,
            |raw, _| {
                let mut view = make_view(raw, "再排序", &["zai pai xu"], DecodeResolutionKind::Exact);
                view.response.correction = DecodeCorrectionKind::KeyboardNeighbor;
                view.response.correction_start = 0;
                view.response.correction_end = 3;
                Ok(view)
            },
            score_of,
        )
        .expect("stacked check");
        assert!(
            stacked.is_none(),
            "soft_typo_repair_view must reject a stacked second correction"
        );

        // 2. Completion decode (`resolution = Completion`, even with `correction = None`).
        let completion = soft_typo_repair_view_with_scorer(
            &payload,
            "",
            &lex,
            &mut decoder,
            &lit,
            |raw, _| {
                Ok(make_view(
                    raw,
                    "再排序",
                    &["zai pai xuan"],
                    DecodeResolutionKind::Completion,
                ))
            },
            score_of,
        )
        .expect("completion check");
        assert!(
            completion.is_none(),
            "soft_typo_repair_view must reject Completion decodes on finished input"
        );
    }

    #[test]
    fn uv_soft_repair_rejects_stacked_correction_and_completion_decode() {
        let entries = [
            ("卢瑟", "lu se", 124.0),
            ("绿色", "lv se", 500_424.0),
            ("路由", "lu you", 148_632.0),
            ("旅游", "lv you", 500_976.0),
            ("路车", "lu che", 100.0),
            ("绿", "lv", 500.0),
            ("车", "che", 500.0),
            ("旅程", "lv cheng", 500_000.0),
        ]
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.into(),
            pinyin: pinyin.into(),
            weight,
        });
        let lex = Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode"))
            .expect("open lexicon");
        let mut decoder = IncrementalDecoder::default();
        let score_of = |_ctx: &str, text: &str| -> Option<HostTextScore> {
            let lp = match text {
                "卢瑟" => -14.31,
                "绿色" => -9.46,
                "路由" => -8.97,
                "旅游" => -9.81,
                "路车" => -16.00,
                "绿车" => -11.00,
                "旅程" => -9.20,
                _ => -24.0,
            };
            Some(HostTextScore {
                log_probability: lp,
                unknown_characters: false,
            })
        };

        // 1. Weak literal promotion blocked when `decode(&repair.corrected)` carries a 2nd edit.
        let p_luse = make_payload("luse");
        let mut lit_luse = make_view("luse", "卢瑟", &["lu se"], DecodeResolutionKind::Exact);
        let stacked_promote = uv_soft_repair_view_with_scorer(
            &p_luse,
            "",
            &lex,
            &mut decoder,
            &mut lit_luse,
            |corrected, _| {
                let mut view = make_view(
                    corrected,
                    "绿色",
                    &["lv se"],
                    DecodeResolutionKind::Exact,
                );
                view.response.correction = DecodeCorrectionKind::MissingLetter;
                Ok(view)
            },
            score_of,
        )
        .expect("uv stacked promote");
        assert!(matches!(stacked_promote, UvSoftRepairOutcome::None));
        assert_eq!(lit_luse.response.candidates[0].text, "卢瑟");

        // 2. Strong literal secondary injection also blocked when 2nd edit is present.
        let p_luyou = make_payload("luyou");
        let mut lit_luyou = make_view("luyou", "路由", &["lu you"], DecodeResolutionKind::Exact);
        let stacked_secondary = uv_soft_repair_view_with_scorer(
            &p_luyou,
            "",
            &lex,
            &mut decoder,
            &mut lit_luyou,
            |corrected, _| {
                let mut view = make_view(
                    corrected,
                    "旅游",
                    &["lv you"],
                    DecodeResolutionKind::Exact,
                );
                view.response.correction = DecodeCorrectionKind::KeyboardNeighbor;
                Ok(view)
            },
            score_of,
        )
        .expect("uv stacked secondary");
        assert!(matches!(stacked_secondary, UvSoftRepairOutcome::None));
        assert_eq!(lit_luyou.response.candidates.len(), 1);

        // 3. Completion hijack (`luche -> lvche -> lvcheng("旅程")`) blocked even with `correction = None`.
        let p_luche = make_payload("luche");
        let mut lit_luche = make_view("luche", "路车", &["lu che"], DecodeResolutionKind::Exact);
        let completion_hijack = uv_soft_repair_view_with_scorer(
            &p_luche,
            "",
            &lex,
            &mut decoder,
            &mut lit_luche,
            |corrected, _| {
                Ok(make_view(
                    corrected,
                    "旅程",
                    &["lv cheng"],
                    DecodeResolutionKind::Completion,
                ))
            },
            score_of,
        )
        .expect("uv completion hijack");
        assert!(matches!(completion_hijack, UvSoftRepairOutcome::None));
        assert_eq!(lit_luche.response.candidates[0].text, "路车");
    }

    #[test]
    fn phase2_l4_six_channel_dual_track_and_empty_nocandidates_guard() {
        use crate::spoken_collocations::{
            PHRASE_FLAG_SUBSTR_SLANG_GUARD, RegisterTier, SpokenCollocationsIndex,
            SpokenPhraseSourceRecord, with_test_index,
        };
        use std::sync::Arc;

        let idx = Arc::new(
            SpokenCollocationsIndex::from_synthetic_records(
                &[
                    SpokenPhraseSourceRecord {
                        reading: "cao dan".into(),
                        surface: "操蛋".into(),
                        register_tier: RegisterTier::BluntEmotionalSlang,
                        flags: PHRASE_FLAG_SUBSTR_SLANG_GUARD,
                        llr_q20: 0,
                    },
                    SpokenPhraseSourceRecord {
                        reading: "gun".into(),
                        surface: "滚".into(),
                        register_tier: RegisterTier::BluntEmotionalSlang,
                        flags: 0,
                        llr_q20: 0,
                    },
                ],
                &[],
            )
            .unwrap(),
        );

        let abbr_lex = Lexicon::from_bytes(
            ime_lexicon::encode(
                &[
                    ("操蛋\u{e000}cao dan", "c d", 5000.0),
                    ("菜单\u{e000}cai dan", "c d", 3000.0),
                    ("操蛋事\u{e000}cao dan shi", "c d s", 5000.0),
                    ("你", "ni", 100.0),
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

        with_test_index(idx, || {
            // Ch.2: `resolve_abbreviation` filters `操蛋` from `c d`, leaving `菜单`; and on `c d s`
            // where whole entries are all slang (`操蛋事`), falls back cleanly to prefix `c d -> 菜单`!
            let cd = resolve_abbreviation(&abbr_lex, "cd")
                .unwrap()
                .expect("cd resolves");
            assert_eq!(cd.candidates.len(), 1);
            assert_eq!(cd.candidates[0].term, "菜单");

            let cds = resolve_abbreviation(&abbr_lex, "cds")
                .unwrap()
                .expect("cds falls back to prefix cd");
            assert_eq!(cds.consumed_input_bytes, 2);
            assert_eq!(cds.candidates[0].term, "菜单");

            // Ch.2: single-consonant initial preview blocks 1-char Tier 2 (`滚`) while keeping `个`.
            let single_lex = Lexicon::from_bytes(
                ime_lexicon::encode(
                    &[("滚", "gun", 9000.0), ("个", "ge", 5000.0)].map(|(t, p, w)| {
                        ime_lexicon::SourceEntry {
                            term: t.into(),
                            pinyin: p.into(),
                            weight: w,
                        }
                    }),
                )
                .unwrap(),
            )
            .unwrap();
            let g_init = resolve_single_consonant_initial(&single_lex, b'g', "g", "", false, 5)
                .unwrap()
                .expect("g initial resolves");
            assert!(g_init.candidates.iter().all(|c| c.term != "滚"));
            assert!(g_init.candidates.iter().any(|c| c.term == "个"));

            // Ch.2/Ch.3/Ch.4 empty-after-filter protocol guard (`SA-P2-01`): an abbreviation-only
            // slang lexicon returns `None` from `resolve_abbreviation`, and `decode_view_with_classics`
            // emits `DecodeStatus::NoCandidates`, NEVER `Ready` with empty candidates!
            let slang_only_full = Lexicon::from_bytes(
                ime_lexicon::encode(
                    &[("操蛋", "cao dan", 5000.0)].map(|(t, p, w)| ime_lexicon::SourceEntry {
                        term: t.into(),
                        pinyin: p.into(),
                        weight: w,
                    }),
                )
                .unwrap(),
            )
            .unwrap();
            let slang_only_abbr = Lexicon::from_bytes(
                ime_lexicon::encode(
                    &[("操蛋\u{e000}cao dan", "c d", 5000.0), ("你", "ni", 100.0)].map(
                        |(t, p, w)| ime_lexicon::SourceEntry {
                            term: t.into(),
                            pinyin: p.into(),
                            weight: w,
                        },
                    ),
                )
                .unwrap(),
            )
            .unwrap();
            assert!(resolve_abbreviation(&slang_only_abbr, "cd").unwrap().is_none());

            // End-to-end `decode_view_with_classics` on Ch.1 (passive full pinyin `caodan`) allows
            // `操蛋`, while Ch.2 (`cd`), Ch.3 (`caoda` completion) & Ch.4 (`caodsn` typo) emit `NoCandidates`!
            let mut e2e_dec = IncrementalDecoder::default();
            let models = DecodeModels {
                engine_generation_id: [1; 32],
                context_session: None,
                personalization: None,
                dialogue_memory: None,
            };
            let run_decode = |raw: &str, dec: &mut IncrementalDecoder| {
                let mut p = make_payload(raw);
                p.deadline_ms = 40;
                let f = Frame::new(MessageKind::DecodeRequest, p.encode().unwrap(), 1, 1, 1, 1)
                    .unwrap();
                decode_view_with_classics(
                    &f,
                    1,
                    PROTOCOL_MINOR,
                    &p,
                    &slang_only_full,
                    Some(&slang_only_abbr),
                    dec,
                    models,
                    Some(false),
                )
                .unwrap()
            };
            // Ch.1: passive full pinyin `caodan` is allowed without censorship.
            let ch1 = run_decode("caodan", &mut e2e_dec);
            assert_eq!(ch1.response.status, DecodeStatus::Ready);
            assert_eq!(ch1.response.candidates[0].text, "操蛋");
            // Ch.2: abbreviation `cd` filtered to empty -> `NoCandidates` (never empty `Ready`).
            let ch2 = run_decode("cd", &mut e2e_dec);
            assert_eq!(ch2.response.status, DecodeStatus::NoCandidates);
            assert!(ch2.response.candidates.is_empty());
            // Ch.3: unfinished completion `caoda` filtered to empty -> `NoCandidates`.
            let ch3 = run_decode("caoda", &mut e2e_dec);
            assert_eq!(ch3.response.status, DecodeStatus::NoCandidates);
            assert!(ch3.response.candidates.is_empty());
            // Ch.4: typo `caodsn` filtered to empty -> `NoCandidates`.
            let ch4 = run_decode("caodsn", &mut e2e_dec);
            assert_eq!(ch4.response.status, DecodeStatus::NoCandidates);
            assert!(ch4.response.candidates.is_empty());

            // Ch.4: soft_typo_repair_view & uv_soft_repair_view reject repairs producing blunt slang.
            let repair_lex = Lexicon::from_bytes(
                ime_lexicon::encode(
                    &[
                        ("草", "cao", 100.0),
                        ("蛋", "dan", 100.0),
                        ("操", "cao", 500.0),
                        ("操蛋", "cao dan", 500_000.0),
                        ("这", "zhe", 500.0),
                        ("事", "shi", 500.0),
                        ("单", "dan", 500.0),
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
            let mut dec = IncrementalDecoder::default();
            let p_soft = make_payload("zheshicaoda");
            let lit_soft = make_view(
                "zheshicaoda",
                "这事草大",
                &["zhe", "shi", "cao", "da"],
                DecodeResolutionKind::Decoded,
            );
            let soft_out = soft_typo_repair_view_with_scorer(
                &p_soft,
                "",
                &repair_lex,
                &mut dec,
                &lit_soft,
                |corrected, _| {
                    Ok(make_view(
                        corrected,
                        "这事操蛋",
                        &["zhe", "shi", "cao dan"],
                        DecodeResolutionKind::Decoded,
                    ))
                },
                |_ctx, text| {
                    let lp = if text == "这事操蛋" { -14.0 } else { -36.0 };
                    Some(HostTextScore {
                        log_probability: lp,
                        unknown_characters: false,
                    })
                },
            )
            .expect("soft slang guard");
            assert!(soft_out.is_none());

            // Ch.5: `dialogue_memory` refuses to record snapshots containing `SUBSTR_SLANG_GUARD`.
            let mut sessions = ContextSessionStore::default();
            let memory = Mutex::new(context_session::RecentDialogueMemory::default());
            let snap = ime_ipc_protocol::ContextSnapshotPayload {
                context_epoch: 1,
                revision: 1,
                source: ime_ipc_protocol::ContextSnapshotSource::DocumentSnapshot,
                text: "今天真是操蛋".into(),
            };
            let frame = Frame::new(
                ime_ipc_protocol::MessageKind::ContextSnapshotUpdate,
                snap.encode().unwrap(),
                1,
                1,
                1,
                0,
            )
            .unwrap();
            process_context_snapshot_update(&frame, &mut sessions, Some(&memory)).unwrap();
            assert!(
                memory
                    .lock()
                    .unwrap()
                    .active_carry(Instant::now())
                    .is_none(),
                "slang document snapshot must not pollute dialogue_memory"
            );

            // Ch.6 (`SA-P2-05`): new SensitiveBaseOnly session defensively clears recent_text & topic_sketch.
            let mut sens_sessions = ContextSessionStore::default();
            let sens_snap = ime_ipc_protocol::ContextSnapshotPayload {
                context_epoch: 1,
                revision: 1,
                source: ime_ipc_protocol::ContextSnapshotSource::SensitiveBaseOnly,
                text: "机密密码".into(),
            };
            sens_sessions.update(99, &sens_snap).unwrap();
            let sens_view = sens_sessions.view(99).expect("sensitive session created");
            assert!(sens_view.recent_text.is_empty());
            assert!(sens_view.immediate_suffix.is_empty());
            assert!(sens_view.topic_sketch.is_empty());
        });
    }

    #[test]
    fn phase2_l4_retain_non_slang_response_renumbers_base_rank_and_handles_empty() {
        use crate::spoken_collocations::with_test_index;
        use ime_engine::spoken_collocations::{
            PHRASE_FLAG_SUBSTR_SLANG_GUARD, RegisterTier, SpokenCollocationsIndex,
            SpokenPhraseSourceRecord,
        };
        use ime_ipc_protocol::{
            DECODER_SCHEMA_VERSION, DecodeCandidatePayload, DecodeResponsePayload,
            LEXICON_SCHEMA_VERSION,
        };
        use std::sync::Arc;

        let idx = Arc::new(
            SpokenCollocationsIndex::from_synthetic_records(
                &[SpokenPhraseSourceRecord {
                    reading: "cao dan".into(),
                    surface: "操蛋".into(),
                    register_tier: RegisterTier::BluntEmotionalSlang,
                    flags: PHRASE_FLAG_SUBSTR_SLANG_GUARD,
                    llr_q20: 0,
                }],
                &[],
            )
            .unwrap(),
        );
        let mk_cand = |id: u64, text: &str, rank: u8| DecodeCandidatePayload {
            stable_id: id,
            text: text.to_owned(),
            score: 100.0 - f32::from(rank),
            base_rank: rank,
            consumed_input_bytes: 6,
        };
        let mk_resp = |candidates: Vec<DecodeCandidatePayload>,
                       subtitles: Vec<(u64, String)>| DecodeResponsePayload {
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Decoded,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            consumed_input_bytes: 6,
            context_epoch: 1,
            context_rank_ticket: 0,
            elapsed_us: 0,
            engine_generation_id: [1; 32],
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            candidates,
            rerank_preview: None,
            candidate_subtitles: subtitles,
        };

        with_test_index(idx, || {
            // Middle Tier-2 candidate removed -> base_rank renumbered [0, 1, 2], dropped subtitle
            // purged, and wire validation succeeds.
            let mut resp = mk_resp(
                vec![
                    mk_cand(10, "菜单", 0),
                    mk_cand(11, "彩蛋", 1),
                    mk_cand(12, "操蛋啊", 2),
                    mk_cand(13, "草单", 3),
                ],
                vec![(12, "slang-sub".into()), (13, "ok-sub".into())],
            );
            assert!(retain_non_slang_response_candidates(&mut resp));
            assert_eq!(resp.status, DecodeStatus::Ready);
            assert_eq!(
                resp.candidates
                    .iter()
                    .map(|c| (c.text.as_str(), c.base_rank))
                    .collect::<Vec<_>>(),
                vec![("菜单", 0), ("彩蛋", 1), ("草单", 2)]
            );
            assert_eq!(resp.candidate_subtitles, vec![(13, "ok-sub".into())]);
            let wire = resp
                .encode_for_minor(PROTOCOL_MINOR)
                .expect("renumbered response must pass protocol validation and wire encode");
            assert_eq!(
                DecodeResponsePayload::decode_for_minor(&wire, PROTOCOL_MINOR).unwrap(),
                resp
            );

            // All candidates removed -> safely transitions to valid `NoCandidates` wire frame.
            let mut empty_resp = mk_resp(
                vec![mk_cand(20, "操蛋", 0), mk_cand(21, "操蛋啊", 1)],
                vec![(20, "sub".into())],
            );
            assert!(!retain_non_slang_response_candidates(&mut empty_resp));
            assert_eq!(empty_resp.status, DecodeStatus::NoCandidates);
            assert_eq!(empty_resp.resolution, DecodeResolutionKind::None);
            assert!(empty_resp.candidates.is_empty());
            assert!(empty_resp.candidate_subtitles.is_empty());
            let empty_wire = empty_resp
                .encode_for_minor(PROTOCOL_MINOR)
                .expect("NoCandidates fallback must pass protocol validation and wire encode");
            assert_eq!(
                DecodeResponsePayload::decode_for_minor(&empty_wire, PROTOCOL_MINOR).unwrap(),
                empty_resp
            );
        });
    }

    #[test]
    fn preserve_literal_english_second_row_honors_max_candidates_observed_ledger_and_sensitive_mode() {
        let mk_cand = |id: u64, text: &str, rank: u8, consumed: u16| DecodeCandidatePayload {
            stable_id: id,
            text: text.to_owned(),
            consumed_input_bytes: consumed,
            base_rank: rank,
            score: 10.0,
        };
        let mk_resp = |consumed: u16, candidates: Vec<DecodeCandidatePayload>| DecodeResponsePayload {
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Exact,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            consumed_input_bytes: consumed,
            context_epoch: 1,
            context_rank_ticket: 0,
            elapsed_us: 0,
            engine_generation_id: [1; 32],
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            candidates,
            rerank_preview: None,
            candidate_subtitles: Vec::new(),
        };

        // Simulate `kafka` (5 bytes) repaired to `kaka` (4 bytes): `literal` has `#1 Kafka` (5B),
        // `repaired` has `#1 卡卡` (mapped back to 5B in response, 4B in `observed.raw_pinyin`).
        let kafka_id = 777_u64;
        let kaka_id = 888_u64;
        let mk_observed = |raw: &str,
                           cands: Vec<ObservedCandidate>,
                           ledger: CandidateRecallLedger| ObservedDecode {
            composition_generation: 1,
            learning_epoch: 1,
            feedback_recorded: false,
            observation_recorded: false,
            primary_auto_rerank_paused: false,
            reranked_top1: String::new(),
            session_nonce: 1,
            context_id: 1,
            engine_generation: "test".into(),
            raw_pinyin: raw.to_owned(),
            converted_prefix: String::new(),
            left_context_chars: 0,
            document_context: String::new(),
            context_semantic_tokens: Vec::new(),
            context_source: String::new(),
            context_snapshot_chars: 0,
            context_immediate_chars: 0,
            context_recent_clause_chars: 0,
            context_model_suffix_chars: 0,
            context_character_backoff_chars: 0,
            context_topic_feature_count: 0,
            context_content_epoch_current: false,
            context_feature_schema: String::new(),
            context_normalized_clause_chars: 0,
            context_unit_count: 0,
            context_ascii_runs: 0,
            context_numeric_runs: 0,
            context_sentence_boundary_found: false,
            contextual_full_candidate_count: 0,
            decode_elapsed_us: 0,
            head_boundary_shadow_ranking: Vec::new(),
            head_boundary_promoted: false,
            resolution: "exact".into(),
            correction: "none".into(),
            candidates: cands,
            decoder_top1: String::new(),
            before_nextword_top1: String::new(),
            before_personalization_top1: String::new(),
            shown_top1: String::new(),
            composition_promoted: false,
            exact_context_promoted: false,
            nextword_promoted: false,
            personalization_changed_top1: false,
            surface_recency_promoted: false,
            recall_ledger: ledger,
            composed_sub_terms: Vec::new(),
            trusted_subword_overrides: Vec::new(),
        };

        let make_literal = |with_observed: bool| {
            let mut lit_ledger = CandidateRecallLedger::from_decoder_candidates(
                "kafka",
                &[],
                5,
                CandidateCorrectionPath {
                    kind: "none".into(),
                    cost: 0,
                    count: 0,
                },
            );
            let kafka_candidate = Candidate {
                stable_id: kafka_id,
                term: "Kafka".into(),
                pinyin: "mixed:kafka:0-5:kafka".into(),
                weight: 24.8,
                score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
                source_role: LexiconLayerRole::RecallOnly,
                lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                    covered_syllables: 1,
                    total_syllables: 1,
                },
                terms: vec!["Kafka".into()],
                term_pinyin: vec!["<ascii:kafka>".into()],
            };
            lit_ledger.record_product_candidate(&kafka_candidate, 5, 0);
            DecodeView {
                response: mk_resp(5, vec![mk_cand(kafka_id, "Kafka", 0, 5)]),
                observed: with_observed.then(|| {
                    mk_observed(
                        "kafka",
                        vec![ObservedCandidate {
                            stable_id: kafka_id,
                            text: "Kafka".into(),
                            consumed_input_bytes: 5,
                            before_nextword_rank: 1,
                            before_personalization_rank: 1,
                            shown_rank: 1,
                        }],
                        lit_ledger,
                    )
                }),
                first_reading: None,
                is_mixed_abbreviation: false,
                mixed_abbr_tokens: 0,
            }
        };

        let make_repaired = |with_observed: bool| DecodeView {
            response: mk_resp(
                5,
                vec![mk_cand(kaka_id, "卡卡", 0, 5), mk_cand(889, "卡", 1, 2)],
            ),
            observed: with_observed.then(|| {
                mk_observed(
                    "kaka",
                    vec![ObservedCandidate {
                        stable_id: kaka_id,
                        text: "卡卡".into(),
                        consumed_input_bytes: 4,
                        before_nextword_rank: 1,
                        before_personalization_rank: 1,
                        shown_rank: 1,
                    }],
                    CandidateRecallLedger::from_decoder_candidates(
                        "kaka",
                        &[],
                        4,
                        CandidateCorrectionPath {
                            kind: "none".into(),
                            cost: 0,
                            count: 0,
                        },
                    ),
                )
            }),
            first_reading: None,
            is_mixed_abbreviation: false,
            mixed_abbr_tokens: 0,
        };

        // 1. Normal (`max_candidates = 5`): inserts `Kafka` at #2, adopts into `observed` & `recall_ledger`
        //    with `consumed_input_bytes == observed.raw_pinyin.len()` (4), and encodes cleanly.
        let literal = make_literal(true);
        let mut view = make_repaired(true);
        preserve_literal_english_second_row(&mut view, &literal, 5, 5);
        assert_eq!(view.response.candidates[0].text, "卡卡");
        assert_eq!(view.response.candidates[1].text, "Kafka");
        assert_eq!(view.response.candidates[1].base_rank, 1);
        assert!(view.response.encode_for_minor(PROTOCOL_MINOR).is_ok());
        let obs = view.observed.as_ref().expect("observed kept");
        let adopted = obs
            .candidates
            .iter()
            .find(|c| c.stable_id == kafka_id)
            .expect("Kafka adopted into observed");
        assert_eq!(adopted.consumed_input_bytes, obs.raw_pinyin.len());
        assert_eq!(adopted.shown_rank, 2);
        let ledger_path = obs
            .recall_ledger
            .selected(kafka_id)
            .expect("Kafka adopted into recall_ledger");
        assert_eq!(ledger_path.consumed_input_bytes, obs.raw_pinyin.len());

        // 2. `max_candidates = 1`: must NOT exceed caller's limit or inject a second row.
        let mut view_one = make_repaired(true);
        view_one.response.candidates.truncate(1);
        preserve_literal_english_second_row(&mut view_one, &literal, 5, 1);
        assert_eq!(view_one.response.candidates.len(), 1);
        assert_eq!(view_one.response.candidates[0].text, "卡卡");

        // 3. `SensitiveBaseOnly` (`observed: None`): keeps #2 `Kafka` without creating any observation.
        let mut view_sensitive = make_repaired(false);
        let lit_sensitive = make_literal(false);
        preserve_literal_english_second_row(&mut view_sensitive, &lit_sensitive, 5, 5);
        assert_eq!(view_sensitive.response.candidates[1].text, "Kafka");
        assert!(view_sensitive.observed.is_none());
    }

    #[test]
    fn s4_subword_feedback_retract_and_safe001_fail_closed() {
        let lex_bytes = ime_lexicon::encode_layered(&[
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "本级".into(),
                    pinyin: "ben ji".into(),
                    weight: 22_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "本机".into(),
                    pinyin: "ben ji".into(),
                    weight: 22_500.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "笨鸡".into(),
                    pinyin: "ben ji".into(),
                    weight: 400.0,
                },
                role: LexiconLayerRole::RecallOnly,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "命令行".into(),
                    pinyin: "ming ling hang".into(),
                    weight: 120_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
            ime_lexicon::LayeredSourceEntry {
                entry: ime_lexicon::SourceEntry {
                    term: "版本".into(),
                    pinyin: "ban ben".into(),
                    weight: 200_000.0,
                },
                role: LexiconLayerRole::Trusted,
            },
        ])
        .expect("encode layered lexicon");
        let lex = Lexicon::from_bytes(lex_bytes).expect("open lexicon");

        let state = PersonalizationState::open_in_memory(true).expect("open in-memory");
        let raw = "benjiminglinghangbanben";
        let full_bytes = raw.len();
        let grade_id = ime_lexicon::stable_candidate_id(
            "本级命令行版本",
            "ben ji ming ling hang ban ben",
        );
        let host_id = ime_lexicon::stable_candidate_id(
            "本机命令行版本",
            "ben ji ming ling hang ban ben",
        );
        let recall_only_sent_id = ime_lexicon::stable_candidate_id(
            "笨鸡命令行版本",
            "ben ji ming ling hang ban ben",
        );
        let sub_host_id = ime_lexicon::stable_candidate_id("本机", "ben ji");
        let sub_recall_only_id = ime_lexicon::stable_candidate_id("笨鸡", "ben ji");

        let mk_cand = |id: u64, head: &str| Candidate {
            stable_id: id,
            term: format!("{head}命令行版本"),
            pinyin: "ben ji ming ling hang ban ben".into(),
            weight: 12.0,
            score_kind: ime_lexicon::CandidateScoreKind::DecoderLogScore,
            // Multi-word decoded paths always carry sentence-level Trusted even when a slot is RecallOnly.
            source_role: LexiconLayerRole::Trusted,
            lexical_coverage: ime_lexicon::DecodedLexicalCoverage {
                covered_syllables: 7,
                total_syllables: 7,
            },
            terms: vec![head.into(), "命令行".into(), "版本".into()],
            term_pinyin: vec![
                "ben ji".into(),
                "ming ling hang".into(),
                "ban ben".into(),
            ],
        };

        let mk_decode = |generation: u64, doc_ctx: &str| {
            let c0 = mk_cand(grade_id, "本级");
            let c1 = mk_cand(host_id, "本机");
            let c2 = mk_cand(recall_only_sent_id, "笨鸡");
            let ledger = CandidateRecallLedger::from_decoder_candidates(
                raw,
                &[c0, c1, c2],
                full_bytes,
                CandidateCorrectionPath {
                    kind: "none".into(),
                    cost: 0,
                    count: 0,
                },
            );
            let candidates = vec![
                ObservedCandidate {
                    stable_id: grade_id,
                    text: "本级命令行版本".into(),
                    consumed_input_bytes: full_bytes,
                    before_nextword_rank: 1,
                    before_personalization_rank: 1,
                    shown_rank: 1,
                },
                ObservedCandidate {
                    stable_id: host_id,
                    text: "本机命令行版本".into(),
                    consumed_input_bytes: full_bytes,
                    before_nextword_rank: 2,
                    before_personalization_rank: 2,
                    shown_rank: 2,
                },
                ObservedCandidate {
                    stable_id: recall_only_sent_id,
                    text: "笨鸡命令行版本".into(),
                    consumed_input_bytes: full_bytes,
                    before_nextword_rank: 3,
                    before_personalization_rank: 3,
                    shown_rank: 3,
                },
            ];
            let trusted_subword_overrides =
                collect_trusted_subword_overrides(&lex, raw, &candidates, &ledger);
            ObservedDecode {
                composition_generation: generation,
                learning_epoch: 0,
                feedback_recorded: false,
                observation_recorded: false,
                primary_auto_rerank_paused: false,
                reranked_top1: String::new(),
                session_nonce: 77,
                context_id: 99,
                engine_generation: "test".into(),
                raw_pinyin: raw.to_owned(),
                converted_prefix: String::new(),
                left_context_chars: doc_ctx.chars().count(),
                document_context: doc_ctx.to_owned(),
                context_semantic_tokens: Vec::new(),
                context_source: String::new(),
                context_snapshot_chars: 0,
                context_immediate_chars: 0,
                context_recent_clause_chars: 0,
                context_model_suffix_chars: 0,
                context_character_backoff_chars: 0,
                context_topic_feature_count: 0,
                context_content_epoch_current: false,
                context_feature_schema: String::new(),
                context_normalized_clause_chars: 0,
                context_unit_count: 0,
                context_ascii_runs: 0,
                context_numeric_runs: 0,
                context_sentence_boundary_found: false,
                contextual_full_candidate_count: 0,
                decode_elapsed_us: 0,
                head_boundary_shadow_ranking: Vec::new(),
                head_boundary_promoted: false,
                resolution: "decoded".into(),
                correction: "none".into(),
                candidates,
                decoder_top1: "本级命令行版本".into(),
                before_nextword_top1: "本级命令行版本".into(),
                before_personalization_top1: "本级命令行版本".into(),
                shown_top1: "本级命令行版本".into(),
                composition_promoted: false,
                exact_context_promoted: false,
                nextword_promoted: false,
                personalization_changed_top1: false,
                surface_recency_promoted: false,
                recall_ledger: ledger,
                composed_sub_terms: Vec::new(),
                trusted_subword_overrides,
            }
        };

        // 0. RecallOnly subword slot (`笨鸡`) must NEVER be recorded into `CNIME|subword-choice|v1|`
        //    even though its multi-word sentence carries sentence-level `LexiconLayerRole::Trusted`.
        state.observe_decode(mk_decode(0, "测试"));
        let ro_outcome = state.record_candidate_selection(77, 99, 0, recall_only_sent_id);
        assert_eq!(ro_outcome, CandidateFeedbackOutcome::Updated);
        let bucket = current_learning_time_bucket();
        assert_eq!(
            state
                .snapshot()
                .subword_choice_count(sub_recall_only_id, bucket, false),
            0.0,
            "RecallOnly differing 2-char slot must NOT write CNIME|subword-choice|v1|"
        );

        // 1. Observe decode with left context and manually select rank #2 (`本机命令行版本`).
        state.observe_decode(mk_decode(1, "查看"));
        let outcome = state.record_candidate_selection(77, 99, 1, host_id);
        assert_eq!(outcome, CandidateFeedbackOutcome::Updated);

        let snap_after = state.snapshot();
        assert!(
            (snap_after.subword_choice_count(sub_host_id, bucket, false) - 1.0).abs() < 1e-4,
            "manual single-slot override must increment isolated CNIME|subword-choice|v1|"
        );
        // Must NOT pollute single-word `CNIME|choice|v1|`.
        assert_eq!(
            snap_after.candidate_choice_count(sub_host_id, false, bucket, false),
            0.0
        );
        assert_eq!(
            snap_after.candidate_choice_count(sub_host_id, true, bucket, false),
            0.0
        );

        // 2. SAFE-001 Fail-Closed: `sensitive_base_only == true` returns empty `UserData::default()`.
        let (sensitive_ud, sensitive_penalties) =
            state.decode_snapshot(77, 99, 2, raw, "查看", true);
        assert_eq!(
            sensitive_ud.subword_choice_count(sub_host_id, bucket, false),
            0.0,
            "SAFE-001 must return fail-closed empty UserData under sensitive_base_only"
        );
        assert!(sensitive_penalties.is_empty());

        // 3. Guardrail 3 (30s backspace retype atomic retract):
        //    First, `decode_snapshot` for the retyped generation returns pre-commit snapshot (0.0).
        let (retyped_ud, _) = state.decode_snapshot(77, 99, 2, raw, "查看", false);
        assert_eq!(
            retyped_ud.subword_choice_count(sub_host_id, bucket, false),
            0.0,
            "retype within 30s must rank against pre-commit snapshot"
        );
        //    Then observing the retype triggers `PersonalizationWrite::Retract` and rolls back
        //    `CNIME|subword-choice|v1|` in the backing store.
        state.observe_decode(mk_decode(2, "查看"));
        state.flush().expect("flush after retract");
        let snap_retracted = state.snapshot();
        assert_eq!(
            snap_retracted.subword_choice_count(sub_host_id, bucket, false),
            0.0,
            "30s retype retract must roll back CNIME|subword-choice|v1|"
        );
    }
}
