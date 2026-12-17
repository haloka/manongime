#![forbid(unsafe_code)]

mod candidates;

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use ime_lexicon::{IncrementalDecoder, Lexicon, TolerancePolicy};
use ime_model_api::{
    RankDecision, RankRequest, RankResponse, WholeCandidatePool, decide_rank_response,
};
use ime_types::{
    ActionAck, CandidateEntry, CandidateId, CandidateSnapshot, CandidateSource, ContextEpoch,
    ContextId, DocumentAction, DocumentActionKind, FaultLevel, FaultReason, Generation, ImeState,
    InputMode, Key, KeyEvent, KeyIdentity, KeyOutcome, OperationSequence, RecoveryResult,
};

pub const MAX_RAW_KEYS: usize = 64;
/// Keys kept while the host has not answered (docs/134); further keys are dropped as before.
pub const MAX_QUEUED_KEYS: usize = 64;
const KEY_BITMAP_WORDS: usize = 4;
const RAW_FALLBACK_CANDIDATE_ID: CandidateId = CandidateId(u64::MAX);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ModeSwitchCommitPolicy {
    SelectedOrPreedit,
    OriginalComposition,
}

/// A Chinese quote mark whose open/close pairing the core keeps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Quote {
    Double,
    Single,
}

/// The separators that stay half-width right after a digit (docs/157), each with the full-width
/// mark the same key gives anywhere else. The front end sends the half-width form only when the
/// character before the caret is a digit, so these literals never arrive otherwise.
const DIGIT_SEPARATORS: [(&str, &str); 3] = [(".", "。"), (":", "："), ("/", "、")];

fn digit_separator(literal: &str) -> Option<(&'static str, &'static str)> {
    DIGIT_SEPARATORS
        .into_iter()
        .find(|(half, _)| *half == literal)
}

#[derive(Debug)]
pub struct ImeCore {
    state: ImeState,
    input_mode: InputMode,
    candidate_page_size: usize,
    horizontal_candidates: bool,
    pending_horizontal_candidates: Option<bool>,
    context_id: Option<ContextId>,
    faulted_context: Option<ContextId>,
    context_epoch: ContextEpoch,
    generation: Generation,
    next_operation_sequence: OperationSequence,
    last_applied_sequence: OperationSequence,
    converted: String,
    raw: String,
    /// Explicit uppercase ASCII typed directly after unconverted pinyin. The pinyin stays
    /// selectable and every whole-input candidate is followed by this text.
    trailing_ascii: String,
    original_composition: String,
    candidates: Option<CandidateSnapshot>,
    whole_candidate_pool: Option<WholeCandidatePool>,
    visible_whole_candidate_count: usize,
    next_candidate_revision: u64,
    latest_rank_request_id: Option<u64>,
    recovery_attempted: bool,
    last_fault: Option<FaultReason>,
    eaten_keydowns: [u64; KEY_BITMAP_WORDS],
    double_quote_open: bool,
    single_quote_open: bool,
    /// The quote mark this IME put in last, while nothing has happened after it. Backspace then
    /// takes the mark out of the document, and its place in the pairing with it (docs/157).
    quote_just_typed: Option<Quote>,
    /// A half-width separator typed right after a digit and still open as the whole composition,
    /// with the full-width mark the same key gives again (docs/157).
    pending_separator: Option<(&'static str, &'static str)>,
    full_width_punctuation: bool,
    system_lexicon: Option<Arc<Lexicon>>,
    incremental_decoder: IncrementalDecoder,
    tolerance_policy: TolerancePolicy,
    fixture_candidates: bool,
    /// The thin bridge has not yet received the host's candidates for the current pinyin. The
    /// snapshot meanwhile holds only carried rows or the raw-pinyin placeholder, which must not
    /// be committed or painted as the answer (docs/117).
    awaiting_host_candidates: bool,
    /// Keys pressed from a candidate-picking key on while the host had not answered. They are
    /// shown after the pinyin and replayed in order once it answers, so a slow host never
    /// swallows a key (docs/134).
    queued_keys: VecDeque<Key>,
    last_commit_reconvert_source: Option<(String, Option<CandidateId>)>,
}

impl Default for ImeCore {
    fn default() -> Self {
        Self {
            state: ImeState::Disabled,
            input_mode: InputMode::Chinese,
            candidate_page_size: ime_types::CANDIDATE_PAGE_SIZE,
            horizontal_candidates: false,
            pending_horizontal_candidates: None,
            context_id: None,
            faulted_context: None,
            context_epoch: ContextEpoch(0),
            generation: Generation(0),
            next_operation_sequence: OperationSequence(0),
            last_applied_sequence: OperationSequence(0),
            converted: String::new(),
            raw: String::new(),
            trailing_ascii: String::new(),
            original_composition: String::new(),
            candidates: None,
            whole_candidate_pool: None,
            visible_whole_candidate_count: 0,
            next_candidate_revision: 0,
            latest_rank_request_id: None,
            recovery_attempted: false,
            last_fault: None,
            eaten_keydowns: [0; KEY_BITMAP_WORDS],
            double_quote_open: true,
            single_quote_open: true,
            quote_just_typed: None,
            pending_separator: None,
            full_width_punctuation: true,
            system_lexicon: None,
            incremental_decoder: IncrementalDecoder::default(),
            tolerance_policy: TolerancePolicy::default(),
            fixture_candidates: false,
            awaiting_host_candidates: false,
            queued_keys: VecDeque::new(),
            last_commit_reconvert_source: None,
        }
    }
}

impl ImeCore {
    /// New compositions use the requested page size; an active snapshot keeps its
    /// stable IDs and current page until it ends.
    pub fn set_candidate_page_size(&mut self, size: usize) -> bool {
        if !(3..=9).contains(&size)
            || !matches!(
                self.state,
                ImeState::Disabled | ImeState::Idle | ImeState::Direct
            )
        {
            return false;
        }
        self.candidate_page_size = size;
        true
    }
    pub fn candidate_page_size(&self) -> usize {
        self.candidate_page_size
    }
    pub fn set_full_width_punctuation(&mut self, enabled: bool) {
        self.full_width_punctuation = enabled;
    }

    #[must_use]
    pub fn is_slash_composition(&self) -> bool {
        self.converted.is_empty() && self.raw.starts_with('/')
    }

    pub fn set_candidate_orientation(&mut self, horizontal: bool) {
        if matches!(
            self.state,
            ImeState::Disabled | ImeState::Idle | ImeState::Direct
        ) {
            self.horizontal_candidates = horizontal;
            self.pending_horizontal_candidates = None;
        } else {
            self.pending_horizontal_candidates = Some(horizontal);
        }
    }
    #[must_use]
    pub const fn candidate_orientation_horizontal(&self) -> bool {
        self.horizontal_candidates
    }
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[doc(hidden)]
    #[must_use]
    pub fn with_test_fixture() -> Self {
        Self {
            fixture_candidates: true,
            ..Self::default()
        }
    }

    /// Installs a validated, immutable system lexicon before activation. A
    /// live composition cannot swap its candidate source underneath the user.
    pub fn set_system_lexicon(&mut self, lexicon: Arc<Lexicon>) -> bool {
        if self.state != ImeState::Disabled {
            return false;
        }
        self.system_lexicon = Some(lexicon);
        self.incremental_decoder.reset();
        self.fixture_candidates = false;
        true
    }

    #[must_use]
    pub fn has_system_lexicon(&self) -> bool {
        self.system_lexicon.is_some()
    }

    /// Installs an immutable tolerance snapshot before activation. Runtime settings changes must
    /// start a new TSF activation/composition so the same raw input cannot change semantics
    /// underneath the user.
    pub fn set_tolerance_policy(&mut self, policy: TolerancePolicy) -> bool {
        if self.state != ImeState::Disabled {
            return false;
        }
        self.tolerance_policy = policy;
        self.incremental_decoder.reset();
        true
    }

    #[must_use]
    pub const fn tolerance_policy(&self) -> TolerancePolicy {
        self.tolerance_policy
    }

    pub fn activate(&mut self, context_id: ContextId) {
        self.bump_epoch();
        self.bump_generation();
        self.state = self.resting_state();
        self.context_id = Some(context_id);
        self.faulted_context = None;
        self.converted.clear();
        self.raw.clear();
        self.trailing_ascii.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.queued_keys.clear();
        self.recovery_attempted = false;
        self.last_fault = None;
        self.eaten_keydowns.fill(0);
        self.last_commit_reconvert_source = None;
        // A quote left open in another activation does not belong to this document (docs/157).
        self.reset_quote_pairing();
    }

    pub fn deactivate(&mut self) {
        self.bump_epoch();
        self.bump_generation();
        self.state = ImeState::Disabled;
        self.context_id = None;
        self.faulted_context = None;
        self.converted.clear();
        self.raw.clear();
        self.trailing_ascii.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.queued_keys.clear();
        self.eaten_keydowns.fill(0);
        self.last_commit_reconvert_source = None;
        self.reset_quote_pairing();
        self.system_lexicon = None;
    }

    pub fn focus_changed(&mut self, context_id: ContextId) -> RecoveryResult {
        if self.state == ImeState::Faulted {
            return self.try_recover(context_id);
        }
        if matches!(self.state, ImeState::Disabled | ImeState::Inert) {
            return RecoveryResult::NotFaulted;
        }
        if self.context_id != Some(context_id) {
            self.bump_epoch();
            self.bump_generation();
            self.context_id = Some(context_id);
            self.state = self.resting_state();
            self.converted.clear();
            self.raw.clear();
            self.trailing_ascii.clear();
            self.original_composition.clear();
            self.clear_candidates();
            self.queued_keys.clear();
            self.eaten_keydowns.fill(0);
            self.reset_quote_pairing();
        }
        RecoveryResult::NotFaulted
    }

    pub fn focus_lost(&mut self) {
        if matches!(self.state, ImeState::Disabled | ImeState::Inert) {
            return;
        }
        self.bump_epoch();
        self.bump_generation();
        self.context_id = None;
        self.converted.clear();
        self.raw.clear();
        self.trailing_ascii.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.queued_keys.clear();
        self.eaten_keydowns.fill(0);
        self.last_commit_reconvert_source = None;
        self.reset_quote_pairing();
        if self.state != ImeState::Faulted {
            self.state = self.resting_state();
        }
    }

    /// Something outside the IME switched it off for now: an application closed the keyboard,
    /// or the focused context takes no keyboard input (docs/157). The open composition and any
    /// keys queued behind it go as Escape would take them; the mode, the quote pairing and the
    /// keys already taken (whose key-ups are still owed) stay as they are.
    pub fn cancel_composition(&mut self) -> KeyOutcome {
        if !matches!(
            self.state,
            ImeState::Composing | ImeState::Candidates | ImeState::Selecting
        ) {
            return KeyOutcome::Consumed { action: None };
        }
        self.converted.clear();
        self.raw.clear();
        self.trailing_ascii.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.queued_keys.clear();
        self.pending_separator = None;
        self.state = self.resting_state();
        self.bump_generation();
        self.action(DocumentActionKind::Cancel)
    }

    /// A key went to the application instead of the IME (docs/157). The quote pairing follows
    /// the two it can account for: Enter ends the paragraph, so the next quote opens again, and
    /// Backspace right after a quote this IME typed takes that quote back out. Any other key
    /// leaves the pairing alone but ends the chance to take the last quote back. Keys held only
    /// to modify others are not reported here.
    pub fn key_passed_through(&mut self, key: Key) {
        match key {
            Key::Enter => self.reset_quote_pairing(),
            Key::Backspace => match self.quote_just_typed.take() {
                Some(Quote::Double) => self.double_quote_open = !self.double_quote_open,
                Some(Quote::Single) => self.single_quote_open = !self.single_quote_open,
                None => {}
            },
            _ => self.quote_just_typed = None,
        }
    }

    fn reset_quote_pairing(&mut self) {
        self.double_quote_open = true;
        self.single_quote_open = true;
        self.quote_just_typed = None;
    }

    #[must_use]
    pub fn state(&self) -> ImeState {
        self.state
    }

    #[must_use]
    pub fn input_mode(&self) -> InputMode {
        self.input_mode
    }

    /// Changes the active input mode from a menu or explicit mode command. A live composition
    /// keeps the established selected-candidate/preedit commit behavior.
    pub fn set_input_mode(&mut self, mode: InputMode) -> KeyOutcome {
        self.set_input_mode_with_commit_policy(mode, ModeSwitchCommitPolicy::SelectedOrPreedit)
    }

    /// Changes the active input mode for a standalone Shift tap. Entering direct English commits
    /// the physical composition letters exactly as typed instead of accepting a Chinese candidate.
    pub fn set_input_mode_from_shift(&mut self, mode: InputMode) -> KeyOutcome {
        self.set_input_mode_with_commit_policy(mode, ModeSwitchCommitPolicy::OriginalComposition)
    }

    fn set_input_mode_with_commit_policy(
        &mut self,
        mode: InputMode,
        commit_policy: ModeSwitchCommitPolicy,
    ) -> KeyOutcome {
        if self.input_mode == mode {
            return KeyOutcome::Consumed { action: None };
        }

        self.input_mode = mode;
        self.bump_generation();
        if matches!(
            self.state,
            ImeState::Composing | ImeState::Candidates | ImeState::Selecting
        ) {
            let mut text = match commit_policy {
                ModeSwitchCommitPolicy::SelectedOrPreedit => self.selected_or_preedit_text(),
                ModeSwitchCommitPolicy::OriginalComposition => {
                    if self.original_composition.is_empty() {
                        self.preedit_text()
                    } else {
                        self.original_composition.clone()
                    }
                }
            };
            text.push_str(&self.drain_queued_text());
            self.converted.clear();
            self.raw.clear();
            self.trailing_ascii.clear();
            self.original_composition.clear();
            self.clear_candidates();
            self.state = self.resting_state();
            return self.action(DocumentActionKind::Commit { text });
        }

        if !matches!(
            self.state,
            ImeState::Disabled | ImeState::Faulted | ImeState::Inert
        ) {
            self.state = self.resting_state();
            if let Some(horizontal) = self.pending_horizontal_candidates.take() {
                self.horizontal_candidates = horizontal;
            }
        }
        KeyOutcome::Consumed { action: None }
    }

    pub fn toggle_input_mode(&mut self) -> KeyOutcome {
        let mode = match self.input_mode {
            InputMode::Chinese => InputMode::Direct,
            InputMode::Direct => InputMode::Chinese,
        };
        self.set_input_mode(mode)
    }

    #[must_use]
    pub fn context_id(&self) -> Option<ContextId> {
        self.context_id
    }

    #[must_use]
    pub fn context_epoch(&self) -> ContextEpoch {
        self.context_epoch
    }

    #[must_use]
    pub fn generation(&self) -> Generation {
        self.generation
    }

    #[must_use]
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// Whether an unshifted `'` inside an open composition separates pinyin syllables (`xi'an`,
    /// `xian'gaizhege`) rather than committing a Chinese quote mark.
    #[must_use]
    pub fn accepts_syllable_separator(&self) -> bool {
        matches!(
            self.state,
            ImeState::Composing | ImeState::Candidates | ImeState::Selecting
        ) && !self.raw.is_empty()
            && self.trailing_ascii.is_empty()
    }

    /// Whether an incoming key right now (accounting for any queued keys waiting behind a host
    /// request) will land in a lowercase pinyin span where `'` acts as a syllable separator.
    #[must_use]
    pub fn incoming_key_accepts_syllable_separator(&self) -> bool {
        if self.queued_keys.is_empty() {
            return self.accepts_syllable_separator();
        }
        if !matches!(
            self.state,
            ImeState::Composing | ImeState::Candidates | ImeState::Selecting
        ) {
            return false;
        }
        for key in self.queued_keys.iter().rev() {
            match *key {
                Key::Literal("'") => continue,
                Key::Letter(letter) => return letter.is_ascii_lowercase(),
                _ => return false,
            }
        }
        self.accepts_syllable_separator()
    }

    #[must_use]
    pub fn converted_prefix(&self) -> &str {
        &self.converted
    }

    #[must_use]
    pub fn candidate_snapshot(&self) -> Option<&CandidateSnapshot> {
        self.candidates.as_ref()
    }

    /// Updates a read-only model comparison without changing baseline selection,
    /// paging, interaction locks, or the revision used by an in-progress click.
    pub fn apply_context_preview(
        &mut self,
        context_id: ContextId,
        context_epoch: ContextEpoch,
        generation: Generation,
        preview: ime_types::ContextPreview,
    ) -> bool {
        let Some(snapshot) = self.candidates.as_mut() else {
            return false;
        };
        if snapshot.context_id() != context_id
            || snapshot.context_epoch() != context_epoch
            || snapshot.generation() != generation
            || snapshot.carried_prefix()
            || generation != self.generation
        {
            return false;
        }
        snapshot.set_context_preview(preview)
    }

    #[must_use]
    pub fn whole_candidate_pool(&self) -> Option<&WholeCandidatePool> {
        self.candidates
            .as_ref()
            .and(self.whole_candidate_pool.as_ref())
    }

    pub fn rank_request(
        &mut self,
        request_id: u64,
        left_context: impl Into<String>,
        deadline_ms: u16,
    ) -> Result<RankRequest, ime_model_api::ModelApiError> {
        let request = {
            let pool = self
                .whole_candidate_pool()
                .ok_or(ime_model_api::ModelApiError::CandidateCount(0))?;
            RankRequest::from_pool(request_id, pool, left_context, deadline_ms)?
        };
        self.latest_rank_request_id = Some(request_id);
        Ok(request)
    }

    pub fn apply_rank_response(
        &mut self,
        request: &RankRequest,
        response: &RankResponse,
        total_elapsed: Duration,
    ) -> bool {
        let Some(current) = self.candidates.as_ref() else {
            return false;
        };
        let Some(pool) = self.whole_candidate_pool.as_ref() else {
            return false;
        };
        if pool.identity() != request.identity().pool
            || self.latest_rank_request_id != Some(request.identity().request_id)
        {
            return false;
        }
        // A rank request owns exactly one response application. Consuming the ownership before
        // validating untrusted scores prevents a duplicate or earlier response from being retried
        // over a newer visible order.
        self.latest_rank_request_id = None;
        let RankDecision::Apply(selected_id) = decide_rank_response(
            request,
            response,
            total_elapsed,
            current.interaction_locked(),
        ) else {
            return false;
        };
        if pool.candidate(selected_id).is_none() {
            return false;
        }
        let score_for = |id: CandidateId| {
            response
                .scores()
                .iter()
                .find(|score| score.stable_id == id)
                .map_or(f32::NEG_INFINITY, |score| score.score)
        };
        let mut ranked = pool.candidates().iter().collect::<Vec<_>>();
        ranked.sort_by(|left, right| {
            score_for(right.stable_id())
                .total_cmp(&score_for(left.stable_id()))
                .then_with(|| left.base_rank().cmp(&right.base_rank()))
        });
        if ranked
            .first()
            .is_none_or(|candidate| candidate.stable_id() != selected_id)
        {
            return false;
        }

        let mut entries = Vec::with_capacity(current.entries().len());
        for candidate in ranked.into_iter().take(self.visible_whole_candidate_count) {
            let Ok(entry) = CandidateEntry::new(
                candidate.stable_id(),
                candidate.text(),
                Some(pool.normalized_pinyin().to_owned()),
                candidate.consumed_input_bytes(),
                CandidateSource::SystemLexicon,
                candidate.base_score(),
                current
                    .entries()
                    .iter()
                    .find(|entry| entry.id() == candidate.stable_id())
                    .and_then(CandidateEntry::annotation)
                    .map(str::to_owned),
            ) else {
                return false;
            };
            entries.push(entry);
        }
        entries.extend(
            current
                .entries()
                .iter()
                .filter(|entry| {
                    !pool.candidates().iter().any(|candidate| {
                        candidate.stable_id() == entry.id() || candidate.text() == entry.text()
                    })
                })
                .cloned(),
        );
        entries.truncate(ime_types::MAX_CANDIDATES);
        if entries
            .iter()
            .map(CandidateEntry::id)
            .eq(current.entries().iter().map(CandidateEntry::id))
        {
            return true;
        }

        let revision = current.revision().saturating_add(1);
        let Ok(snapshot) = CandidateSnapshot::new(
            current.context_id(),
            current.context_epoch(),
            current.generation(),
            revision,
            entries,
            selected_id,
            0,
            current.page_size(),
            false,
        ) else {
            return false;
        };
        self.next_candidate_revision = self.next_candidate_revision.max(revision);
        self.candidates = Some(snapshot);
        self.state = ImeState::Candidates;
        true
    }

    pub fn accept_candidate_snapshot(&mut self, snapshot: CandidateSnapshot) -> bool {
        let current_is_locked = self
            .candidates
            .as_ref()
            .is_some_and(CandidateSnapshot::interaction_locked);
        let current_revision = self
            .candidates
            .as_ref()
            .map_or(0, CandidateSnapshot::revision);
        if current_is_locked
            || snapshot.context_id() != self.context_id.unwrap_or(ContextId(u64::MAX))
            || snapshot.context_epoch() != self.context_epoch
            || snapshot.generation() != self.generation
            || snapshot.revision() <= current_revision
        {
            return false;
        }
        self.next_candidate_revision = self.next_candidate_revision.max(snapshot.revision());
        self.whole_candidate_pool = None;
        self.visible_whole_candidate_count = 0;
        self.latest_rank_request_id = None;
        self.candidates = Some(snapshot);
        self.state = ImeState::Candidates;
        self.awaiting_host_candidates = false;
        true
    }

    /// True while the thin bridge waits for the host's candidates for the current pinyin.
    #[must_use]
    pub fn awaiting_host_candidates(&self) -> bool {
        self.awaiting_host_candidates
    }

    /// The host finished this generation without usable candidates (for example input that has
    /// no Chinese reading, or every retry failed). The raw-pinyin placeholder then becomes the
    /// real list again, so Space commits the letters as typed.
    pub fn settle_host_candidates(
        &mut self,
        context_epoch: ContextEpoch,
        generation: Generation,
    ) -> bool {
        if !self.awaiting_host_candidates
            || context_epoch != self.context_epoch
            || generation != self.generation
        {
            return false;
        }
        self.awaiting_host_candidates = false;
        true
    }

    /// Applies a selection coming from a TSF-hosted candidate UI. Both the stable candidate ID
    /// and the revision observed by the host must still identify the current snapshot.
    pub fn select_candidate(&mut self, candidate_id: CandidateId, revision: u64) -> bool {
        let Some(snapshot) = self.candidates.as_mut() else {
            return false;
        };
        if snapshot.carried_prefix() || snapshot.revision() != revision {
            return false;
        }
        let Some(index) = snapshot
            .entries()
            .iter()
            .position(|entry| entry.id() == candidate_id)
        else {
            return false;
        };
        if !snapshot.select_index(index) {
            return false;
        }
        self.state = ImeState::Selecting;
        true
    }

    /// Applies a candidate selected by a TSF host. A whole-input candidate commits the
    /// composition; a prefix candidate converts only its covered pinyin and keeps the same
    /// composition alive for the remaining input. Stale callbacks produce no document action.
    pub fn finalize_candidate(
        &mut self,
        candidate_id: CandidateId,
        revision: u64,
    ) -> Option<KeyOutcome> {
        let snapshot = self.candidates.as_ref()?;
        if snapshot.revision() != revision || snapshot.selected_id() != candidate_id {
            return None;
        }
        self.apply_selected_candidate()
    }

    /// Cancels the current composition only if the host is acting on the current UI revision.
    pub fn abort_candidates(&mut self, revision: u64) -> Option<KeyOutcome> {
        if self.candidates.as_ref()?.revision() != revision {
            return None;
        }
        self.converted.clear();
        self.raw.clear();
        self.trailing_ascii.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.queued_keys.clear();
        self.state = ImeState::Idle;
        self.bump_generation();
        Some(self.action(DocumentActionKind::Cancel))
    }

