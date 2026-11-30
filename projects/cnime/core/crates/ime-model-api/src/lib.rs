#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt::{self, Display, Formatter};
use std::time::Duration;

use ime_types::{CandidateId, ContextEpoch, ContextId, Generation};

pub const MAX_RANK_CONTEXT_CHARS: usize = 64;
pub const MAX_RANK_PINYIN_BYTES: usize = 64;
pub const MAX_RANK_SYLLABLES: usize = 16;
pub const MAX_RANK_CANDIDATES: usize = 16;
pub const MAX_RANK_CANDIDATE_CHARS: usize = 8;
pub const MAX_MODEL_ID_BYTES: usize = 64;
pub const MAX_MODEL_VERSION_BYTES: usize = 32;
pub const MAX_RANK_DEADLINE_MS: u16 = 45;
pub const MAX_STRUCTURED_CONTEXT_CHARS: usize = 512;
pub const MAX_STRUCTURED_CANDIDATES: usize = 64;
pub const MAX_STRUCTURED_GENERATION_RANK: usize = 128;
pub const MAX_STRUCTURED_CANDIDATE_CHARS: usize = 64;
pub const STRUCTURED_PATH_FEATURE_DIM: usize = 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoolIdentity {
    pub context_id: ContextId,
    pub context_epoch: ContextEpoch,
    pub generation: Generation,
    pub pool_revision: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RequestIdentity {
    pub request_id: u64,
    pub pool: PoolIdentity,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankCandidate {
    stable_id: CandidateId,
    text: String,
    base_score: f32,
    base_rank: u8,
    consumed_input_bytes: usize,
}

impl RankCandidate {
    pub fn new(
        stable_id: CandidateId,
        text: impl Into<String>,
        base_score: f32,
        base_rank: u8,
        consumed_input_bytes: usize,
    ) -> Result<Self, ModelApiError> {
        let text = text.into();
        if stable_id.0 == 0 {
            return Err(ModelApiError::ZeroCandidateId);
        }
        let character_count = text.chars().count();
        if character_count == 0 || character_count > MAX_RANK_CANDIDATE_CHARS {
            return Err(ModelApiError::CandidateTextLength(character_count));
        }
        if !base_score.is_finite() {
            return Err(ModelApiError::NonFiniteBaseScore);
        }
        if consumed_input_bytes == 0 || consumed_input_bytes > MAX_RANK_PINYIN_BYTES {
            return Err(ModelApiError::ConsumedInputBytes(consumed_input_bytes));
        }
        Ok(Self {
            stable_id,
            text,
            base_score,
            base_rank,
            consumed_input_bytes,
        })
    }

    #[must_use]
    pub const fn stable_id(&self) -> CandidateId {
        self.stable_id
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub const fn base_score(&self) -> f32 {
        self.base_score
    }

    #[must_use]
    pub const fn base_rank(&self) -> u8 {
        self.base_rank
    }

    #[must_use]
    pub const fn consumed_input_bytes(&self) -> usize {
        self.consumed_input_bytes
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WholeCandidatePool {
    identity: PoolIdentity,
    normalized_pinyin: String,
    input_bytes: usize,
    syllable_count: usize,
    candidates: Vec<RankCandidate>,
}

impl WholeCandidatePool {
    pub fn new(
        identity: PoolIdentity,
        normalized_pinyin: impl Into<String>,
        input_bytes: usize,
        syllable_count: usize,
        candidates: Vec<RankCandidate>,
    ) -> Result<Self, ModelApiError> {
        let normalized_pinyin = normalized_pinyin.into();
        validate_pinyin(&normalized_pinyin, syllable_count)?;
        if input_bytes == 0 || input_bytes > MAX_RANK_PINYIN_BYTES {
            return Err(ModelApiError::PinyinLength(input_bytes));
        }
        validate_candidates(&candidates, input_bytes)?;
        Ok(Self {
            identity,
            normalized_pinyin,
            input_bytes,
            syllable_count,
            candidates,
        })
    }

    #[must_use]
    pub const fn identity(&self) -> PoolIdentity {
        self.identity
    }

    #[must_use]
    pub fn normalized_pinyin(&self) -> &str {
        &self.normalized_pinyin
    }

    #[must_use]
    pub const fn input_bytes(&self) -> usize {
        self.input_bytes
    }

    #[must_use]
    pub const fn syllable_count(&self) -> usize {
        self.syllable_count
    }

    #[must_use]
    pub fn candidates(&self) -> &[RankCandidate] {
        &self.candidates
    }

    #[must_use]
    pub fn candidate(&self, id: CandidateId) -> Option<&RankCandidate> {
        self.candidates
            .iter()
            .find(|candidate| candidate.stable_id == id)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankRequest {
    identity: RequestIdentity,
    left_context: String,
    normalized_pinyin: String,
    input_bytes: usize,
    syllable_count: usize,
    candidates: Vec<RankCandidate>,
    deadline_ms: u16,
}

impl RankRequest {
    pub fn from_pool(
        request_id: u64,
        pool: &WholeCandidatePool,
        left_context: impl Into<String>,
        deadline_ms: u16,
    ) -> Result<Self, ModelApiError> {
        if request_id == 0 {
            return Err(ModelApiError::ZeroRequestId);
        }
        if !(1..=MAX_RANK_DEADLINE_MS).contains(&deadline_ms) {
            return Err(ModelApiError::DeadlineMs(deadline_ms));
        }
        let left_context = left_context.into();
        let context_chars = left_context.chars().count();
        if context_chars > MAX_RANK_CONTEXT_CHARS {
            return Err(ModelApiError::ContextLength(context_chars));
        }
        Ok(Self {
            identity: RequestIdentity {
                request_id,
                pool: pool.identity,
            },
            left_context,
            normalized_pinyin: pool.normalized_pinyin.clone(),
            input_bytes: pool.input_bytes,
            syllable_count: pool.syllable_count,
            candidates: pool.candidates.clone(),
            deadline_ms,
        })
    }

    #[must_use]
    pub const fn identity(&self) -> RequestIdentity {
        self.identity
    }

    #[must_use]
    pub fn left_context(&self) -> &str {
        &self.left_context
    }

    #[must_use]
    pub fn normalized_pinyin(&self) -> &str {
        &self.normalized_pinyin
    }

    #[must_use]
    pub const fn input_bytes(&self) -> usize {
        self.input_bytes
    }

    #[must_use]
    pub const fn syllable_count(&self) -> usize {
        self.syllable_count
    }

    #[must_use]
    pub fn candidates(&self) -> &[RankCandidate] {
        &self.candidates
    }

    #[must_use]
    pub const fn deadline_ms(&self) -> u16 {
        self.deadline_ms
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CandidateScore {
    pub stable_id: CandidateId,
    pub score: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RankResponse {
    identity: RequestIdentity,
    model_id: String,
    model_version: String,
    scores: Vec<CandidateScore>,
    inference_us: u64,
}

impl RankResponse {
    pub fn new(
        identity: RequestIdentity,
        model_id: impl Into<String>,
        model_version: impl Into<String>,
        scores: Vec<CandidateScore>,
        inference_us: u64,
    ) -> Result<Self, ModelApiError> {
        let model_id = model_id.into();
        let model_version = model_version.into();
        validate_ascii_label(&model_id, MAX_MODEL_ID_BYTES, true)?;
        validate_ascii_label(&model_version, MAX_MODEL_VERSION_BYTES, false)?;
        if scores.is_empty() || scores.len() > MAX_RANK_CANDIDATES {
            return Err(ModelApiError::ScoreCount(scores.len()));
        }
        let mut ids = BTreeSet::new();
        for score in &scores {
            if score.stable_id.0 == 0 {
                return Err(ModelApiError::ZeroCandidateId);
            }
            if !score.score.is_finite() {
                return Err(ModelApiError::NonFiniteModelScore);
            }
            if !ids.insert(score.stable_id) {
                return Err(ModelApiError::DuplicateCandidateId(score.stable_id));
            }
        }
        Ok(Self {
            identity,
            model_id,
            model_version,
            scores,
            inference_us,
        })
    }

    #[must_use]
    pub const fn identity(&self) -> RequestIdentity {
        self.identity
    }

    #[must_use]
    pub fn model_id(&self) -> &str {
        &self.model_id
    }

    #[must_use]
    pub fn model_version(&self) -> &str {
        &self.model_version
    }

    #[must_use]
    pub fn scores(&self) -> &[CandidateScore] {
        &self.scores
    }

    #[must_use]
    pub const fn inference_us(&self) -> u64 {
        self.inference_us
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RankRejection {
    IdentityMismatch,
    InteractionLocked,
    DeadlineExceeded,
    CandidateSetMismatch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RankDecision {
    Apply(CandidateId),
    Reject(RankRejection),
}

#[must_use]
pub fn decide_rank_response(
    request: &RankRequest,
    response: &RankResponse,
    total_elapsed: Duration,
    interaction_locked: bool,
) -> RankDecision {
    if response.identity != request.identity {
        return RankDecision::Reject(RankRejection::IdentityMismatch);
    }
    if interaction_locked {
        return RankDecision::Reject(RankRejection::InteractionLocked);
    }
    if total_elapsed > Duration::from_millis(u64::from(request.deadline_ms)) {
        return RankDecision::Reject(RankRejection::DeadlineExceeded);
    }
    if response.scores.len() != request.candidates.len()
        || response.scores.iter().any(|score| {
            !request
                .candidates
                .iter()
                .any(|item| item.stable_id == score.stable_id)
        })
    {
        return RankDecision::Reject(RankRejection::CandidateSetMismatch);
    }
    let selected = response
        .scores
        .iter()
        .max_by(|left, right| {
            left.score.total_cmp(&right.score).then_with(|| {
                let left_rank = request
                    .candidates
                    .iter()
                    .position(|item| item.stable_id == left.stable_id)
                    .unwrap_or(usize::MAX);
                let right_rank = request
                    .candidates
                    .iter()
                    .position(|item| item.stable_id == right.stable_id)
                    .unwrap_or(usize::MAX);
                right_rank.cmp(&left_rank)
            })
        })
        .expect("non-empty response validated by constructor");
    RankDecision::Apply(selected.stable_id)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModelApiError {
    ZeroCandidateId,
    ZeroRequestId,
    CandidateTextLength(usize),
    NonFiniteBaseScore,
    NonFiniteModelScore,
    ConsumedInputBytes(usize),
    PinyinLength(usize),
    InvalidPinyin,
    SyllableCount(usize),
    CandidateCount(usize),
    CandidateRank { expected: usize, actual: u8 },
    CandidateConsumesBeyondInput(usize),
    DuplicateCandidateId(CandidateId),
    DuplicateCandidateText,
    InvalidStructuredCandidate,
    ContextLength(usize),
    DeadlineMs(u16),
    ModelLabel,
    ScoreCount(usize),
}

impl Display for ModelApiError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{self:?}")
    }
}

impl Error for ModelApiError {}

fn validate_pinyin(value: &str, syllable_count: usize) -> Result<(), ModelApiError> {
    if value.is_empty() || value.len() > MAX_RANK_PINYIN_BYTES {
        return Err(ModelApiError::PinyinLength(value.len()));
    }
    let syllables = value.split(' ').collect::<Vec<_>>();
    if syllables.len() != syllable_count
        || syllables.iter().any(|syllable| {
            syllable.is_empty() || !syllable.bytes().all(|byte| byte.is_ascii_lowercase())
        })
    {
        return Err(ModelApiError::InvalidPinyin);
    }
    if !(1..=MAX_RANK_SYLLABLES).contains(&syllable_count) {
        return Err(ModelApiError::SyllableCount(syllable_count));
    }
    Ok(())
}

fn validate_structured_pinyin(value: &str, syllable_count: usize) -> Result<(), ModelApiError> {
    // Structured tensors separately bound raw letters and syllable positions. Spaces in an
    // aligned reading must not consume the raw-input budget a second time.
    if value.is_empty() || value.len() > MAX_RANK_PINYIN_BYTES + MAX_RANK_SYLLABLES - 1 {
        return Err(ModelApiError::PinyinLength(value.len()));
    }
    let syllables = value.split(' ').collect::<Vec<_>>();
    if syllables.len() != syllable_count
        || syllables.iter().any(|syllable| {
            syllable.is_empty() || !syllable.bytes().all(|byte| byte.is_ascii_lowercase())
        })
    {
        return Err(ModelApiError::InvalidPinyin);
    }
    if !(1..=MAX_RANK_SYLLABLES).contains(&syllable_count) {
        return Err(ModelApiError::SyllableCount(syllable_count));
    }
    let letters: usize = syllables.iter().map(|syllable| syllable.len()).sum();
    if letters > MAX_RANK_PINYIN_BYTES {
        return Err(ModelApiError::PinyinLength(letters));
    }
    Ok(())
}

fn validate_candidates(
    candidates: &[RankCandidate],
    pinyin_bytes: usize,
) -> Result<(), ModelApiError> {
    if candidates.is_empty() || candidates.len() > MAX_RANK_CANDIDATES {
        return Err(ModelApiError::CandidateCount(candidates.len()));
    }
    let mut ids = BTreeSet::new();
    let mut texts = BTreeSet::new();
    for (index, candidate) in candidates.iter().enumerate() {
        if usize::from(candidate.base_rank) != index {
            return Err(ModelApiError::CandidateRank {
                expected: index,
                actual: candidate.base_rank,
            });
        }
        if candidate.consumed_input_bytes > pinyin_bytes {
            return Err(ModelApiError::CandidateConsumesBeyondInput(
                candidate.consumed_input_bytes,
            ));
        }
        if !ids.insert(candidate.stable_id) {
            return Err(ModelApiError::DuplicateCandidateId(candidate.stable_id));
        }
        if !texts.insert(candidate.text.as_str()) {
            return Err(ModelApiError::DuplicateCandidateText);
        }
    }
    Ok(())
}

fn validate_ascii_label(
    value: &str,
    maximum: usize,
    allow_slash: bool,
) -> Result<(), ModelApiError> {
    if value.is_empty()
        || value.len() > maximum
        || !value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'.' | b'_' | b'-')
                || (allow_slash && byte == b'/')
        })
    {
        return Err(ModelApiError::ModelLabel);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum StructuredCorrectionKind {
    None = 0,
    KeyboardNeighbor = 1,
    Transposition = 2,
    MissingLetter = 3,
    ExtraLetter = 4,
    FuzzyInitial = 5,
    FuzzyFinal = 6,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StructuredRankCandidate {
    stable_id: CandidateId,
    text: String,
    normalized_pinyin: String,
    word_boundary_after: Vec<bool>,
    base_score: f32,
    generation_rank: usize,
    decoder_rank: Option<usize>,
    product_rank: Option<usize>,
    consumed_input_bytes: usize,
    lexical_covered_syllables: usize,
    total_syllables: usize,
    term_count: usize,
    correction_kind: StructuredCorrectionKind,
    correction_cost: u16,
    correction_count: u8,
}

impl StructuredRankCandidate {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        stable_id: CandidateId,
        text: impl Into<String>,
        normalized_pinyin: impl Into<String>,
        word_boundary_after: Vec<bool>,
        base_score: f32,
        generation_rank: usize,
        decoder_rank: Option<usize>,
        product_rank: Option<usize>,
        consumed_input_bytes: usize,
        lexical_covered_syllables: usize,
        total_syllables: usize,
        term_count: usize,
        correction_kind: StructuredCorrectionKind,
        correction_cost: u16,
        correction_count: u8,
    ) -> Result<Self, ModelApiError> {
        let text = text.into();
        let normalized_pinyin = normalized_pinyin.into();
        if stable_id.0 == 0 {
            return Err(ModelApiError::ZeroCandidateId);
        }
        let text_chars = text.chars().count();
        if text_chars == 0 || text_chars > MAX_STRUCTURED_CANDIDATE_CHARS {
            return Err(ModelApiError::CandidateTextLength(text_chars));
        }
        if !base_score.is_finite() {
            return Err(ModelApiError::NonFiniteBaseScore);
        }
        validate_structured_pinyin(&normalized_pinyin, total_syllables)?;
        if word_boundary_after.len() != total_syllables
            || word_boundary_after.last() != Some(&true)
            || word_boundary_after
                .iter()
                .filter(|boundary| **boundary)
                .count()
                != term_count
            || lexical_covered_syllables > total_syllables
            || generation_rank == 0
            || generation_rank > MAX_STRUCTURED_GENERATION_RANK
            || decoder_rank == Some(0)
            || product_rank == Some(0)
            || consumed_input_bytes == 0
            || consumed_input_bytes > MAX_RANK_PINYIN_BYTES
            || correction_count > 2
            || (correction_count == 0) != (correction_cost == 0)
            || (correction_kind == StructuredCorrectionKind::None) != (correction_count == 0)
        {
            return Err(ModelApiError::InvalidStructuredCandidate);
        }
        Ok(Self {
            stable_id,
            text,
            normalized_pinyin,
            word_boundary_after,
            base_score,
            generation_rank,
            decoder_rank,
            product_rank,
            consumed_input_bytes,
            lexical_covered_syllables,
            total_syllables,
            term_count,
            correction_kind,
            correction_cost,
            correction_count,
        })
    }

    #[must_use]
    pub const fn stable_id(&self) -> CandidateId {
        self.stable_id
    }
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
    #[must_use]
    pub fn normalized_pinyin(&self) -> &str {
        &self.normalized_pinyin
    }
    #[must_use]
    pub fn word_boundary_after(&self) -> &[bool] {
        &self.word_boundary_after
    }
    #[must_use]
    pub const fn base_score(&self) -> f32 {
        self.base_score
    }
    #[must_use]
    pub const fn generation_rank(&self) -> usize {
        self.generation_rank
    }
    #[must_use]
    pub const fn decoder_rank(&self) -> Option<usize> {
        self.decoder_rank
    }
    #[must_use]
    pub const fn product_rank(&self) -> Option<usize> {
        self.product_rank
    }
    #[must_use]
    pub const fn consumed_input_bytes(&self) -> usize {
        self.consumed_input_bytes
    }
    #[must_use]
    pub const fn lexical_covered_syllables(&self) -> usize {
        self.lexical_covered_syllables
    }
    #[must_use]
    pub const fn total_syllables(&self) -> usize {
        self.total_syllables
    }
    #[must_use]
    pub const fn term_count(&self) -> usize {
        self.term_count
    }
    #[must_use]
    pub const fn correction_kind(&self) -> StructuredCorrectionKind {
        self.correction_kind
    }
    #[must_use]
    pub const fn correction_cost(&self) -> u16 {
        self.correction_cost
    }
    #[must_use]
    pub const fn correction_count(&self) -> u8 {
        self.correction_count
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StructuredRankRequest {
    request_id: u64,
    left_context: String,
    raw_pinyin: String,
    input_bytes: usize,
    candidates: Vec<StructuredRankCandidate>,
    deadline_ms: u16,
}

impl StructuredRankRequest {
    pub fn new(
        request_id: u64,
        left_context: impl Into<String>,
        raw_pinyin: impl Into<String>,
        input_bytes: usize,
        candidates: Vec<StructuredRankCandidate>,
        deadline_ms: u16,
    ) -> Result<Self, ModelApiError> {
        let left_context = left_context.into();
        let raw_pinyin = raw_pinyin.into();
        if request_id == 0 {
            return Err(ModelApiError::ZeroRequestId);
        }
        if left_context.chars().count() > MAX_STRUCTURED_CONTEXT_CHARS {
            return Err(ModelApiError::ContextLength(left_context.chars().count()));
        }
        if input_bytes == 0
            || input_bytes > MAX_RANK_PINYIN_BYTES
            || raw_pinyin.len() != input_bytes
            || !raw_pinyin.bytes().all(|byte| byte.is_ascii_lowercase())
        {
            return Err(ModelApiError::PinyinLength(input_bytes));
        }
        if !(2..=MAX_STRUCTURED_CANDIDATES).contains(&candidates.len()) {
            return Err(ModelApiError::CandidateCount(candidates.len()));
        }
        if !(1..=MAX_RANK_DEADLINE_MS).contains(&deadline_ms) {
            return Err(ModelApiError::DeadlineMs(deadline_ms));
        }
        let mut ids = BTreeSet::new();
        let mut texts = BTreeSet::new();
        let mut previous_generation_rank = 0;
        for candidate in &candidates {
            // Filtering unsupported/partial paths preserves original generation positions.
            if candidate.generation_rank <= previous_generation_rank
                || candidate.consumed_input_bytes > input_bytes
                || !ids.insert(candidate.stable_id)
                || !texts.insert(candidate.text.as_str())
            {
                return Err(ModelApiError::InvalidStructuredCandidate);
            }
            previous_generation_rank = candidate.generation_rank;
        }
        Ok(Self {
            request_id,
            left_context,
            raw_pinyin,
            input_bytes,
            candidates,
            deadline_ms,
        })
    }

    #[must_use]
    pub const fn request_id(&self) -> u64 {
        self.request_id
    }
    #[must_use]
    pub fn left_context(&self) -> &str {
        &self.left_context
    }
    #[must_use]
    pub fn raw_pinyin(&self) -> &str {
        &self.raw_pinyin
    }
    #[must_use]
    pub const fn input_bytes(&self) -> usize {
        self.input_bytes
    }
    #[must_use]
    pub fn candidates(&self) -> &[StructuredRankCandidate] {
        &self.candidates
    }
    #[must_use]
    pub const fn deadline_ms(&self) -> u16 {
        self.deadline_ms
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StructuredRankResponse {
    request_id: u64,
    model_id: String,
    model_version: String,
    scores: Vec<CandidateScore>,
    inference_us: u64,
}

impl StructuredRankResponse {
    pub fn new(
        request_id: u64,
        model_id: impl Into<String>,
        model_version: impl Into<String>,
        scores: Vec<CandidateScore>,
        inference_us: u64,
    ) -> Result<Self, ModelApiError> {
        if request_id == 0 {
            return Err(ModelApiError::ZeroRequestId);
        }
        let model_id = model_id.into();
        let model_version = model_version.into();
        validate_ascii_label(&model_id, MAX_MODEL_ID_BYTES, true)?;
        validate_ascii_label(&model_version, MAX_MODEL_VERSION_BYTES, false)?;
        if !(2..=MAX_STRUCTURED_CANDIDATES).contains(&scores.len()) {
            return Err(ModelApiError::ScoreCount(scores.len()));
        }
        let mut ids = BTreeSet::new();
        if scores.iter().any(|score| {
            score.stable_id.0 == 0 || !score.score.is_finite() || !ids.insert(score.stable_id)
        }) {
            return Err(ModelApiError::InvalidStructuredCandidate);
        }
        Ok(Self {
            request_id,
            model_id,
            model_version,
            scores,
            inference_us,
        })
    }

    #[must_use]
    pub const fn request_id(&self) -> u64 {
        self.request_id
    }
    #[must_use]
    pub fn model_id(&self) -> &str {
        &self.model_id
    }
    #[must_use]
    pub fn model_version(&self) -> &str {
        &self.model_version
    }
    #[must_use]
    pub fn scores(&self) -> &[CandidateScore] {
        &self.scores
    }
    #[must_use]
    pub const fn inference_us(&self) -> u64 {
        self.inference_us
    }
}

pub mod generation {
    use std::error::Error;
    use std::fmt::{self, Display, Formatter};

    pub const MAX_GENERATION_INPUT_CHARS: usize = 2_048;
    pub const MAX_GENERATION_OUTPUT_CHARS: usize = 512;
    pub const MAX_GENERATION_DEADLINE_MS: u32 = 5_000;
    pub const MAX_OPTIONAL_PACK_WORKING_SET_MIB: u32 = 512;
    pub const MAX_OPTIONAL_PACK_COLD_START_MS: u32 = 3_000;

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum GenerationTask {
        LongSentenceCompletion,
        RewriteSelection,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum InvocationOrigin {
        KeystrokePath,
        ExplicitUserCommand,
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct GenerationRequest {
        request_id: u64,
        task: GenerationTask,
        input: String,
        maximum_output_chars: usize,
        deadline_ms: u32,
    }

    impl GenerationRequest {
        pub fn new(
            request_id: u64,
            task: GenerationTask,
            origin: InvocationOrigin,
            input: impl Into<String>,
            maximum_output_chars: usize,
            deadline_ms: u32,
        ) -> Result<Self, GenerationError> {
            if origin != InvocationOrigin::ExplicitUserCommand {
                return Err(GenerationError::KeystrokeInvocationForbidden);
            }
            if request_id == 0 {
                return Err(GenerationError::ZeroRequestId);
            }
            let input = input.into();
            let input_chars = input.chars().count();
            if input_chars == 0 || input_chars > MAX_GENERATION_INPUT_CHARS {
                return Err(GenerationError::InputLength(input_chars));
            }
            if !(1..=MAX_GENERATION_OUTPUT_CHARS).contains(&maximum_output_chars) {
                return Err(GenerationError::OutputLength(maximum_output_chars));
            }
            if !(1..=MAX_GENERATION_DEADLINE_MS).contains(&deadline_ms) {
                return Err(GenerationError::Deadline(deadline_ms));
            }
            Ok(Self {
                request_id,
                task,
                input,
                maximum_output_chars,
                deadline_ms,
            })
        }

        #[must_use]
        pub const fn request_id(&self) -> u64 {
            self.request_id
        }

        #[must_use]
        pub const fn task(&self) -> GenerationTask {
            self.task
        }

        #[must_use]
        pub fn input(&self) -> &str {
            &self.input
        }

        #[must_use]
        pub const fn maximum_output_chars(&self) -> usize {
            self.maximum_output_chars
        }

        #[must_use]
        pub const fn deadline_ms(&self) -> u32 {
            self.deadline_ms
        }
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct FoundationReadiness {
        pub joint_decoder_promoted: bool,
        pub ranker_promoted_on_real_data: bool,
        pub user_data_product_integrated: bool,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct OptionalPackReadiness {
        pub installed_and_hash_verified: bool,
        pub license_cleared: bool,
        pub working_set_mib: u32,
        pub cold_start_ms: u32,
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum GenerationRejection {
        FoundationsNotReady,
        PackUnavailable,
        LicenseNotCleared,
        WorkingSetExceeded,
        ColdStartExceeded,
    }

    pub fn authorize_experiment(
        _request: &GenerationRequest,
        foundations: FoundationReadiness,
        pack: OptionalPackReadiness,
    ) -> Result<(), GenerationRejection> {
        if !foundations.joint_decoder_promoted
            || !foundations.ranker_promoted_on_real_data
            || !foundations.user_data_product_integrated
        {
            return Err(GenerationRejection::FoundationsNotReady);
        }
        if !pack.installed_and_hash_verified {
            return Err(GenerationRejection::PackUnavailable);
        }
        if !pack.license_cleared {
            return Err(GenerationRejection::LicenseNotCleared);
        }
        if pack.working_set_mib > MAX_OPTIONAL_PACK_WORKING_SET_MIB {
            return Err(GenerationRejection::WorkingSetExceeded);
        }
        if pack.cold_start_ms > MAX_OPTIONAL_PACK_COLD_START_MS {
            return Err(GenerationRejection::ColdStartExceeded);
        }
        Ok(())
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub struct GenerationProposal {
        request_id: u64,
        text: String,
    }

    impl GenerationProposal {
        pub fn new(
            request: &GenerationRequest,
            text: impl Into<String>,
        ) -> Result<Self, GenerationError> {
            let text = text.into();
            let chars = text.chars().count();
            if chars == 0 || chars > request.maximum_output_chars {
                return Err(GenerationError::OutputLength(chars));
            }
            Ok(Self {
                request_id: request.request_id,
                text,
            })
        }

        #[must_use]
        pub const fn request_id(&self) -> u64 {
            self.request_id
        }

        #[must_use]
        pub fn text(&self) -> &str {
            &self.text
        }

        pub fn confirm_commit(
            self,
            request: &GenerationRequest,
            user_confirmed: bool,
        ) -> Result<String, GenerationError> {
            if self.request_id != request.request_id {
                return Err(GenerationError::RequestMismatch);
            }
            if !user_confirmed {
                return Err(GenerationError::ConfirmationRequired);
            }
            Ok(self.text)
        }
    }

    #[derive(Clone, Debug, Eq, PartialEq)]
    pub enum GenerationError {
        KeystrokeInvocationForbidden,
        ZeroRequestId,
        InputLength(usize),
        OutputLength(usize),
        Deadline(u32),
        RequestMismatch,
        ConfirmationRequired,
    }

    impl Display for GenerationError {
        fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
            write!(formatter, "{self:?}")
        }
    }

    impl Error for GenerationError {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_readings_bound_letters_and_syllables_separately() {
        let reading = ["zhan"; 16].join(" ");
        assert_eq!(reading.len(), 79);
        assert!(validate_structured_pinyin(&reading, 16).is_ok());
        assert!(
            validate_pinyin(&reading, 16).is_err(),
            "legacy rank contract is unchanged"
        );
        assert!(validate_structured_pinyin(&["zhang"; 16].join(" "), 16).is_err());
        assert!(validate_structured_pinyin(&["a"; 17].join(" "), 17).is_err());
        assert!(validate_structured_pinyin("zhan  zhan", 2).is_err());
    }

    fn pool() -> WholeCandidatePool {
        WholeCandidatePool::new(
            PoolIdentity {
                context_id: ContextId(7),
                context_epoch: ContextEpoch(8),
                generation: Generation(9),
                pool_revision: 10,
            },
            "xian jin",
            7,
            2,
            vec![
                RankCandidate::new(CandidateId(1), "现金", 3.0, 0, 7).unwrap(),
                RankCandidate::new(CandidateId(2), "先进", 2.0, 1, 7).unwrap(),
                RankCandidate::new(CandidateId(3), "现今", 1.0, 2, 7).unwrap(),
            ],
        )
        .unwrap()
    }

    fn request() -> RankRequest {
        RankRequest::from_pool(11, &pool(), "这个系统使用", MAX_RANK_DEADLINE_MS).unwrap()
    }

    fn response(request: &RankRequest) -> RankResponse {
        RankResponse::new(
            request.identity(),
            "cnime/fixture",
            "0.1.0",
            vec![
                CandidateScore {
                    stable_id: CandidateId(1),
                    score: 1.0,
                },
                CandidateScore {
                    stable_id: CandidateId(2),
                    score: 3.0,
                },
                CandidateScore {
                    stable_id: CandidateId(3),
                    score: 0.0,
                },
            ],
            500,
        )
        .unwrap()
    }

    #[test]
    fn accepts_a_current_complete_finite_response() {
        let request = request();
        assert_eq!(
            decide_rank_response(
                &request,
                &response(&request),
                Duration::from_millis(20),
                false
            ),
            RankDecision::Apply(CandidateId(2))
        );
    }

    #[test]
    fn rejects_late_interaction_locked_and_stale_responses() {
        let request = request();
        let current = response(&request);
        assert_eq!(
            decide_rank_response(&request, &current, Duration::from_millis(46), false),
            RankDecision::Reject(RankRejection::DeadlineExceeded)
        );
        assert_eq!(
            decide_rank_response(&request, &current, Duration::from_millis(1), true),
            RankDecision::Reject(RankRejection::InteractionLocked)
        );
        let stale = RankResponse::new(
            RequestIdentity {
                request_id: 12,
                ..request.identity()
            },
            "cnime/fixture",
            "0.1.0",
            current.scores().to_vec(),
            500,
        )
        .unwrap();
        assert_eq!(
            decide_rank_response(&request, &stale, Duration::from_millis(1), false),
            RankDecision::Reject(RankRejection::IdentityMismatch)
        );
    }

    #[test]
    fn rejects_unknown_or_incomplete_candidate_sets() {
        let request = request();
        let unknown = RankResponse::new(
            request.identity(),
            "cnime/fixture",
            "0.1.0",
            vec![
                CandidateScore {
                    stable_id: CandidateId(1),
                    score: 1.0,
                },
                CandidateScore {
                    stable_id: CandidateId(2),
                    score: 2.0,
                },
                CandidateScore {
                    stable_id: CandidateId(99),
                    score: 3.0,
                },
            ],
            500,
        )
        .unwrap();
        assert_eq!(
            decide_rank_response(&request, &unknown, Duration::from_millis(1), false),
            RankDecision::Reject(RankRejection::CandidateSetMismatch)
        );
        let incomplete = RankResponse::new(
            request.identity(),
            "cnime/fixture",
            "0.1.0",
            vec![CandidateScore {
                stable_id: CandidateId(1),
                score: 1.0,
            }],
            500,
        )
        .unwrap();
        assert_eq!(
            decide_rank_response(&request, &incomplete, Duration::from_millis(1), false),
            RankDecision::Reject(RankRejection::CandidateSetMismatch)
        );
    }

    #[test]
    fn constructors_enforce_all_untrusted_bounds() {
        assert!(matches!(
            RankCandidate::new(CandidateId(1), "现金", f32::NAN, 0, 7),
            Err(ModelApiError::NonFiniteBaseScore)
        ));
        assert!(matches!(
            RankRequest::from_pool(
                1,
                &pool(),
                "上".repeat(MAX_RANK_CONTEXT_CHARS + 1),
                MAX_RANK_DEADLINE_MS
            ),
            Err(ModelApiError::ContextLength(_))
        ));
        assert!(matches!(
            RankResponse::new(
                request().identity(),
                "cnime/fixture",
                "0.1.0",
                vec![CandidateScore {
                    stable_id: CandidateId(1),
                    score: f32::INFINITY,
                }],
                1
            ),
            Err(ModelApiError::NonFiniteModelScore)
        ));
    }

    #[test]
    fn equal_model_scores_preserve_base_order() {
        let request = request();
        let response = RankResponse::new(
            request.identity(),
            "cnime/fixture",
            "0.1.0",
            request
                .candidates()
                .iter()
                .rev()
                .map(|candidate| CandidateScore {
                    stable_id: candidate.stable_id(),
                    score: 1.0,
                })
                .collect(),
            1,
        )
        .unwrap();
        assert_eq!(
            decide_rank_response(&request, &response, Duration::from_millis(1), false),
            RankDecision::Apply(CandidateId(1))
        );
    }

    #[test]
    fn structured_request_preserves_alignment_correction_and_long_context() {
        let make = |id, text: &str, rank| {
            StructuredRankCandidate::new(
                CandidateId(id),
                text,
                "qing xi shuo",
                vec![true, false, true],
                3.0 - rank as f32,
                rank,
                Some(rank),
                Some(rank),
                10,
                3,
                3,
                2,
                StructuredCorrectionKind::None,
                0,
                0,
            )
            .unwrap()
        };
        let request = StructuredRankRequest::new(
            7,
            "文章上下文".repeat(40),
            "qingxishuo",
            10,
            vec![make(1, "请细说", 1), make(2, "清晰说", 2)],
            45,
        )
        .unwrap();
        assert!(request.left_context().chars().count() > MAX_RANK_CONTEXT_CHARS);
        assert_eq!(
            request.candidates()[0].word_boundary_after(),
            [true, false, true]
        );
        assert_eq!(request.candidates()[0].term_count(), 2);
    }

    #[test]
    fn structured_candidate_rejects_inconsistent_word_or_correction_paths() {
        assert!(matches!(
            StructuredRankCandidate::new(
                CandidateId(1),
                "请细说",
                "qing xi shuo",
                vec![true, true],
                1.0,
                1,
                Some(1),
                Some(1),
                10,
                3,
                3,
                2,
                StructuredCorrectionKind::None,
                0,
                0,
            ),
            Err(ModelApiError::InvalidStructuredCandidate)
        ));
        assert!(matches!(
            StructuredRankCandidate::new(
                CandidateId(1),
                "请细说",
                "qing xi shuo",
                vec![true, false, true],
                1.0,
                1,
                Some(1),
                Some(1),
                10,
                3,
                3,
                2,
                StructuredCorrectionKind::KeyboardNeighbor,
                0,
                1,
            ),
            Err(ModelApiError::InvalidStructuredCandidate)
        ));
    }

    #[test]
    fn generation_is_impossible_from_the_keystroke_path() {
        use generation::{GenerationRequest, GenerationTask, InvocationOrigin};

        assert!(matches!(
            GenerationRequest::new(
                1,
                GenerationTask::LongSentenceCompletion,
                InvocationOrigin::KeystrokePath,
                "当前输入",
                64,
                1_000
            ),
            Err(generation::GenerationError::KeystrokeInvocationForbidden)
        ));
    }

    #[test]
    fn generation_waits_for_foundations_pack_resources_and_confirmation() {
        use generation::{
            FoundationReadiness, GenerationProposal, GenerationRejection, GenerationRequest,
            GenerationTask, InvocationOrigin, OptionalPackReadiness, authorize_experiment,
        };

        let request = GenerationRequest::new(
            7,
            GenerationTask::RewriteSelection,
            InvocationOrigin::ExplicitUserCommand,
            "需要改写的文本",
            64,
            1_000,
        )
        .unwrap();
        let blocked = FoundationReadiness {
            joint_decoder_promoted: true,
            ranker_promoted_on_real_data: false,
            user_data_product_integrated: false,
        };
        let pack = OptionalPackReadiness {
            installed_and_hash_verified: true,
            license_cleared: true,
            working_set_mib: 320,
            cold_start_ms: 900,
        };
        assert_eq!(
            authorize_experiment(&request, blocked, pack),
            Err(GenerationRejection::FoundationsNotReady)
        );
        let ready = FoundationReadiness {
            joint_decoder_promoted: true,
            ranker_promoted_on_real_data: true,
            user_data_product_integrated: true,
        };
        assert_eq!(authorize_experiment(&request, ready, pack), Ok(()));

        let proposal = GenerationProposal::new(&request, "改写后的文本").unwrap();
        assert!(matches!(
            proposal.clone().confirm_commit(&request, false),
            Err(generation::GenerationError::ConfirmationRequired)
        ));
        assert_eq!(
            proposal.confirm_commit(&request, true).unwrap(),
            "改写后的文本"
        );
    }
}
