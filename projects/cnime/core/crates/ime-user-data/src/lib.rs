#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::Path;

use ime_context::{ContextFeaturesV2, semantic_token_suffixes};
use serde::{Deserialize, Serialize};

const MAGIC: &[u8; 8] = b"CNIMEUD1";
const VERSION: u32 = 3;
const MIN_READABLE_VERSION: u32 = 1;
const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_USER_TERMS: usize = 100_000;
pub const MAX_LEARNED_CANDIDATES: usize = 1_000_000;
pub const MAX_TERM_CHARS: usize = 32;
pub const MAX_PINYIN_BYTES: usize = 96;
pub const MAX_PINYIN_SYLLABLES: usize = 16;
pub const MAX_SOURCE_ID_BYTES: usize = 64;
pub const MAX_SELECTION_COUNT: u32 = 65_535;
pub const MAX_MANUAL_ADJUSTMENT: i16 = 100;
pub const MAX_CONTEXTUAL_ENTRIES: usize = 100_000;
pub const MAX_NEW_TERM_EVIDENCE: usize = 50_000;
const MAX_CONTEXT_CHARS: usize = 512;
const CONTEXTUAL_LEARNING_RATE: f32 = 0.25;
const CONTEXTUAL_MAX_ABS_WEIGHT: f32 = 1.5;
const CONTEXTUAL_HALF_LIFE_DAYS: f32 = 30.0;
const GLOBAL_CANDIDATE_HALF_LIFE_DAYS: f32 = 90.0;
const GLOBAL_CANDIDATE_MIN_SELECTIONS: u32 = 2;
const GLOBAL_CANDIDATE_MAX_BOOST: f32 = 0.75;
const CHOICE_HALF_LIFE_DAYS: f32 = 90.0;
const GLOBAL_DOMAIN_HALF_LIFE_DAYS: f32 = 180.0;
const GLOBAL_DOMAIN_LEARNING_RATE: f32 = 0.15;
const GLOBAL_DOMAIN_MAX_BOOST: f32 = 0.9;
const GLOBAL_DOMAIN_MIN_UPDATES: u32 = 3;
const CONTEXT_DOMAIN_MAX_BOOST: f32 = 0.6;
const CONTEXT_SURFACE_MAX_BOOST: f32 = 0.7;
const CONTEXT_SURFACE_WINDOW_CHARS: usize = 4;
const NEW_TERM_MIN_OBSERVATIONS: u16 = 3;
const NEW_TERM_MIN_DISTINCT_CONTEXTS: u32 = 2;
const NEW_TERM_MAX_CHARS: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TermOrigin {
    Explicit,
    Learned,
    Imported,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserTerm {
    pub entry_id: u64,
    pub text: String,
    pub pinyin: String,
    pub origin: TermOrigin,
    pub source_id: Option<String>,
    pub selection_count: u32,
    pub last_used_bucket: u32,
    pub manual_adjustment: i16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TermInput {
    pub text: String,
    pub pinyin: String,
}

impl TermInput {
    #[must_use]
    pub fn new(text: impl Into<String>, pinyin: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            pinyin: pinyin.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankedUserTerm {
    pub entry: UserTerm,
    pub score: f32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LearnedCandidate {
    stable_id: u64,
    selection_count: u32,
    last_used_bucket: u32,
    manual_adjustment: i16,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContextualEntry {
    key: u64,
    weight: f32,
    last_used_bucket: u32,
    updates: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewTermEvidence {
    key: u64,
    text: String,
    pinyin: String,
    observations: u16,
    context_mask: u64,
    last_used_bucket: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    schema_version: u32,
    learning_enabled: bool,
    terms: Vec<UserTerm>,
    learned_candidates: Vec<LearnedCandidate>,
    #[serde(default)]
    contextual_entries: Vec<ContextualEntry>,
    #[serde(default)]
    new_term_evidence: Vec<NewTermEvidence>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UserData {
    learning_enabled: bool,
    terms: BTreeMap<u64, UserTerm>,
    pinyin_index: BTreeMap<String, Vec<u64>>,
    learned_candidates: BTreeMap<u64, LearnedCandidate>,
    contextual_entries: BTreeMap<u64, ContextualEntry>,
    new_term_evidence: BTreeMap<u64, NewTermEvidence>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LearningOutcome {
    Updated,
    SuppressedPrivate,
    SuppressedDisabled,
    UnknownEntry,
}

impl Default for UserData {
    fn default() -> Self {
        Self {
            learning_enabled: true,
            terms: BTreeMap::new(),
            pinyin_index: BTreeMap::new(),
            learned_candidates: BTreeMap::new(),
            contextual_entries: BTreeMap::new(),
            new_term_evidence: BTreeMap::new(),
        }
    }
}

impl UserData {
    #[must_use]
    pub const fn learning_enabled(&self) -> bool {
        self.learning_enabled
    }

    pub fn set_learning_enabled(&mut self, enabled: bool) {
        self.learning_enabled = enabled;
    }

    /// A disabled-learning view still contains user-authored and imported words.
    /// Build this off the decode path; toggling learning never deletes stored data.
    #[must_use]
    pub fn manual_dictionary_snapshot(&self) -> Self {
        let mut view = Self {
            learning_enabled: false,
            terms: self
                .terms
                .iter()
                .filter(|(_, term)| term.origin != TermOrigin::Learned)
                .map(|(id, term)| (*id, term.clone()))
                .collect(),
            pinyin_index: BTreeMap::new(),
            learned_candidates: BTreeMap::new(),
            contextual_entries: BTreeMap::new(),
            new_term_evidence: BTreeMap::new(),
        };
        view.rebuild_pinyin_index();
        view
    }

    /// Restore only learning, preserving manual dictionary edits and the current switch.
    pub fn restore_learning_from(&mut self, checkpoint: &Self) {
        self.learned_candidates = checkpoint.learned_candidates.clone();
        self.contextual_entries = checkpoint.contextual_entries.clone();
        self.new_term_evidence = checkpoint.new_term_evidence.clone();
        self.terms
            .retain(|_, term| term.origin != TermOrigin::Learned);
        for (id, term) in &checkpoint.terms {
            if term.origin == TermOrigin::Learned
                && !self
                    .terms
                    .values()
                    .any(|current| current.text == term.text && current.pinyin == term.pinyin)
            {
                if self.terms.len() == MAX_USER_TERMS {
                    break;
                }
                self.terms.insert(*id, term.clone());
            }
        }
        self.rebuild_pinyin_index();
    }

    #[must_use]
    pub fn term_count(&self) -> usize {
        self.terms.len()
    }

    #[must_use]
    pub fn learned_candidate_count(&self) -> usize {
        self.learned_candidates.len()
    }

    #[must_use]
    pub fn contextual_entry_count(&self) -> usize {
        self.contextual_entries.len()
    }

    #[must_use]
    pub fn new_term_evidence_count(&self) -> usize {
        self.new_term_evidence.len()
    }

    pub fn add_explicit(&mut self, input: TermInput) -> io::Result<u64> {
        let (text, pinyin) = validate_term_input(input)?;
        let entry_id = stable_entry_id("explicit", "", &text, &pinyin);
        self.insert_term(UserTerm {
            entry_id,
            text,
            pinyin,
            origin: TermOrigin::Explicit,
            source_id: None,
            selection_count: 0,
            last_used_bucket: 0,
            manual_adjustment: 0,
        })?;
        Ok(entry_id)
    }

    pub fn replace_import_source(
        &mut self,
        source_id: &str,
        inputs: Vec<TermInput>,
    ) -> io::Result<usize> {
        validate_source_id(source_id)?;
        if inputs.len() > MAX_USER_TERMS {
            return Err(input_error("import exceeds term count limit"));
        }
        let mut incoming = Vec::with_capacity(inputs.len());
        let mut ids = BTreeSet::new();
        for input in inputs {
            let (text, pinyin) = validate_term_input(input)?;
            let entry_id = stable_entry_id("imported", source_id, &text, &pinyin);
            if !ids.insert(entry_id) {
                continue;
            }
            incoming.push(UserTerm {
                entry_id,
                text,
                pinyin,
                origin: TermOrigin::Imported,
                source_id: Some(source_id.to_owned()),
                selection_count: 0,
                last_used_bucket: 0,
                manual_adjustment: 0,
            });
        }
        let retained = self
            .terms
            .values()
            .filter(|entry| entry.source_id.as_deref() != Some(source_id))
            .count();
        if retained + incoming.len() > MAX_USER_TERMS {
            return Err(input_error("user term store exceeds limit"));
        }
        self.revoke_source(source_id);
        for entry in incoming {
            self.insert_term(entry)?;
        }
        Ok(ids.len())
    }

    pub fn revoke_source(&mut self, source_id: &str) -> usize {
        let before = self.terms.len();
        self.terms
            .retain(|_, entry| entry.source_id.as_deref() != Some(source_id));
        self.rebuild_pinyin_index();
        before - self.terms.len()
    }

    pub fn remove_term(&mut self, entry_id: u64) -> bool {
        let removed = self.terms.remove(&entry_id).is_some();
        if removed {
            self.rebuild_pinyin_index();
        }
        removed
    }

    pub fn adjust_term(&mut self, entry_id: u64, adjustment: i16) -> io::Result<()> {
        if adjustment.unsigned_abs() > MAX_MANUAL_ADJUSTMENT as u16 {
            return Err(input_error("manual adjustment exceeds limit"));
        }
        let entry = self
            .terms
            .get_mut(&entry_id)
            .ok_or_else(|| input_error("unknown user term"))?;
        entry.manual_adjustment = adjustment;
        Ok(())
    }

    pub fn adjust_candidate(&mut self, stable_id: u64, adjustment: i16) -> io::Result<()> {
        if stable_id == 0 || adjustment.unsigned_abs() > MAX_MANUAL_ADJUSTMENT as u16 {
            return Err(input_error("invalid stable ID or adjustment"));
        }
        let entry = self
            .learned_candidates
            .entry(stable_id)
            .or_insert(LearnedCandidate {
                stable_id,
                selection_count: 0,
                last_used_bucket: 0,
                manual_adjustment: 0,
            });
        entry.manual_adjustment = adjustment;
        self.prune_learned();
        Ok(())
    }

    pub fn record_term_selection(
        &mut self,
        entry_id: u64,
        time_bucket: u32,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        let Some(entry) = self.terms.get_mut(&entry_id) else {
            return LearningOutcome::UnknownEntry;
        };
        entry.selection_count = entry
            .selection_count
            .saturating_add(1)
            .min(MAX_SELECTION_COUNT);
        entry.last_used_bucket = time_bucket;
        LearningOutcome::Updated
    }

    pub fn record_candidate_selection(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        if stable_id == 0 {
            return LearningOutcome::UnknownEntry;
        }
        let entry = self
            .learned_candidates
            .entry(stable_id)
            .or_insert(LearnedCandidate {
                stable_id,
                selection_count: 0,
                last_used_bucket: time_bucket,
                manual_adjustment: 0,
            });
        entry.selection_count = entry
            .selection_count
            .saturating_add(1)
            .min(MAX_SELECTION_COUNT);
        entry.last_used_bucket = time_bucket;
        self.prune_learned();
        LearningOutcome::Updated
    }

    #[must_use]
    pub fn candidate_boost(&self, stable_id: u64, private: bool) -> f32 {
        if private || !self.learning_enabled {
            return 0.0;
        }
        self.learned_candidates
            .get(&stable_id)
            .map_or(0.0, learned_score)
    }

    #[must_use]
    pub fn candidate_boost_at(&self, stable_id: u64, current_bucket: u32, private: bool) -> f32 {
        if private || !self.learning_enabled {
            return 0.0;
        }
        self.learned_candidates
            .get(&stable_id)
            .map_or(0.0, |entry| {
                let elapsed = current_bucket.saturating_sub(entry.last_used_bucket) as f32;
                learned_selection_score(entry.selection_count)
                    * 2.0_f32.powf(-elapsed / GLOBAL_CANDIDATE_HALF_LIFE_DAYS)
                    + f32::from(entry.manual_adjustment) / 10.0
            })
    }

    /// Counts one committed choice among competing candidates, apart for compositions with
    /// text before the cursor and without (fields that expose none). The counters are keyed
    /// contextual entries, so a store written here stays readable by versions without them.
    pub fn record_candidate_choice(
        &mut self,
        stable_id: u64,
        with_context: bool,
        current_bucket: u32,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        if stable_id == 0 {
            return LearningOutcome::UnknownEntry;
        }
        let key = choice_key(stable_id, with_context);
        let entry = self
            .contextual_entries
            .entry(key)
            .or_insert(ContextualEntry {
                key,
                weight: 0.0,
                last_used_bucket: current_bucket,
                updates: 0,
            });
        entry.updates = entry.updates.saturating_add(1).min(MAX_SELECTION_COUNT);
        entry.last_used_bucket = current_bucket;
        self.prune_contextual();
        LearningOutcome::Updated
    }

    /// The decayed number of committed choices of a candidate in one context class.
    #[must_use]
    pub fn candidate_choice_count(
        &self,
        stable_id: u64,
        with_context: bool,
        current_bucket: u32,
        private: bool,
    ) -> f32 {
        if private || !self.learning_enabled {
            return 0.0;
        }
        self.contextual_entries
            .get(&choice_key(stable_id, with_context))
            .map_or(0.0, |entry| {
                let elapsed = current_bucket.saturating_sub(entry.last_used_bucket) as f32;
                entry.updates as f32 * 2.0_f32.powf(-elapsed / CHOICE_HALF_LIFE_DAYS)
            })
    }

    #[must_use]
    pub fn contextual_candidate_boost(
        &self,
        current_bucket: u32,
        context: &str,
        raw_pinyin: &str,
        candidate_text: &str,
        private: bool,
    ) -> f32 {
        self.contextual_candidate_boost_with_tokens(
            current_bucket,
            context,
            &[],
            raw_pinyin,
            candidate_text,
            private,
        )
    }

    #[must_use]
    pub fn contextual_candidate_boost_with_tokens(
        &self,
        current_bucket: u32,
        context: &str,
        semantic_tokens: &[String],
        raw_pinyin: &str,
        candidate_text: &str,
        private: bool,
    ) -> f32 {
        let Some(compact_pinyin) = compact_contextual_pinyin(raw_pinyin) else {
            return 0.0;
        };
        if private
            || !self.learning_enabled
            || !valid_contextual_input(context, &compact_pinyin, candidate_text)
        {
            return 0.0;
        }
        contextual_feature_keys_v1(context, &compact_pinyin, candidate_text)
            .into_iter()
            .chain(contextual_feature_keys_v2(
                context,
                semantic_tokens,
                &compact_pinyin,
                candidate_text,
            ))
            .into_iter()
            .filter_map(|key| self.contextual_entries.get(&key))
            .map(|entry| contextual_effective_weight(entry, current_bucket))
            .sum::<f32>()
            .clamp(-CONTEXTUAL_MAX_ABS_WEIGHT, CONTEXTUAL_MAX_ABS_WEIGHT)
    }

    pub fn record_contextual_correction(
        &mut self,
        current_bucket: u32,
        context: &str,
        raw_pinyin: &str,
        selected_text: &str,
        rejected_top_text: &str,
        private: bool,
    ) -> LearningOutcome {
        self.record_contextual_correction_with_tokens(
            current_bucket,
            context,
            &[],
            raw_pinyin,
            selected_text,
            rejected_top_text,
            private,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_contextual_correction_with_tokens(
        &mut self,
        current_bucket: u32,
        context: &str,
        semantic_tokens: &[String],
        raw_pinyin: &str,
        selected_text: &str,
        rejected_top_text: &str,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        let Some(compact_pinyin) = compact_contextual_pinyin(raw_pinyin) else {
            return LearningOutcome::UnknownEntry;
        };
        if context.is_empty()
            || selected_text == rejected_top_text
            || !valid_contextual_input(context, &compact_pinyin, selected_text)
            || !valid_contextual_input(context, &compact_pinyin, rejected_top_text)
        {
            return LearningOutcome::UnknownEntry;
        }
        for key in
            contextual_feature_keys_v2(context, semantic_tokens, &compact_pinyin, selected_text)
        {
            self.update_contextual_key(key, current_bucket, CONTEXTUAL_LEARNING_RATE);
        }
        for key in
            contextual_feature_keys_v2(context, semantic_tokens, &compact_pinyin, rejected_top_text)
        {
            self.update_contextual_key(key, current_bucket, -CONTEXTUAL_LEARNING_RATE);
        }
        self.prune_contextual();
        LearningOutcome::Updated
    }

    /// Learn a small, global and decayed domain preference from an explicitly committed
    /// candidate. Only aggregate domain weights are persisted; the selected text is not stored.
    pub fn record_global_domain_selection(
        &mut self,
        current_bucket: u32,
        selected_text: &str,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        let features = text_domain_features(selected_text);
        if features.is_empty() {
            return LearningOutcome::UnknownEntry;
        }
        for (domain, signal) in features {
            self.update_global_domain_key(
                global_domain_key(domain),
                current_bucket,
                GLOBAL_DOMAIN_LEARNING_RATE * signal,
            );
        }
        self.prune_contextual();
        LearningOutcome::Updated
    }

    /// Return a bounded global domain prior for an existing candidate. It cannot create recall
    /// and callers must not use it to bypass candidate-quality tiers.
    #[must_use]
    pub fn global_domain_candidate_boost(
        &self,
        current_bucket: u32,
        candidate_text: &str,
        private: bool,
    ) -> f32 {
        if private || !self.learning_enabled {
            return 0.0;
        }
        text_domain_features(candidate_text)
            .into_iter()
            .filter_map(|(domain, signal)| {
                self.contextual_entries
                    .get(&global_domain_key(domain))
                    .filter(|entry| entry.updates >= GLOBAL_DOMAIN_MIN_UPDATES)
                    .map(|entry| global_domain_effective_weight(entry, current_bucket) * signal)
            })
            .sum::<f32>()
            .clamp(0.0, GLOBAL_DOMAIN_MAX_BOOST)
    }

    /// Return an ephemeral domain-alignment prior from the current visible document context.
    /// Unlike the global profile this stores nothing and needs no repeated-history threshold.
    #[must_use]
    pub fn context_domain_candidate_boost(
        &self,
        context: &str,
        candidate_text: &str,
        private: bool,
    ) -> f32 {
        if private {
            return 0.0;
        }
        let context_features = domain_features(context, MAX_CONTEXT_CHARS);
        let candidate_features = text_domain_features(candidate_text);
        context_features
            .iter()
            .flat_map(|(context_domain, context_signal)| {
                candidate_features
                    .iter()
                    .filter(move |(candidate_domain, _)| candidate_domain == context_domain)
                    .map(move |(_, candidate_signal)| context_signal * candidate_signal)
            })
            .sum::<f32>()
            .clamp(0.0, CONTEXT_DOMAIN_MAX_BOOST)
    }

    /// Return an ephemeral lexical-continuity prior when a multi-character candidate starts with
    /// a meaningful Han character repeated in the immediate left context. This captures local
    /// constructions such as a noun followed by a choice using the same lexical head, without
    /// persisting document text or naming any product-specific term.
    #[must_use]
    pub fn context_surface_candidate_boost(
        &self,
        context: &str,
        candidate_text: &str,
        private: bool,
    ) -> f32 {
        if private || candidate_text.chars().count() < 2 {
            return 0.0;
        }
        let Some(anchor) = candidate_text.chars().next().filter(|character| {
            is_cjk(*character) && !is_low_information_context_anchor(*character)
        }) else {
            return 0.0;
        };
        context
            .chars()
            .rev()
            .filter(|character| is_cjk(*character))
            .take(CONTEXT_SURFACE_WINDOW_CHARS)
            .any(|character| character == anchor)
            .then_some(CONTEXT_SURFACE_MAX_BOOST)
            .unwrap_or(0.0)
    }

    pub fn record_new_term_evidence(
        &mut self,
        current_bucket: u32,
        context: &str,
        text: &str,
        pinyin: &str,
        is_composed_path: bool,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        let characters = text.chars().count();
        let Ok(pinyin) = normalize_pinyin(pinyin) else {
            return LearningOutcome::UnknownEntry;
        };
        let syllables = pinyin.split_ascii_whitespace().count();
        if !is_composed_path
            || context.is_empty()
            || !(2..=NEW_TERM_MAX_CHARS).contains(&characters)
            || !(2..=NEW_TERM_MAX_CHARS).contains(&syllables)
            || !text.chars().all(is_cjk)
        {
            return LearningOutcome::UnknownEntry;
        }
        if let Some(existing_id) = self
            .terms
            .values()
            .find(|entry| entry.text == text && entry.pinyin == pinyin)
            .map(|entry| entry.entry_id)
        {
            return self.record_term_selection(existing_id, current_bucket, private);
        }

        let key = stable_entry_id("learned", "", text, &pinyin);
        let context_bit = 1_u64 << (fnv1a(context.as_bytes()) % 64);
        let ready = {
            let evidence = self
                .new_term_evidence
                .entry(key)
                .or_insert(NewTermEvidence {
                    key,
                    text: text.to_owned(),
                    pinyin: pinyin.clone(),
                    observations: 0,
                    context_mask: 0,
                    last_used_bucket: current_bucket,
                });
            if evidence.text != text || evidence.pinyin != pinyin {
                return LearningOutcome::UnknownEntry;
            }
            evidence.observations = evidence.observations.saturating_add(1);
            evidence.context_mask |= context_bit;
            evidence.last_used_bucket = current_bucket;
            evidence.observations >= NEW_TERM_MIN_OBSERVATIONS
                && evidence.context_mask.count_ones() >= NEW_TERM_MIN_DISTINCT_CONTEXTS
        };
        self.prune_new_term_evidence();
        if ready && self.terms.len() < MAX_USER_TERMS {
            let evidence = self
                .new_term_evidence
                .get(&key)
                .expect("new-term evidence survives bounded pruning")
                .clone();
            let _ = self.insert_term(UserTerm {
                entry_id: key,
                text: evidence.text,
                pinyin: evidence.pinyin,
                origin: TermOrigin::Learned,
                source_id: None,
                selection_count: u32::from(evidence.observations),
                last_used_bucket: current_bucket,
                manual_adjustment: 0,
            });
        }
        LearningOutcome::Updated
    }

    /// Learns a word the user built by selecting its parts one after another in one composition
    /// (割 then 引 for geyin). That effort is explicit evidence, so the word is learned on first
    /// use, unlike decoder paths that need repeated observations (`record_new_term_evidence`).
    /// It is an ordinary learned term: clearing learning removes it and disabling learning hides it.
    pub fn record_composed_term(
        &mut self,
        current_bucket: u32,
        text: &str,
        pinyin: &str,
        private: bool,
    ) -> LearningOutcome {
        if private {
            return LearningOutcome::SuppressedPrivate;
        }
        if !self.learning_enabled {
            return LearningOutcome::SuppressedDisabled;
        }
        let Ok(pinyin) = normalize_pinyin(pinyin) else {
            return LearningOutcome::UnknownEntry;
        };
        let characters = text.chars().count();
        if !(2..=NEW_TERM_MAX_CHARS).contains(&characters)
            || pinyin.split_ascii_whitespace().count() != characters
            || !text.chars().all(is_cjk)
        {
            return LearningOutcome::UnknownEntry;
        }
        if let Some(existing_id) = self
            .terms
            .values()
            .find(|entry| entry.text == text && entry.pinyin == pinyin)
            .map(|entry| entry.entry_id)
        {
            return self.record_term_selection(existing_id, current_bucket, private);
        }
        let key = stable_entry_id("learned", "", text, &pinyin);
        let term = UserTerm {
            entry_id: key,
            text: text.to_owned(),
            pinyin,
            origin: TermOrigin::Learned,
            source_id: None,
            selection_count: 1,
            last_used_bucket: current_bucket,
            manual_adjustment: 0,
        };
        if self.insert_term(term).is_err() {
            return LearningOutcome::UnknownEntry;
        }
        self.new_term_evidence.remove(&key);
        LearningOutcome::Updated
    }

    pub fn query(
        &self,
        pinyin: &str,
        top_k: usize,
        private: bool,
    ) -> io::Result<Vec<RankedUserTerm>> {
        let pinyin = normalize_pinyin(pinyin)?;
        if !(1..=64).contains(&top_k) {
            return Err(input_error("top-k must be between 1 and 64"));
        }
        let mut results = self
            .pinyin_index
            .get(&pinyin)
            .into_iter()
            .flatten()
            .filter_map(|id| self.terms.get(id))
            .map(|entry| {
                let learned = if private || !self.learning_enabled {
                    0.0
                } else {
                    (entry.selection_count as f32).ln_1p()
                };
                RankedUserTerm {
                    entry: entry.clone(),
                    score: 100.0 + f32::from(entry.manual_adjustment) + learned,
                }
            })
            .collect::<Vec<_>>();
        results.sort_by(|left, right| {
            right
                .score
                .total_cmp(&left.score)
                .then_with(|| {
                    origin_priority(left.entry.origin).cmp(&origin_priority(right.entry.origin))
                })
                .then_with(|| left.entry.text.cmp(&right.entry.text))
                .then_with(|| left.entry.entry_id.cmp(&right.entry.entry_id))
        });
        results.truncate(top_k);
        Ok(results)
    }

    pub fn clear_learned(&mut self) {
        self.learned_candidates.clear();
        self.contextual_entries.clear();
        self.new_term_evidence.clear();
        self.terms
            .retain(|_, entry| entry.origin != TermOrigin::Learned);
        for entry in self.terms.values_mut() {
            entry.selection_count = 0;
            entry.last_used_bucket = 0;
        }
        self.rebuild_pinyin_index();
    }

    pub fn clear_all(&mut self) {
        self.terms.clear();
        self.pinyin_index.clear();
        self.learned_candidates.clear();
        self.contextual_entries.clear();
        self.new_term_evidence.clear();
    }

    pub fn encode_snapshot(&self) -> io::Result<Vec<u8>> {
        let snapshot = Snapshot {
            schema_version: VERSION,
            learning_enabled: self.learning_enabled,
            terms: self.terms.values().cloned().collect(),
            learned_candidates: self.learned_candidates.values().cloned().collect(),
            contextual_entries: self.contextual_entries.values().cloned().collect(),
            new_term_evidence: self.new_term_evidence.values().cloned().collect(),
        };
        let payload = serde_json::to_vec(&snapshot).map_err(invalid)?;
        if payload.len() > MAX_SNAPSHOT_BYTES {
            return Err(invalid("user data snapshot exceeds size limit"));
        }
        let mut output = Vec::with_capacity(16 + payload.len());
        output.extend_from_slice(MAGIC);
        output.extend_from_slice(&VERSION.to_le_bytes());
        output.extend_from_slice(&crc32(&payload).to_le_bytes());
        output.extend_from_slice(&payload);
        Ok(output)
    }

    pub fn decode_snapshot(data: &[u8]) -> io::Result<Self> {
        if data.len() < 16 || data.len() > 16 + MAX_SNAPSHOT_BYTES || &data[..8] != MAGIC {
            return Err(invalid("invalid user data snapshot header"));
        }
        let version = u32::from_le_bytes(data[8..12].try_into().unwrap());
        if !(MIN_READABLE_VERSION..=VERSION).contains(&version) {
            return Err(invalid("unsupported user data snapshot version"));
        }
        let payload = &data[16..];
        if crc32(payload) != u32::from_le_bytes(data[12..16].try_into().unwrap()) {
            return Err(invalid("user data snapshot checksum mismatch"));
        }
        let snapshot: Snapshot = serde_json::from_slice(payload).map_err(invalid)?;
        if snapshot.schema_version != version
            || snapshot.terms.len() > MAX_USER_TERMS
            || snapshot.learned_candidates.len() > MAX_LEARNED_CANDIDATES
            || snapshot.contextual_entries.len() > MAX_CONTEXTUAL_ENTRIES
            || snapshot.new_term_evidence.len() > MAX_NEW_TERM_EVIDENCE
        {
            return Err(invalid("user data snapshot exceeds schema limits"));
        }
        let mut value = Self {
            learning_enabled: snapshot.learning_enabled,
            terms: BTreeMap::new(),
            pinyin_index: BTreeMap::new(),
            learned_candidates: BTreeMap::new(),
            contextual_entries: BTreeMap::new(),
            new_term_evidence: BTreeMap::new(),
        };
        for entry in snapshot.terms {
            validate_stored_term(&entry)?;
            value.insert_term(entry)?;
        }
        for entry in snapshot.learned_candidates {
            if entry.stable_id == 0
                || entry.selection_count > MAX_SELECTION_COUNT
                || entry.manual_adjustment.unsigned_abs() > MAX_MANUAL_ADJUSTMENT as u16
                || value
                    .learned_candidates
                    .insert(entry.stable_id, entry)
                    .is_some()
            {
                return Err(invalid("invalid learned candidate entry"));
            }
        }
        for entry in snapshot.contextual_entries {
            if entry.key == 0
                || !entry.weight.is_finite()
                || entry.weight.abs() > CONTEXTUAL_MAX_ABS_WEIGHT
                || value.contextual_entries.insert(entry.key, entry).is_some()
            {
                return Err(invalid("invalid contextual personalization entry"));
            }
        }
        for entry in snapshot.new_term_evidence {
            validate_new_term_evidence(&entry)?;
            if value.new_term_evidence.insert(entry.key, entry).is_some() {
                return Err(invalid("duplicate new-term evidence entry"));
            }
        }
        Ok(value)
    }

    pub fn write_snapshot(&self, path: &Path) -> io::Result<()> {
        let bytes = self.encode_snapshot()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, bytes)
    }

    pub fn read_snapshot(path: &Path) -> io::Result<Self> {
        Self::decode_snapshot(&fs::read(path)?)
    }

    fn insert_term(&mut self, entry: UserTerm) -> io::Result<()> {
        if self.terms.len() >= MAX_USER_TERMS && !self.terms.contains_key(&entry.entry_id) {
            return Err(input_error("user term store exceeds limit"));
        }
        if self
            .pinyin_index
            .get(&entry.pinyin)
            .into_iter()
            .flatten()
            .filter_map(|id| self.terms.get(id))
            .any(|current| {
                current.entry_id != entry.entry_id
                    && current.text == entry.text
                    && current.pinyin == entry.pinyin
                    && current.source_id == entry.source_id
            })
        {
            return Err(input_error("duplicate user term"));
        }
        if let Some(previous) = self.terms.get(&entry.entry_id) {
            if previous.text != entry.text
                || previous.pinyin != entry.pinyin
                || previous.source_id != entry.source_id
                || previous.origin != entry.origin
            {
                return Err(invalid("stable user term ID collision"));
            }
            return Ok(());
        }
        let bucket = self.pinyin_index.entry(entry.pinyin.clone()).or_default();
        if let Err(position) = bucket.binary_search(&entry.entry_id) {
            bucket.insert(position, entry.entry_id);
        }
        self.terms.insert(entry.entry_id, entry);
        Ok(())
    }

    fn rebuild_pinyin_index(&mut self) {
        self.pinyin_index.clear();
        for (&id, term) in &self.terms {
            self.pinyin_index
                .entry(term.pinyin.clone())
                .or_default()
                .push(id);
        }
    }

    fn prune_learned(&mut self) {
        while self.learned_candidates.len() > MAX_LEARNED_CANDIDATES {
            let Some(id) = self
                .learned_candidates
                .values()
                .min_by_key(|entry| {
                    (
                        entry.last_used_bucket,
                        entry.selection_count,
                        entry.stable_id,
                    )
                })
                .map(|entry| entry.stable_id)
            else {
                break;
            };
            self.learned_candidates.remove(&id);
        }
    }

    fn update_contextual_key(&mut self, key: u64, current_bucket: u32, delta: f32) {
        let entry = self
            .contextual_entries
            .entry(key)
            .or_insert(ContextualEntry {
                key,
                weight: 0.0,
                last_used_bucket: current_bucket,
                updates: 0,
            });
        entry.weight = contextual_effective_weight(entry, current_bucket);
        entry.weight =
            (entry.weight + delta).clamp(-CONTEXTUAL_MAX_ABS_WEIGHT, CONTEXTUAL_MAX_ABS_WEIGHT);
        entry.last_used_bucket = current_bucket;
        entry.updates = entry.updates.saturating_add(1);
    }

    fn update_global_domain_key(&mut self, key: u64, current_bucket: u32, delta: f32) {
        let entry = self
            .contextual_entries
            .entry(key)
            .or_insert(ContextualEntry {
                key,
                weight: 0.0,
                last_used_bucket: current_bucket,
                updates: 0,
            });
        entry.weight = global_domain_effective_weight(entry, current_bucket);
        entry.weight = (entry.weight + delta).clamp(0.0, GLOBAL_DOMAIN_MAX_BOOST);
        entry.last_used_bucket = current_bucket;
        entry.updates = entry.updates.saturating_add(1);
    }

    fn prune_contextual(&mut self) {
        let importance = |entry: &ContextualEntry| -> f32 {
            let weight = entry.weight.abs();
            if weight > 0.0 {
                weight
            } else {
                (entry.updates as f32).ln_1p()
            }
        };
        while self.contextual_entries.len() > MAX_CONTEXTUAL_ENTRIES {
            let Some(key) = self
                .contextual_entries
                .values()
                .min_by(|left, right| {
                    left.last_used_bucket
                        .cmp(&right.last_used_bucket)
                        .then_with(|| importance(left).total_cmp(&importance(right)))
                        .then_with(|| left.key.cmp(&right.key))
                })
                .map(|entry| entry.key)
            else {
                break;
            };
            self.contextual_entries.remove(&key);
        }
    }

    fn prune_new_term_evidence(&mut self) {
        while self.new_term_evidence.len() > MAX_NEW_TERM_EVIDENCE {
            let Some(key) = self
                .new_term_evidence
                .values()
                .min_by_key(|entry| (entry.last_used_bucket, entry.observations, entry.key))
                .map(|entry| entry.key)
            else {
                break;
            };
            self.new_term_evidence.remove(&key);
        }
    }
}

fn validate_term_input(input: TermInput) -> io::Result<(String, String)> {
    let text = input.text.trim().to_owned();
    if text.is_empty()
        || text.chars().count() > MAX_TERM_CHARS
        || text.chars().any(char::is_control)
    {
        return Err(input_error(
            "user term text is empty, too long, or contains controls",
        ));
    }
    Ok((text, normalize_pinyin(&input.pinyin)?))
}

fn validate_stored_term(entry: &UserTerm) -> io::Result<()> {
    let (text, pinyin) = validate_term_input(TermInput::new(&entry.text, &entry.pinyin))?;
    if text != entry.text
        || pinyin != entry.pinyin
        || entry.entry_id == 0
        || entry.selection_count > MAX_SELECTION_COUNT
        || entry.manual_adjustment.unsigned_abs() > MAX_MANUAL_ADJUSTMENT as u16
    {
        return Err(invalid("invalid stored user term"));
    }
    match entry.origin {
        TermOrigin::Explicit | TermOrigin::Learned if entry.source_id.is_some() => {
            return Err(invalid("explicit term cannot have an import source"));
        }
        TermOrigin::Imported => {
            validate_source_id(
                entry
                    .source_id
                    .as_deref()
                    .ok_or_else(|| invalid("imported term has no source"))?,
            )?;
        }
        TermOrigin::Explicit | TermOrigin::Learned => {}
    }
    let source = entry.source_id.as_deref().unwrap_or("");
    let kind = match entry.origin {
        TermOrigin::Explicit => "explicit",
        TermOrigin::Learned => "learned",
        TermOrigin::Imported => "imported",
    };
    if stable_entry_id(kind, source, &entry.text, &entry.pinyin) != entry.entry_id {
        return Err(invalid("stored user term stable ID mismatch"));
    }
    Ok(())
}

fn validate_new_term_evidence(entry: &NewTermEvidence) -> io::Result<()> {
    let pinyin = normalize_pinyin(&entry.pinyin)?;
    if entry.key == 0
        || entry.text.chars().count() < 2
        || entry.text.chars().count() > NEW_TERM_MAX_CHARS
        || !entry.text.chars().all(is_cjk)
        || pinyin != entry.pinyin
        || !(2..=NEW_TERM_MAX_CHARS).contains(&pinyin.split_ascii_whitespace().count())
        || stable_entry_id("learned", "", &entry.text, &entry.pinyin) != entry.key
    {
        return Err(invalid("invalid new-term evidence entry"));
    }
    Ok(())
}

fn is_cjk(character: char) -> bool {
    matches!(character as u32, 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF)
}

fn is_low_information_context_anchor(character: char) -> bool {
    matches!(
        character,
        '一' | '不'
            | '了'
            | '的'
            | '地'
            | '得'
            | '是'
            | '在'
            | '有'
            | '和'
            | '与'
            | '或'
            | '这'
            | '那'
            | '我'
            | '你'
            | '他'
            | '她'
            | '它'
            | '为'
            | '就'
            | '都'
            | '也'
    )
}

fn normalize_pinyin(value: &str) -> io::Result<String> {
    if value.len() > MAX_PINYIN_BYTES {
        return Err(input_error("pinyin exceeds byte limit"));
    }
    let syllables = value
        .split_ascii_whitespace()
        .map(str::to_ascii_lowercase)
        .collect::<Vec<_>>();
    if syllables.is_empty()
        || syllables.len() > MAX_PINYIN_SYLLABLES
        || syllables.iter().any(|syllable| {
            syllable.is_empty() || !syllable.bytes().all(|byte| byte.is_ascii_lowercase())
        })
    {
        return Err(input_error(
            "pinyin must contain bounded lowercase ASCII syllables",
        ));
    }
    Ok(syllables.join(" "))
}

fn validate_source_id(value: &str) -> io::Result<()> {
    if value.is_empty()
        || value.len() > MAX_SOURCE_ID_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/'))
    {
        return Err(input_error("invalid import source ID"));
    }
    Ok(())
}

fn learned_score(entry: &LearnedCandidate) -> f32 {
    learned_selection_score(entry.selection_count) + f32::from(entry.manual_adjustment) / 10.0
}

fn learned_selection_score(selection_count: u32) -> f32 {
    (selection_count >= GLOBAL_CANDIDATE_MIN_SELECTIONS)
        .then(|| (selection_count - GLOBAL_CANDIDATE_MIN_SELECTIONS + 1) as f32)
        .map_or(0.0, f32::ln_1p)
        .min(GLOBAL_CANDIDATE_MAX_BOOST)
}

fn contextual_effective_weight(entry: &ContextualEntry, current_bucket: u32) -> f32 {
    let elapsed = current_bucket.saturating_sub(entry.last_used_bucket) as f32;
    entry.weight * 2.0_f32.powf(-elapsed / CONTEXTUAL_HALF_LIFE_DAYS)
}

fn global_domain_effective_weight(entry: &ContextualEntry, current_bucket: u32) -> f32 {
    let elapsed = current_bucket.saturating_sub(entry.last_used_bucket) as f32;
    entry.weight * 2.0_f32.powf(-elapsed / GLOBAL_DOMAIN_HALF_LIFE_DAYS)
}

const DOMAIN_SEEDS: &[(&str, &[&str])] = &[
    (
        "software",
        &[
            "代码",
            "程序",
            "编程",
            "开发",
            "软件",
            "接口",
            "函数",
            "变量",
            "线程",
            "进程",
            "分支",
            "提交",
            "合并",
            "编译",
            "构建",
            "部署",
            "数据库",
            "缓存",
            "请求",
            "响应",
            "模块",
            "对象",
            "字段",
            "参数",
            "异常",
            "日志",
            "测试",
            "脚本",
            "仓库",
            "依赖",
            "版本",
            "算法",
            "模型",
            "系统",
        ],
    ),
    (
        "office",
        &[
            "会议", "汇报", "文档", "表格", "审批", "合同", "计划", "进度", "预算", "客户", "邮件",
            "报表", "发票", "排期", "纪要",
        ],
    ),
    (
        "finance",
        &[
            "银行", "账户", "交易", "金额", "利率", "贷款", "基金", "股票", "债券", "财务", "充值",
            "结算",
        ],
    ),
    (
        "medical",
        &[
            "患者", "医院", "医生", "治疗", "诊断", "药物", "手术", "症状", "检查", "处方", "病历",
        ],
    ),
    (
        "literature",
        &[
            "小说", "诗歌", "章节", "人物", "故事", "江湖", "剑客", "姑娘", "公子", "朝廷", "门派",
        ],
    ),
    (
        "gaming",
        &[
            "游戏", "玩家", "关卡", "角色", "技能", "装备", "副本", "公会", "战队", "赛季", "掉落",
        ],
    ),
];

fn text_domain_features(text: &str) -> Vec<(&'static str, f32)> {
    domain_features(text, MAX_TERM_CHARS)
}

fn domain_features(text: &str, maximum_characters: usize) -> Vec<(&'static str, f32)> {
    if text.is_empty()
        || text.chars().count() > maximum_characters
        || text.chars().any(char::is_control)
    {
        return Vec::new();
    }
    DOMAIN_SEEDS
        .iter()
        .filter_map(|(domain, seeds)| {
            let matches = seeds.iter().filter(|seed| text.contains(**seed)).count();
            (matches > 0).then_some((*domain, (matches as f32 * 0.5).clamp(0.5, 1.0)))
        })
        .collect()
}

fn global_domain_key(domain: &str) -> u64 {
    let mut bytes = b"CNIME|global-domain|v1|".to_vec();
    bytes.extend_from_slice(domain.as_bytes());
    fnv1a(&bytes)
}

fn choice_key(stable_id: u64, with_context: bool) -> u64 {
    let mut bytes = b"CNIME|choice|v1|".to_vec();
    bytes.push(u8::from(with_context));
    bytes.extend_from_slice(&stable_id.to_le_bytes());
    fnv1a(&bytes)
}

fn compact_contextual_pinyin(raw_pinyin: &str) -> Option<std::borrow::Cow<'_, str>> {
    if raw_pinyin.is_empty() || raw_pinyin.len() > MAX_PINYIN_BYTES {
        return None;
    }
    if raw_pinyin.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return Some(std::borrow::Cow::Borrowed(raw_pinyin));
    }
    let bytes = raw_pinyin.as_bytes();
    if matches!(bytes.first(), Some(b'\'' | b'-')) {
        return None;
    }
    let mut letters = String::with_capacity(raw_pinyin.len());
    let mut prev_sep = false;
    for &byte in bytes {
        if byte.is_ascii_lowercase() {
            letters.push(byte as char);
            prev_sep = false;
        } else if matches!(byte, b'\'' | b'-') && !prev_sep {
            prev_sep = true;
        } else {
            return None;
        }
    }
    (!letters.is_empty()).then_some(std::borrow::Cow::Owned(letters))
}

fn valid_contextual_input(context: &str, raw_pinyin: &str, candidate_text: &str) -> bool {
    context.chars().count() <= MAX_CONTEXT_CHARS
        && !raw_pinyin.is_empty()
        && raw_pinyin.len() <= MAX_PINYIN_BYTES
        && raw_pinyin.bytes().all(|byte| byte.is_ascii_lowercase())
        && !candidate_text.is_empty()
        && candidate_text.chars().count() <= MAX_TERM_CHARS
        && !candidate_text.chars().any(char::is_control)
}

fn contextual_feature_keys_v1(context: &str, raw_pinyin: &str, candidate_text: &str) -> Vec<u64> {
    let characters = context.chars().collect::<Vec<_>>();
    let candidate_id = stable_entry_id("contextual", "", candidate_text, raw_pinyin);
    [1_usize, 2, 3, 4, 6, 8]
        .into_iter()
        .filter(|length| characters.len() >= *length)
        .map(|length| {
            let suffix = characters[characters.len() - length..]
                .iter()
                .collect::<String>();
            let mut bytes = Vec::with_capacity(raw_pinyin.len() + suffix.len() + 10);
            bytes.extend_from_slice(raw_pinyin.as_bytes());
            bytes.push(0x1f);
            bytes.extend_from_slice(suffix.as_bytes());
            bytes.push(0x1f);
            bytes.extend_from_slice(&candidate_id.to_le_bytes());
            fnv1a(&bytes)
        })
        .collect()
}

fn contextual_feature_keys_v2(
    context: &str,
    semantic_tokens: &[String],
    raw_pinyin: &str,
    candidate_text: &str,
) -> Vec<u64> {
    let candidate_id = stable_entry_id("contextual", "", candidate_text, raw_pinyin);
    let context_features = ContextFeaturesV2::extract(context);
    let mut signatures = BTreeSet::<(&'static str, String)>::new();
    for suffix in semantic_token_suffixes(semantic_tokens) {
        signatures.insert(("semantic", suffix));
    }
    for suffix in context_features
        .unit_suffixes()
        .into_iter()
        .filter(|suffix| (2..=4).contains(&suffix.split('\u{1f}').count()))
    {
        signatures.insert(("unit", suffix));
    }
    signatures
        .into_iter()
        .map(|(kind, suffix)| {
            let mut bytes = b"CNIME|contextual|v2|".to_vec();
            bytes.extend_from_slice(kind.as_bytes());
            bytes.push(0x1f);
            bytes.extend_from_slice(raw_pinyin.as_bytes());
            bytes.push(0x1f);
            bytes.extend_from_slice(suffix.as_bytes());
            bytes.push(0x1f);
            bytes.extend_from_slice(&candidate_id.to_le_bytes());
            fnv1a(&bytes)
        })
        .collect()
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    if hash == 0 { 1 } else { hash }
}

const fn origin_priority(origin: TermOrigin) -> u8 {
    match origin {
        TermOrigin::Explicit => 0,
        TermOrigin::Learned => 1,
        TermOrigin::Imported => 2,
    }
}

fn stable_entry_id(kind: &str, source: &str, text: &str, pinyin: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in kind
        .bytes()
        .chain([0])
        .chain(source.bytes())
        .chain([0])
        .chain(text.bytes())
        .chain([0])
        .chain(pinyin.bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    if hash == 0 { 1 } else { hash }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = 0_u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn invalid(error: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

fn input_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_and_imported_terms_are_immediate_and_revocable() {
        let mut data = UserData::default();
        let explicit = data
            .add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        assert_eq!(
            data.query("XING HE JI HUA", 8, false).unwrap()[0]
                .entry
                .entry_id,
            explicit
        );

        assert_eq!(
            data.replace_import_source(
                "contacts/work",
                vec![
                    TermInput::new("曹山", "cao shan"),
                    TermInput::new("曹珊", "cao shan"),
                ],
            )
            .unwrap(),
            2
        );
        assert_eq!(data.query("cao shan", 8, false).unwrap().len(), 2);
        assert_eq!(data.revoke_source("contacts/work"), 2);
        assert!(data.query("cao shan", 8, false).unwrap().is_empty());
        assert_eq!(data.term_count(), 1);
    }

    #[test]
    fn learning_private_disable_delete_and_clear_are_immediate() {
        let mut data = UserData::default();
        let id = data
            .add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        assert_eq!(
            data.record_term_selection(id, 7, true),
            LearningOutcome::SuppressedPrivate
        );
        data.set_learning_enabled(false);
        assert_eq!(
            data.record_candidate_selection(42, 8, false),
            LearningOutcome::SuppressedDisabled
        );
        data.set_learning_enabled(true);
        assert_eq!(
            data.record_candidate_selection(42, 9, false),
            LearningOutcome::Updated
        );
        assert_eq!(
            data.candidate_boost(42, false),
            0.0,
            "one selection is local evidence, not a global preference"
        );
        assert_eq!(
            data.record_candidate_selection(42, 10, false),
            LearningOutcome::Updated
        );
        assert!(data.candidate_boost(42, false) > 0.0);
        assert_eq!(data.candidate_boost(42, true), 0.0);
        data.clear_learned();
        assert_eq!(data.candidate_boost(42, false), 0.0);
        assert!(data.remove_term(id));
        assert!(data.query("xing he ji hua", 8, false).unwrap().is_empty());
    }

    #[test]
    fn manual_view_keeps_explicit_and_imported_terms_but_not_learning() {
        let mut data = UserData::default();
        data.add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        data.replace_import_source(
            "test",
            vec![TermInput::new("星河工程", "xing he gong cheng")],
        )
        .unwrap();
        data.record_candidate_selection(42, 7, false);
        data.record_candidate_selection(42, 7, false);
        let manual = data.manual_dictionary_snapshot();
        assert!(!manual.learning_enabled());
        assert_eq!(manual.query("xing he ji hua", 5, false).unwrap().len(), 1);
        assert_eq!(
            manual.query("xing he gong cheng", 5, false).unwrap().len(),
            1
        );
        assert_eq!(manual.candidate_boost_at(42, 7, false), 0.0);
        assert_eq!(manual.learned_candidate_count(), 0);
        assert!(data.candidate_boost_at(42, 7, false) > 0.0);
    }

    #[test]
    fn derived_pinyin_index_survives_import_replace_delete_and_snapshot_without_schema_changes() {
        let mut data = UserData::default();
        let id = data.add_explicit(TermInput::new("甲乙", "jia yi")).unwrap();
        data.replace_import_source(
            "test",
            vec![
                TermInput::new("甲衣", "jia yi"),
                TermInput::new("乙甲", "yi jia"),
            ],
        )
        .unwrap();
        assert_eq!(data.query("jia yi", 8, false).unwrap().len(), 2);
        data.replace_import_source("test", vec![TermInput::new("甲意", "jia yi")])
            .unwrap();
        assert!(data.query("yi jia", 8, false).unwrap().is_empty());
        data.remove_term(id);
        assert_eq!(
            data.query("jia yi", 8, false).unwrap()[0].entry.text,
            "甲意"
        );
        let bytes = data.encode_snapshot().unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("pinyin_index"));
        assert_eq!(data, UserData::decode_snapshot(&bytes).unwrap());
        data.revoke_source("test");
        assert!(data.query("jia yi", 8, false).unwrap().is_empty());
    }

    #[test]
    fn undo_learning_preserves_subsequent_manual_edits_and_switch() {
        let mut data = UserData::default();
        let removed = data.add_explicit(TermInput::new("甲乙", "jia yi")).unwrap();
        let before = data.clone();
        data.record_candidate_selection(42, 8, false);
        data.add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        data.remove_term(removed);
        data.set_learning_enabled(false);
        data.restore_learning_from(&before);
        assert_eq!(data.learned_candidate_count(), 0);
        assert!(data.query("jia yi", 5, false).unwrap().is_empty());
        assert_eq!(data.query("xing he ji hua", 5, false).unwrap().len(), 1);
        assert!(!data.learning_enabled());
        assert_eq!(
            UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap(),
            data
        );
    }

    #[test]
    fn snapshot_round_trip_and_corruption_are_bounded() {
        let mut data = UserData::default();
        let id = data
            .add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        assert_eq!(
            data.record_term_selection(id, 17, false),
            LearningOutcome::Updated
        );
        data.record_candidate_selection(42, 18, false);
        let bytes = data.encode_snapshot().unwrap();
        assert_eq!(UserData::decode_snapshot(&bytes).unwrap(), data);

        let mut corrupted = bytes;
        let last = corrupted.len() - 1;
        corrupted[last] ^= 0x5a;
        assert!(UserData::decode_snapshot(&corrupted).is_err());
        assert!(UserData::decode_snapshot(b"short").is_err());
    }

    #[test]
    fn normalization_limits_and_atomic_import_validation_hold() {
        let mut data = UserData::default();
        data.replace_import_source("contacts", vec![TermInput::new("曹山", "cao shan")])
            .unwrap();
        assert!(
            data.replace_import_source("contacts", vec![TermInput::new("bad", "cao-shan")],)
                .is_err()
        );
        assert_eq!(data.query("cao shan", 8, false).unwrap().len(), 1);
        assert!(data.add_explicit(TermInput::new("", "xing he")).is_err());
    }

    #[test]
    fn candidate_choices_are_counted_per_context_class_decayed_and_snapshot_safe() {
        let mut data = UserData::default();
        for _ in 0..2 {
            assert_eq!(
                data.record_candidate_choice(7, true, 10, false),
                LearningOutcome::Updated
            );
        }
        assert_eq!(data.candidate_choice_count(7, true, 10, false), 2.0);
        assert_eq!(data.candidate_choice_count(7, false, 10, false), 0.0);
        assert!((data.candidate_choice_count(7, true, 100, false) - 1.0).abs() < 1e-6);
        assert_eq!(data.candidate_choice_count(7, true, 10, true), 0.0);
        assert_eq!(
            data.record_candidate_choice(7, true, 10, true),
            LearningOutcome::SuppressedPrivate
        );
        assert_eq!(
            data.record_candidate_choice(0, true, 10, false),
            LearningOutcome::UnknownEntry
        );
        // The counters are ordinary contextual entries: the snapshot schema is unchanged, and
        // no contextual feature reads them as a ranking weight.
        let restored = UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap();
        assert_eq!(restored.candidate_choice_count(7, true, 10, false), 2.0);
        assert_eq!(restored.learned_candidate_count(), 0);
        data.set_learning_enabled(false);
        assert_eq!(data.candidate_choice_count(7, true, 10, false), 0.0);
        assert_eq!(
            data.record_candidate_choice(7, true, 10, false),
            LearningOutcome::SuppressedDisabled
        );
        data.set_learning_enabled(true);
        data.clear_learned();
        assert_eq!(data.candidate_choice_count(7, true, 10, false), 0.0);
    }

    #[test]
    fn contextual_residual_is_suffix_scoped_decayed_and_snapshot_safe() {
        let mut data = UserData::default();
        assert_eq!(
            data.record_contextual_correction(10, "这里有不同的", "mao", "猫", "冒", false),
            LearningOutcome::Updated
        );
        let selected = data.contextual_candidate_boost(10, "这里有不同的", "mao", "猫", false);
        let rejected = data.contextual_candidate_boost(10, "这里有不同的", "mao", "冒", false);
        assert!(selected > 0.0);
        assert!(rejected < 0.0);
        assert_eq!(
            data.contextual_candidate_boost(10, "完全无关", "mao", "猫", false),
            0.0
        );
        assert!(data.contextual_candidate_boost(40, "这里有不同的", "mao", "猫", false) < selected);
        let restored = UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap();
        assert_eq!(
            restored.contextual_entry_count(),
            data.contextual_entry_count()
        );
        assert_eq!(
            restored.contextual_candidate_boost(10, "这里有不同的", "mao", "猫", false),
            selected
        );
    }

    #[test]
    fn contextual_v2_generalizes_token_boundaries_and_reads_legacy_keys() {
        let mut data = UserData::default();
        let learned_tokens = ["这种", "方案", "优势"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert_eq!(
            data.record_contextual_correction_with_tokens(
                10,
                "这种方案/优势",
                &learned_tokens,
                "youshixuyao",
                "优势需要",
                "有时需要",
                false,
            ),
            LearningOutcome::Updated
        );
        let similar_tokens = ["这个", "方案", "优势"]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        assert!(
            data.contextual_candidate_boost_with_tokens(
                10,
                "这个方案，优势",
                &similar_tokens,
                "youshixuyao",
                "优势需要",
                false,
            ) > 0.0
        );
        assert_eq!(
            data.contextual_candidate_boost_with_tokens(
                10,
                "完全无关",
                &["完全".to_owned(), "无关".to_owned()],
                "youshixuyao",
                "优势需要",
                false,
            ),
            0.0
        );

        let mut legacy = UserData::default();
        for key in contextual_feature_keys_v1("旧版精确后缀", "ceshi", "测试") {
            legacy.update_contextual_key(key, 10, CONTEXTUAL_LEARNING_RATE);
        }
        assert!(
            legacy.contextual_candidate_boost(10, "旧版精确后缀", "ceshi", "测试", false) > 0.0
        );
    }

    #[test]
    fn global_domain_profile_requires_repetition_is_bounded_and_snapshot_safe() {
        let mut data = UserData::default();
        for bucket in 10..12 {
            assert_eq!(
                data.record_global_domain_selection(bucket, "编译代码", false),
                LearningOutcome::Updated
            );
        }
        assert_eq!(
            data.global_domain_candidate_boost(12, "接口参数", false),
            0.0,
            "one-off domain evidence must not affect ranking"
        );
        data.record_global_domain_selection(12, "线程调试", false);
        let software = data.global_domain_candidate_boost(12, "接口参数", false);
        assert!(software > 0.0);
        assert_eq!(
            data.global_domain_candidate_boost(12, "会议纪要", false),
            0.0
        );
        assert!(software <= GLOBAL_DOMAIN_MAX_BOOST);
        assert!(data.global_domain_candidate_boost(400, "接口参数", false) < software);
        assert_eq!(
            data.record_global_domain_selection(12, "数据库事务", true),
            LearningOutcome::SuppressedPrivate
        );

        let restored = UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap();
        assert_eq!(
            restored.global_domain_candidate_boost(12, "接口参数", false),
            software
        );
        assert!(
            data.context_domain_candidate_boost("软件开发", "对象", false) > 0.0,
            "current visible software context should align a software candidate immediately"
        );
        assert_eq!(
            data.context_domain_candidate_boost("软件开发", "对像", false),
            0.0
        );
        assert_eq!(
            data.context_domain_candidate_boost("软件开发", "对象", true),
            0.0
        );
        assert!(
            data.context_surface_candidate_boost("这个选项", "选一", false) > 0.0,
            "an immediate lexical-head echo should align an existing candidate"
        );
        assert_eq!(
            data.context_surface_candidate_boost("这个选项", "悬疑", false),
            0.0
        );
        assert_eq!(
            data.context_surface_candidate_boost("这个选项", "选一", true),
            0.0
        );
    }

    #[test]
    fn composed_new_term_requires_repeated_distinct_context_evidence() {
        let mut data = UserData::default();
        assert_eq!(
            data.record_new_term_evidence(
                10,
                "第一篇文章的上下文",
                "星河编译",
                "xing he bian yi",
                true,
                false,
            ),
            LearningOutcome::Updated
        );
        assert!(data.query("xing he bian yi", 8, false).unwrap().is_empty());
        data.record_new_term_evidence(
            11,
            "第二个不同的上下文",
            "星河编译",
            "xing he bian yi",
            true,
            false,
        );
        assert!(data.query("xing he bian yi", 8, false).unwrap().is_empty());
        data.record_new_term_evidence(
            12,
            "第一篇文章的上下文",
            "星河编译",
            "xing he bian yi",
            true,
            false,
        );
        let learned = data.query("xing he bian yi", 8, false).unwrap();
        assert_eq!(learned.len(), 1);
        assert_eq!(learned[0].entry.origin, TermOrigin::Learned);
        assert_eq!(data.new_term_evidence_count(), 1);

        let restored = UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap();
        assert_eq!(
            restored.query("xing he bian yi", 8, false).unwrap().len(),
            1
        );
        data.clear_learned();
        assert!(data.query("xing he bian yi", 8, false).unwrap().is_empty());
        assert_eq!(data.new_term_evidence_count(), 0);
    }

    #[test]
    fn reported_geyin_composed_term_is_learned_on_first_use_and_cleared_with_learning() {
        let mut data = UserData::default();
        assert_eq!(
            data.record_composed_term(20, "割引", "ge yin", false),
            LearningOutcome::Updated
        );
        let learned = data.query("ge yin", 8, false).unwrap();
        assert_eq!(learned.len(), 1);
        assert_eq!(learned[0].entry.text, "割引");
        assert_eq!(learned[0].entry.origin, TermOrigin::Learned);
        assert_eq!(learned[0].entry.selection_count, 1);

        assert_eq!(
            data.record_composed_term(21, "割引", "ge yin", false),
            LearningOutcome::Updated
        );
        assert_eq!(
            data.query("ge yin", 8, false).unwrap()[0]
                .entry
                .selection_count,
            2
        );
        assert_eq!(
            data.term_count(),
            1,
            "a repeat counts, it does not duplicate"
        );

        let restored = UserData::decode_snapshot(&data.encode_snapshot().unwrap()).unwrap();
        assert_eq!(restored.query("ge yin", 8, false).unwrap().len(), 1);
        assert!(
            data.manual_dictionary_snapshot()
                .query("ge yin", 8, false)
                .unwrap()
                .is_empty(),
            "with learning off, a learned word is not offered"
        );
        data.clear_learned();
        assert!(data.query("ge yin", 8, false).unwrap().is_empty());
    }

    #[test]
    fn composed_terms_need_han_words_with_one_syllable_per_character() {
        let mut data = UserData::default();
        for (text, pinyin) in [
            ("割", "ge"),
            ("割引", "ge"),
            ("割引", "ge yin la"),
            ("割A", "ge a"),
            (
                "这是一个很长的拼出来的句子",
                "zhe shi yi ge hen chang de pin chu lai de ju zi",
            ),
        ] {
            assert_eq!(
                data.record_composed_term(1, text, pinyin, false),
                LearningOutcome::UnknownEntry,
                "{text} {pinyin}"
            );
        }
        assert_eq!(
            data.record_composed_term(1, "割引", "ge yin", true),
            LearningOutcome::SuppressedPrivate
        );
        data.set_learning_enabled(false);
        assert_eq!(
            data.record_composed_term(1, "割引", "ge yin", false),
            LearningOutcome::SuppressedDisabled
        );
        assert_eq!(data.term_count(), 0);
    }

    #[test]
    fn contextual_learning_normalizes_syllable_separators_across_raw_pinyin() {
        let mut data = UserData::default();
        assert_eq!(
            data.record_contextual_correction_with_tokens(
                10,
                "我想",
                &[],
                "xian'gaizhege",
                "线改这个",
                "先改这个",
                false,
            ),
            LearningOutcome::Updated
        );
        let boost_unseparated = data.contextual_candidate_boost_with_tokens(
            10,
            "我想",
            &[],
            "xiangaizhege",
            "线改这个",
            false,
        );
        let boost_separated = data.contextual_candidate_boost_with_tokens(
            10,
            "我想",
            &[],
            "xian'gaizhege",
            "线改这个",
            false,
        );
        assert!(boost_unseparated > 0.0);
        assert!((boost_unseparated - boost_separated).abs() < 1e-6);
    }
}