    /// Commits the phonetic composition exactly as displayed when an integrated search host
    /// moves focus away from the IME candidate list. A stale UI revision cannot commit text.
    pub fn finalize_exact_composition(&mut self, revision: u64) -> Option<KeyOutcome> {
        if self.candidates.as_ref()?.revision() != revision
            || (self.converted.is_empty() && self.raw.is_empty())
        {
            return None;
        }
        let mut text = self.preedit_text();
        text.push_str(&self.drain_queued_text());
        self.converted.clear();
        self.raw.clear();
        self.trailing_ascii.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.state = ImeState::Idle;
        self.bump_generation();
        Some(self.action(DocumentActionKind::Commit { text }))
    }

    #[must_use]
    pub fn last_fault(&self) -> Option<FaultReason> {
        self.last_fault
    }

    #[must_use]
    pub fn test_key_down(&self, event: KeyEvent) -> bool {
        if self.context_id.is_none()
            || matches!(
                self.state,
                ImeState::Disabled | ImeState::Faulted | ImeState::Inert
            )
            || event.modifiers.has_system_modifier()
        {
            return false;
        }

        match self.state {
            ImeState::Direct => false,
            ImeState::Idle => {
                is_ascii_letter(event.key)
                    || matches!(event.key, Key::SlashLeader | Key::Literal(_))
            }
            // A digit never leaves an open composition: it either picks a candidate or joins the
            // composition as typed. Passed through, the application would insert it after the
            // composition and the commit would put the caret back in front of it.
            ImeState::Composing => match event.key {
                Key::Letter(letter) => letter.is_ascii_alphabetic(),
                Key::Backspace
                | Key::Escape
                | Key::Space
                | Key::Enter
                | Key::PageUp
                | Key::PageDown
                | Key::Digit(_)
                | Key::KeypadDigit(_)
                | Key::SlashLeader
                | Key::Literal(_) => true,
                _ => false,
            },
            ImeState::Candidates | ImeState::Selecting => match event.key {
                Key::Letter(letter) => letter.is_ascii_alphabetic(),
                Key::Backspace
                | Key::Escape
                | Key::Space
                | Key::Enter
                | Key::Tab
                | Key::ArrowUp
                | Key::ArrowDown
                | Key::PageUp
                | Key::PageDown
                | Key::Digit(_)
                | Key::KeypadDigit(_)
                | Key::SlashLeader
                | Key::Literal(_) => true,
                Key::ArrowLeft | Key::ArrowRight => self.horizontal_candidates,
                Key::Other => false,
            },
            ImeState::Disabled | ImeState::Faulted | ImeState::Inert => false,
        }
    }

    pub fn handle_key_down(&mut self, event: KeyEvent) -> KeyOutcome {
        if !self.test_key_down(event) {
            return KeyOutcome::PassedThrough;
        }
        self.mark_key_down(event.identity);
        if let Some(outcome) = self.queue_key(event.key) {
            return outcome;
        }
        self.apply_key(event.key)
    }

    /// Keeps a key for later while the host has not answered (docs/134). A candidate-picking key
    /// (Space, punctuation, a digit naming a slot) starts the queue; from then on every text key
    /// joins it, in order, and is shown after the pinyin. Backspace takes back the newest queued
    /// key, Enter commits everything exactly as typed, Escape cancels it all.
    fn queue_key(&mut self, key: Key) -> Option<KeyOutcome> {
        if !matches!(
            self.state,
            ImeState::Composing | ImeState::Candidates | ImeState::Selecting
        ) {
            return None;
        }
        if self.queued_keys.is_empty() {
            if !(self.awaiting_host_candidates && self.key_picks_candidate(key)) {
                return None;
            }
        } else {
            match key {
                Key::Backspace => {
                    self.queued_keys.pop_back();
                    return Some(self.show_queued_keys());
                }
                Key::Enter => {
                    let mut text = self.preedit_text();
                    text.push_str(&self.drain_queued_text());
                    self.converted.clear();
                    self.raw.clear();
                    self.trailing_ascii.clear();
                    self.original_composition.clear();
                    self.clear_candidates();
                    self.state = ImeState::Idle;
                    self.bump_generation();
                    return Some(self.action(DocumentActionKind::Commit { text }));
                }
                Key::Escape => {
                    self.queued_keys.clear();
                    return None;
                }
                Key::Tab
                | Key::ArrowUp
                | Key::ArrowDown
                | Key::ArrowLeft
                | Key::ArrowRight
                | Key::PageUp
                | Key::PageDown => {
                    // The rows on screen belong to shorter input and cannot be picked from.
                    return Some(KeyOutcome::Consumed { action: None });
                }
                _ => {}
            }
        }
        if !matches!(
            key,
            Key::Letter(_)
                | Key::Space
                | Key::SlashLeader
                | Key::Literal(_)
                | Key::Digit(_)
                | Key::KeypadDigit(_)
        ) {
            return None;
        }
        if self.queued_keys.len() >= MAX_QUEUED_KEYS {
            return Some(KeyOutcome::Consumed { action: None });
        }
        self.queued_keys.push_back(key);
        Some(self.show_queued_keys())
    }

    /// Space, punctuation and a digit that names a slot pick from the host's candidates.
    fn key_picks_candidate(&self, key: Key) -> bool {
        if self.is_slash_composition() {
            return match key {
                Key::Space => true,
                Key::SlashLeader => self.raw != "/" && self.state == ImeState::Selecting,
                Key::Literal("_" | "-") => false,
                Key::Literal(".") if self.slash_accepts_dot() => false,
                Key::Literal(_) => true,
                Key::Digit(digit) => {
                    !self.slash_digit_extends_query() && self.digit_selects_candidate(digit)
                }
                _ => false,
            };
        }
        match key {
            Key::Literal("'") if self.accepts_syllable_separator() => false,
            Key::Space | Key::Literal(_) => true,
            Key::Digit(digit) => self.digit_selects_candidate(digit),
            _ => false,
        }
    }

    /// Repaints the composition with the queued keys after the pinyin. The pinyin, its
    /// generation and the Decode already on its way stay as they are.
    fn show_queued_keys(&mut self) -> KeyOutcome {
        let mut preedit = self.preedit_text();
        preedit.push_str(&self.queued_display());
        self.action(DocumentActionKind::Update { preedit })
    }

    /// True while keys wait for the host's answer (docs/134).
    #[must_use]
    pub fn has_queued_keys(&self) -> bool {
        !self.queued_keys.is_empty()
    }

    #[must_use]
    pub fn queued_key_count(&self) -> usize {
        self.queued_keys.len()
    }

    fn initial_queued_pinyin_tail(&self) -> QueuedPinyinTail {
        if !self.raw.is_empty() && self.trailing_ascii.is_empty() {
            if self.raw.ends_with('\'') {
                QueuedPinyinTail::Separator
            } else {
                QueuedPinyinTail::Letter
            }
        } else {
            QueuedPinyinTail::None
        }
    }

    /// The queued keys as they are shown after the pinyin: letters and digits as typed, Space as
    /// a space, punctuation as it will be committed.
    #[must_use]
    pub fn queued_display(&self) -> String {
        let (mut double_open, mut single_open) = (self.double_quote_open, self.single_quote_open);
        queued_text(
            self.initial_queued_pinyin_tail(),
            &self.queued_keys,
            &mut double_open,
            &mut single_open,
        )
    }

    /// Takes the queued keys as typed text, advancing the quote pairing as committing them does.
    fn drain_queued_text(&mut self) -> String {
        let tail = self.initial_queued_pinyin_tail();
        let keys = std::mem::take(&mut self.queued_keys);
        queued_text(
            tail,
            &keys,
            &mut self.double_quote_open,
            &mut self.single_quote_open,
        )
    }

    /// Replays the queued keys, oldest first, exactly as if the host had answered at once
    /// (docs/134). It stops at a candidate-picking key that again has to wait for the host.
    /// Letters in a row join the composition through one document action. Returns the actions
    /// in the order they must be applied.
    pub fn replay_queued_keys(&mut self) -> Vec<DocumentAction> {
        let mut actions = Vec::new();
        let mut letters: Option<bool> = None;
        while let Some(&key) = self.queued_keys.front() {
            let composing = matches!(
                self.state,
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting
            );
            if composing && self.awaiting_host_candidates && self.key_picks_candidate(key) {
                break;
            }
            if !matches!(
                self.state,
                ImeState::Idle | ImeState::Composing | ImeState::Candidates | ImeState::Selecting
            ) || self.context_id.is_none()
            {
                self.queued_keys.clear();
                break;
            }
            self.queued_keys.pop_front();
            if self.is_slash_composition() {
                let slash_append = match key {
                    Key::Letter(letter) if letter.is_ascii_alphabetic() => Some(letter),
                    Key::Literal("_") => Some('_'),
                    Key::Literal("-") => Some('-'),
                    Key::Literal(".") if self.slash_accepts_dot() => Some('.'),
                    Key::Digit(digit) | Key::KeypadDigit(digit)
                        if ime_types::is_unicode_hex_slash_query(&self.raw)
                            || ime_types::is_rmb_slash_digit_extensible(&self.raw) =>
                    {
                        char::from_digit(u32::from(digit), 10)
                    }
                    _ => None,
                };
                if let Some(ch) = slash_append
                    && self.raw.len() < MAX_RAW_KEYS
                {
                    letters.get_or_insert(false);
                    self.original_composition.push(ch);
                    self.raw.push(ch);
                    self.bump_generation();
                    self.rebuild_candidates();
                    continue;
                }
            }
            if !self.is_slash_composition()
                && let Key::Letter(letter) = key
                && letter.is_ascii_lowercase()
                && self.trailing_ascii.is_empty()
                && self.raw.len() < MAX_RAW_KEYS
            {
                letters.get_or_insert(self.state == ImeState::Idle);
                self.original_composition.push(letter);
                self.raw.push(letter);
                self.bump_generation();
                self.rebuild_candidates();
                continue;
            }
            if !self.is_slash_composition()
                && key == Key::Literal("'")
                && !self.raw.is_empty()
                && self.trailing_ascii.is_empty()
            {
                if !self.raw.ends_with('\'') && self.raw.len() < MAX_RAW_KEYS {
                    letters.get_or_insert(false);
                    self.original_composition.push('\'');
                    self.raw.push('\'');
                    self.bump_generation();
                    self.rebuild_candidates();
                }
                continue;
            }
            self.flush_replayed_letters(&mut letters, &mut actions);
            // With no composition open these keys would have reached the application as text.
            let outcome = match (self.state, key) {
                (ImeState::Idle, Key::Space) => self.insert_replayed_text(" "),
                (ImeState::Idle, Key::Digit(digit) | Key::KeypadDigit(digit)) => {
                    match char::from_digit(u32::from(digit), 10) {
                        Some(character) => self.insert_replayed_text(&character.to_string()),
                        None => KeyOutcome::Consumed { action: None },
                    }
                }
                _ => self.apply_key(key),
            };
            if let KeyOutcome::Consumed {
                action: Some(action),
            } = outcome
            {
                actions.push(action);
            }
        }
        self.flush_replayed_letters(&mut letters, &mut actions);
        // Keys still waiting stay visible after the composition the last action leaves open.
        if !self.queued_keys.is_empty()
            && let Some(DocumentAction {
                kind: DocumentActionKind::Start { preedit } | DocumentActionKind::Update { preedit },
                ..
            }) = actions.last_mut()
        {
            preedit.push_str(&self.queued_display());
        }
        actions
    }

    fn flush_replayed_letters(
        &mut self,
        letters: &mut Option<bool>,
        actions: &mut Vec<DocumentAction>,
    ) {
        let Some(starts_composition) = letters.take() else {
            return;
        };
        let preedit = self.preedit_text();
        let kind = if starts_composition {
            DocumentActionKind::Start { preedit }
        } else {
            DocumentActionKind::Update { preedit }
        };
        if let KeyOutcome::Consumed {
            action: Some(action),
        } = self.action(kind)
        {
            actions.push(action);
        }
    }

    fn insert_replayed_text(&mut self, text: &str) -> KeyOutcome {
        self.bump_generation();
        self.action(DocumentActionKind::Insert {
            text: text.to_owned(),
        })
    }

    /// Commits a next-word prediction from `ImeState::Idle` without opening an active composition,
    /// advancing `generation` and `OperationSequence` identically to atomic punctuation insertion.
    /// Returns and clears the `(raw_pinyin, candidate_id)` recorded by the most recent whole
    /// composition commit so `ReconvertLastCommit` can reopen it if still valid.
    pub fn take_last_commit_reconvert_source(&mut self) -> Option<(String, Option<CandidateId>)> {
        self.last_commit_reconvert_source.take()
    }

