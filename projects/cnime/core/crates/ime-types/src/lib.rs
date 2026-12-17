#![forbid(unsafe_code)]

/// TSF context 在当前进程生命周期内的稳定标识。
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ContextId(pub u64);

/// focus/context 失效边界。旧 epoch 的文档动作必须被平台层拒绝。
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ContextEpoch(pub u64);

/// 同一 context epoch 内严格递增的用户文档动作序号。
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct OperationSequence(pub u64);

/// 候选和模型建议的失效代数，不用于丢弃有序用户文档动作。
#[derive(Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct Generation(pub u64);

pub const MAX_CANDIDATES: usize = 64;
/// Keep the visible page compact and match the physical `1`-`5` labels used by the candidate
/// popup. Larger safe pools remain reachable through PageDown / `+` instead of silently looking
/// like a five-item terminal list.
pub const CANDIDATE_PAGE_SIZE: usize = 5;
pub const MAX_CANDIDATE_TEXT_UTF16: usize = 128;
pub const MAX_CANDIDATE_READING_UTF16: usize = 64;
pub const MAX_CANDIDATE_ANNOTATION_UTF16: usize = 32;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct CandidateId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateSource {
    Fixture,
    SystemLexicon,
    UserLexicon,
    Model,
    /// Raw-pinyin escape hatch shown only while the authoritative host candidate snapshot is
    /// unavailable. It preserves selection/commit semantics without pretending to be a lexical
    /// Chinese candidate.
    Fallback,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CandidateEntry {
    id: CandidateId,
    text: String,
    reading: Option<String>,
    consumed_input_bytes: usize,
    source: CandidateSource,
    base_score: f32,
    annotation: Option<String>,
    subtitle: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateError {
    EmptyCandidates,
    TooManyCandidates,
    EmptyText,
    TextTooLong,
    NonFiniteScore,
    DuplicateId,
    SelectedIdMissing,
    InvalidPageSize,
    InvalidPageStart,
    SelectionOutsidePage,
}

impl CandidateEntry {
    pub fn new(
        id: CandidateId,
        text: impl Into<String>,
        reading: Option<String>,
        consumed_input_bytes: usize,
        source: CandidateSource,
        base_score: f32,
        annotation: Option<String>,
    ) -> Result<Self, CandidateError> {
        let text = text.into();
        if text.is_empty() {
            return Err(CandidateError::EmptyText);
        }
        if text.encode_utf16().count() > MAX_CANDIDATE_TEXT_UTF16 {
            return Err(CandidateError::TextTooLong);
        }
        if !base_score.is_finite() {
            return Err(CandidateError::NonFiniteScore);
        }
        let reading =
            reading.filter(|value| value.encode_utf16().count() <= MAX_CANDIDATE_READING_UTF16);
        let annotation = annotation
            .filter(|value| value.encode_utf16().count() <= MAX_CANDIDATE_ANNOTATION_UTF16);
        Ok(Self {
            id,
            text,
            reading,
            consumed_input_bytes,
            source,
            base_score,
            annotation,
            subtitle: None,
        })
    }

    #[must_use]
    pub fn with_subtitle(mut self, subtitle: Option<String>) -> Self {
        self.subtitle = subtitle.filter(|value| !value.is_empty());
        self
    }

    #[must_use]
    pub fn subtitle(&self) -> Option<&str> {
        self.subtitle.as_deref()
    }

    #[must_use]
    pub const fn id(&self) -> CandidateId {
        self.id
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn reading(&self) -> Option<&str> {
        self.reading.as_deref()
    }

    #[must_use]
    pub const fn consumed_input_bytes(&self) -> usize {
        self.consumed_input_bytes
    }

    #[must_use]
    pub const fn source(&self) -> CandidateSource {
        self.source
    }

    #[must_use]
    pub const fn base_score(&self) -> f32 {
        self.base_score
    }

    #[must_use]
    pub fn annotation(&self) -> Option<&str> {
        self.annotation.as_deref()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CandidateSnapshot {
    rerank_preview: Option<ContextPreview>,
    context_preview: Option<ContextPreview>,
    context_id: ContextId,
    context_epoch: ContextEpoch,
    generation: Generation,
    revision: u64,
    entries: Vec<CandidateEntry>,
    selected_id: CandidateId,
    page_start: usize,
    page_size: usize,
    interaction_locked: bool,
    carried_prefix: bool,
    single_initial_preview: bool,
    slash_digit_continuation: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContextPreviewState {
    WaitingForCandidates,
    Pending,
    Ready,
    Unavailable,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextPreviewEntry {
    pub partial: bool,
    pub text: String,
    pub score: f32,
    pub original_rank: usize,
    pub consumed_input_bytes: u16,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContextPreview {
    pub state: ContextPreviewState,
    pub entries: Vec<ContextPreviewEntry>,
}

impl ContextPreview {
    fn is_valid(&self) -> bool {
        self.entries.len() <= CANDIDATE_PAGE_SIZE
            && self.entries.iter().all(|entry| {
                !entry.text.is_empty()
                    && entry.text.chars().count() <= 128
                    && entry.score.is_finite()
            })
            && (self.state == ContextPreviewState::Ready || self.entries.is_empty())
    }
}

impl CandidateSnapshot {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        context_id: ContextId,
        context_epoch: ContextEpoch,
        generation: Generation,
        revision: u64,
        entries: Vec<CandidateEntry>,
        selected_id: CandidateId,
        page_start: usize,
        page_size: usize,
        interaction_locked: bool,
    ) -> Result<Self, CandidateError> {
        if entries.is_empty() {
            return Err(CandidateError::EmptyCandidates);
        }
        if entries.len() > MAX_CANDIDATES {
            return Err(CandidateError::TooManyCandidates);
        }
        if !(3..=9).contains(&page_size) {
            return Err(CandidateError::InvalidPageSize);
        }
        if page_start >= entries.len() || !page_start.is_multiple_of(page_size) {
            return Err(CandidateError::InvalidPageStart);
        }
        for (index, entry) in entries.iter().enumerate() {
            if entries[..index]
                .iter()
                .any(|existing| existing.id == entry.id)
            {
                return Err(CandidateError::DuplicateId);
            }
        }
        let Some(selected_index) = entries.iter().position(|entry| entry.id == selected_id) else {
            return Err(CandidateError::SelectedIdMissing);
        };
        if selected_index < page_start || selected_index >= page_start.saturating_add(page_size) {
            return Err(CandidateError::SelectionOutsidePage);
        }
        Ok(Self {
            rerank_preview: None,
            context_preview: None,
            context_id,
            context_epoch,
            generation,
            revision,
            entries,
            selected_id,
            page_start,
            page_size,
            interaction_locked,
            carried_prefix: false,
            single_initial_preview: false,
            slash_digit_continuation: false,
        })
    }

    #[must_use]
    pub const fn context_id(&self) -> ContextId {
        self.context_id
    }

    #[must_use]
    pub const fn context_epoch(&self) -> ContextEpoch {
        self.context_epoch
    }

    #[must_use]
    pub const fn generation(&self) -> Generation {
        self.generation
    }

    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    #[must_use]
    pub fn entries(&self) -> &[CandidateEntry] {
        &self.entries
    }

    pub fn context_preview(&self) -> Option<&ContextPreview> {
        self.context_preview.as_ref()
    }

    pub fn rerank_preview(&self) -> Option<&ContextPreview> {
        self.rerank_preview.as_ref()
    }

    pub fn set_rerank_preview(&mut self, preview: ContextPreview) -> bool {
        if !preview.is_valid() {
            return false;
        }
        self.rerank_preview = Some(preview);
        true
    }

    pub fn set_context_preview(&mut self, preview: ContextPreview) -> bool {
        if !preview.is_valid() {
            return false;
        }
        self.context_preview = Some(preview);
        true
    }

    #[must_use]
    pub const fn selected_id(&self) -> CandidateId {
        self.selected_id
    }

    #[must_use]
    pub const fn page_start(&self) -> usize {
        self.page_start
    }

    #[must_use]
    pub const fn page_size(&self) -> usize {
        self.page_size
    }

    #[must_use]
    pub const fn interaction_locked(&self) -> bool {
        self.interaction_locked
    }

    #[must_use]
    pub const fn carried_prefix(&self) -> bool {
        self.carried_prefix
    }

    #[must_use]
    pub const fn single_initial_preview(&self) -> bool {
        self.single_initial_preview
    }

    #[must_use]
    pub fn as_single_initial_preview(mut self) -> Self {
        self.single_initial_preview = true;
        self
    }

    #[must_use]
    pub const fn slash_digit_continuation(&self) -> bool {
        self.slash_digit_continuation
    }

    #[must_use]
    pub fn as_slash_digit_continuation(mut self) -> Self {
        self.slash_digit_continuation = true;
        self
    }

    #[must_use]
    pub fn as_carried_prefix(mut self) -> Self {
        self.carried_prefix = true;
        self.context_preview = Some(ContextPreview {
            state: ContextPreviewState::WaitingForCandidates,
            entries: Vec::new(),
        });
        self.rerank_preview = self.context_preview.clone();
        self
    }

    #[must_use]
    pub fn selected_index(&self) -> usize {
        self.entries
            .iter()
            .position(|entry| entry.id == self.selected_id)
            .expect("validated snapshot always contains selected id")
    }

    #[must_use]
    pub fn selected(&self) -> &CandidateEntry {
        &self.entries[self.selected_index()]
    }

    #[must_use]
    pub fn page_count(&self) -> usize {
        self.entries.len().div_ceil(self.page_size)
    }

    #[must_use]
    pub fn current_page(&self) -> usize {
        self.page_start / self.page_size
    }

    #[must_use]
    pub fn page_entries(&self) -> &[CandidateEntry] {
        &self.entries[self.page_start..self.entries.len().min(self.page_start + self.page_size)]
    }

    pub fn select_index(&mut self, index: usize) -> bool {
        let Some(entry) = self.entries.get(index) else {
            return false;
        };
        let changed = self.selected_id != entry.id
            || self.page_start != (index / self.page_size) * self.page_size
            || !self.interaction_locked;
        self.selected_id = entry.id;
        self.page_start = (index / self.page_size) * self.page_size;
        self.interaction_locked = true;
        if changed {
            self.revision = self.revision.saturating_add(1);
        }
        true
    }

    pub fn move_selection(&mut self, delta: isize) -> bool {
        let current = self.selected_index();
        let target = current
            .saturating_add_signed(delta)
            .min(self.entries.len().saturating_sub(1));
        self.select_index(target)
    }

    pub fn move_page(&mut self, delta: isize) -> bool {
        let current = self.current_page();
        let target = current
            .saturating_add_signed(delta)
            .min(self.page_count().saturating_sub(1));
        if target == current {
            return false;
        }
        self.select_index(target * self.page_size)
    }

    pub fn select_page_slot(&mut self, slot: usize) -> bool {
        if slot >= self.page_size {
            return false;
        }
        self.select_index(self.page_start + slot)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InputMode {
    #[default]
    Chinese,
    Direct,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ImeState {
    #[default]
    Disabled,
    Direct,
    Idle,
    Composing,
    Candidates,
    Selecting,
    Faulted,
    Inert,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    Letter(char),
    Backspace,
    Escape,
    Space,
    Enter,
    Tab,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    PageUp,
    PageDown,
    Digit(u8),
    /// A numeric keypad digit. It is always typed as a number, never a candidate pick.
    KeypadDigit(u8),
    /// Main-keyboard unshifted `/` used to open or continue `/` slash symbol mode.
    SlashLeader,
    Literal(&'static str),
    Other,
}

#[must_use]
pub const fn is_pinyin_consonant_initial(byte: u8) -> bool {
    matches!(
        byte,
        b'b' | b'p'
            | b'm'
            | b'f'
            | b'd'
            | b't'
            | b'n'
            | b'l'
            | b'g'
            | b'k'
            | b'h'
            | b'j'
            | b'q'
            | b'x'
            | b'z'
            | b'c'
            | b's'
            | b'r'
            | b'y'
            | b'w'
    )
}

#[must_use]
pub fn is_single_consonant_initial_query(raw: &str) -> bool {
    match raw.as_bytes() {
        [b] => is_pinyin_consonant_initial(*b),
        [b, b'\''] => is_pinyin_consonant_initial(*b),
        _ => false,
    }
}

#[must_use]
pub const fn is_ascii_code_operator_char(ch: char) -> bool {
    matches!(
        ch,
        '#' | '@' | '+' | '*' | '&' | '%' | '|' | '_' | '-' | '~' | '^'
    )
}

#[must_use]
pub fn is_ascii_code_operator_literal(lit: &str) -> bool {
    lit.len() == 1 && is_ascii_code_operator_char(lit.as_bytes()[0] as char)
}

#[must_use]
pub fn is_rmb_slash_query(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() < 5 || bytes.len() > 64 || !bytes[..4].eq_ignore_ascii_case(b"/rmb") {
        return false;
    }
    let rest = &bytes[4..];
    if let Some(dot_pos) = rest.iter().position(|b| *b == b'.') {
        let int_part = &rest[..dot_pos];
        let frac_part = &rest[dot_pos + 1..];
        (1..=12).contains(&int_part.len())
            && int_part.iter().all(u8::is_ascii_digit)
            && frac_part.len() <= 2
            && frac_part.iter().all(u8::is_ascii_digit)
    } else {
        (1..=12).contains(&rest.len()) && rest.iter().all(u8::is_ascii_digit)
    }
}

/// Returns `true` while typing ASCII digits extends an active `/rmb` amount query.
#[must_use]
pub fn is_rmb_slash_digit_extensible(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.len() < 4 || bytes.len() >= 64 || !bytes[..4].eq_ignore_ascii_case(b"/rmb") {
        return false;
    }
    let rest = &bytes[4..];
    if rest.is_empty() {
        return true;
    }
    if let Some(dot_pos) = rest.iter().position(|b| *b == b'.') {
        let int_part = &rest[..dot_pos];
        let frac_part = &rest[dot_pos + 1..];
        (1..=12).contains(&int_part.len())
            && int_part.iter().all(u8::is_ascii_digit)
            && frac_part.len() < 2
            && frac_part.iter().all(u8::is_ascii_digit)
    } else {
        rest.len() < 12 && rest.iter().all(u8::is_ascii_digit)
    }
}

#[must_use]
pub fn is_valid_slash_query(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 64
        && raw.as_bytes()[0] == b'/'
        && (raw.as_bytes()[1..]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_' || *byte == b'-')
            || is_rmb_slash_query(raw))
}

#[must_use]
pub fn is_unicode_hex_slash_query(raw: &str) -> bool {
    if raw == "/u" || raw == "/U" {
        return true;
    }
    if !(3..=8).contains(&raw.len()) {
        return false;
    }
    let bytes = raw.as_bytes();
    if bytes[0] != b'/' {
        return false;
    }
    if bytes[1] == b'u' {
        bytes[2].is_ascii_digit() && bytes[2..].iter().all(u8::is_ascii_hexdigit)
    } else if bytes[1] == b'U' {
        bytes[2..].iter().all(u8::is_ascii_hexdigit)
    } else {
        false
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Modifiers {
    pub control: bool,
    pub alt: bool,
    pub windows: bool,
    pub shift: bool,
}

impl Modifiers {
    #[must_use]
    pub const fn has_system_modifier(self) -> bool {
        self.control || self.alt || self.windows
    }
}

/// 用于保持 key-down/key-up 吞吐一致，不包含输入文本。
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct KeyIdentity {
    pub virtual_key: u16,
    pub scan_code: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeyEvent {
    pub key: Key,
    pub modifiers: Modifiers,
    pub identity: KeyIdentity,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum DocumentActionKind {
    Start { preedit: String },
    Update { preedit: String },
    Commit { text: String },
    Insert { text: String },
    Cancel,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DocumentAction {
    pub context_id: ContextId,
    pub context_epoch: ContextEpoch,
    pub operation_sequence: OperationSequence,
    pub generation: Generation,
    /// Stable ID of an explicitly selected engine candidate. This metadata is never inserted
    /// into the document; the platform may use it only after the edit action succeeds.
    pub selected_candidate_id: Option<CandidateId>,
    pub kind: DocumentActionKind,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KeyOutcome {
    PassedThrough,
    Consumed { action: Option<DocumentAction> },
}

impl KeyOutcome {
    #[must_use]
    pub const fn is_consumed(&self) -> bool {
        matches!(self, Self::Consumed { .. })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FaultLevel {
    TransientAction,
    Context,
    Service,
}

/// 诊断只记录类别；该枚举不得携带按键、preedit 或宿主文档原文。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FaultReason {
    EditSessionRejected,
    ContextDisconnected,
    InvalidRange,
    HostTerminatedComposition,
    WrongThread,
    SequenceViolation,
    SinkInvariant,
    PanicCaught,
    RecoveryFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActionAck {
    Applied,
    StaleContext,
    SequenceViolation,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryResult {
    Recovered,
    NotFaulted,
    RefusedSameContext,
    EnteredInert,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: u64, text: &str) -> CandidateEntry {
        CandidateEntry::new(
            CandidateId(id),
            text,
            Some("nihao".to_owned()),
            5,
            CandidateSource::Fixture,
            1.0,
            None,
        )
        .expect("valid fixture entry")
    }

    #[test]
    fn candidate_snapshot_enforces_id_and_page_invariants() {
        let duplicate = CandidateSnapshot::new(
            ContextId(1),
            ContextEpoch(2),
            Generation(3),
            1,
            vec![entry(7, "你好"), entry(7, "你号")],
            CandidateId(7),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        );
        assert_eq!(duplicate, Err(CandidateError::DuplicateId));

        let outside_page = CandidateSnapshot::new(
            ContextId(1),
            ContextEpoch(2),
            Generation(3),
            1,
            (0..10).map(|index| entry(index, "候选")).collect(),
            CandidateId(9),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        );
        assert_eq!(outside_page, Err(CandidateError::SelectionOutsidePage));
    }

    #[test]
    fn user_selected_page_sizes_keep_stable_selection_and_paging() {
        for size in 3..=9 {
            let mut snapshot = CandidateSnapshot::new(
                ContextId(1),
                ContextEpoch(2),
                Generation(3),
                1,
                (1..=20).map(|index| entry(index, "候选")).collect(),
                CandidateId(1),
                0,
                size,
                false,
            )
            .unwrap();
            assert_eq!(snapshot.page_entries().len(), size);
            assert!(snapshot.move_page(1));
            assert_eq!(snapshot.page_start(), size);
            assert_eq!(snapshot.selected_id(), CandidateId((size + 1) as u64));
            assert!(snapshot.move_page(-1));
            assert_eq!(snapshot.page_start(), 0);
        }
        for invalid in [2, 10] {
            let err = CandidateSnapshot::new(
                ContextId(1),
                ContextEpoch(2),
                Generation(3),
                1,
                (1..=10).map(|index| entry(index, "候选")).collect(),
                CandidateId(1),
                0,
                invalid,
                false,
            );
            assert_eq!(err, Err(CandidateError::InvalidPageSize));
        }
    }

    #[test]
    fn optional_metadata_over_limit_is_dropped_without_truncation() {
        let value = "读".repeat(MAX_CANDIDATE_READING_UTF16 + 1);
        let annotation = "注".repeat(MAX_CANDIDATE_ANNOTATION_UTF16 + 1);
        let candidate = CandidateEntry::new(
            CandidateId(1),
            "你好",
            Some(value),
            5,
            CandidateSource::Fixture,
            1.0,
            Some(annotation),
        )
        .expect("candidate body is valid");
        assert_eq!(candidate.reading(), None);
        assert_eq!(candidate.annotation(), None);
    }

    #[test]
    fn rmb_slash_query_validation_allows_single_dot_only_inside_amount() {
        assert!(is_rmb_slash_query("/rmb0"));
        assert!(is_rmb_slash_query("/rmb1234"));
        assert!(is_rmb_slash_query("/rmb1234."));
        assert!(is_rmb_slash_query("/rmb1234.56"));
        assert!(is_rmb_slash_query("/RMB999999999999.99"));
        assert!(is_valid_slash_query("/rmb1234.56"));
        assert!(is_valid_slash_query("/rmb12."));

        assert!(!is_rmb_slash_query("/rmb"));
        assert!(is_rmb_slash_digit_extensible("/rmb"));
        assert!(is_rmb_slash_digit_extensible("/rmb12"));
        assert!(is_rmb_slash_digit_extensible("/rmb12.5"));
        assert!(!is_rmb_slash_digit_extensible("/rmb12.56"));

        assert!(!is_rmb_slash_query("/rmb."));
        assert!(!is_rmb_slash_query("/rmb1234.567"));
        assert!(!is_rmb_slash_query("/rmb1.2.3"));
        assert!(!is_rmb_slash_query("/rmb1234567890123"));
        assert!(!is_valid_slash_query("/foo.txt"));
        assert!(!is_valid_slash_query("/rmb.5"));
        assert!(!is_valid_slash_query("/rmb1234.567"));
        assert!(!is_valid_slash_query("/rmb1.2.3"));
    }

    #[test]
    fn selection_uses_stable_ids_and_freezes_after_interaction() {
        let mut snapshot = CandidateSnapshot::new(
            ContextId(1),
            ContextEpoch(2),
            Generation(3),
            8,
            vec![entry(10, "你好"), entry(20, "你号"), entry(30, "泥豪")],
            CandidateId(10),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid snapshot");
        assert!(snapshot.move_selection(1));
        assert_eq!(snapshot.selected_id(), CandidateId(20));
        assert!(snapshot.interaction_locked());
        assert_eq!(snapshot.revision(), 9);
    }

    #[test]
    fn slash_query_and_unicode_hex_helpers_work() {
        assert!(is_valid_slash_query("/"));
        assert!(is_valid_slash_query("/alpha"));
        assert!(is_valid_slash_query("/Omega"));
        assert!(is_valid_slash_query("/R"));
        assert!(is_valid_slash_query("/x2"));
        assert!(is_valid_slash_query("/a_b-1"));
        assert!(!is_valid_slash_query(""));
        assert!(!is_valid_slash_query("alpha"));
        assert!(!is_valid_slash_query("/a b"));

        assert!(is_unicode_hex_slash_query("/u"));
        assert!(is_unicode_hex_slash_query("/U"));
        assert!(is_unicode_hex_slash_query("/u2"));
        assert!(is_unicode_hex_slash_query("/u221a"));
        assert!(is_unicode_hex_slash_query("/u1f680"));
        assert!(is_unicode_hex_slash_query("/Uff0c"));
        assert!(!is_unicode_hex_slash_query("/ua"));
        assert!(!is_unicode_hex_slash_query("/unit"));
        assert!(!is_unicode_hex_slash_query("/u1234567"));
    }
}