    /// Reopens a previously committed whole pinyin string as an active composition from `Idle`.
    pub fn start_reconvert_composition(&mut self, raw_pinyin: &str) -> Option<DocumentAction> {
        if self.state != ImeState::Idle
            || raw_pinyin.is_empty()
            || raw_pinyin.len() > MAX_RAW_KEYS
            || !raw_pinyin
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'\'')
        {
            return None;
        }
        self.last_commit_reconvert_source = None;
        self.original_composition = raw_pinyin.to_owned();
        self.raw = raw_pinyin.to_owned();
        self.bump_generation();
        self.rebuild_candidates();
        let preedit = self.preedit_text();
        match self.action(DocumentActionKind::Start { preedit }) {
            KeyOutcome::Consumed { action } => action,
            KeyOutcome::PassedThrough => None,
        }
    }

    pub fn insert_predicted_text(&mut self, text: impl Into<String>) -> Option<DocumentAction> {
        if self.state != ImeState::Idle {
            return None;
        }
        let text = text.into();
        if text.is_empty() {
            return None;
        }
        self.bump_generation();
        match self.action(DocumentActionKind::Insert { text }) {
            KeyOutcome::Consumed { action } => action,
            KeyOutcome::PassedThrough => None,
        }
    }

    fn apply_key(&mut self, key: Key) -> KeyOutcome {
        if let Some(outcome) = self.apply_to_held_separator(key) {
            return outcome;
        }
        match (self.state, key) {
            (ImeState::Idle, Key::Letter(letter)) if letter.is_ascii_uppercase() => {
                self.last_commit_reconvert_source = None;
                self.append_inline_ascii(letter, true)
            }
            (ImeState::Idle, Key::Letter(letter)) if letter.is_ascii_lowercase() => {
                self.last_commit_reconvert_source = None;
                self.original_composition.push(letter);
                self.raw.push(letter);
                self.bump_generation();
                self.rebuild_candidates();
                let preedit = self.preedit_text();
                self.action(DocumentActionKind::Start { preedit })
            }
            (ImeState::Idle, Key::SlashLeader) => {
                self.last_commit_reconvert_source = None;
                self.original_composition.push('/');
                self.raw.push('/');
                self.bump_generation();
                self.rebuild_candidates();
                let preedit = self.preedit_text();
                self.action(DocumentActionKind::Start { preedit })
            }
            (ImeState::Idle, Key::Literal(literal)) => {
                self.last_commit_reconvert_source = None;
                if let Some(separator) = digit_separator(literal) {
                    return self.hold_separator(separator);
                }
                let (text, quote) = self.resolve_literal(literal);
                self.bump_generation();
                let outcome = self.action(DocumentActionKind::Insert {
                    text: text.to_owned(),
                });
                self.typed_quote(outcome, quote)
            }
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::SlashLeader,
            ) if self.is_slash_composition() => {
                let text = if self.raw == "/" {
                    if self.full_width_punctuation {
                        "、".to_owned()
                    } else {
                        "/".to_owned()
                    }
                } else {
                    let has_real_candidate = self.state == ImeState::Selecting
                        && self
                            .candidates
                            .as_ref()
                            .filter(|snapshot| !snapshot.carried_prefix())
                            .is_some_and(|snapshot| {
                                let selected = snapshot.selected();
                                selected.source() != CandidateSource::Fallback
                                    && selected.consumed_input_bytes() == self.raw.len()
                            });
                    if has_real_candidate {
                        let mut text = self.selected_or_preedit_text();
                        text.push_str(if self.full_width_punctuation { "、" } else { "/" });
                        text
                    } else {
                        format!("{}/", self.preedit_text())
                    }
                };
                self.converted.clear();
                self.raw.clear();
                self.trailing_ascii.clear();
                self.original_composition.clear();
                self.clear_candidates();
                self.state = self.resting_state();
                self.bump_generation();
                self.action(DocumentActionKind::Commit { text })
            }
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::Letter(letter),
            ) if self.is_slash_composition() && letter.is_ascii_alphabetic() => {
                if ime_types::is_unicode_hex_slash_query(&self.raw)
                    && self.raw.len() >= 8
                    && letter.is_ascii_hexdigit()
                {
                    return KeyOutcome::Consumed { action: None };
                }
                if self.raw.len() >= MAX_RAW_KEYS {
                    return KeyOutcome::Consumed { action: None };
                }
                self.original_composition.push(letter);
                self.raw.push(letter);
                self.bump_generation();
                self.rebuild_candidates();
                let preedit = self.preedit_text();
                self.action(DocumentActionKind::Update { preedit })
            }
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::Literal(lit @ ("_" | "-" | ".")),
            ) if self.is_slash_composition()
                && (*lit != *"." || self.slash_accepts_dot()) =>
            {
                if self.raw.len() >= MAX_RAW_KEYS {
                    return KeyOutcome::Consumed { action: None };
                }
                let ch = lit.as_bytes()[0] as char;
                self.original_composition.push(ch);
                self.raw.push(ch);
                self.bump_generation();
                self.rebuild_candidates();
                let preedit = self.preedit_text();
                self.action(DocumentActionKind::Update { preedit })
            }
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::KeypadDigit(digit),
            ) if self.is_slash_composition() => {
                if (ime_types::is_unicode_hex_slash_query(&self.raw) && self.raw.len() >= 8)
                    || (self.is_rmb_slash_composition()
                        && !ime_types::is_rmb_slash_digit_extensible(&self.raw))
                {
                    return KeyOutcome::Consumed { action: None };
                }
                let Some(ch) = char::from_digit(u32::from(digit), 10) else {
                    return KeyOutcome::Consumed { action: None };
                };
                if self.raw.len() >= MAX_RAW_KEYS {
                    return KeyOutcome::Consumed { action: None };
                }
                self.original_composition.push(ch);
                self.raw.push(ch);
                self.bump_generation();
                self.rebuild_candidates();
                let preedit = self.preedit_text();
                self.action(DocumentActionKind::Update { preedit })
            }
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::Digit(digit),
            ) if self.is_slash_composition() => {
                if !self.slash_digit_extends_query()
                    && self.digit_selects_candidate(digit)
                    && self
                        .candidates
                        .as_mut()
                        .is_some_and(|snapshot| snapshot.select_page_slot(usize::from(digit - 1)))
                {
                    return self
                        .apply_selected_candidate()
                        .unwrap_or(KeyOutcome::Consumed { action: None });
                }
                if (ime_types::is_unicode_hex_slash_query(&self.raw) && self.raw.len() >= 8)
                    || (self.is_rmb_slash_composition()
                        && !ime_types::is_rmb_slash_digit_extensible(&self.raw))
                {
                    return KeyOutcome::Consumed { action: None };
                }
                let Some(ch) = char::from_digit(u32::from(digit), 10) else {
                    return KeyOutcome::Consumed { action: None };
                };
                if self.raw.len() >= MAX_RAW_KEYS {
                    return KeyOutcome::Consumed { action: None };
                }
                self.original_composition.push(ch);
                self.raw.push(ch);
                self.bump_generation();
                self.rebuild_candidates();
                let preedit = self.preedit_text();
                self.action(DocumentActionKind::Update { preedit })
            }
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::Letter(letter),
            ) if letter.is_ascii_uppercase() => self.append_inline_ascii(letter, false),
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::Letter(letter),
            ) if letter.is_ascii_lowercase() => {
                if !self.trailing_ascii.is_empty() {
                    // Pinyin after an explicit ASCII span starts the next island. Only now is the
                    // island before it locked, with the candidate chosen while the span was known.
                    if self.converted.chars().filter(char::is_ascii).count() >= MAX_RAW_KEYS {
                        return KeyOutcome::Consumed { action: None };
                    }
                    self.converted = self.selected_or_preedit_text();
                    self.raw.clear();
                    self.trailing_ascii.clear();
                } else if self.raw.len() >= MAX_RAW_KEYS {
                    return KeyOutcome::Consumed { action: None };
                }
                self.original_composition.push(letter);
                self.raw.push(letter);
                self.bump_generation();
                self.rebuild_candidates();
                let preedit = self.preedit_text();
                self.action(DocumentActionKind::Update { preedit })
            }
            (ImeState::Composing | ImeState::Candidates | ImeState::Selecting, Key::Backspace)
                if !self.trailing_ascii.is_empty() =>
            {
                self.trailing_ascii.pop();
                self.original_composition.pop();
                self.bump_generation();
                if self.trailing_ascii.is_empty()
                    && self.raw.len() == 1
                    && ime_types::is_pinyin_consonant_initial(self.raw.as_bytes()[0])
                {
                    self.rebuild_candidates();
                } else {
                    self.reissue_candidates();
                }
                let preedit = self.preedit_text();
                self.action(DocumentActionKind::Update { preedit })
            }
            (ImeState::Composing | ImeState::Candidates | ImeState::Selecting, Key::Backspace) => {
                if self.raw.pop().is_some() {
                    self.original_composition.pop();
                } else if let Some(removed) = self.converted.pop() {
                    if removed.is_ascii() {
                        self.original_composition.pop();
                    } else {
                        // Prefix selection can collapse several pinyin letters into one Han
                        // character. Once the user edits inside that converted prefix, fall back
                        // to the exact remaining preedit rather than retaining stale source keys.
                        self.original_composition = self.preedit_text();
                    }
                }
                self.bump_generation();
                if self.raw.is_empty() && self.converted.is_empty() {
                    self.original_composition.clear();
                    self.state = ImeState::Idle;
                    self.clear_candidates();
                    self.action(DocumentActionKind::Cancel)
                } else {
                    if self.raw.is_empty() {
                        self.clear_candidates();
                        self.state = ImeState::Composing;
                    } else {
                        self.rebuild_candidates();
                    }
                    let preedit = self.preedit_text();
                    self.action(DocumentActionKind::Update { preedit })
                }
            }
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::KeypadDigit(digit),
            ) => self.append_typed_digit(digit),
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::Digit(digit),
            ) if !self.digit_selects_candidate(digit) => self.append_typed_digit(digit),
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::Literal("'"),
            ) if self.accepts_syllable_separator() => {
                if self.raw.ends_with('\'') || self.raw.len() >= MAX_RAW_KEYS {
                    return KeyOutcome::Consumed { action: None };
                }
                self.original_composition.push('\'');
                self.raw.push('\'');
                self.bump_generation();
                self.rebuild_candidates();
                let preedit = self.preedit_text();
                self.action(DocumentActionKind::Update { preedit })
            }
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::Space | Key::Literal(_) | Key::Digit(_),
            ) if self.awaiting_host_candidates => {
                // Keep the composition: committing now could only give the raw pinyin or a
                // carried row for shorter input. Enter still commits the letters as typed.
                KeyOutcome::Consumed { action: None }
            }
            (ImeState::Composing | ImeState::Candidates | ImeState::Selecting, Key::Escape) => {
                self.converted.clear();
                self.raw.clear();
                self.trailing_ascii.clear();
                self.original_composition.clear();
                self.clear_candidates();
                self.state = ImeState::Idle;
                self.bump_generation();
                self.action(DocumentActionKind::Cancel)
            }
            (ImeState::Composing | ImeState::Candidates | ImeState::Selecting, Key::Space) => {
                if self.candidates.is_some() {
                    return self
                        .apply_selected_candidate()
                        .unwrap_or(KeyOutcome::Consumed { action: None });
                }
                let text = self.preedit_text();
                self.converted.clear();
                self.raw.clear();
                self.trailing_ascii.clear();
                self.original_composition.clear();
                self.clear_candidates();
                self.state = ImeState::Idle;
                self.bump_generation();
                self.action(DocumentActionKind::Commit { text })
            }
            (ImeState::Composing | ImeState::Candidates | ImeState::Selecting, Key::Enter) => {
                let text = self.preedit_text();
                self.converted.clear();
                self.raw.clear();
                self.trailing_ascii.clear();
                self.original_composition.clear();
                self.clear_candidates();
                self.state = ImeState::Idle;
                self.bump_generation();
                self.action(DocumentActionKind::Commit { text })
            }
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::Literal(literal),
            ) => {
                let mut text = if (self.is_lone_consonant_preview()
                    || (self.awaiting_host_candidates && self.is_lone_consonant_unselected_input()))
                    && ime_types::is_ascii_code_operator_literal(literal)
                {
                    self.preedit_text()
                } else {
                    self.selected_or_preedit_text()
                };
                let (resolved, quote) = self.resolve_literal(literal);
                text.push_str(resolved);
                self.converted.clear();
                self.raw.clear();
                self.trailing_ascii.clear();
                self.original_composition.clear();
                self.clear_candidates();
                self.state = self.resting_state();
                self.bump_generation();
                let outcome = self.action(DocumentActionKind::Commit { text });
                self.typed_quote(outcome, quote)
            }
            (ImeState::Candidates | ImeState::Selecting, Key::Tab) => {
                if !self.awaiting_host_candidates
                    && let Some(snapshot) = self.candidates.as_mut()
                {
                    snapshot.move_selection(1);
                    self.state = ImeState::Selecting;
                }
                KeyOutcome::Consumed { action: None }
            }
            (ImeState::Candidates | ImeState::Selecting, Key::ArrowUp) => {
                if !self.awaiting_host_candidates
                    && let Some(snapshot) = self.candidates.as_mut()
                {
                    if self.horizontal_candidates {
                        snapshot.move_page(-1);
                    } else {
                        snapshot.move_selection(-1);
                    }
                    self.state = ImeState::Selecting;
                }
                KeyOutcome::Consumed { action: None }
            }
            (ImeState::Candidates | ImeState::Selecting, Key::ArrowDown) => {
                if !self.awaiting_host_candidates
                    && let Some(snapshot) = self.candidates.as_mut()
                {
                    if self.horizontal_candidates {
                        snapshot.move_page(1);
                    } else {
                        snapshot.move_selection(1);
                    }
                    self.state = ImeState::Selecting;
                }
                KeyOutcome::Consumed { action: None }
            }
            (ImeState::Candidates | ImeState::Selecting, Key::ArrowLeft)
                if self.horizontal_candidates =>
            {
                if !self.awaiting_host_candidates
                    && let Some(snapshot) = self.candidates.as_mut()
                {
                    snapshot.move_selection(-1);
                    self.state = ImeState::Selecting;
                }
                KeyOutcome::Consumed { action: None }
            }
            (ImeState::Candidates | ImeState::Selecting, Key::ArrowRight)
                if self.horizontal_candidates =>
            {
                if !self.awaiting_host_candidates
                    && let Some(snapshot) = self.candidates.as_mut()
                {
                    snapshot.move_selection(1);
                    self.state = ImeState::Selecting;
                }
                KeyOutcome::Consumed { action: None }
            }
            (ImeState::Composing | ImeState::Candidates | ImeState::Selecting, Key::PageUp) => {
                if !self.awaiting_host_candidates
                    && let Some(snapshot) = self.candidates.as_mut()
                {
                    snapshot.move_page(-1);
                    self.state = ImeState::Selecting;
                }
                KeyOutcome::Consumed { action: None }
            }
            (ImeState::Composing | ImeState::Candidates | ImeState::Selecting, Key::PageDown) => {
                if !self.awaiting_host_candidates
                    && let Some(snapshot) = self.candidates.as_mut()
                {
                    snapshot.move_page(1);
                    self.state = ImeState::Selecting;
                }
                KeyOutcome::Consumed { action: None }
            }
            (
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting,
                Key::Digit(digit),
            ) => {
                let selected = self
                    .candidates
                    .as_mut()
                    .is_some_and(|snapshot| snapshot.select_page_slot(usize::from(digit - 1)));
                if !selected {
                    return self.append_typed_digit(digit);
                }
                self.apply_selected_candidate()
                    .unwrap_or(KeyOutcome::Consumed { action: None })
            }
            _ => KeyOutcome::PassedThrough,
        }
    }

    #[must_use]
    pub fn test_key_up(&self, identity: KeyIdentity) -> bool {
        key_bit(identity).is_some_and(|(word, mask)| self.eaten_keydowns[word] & mask != 0)
    }

    pub fn handle_key_up(&mut self, identity: KeyIdentity) -> KeyOutcome {
        let Some((word, mask)) = key_bit(identity) else {
            return KeyOutcome::PassedThrough;
        };
        if self.eaten_keydowns[word] & mask == 0 {
            return KeyOutcome::PassedThrough;
        }
        self.eaten_keydowns[word] &= !mask;
        KeyOutcome::Consumed { action: None }
    }

    pub fn acknowledge_action(&mut self, action: &DocumentAction) -> ActionAck {
        let validation = self.validate_action(action);
        if validation == ActionAck::SequenceViolation {
            self.enter_fault(FaultLevel::Service, FaultReason::SequenceViolation);
            return validation;
        }
        if validation == ActionAck::StaleContext {
            return validation;
        }
        self.last_applied_sequence = action.operation_sequence;
        ActionAck::Applied
    }

    pub fn enter_fault(&mut self, level: FaultLevel, reason: FaultReason) {
        self.last_fault = Some(reason);
        self.bump_generation();
        self.converted.clear();
        self.raw.clear();
        self.trailing_ascii.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.queued_keys.clear();
        self.eaten_keydowns.fill(0);

        match level {
            FaultLevel::TransientAction => {
                self.bump_epoch();
                self.state = if self.context_id.is_some() {
                    self.resting_state()
                } else {
                    ImeState::Faulted
                };
            }
            FaultLevel::Context => {
                self.faulted_context = self.context_id;
                self.bump_epoch();
                self.state = ImeState::Faulted;
            }
            FaultLevel::Service => {
                self.faulted_context = self.context_id;
                self.bump_epoch();
                self.state = ImeState::Inert;
            }
        }
    }

    pub fn try_recover(&mut self, new_context: ContextId) -> RecoveryResult {
        if self.state != ImeState::Faulted {
            return RecoveryResult::NotFaulted;
        }
        if self.recovery_attempted {
            self.enter_fault(FaultLevel::Service, FaultReason::RecoveryFailed);
            return RecoveryResult::EnteredInert;
        }
        if self.faulted_context == Some(new_context) {
            return RecoveryResult::RefusedSameContext;
        }

        self.recovery_attempted = true;
        self.bump_epoch();
        self.bump_generation();
        self.context_id = Some(new_context);
        self.state = self.resting_state();
        self.converted.clear();
        self.raw.clear();
        self.trailing_ascii.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.queued_keys.clear();
        self.reset_quote_pairing();
        RecoveryResult::Recovered
    }

    pub fn recovery_failed(&mut self) {
        self.enter_fault(FaultLevel::Service, FaultReason::RecoveryFailed);
    }

    /// 宿主主动终止 composition。旧文档动作随 epoch 失效，不补写旧输入。
    pub fn composition_terminated_by_host(&mut self) {
        if matches!(self.state, ImeState::Disabled | ImeState::Inert) {
            return;
        }
        self.bump_epoch();
        self.bump_generation();
        self.converted.clear();
        self.raw.clear();
        self.trailing_ascii.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.queued_keys.clear();
        self.eaten_keydowns.fill(0);
        self.state = if self.context_id.is_some() {
            self.resting_state()
        } else {
            ImeState::Faulted
        };
        self.last_fault = Some(FaultReason::HostTerminatedComposition);
    }

    #[must_use]
    pub fn validate_action(&self, action: &DocumentAction) -> ActionAck {
        if self.context_id != Some(action.context_id) || self.context_epoch != action.context_epoch
        {
            return ActionAck::StaleContext;
        }
        let expected = self.last_applied_sequence.0.saturating_add(1);
        if action.operation_sequence.0 != expected {
            return ActionAck::SequenceViolation;
        }
        ActionAck::Applied
    }

    fn preedit_text(&self) -> String {
        let mut text = String::with_capacity(
            self.converted.len() + self.raw.len() + self.trailing_ascii.len(),
        );
        text.push_str(&self.converted);
        text.push_str(&self.raw);
        text.push_str(&self.trailing_ascii);
        text
    }

    fn selected_or_preedit_text(&self) -> String {
        let Some(snapshot) = self
            .candidates
            .as_ref()
            .filter(|snapshot| !snapshot.carried_prefix())
        else {
            return self.preedit_text();
        };
        let selected = snapshot.selected();
        if selected.consumed_input_bytes() != self.raw.len() {
            return self.preedit_text();
        }
        let mut text = self.converted.clone();
        text.push_str(selected.text());
        text.push_str(&self.trailing_ascii);
        text
    }

    /// The text a punctuation literal puts in, and the quote mark it is when it is one. The
    /// action that carries the text then records the mark with `typed_quote`.
    fn resolve_literal(&mut self, literal: &'static str) -> (&'static str, Option<Quote>) {
        match literal {
            "\"" => {
                let resolved = if self.double_quote_open { "“" } else { "”" };
                self.double_quote_open = !self.double_quote_open;
                (resolved, Some(Quote::Double))
            }
            "'" => {
                let resolved = if self.single_quote_open { "‘" } else { "’" };
                self.single_quote_open = !self.single_quote_open;
                (resolved, Some(Quote::Single))
            }
            _ => (literal, None),
        }
    }

    /// Records that the action just made ends with this quote mark (docs/157). Every action
    /// clears the record first, so it lasts only until the IME changes the document again.
    fn typed_quote(&mut self, outcome: KeyOutcome, quote: Option<Quote>) -> KeyOutcome {
        if matches!(outcome, KeyOutcome::Consumed { action: Some(_) }) {
            self.quote_just_typed = quote;
        }
        outcome
    }

    /// Holds a half-width separator typed right after a digit as the whole composition
    /// (docs/157). A digit or a space after it commits it as it is, other punctuation commits it
    /// before that mark, pinyin goes on after it, and the same key again gives the full-width
    /// mark instead.
    fn hold_separator(&mut self, separator: (&'static str, &'static str)) -> KeyOutcome {
        let (half, _) = separator;
        self.converted.push_str(half);
        self.original_composition.push_str(half);
        self.pending_separator = Some(separator);
        self.clear_candidates();
        self.state = ImeState::Composing;
        self.bump_generation();
        self.action(DocumentActionKind::Start {
            preedit: half.to_owned(),
        })
    }

    /// The separator `hold_separator` holds, while it is still all the composition is.
    fn held_separator(&self) -> Option<(&'static str, &'static str)> {
        self.pending_separator.filter(|(half, _)| {
            self.state == ImeState::Composing
                && self.raw.is_empty()
                && self.trailing_ascii.is_empty()
                && self.converted == *half
        })
    }

    /// The keys that treat a held separator differently from any other composition. Enter,
    /// Backspace, Escape, letters and other punctuation act on it as on any composition.
    fn apply_to_held_separator(&mut self, key: Key) -> Option<KeyOutcome> {
        let (half, full) = self.held_separator()?;
        let text = match key {
            Key::Literal(literal) if literal == full => full.to_owned(),
            Key::Digit(digit) | Key::KeypadDigit(digit) => {
                let mut text = half.to_owned();
                text.push(char::from_digit(u32::from(digit), 10)?);
                text
            }
            Key::Space => format!("{half} "),
            _ => return None,
        };
        self.converted.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.pending_separator = None;
        self.state = self.resting_state();
        self.bump_generation();
        Some(self.action(DocumentActionKind::Commit { text }))
    }

    /// Returns the locked composition prefix when it contains an explicitly typed uppercase
    /// ASCII or digit span. The prefix remains part of the same TSF composition, but is never
    /// sent to the pinyin decoder as phonetic input.
    #[must_use]
    pub fn mixed_ascii_prefix(&self) -> Option<&str> {
        self.converted
            .chars()
            .any(|character| character.is_ascii_uppercase() || character.is_ascii_digit())
            .then_some(self.converted.as_str())
    }

    /// Explicit uppercase ASCII or digits typed after the unconverted pinyin. Candidates still
    /// cover only the pinyin; a whole-input candidate is committed followed by this text.
    #[must_use]
    pub fn trailing_ascii(&self) -> &str {
        &self.trailing_ascii
    }

    /// A digit picks a candidate only when it names a real conversion on the current page. The
    /// raw-pinyin placeholder is what Enter already commits, so over it, past the last row, or
    /// right after another typed digit, the digit is text. While the host has not answered, any
    /// slot may still fill.
    #[must_use]
    pub fn is_lone_consonant_preview(&self) -> bool {
        self.raw.len() == 1
            && ime_types::is_pinyin_consonant_initial(self.raw.as_bytes()[0])
            && self.trailing_ascii.is_empty()
            && self.state != ImeState::Selecting
            && self
                .candidates
                .as_ref()
                .is_some_and(CandidateSnapshot::single_initial_preview)
    }

    #[must_use]
    pub fn is_lone_consonant_unselected_input(&self) -> bool {
        self.raw.len() == 1
            && ime_types::is_pinyin_consonant_initial(self.raw.as_bytes()[0])
            && self.trailing_ascii.is_empty()
            && self.state != ImeState::Selecting
            && !self.candidates.as_ref().is_some_and(|snapshot| {
                !snapshot.single_initial_preview()
                    && snapshot
                        .entries()
                        .first()
                        .is_some_and(|entry| entry.source() != CandidateSource::Fallback)
            })
    }

    pub fn slash_accepts_dot(&self) -> bool {
        if !self.is_slash_composition() {
            return false;
        }
        let bytes = self.raw.as_bytes();
        bytes.len() >= 5
            && bytes[..4].eq_ignore_ascii_case(b"/rmb")
            && !bytes[4..].contains(&b'.')
            && (1..=12).contains(&(bytes.len() - 4))
            && bytes[4..].iter().all(u8::is_ascii_digit)
    }

    fn is_rmb_slash_composition(&self) -> bool {
        let bytes = self.raw.as_bytes();
        bytes.len() >= 4 && bytes[..4].eq_ignore_ascii_case(b"/rmb")
    }

    fn slash_digit_extends_query(&self) -> bool {
        if !self.is_slash_composition() {
            return false;
        }
        if ime_types::is_unicode_hex_slash_query(&self.raw) {
            return self.raw.len() < 8;
        }
        if ime_types::is_rmb_slash_digit_extensible(&self.raw) {
            return true;
        }
        if self.state == ImeState::Selecting
            || self
                .candidates
                .as_ref()
                .is_some_and(|snapshot| snapshot.page_start() > 0)
        {
            return false;
        }
        self.raw == "/"
            || self
                .candidates
                .as_ref()
                .is_some_and(CandidateSnapshot::slash_digit_continuation)
    }

    fn digit_selects_candidate(&self, digit: u8) -> bool {
        let allow_after_digit = self.is_slash_composition()
            && (self.state == ImeState::Selecting
                || (ime_types::is_unicode_hex_slash_query(&self.raw) && self.raw.len() == 8)
                || (ime_types::is_rmb_slash_query(&self.raw)
                    && !ime_types::is_rmb_slash_digit_extensible(&self.raw)));
        if !(1..=9).contains(&digit) || (!allow_after_digit && self.composition_ends_with_digit()) {
            return false;
        }
        if self.awaiting_host_candidates {
            return true;
        }
        if self.is_lone_consonant_preview() {
            return false;
        }
        self.candidates
            .as_ref()
            .filter(|snapshot| {
                !snapshot.carried_prefix() && usize::from(digit) <= snapshot.page_size()
            })
            .and_then(|snapshot| {
                snapshot
                    .entries()
                    .get(snapshot.page_start() + usize::from(digit - 1))
            })
            .is_some_and(|entry| entry.source() != CandidateSource::Fallback)
    }

    /// Whether the open composition ends with a typed ASCII digit, which is also what a
    /// punctuation key would commit in front of its mark. Always false with no composition.
    #[must_use]
    pub fn composition_ends_with_digit(&self) -> bool {
        self.trailing_ascii
            .chars()
            .next_back()
            .or_else(|| self.raw.chars().next_back())
            .or_else(|| self.converted.chars().next_back())
            .is_some_and(|character| character.is_ascii_digit())
    }

    fn append_typed_digit(&mut self, digit: u8) -> KeyOutcome {
        match char::from_digit(u32::from(digit), 10) {
            Some(character) => self.append_inline_ascii(character, false),
            None => KeyOutcome::Consumed { action: None },
        }
    }

    fn append_inline_ascii(&mut self, literal: char, starts_composition: bool) -> KeyOutcome {
        debug_assert!(literal.is_ascii_uppercase() || literal.is_ascii_digit());
        if !self.raw.is_empty() {
            // Keep the pinyin island open: its candidates stay selectable by digit or Space and
            // are ranked together with the ASCII that follows it.
            if self.trailing_ascii.len() >= MAX_RAW_KEYS {
                return KeyOutcome::Consumed { action: None };
            }
            let drop_preview = self.is_lone_consonant_preview()
                || (self.awaiting_host_candidates && self.is_lone_consonant_unselected_input());
            self.original_composition.push(literal);
            self.trailing_ascii.push(literal);
            self.bump_generation();
            if drop_preview {
                self.reset_lone_consonant_to_raw_fallback();
            } else {
                self.reissue_candidates();
            }
            let preedit = self.preedit_text();
            return self.action(DocumentActionKind::Update { preedit });
        }
        if self.converted.chars().filter(char::is_ascii).count() >= MAX_RAW_KEYS {
            return KeyOutcome::Consumed { action: None };
        }

        self.original_composition.push(literal);
        self.converted.push(literal);
        self.clear_candidates();
        self.state = ImeState::Composing;
        self.bump_generation();
        let preedit = self.preedit_text();
        if starts_composition {
            self.action(DocumentActionKind::Start { preedit })
        } else {
            self.action(DocumentActionKind::Update { preedit })
        }
    }

    const fn resting_state(&self) -> ImeState {
        match self.input_mode {
            InputMode::Chinese => ImeState::Idle,
            InputMode::Direct => ImeState::Direct,
        }
    }

    fn apply_selected_candidate(&mut self) -> Option<KeyOutcome> {
        if self
            .candidates
            .as_ref()
            .is_some_and(CandidateSnapshot::carried_prefix)
        {
            return None;
        }
        let (candidate_id, candidate_text, consumed_input_bytes, candidate_source) = {
            let selected = self.candidates.as_ref()?.selected();
            (
                selected.id(),
                selected.text().to_owned(),
                selected.consumed_input_bytes(),
                selected.source(),
            )
        };
        if consumed_input_bytes == 0 || consumed_input_bytes > self.raw.len() {
            return None;
        }

        if consumed_input_bytes < self.raw.len() {
            self.converted.push_str(&candidate_text);
            self.raw.drain(..consumed_input_bytes);
            self.bump_generation();
            self.rebuild_candidates();
            let preedit = self.preedit_text();
            let kind = DocumentActionKind::Update { preedit };
            return Some(if candidate_source == CandidateSource::Fallback {
                self.action(kind)
            } else {
                self.selected_action(kind, candidate_id)
            });
        }

        self.last_commit_reconvert_source = (self.converted.is_empty()
            && self.trailing_ascii.is_empty()
            && !self.raw.is_empty()
            && !self.raw.starts_with('/')
            && candidate_source != CandidateSource::Fallback)
            .then(|| (self.raw.clone(), Some(candidate_id)));

        let mut text = std::mem::take(&mut self.converted);
        text.push_str(&candidate_text);
        text.push_str(&self.trailing_ascii);
        self.raw.clear();
        self.trailing_ascii.clear();
        self.original_composition.clear();
        self.clear_candidates();
        self.state = self.resting_state();
        self.bump_generation();
        let kind = DocumentActionKind::Commit { text };
        Some(if candidate_source == CandidateSource::Fallback {
            self.action(kind)
        } else {
            self.selected_action(kind, candidate_id)
        })
    }

    fn action(&mut self, kind: DocumentActionKind) -> KeyOutcome {
        self.action_with_selection(kind, None)
    }

    fn selected_action(
        &mut self,
        kind: DocumentActionKind,
        candidate_id: CandidateId,
    ) -> KeyOutcome {
        self.action_with_selection(kind, Some(candidate_id))
    }

    fn action_with_selection(
        &mut self,
        kind: DocumentActionKind,
        selected_candidate_id: Option<CandidateId>,
    ) -> KeyOutcome {
        let Some(context_id) = self.context_id else {
            self.enter_fault(FaultLevel::Service, FaultReason::ContextDisconnected);
            return KeyOutcome::PassedThrough;
        };
        // Whatever this action puts in comes after the last quote mark (docs/157).
        self.quote_just_typed = None;
        self.next_operation_sequence.0 = self.next_operation_sequence.0.saturating_add(1);
        KeyOutcome::Consumed {
            action: Some(DocumentAction {
                context_id,
                context_epoch: self.context_epoch,
                operation_sequence: self.next_operation_sequence,
                generation: self.generation,
                selected_candidate_id,
                kind,
            }),
        }
    }

    fn mark_key_down(&mut self, identity: KeyIdentity) {
        if let Some((word, mask)) = key_bit(identity) {
            self.eaten_keydowns[word] |= mask;
        }
    }

    fn rebuild_candidates(&mut self) {
        let Some(context_id) = self.context_id else {
            self.clear_candidates();
            self.state = ImeState::Composing;
            return;
        };
        // Navigation and host selection mutate the live snapshot revision directly. Carry that
        // value forward before creating the next generation so a page interaction followed by a
        // prefix conversion can never reuse the revision still painted by the candidate UI.
        if let Some(current) = self.candidates.as_ref() {
            self.next_candidate_revision = self.next_candidate_revision.max(current.revision());
        }
        self.next_candidate_revision = self.next_candidate_revision.saturating_add(1);
        let bridge_fallback = self
            .system_lexicon
            .is_none()
            .then(|| self.bridge_fallback_snapshot(context_id))
            .flatten();
        let system_lexicon = self.system_lexicon.clone();
        let system_candidates = system_lexicon.as_deref().and_then(|lexicon| {
            candidates::system_snapshot(
                lexicon,
                &mut self.incremental_decoder,
                &self.raw,
                candidates::SnapshotContext {
                    context_id,
                    context_epoch: self.context_epoch,
                    generation: self.generation,
                    revision: self.next_candidate_revision,
                    tolerance_policy: self.tolerance_policy,
                },
            )
        });
        self.clear_candidates();
        if let Some(system_candidates) = system_candidates {
            self.candidates = Some(system_candidates.snapshot);
            self.whole_candidate_pool = system_candidates.whole_pool;
            self.visible_whole_candidate_count = system_candidates.visible_whole_count;
        }
        if self.candidates.is_none() && self.fixture_candidates {
            self.candidates = candidates::fixture_snapshot(
                &self.raw,
                context_id,
                self.context_epoch,
                self.generation,
                self.next_candidate_revision,
            );
        }
        if self.candidates.is_none() {
            self.awaiting_host_candidates = bridge_fallback.is_some() && !self.fixture_candidates;
            self.candidates = bridge_fallback;
        }
        self.state = if self.candidates.is_some() {
            ImeState::Candidates
        } else {
            ImeState::Composing
        };
    }

    fn bridge_fallback_snapshot(&self, context_id: ContextId) -> Option<CandidateSnapshot> {
        let mut entries = if self.raw.starts_with('/')
            || self
                .candidates
                .as_ref()
                .is_some_and(CandidateSnapshot::single_initial_preview)
        {
            Vec::new()
        } else {
            self.candidates
                .as_ref()
                .into_iter()
                .flat_map(CandidateSnapshot::entries)
                .filter(|entry| {
                    entry.source() != CandidateSource::Fallback
                        && entry.annotation().is_none()
                        && entry.consumed_input_bytes() > 0
                        && entry.consumed_input_bytes() <= self.raw.len()
                        && entry
                            .reading()
                            .is_some_and(|reading| ime_lexicon::pinyin_is_raw_prefix(reading, &self.raw))
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        let carried_prefix = !entries.is_empty();
        if entries.is_empty() {
            entries.push(
                CandidateEntry::new(
                    RAW_FALLBACK_CANDIDATE_ID,
                    self.raw.clone(),
                    Some(self.raw.clone()),
                    self.raw.len(),
                    CandidateSource::Fallback,
                    -1_000_000.0,
                    Some("原始拼音".to_owned()),
                )
                .ok()?,
            );
        }
        let selected_id = entries.first()?.id();
        let snapshot = CandidateSnapshot::new(
            context_id,
            self.context_epoch,
            self.generation,
            self.next_candidate_revision,
            entries,
            selected_id,
            0,
            self.candidate_page_size,
            false,
        )
        .ok()?;
        Some(if carried_prefix {
            snapshot.as_carried_prefix()
        } else {
            snapshot
        })
    }

    /// Re-issues the current candidates for a new generation after a change that does not touch
    /// the pinyin (the trailing ASCII). Rows, selection and page stay; the fresh revision lets the
    /// UI repaint them while a stale click on the earlier rows cannot select.
    fn reissue_candidates(&mut self) {
        let Some(current) = self.candidates.as_ref() else {
            return;
        };
        self.next_candidate_revision = self
            .next_candidate_revision
            .max(current.revision())
            .saturating_add(1);
        let Ok(mut snapshot) = CandidateSnapshot::new(
            current.context_id(),
            current.context_epoch(),
            self.generation,
            self.next_candidate_revision,
            current.entries().to_vec(),
            current.selected_id(),
            current.page_start(),
            current.page_size(),
            current.interaction_locked(),
        ) else {
            return;
        };
        if current.single_initial_preview() {
            snapshot = snapshot.as_single_initial_preview();
        }
        self.candidates = Some(if current.carried_prefix() {
            snapshot.as_carried_prefix()
        } else {
            snapshot
        });
    }

    fn reset_lone_consonant_to_raw_fallback(&mut self) {
        self.awaiting_host_candidates = false;
        let Some(context_id) = self.context_id else {
            self.candidates = None;
            self.state = ImeState::Composing;
            return;
        };
        let current_revision = self
            .candidates
            .as_ref()
            .map_or(0, CandidateSnapshot::revision);
        self.next_candidate_revision = self
            .next_candidate_revision
            .max(current_revision)
            .saturating_add(1);
        let Ok(entry) = CandidateEntry::new(
            RAW_FALLBACK_CANDIDATE_ID,
            self.raw.clone(),
            Some(self.raw.clone()),
            self.raw.len(),
            CandidateSource::Fallback,
            -1_000_000.0,
            Some("原始拼音".to_owned()),
        ) else {
            self.candidates = None;
            self.state = ImeState::Composing;
            return;
        };
        self.candidates = CandidateSnapshot::new(
            context_id,
            self.context_epoch,
            self.generation,
            self.next_candidate_revision,
            vec![entry],
            RAW_FALLBACK_CANDIDATE_ID,
            0,
            self.candidate_page_size,
            false,
        )
        .ok();
        self.state = if self.candidates.is_some() {
            ImeState::Candidates
        } else {
            ImeState::Composing
        };
    }

    fn clear_candidates(&mut self) {
        self.candidates = None;
        self.awaiting_host_candidates = false;
        self.whole_candidate_pool = None;
        self.visible_whole_candidate_count = 0;
        self.latest_rank_request_id = None;
        if self.raw.is_empty() {
            self.incremental_decoder.reset();
        }
        if self.raw.is_empty() && self.converted.is_empty() && self.trailing_ascii.is_empty() {
            if let Some(horizontal) = self.pending_horizontal_candidates.take() {
                self.horizontal_candidates = horizontal;
            }
        }
    }

    fn bump_epoch(&mut self) {
        self.context_epoch.0 = self.context_epoch.0.saturating_add(1);
        self.next_operation_sequence = OperationSequence(0);
        self.last_applied_sequence = OperationSequence(0);
    }

    fn bump_generation(&mut self) {
        self.generation.0 = self.generation.0.saturating_add(1);
    }
}

#[must_use]
pub fn probe_conversion(raw: &str) -> Option<&'static str> {
    match raw {
        "nihao" => Some("你好"),
        "zhongwen" => Some("中文"),
        _ => None,
    }
}

/// Queued keys as text (docs/134). Quotes alternate as they would when committed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum QueuedPinyinTail {
    None,
    Letter,
    Separator,
}

fn queued_text(
    mut tail: QueuedPinyinTail,
    keys: &VecDeque<Key>,
    double_open: &mut bool,
    single_open: &mut bool,
) -> String {
    let mut text = String::new();
    for key in keys {
        match *key {
            Key::Letter(letter) => {
                text.push(letter);
                tail = if letter.is_ascii_lowercase() {
                    QueuedPinyinTail::Letter
                } else {
                    QueuedPinyinTail::None
                };
            }
            Key::Space => {
                text.push(' ');
                tail = QueuedPinyinTail::None;
            }
            Key::SlashLeader => {
                text.push('/');
                tail = QueuedPinyinTail::None;
            }
            Key::Digit(digit) | Key::KeypadDigit(digit) => {
                if let Some(character) = char::from_digit(u32::from(digit), 10) {
                    text.push(character);
                }
                tail = QueuedPinyinTail::None;
            }
            Key::Literal("\"") => {
                text.push(if *double_open { '“' } else { '”' });
                *double_open = !*double_open;
                tail = QueuedPinyinTail::None;
            }
            Key::Literal("'") => match tail {
                QueuedPinyinTail::Letter => {
                    text.push('\'');
                    tail = QueuedPinyinTail::Separator;
                }
                QueuedPinyinTail::Separator => {}
                QueuedPinyinTail::None => {
                    text.push(if *single_open { '‘' } else { '’' });
                    *single_open = !*single_open;
                }
            },
            Key::Literal(literal) => {
                text.push_str(literal);
                tail = QueuedPinyinTail::None;
            }
            _ => {}
        }
    }
    text
}

fn is_ascii_letter(key: Key) -> bool {
    matches!(key, Key::Letter(letter) if letter.is_ascii_alphabetic())
}

fn key_bit(identity: KeyIdentity) -> Option<(usize, u64)> {
    let key = usize::from(identity.virtual_key);
    (key < KEY_BITMAP_WORDS * u64::BITS as usize).then_some((
        key / u64::BITS as usize,
        1_u64 << (key % u64::BITS as usize),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_model_api::{CandidateScore, MAX_RANK_DEADLINE_MS};
    use ime_types::{
        CANDIDATE_PAGE_SIZE, CandidateEntry, CandidateId, CandidateSnapshot, CandidateSource,
        KeyEvent, Modifiers,
    };

    fn key(key: Key, virtual_key: u16) -> KeyEvent {
        KeyEvent {
            key,
            modifiers: Modifiers::default(),
            identity: KeyIdentity {
                virtual_key,
                scan_code: 0,
            },
        }
    }

    fn letter(letter: char) -> KeyEvent {
        key(Key::Letter(letter), letter as u16)
    }

    fn action(outcome: KeyOutcome) -> DocumentAction {
        match outcome {
            KeyOutcome::Consumed {
                action: Some(action),
            } => action,
            other => panic!("expected document action, got {other:?}"),
        }
    }

    fn type_raw(core: &mut ImeCore, raw: &str) {
        for character in raw.chars() {
            action(core.handle_key_down(letter(character)));
        }
    }

    fn fixture_core() -> ImeCore {
        ImeCore::with_test_fixture()
    }

    fn candidate(id: u64, text: &str) -> CandidateEntry {
        CandidateEntry::new(
            CandidateId(id),
            text,
            None,
            5,
            CandidateSource::Fixture,
            1.0,
            None,
        )
        .expect("valid candidate")
    }

    fn prefix_candidate(id: u64, text: &str, reading: &str) -> CandidateEntry {
        CandidateEntry::new(
            CandidateId(id),
            text,
            Some(reading.to_owned()),
            reading.len(),
            CandidateSource::Fixture,
            1.0,
            None,
        )
        .expect("valid prefix candidate")
    }

    fn system_lexicon() -> Arc<Lexicon> {
        let entries = [
            ("你好", "ni hao", 500.0),
            ("拟好", "ni hao", 100.0),
            ("你", "ni", 450.0),
            ("泥", "ni", 350.0),
            ("好", "hao", 450.0),
            ("号", "hao", 350.0),
            ("中文", "zhong wen", 400.0),
            ("中", "zhong", 350.0),
            ("输入法", "shu ru fa", 1_000.0),
            ("输", "shu", 800.0),
            ("书", "shu", 700.0),
            ("数", "shu", 600.0),
            ("如法", "ru fa", 900.0),
            ("入", "ru", 800.0),
            ("如", "ru", 700.0),
            ("法", "fa", 800.0),
            ("发", "fa", 700.0),
            ("现金", "xian jin", 1_000.0),
            ("先进", "xian jin", 900.0),
            ("现今", "xian jin", 800.0),
            ("陷进", "xian jin", 700.0),
            ("献金", "xian jin", 600.0),
            ("先", "xian", 850.0),
            ("现", "xian", 750.0),
            ("显", "xian", 650.0),
            ("这", "zhe", 17_648_808.0),
            ("着", "zhe", 5_000_000.0),
            ("此", "ci", 2_725_965.0),
            ("次", "ci", 2_307_457.0),
            ("这次", "zhe ci", 500_739.0),
            ("系统", "xi tong", 777_566.0),
            ("系", "xi", 900_000.0),
            ("细", "xi", 800_000.0),
            ("是", "shi", 31_422_712.0),
            ("用", "yong", 3_170_468.0),
            ("使用", "shi yong", 504_528.0),
            ("长", "chang", 3_100_060.0),
            ("巨", "ju", 753_729.0),
            ("举", "ju", 693_503.0),
            ("句", "ju", 254_300.0),
            ("居", "ju", 200_000.0),
            ("长句", "chang ju", 8_745.0),
        ]
        .into_iter()
        .map(|(term, pinyin, weight)| ime_lexicon::SourceEntry {
            term: term.to_owned(),
            pinyin: pinyin.to_owned(),
            weight,
        })
        .collect::<Vec<_>>();
        Arc::new(
            Lexicon::from_bytes(ime_lexicon::encode(&entries).expect("encode system lexicon"))
                .expect("load system lexicon"),
        )
    }

    #[test]
    fn bridge_core_without_a_local_lexicon_keeps_raw_composition_editable() {
        let mut core = ImeCore::new();
        core.activate(ContextId(6));
        let update = action(core.handle_key_down(letter('n')));
        assert_eq!(
            update.kind,
            DocumentActionKind::Start {
                preedit: "n".to_owned()
            }
        );
        assert_eq!(core.raw(), "n");
        assert_eq!(core.state(), ImeState::Candidates);
        let fallback = core.candidate_snapshot().expect("raw bridge fallback");
        assert_eq!(fallback.entries()[0].text(), "n");
        assert_eq!(fallback.entries()[0].source(), CandidateSource::Fallback);
        // The placeholder is not an answer while the host is still deciding: the Space waits.
        assert_eq!(
            action(core.handle_key_down(key(Key::Space, 0x20))).kind,
            DocumentActionKind::Update {
                preedit: "n ".to_owned()
            }
        );
        assert!(core.replay_queued_keys().is_empty());
        assert!(core.settle_host_candidates(core.context_epoch(), core.generation()));
        let mut replayed = core.replay_queued_keys();
        assert_eq!(replayed.len(), 1);
        let commit = replayed.remove(0);
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "n".to_owned()
            }
        );
        assert_eq!(commit.selected_candidate_id, None);
    }

    #[test]
    fn candidate_page_preference_does_not_repage_an_active_composition() {
        let mut core = ImeCore::new();
        assert!(core.set_candidate_page_size(9));
        core.activate(ContextId(6));
        let update = action(core.handle_key_down(letter('n')));
        assert_eq!(core.candidate_snapshot().unwrap().page_size(), 9);
        assert!(!core.set_candidate_page_size(7));
        assert_eq!(core.candidate_snapshot().unwrap().page_size(), 9);
        core.acknowledge_action(&update);
        assert!(!core.set_candidate_page_size(2));
    }

    #[test]
    fn validated_system_lexicon_replaces_fixture_and_is_released_on_deactivate() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        assert!(core.has_system_lexicon());
        core.activate(ContextId(7));
        assert!(!core.set_system_lexicon(system_lexicon()));
        type_raw(&mut core, "nihao");
        let snapshot = core.candidate_snapshot().expect("system candidates");
        assert_eq!(
            snapshot
                .entries()
                .iter()
                .map(|entry| (entry.text(), entry.source()))
                .collect::<Vec<_>>(),
            vec![
                ("你好", CandidateSource::SystemLexicon),
                ("拟好", CandidateSource::SystemLexicon),
                ("你号", CandidateSource::SystemLexicon),
                ("泥好", CandidateSource::SystemLexicon),
                ("泥号", CandidateSource::SystemLexicon),
                ("你", CandidateSource::SystemLexicon),
                ("泥", CandidateSource::SystemLexicon)
            ]
        );
        let commit = action(core.handle_key_down(key(Key::Space, 0x20)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "你好".to_owned()
            }
        );
        core.deactivate();
        assert!(!core.has_system_lexicon());
    }

    #[test]
    fn system_candidates_keep_exact_whole_first_and_bound_compositional_recall() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(70));
        type_raw(&mut core, "shurufa");

        let snapshot = core.candidate_snapshot().expect("system candidates");
        assert_eq!(snapshot.entries()[0].text(), "输入法");
        assert_eq!(snapshot.entries()[0].consumed_input_bytes(), 7);
        assert!(
            snapshot.entries()[1..]
                .iter()
                .any(|entry| entry.text().chars().count() > 1),
            "a sparse exact pool retains bounded compositional recall"
        );
        assert!(
            snapshot
                .entries()
                .iter()
                .filter(|entry| entry.text().chars().count() == 1)
                .map(CandidateEntry::text)
                .eq(["输", "书", "数"]),
            "prefix conversion candidates remain available after whole-input recall"
        );
        assert!(snapshot.entries().len() <= ime_types::MAX_CANDIDATES);

        assert!(core.handle_key_down(key(Key::PageDown, 0x22)).is_consumed());
        let first = action(core.handle_key_down(key(Key::Digit(1), 0x31)));
        assert_eq!(
            first.kind,
            DocumentActionKind::Update {
                preedit: "输rufa".to_owned()
            }
        );
        assert_eq!(core.converted_prefix(), "输");
        assert_eq!(core.raw(), "rufa");
        assert_eq!(
            core.candidate_snapshot()
                .expect("remaining rufa candidates")
                .entries()
                .iter()
                .map(CandidateEntry::text)
                .collect::<Vec<_>>(),
            vec!["如法", "入法", "入发", "如发", "入", "如"]
        );

        let second = action(core.handle_key_down(key(Key::Digit(5), 0x35)));
        assert_eq!(
            second.kind,
            DocumentActionKind::Update {
                preedit: "输入fa".to_owned()
            }
        );
        assert_eq!(core.converted_prefix(), "输入");
        assert_eq!(core.raw(), "fa");

        let commit = action(core.handle_key_down(key(Key::Digit(1), 0x31)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "输入法".to_owned()
            }
        );
        assert_eq!(core.state(), ImeState::Idle);
        assert!(core.converted_prefix().is_empty());
        assert!(core.raw().is_empty());
    }

    #[test]
    fn incomplete_trailing_syllable_keeps_a_prefix_candidate_snapshot() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(71));
        type_raw(&mut core, "shur");

        let snapshot = core
            .candidate_snapshot()
            .expect("the complete shu prefix keeps candidates visible");
        assert_eq!(snapshot.entries()[0].text(), "输入");
        assert_eq!(snapshot.entries()[0].consumed_input_bytes(), 4);
        assert!(
            snapshot
                .entries()
                .iter()
                .any(|entry| { entry.text() == "输" && entry.consumed_input_bytes() == 3 })
        );
        assert_eq!(core.raw(), "shur");
    }

    #[test]
    fn thin_bridge_keeps_a_safe_prefix_candidate_while_next_generation_is_pending() {
        let mut core = ImeCore::new();
        core.activate(ContextId(79));
        type_raw(&mut core, "n");
        let raw_fallback = core.candidate_snapshot().expect("raw fallback");
        assert_eq!(raw_fallback.entries()[0].text(), "n");
        assert_eq!(
            raw_fallback.entries()[0].source(),
            CandidateSource::Fallback
        );

        let revision = raw_fallback.revision().saturating_add(1);
        let model = CandidateEntry::new(
            CandidateId(0x4f60),
            "你",
            Some("n".to_owned()),
            1,
            CandidateSource::Model,
            1.0,
            None,
        )
        .unwrap();
        let model_snapshot = CandidateSnapshot::new(
            ContextId(79),
            core.context_epoch(),
            core.generation(),
            revision,
            vec![model],
            CandidateId(0x4f60),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap();
        assert!(core.accept_candidate_snapshot(model_snapshot));

        type_raw(&mut core, "i");
        let carried = core.candidate_snapshot().expect("carried prefix candidate");
        assert_eq!(carried.entries()[0].text(), "你");
        assert_eq!(carried.entries()[0].consumed_input_bytes(), 1);
        assert_eq!(carried.entries()[0].source(), CandidateSource::Model);
        assert!(!carried.interaction_locked());
        assert!(carried.carried_prefix());
        let carried_id = carried.entries()[0].id();
        let carried_revision = carried.revision();
        assert!(!core.select_candidate(carried_id, carried_revision));
    }

    #[test]
    fn incomplete_syllable_offers_real_word_completion_before_character_fallback() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(78));
        type_raw(&mut core, "nih");

        let snapshot = core.candidate_snapshot().expect("nih completion");
        assert_eq!(
            snapshot
                .entries()
                .iter()
                .map(CandidateEntry::text)
                .collect::<Vec<_>>(),
            vec!["你好", "拟好", "你", "泥"]
        );
        assert_eq!(snapshot.entries()[0].consumed_input_bytes(), 3);
        assert_eq!(snapshot.entries()[0].annotation(), Some("补全 nihao"));
        assert_eq!(snapshot.entries()[1].annotation(), Some("补全 nihao"));
        assert_eq!(snapshot.entries()[2].consumed_input_bytes(), 2);
        assert_eq!(snapshot.entries()[2].annotation(), None);
        assert!(
            core.whole_candidate_pool().is_none(),
            "mixed completed readings do not enter the single-reading model pool"
        );

        let commit = action(core.handle_key_down(key(Key::Space, 0x20)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "你好".to_owned()
            }
        );
        assert!(core.raw().is_empty());
    }

    #[test]
    fn probe_composition_commits_chinese_once() {
        let mut core = fixture_core();
        core.activate(ContextId(7));

        let start = action(core.handle_key_down(letter('n')));
        assert!(matches!(start.kind, DocumentActionKind::Start { .. }));
        for character in ['i', 'h', 'a', 'o'] {
            let update = action(core.handle_key_down(letter(character)));
            assert!(matches!(update.kind, DocumentActionKind::Update { .. }));
        }
        let commit = action(core.handle_key_down(key(Key::Space, 0x20)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "你好".to_owned()
            }
        );
        assert_eq!(core.state(), ImeState::Idle);
        assert!(core.raw().is_empty());
    }

    #[test]
    fn escape_cancels_without_commit() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        action(core.handle_key_down(letter('n')));
        let cancel = action(core.handle_key_down(key(Key::Escape, 0x1b)));
        assert_eq!(cancel.kind, DocumentActionKind::Cancel);
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn backspace_to_empty_cancels() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        action(core.handle_key_down(letter('n')));
        let cancel = action(core.handle_key_down(key(Key::Backspace, 0x08)));
        assert_eq!(cancel.kind, DocumentActionKind::Cancel);
    }

    #[test]
    fn shortcuts_are_always_passed_through() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        let mut event = letter('a');
        event.modifiers.control = true;
        assert_eq!(core.handle_key_down(event), KeyOutcome::PassedThrough);
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn direct_mode_passes_letters_and_punctuation_through() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        assert_eq!(
            core.set_input_mode(InputMode::Direct),
            KeyOutcome::Consumed { action: None }
        );
        assert_eq!(core.state(), ImeState::Direct);
        assert_eq!(core.handle_key_down(letter('a')), KeyOutcome::PassedThrough);
        assert_eq!(
            core.handle_key_down(key(Key::Literal("，"), 0xbc)),
            KeyOutcome::PassedThrough
        );

        assert_eq!(
            core.toggle_input_mode(),
            KeyOutcome::Consumed { action: None }
        );
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn idle_chinese_punctuation_is_an_atomic_insert() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        let insert = action(core.handle_key_down(key(Key::Literal("，"), 0xbc)));
        assert_eq!(
            insert.kind,
            DocumentActionKind::Insert {
                text: "，".to_owned()
            }
        );
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn punctuation_commits_selected_chinese_candidate_with_suffix() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        type_raw(&mut core, "nihao");
        let commit = action(core.handle_key_down(key(Key::Literal("。"), 0xbe)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "你好。".to_owned()
            }
        );
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn chinese_quotes_alternate_open_and_close() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        let opening = action(core.handle_key_down(key(Key::Literal("\""), 0xde)));
        let closing = action(core.handle_key_down(key(Key::Literal("\""), 0xde)));
        assert_eq!(
            opening.kind,
            DocumentActionKind::Insert {
                text: "“".to_owned()
            }
        );
        assert_eq!(
            closing.kind,
            DocumentActionKind::Insert {
                text: "”".to_owned()
            }
        );
    }

    fn inserted(outcome: KeyOutcome) -> Option<String> {
        match outcome {
            KeyOutcome::Consumed {
                action:
                    Some(DocumentAction {
                        kind: DocumentActionKind::Insert { text },
                        ..
                    }),
            } => Some(text),
            _ => None,
        }
    }

    fn quote(core: &mut ImeCore, mark: &'static str) -> String {
        inserted(core.handle_key_down(key(Key::Literal(mark), 0xde))).expect("quote inserted")
    }

    #[test]
    fn a_quote_left_open_does_not_carry_into_another_document_or_paragraph() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        assert_eq!(quote(&mut core, "\""), "“");
        assert_eq!(quote(&mut core, "'"), "‘");

        // Another field, another window: the next quote opens again.
        core.focus_changed(ContextId(2));
        assert_eq!(quote(&mut core, "\""), "“");
        assert_eq!(quote(&mut core, "'"), "‘");
        core.focus_lost();
        core.focus_changed(ContextId(3));
        assert_eq!(quote(&mut core, "\""), "“");

        // A new activation of the same process.
        core.deactivate();
        core.activate(ContextId(3));
        assert_eq!(quote(&mut core, "\""), "“");

        // Enter that reaches the application ends the paragraph, with or without modifiers.
        core.key_passed_through(Key::Enter);
        assert_eq!(quote(&mut core, "\""), "“");
        assert_eq!(quote(&mut core, "\""), "”");

        // Other keys that reach the application leave an open quote open.
        assert_eq!(quote(&mut core, "\""), "“");
        core.key_passed_through(Key::Space);
        core.key_passed_through(Key::Other);
        assert_eq!(quote(&mut core, "\""), "”");

        // Enter that only commits the composition stays inside the paragraph.
        assert_eq!(quote(&mut core, "\""), "“");
        type_raw(&mut core, "nihao");
        let commit = core.handle_key_down(key(Key::Enter, 0x0d));
        assert_eq!(committed(commit).as_deref(), Some("nihao"));
        assert_eq!(quote(&mut core, "\""), "”");
    }

    #[test]
    fn backspace_right_after_a_quote_takes_its_pairing_back() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        assert_eq!(quote(&mut core, "\""), "“");
        core.key_passed_through(Key::Backspace);
        assert_eq!(
            quote(&mut core, "\""),
            "“",
            "the deleted quote opened nothing"
        );
        // A second Backspace deletes what came before the quote; the pairing stays.
        core.key_passed_through(Key::Backspace);
        core.key_passed_through(Key::Backspace);
        assert_eq!(quote(&mut core, "\""), "“");
        assert_eq!(quote(&mut core, "\""), "”");

        // A quote that closed the composition after trailing ASCII is taken back the same way.
        type_raw(&mut core, "nihao");
        assert!(core.handle_key_down(key(Key::Digit(8), 0x38)).is_consumed());
        let commit = core.handle_key_down(key(Key::Literal("'"), 0xde));
        assert_eq!(committed(commit).as_deref(), Some("你好8‘"));
        core.key_passed_through(Key::Backspace);
        assert_eq!(quote(&mut core, "'"), "‘");
        assert_eq!(quote(&mut core, "'"), "’");

        // Once anything comes after the quote, Backspace deletes that instead.
        assert_eq!(quote(&mut core, "\""), "“");
        core.key_passed_through(Key::Other);
        core.key_passed_through(Key::Backspace);
        assert_eq!(quote(&mut core, "\""), "”");
        assert_eq!(quote(&mut core, "\""), "“");
        type_raw(&mut core, "ni");
        action(core.handle_key_down(key(Key::Escape, 0x1b)));
        core.key_passed_through(Key::Backspace);
        assert_eq!(quote(&mut core, "\""), "”");
    }

    fn separator(core: &mut ImeCore, half: &'static str) -> DocumentAction {
        action(core.handle_key_down(key(Key::Literal(half), 0xbe)))
    }

    #[test]
    fn a_separator_after_a_digit_is_held_until_what_follows_it() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        let start = separator(&mut core, ".");
        assert_eq!(
            start.kind,
            DocumentActionKind::Start {
                preedit: ".".to_owned()
            }
        );
        assert_eq!(core.state(), ImeState::Composing);
        assert!(!core.composition_ends_with_digit());
        // 192.168: the digit after it commits both, and the next digits pass as usual.
        assert_eq!(
            committed(core.handle_key_down(key(Key::Digit(1), 0x31))).as_deref(),
            Some(".1")
        );
        assert_eq!(core.state(), ImeState::Idle);
        assert_eq!(
            core.handle_key_down(key(Key::Digit(6), 0x36)),
            KeyOutcome::PassedThrough
        );

        separator(&mut core, ":");
        assert_eq!(
            committed(core.handle_key_down(key(Key::KeypadDigit(3), 0x63))).as_deref(),
            Some(":3")
        );
        separator(&mut core, "/");
        assert_eq!(
            committed(core.handle_key_down(key(Key::Space, 0x20))).as_deref(),
            Some("/ ")
        );
        separator(&mut core, ".");
        assert_eq!(
            committed(core.handle_key_down(key(Key::Enter, 0x0d))).as_deref(),
            Some(".")
        );
        separator(&mut core, ".");
        assert_eq!(
            committed(core.handle_key_down(key(Key::Literal("，"), 0xbc))).as_deref(),
            Some(".，")
        );
    }

    #[test]
    fn the_same_key_again_gives_the_full_width_mark() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        for (half, full) in [(".", "。"), (":", "："), ("/", "、")] {
            separator(&mut core, half);
            let commit = core.handle_key_down(key(Key::Literal(full), 0xbe));
            assert_eq!(committed(commit).as_deref(), Some(full), "{half}");
            assert_eq!(core.state(), ImeState::Idle);
        }

        // Backspace and Escape take the held separator away.
        separator(&mut core, ".");
        let cancel = action(core.handle_key_down(key(Key::Backspace, 0x08)));
        assert_eq!(cancel.kind, DocumentActionKind::Cancel);
        separator(&mut core, ":");
        let cancel = action(core.handle_key_down(key(Key::Escape, 0x1b)));
        assert_eq!(cancel.kind, DocumentActionKind::Cancel);
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn pinyin_after_a_held_separator_keeps_it_in_front() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        separator(&mut core, ".");
        type_raw(&mut core, "nihao");
        assert_eq!(core.converted_prefix(), ".");
        assert_eq!(core.raw(), "nihao");
        assert_eq!(
            committed(core.handle_key_down(key(Key::Space, 0x20))).as_deref(),
            Some(".你好")
        );

        // Back to the separator alone, it is held again.
        separator(&mut core, ".");
        type_raw(&mut core, "n");
        action(core.handle_key_down(key(Key::Backspace, 0x08)));
        assert_eq!(core.converted_prefix(), ".");
        let commit = core.handle_key_down(key(Key::Literal("。"), 0xbe));
        assert_eq!(committed(commit).as_deref(), Some("。"));

        // A Shift switch commits it as typed.
        separator(&mut core, ".");
        let commit = action(core.set_input_mode_from_shift(InputMode::Direct));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: ".".to_owned()
            }
        );
    }

    #[test]
    fn a_composition_ending_with_a_digit_commits_before_a_half_width_separator() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        assert!(!core.composition_ends_with_digit());
        action(core.handle_key_down(letter('A')));
        action(core.handle_key_down(key(Key::Digit(1), 0x31)));
        assert_eq!(core.converted_prefix(), "A1");
        assert!(core.composition_ends_with_digit());
        let commit = separator(&mut core, ".");
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "A1.".to_owned()
            }
        );

        type_raw(&mut core, "nihao");
        assert!(!core.composition_ends_with_digit());
    }

    #[test]
    fn switching_the_keyboard_off_cancels_the_composition_and_keeps_the_mode() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        assert_eq!(
            core.cancel_composition(),
            KeyOutcome::Consumed { action: None }
        );

        type_raw(&mut core, "nihao");
        let epoch = core.context_epoch();
        let cancel = action(core.cancel_composition());
        assert_eq!(cancel.kind, DocumentActionKind::Cancel);
        assert_eq!(
            core.context_epoch(),
            epoch,
            "the cancel is an ordinary action"
        );
        assert_eq!(core.state(), ImeState::Idle);
        assert_eq!(core.input_mode(), InputMode::Chinese);
        assert!(core.raw().is_empty());
        // The keys it took still have their key-ups taken.
        assert!(core.test_key_up(KeyIdentity {
            virtual_key: u16::from(b'o'),
            scan_code: 0
        }));

        separator(&mut core, ".");
        assert_eq!(
            action(core.cancel_composition()).kind,
            DocumentActionKind::Cancel
        );
        separator(&mut core, ".");
        assert_eq!(
            committed(core.handle_key_down(key(Key::Digit(2), 0x32))).as_deref(),
            Some(".2")
        );
    }

    #[test]
    fn menu_switching_to_direct_mode_commits_live_selection_once() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        type_raw(&mut core, "nihao");
        let commit = action(core.set_input_mode(InputMode::Direct));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "你好".to_owned()
            }
        );
        assert_eq!(core.input_mode(), InputMode::Direct);
        assert_eq!(core.state(), ImeState::Direct);
        assert_eq!(core.handle_key_down(letter('x')), KeyOutcome::PassedThrough);
    }

    #[test]
    fn shift_switch_to_direct_mode_commits_original_pinyin_not_the_candidate() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        type_raw(&mut core, "nihao");
        assert_eq!(core.candidate_snapshot().unwrap().selected().text(), "你好");

        let commit = action(core.set_input_mode_from_shift(InputMode::Direct));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "nihao".to_owned()
            }
        );
        assert_eq!(commit.selected_candidate_id, None);
        assert_eq!(core.input_mode(), InputMode::Direct);
        assert_eq!(core.state(), ImeState::Direct);
        assert!(core.raw().is_empty());
        assert!(core.converted_prefix().is_empty());
    }

    #[test]
    fn shift_switch_preserves_original_case_across_inline_ascii_boundaries() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        type_raw(&mut core, "nihao");
        action(core.handle_key_down(letter('A')));
        action(core.handle_key_down(letter('I')));
        type_raw(&mut core, "zhongwen");
        assert_eq!(core.converted_prefix(), "你好AI");
        assert_eq!(core.raw(), "zhongwen");

        let commit = action(core.set_input_mode_from_shift(InputMode::Direct));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "nihaoAIzhongwen".to_owned()
            }
        );
    }

    #[test]
    fn shift_switch_keeps_original_pinyin_after_a_partial_candidate_selection() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(1));
        type_raw(&mut core, "zhecixitongshiyongchangju");
        let update = action(core.handle_key_down(key(Key::Digit(2), 0x32)));
        assert!(matches!(update.kind, DocumentActionKind::Update { .. }));
        assert_eq!(core.converted_prefix(), "这次");

        let commit = action(core.set_input_mode_from_shift(InputMode::Direct));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "zhecixitongshiyongchangju".to_owned()
            }
        );
    }

    #[test]
    fn inline_uppercase_ascii_stays_inside_chinese_composition() {
        let mut core = fixture_core();
        core.activate(ContextId(1));

        type_raw(&mut core, "nihao");
        action(core.handle_key_down(letter('A')));
        let update = action(core.handle_key_down(letter('I')));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "nihaoAI".to_owned()
            }
        );
        assert!(core.converted_prefix().is_empty());
        assert_eq!(core.raw(), "nihao");
        assert_eq!(core.trailing_ascii(), "AI");
        assert_eq!(core.mixed_ascii_prefix(), None);
        assert_eq!(core.state(), ImeState::Candidates);

        type_raw(&mut core, "zhongwen");
        assert_eq!(core.mixed_ascii_prefix(), Some("你好AI"));
        assert!(core.trailing_ascii().is_empty());
        assert_eq!(core.converted_prefix(), "你好AI");
        assert_eq!(core.raw(), "zhongwen");
        assert_eq!(core.candidate_snapshot().unwrap().selected().text(), "中文");
        let commit = action(core.handle_key_down(key(Key::Space, b' '.into())));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "你好AI中文".to_owned()
            }
        );
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn reported_jinru_ai_shidai_case_commits_without_a_phrase_lexicon_entry() {
        let mut core = ImeCore::new();
        core.activate(ContextId(1));
        type_raw(&mut core, "jinru");
        let prefix_revision = core.candidate_snapshot().unwrap().revision() + 1;
        assert!(
            core.accept_candidate_snapshot(
                CandidateSnapshot::new(
                    ContextId(1),
                    core.context_epoch(),
                    core.generation(),
                    prefix_revision,
                    vec![
                        CandidateEntry::new(
                            CandidateId(1001),
                            "进入",
                            Some("jin ru".to_owned()),
                            "jinru".len(),
                            CandidateSource::Model,
                            1.0,
                            None,
                        )
                        .unwrap(),
                    ],
                    CandidateId(1001),
                    0,
                    CANDIDATE_PAGE_SIZE,
                    false,
                )
                .unwrap(),
            )
        );

        action(core.handle_key_down(letter('A')));
        action(core.handle_key_down(letter('I')));
        type_raw(&mut core, "shidai");
        let tail_revision = core.candidate_snapshot().unwrap().revision() + 1;
        assert!(
            core.accept_candidate_snapshot(
                CandidateSnapshot::new(
                    ContextId(1),
                    core.context_epoch(),
                    core.generation(),
                    tail_revision,
                    vec![
                        CandidateEntry::new(
                            CandidateId(1002),
                            "时代",
                            Some("shi dai".to_owned()),
                            "shidai".len(),
                            CandidateSource::Model,
                            1.0,
                            None,
                        )
                        .unwrap(),
                    ],
                    CandidateId(1002),
                    0,
                    CANDIDATE_PAGE_SIZE,
                    false,
                )
                .unwrap(),
            )
        );

        let commit = action(core.handle_key_down(key(Key::Space, 0x20)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "进入AI时代".to_owned()
            }
        );
    }

    /// jishi candidates in the order of the 2026-10-19 screenshot (fourth row 几十).
    fn accept_jishi_candidates(core: &mut ImeCore) {
        let revision = core.candidate_snapshot().unwrap().revision() + 1;
        let entries = ["及时", "即使", "既是", "几十", "技师"]
            .into_iter()
            .enumerate()
            .map(|(index, text)| {
                CandidateEntry::new(
                    CandidateId(3001 + index as u64),
                    text,
                    Some("ji shi".to_owned()),
                    "jishi".len(),
                    CandidateSource::Model,
                    1.0,
                    None,
                )
                .unwrap()
            })
            .chain([CandidateEntry::new(
                CandidateId(3010),
                "几",
                Some("ji".to_owned()),
                "ji".len(),
                CandidateSource::Model,
                0.5,
                None,
            )
            .unwrap()])
            .collect();
        assert!(
            core.accept_candidate_snapshot(
                CandidateSnapshot::new(
                    ContextId(1),
                    core.context_epoch(),
                    core.generation(),
                    revision,
                    entries,
                    CandidateId(3001),
                    0,
                    CANDIDATE_PAGE_SIZE,
                    false,
                )
                .unwrap(),
            )
        );
    }

    fn type_jishi_gb(core: &mut ImeCore) {
        core.activate(ContextId(1));
        type_raw(core, "jishi");
        accept_jishi_candidates(core);
        let revision = core.candidate_snapshot().unwrap().revision();
        action(core.handle_key_down(letter('G')));
        let update = action(core.handle_key_down(letter('B')));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "jishiGB".to_owned()
            }
        );
        assert_eq!(core.raw(), "jishi");
        assert_eq!(core.trailing_ascii(), "GB");
        assert_eq!(core.state(), ImeState::Candidates);
        let snapshot = core.candidate_snapshot().unwrap();
        assert!(!snapshot.carried_prefix());
        assert!(
            snapshot.revision() > revision,
            "rows are re-issued with the ASCII"
        );
        assert_eq!(snapshot.generation(), core.generation());
    }

    #[test]
    fn reported_jishi_gb_digit_selects_the_pinyin_candidate_and_keeps_the_ascii() {
        let mut core = ImeCore::new();
        type_jishi_gb(&mut core);
        let digit = key(Key::Digit(4), 0x34);
        assert!(
            core.test_key_down(digit),
            "the digit must not reach the document"
        );
        let commit = action(core.handle_key_down(digit));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "几十GB".to_owned()
            }
        );
        assert_eq!(commit.selected_candidate_id, Some(CandidateId(3004)));
        assert_eq!(core.state(), ImeState::Idle);
        assert!(core.trailing_ascii().is_empty());
    }

    /// The host has no reading for a lone initial such as "p" and settles on the raw-pinyin
    /// placeholder.
    fn type_settled_raw(core: &mut ImeCore, raw: &str) {
        core.activate(ContextId(1));
        type_raw(core, raw);
        assert!(core.settle_host_candidates(core.context_epoch(), core.generation()));
        let snapshot = core.candidate_snapshot().expect("raw placeholder");
        assert_eq!(snapshot.entries().len(), 1);
        assert_eq!(snapshot.entries()[0].source(), CandidateSource::Fallback);
    }

    #[test]
    fn reported_p2_enter_commits_the_digit_inside_the_composition() {
        let mut core = ImeCore::new();
        type_settled_raw(&mut core, "p");
        let digit = key(Key::Digit(2), 0x32);
        assert!(
            core.test_key_down(digit),
            "a digit passed to the application lands after the composition"
        );
        let update = action(core.handle_key_down(digit));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "p2".to_owned()
            }
        );
        let commit = action(core.handle_key_down(key(Key::Enter, 0x0d)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "p2".to_owned()
            }
        );
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn digits_over_the_raw_placeholder_are_typed_as_a_number() {
        for (digits, expected) in [
            (&[1_u8][..], "p1"),
            (&[0], "p0"),
            (&[2, 1], "p21"),
            (&[9, 0, 1], "p901"),
        ] {
            let mut core = ImeCore::new();
            type_settled_raw(&mut core, "p");
            for &digit in digits {
                let event = key(Key::Digit(digit), 0x30 + u16::from(digit));
                assert!(core.test_key_down(event));
                assert!(matches!(
                    action(core.handle_key_down(event)).kind,
                    DocumentActionKind::Update { .. }
                ));
            }
            let space = action(core.handle_key_down(key(Key::Space, 0x20)));
            assert_eq!(
                space.kind,
                DocumentActionKind::Commit {
                    text: expected.to_owned()
                },
                "{digits:?}"
            );
        }
    }

    #[test]
    fn backspace_removes_a_typed_digit_and_keeps_the_pinyin() {
        let mut core = ImeCore::new();
        type_settled_raw(&mut core, "p");
        action(core.handle_key_down(key(Key::Digit(3), 0x33)));
        let update = action(core.handle_key_down(key(Key::Backspace, 0x08)));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "p".to_owned()
            }
        );
        assert!(core.trailing_ascii().is_empty());
        assert_eq!(core.raw(), "p");
    }

    #[test]
    fn digit_past_the_rows_on_the_page_joins_the_composition() {
        let mut core = ImeCore::new();
        core.activate(ContextId(1));
        type_raw(&mut core, "jishi");
        accept_jishi_candidates(&mut core);
        assert_eq!(core.candidate_snapshot().unwrap().page_size(), 5);
        // A sixth row exists, but on the next page.
        let update = action(core.handle_key_down(key(Key::Digit(6), 0x36)));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "jishi6".to_owned()
            }
        );
        // The number continues instead of picking the third row.
        action(core.handle_key_down(key(Key::Digit(3), 0x33)));
        assert_eq!(core.trailing_ascii(), "63");
        let space = action(core.handle_key_down(key(Key::Space, 0x20)));
        assert_eq!(
            space.kind,
            DocumentActionKind::Commit {
                text: "及时63".to_owned()
            }
        );
    }

    #[test]
    fn keypad_digits_are_typed_even_where_a_row_digit_would_pick() {
        let mut core = ImeCore::new();
        core.activate(ContextId(1));
        type_raw(&mut core, "jishi");
        accept_jishi_candidates(&mut core);
        let keypad = key(Key::KeypadDigit(2), 0x62);
        assert!(core.test_key_down(keypad));
        let update = action(core.handle_key_down(keypad));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "jishi2".to_owned()
            }
        );
        let enter = action(core.handle_key_down(key(Key::Enter, 0x0d)));
        assert_eq!(
            enter.kind,
            DocumentActionKind::Commit {
                text: "jishi2".to_owned()
            }
        );
    }

    #[test]
    fn digit_after_an_uppercase_only_composition_stays_in_it() {
        let mut core = ImeCore::new();
        core.activate(ContextId(1));
        action(core.handle_key_down(letter('A')));
        action(core.handle_key_down(letter('I')));
        assert_eq!(core.state(), ImeState::Composing);
        let digit = key(Key::Digit(2), 0x32);
        assert!(core.test_key_down(digit));
        action(core.handle_key_down(digit));
        assert_eq!(core.mixed_ascii_prefix(), Some("AI2"));
        let enter = action(core.handle_key_down(key(Key::Enter, 0x0d)));
        assert_eq!(
            enter.kind,
            DocumentActionKind::Commit {
                text: "AI2".to_owned()
            }
        );
    }

    #[test]
    fn pinyin_after_a_typed_digit_starts_the_next_island() {
        let mut core = ImeCore::new();
        type_settled_raw(&mut core, "p");
        action(core.handle_key_down(key(Key::Digit(2), 0x32)));
        let update = action(core.handle_key_down(letter('x')));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "p2x".to_owned()
            }
        );
        assert_eq!(core.mixed_ascii_prefix(), Some("p2"));
        assert_eq!(core.raw(), "x");
    }

    #[test]
    fn digit_waits_for_the_host_only_while_it_could_still_pick() {
        let mut core = ImeCore::new();
        core.activate(ContextId(1));
        type_raw(&mut core, "p");
        assert!(core.awaiting_host_candidates());
        let digit = key(Key::Digit(2), 0x32);
        assert!(
            core.test_key_down(digit),
            "the digit must not reach the document"
        );
        // The digit might still pick, so it waits for the answer (shown, not yet decided).
        assert_eq!(
            action(core.handle_key_down(digit)).kind,
            DocumentActionKind::Update {
                preedit: "p2".to_owned()
            }
        );
        assert_eq!(core.preedit_text(), "p");
        assert_eq!(
            action(core.handle_key_down(key(Key::Digit(0), 0x30))).kind,
            DocumentActionKind::Update {
                preedit: "p20".to_owned()
            }
        );

        // No candidates for a lone initial: both digits are typed, as with a fast host.
        assert!(core.settle_host_candidates(core.context_epoch(), core.generation()));
        assert_eq!(
            kinds(core.replay_queued_keys()),
            vec![
                DocumentActionKind::Update {
                    preedit: "p2".to_owned()
                },
                DocumentActionKind::Update {
                    preedit: "p20".to_owned()
                }
            ]
        );

        // A zero never picks, so with nothing queued it joins the composition at once.
        let mut core = ImeCore::new();
        core.activate(ContextId(2));
        type_raw(&mut core, "p");
        let zero = action(core.handle_key_down(key(Key::Digit(0), 0x30)));
        assert_eq!(
            zero.kind,
            DocumentActionKind::Update {
                preedit: "p0".to_owned()
            }
        );
    }

    #[test]
    fn trailing_ascii_commits_with_space_enter_and_punctuation() {
        let mut core = ImeCore::new();
        type_jishi_gb(&mut core);
        let space = action(core.handle_key_down(key(Key::Space, 0x20)));
        assert_eq!(
            space.kind,
            DocumentActionKind::Commit {
                text: "及时GB".to_owned()
            }
        );

        type_jishi_gb(&mut core);
        let enter = action(core.handle_key_down(key(Key::Enter, 0x0d)));
        assert_eq!(
            enter.kind,
            DocumentActionKind::Commit {
                text: "jishiGB".to_owned()
            }
        );

        type_jishi_gb(&mut core);
        let comma = action(core.handle_key_down(key(Key::Literal("，"), 0xbc)));
        assert_eq!(
            comma.kind,
            DocumentActionKind::Commit {
                text: "及时GB，".to_owned()
            }
        );
    }

    #[test]
    fn trailing_ascii_backspace_returns_to_the_selectable_pinyin() {
        let mut core = ImeCore::new();
        type_jishi_gb(&mut core);
        action(core.handle_key_down(key(Key::Backspace, 0x08)));
        assert_eq!(core.trailing_ascii(), "G");
        let update = action(core.handle_key_down(key(Key::Backspace, 0x08)));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "jishi".to_owned()
            }
        );
        assert!(core.trailing_ascii().is_empty());
        assert_eq!(core.raw(), "jishi");
        assert_eq!(core.candidate_snapshot().unwrap().entries().len(), 6);
        let commit = action(core.handle_key_down(key(Key::Digit(4), 0x34)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "几十".to_owned()
            }
        );
    }

    #[test]
    fn pinyin_after_trailing_ascii_locks_the_selected_island_first() {
        let mut core = ImeCore::new();
        type_jishi_gb(&mut core);
        for _ in 0..3 {
            assert_eq!(
                core.handle_key_down(key(Key::ArrowDown, 0x28)),
                KeyOutcome::Consumed { action: None }
            );
        }
        assert_eq!(core.candidate_snapshot().unwrap().selected().text(), "几十");
        let update = action(core.handle_key_down(letter('n')));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "几十GBn".to_owned()
            }
        );
        assert_eq!(core.converted_prefix(), "几十GB");
        assert_eq!(core.mixed_ascii_prefix(), Some("几十GB"));
        assert_eq!(core.raw(), "n");
        assert!(core.trailing_ascii().is_empty());

        let commit = action(core.set_input_mode_from_shift(InputMode::Direct));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "jishiGBn".to_owned()
            }
        );
    }

    #[test]
    fn partial_selection_keeps_the_trailing_ascii_after_the_remaining_pinyin() {
        let mut core = ImeCore::new();
        type_jishi_gb(&mut core);
        assert!(core.handle_key_down(key(Key::PageDown, 0x22)) != KeyOutcome::PassedThrough);
        let update = action(core.handle_key_down(key(Key::Digit(1), 0x31)));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "几shiGB".to_owned()
            }
        );
        assert_eq!(core.converted_prefix(), "几");
        assert_eq!(core.raw(), "shi");
        assert_eq!(core.trailing_ascii(), "GB");
    }

    #[test]
    fn inline_uppercase_ascii_preserves_raw_when_the_engine_is_unavailable() {
        let mut core = ImeCore::new();
        core.activate(ContextId(1));
        type_raw(&mut core, "jinru");
        action(core.handle_key_down(letter('A')));
        action(core.handle_key_down(letter('I')));
        type_raw(&mut core, "shidai");

        let commit = action(core.handle_key_down(key(Key::Enter, 0x0d)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "jinruAIshidai".to_owned()
            }
        );
    }

    #[test]
    fn inline_uppercase_ascii_backspaces_across_segment_boundaries() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        type_raw(&mut core, "nihao");
        action(core.handle_key_down(letter('A')));
        action(core.handle_key_down(letter('I')));
        action(core.handle_key_down(letter('z')));

        action(core.handle_key_down(key(Key::Backspace, 0x08)));
        assert_eq!(core.converted_prefix(), "你好AI");
        assert!(core.raw().is_empty());
        action(core.handle_key_down(key(Key::Backspace, 0x08)));
        assert_eq!(core.converted_prefix(), "你好A");
        assert_eq!(core.mixed_ascii_prefix(), Some("你好A"));
        action(core.handle_key_down(key(Key::Backspace, 0x08)));
        assert_eq!(core.converted_prefix(), "你好");
        assert_eq!(core.mixed_ascii_prefix(), None);
    }

    #[test]
    fn non_letter_ascii_boundaries_do_not_pollute_idle_composition() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        for event in [
            key(Key::Digit(2), b'2'.into()),
            key(Key::Other, b'.'.into()),
        ] {
            assert_eq!(core.handle_key_down(event), KeyOutcome::PassedThrough);
            assert_eq!(core.state(), ImeState::Idle);
            assert!(core.raw().is_empty());
        }

        let mut shortcut = letter('p');
        shortcut.modifiers.control = true;
        assert_eq!(core.handle_key_down(shortcut), KeyOutcome::PassedThrough);
        assert!(core.raw().is_empty());
    }

    #[test]
    fn key_up_remains_consumed_after_space_commits() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        action(core.handle_key_down(letter('n')));
        let space = key(Key::Space, 0x20);
        action(core.handle_key_down(space));
        assert_eq!(core.state(), ImeState::Idle);
        assert!(core.test_key_up(space.identity));
        assert!(core.handle_key_up(space.identity).is_consumed());
        assert!(!core.test_key_up(space.identity));
    }

    #[test]
    fn document_actions_use_sequence_not_generation_for_ordering() {
        let mut core = fixture_core();
        core.activate(ContextId(3));
        let start = action(core.handle_key_down(letter('n')));
        let update = action(core.handle_key_down(letter('i')));

        assert_eq!(start.context_epoch, update.context_epoch);
        assert_ne!(start.generation, update.generation);
        assert_eq!(start.operation_sequence, OperationSequence(1));
        assert_eq!(update.operation_sequence, OperationSequence(2));
        assert_eq!(core.acknowledge_action(&start), ActionAck::Applied);
        assert_eq!(core.acknowledge_action(&update), ActionAck::Applied);
    }

    #[test]
    fn old_context_action_is_stale_not_fatal() {
        let mut core = fixture_core();
        core.activate(ContextId(3));
        let old = action(core.handle_key_down(letter('n')));
        core.focus_changed(ContextId(4));
        assert_eq!(core.acknowledge_action(&old), ActionAck::StaleContext);
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn out_of_order_document_action_enters_inert() {
        let mut core = fixture_core();
        core.activate(ContextId(3));
        let _first = action(core.handle_key_down(letter('n')));
        let second = action(core.handle_key_down(letter('i')));
        assert_eq!(
            core.acknowledge_action(&second),
            ActionAck::SequenceViolation
        );
        assert_eq!(core.state(), ImeState::Inert);
        assert_eq!(core.handle_key_down(letter('x')), KeyOutcome::PassedThrough);
    }

    #[test]
    fn context_fault_recovers_once_then_enters_inert() {
        let mut core = fixture_core();
        core.activate(ContextId(10));
        core.enter_fault(FaultLevel::Context, FaultReason::ContextDisconnected);
        assert_eq!(core.state(), ImeState::Faulted);
        assert_eq!(core.try_recover(ContextId(11)), RecoveryResult::Recovered);
        core.enter_fault(FaultLevel::Context, FaultReason::InvalidRange);
        assert_eq!(
            core.try_recover(ContextId(12)),
            RecoveryResult::EnteredInert
        );
        assert_eq!(core.state(), ImeState::Inert);
    }

    #[test]
    fn same_context_is_not_used_for_recovery() {
        let mut core = fixture_core();
        core.activate(ContextId(10));
        core.enter_fault(FaultLevel::Context, FaultReason::ContextDisconnected);
        assert_eq!(
            core.try_recover(ContextId(10)),
            RecoveryResult::RefusedSameContext
        );
        assert_eq!(core.state(), ImeState::Faulted);
    }

    #[test]
    fn service_fault_passes_all_keys_without_retry() {
        let mut core = fixture_core();
        core.activate(ContextId(10));
        core.enter_fault(FaultLevel::Service, FaultReason::PanicCaught);
        assert_eq!(core.state(), ImeState::Inert);
        assert_eq!(core.handle_key_down(letter('a')), KeyOutcome::PassedThrough);
        assert_eq!(core.last_fault(), Some(FaultReason::PanicCaught));
    }

    #[test]
    fn host_termination_invalidates_pending_actions() {
        let mut core = fixture_core();
        core.activate(ContextId(10));
        let pending = action(core.handle_key_down(letter('n')));
        core.composition_terminated_by_host();
        assert_eq!(core.state(), ImeState::Idle);
        assert_eq!(core.validate_action(&pending), ActionAck::StaleContext);
        assert!(core.raw().is_empty());
    }

    #[test]
    fn raw_input_is_bounded() {
        let mut core = fixture_core();
        core.activate(ContextId(1));
        action(core.handle_key_down(letter('a')));
        for _ in 1..MAX_RAW_KEYS {
            action(core.handle_key_down(letter('a')));
        }
        let overflow = core.handle_key_down(letter('a'));
        assert_eq!(overflow, KeyOutcome::Consumed { action: None });
        assert_eq!(core.raw().len(), MAX_RAW_KEYS);
    }

    #[test]
    fn m02_fixture_has_stable_order_and_first_candidate() {
        let mut core = fixture_core();
        core.activate(ContextId(21));
        type_raw(&mut core, "nihao");

        assert_eq!(core.state(), ImeState::Candidates);
        let snapshot = core.candidate_snapshot().expect("fixture snapshot");
        assert_eq!(
            snapshot
                .entries()
                .iter()
                .map(CandidateEntry::text)
                .collect::<Vec<_>>(),
            ["你好", "你号", "泥豪"]
        );
        assert_eq!(snapshot.selected().text(), "你好");
    }

    #[test]
    fn m02_navigation_then_space_commits_selected_candidate_once() {
        let mut core = fixture_core();
        core.activate(ContextId(22));
        type_raw(&mut core, "nihao");

        assert!(
            core.handle_key_down(key(Key::ArrowDown, 0x28))
                .is_consumed()
        );
        assert_eq!(core.state(), ImeState::Selecting);
        assert_eq!(
            core.candidate_snapshot()
                .expect("candidate snapshot")
                .selected()
                .text(),
            "你号"
        );
        let commit = action(core.handle_key_down(key(Key::Space, 0x20)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "你号".to_owned()
            }
        );
        assert_eq!(core.state(), ImeState::Idle);
        assert!(core.candidate_snapshot().is_none());
    }

    #[test]
    fn model_response_reorders_all_visible_whole_candidates_and_preserves_singles() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(71));
        type_raw(&mut core, "xianjin");

        let pool = core.whole_candidate_pool().expect("internal whole pool");
        let whole_terms = pool
            .candidates()
            .iter()
            .map(|candidate| candidate.text())
            .collect::<Vec<_>>();
        assert_eq!(whole_terms, vec!["现金", "先进", "现今", "陷进", "献金"]);
        assert_eq!(
            core.candidate_snapshot()
                .expect("visible candidates")
                .entries()
                .iter()
                .map(CandidateEntry::text)
                .collect::<Vec<_>>(),
            vec!["现金", "先进", "现今", "陷进", "献金", "先", "现", "显"]
        );

        let request = core
            .rank_request(1, "这个系统使用", MAX_RANK_DEADLINE_MS)
            .expect("bounded request");
        let scores = request
            .candidates()
            .iter()
            .map(|candidate| CandidateScore {
                stable_id: candidate.stable_id(),
                score: match candidate.text() {
                    "先进" => 5.0,
                    "现今" => 4.0,
                    "现金" => 3.0,
                    "献金" => 2.0,
                    "陷进" => 1.0,
                    _ => 0.0,
                },
            })
            .collect();
        let response = RankResponse::new(request.identity(), "cnime/fixture", "0.1.0", scores, 500)
            .expect("valid response");
        assert!(core.apply_rank_response(&request, &response, Duration::from_millis(1)));

        let visible = core.candidate_snapshot().expect("updated candidates");
        assert_eq!(
            visible
                .entries()
                .iter()
                .map(CandidateEntry::text)
                .collect::<Vec<_>>(),
            vec!["先进", "现今", "现金", "献金", "陷进", "先", "现", "显"]
        );
        assert_eq!(
            visible
                .entries()
                .iter()
                .filter(|entry| entry.text().chars().count() > 1)
                .count(),
            5
        );

        assert!(
            core.handle_key_down(key(Key::ArrowDown, 0x28))
                .is_consumed()
        );
        assert!(
            !core.apply_rank_response(&request, &response, Duration::from_millis(1)),
            "candidate interaction freezes the current generation"
        );
    }

    #[test]
    fn corrected_candidates_keep_raw_single_character_selection_available() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(74));
        type_raw(&mut core, "nihso");

        let visible = core.candidate_snapshot().expect("neighbor correction");
        assert_eq!(
            visible
                .entries()
                .iter()
                .map(CandidateEntry::text)
                .collect::<Vec<_>>(),
            vec!["你好", "拟好", "你", "泥"]
        );
        assert!(visible.entries()[..2].iter().all(|entry| {
            entry.consumed_input_bytes() == "nihso".len()
                && entry.annotation() == Some("纠正为 nihao")
        }));
        assert!(visible.entries()[2..].iter().all(|entry| {
            entry.consumed_input_bytes() == "ni".len() && entry.annotation().is_none()
        }));
        let commit = action(core.handle_key_down(key(Key::Space, 0x20)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "你好".to_owned()
            }
        );
        assert!(core.raw().is_empty());
        assert!(core.converted_prefix().is_empty());

        type_raw(&mut core, "niho");
        let missing = core
            .candidate_snapshot()
            .expect("missing-letter correction");
        assert_eq!(missing.entries()[0].text(), "你好");
        assert_eq!(missing.entries()[0].consumed_input_bytes(), 4);
        assert_eq!(missing.entries()[0].annotation(), Some("纠正为 nihao"));
    }

    #[test]
    fn exact_input_has_no_correction_marker_and_disabled_policy_matches_m06() {
        let mut exact = ImeCore::new();
        assert!(exact.set_system_lexicon(system_lexicon()));
        exact.activate(ContextId(75));
        type_raw(&mut exact, "nihao");
        let exact_visible = exact.candidate_snapshot().expect("exact candidates");
        assert!(
            exact_visible
                .entries()
                .iter()
                .all(|entry| entry.annotation().is_none())
        );
        assert_eq!(exact_visible.entries()[0].consumed_input_bytes(), 5);

        let mut disabled = ImeCore::new();
        assert!(disabled.set_tolerance_policy(TolerancePolicy::disabled()));
        assert_eq!(disabled.tolerance_policy(), TolerancePolicy::disabled());
        assert!(disabled.set_system_lexicon(system_lexicon()));
        disabled.activate(ContextId(76));
        assert!(!disabled.set_tolerance_policy(TolerancePolicy::default()));
        type_raw(&mut disabled, "nihso");
        let prefix = disabled.candidate_snapshot().expect("M0.6 prefix");
        assert_eq!(prefix.entries()[0].text(), "你");
        assert_eq!(prefix.entries()[0].consumed_input_bytes(), 2);
        assert!(
            prefix
                .entries()
                .iter()
                .all(|entry| entry.annotation().is_none())
        );
    }

    #[test]
    fn model_rerank_preserves_correction_annotations() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(77));
        type_raw(&mut core, "nihso");
        let request = core
            .rank_request(9, "测试", MAX_RANK_DEADLINE_MS)
            .expect("corrected pool");
        let scores = request
            .candidates()
            .iter()
            .map(|candidate| CandidateScore {
                stable_id: candidate.stable_id(),
                score: if candidate.text() == "拟好" {
                    2.0
                } else {
                    1.0
                },
            })
            .collect();
        let response = RankResponse::new(request.identity(), "cnime/fixture", "0.1.0", scores, 500)
            .expect("valid response");
        assert!(core.apply_rank_response(&request, &response, Duration::from_millis(1)));
        let reranked = core.candidate_snapshot().expect("reranked correction");
        assert_eq!(reranked.entries()[0].text(), "拟好");
        assert!(reranked.entries()[..2].iter().all(|entry| {
            entry.consumed_input_bytes() == "nihso".len()
                && entry.annotation() == Some("纠正为 nihao")
        }));
        assert!(reranked.entries()[2..].iter().all(|entry| {
            entry.consumed_input_bytes() == "ni".len() && entry.annotation().is_none()
        }));
    }

    #[test]
    fn decoded_sentence_shows_best_whole_then_real_prefix_word_then_characters() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(72));
        type_raw(&mut core, "zhecixitongshiyongchangju");

        let visible = core.candidate_snapshot().expect("visible candidates");
        assert_eq!(
            visible
                .entries()
                .iter()
                .map(CandidateEntry::text)
                .collect::<Vec<_>>(),
            vec!["这次系统使用长句", "这次", "这", "着"]
        );
        assert_eq!(visible.entries()[1].consumed_input_bytes(), 5);
        assert_eq!(
            visible
                .entries()
                .iter()
                .filter(|entry| entry.text().chars().count() > 1)
                .count(),
            2
        );

        let request = core
            .rank_request(2, "测试", MAX_RANK_DEADLINE_MS)
            .expect("decoded alternatives remain available to the ranker");
        assert!(request.candidates().len() > 1);
        let replacement_id = request.candidates()[1].stable_id();
        let scores = request
            .candidates()
            .iter()
            .map(|candidate| CandidateScore {
                stable_id: candidate.stable_id(),
                score: if candidate.stable_id() == replacement_id {
                    10.0
                } else {
                    0.0
                },
            })
            .collect();
        let response = RankResponse::new(request.identity(), "cnime/fixture", "0.1.0", scores, 500)
            .expect("valid response");
        assert!(core.apply_rank_response(&request, &response, Duration::from_millis(1)));

        let reranked = core.candidate_snapshot().expect("reranked candidates");
        assert_eq!(reranked.entries()[0].id(), replacement_id);
        assert_eq!(
            reranked
                .entries()
                .iter()
                .filter(|entry| entry.text().chars().count() > 1)
                .count(),
            2
        );
        assert_eq!(reranked.entries()[1].text(), "这次");
        assert!(
            reranked.entries()[2..]
                .iter()
                .all(|entry| entry.text().chars().count() == 1)
        );
    }

    #[test]
    fn selecting_prefix_words_advances_the_same_long_sentence_composition() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(73));
        type_raw(&mut core, "zhecixitongshiyongchangju");

        let first = action(core.handle_key_down(key(Key::Digit(2), 0x32)));
        assert_eq!(
            first.kind,
            DocumentActionKind::Update {
                preedit: "这次xitongshiyongchangju".to_owned()
            }
        );
        assert_eq!(core.converted_prefix(), "这次");
        assert_eq!(core.raw(), "xitongshiyongchangju");
        assert_eq!(
            core.candidate_snapshot()
                .expect("system tail")
                .entries()
                .iter()
                .map(CandidateEntry::text)
                .collect::<Vec<_>>(),
            vec!["系统使用长句", "系统", "系", "细"]
        );

        let second = action(core.handle_key_down(key(Key::Digit(2), 0x32)));
        assert_eq!(
            second.kind,
            DocumentActionKind::Update {
                preedit: "这次系统shiyongchangju".to_owned()
            }
        );
        assert_eq!(core.converted_prefix(), "这次系统");
        assert_eq!(core.raw(), "shiyongchangju");
        assert_eq!(
            core.candidate_snapshot().expect("usage tail").entries()[1].text(),
            "使用"
        );

        let cancel = action(core.handle_key_down(key(Key::Escape, 0x1b)));
        assert_eq!(cancel.kind, DocumentActionKind::Cancel);
        assert!(core.converted_prefix().is_empty());
        assert!(core.raw().is_empty());
    }

    #[test]
    fn reported_buyizhangka_plus_paging_selects_bu_and_preserves_the_tail() {
        let mut entries = ["不", "部", "步", "布", "补", "捕", "卜", "簿"]
            .iter()
            .enumerate()
            .map(|(index, text)| ime_lexicon::SourceEntry {
                term: (*text).to_owned(),
                pinyin: "bu".to_owned(),
                weight: 100_000.0 - index as f32 * 1_000.0,
            })
            .collect::<Vec<_>>();
        entries.push(ime_lexicon::SourceEntry {
            term: "一张卡".to_owned(),
            pinyin: "yi zhang ka".to_owned(),
            weight: 50_000.0,
        });
        let lexicon = Lexicon::from_bytes(ime_lexicon::encode(&entries).unwrap()).unwrap();
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(lexicon.into()));
        core.activate(ContextId(72));
        type_raw(&mut core, "buyizhangka");
        let initial = core.candidate_snapshot().unwrap().clone();
        let index = initial
            .entries()
            .iter()
            .position(|entry| entry.text() == "补")
            .expect("late bu homophone must be recalled");
        assert!(index >= CANDIDATE_PAGE_SIZE);
        for _ in 0..index / CANDIDATE_PAGE_SIZE {
            assert_eq!(
                core.handle_key_down(key(Key::PageDown, 0xbb)),
                KeyOutcome::Consumed { action: None }
            );
            let page = core
                .candidate_snapshot()
                .expect("plus retains the candidate list");
            assert_eq!(page.entries(), initial.entries());
            assert!(!page.page_entries().is_empty());
            assert_eq!(core.raw(), "buyizhangka");
        }
        let page = core.candidate_snapshot().unwrap();
        let slot = index - page.page_start() + 1;
        let update = action(core.handle_key_down(key(Key::Digit(slot as u8), 0x30 + slot as u16)));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "补yizhangka".to_owned()
            }
        );
        assert_eq!(core.converted_prefix(), "补");
        assert_eq!(core.raw(), "yizhangka");
        assert_eq!(core.candidate_snapshot().unwrap().page_start(), 0);
        let committed = action(core.handle_key_down(key(Key::Space, 0x20)));
        assert_eq!(
            committed.kind,
            DocumentActionKind::Commit {
                text: "补一张卡".to_owned()
            }
        );
    }

    #[test]
    fn page_navigation_then_prefix_selection_refreshes_with_a_newer_revision() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(71));
        type_raw(&mut core, "shurufa");

        let shu_entries = [
            "舒", "书", "述", "殊", "鼠", "输", "疏", "淑", "叔", "暑", "竖", "署",
        ]
        .into_iter()
        .enumerate()
        .map(|(index, text)| prefix_candidate(10_000 + index as u64, text, "shu"))
        .collect::<Vec<_>>();
        let injected = CandidateSnapshot::new(
            core.context_id().expect("active context"),
            core.context_epoch(),
            core.generation(),
            100,
            shu_entries,
            CandidateId(10_000),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid multi-page shu snapshot");
        assert!(core.accept_candidate_snapshot(injected));
        assert!(core.handle_key_down(key(Key::PageDown, 0x22)).is_consumed());

        let (page_generation, page_revision) = {
            let page = core.candidate_snapshot().expect("second shu page");
            assert_eq!(page.page_start(), CANDIDATE_PAGE_SIZE);
            assert_eq!(page.selected().text(), "输");
            (page.generation(), page.revision())
        };
        let update = action(core.handle_key_down(key(Key::Digit(1), 0x31)));
        assert_eq!(
            update.kind,
            DocumentActionKind::Update {
                preedit: "输rufa".to_owned()
            }
        );

        let refreshed = core
            .candidate_snapshot()
            .expect("remaining rufa candidates replace the old shu page");
        assert!(refreshed.generation() > page_generation);
        assert!(refreshed.revision() > page_revision);
        assert_eq!(refreshed.page_start(), 0);
        assert_eq!(
            refreshed
                .entries()
                .iter()
                .map(CandidateEntry::text)
                .collect::<Vec<_>>(),
            vec!["如法", "入法", "入发", "如发", "入", "如"]
        );
    }

    #[test]
    fn only_the_latest_rank_request_can_update_the_same_candidate_pool() {
        let mut core = ImeCore::new();
        assert!(core.set_system_lexicon(system_lexicon()));
        core.activate(ContextId(72));
        type_raw(&mut core, "xianjin");

        let older = core
            .rank_request(1, "这个系统使用", MAX_RANK_DEADLINE_MS)
            .expect("older request");
        let latest = core
            .rank_request(2, "公司账户需要", MAX_RANK_DEADLINE_MS)
            .expect("latest request");
        let scores_for = |request: &RankRequest, preferred: &str| {
            request
                .candidates()
                .iter()
                .map(|candidate| CandidateScore {
                    stable_id: candidate.stable_id(),
                    score: if candidate.text() == preferred {
                        2.0
                    } else {
                        1.0
                    },
                })
                .collect()
        };
        let older_response = RankResponse::new(
            older.identity(),
            "cnime/fixture",
            "0.1.0",
            scores_for(&older, "先进"),
            500,
        )
        .expect("older response");
        assert!(
            !core.apply_rank_response(&older, &older_response, Duration::from_millis(1)),
            "an earlier request cannot replace a newer request for the same pool"
        );

        let latest_response = RankResponse::new(
            latest.identity(),
            "cnime/fixture",
            "0.1.0",
            scores_for(&latest, "现金"),
            500,
        )
        .expect("latest response");
        assert!(core.apply_rank_response(&latest, &latest_response, Duration::from_millis(1)));
        assert_eq!(
            core.candidate_snapshot()
                .expect("latest visible order")
                .entries()[0]
                .text(),
            "现金"
        );
        assert!(
            !core.apply_rank_response(&latest, &latest_response, Duration::from_millis(1)),
            "one request can be applied at most once"
        );
    }

    #[test]
    fn m02_digit_selects_existing_slot_and_types_missing_slot() {
        let mut core = fixture_core();
        core.activate(ContextId(23));
        type_raw(&mut core, "nihao");

        let missing = action(core.handle_key_down(key(Key::Digit(4), 0x34)));
        assert_eq!(
            missing.kind,
            DocumentActionKind::Update {
                preedit: "nihao4".to_owned()
            }
        );
        assert_eq!(core.state(), ImeState::Candidates);
        action(core.handle_key_down(key(Key::Backspace, 0x08)));
        let commit = action(core.handle_key_down(key(Key::Digit(3), 0x33)));
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "泥豪".to_owned()
            }
        );
    }

    #[test]
    fn page_keys_are_consumed_during_active_composition_even_without_a_page_move() {
        let mut composing = ImeCore::new();
        assert!(composing.set_system_lexicon(system_lexicon()));
        composing.activate(ContextId(73));
        let start = action(composing.handle_key_down(letter('q')));
        assert_eq!(
            start.kind,
            DocumentActionKind::Start {
                preedit: "q".to_owned()
            }
        );
        assert_eq!(composing.state(), ImeState::Composing);
        assert!(composing.candidate_snapshot().is_none());

        for (key_value, virtual_key) in [(Key::PageUp, 0x21), (Key::PageDown, 0x22)] {
            let event = key(key_value, virtual_key);
            assert!(composing.test_key_down(event));
            assert_eq!(
                composing.handle_key_down(event),
                KeyOutcome::Consumed { action: None }
            );
            assert_eq!(composing.raw(), "q");
            assert_eq!(composing.state(), ImeState::Composing);
        }

        let mut candidates = fixture_core();
        candidates.activate(ContextId(74));
        type_raw(&mut candidates, "nihao");
        assert_eq!(
            candidates
                .candidate_snapshot()
                .expect("single-page candidates")
                .page_count(),
            1
        );
        for (key_value, virtual_key) in [(Key::PageUp, 0x21), (Key::PageDown, 0x22)] {
            let event = key(key_value, virtual_key);
            assert!(candidates.test_key_down(event));
            assert_eq!(
                candidates.handle_key_down(event),
                KeyOutcome::Consumed { action: None }
            );
            assert_eq!(candidates.raw(), "nihao");
        }
    }

    #[test]
    fn m02_page_navigation_freezes_and_rejects_newer_snapshot() {
        let mut core = fixture_core();
        core.activate(ContextId(24));
        action(core.handle_key_down(letter('n')));
        let entries = (0..12)
            .map(|index| candidate(index + 1, &format!("候选{}", index + 1)))
            .collect::<Vec<_>>();
        let snapshot = CandidateSnapshot::new(
            core.context_id().expect("active context"),
            core.context_epoch(),
            core.generation(),
            50,
            entries.clone(),
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid injected snapshot");
        assert!(core.accept_candidate_snapshot(snapshot));
        assert!(core.handle_key_down(key(Key::PageDown, 0x22)).is_consumed());
        let selected = core.candidate_snapshot().expect("selected snapshot");
        assert_eq!(selected.page_start(), CANDIDATE_PAGE_SIZE);
        assert_eq!(
            selected.selected_id(),
            CandidateId(u64::try_from(CANDIDATE_PAGE_SIZE + 1).unwrap())
        );
        assert!(selected.interaction_locked());

        let newer = CandidateSnapshot::new(
            core.context_id().expect("active context"),
            core.context_epoch(),
            core.generation(),
            99,
            entries,
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid newer snapshot");
        assert!(!core.accept_candidate_snapshot(newer));
        assert_eq!(
            core.candidate_snapshot()
                .expect("frozen snapshot")
                .selected_id(),
            CandidateId(u64::try_from(CANDIDATE_PAGE_SIZE + 1).unwrap())
        );
    }

    #[test]
    fn context_preview_does_not_reorder_select_or_invalidate_click_and_rejects_old_input() {
        let mut core = fixture_core();
        core.activate(ContextId(73));
        type_raw(&mut core, "nihao");
        let reranked = ime_types::ContextPreview {
            state: ime_types::ContextPreviewState::Ready,
            entries: vec![ime_types::ContextPreviewEntry {
                text: "你号".into(),
                score: 0.8,
                original_rank: 2,
                partial: false,
                consumed_input_bytes: 5,
            }],
        };
        core.candidates
            .as_mut()
            .unwrap()
            .set_rerank_preview(reranked.clone());
        let original = core.candidate_snapshot().unwrap().clone();
        let preview = ime_types::ContextPreview {
            state: ime_types::ContextPreviewState::Ready,
            entries: vec![ime_types::ContextPreviewEntry {
                partial: false,
                text: "拟好".into(),
                score: 0.5,
                original_rank: 2,
                consumed_input_bytes: 5,
            }],
        };
        assert!(core.apply_context_preview(
            original.context_id(),
            original.context_epoch(),
            original.generation(),
            preview.clone()
        ));
        let shown = core.candidate_snapshot().unwrap();
        assert_eq!(shown.entries(), original.entries());
        assert_eq!(shown.selected_id(), original.selected_id());
        assert_eq!(shown.revision(), original.revision());
        assert_eq!(shown.rerank_preview(), Some(&reranked));
        assert!(!core.apply_context_preview(
            ContextId(74),
            original.context_epoch(),
            original.generation(),
            preview.clone()
        ));
        type_raw(&mut core, "m");
        assert!(!core.apply_context_preview(
            original.context_id(),
            original.context_epoch(),
            original.generation(),
            preview
        ));
    }

    #[test]
    fn m02_host_behavior_uses_stable_id_and_current_revision() {
        let mut core = fixture_core();
        core.activate(ContextId(25));
        type_raw(&mut core, "nihao");
        let (candidate_id, initial_revision) = {
            let snapshot = core.candidate_snapshot().expect("candidate snapshot");
            (snapshot.entries()[1].id(), snapshot.revision())
        };

        assert!(!core.select_candidate(candidate_id, initial_revision + 1));
        assert!(core.select_candidate(candidate_id, initial_revision));
        let selected = core.candidate_snapshot().expect("selected snapshot");
        assert_eq!(selected.selected_id(), candidate_id);
        assert_eq!(core.state(), ImeState::Selecting);

        assert!(
            core.finalize_candidate(candidate_id, initial_revision)
                .is_none(),
            "the pre-selection revision must be stale after interaction"
        );
        let selected_revision = core
            .candidate_snapshot()
            .expect("selected snapshot")
            .revision();
        let selected_generation = core.generation();
        let commit = action(
            core.finalize_candidate(candidate_id, selected_revision)
                .expect("current host selection commits"),
        );
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "你号".to_owned()
            }
        );
        assert_eq!(commit.selected_candidate_id, Some(candidate_id));
        assert_eq!(
            commit.generation.0,
            selected_generation.0 + 1,
            "candidate feedback identifies the source decode by the pre-commit generation"
        );
        assert!(core.candidate_snapshot().is_none());
    }

    #[test]
    fn m02_host_abort_rejects_stale_revision_and_cancels_once() {
        let mut core = fixture_core();
        core.activate(ContextId(26));
        type_raw(&mut core, "zhongwen");
        let revision = core
            .candidate_snapshot()
            .expect("candidate snapshot")
            .revision();

        assert!(core.abort_candidates(revision + 1).is_none());
        let cancel = action(
            core.abort_candidates(revision)
                .expect("current host UI can cancel"),
        );
        assert_eq!(cancel.kind, DocumentActionKind::Cancel);
        assert!(core.abort_candidates(revision).is_none());
    }

    #[test]
    fn integrated_search_finalize_commits_raw_text_not_first_candidate() {
        let mut core = fixture_core();
        core.activate(ContextId(27));
        type_raw(&mut core, "nihao");
        let revision = core
            .candidate_snapshot()
            .expect("candidate snapshot")
            .revision();

        assert!(core.finalize_exact_composition(revision + 1).is_none());
        let commit = action(
            core.finalize_exact_composition(revision)
                .expect("current integrated UI finalizes exact composition"),
        );
        assert_eq!(
            commit.kind,
            DocumentActionKind::Commit {
                text: "nihao".to_owned()
            }
        );
        assert!(core.raw().is_empty());
        assert!(core.candidate_snapshot().is_none());
        assert_eq!(core.state(), ImeState::Idle);
        assert!(core.finalize_exact_composition(revision).is_none());
    }

    fn host_snapshot(core: &ImeCore, entries: Vec<CandidateEntry>) -> CandidateSnapshot {
        let revision = core
            .candidate_snapshot()
            .map_or(1, |snapshot| snapshot.revision().saturating_add(1));
        let selected = entries[0].id();
        CandidateSnapshot::new(
            core.context_id().unwrap(),
            core.context_epoch(),
            core.generation(),
            revision,
            entries,
            selected,
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap()
    }

    fn host_candidate(id: u64, text: &str, raw: &str, consumed: usize) -> CandidateEntry {
        CandidateEntry::new(
            CandidateId(id),
            text,
            Some(raw.to_owned()),
            consumed,
            CandidateSource::Model,
            1.0,
            None,
        )
        .unwrap()
    }

    fn committed(outcome: KeyOutcome) -> Option<String> {
        match outcome {
            KeyOutcome::Consumed {
                action:
                    Some(DocumentAction {
                        kind: DocumentActionKind::Commit { text },
                        ..
                    }),
            } => Some(text),
            _ => None,
        }
    }

    fn updated(outcome: KeyOutcome) -> Option<String> {
        match outcome {
            KeyOutcome::Consumed {
                action:
                    Some(DocumentAction {
                        kind: DocumentActionKind::Update { preedit },
                        ..
                    }),
            } => Some(preedit),
            _ => None,
        }
    }

    fn kinds(actions: Vec<DocumentAction>) -> Vec<DocumentActionKind> {
        actions.into_iter().map(|action| action.kind).collect()
    }

    fn commit(text: &str) -> DocumentActionKind {
        DocumentActionKind::Commit {
            text: text.to_owned(),
        }
    }

    fn answer(core: &mut ImeCore, entries: Vec<CandidateEntry>) {
        let snapshot = host_snapshot(core, entries);
        assert!(core.accept_candidate_snapshot(snapshot));
    }

    fn press(core: &mut ImeCore, key_value: Key) -> KeyOutcome {
        core.handle_key_down(key(key_value, 0x20))
    }

    #[test]
    fn space_before_the_first_host_reply_commits_once_the_host_answers() {
        let mut core = ImeCore::new();
        core.activate(ContextId(901));
        type_raw(&mut core, "hao");
        assert!(core.awaiting_host_candidates());

        // The pinyin, its generation and the Decode on its way stay; the Space is shown and kept.
        let generation = core.generation();
        let space = press(&mut core, Key::Space);
        assert_eq!(updated(space).as_deref(), Some("hao "));
        assert_eq!(core.raw(), "hao");
        assert_eq!(core.generation(), generation);
        assert!(core.has_queued_keys());
        assert!(core.replay_queued_keys().is_empty(), "still waiting for the host");

        answer(&mut core, vec![host_candidate(1, "好", "hao", 3)]);
        assert!(!core.awaiting_host_candidates());
        let actions = core.replay_queued_keys();
        assert_eq!(actions[0].selected_candidate_id, Some(CandidateId(1)));
        assert_eq!(kinds(actions), vec![commit("好")]);
        assert!(!core.has_queued_keys());
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn punctuation_while_the_last_letter_is_pending_waits_for_its_candidates() {
        let mut core = ImeCore::new();
        core.activate(ContextId(902));
        type_raw(&mut core, "haod");
        answer(
            &mut core,
            vec![
                host_candidate(1, "好的", "haod", 4),
                host_candidate(2, "好", "haod", 3),
            ],
        );
        type_raw(&mut core, "e");
        assert!(core.awaiting_host_candidates());
        assert!(core.candidate_snapshot().unwrap().carried_prefix());

        let comma = core.handle_key_down(key(Key::Literal("，"), 0xbc));
        assert_eq!(updated(comma).as_deref(), Some("haode，"));
        assert_eq!(core.raw(), "haode");

        answer(&mut core, vec![host_candidate(3, "好的", "haode", 5)]);
        assert_eq!(kinds(core.replay_queued_keys()), vec![commit("好的，")]);
    }

    #[test]
    fn keys_after_a_prefix_selection_replay_as_if_the_host_were_fast() {
        let mut core = ImeCore::new();
        core.activate(ContextId(903));
        type_raw(&mut core, "womenzoule");
        answer(&mut core, vec![host_candidate(1, "我们", "womenzoule", 5)]);
        let first = press(&mut core, Key::Space);
        assert_eq!(committed(first), None);
        assert_eq!(core.raw(), "zoule");
        assert!(core.awaiting_host_candidates());

        assert_eq!(
            updated(core.handle_key_down(key(Key::Digit(1), 0x31))).as_deref(),
            Some("我们zoule1")
        );
        assert_eq!(
            updated(press(&mut core, Key::Space)).as_deref(),
            Some("我们zoule1 ")
        );

        // 1 picks 走了 and ends the composition; the Space after it reaches the document as text.
        answer(&mut core, vec![host_candidate(2, "走了", "zoule", 5)]);
        assert_eq!(
            kinds(core.replay_queued_keys()),
            vec![
                commit("我们走了"),
                DocumentActionKind::Insert {
                    text: " ".to_owned()
                }
            ]
        );
    }

    #[test]
    fn letters_after_a_queued_pick_start_the_next_composition() {
        let mut core = ImeCore::new();
        core.activate(ContextId(905));
        type_raw(&mut core, "doushangchuan");
        press(&mut core, Key::Space);
        type_raw(&mut core, "wo");
        assert_eq!(core.raw(), "doushangchuan", "queued letters are not more pinyin");
        assert_eq!(core.queued_display(), " wo");

        answer(
            &mut core,
            vec![host_candidate(1, "都上传", "doushangchuan", 13)],
        );
        assert_eq!(
            kinds(core.replay_queued_keys()),
            vec![
                commit("都上传"),
                DocumentActionKind::Start {
                    preedit: "wo".to_owned()
                }
            ]
        );
        assert_eq!(core.raw(), "wo");
        assert!(core.awaiting_host_candidates());
        assert!(!core.has_queued_keys());
    }

    #[test]
    fn replay_stops_at_the_next_pick_and_shows_what_still_waits() {
        let mut core = ImeCore::new();
        core.activate(ContextId(906));
        type_raw(&mut core, "haode");
        core.handle_key_down(key(Key::Literal("，"), 0xbc));
        type_raw(&mut core, "wo");
        press(&mut core, Key::Space);
        type_raw(&mut core, "a");

        answer(&mut core, vec![host_candidate(1, "好的", "haode", 5)]);
        assert_eq!(
            kinds(core.replay_queued_keys()),
            vec![
                commit("好的，"),
                DocumentActionKind::Start {
                    preedit: "wo a".to_owned()
                }
            ]
        );
        assert_eq!(core.raw(), "wo");
        assert_eq!(core.queued_key_count(), 2);

        answer(&mut core, vec![host_candidate(2, "我", "wo", 2)]);
        assert_eq!(
            kinds(core.replay_queued_keys()),
            vec![
                commit("我"),
                DocumentActionKind::Start {
                    preedit: "a".to_owned()
                }
            ]
        );
    }

    #[test]
    fn backspace_takes_back_queued_keys_then_the_pending_pick() {
        let mut core = ImeCore::new();
        core.activate(ContextId(907));
        type_raw(&mut core, "hao");
        press(&mut core, Key::Space);
        type_raw(&mut core, "w");
        let backspace = core.handle_key_down(key(Key::Backspace, 0x08));
        assert_eq!(updated(backspace).as_deref(), Some("hao "));
        let backspace = core.handle_key_down(key(Key::Backspace, 0x08));
        assert_eq!(updated(backspace).as_deref(), Some("hao"));
        assert!(!core.has_queued_keys());
        assert_eq!(core.raw(), "hao");

        answer(&mut core, vec![host_candidate(1, "好", "hao", 3)]);
        assert!(core.replay_queued_keys().is_empty());
        assert_eq!(committed(press(&mut core, Key::Space)).as_deref(), Some("好"));
    }

    #[test]
    fn enter_commits_the_queued_keys_as_typed_and_escape_cancels_them() {
        let mut core = ImeCore::new();
        core.activate(ContextId(908));
        type_raw(&mut core, "hao");
        press(&mut core, Key::Space);
        core.handle_key_down(key(Key::Literal("\""), 0xde));
        type_raw(&mut core, "wo");
        assert_eq!(core.queued_display(), " “wo");
        let enter = core.handle_key_down(key(Key::Enter, 0x0d));
        assert_eq!(committed(enter).as_deref(), Some("hao “wo"));
        assert!(!core.has_queued_keys());
        assert_eq!(core.state(), ImeState::Idle);
        // The opening quote was committed, so the next one closes.
        assert_eq!(
            action(core.handle_key_down(key(Key::Literal("\""), 0xde))).kind,
            DocumentActionKind::Insert {
                text: "”".to_owned()
            }
        );

        type_raw(&mut core, "hao");
        press(&mut core, Key::Space);
        type_raw(&mut core, "w");
        let escape = action(core.handle_key_down(key(Key::Escape, 0x1b)));
        assert_eq!(escape.kind, DocumentActionKind::Cancel);
        assert!(!core.has_queued_keys());
        assert!(core.raw().is_empty());
    }

    #[test]
    fn a_host_that_settles_without_candidates_commits_the_letters_for_the_queued_space() {
        let mut core = ImeCore::new();
        core.activate(ContextId(909));
        type_raw(&mut core, "xq");
        press(&mut core, Key::Space);
        let generation = core.generation();
        assert!(core.settle_host_candidates(core.context_epoch(), generation));
        assert_eq!(kinds(core.replay_queued_keys()), vec![commit("xq")]);
    }

    #[test]
    fn a_queued_digit_picks_that_slot_of_the_answer() {
        let mut core = ImeCore::new();
        core.activate(ContextId(910));
        type_raw(&mut core, "shi");
        core.handle_key_down(key(Key::Digit(2), 0x32));
        answer(
            &mut core,
            vec![host_candidate(1, "是", "shi", 3), host_candidate(2, "时", "shi", 3)],
        );
        assert_eq!(kinds(core.replay_queued_keys()), vec![commit("时")]);
    }

    #[test]
    fn leaving_the_document_discards_queued_keys_and_the_queue_is_bounded() {
        let mut core = ImeCore::new();
        core.activate(ContextId(911));
        type_raw(&mut core, "hao");
        press(&mut core, Key::Space);
        for _ in 0..(MAX_QUEUED_KEYS + 6) {
            core.handle_key_down(letter('a'));
        }
        assert_eq!(core.queued_key_count(), MAX_QUEUED_KEYS);
        assert_eq!(
            core.handle_key_down(key(Key::ArrowDown, 0x28)),
            KeyOutcome::Consumed { action: None }
        );
        core.focus_lost();
        assert!(!core.has_queued_keys());
        assert!(core.replay_queued_keys().is_empty());
    }

    #[test]
    fn settled_input_without_candidates_and_enter_still_commit_the_letters() {
        let mut core = ImeCore::new();
        core.activate(ContextId(904));
        type_raw(&mut core, "xq");
        let generation = core.generation();
        assert!(!core.settle_host_candidates(core.context_epoch(), Generation(0)));
        assert!(core.settle_host_candidates(core.context_epoch(), generation));
        assert!(!core.awaiting_host_candidates());
        let space = core.handle_key_down(key(Key::Space, 0x20));
        assert_eq!(committed(space).as_deref(), Some("xq"));

        type_raw(&mut core, "hao");
        assert!(core.awaiting_host_candidates());
        let enter = core.handle_key_down(key(Key::Enter, 0x0d));
        assert_eq!(committed(enter).as_deref(), Some("hao"));
        assert!(!core.awaiting_host_candidates());
    }

    #[test]
    fn apostrophe_separates_syllables_in_composition_while_idle_keeps_chinese_quotes() {
        let mut core = ImeCore::new();
        let lexicon = Arc::new(
            ime_lexicon::Lexicon::from_bytes(
                ime_lexicon::encode(&[
                    ime_lexicon::SourceEntry {
                        term: "相爱".into(),
                        pinyin: "xiang ai".into(),
                        weight: 60_000.0,
                    },
                    ime_lexicon::SourceEntry {
                        term: "先改".into(),
                        pinyin: "xian gai".into(),
                        weight: 3000.0,
                    },
                    ime_lexicon::SourceEntry {
                        term: "先".into(),
                        pinyin: "xian".into(),
                        weight: 9000.0,
                    },
                    ime_lexicon::SourceEntry {
                        term: "改".into(),
                        pinyin: "gai".into(),
                        weight: 7000.0,
                    },
                    ime_lexicon::SourceEntry {
                        term: "这个".into(),
                        pinyin: "zhe ge".into(),
                        weight: 80_000.0,
                    },
                ])
                .unwrap(),
            )
            .unwrap(),
        );
        assert!(core.set_system_lexicon(lexicon));
        core.activate(ContextId(950));

        // Idle `'` still inserts paired Chinese single quotes.
        assert_eq!(quote(&mut core, "'"), "‘");
        assert_eq!(quote(&mut core, "'"), "’");

        // Inside pinyin composition, `'` separates `xian` from `gaizhege` instead of committing `‘`.
        type_raw(&mut core, "xian");
        let sep = action(core.handle_key_down(key(Key::Literal("'"), 0xde)));
        assert_eq!(sep.kind, DocumentActionKind::Update { preedit: "xian'".into() });
        type_raw(&mut core, "gaizhege");
        assert_eq!(core.raw(), "xian'gaizhege");
        let snap = core.candidate_snapshot().expect("candidates for xian'gaizhege");
        assert_eq!(snap.entries()[0].text(), "先改这个");
        assert_eq!(snap.entries()[0].consumed_input_bytes(), 13);

        // Selecting partial `先` (slot 3: whole=先改这个, prefix=先改, single=先) drains `xian'` (5 bytes).
        let pick_single = action(core.handle_key_down(key(Key::Digit(3), 0x33)));
        assert_eq!(
            pick_single.kind,
            DocumentActionKind::Update {
                preedit: "先gaizhege".into()
            }
        );
        assert_eq!(core.raw(), "gaizhege");
        let finish = core.handle_key_down(key(Key::Space, 0x20));
        assert_eq!(committed(finish).as_deref(), Some("先改这个"));
    }

    #[test]
    fn queued_apostrophes_separate_pinyin_deduplicate_and_preserve_quote_pairing() {
        let mut core = ImeCore::new();
        core.activate(ContextId(951));
        type_raw(&mut core, "nihao");
        assert!(core.awaiting_host_candidates());
        assert!(core.incoming_key_accepts_syllable_separator());

        // Queue `<Space>`, then `xian''gai`: duplicate `'` stays a single separator, not `‘`.
        let _ = core.handle_key_down(key(Key::Space, 0x20));
        assert!(
            !core.incoming_key_accepts_syllable_separator(),
            "immediately after queued Space, incoming `'` is punctuation rather than a separator"
        );
        for (ch, vk) in [('x', 0x58), ('i', 0x49), ('a', 0x41), ('n', 0x4e)] {
            let _ = core.handle_key_down(key(Key::Letter(ch), vk));
        }
        assert!(core.incoming_key_accepts_syllable_separator());
        let _ = core.handle_key_down(key(Key::Literal("'"), 0xde));
        assert!(core.incoming_key_accepts_syllable_separator());
        let after_dup = action(core.handle_key_down(key(Key::Literal("'"), 0xde)));
        assert_eq!(
            after_dup.kind,
            DocumentActionKind::Update {
                preedit: "nihao xian'".into()
            }
        );
        for (ch, vk) in [('g', 0x47), ('a', 0x41), ('i', 0x49)] {
            let _ = core.handle_key_down(key(Key::Letter(ch), vk));
        }
        assert_eq!(core.queued_display(), " xian'gai");

        // Supply host answer for `nihao`; replay should commit `你好` and batch `xian'gai` once.
        answer(&mut core, vec![host_candidate(1, "你好", "ni hao", 5)]);
        assert_eq!(
            kinds(core.replay_queued_keys()),
            vec![
                DocumentActionKind::Commit { text: "你好".into() },
                DocumentActionKind::Start {
                    preedit: "xian'gai".into()
                },
            ]
        );
        assert_eq!(core.raw(), "xian'gai");

        // Cancelling and typing an idle quote must still open with `‘` (quote parity untouched).
        let _ = core.handle_key_down(key(Key::Escape, 0x1b));
        assert_eq!(quote(&mut core, "'"), "‘");
    }

    #[test]
    fn horizontal_candidates_use_left_right_to_select_and_up_down_to_page() {
        let mut core = ImeCore::with_test_fixture();
        assert!(!core.candidate_orientation_horizontal());
        core.activate(ContextId(88));
        let start = action(core.handle_key_down(letter('n')));
        core.acknowledge_action(&start);
        let entries = (0..10)
            .map(|index| candidate(index + 1, &format!("候选{}", index + 1)))
            .collect::<Vec<_>>();
        let snapshot = CandidateSnapshot::new(
            core.context_id().expect("active context"),
            core.context_epoch(),
            core.generation(),
            50,
            entries,
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid multi-page snapshot");
        assert!(core.accept_candidate_snapshot(snapshot));

        // Vertical mode passes ArrowLeft/ArrowRight through.
        assert!(!core.test_key_down(key(Key::ArrowLeft, 0x25)));
        assert!(!core.test_key_down(key(Key::ArrowRight, 0x27)));

        // Horizontal mode accepts ArrowLeft/ArrowRight for item selection and ArrowUp/Down for paging.
        let mut core = ImeCore::with_test_fixture();
        core.set_candidate_orientation(true);
        assert!(core.candidate_orientation_horizontal());
        core.activate(ContextId(89));
        let start = action(core.handle_key_down(letter('n')));
        core.acknowledge_action(&start);
        let entries = (0..10)
            .map(|index| candidate(index + 1, &format!("候选{}", index + 1)))
            .collect::<Vec<_>>();
        let snapshot = CandidateSnapshot::new(
            core.context_id().expect("active context"),
            core.context_epoch(),
            core.generation(),
            51,
            entries,
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid multi-page snapshot");
        assert!(core.accept_candidate_snapshot(snapshot));
        assert!(core.test_key_down(key(Key::ArrowLeft, 0x25)));
        assert!(core.test_key_down(key(Key::ArrowRight, 0x27)));

        let first_id = core.candidate_snapshot().unwrap().page_entries()[0].id();
        let second_id = core.candidate_snapshot().unwrap().page_entries()[1].id();
        assert_eq!(core.candidate_snapshot().unwrap().selected_id(), first_id);

        assert_eq!(
            core.handle_key_down(key(Key::ArrowRight, 0x27)),
            KeyOutcome::Consumed { action: None }
        );
        assert_eq!(core.candidate_snapshot().unwrap().selected_id(), second_id);

        assert_eq!(
            core.handle_key_down(key(Key::ArrowLeft, 0x25)),
            KeyOutcome::Consumed { action: None }
        );
        assert_eq!(core.candidate_snapshot().unwrap().selected_id(), first_id);

        // ArrowDown pages forward and ArrowUp pages back in horizontal mode.
        assert_eq!(
            core.handle_key_down(key(Key::ArrowDown, 0x28)),
            KeyOutcome::Consumed { action: None }
        );
        assert_eq!(core.candidate_snapshot().unwrap().current_page(), 1);
        assert_eq!(
            core.handle_key_down(key(Key::ArrowUp, 0x26)),
            KeyOutcome::Consumed { action: None }
        );
        assert_eq!(core.candidate_snapshot().unwrap().current_page(), 0);
    }

    #[test]
    fn mid_composition_orientation_change_waits_until_idle() {
        let mut core = ImeCore::new();
        core.activate(ContextId(92));
        let start = action(core.handle_key_down(letter('n')));
        core.acknowledge_action(&start);
        let entries = (0..5)
            .map(|index| candidate(index + 1, &format!("候选{}", index + 1)))
            .collect::<Vec<_>>();
        let snapshot = CandidateSnapshot::new(
            core.context_id().expect("active context"),
            core.context_epoch(),
            core.generation(),
            10,
            entries,
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid snapshot");
        assert!(core.accept_candidate_snapshot(snapshot));
        assert!(!core.candidate_orientation_horizontal());

        // Switching to horizontal while composing keeps vertical arrow keys for this session.
        core.set_candidate_orientation(true);
        assert!(!core.candidate_orientation_horizontal());
        assert!(!core.test_key_down(key(Key::ArrowRight, 0x27)));

        let second_id = core.candidate_snapshot().unwrap().page_entries()[1].id();
        assert_eq!(
            core.handle_key_down(key(Key::ArrowDown, 0x28)),
            KeyOutcome::Consumed { action: None }
        );
        assert_eq!(core.candidate_snapshot().unwrap().selected_id(), second_id);

        // Once cancelled back to Idle, the pending horizontal setting activates cleanly.
        let cancel = action(core.handle_key_down(key(Key::Escape, 0x1B)));
        core.acknowledge_action(&cancel);
        assert!(core.candidate_orientation_horizontal());
        let start2 = action(core.handle_key_down(letter('n')));
        core.acknowledge_action(&start2);
        assert!(core.test_key_down(key(Key::ArrowRight, 0x27)));
    }

    #[test]
    fn slash_composition_preserves_case_unicode_hex_digits_and_path_commit() {
        let mut core = ImeCore::new();
        core.activate(ContextId(93));

        // `/` starts slash composition; pressing `/` again commits `、` cleanly.
        let s1 = action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        core.acknowledge_action(&s1);
        assert!(core.is_slash_composition());
        assert_eq!(core.raw(), "/");
        let c1 = action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        core.acknowledge_action(&c1);
        assert_eq!(c1.kind, DocumentActionKind::Commit { text: "、".to_owned() });
        assert!(!core.is_slash_composition());

        // Inside `/u`, digits `2`, `2`, `1`, `a` are NOT candidate picks even while awaiting host.
        let s2 = action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        core.acknowledge_action(&s2);
        let u = action(core.handle_key_down(letter('u')));
        core.acknowledge_action(&u);
        for d in [2_u8, 2, 1] {
            let act = action(core.handle_key_down(key(Key::Digit(d), 0x30 + u16::from(d))));
            core.acknowledge_action(&act);
        }
        let a = action(core.handle_key_down(letter('a')));
        core.acknowledge_action(&a);
        assert_eq!(core.raw(), "/u221a");
        assert!(core.trailing_ascii().is_empty());

        // Simulate host settling an unmatched path; pressing `/` passes `/u221a/` through literally.
        core.settle_host_candidates(core.context_epoch(), core.generation());
        let commit_path = action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        core.acknowledge_action(&commit_path);
        assert_eq!(
            commit_path.kind,
            DocumentActionKind::Commit {
                text: "/u221a/".to_owned()
            }
        );

        // Uppercase letters inside slash composition stay in `raw` (not `trailing_ascii`).
        let s3 = action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        core.acknowledge_action(&s3);
        let cap_d = action(core.handle_key_down(KeyEvent {
            key: Key::Letter('D'),
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            identity: KeyIdentity {
                virtual_key: 0x44,
                scan_code: 0,
            },
        }));
        core.acknowledge_action(&cap_d);
        assert_eq!(core.raw(), "/D");
        assert!(core.trailing_ascii().is_empty());

        // Hyphen `-` stays inside slash queries (e.g. `/utf-8/`).
        let cancel_s3 = action(core.handle_key_down(key(Key::Escape, 0x1B)));
        core.acknowledge_action(&cancel_s3);
        let s4 = action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        core.acknowledge_action(&s4);
        for ch in ['u', 't', 'f'] {
            let a = action(core.handle_key_down(letter(ch)));
            core.acknowledge_action(&a);
        }
        let hyphen = action(core.handle_key_down(key(Key::Literal("-"), 0xBD)));
        core.acknowledge_action(&hyphen);
        let d8 = action(core.handle_key_down(key(Key::Digit(8), 0x38)));
        core.acknowledge_action(&d8);
        assert!(core.has_queued_keys());
        assert!(core.settle_host_candidates(core.context_epoch(), core.generation()));
        for act in core.replay_queued_keys() {
            core.acknowledge_action(&act);
        }
        assert_eq!(core.raw(), "/utf-8");
        core.settle_host_candidates(core.context_epoch(), core.generation());
        let commit_utf8 = action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        assert_eq!(
            commit_utf8.kind,
            DocumentActionKind::Commit {
                text: "/utf-8/".to_owned()
            }
        );
    }

    #[test]
    fn single_initial_preview_routes_digits_and_code_ops_while_space_and_tab_select_han() {
        let make_preview = |core: &ImeCore, raw: &str, terms: &[(&str, &str)]| {
            let entries = terms
                .iter()
                .enumerate()
                .map(|(i, (text, py))| {
                    CandidateEntry::new(
                        CandidateId((i as u64) + 100),
                        *text,
                        Some((*py).to_owned()),
                        raw.len(),
                        CandidateSource::Model,
                        10.0 - (i as f32),
                        None,
                    )
                    .unwrap()
                })
                .collect::<Vec<_>>();
            let selected = entries[0].id();
            CandidateSnapshot::new(
                core.context_id().unwrap(),
                core.context_epoch(),
                core.generation(),
                core.next_candidate_revision + 1,
                entries,
                selected,
                0,
                CANDIDATE_PAGE_SIZE,
                false,
            )
            .unwrap()
            .as_single_initial_preview()
        };

        // 1. Space, Chinese punctuation, and Enter on `d` preview.
        let mut core = ImeCore::new();
        core.activate(ContextId(920));
        type_raw(&mut core, "d");
        let snap = make_preview(&core, "d", &[("的", "de"), ("到", "dao"), ("大", "da")]);
        assert!(core.accept_candidate_snapshot(snap));
        assert!(core.is_lone_consonant_preview());
        assert_eq!(
            committed(core.handle_key_down(key(Key::Space, 0x20))).as_deref(),
            Some("的")
        );

        type_raw(&mut core, "d");
        let snap = make_preview(&core, "d", &[("的", "de"), ("到", "dao"), ("大", "da")]);
        assert!(core.accept_candidate_snapshot(snap));
        assert_eq!(
            committed(core.handle_key_down(key(Key::Literal("，"), 0xBC))).as_deref(),
            Some("的，")
        );

        type_raw(&mut core, "d");
        let snap = make_preview(&core, "d", &[("的", "de"), ("到", "dao"), ("大", "da")]);
        assert!(core.accept_candidate_snapshot(snap));
        assert_eq!(
            committed(core.handle_key_down(key(Key::Enter, 0x0D))).as_deref(),
            Some("d")
        );

        // 2. Digits in preview pass into trailing_ascii (`p20`, `p2x`, `p2` + Backspace).
        type_raw(&mut core, "p");
        let snap = make_preview(&core, "p", &[("怕", "pa"), ("平", "ping"), ("跑", "pao")]);
        assert!(core.accept_candidate_snapshot(snap));
        assert_eq!(
            updated(core.handle_key_down(key(Key::Digit(2), 0x32))).as_deref(),
            Some("p2")
        );
        assert!(!core.awaiting_host_candidates());
        assert_eq!(
            updated(core.handle_key_down(key(Key::Digit(0), 0x30))).as_deref(),
            Some("p20")
        );
        assert_eq!(
            committed(core.handle_key_down(key(Key::Enter, 0x0D))).as_deref(),
            Some("p20")
        );

        type_raw(&mut core, "p");
        let snap = make_preview(&core, "p", &[("怕", "pa"), ("平", "ping")]);
        assert!(core.accept_candidate_snapshot(snap));
        assert_eq!(
            updated(core.handle_key_down(key(Key::Digit(2), 0x32))).as_deref(),
            Some("p2")
        );
        assert_eq!(
            updated(core.handle_key_down(letter('x'))).as_deref(),
            Some("p2x")
        );
        assert_eq!(core.mixed_ascii_prefix(), Some("p2"));
        assert_eq!(core.raw(), "x");
        assert!(core.settle_host_candidates(core.context_epoch(), core.generation()));
        assert_eq!(
            committed(core.handle_key_down(key(Key::Space, 0x20))).as_deref(),
            Some("p2x")
        );

        type_raw(&mut core, "p");
        let snap = make_preview(&core, "p", &[("怕", "pa"), ("平", "ping")]);
        assert!(core.accept_candidate_snapshot(snap));
        assert_eq!(
            updated(core.handle_key_down(key(Key::Digit(2), 0x32))).as_deref(),
            Some("p2")
        );
        assert_eq!(
            updated(core.handle_key_down(key(Key::Backspace, 0x08))).as_deref(),
            Some("p")
        );
        assert!(core.awaiting_host_candidates());
        let _ = core.handle_key_down(key(Key::Escape, 0x1B));

        // 3. Uppercase letters (`gRPC`) and ASCII code operators (`c+`, `c#`, `x@`) stay ASCII.
        type_raw(&mut core, "g");
        let snap = make_preview(&core, "g", &[("个", "ge"), ("过", "guo")]);
        assert!(core.accept_candidate_snapshot(snap));
        for ch in ['R', 'P', 'C'] {
            let _ = core.handle_key_down(letter(ch));
        }
        assert_eq!(
            committed(core.handle_key_down(key(Key::Space, 0x20))).as_deref(),
            Some("gRPC")
        );

        for (init, op, expected) in [('c', "+", "c+"), ('c', "#", "c#"), ('x', "@", "x@")] {
            type_raw(&mut core, &init.to_string());
            let snap = make_preview(&core, &init.to_string(), &[("次", "ci"), ("从", "cong")]);
            assert!(core.accept_candidate_snapshot(snap));
            assert_eq!(
                committed(core.handle_key_down(key(Key::Literal(op), 0))).as_deref(),
                Some(expected)
            );
        }

        // 4. Tab enters Selecting (`d + Tab + Space` -> 2nd; `d + Tab + 3` -> 3rd), and `d' + 2` -> 2nd.
        type_raw(&mut core, "d");
        let snap = make_preview(&core, "d", &[("的", "de"), ("到", "dao"), ("大", "da")]);
        assert!(core.accept_candidate_snapshot(snap));
        assert!(core.handle_key_down(key(Key::Tab, 0x09)).is_consumed());
        assert_eq!(core.state(), ImeState::Selecting);
        assert_eq!(
            committed(core.handle_key_down(key(Key::Space, 0x20))).as_deref(),
            Some("到")
        );

        type_raw(&mut core, "d");
        let snap = make_preview(&core, "d", &[("的", "de"), ("到", "dao"), ("大", "da")]);
        assert!(core.accept_candidate_snapshot(snap));
        assert!(core.handle_key_down(key(Key::Tab, 0x09)).is_consumed());
        assert_eq!(
            committed(core.handle_key_down(key(Key::Digit(3), 0x33))).as_deref(),
            Some("大")
        );

        type_raw(&mut core, "d");
        action(core.handle_key_down(key(Key::Literal("'"), 0xDE)));
        let snap = make_preview(&core, "d'", &[("的", "de"), ("到", "dao"), ("大", "da")]);
        assert!(core.accept_candidate_snapshot(snap));
        assert_eq!(
            committed(core.handle_key_down(key(Key::Digit(2), 0x32))).as_deref(),
            Some("到")
        );

        // 5. Typing a second letter does not carry single-initial preview as carried_prefix.
        type_raw(&mut core, "d");
        let snap = make_preview(&core, "d", &[("的", "de")]);
        assert!(core.accept_candidate_snapshot(snap));
        type_raw(&mut core, "a");
        let fallback = core.candidate_snapshot().expect("da fallback");
        assert!(!fallback.carried_prefix());
        assert_eq!(fallback.entries()[0].source(), CandidateSource::Fallback);
    }

    #[test]
    fn slash_digit_continuation_and_unselected_path_passthrough_work() {
        let mut core = ImeCore::new();
        core.activate(ContextId(94));

        // 1. Bare `/` has candidates ["、", "/"] but `1` extends to `/1` instead of picking `、`!
        action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        let bare_snap = CandidateSnapshot::new(
            ContextId(94),
            core.context_epoch(),
            core.generation(),
            core.next_candidate_revision + 1,
            vec![
                CandidateEntry::new(CandidateId(1), "、", None, 1, CandidateSource::Model, 2.0, None).unwrap(),
                CandidateEntry::new(CandidateId(2), "/", None, 1, CandidateSource::Model, 1.0, None).unwrap(),
            ],
            CandidateId(1),
            0,
            5,
            false,
        )
        .unwrap()
        .as_slash_digit_continuation();
        assert!(core.accept_candidate_snapshot(bare_snap));
        action(core.handle_key_down(key(Key::Digit(1), 0x31)));
        assert_eq!(core.raw(), "/1");

        // 2. `/sup` marked with `slash_digit_continuation` lets `1` extend to `/sup1`, whereas `/omega` without flag picks `2`.
        action(core.handle_key_down(key(Key::Escape, 0x1B)));
        action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        type_raw(&mut core, "sup");
        let sup_snap = CandidateSnapshot::new(
            ContextId(94),
            core.context_epoch(),
            core.generation(),
            core.next_candidate_revision + 1,
            vec![
                CandidateEntry::new(CandidateId(10), "²", None, 4, CandidateSource::Model, 9.0, None).unwrap(),
                CandidateEntry::new(CandidateId(11), "³", None, 4, CandidateSource::Model, 8.0, None).unwrap(),
            ],
            CandidateId(10),
            0,
            5,
            false,
        )
        .unwrap()
        .as_slash_digit_continuation();
        assert!(core.accept_candidate_snapshot(sup_snap));
        action(core.handle_key_down(key(Key::Digit(1), 0x31)));
        assert_eq!(core.raw(), "/sup1");

        action(core.handle_key_down(key(Key::Escape, 0x1B)));
        action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        type_raw(&mut core, "omega");
        let omega_snap = CandidateSnapshot::new(
            ContextId(94),
            core.context_epoch(),
            core.generation(),
            core.next_candidate_revision + 1,
            vec![
                CandidateEntry::new(CandidateId(20), "ω", None, 6, CandidateSource::Model, 9.0, None).unwrap(),
                CandidateEntry::new(CandidateId(21), "Ω", None, 6, CandidateSource::Model, 8.0, None).unwrap(),
            ],
            CandidateId(20),
            0,
            5,
            false,
        )
        .unwrap();
        assert!(core.accept_candidate_snapshot(omega_snap));
        assert_eq!(
            committed(core.handle_key_down(key(Key::Digit(2), 0x32))).as_deref(),
            Some("Ω")
        );

        // 3. Unselected `/var` + `/` passes through literally as `/var/` even when candidates exist!
        action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        type_raw(&mut core, "var");
        let var_snap = CandidateSnapshot::new(
            ContextId(94),
            core.context_epoch(),
            core.generation(),
            core.next_candidate_revision + 1,
            vec![
                CandidateEntry::new(CandidateId(30), "ϕ", None, 4, CandidateSource::Model, 9.0, None).unwrap(),
            ],
            CandidateId(30),
            0,
            5,
            false,
        )
        .unwrap();
        assert!(core.accept_candidate_snapshot(var_snap));
        assert_eq!(
            committed(core.handle_key_down(key(Key::SlashLeader, 0xBF))).as_deref(),
            Some("/var/")
        );

        // 4. 6-digit Unicode hex `/u01f680` ignores `a`/`0` and selects slot 1 on `1`.
        action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        action(core.handle_key_down(letter('u')));
        for d in [0_u8, 1] {
            action(core.handle_key_down(key(Key::Digit(d), 0x30 + u16::from(d))));
        }
        action(core.handle_key_down(letter('f')));
        for d in [6_u8, 8, 0] {
            action(core.handle_key_down(key(Key::Digit(d), 0x30 + u16::from(d))));
        }
        let hex_snap = CandidateSnapshot::new(
            ContextId(94),
            core.context_epoch(),
            core.generation(),
            core.next_candidate_revision + 1,
            vec![
                CandidateEntry::new(CandidateId(40), "🚀", None, 8, CandidateSource::Model, 9.0, None).unwrap(),
            ],
            CandidateId(40),
            0,
            5,
            false,
        )
        .unwrap();
        assert!(core.accept_candidate_snapshot(hex_snap));
        let _ = core.handle_key_down(letter('a'));
        let _ = core.handle_key_down(key(Key::Digit(0), 0x30));
        assert_eq!(core.raw(), "/u01f680");
        assert_eq!(
            committed(core.handle_key_down(key(Key::Digit(1), 0x31))).as_deref(),
            Some("🚀")
        );

        // 5. `/rmb1234.56` accepts single `.` and extends digits, capping after two decimal digits.
        action(core.handle_key_down(key(Key::SlashLeader, 0xBF)));
        for ch in ['r', 'm', 'b'] {
            action(core.handle_key_down(letter(ch)));
        }
        assert!(!core.slash_accepts_dot(), "integer digits required before dot");
        for d in [1_u8, 2, 3, 4] {
            action(core.handle_key_down(key(Key::Digit(d), 0x30 + u16::from(d))));
        }
        assert_eq!(core.raw(), "/rmb1234");
        assert!(core.slash_accepts_dot());
        action(core.handle_key_down(key(Key::Literal("."), 0xBE)));
        assert_eq!(core.raw(), "/rmb1234.");
        assert!(!core.slash_accepts_dot(), "second dot must be refused");
        action(core.handle_key_down(key(Key::Digit(5), 0x35)));
        action(core.handle_key_down(key(Key::Digit(6), 0x36)));
        assert_eq!(core.raw(), "/rmb1234.56");
        let rmb_snap = CandidateSnapshot::new(
            ContextId(94),
            core.context_epoch(),
            core.generation(),
            core.next_candidate_revision + 1,
            vec![
                CandidateEntry::new(
                    CandidateId(41),
                    "壹仟贰佰叁拾肆元伍角陆分",
                    None,
                    11,
                    CandidateSource::Model,
                    9.0,
                    None,
                )
                .unwrap(),
            ],
            CandidateId(41),
            0,
            5,
            false,
        )
        .unwrap();
        assert!(core.accept_candidate_snapshot(rmb_snap));
        let _ = core.handle_key_down(key(Key::Digit(7), 0x37));
        assert_eq!(core.raw(), "/rmb1234.56");
        assert_eq!(
            committed(core.handle_key_down(key(Key::Space, 0x20))).as_deref(),
            Some("壹仟贰佰叁拾肆元伍角陆分")
        );

        // 6. Whole-composition commit captures reconvert source and can reopen cleanly.
        let mut reconv = ImeCore::new();
        reconv.activate(ContextId(95));
        type_raw(&mut reconv, "hao");
        let hao_snap = CandidateSnapshot::new(
            ContextId(95),
            reconv.context_epoch(),
            reconv.generation(),
            reconv.next_candidate_revision + 1,
            vec![
                CandidateEntry::new(CandidateId(51), "好", None, 3, CandidateSource::Model, 8.0, None).unwrap(),
                CandidateEntry::new(CandidateId(52), "号", None, 3, CandidateSource::Model, 6.0, None).unwrap(),
            ],
            CandidateId(51),
            0,
            5,
            false,
        )
        .unwrap();
        assert!(reconv.accept_candidate_snapshot(hao_snap));
        assert_eq!(committed(reconv.handle_key_down(key(Key::Space, 0x20))).as_deref(), Some("好"));
        assert_eq!(reconv.take_last_commit_reconvert_source(), Some(("hao".to_owned(), Some(CandidateId(51)))));
        let reopen = reconv.start_reconvert_composition("hao").expect("reconvert starts");
        assert_eq!(reopen.kind, DocumentActionKind::Start { preedit: "hao".to_owned() });
        assert_eq!(reconv.raw(), "hao");
    }
}
