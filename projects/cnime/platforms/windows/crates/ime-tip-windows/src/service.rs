// User-selected comparison mode: model ranking is displayed separately.
const AUTOMATIC_PRIMARY_RERANK: bool = false;

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::ffi::c_void;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ime_core::ImeCore;
use ime_ipc_protocol::{
    CandidateUiActionKind, CandidateUiActionPayload, CandidateUiPhase, CandidateUiUpdatePayload,
    CandidateUiWaitingHint, DecodeCandidatePayload, DecodeCorrectionKind, DecodeResolutionKind,
    DecodeResponsePayload, DecodeStatus, FRONTEND_STATUS_FLAG_ACTIVE,
    FRONTEND_STATUS_FLAG_CHINESE_MODE, FRONTEND_STATUS_FLAG_FOCUSED,
    FRONTEND_STATUS_FLAG_FULL_WIDTH_PUNCTUATION, FRONTEND_STATUS_FLAG_SHIFT_TOGGLE,
    FrontendCommandKind, FrontendCommandPayload, FrontendStatusPayload, MAX_NEXT_WORD_CONTEXT_CHARS,
    NEXT_WORD_FLAG_CLASSICS_ONLY, NEXT_WORD_FLAG_RECORD_PAIR, NEXT_WORD_RESULT_FLAG_CLASSICS,
    NextWordRequestPayload, TypingCounters,
};
use ime_model_api::{MAX_RANK_CONTEXT_CHARS, MAX_RANK_DEADLINE_MS};
use ime_types::{
    CANDIDATE_PAGE_SIZE, CandidateEntry, CandidateId, CandidateSnapshot, CandidateSource,
    ContextEpoch, ContextId, DocumentAction, DocumentActionKind, FaultLevel, FaultReason, ImeState,
    InputMode, Key, KeyEvent, KeyIdentity, KeyOutcome, Modifiers, RecoveryResult,
};
use windows::Win32::Foundation::{E_FAIL, E_UNEXPECTED, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, MAPVK_VK_TO_CHAR, MapVirtualKeyW, VK_TAB,
};
use windows::Win32::UI::TextServices::{
    CLSID_TF_CategoryMgr, IEnumTfDisplayAttributeInfo, ITfCategoryMgr, ITfCompartmentEventSink,
    ITfCompartmentEventSink_Impl, ITfComposition, ITfCompositionSink, ITfCompositionSink_Impl,
    ITfContext, ITfContextView, ITfDisplayAttributeInfo, ITfDisplayAttributeProvider,
    ITfDisplayAttributeProvider_Impl, ITfDocumentMgr, ITfEditRecord, ITfKeyEventSink,
    ITfKeyEventSink_Impl, ITfKeystrokeMgr, ITfSource, ITfTextEditSink, ITfTextEditSink_Impl,
    ITfTextInputProcessor_Impl, ITfTextInputProcessorEx, ITfTextInputProcessorEx_Impl,
    ITfTextLayoutSink, ITfTextLayoutSink_Impl, ITfThreadMgr, ITfThreadMgrEventSink,
    ITfThreadMgrEventSink_Impl, TF_ANCHOR_END, TF_ANCHOR_START, TF_DEFAULT_SELECTION, TF_LC_CHANGE,
    TF_LC_CREATE, TF_LC_DESTROY, TF_SELECTION, TfLayoutCode,
};
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, GetMessageTime};
use windows::core::{
    BOOL, ComObject, Error, IUnknown, IUnknownImpl, Interface, Ref, Result, implement,
};

use crate::candidate_ui::{CandidateUiCommand, CandidateUiLifecycle};
use crate::commit_record::{ActionId, Agreement, CommitRecord, KeyStamp, Landed, PassedKey};
use crate::counter::{
    ObjectCounter, attach_diagnostics, composition_ended, composition_started,
    context_sink_advised, context_sink_unadvised, key_sink_advised, key_sink_unadvised,
    service_activated, service_deactivated, thread_sink_advised, thread_sink_unadvised,
};
use crate::edit_session::{
    erase_terminated_composition, request_candidate_layout_refresh, request_composition_cleanup,
    request_context_scope_probe, request_document_action, request_reconvert_action,
};
use crate::emergency_candidate_strip::inproc_candidate_fallback_reason;
use crate::input_settings::InputSettings;
use crate::ipc_bridge::{IpcBridge, NotificationCallback};
use crate::ipc_worker::EngineDecodeRequest;
use crate::key::{
    ShiftStroke, ShiftTapTracker, WinHeldKeysExt, WinShiftStrokeExt, decode_key_event,
    digit_separator, is_shift_key,
};
use crate::keyboard_switch::{
    KeyboardSwitches, ShiftTapEffect, WatchedCompartment, reopens_at_first_focus,
};

const FRONTEND_STATUS_INTERVAL: Duration = Duration::from_millis(200);
/// Longest time Space, punctuation or a digit waits on the key thread for the host's candidates
/// for the current pinyin, within the 100 ms keystroke budget (docs/117).
const COMMIT_KEY_HOST_WAIT: Duration = Duration::from_millis(100);
/// The candidate window says it is waiting once the host's answer is this late (docs/134).
const WAITING_HINT_AFTER: Duration = Duration::from_millis(300);
/// After this long it also says how to go on without the answer.
const WAITING_HELP_AFTER: Duration = Duration::from_secs(2);
const WAITING_HINT: &str = "等候选…";
const WAITING_HELP: &str = "等候选… 回车上屏拼音，Esc 取消";
static NEXT_FRONTEND_SESSION_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct LayoutRefreshGate {
    next_token: u64,
    pending_token: Option<u64>,
}

impl LayoutRefreshGate {
    fn begin(&mut self) -> Option<u64> {
        if self.pending_token.is_some() {
            return None;
        }
        self.next_token = self.next_token.saturating_add(1).max(1);
        self.pending_token = Some(self.next_token);
        Some(self.next_token)
    }

    fn finish(&mut self, token: u64) -> bool {
        if self.pending_token != Some(token) {
            return false;
        }
        self.pending_token = None;
        true
    }

    fn cancel(&mut self) {
        self.pending_token = None;
    }

    fn is_pending(&self) -> bool {
        self.pending_token.is_some()
    }
}

const PREDICTION_HEADER_LABEL: &str = "联想 · Tab";
const CLASSICS_PREDICTION_HEADER_LABEL: &str = "续句 · 空格";
const ARITHMETIC_PREDICTION_HEADER_LABEL: &str = "算式 · Tab";
const PREDICTION_DEADLINE_MS: u16 = 45;
const PREDICTION_MAX_CANDIDATES: u8 = 1;
/// Grace window after a prediction-triggering Commit/Insert during which benign post-commit
/// `OnEndEdit` echoes (such as Chromium/Electron Blink DOM sync or xterm.js hidden `<textarea>`
/// reset after `compositionend`) do not cancel the in-flight next-word request or dismiss the
/// popup, provided the caret has not jumped to another document location or selected a range.
const PREDICTION_ORIGIN_EDIT_GRACE: Duration = Duration::from_millis(250);
const LAST_VALID_ANCHOR_TTL: Duration = Duration::from_secs(2);
const PREDICTION_ORIGIN_SUFFIX_MAX_CHARS: usize = 16;
const PREDICTION_ORIGIN_UTF16_LOOKBACK: i32 = 48;
const PREDICTION_ORIGIN_UTF16_LOOKAHEAD: i32 = 8;

fn fresh_last_valid_anchor(
    anchor: Option<(RECT, Option<HWND>, Instant)>,
    now: Instant,
) -> Option<(RECT, Option<HWND>)> {
    anchor.and_then(|(rect, win, captured_at)| {
        (now.saturating_duration_since(captured_at) <= LAST_VALID_ANCHOR_TTL)
            .then_some((rect, win))
    })
}

fn assemble_classics_left_context(
    pre_left: Option<&str>,
    is_flow_a: bool,
    chain_prev2: &str,
    prev1: &str,
    simplified: &str,
) -> String {
    let raw_left = match pre_left {
        Some(l) if !l.is_empty() => {
            format!("{}{}", crate::output_script::model_context(l), simplified)
        }
        _ if is_flow_a => format!("{chain_prev2}{simplified}"),
        _ => format!("{chain_prev2}{prev1}{simplified}"),
    };
    bounded_tail_chars(&raw_left, MAX_NEXT_WORD_CONTEXT_CHARS).to_owned()
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PredictionOriginGuard {
    committed_at: Instant,
    /// Exact document suffix expected immediately left of the caret after commit.
    expected_left_suffix: String,
    /// True when the document already contained readable text before the triggering commit.
    had_prior_text: bool,
}

impl PredictionOriginGuard {
    fn from_commit(at: Instant, pre_left: Option<&str>, document_committed: &str) -> Self {
        let prior = pre_left.unwrap_or("");
        let had_prior_text = !prior.is_empty();
        let combined = if had_prior_text {
            format!("{prior}{document_committed}")
        } else {
            document_committed.to_owned()
        };
        Self {
            committed_at: at,
            expected_left_suffix: bounded_tail_chars(&combined, PREDICTION_ORIGIN_SUFFIX_MAX_CHARS)
                .to_owned(),
            had_prior_text,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PredictionEndEditProbe {
    selection_collapsed: bool,
    /// Raw document text read immediately before the selection, if `GetText` succeeded.
    left_text: Option<String>,
    /// True when readable text exists immediately to the right of the selection.
    right_non_empty: bool,
}

fn should_suppress_prediction_end_edit(
    origin: Option<&PredictionOriginGuard>,
    now: Instant,
    held_mouse: bool,
    probe: Option<&PredictionEndEditProbe>,
) -> bool {
    let Some(origin) = origin else {
        return false;
    };
    if held_mouse || now.saturating_duration_since(origin.committed_at) > PREDICTION_ORIGIN_EDIT_GRACE
    {
        return false;
    }
    let Some(probe) = probe else {
        return true;
    };
    if !probe.selection_collapsed {
        return false;
    }
    let Some(left_text) = probe.left_text.as_deref() else {
        return true;
    };
    if left_text.is_empty() {
        // An emptied transitory `<textarea>` (e.g. xterm.js / terminal) had no prior document text
        // and leaves nothing right of the caret. If text exists right of the caret (caret jumped
        // to offset 0) or a non-empty document was wiped externally, dismiss immediately.
        return !probe.right_non_empty && !origin.had_prior_text;
    }
    !origin.expected_left_suffix.is_empty() && left_text.ends_with(&origin.expected_left_suffix)
}

fn probe_prediction_end_edit_context(
    context: Option<&ITfContext>,
    ec: u32,
) -> Option<PredictionEndEditProbe> {
    let context = context?;
    let mut selections = [TF_SELECTION::default()];
    let mut fetched = 0_u32;
    // SAFETY: `ec` is the read-only edit cookie supplied by TSF for this `OnEndEdit` callback.
    let got =
        unsafe { context.GetSelection(ec, TF_DEFAULT_SELECTION, &mut selections, &mut fetched) };
    let range = if got.is_ok() && fetched > 0 {
        // SAFETY: take ownership of the COM range from `ManuallyDrop` so it is released once.
        unsafe { ManuallyDrop::take(&mut selections[0].range) }
    } else {
        None
    }?;
    // SAFETY: `range` belongs to `context` under live read cookie `ec`.
    let selection_collapsed = unsafe { range.IsEmpty(ec) }.map_or(true, |b| b.as_bool());
    if !selection_collapsed {
        return Some(PredictionEndEditProbe {
            selection_collapsed: false,
            left_text: None,
            right_non_empty: false,
        });
    }
    let left_text = (|| -> Option<String> {
        let preceding = unsafe { range.Clone().ok()? };
        unsafe { preceding.Collapse(ec, TF_ANCHOR_START).ok()? };
        let mut shifted = 0_i32;
        unsafe {
            preceding
                .ShiftStart(
                    ec,
                    -PREDICTION_ORIGIN_UTF16_LOOKBACK,
                    &mut shifted,
                    std::ptr::null(),
                )
                .ok()?;
        }
        let mut utf16 = [0_u16; PREDICTION_ORIGIN_UTF16_LOOKBACK as usize];
        let mut read = 0_u32;
        unsafe { preceding.GetText(ec, 0, &mut utf16, &mut read).ok()? };
        let read = usize::try_from(read).ok().filter(|n| *n <= utf16.len())?;
        let raw = String::from_utf16_lossy(&utf16[..read]);
        Some(raw)
    })();
    let right_non_empty = if left_text.as_deref() == Some("") {
        (|| -> Option<bool> {
            let following = unsafe { range.Clone().ok()? };
            unsafe { following.Collapse(ec, TF_ANCHOR_END).ok()? };
            let mut shifted = 0_i32;
            unsafe {
                following
                    .ShiftEnd(
                        ec,
                        PREDICTION_ORIGIN_UTF16_LOOKAHEAD,
                        &mut shifted,
                        std::ptr::null(),
                    )
                    .ok()?;
            }
            let mut utf16 = [0_u16; PREDICTION_ORIGIN_UTF16_LOOKAHEAD as usize];
            let mut read = 0_u32;
            unsafe { following.GetText(ec, 0, &mut utf16, &mut read).ok()? };
            Some(read > 0)
        })()
        .unwrap_or(false)
    } else {
        false
    };
    Some(PredictionEndEditProbe {
        selection_collapsed: true,
        left_text,
        right_non_empty,
    })
}

pub(crate) fn is_han_char(c: char) -> bool {
    ('\u{3400}'..='\u{4dbf}').contains(&c) || ('\u{4e00}'..='\u{9fff}').contains(&c)
}

fn trailing_han_word(text: &str, max_chars: usize) -> String {
    let mut start = text.len();
    for (taken, (idx, ch)) in text.char_indices().rev().enumerate() {
        if !is_han_char(ch) || taken >= max_chars {
            break;
        }
        start = idx;
    }
    text[start..].to_owned()
}

#[derive(Clone, Debug)]
struct WinLastCommitSnapshot {
    committed_text: String,
    raw_pinyin: String,
    context_id: ContextId,
    rejected_id: Option<CandidateId>,
}

/// Active desktop next-word prediction popup (no active `ITfComposition`, orthogonal to `ImeCore`).
struct PredictionSession {
    snapshot: CandidateSnapshot,
    /// Canonical simplified strings indexed identically to `snapshot.entries()`.
    canonical_texts: Vec<String>,
    header_label: &'static str,
    /// Whether unmodified `Space` commits the top suggestion (enabled for classics continuations).
    space_commits: bool,
    /// Selection pill stays hidden until an explicit UI/mouse selection so Space/Enter never look
    /// armed to commit.
    highlight_selection: bool,
}

fn sync_core_appearance(core: &mut ImeCore) {
    let app = &ime_preferences_windows::current().preferences.appearance;
    core.set_candidate_page_size(usize::from(app.page_size));
    core.set_candidate_orientation(app.orientation == 1 && !app.diagnostics);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PredictionKeyDecision {
    /// Bare modifier key-down (Shift/Ctrl/Alt/Win): pass through without closing popup yet.
    IgnoreModifier,
    /// Eat the key and handle it purely inside `PredictionSession`.
    DismissConsumed,
    CommitPageSlot(usize),
    /// Do not eat for prediction: dismiss popup immediately and let normal typing/pass-through run.
    DismissAndPassThrough { keep_chain: bool },
}

fn is_bare_modifier_vk(virtual_key: u16) -> bool {
    matches!(virtual_key, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

fn classify_prediction_key(
    page_len: usize,
    space_commits: bool,
    event: ime_types::KeyEvent,
) -> PredictionKeyDecision {
    if is_bare_modifier_vk(event.identity.virtual_key) {
        return PredictionKeyDecision::IgnoreModifier;
    }
    let has_sys = event.modifiers.has_system_modifier();
    if !has_sys && !event.modifiers.shift {
        match event.key {
            Key::Escape => return PredictionKeyDecision::DismissConsumed,
            Key::Space if space_commits && page_len >= 1 => {
                return PredictionKeyDecision::CommitPageSlot(0);
            }
            _ if event.identity.virtual_key == VK_TAB.0 && page_len >= 1 => {
                return PredictionKeyDecision::CommitPageSlot(0);
            }
            _ => {}
        }
    }
    // Bare digits 0-9, Alt+digits, Enter, paging keys, and punctuation always pass through cleanly
    // (Space also passes through except on classics continuations where `space_commits` is true).
    // Lowercase pinyin letter starting the next word keeps `(prev2, prev1)` chain alive so
    // contiguous desktop typing still teaches personal bigrams without clicking predictions;
    // unshifted comma/semicolon keeps the last word alive long enough for classics continuation.
    let keep_chain = !has_sys
        && !event.modifiers.shift
        && (matches!(event.key, Key::Letter(ch) if ch.is_ascii_lowercase())
            || matches!(event.identity.virtual_key, 0xBC | 0xBA)
            || matches!(event.key, Key::Literal("，" | "；" | "," | ";")));
    PredictionKeyDecision::DismissAndPassThrough { keep_chain }
}

#[derive(Default)]
struct ActivationState {
    thread_id: u32,
    thread_mgr: Option<ITfThreadMgr>,
    client_id: u32,
    activation_flags: u32,
    key_sink_advised: bool,
    thread_sink_cookie: Option<u32>,
    context_sink_cookie: Option<u32>,
    layout_sink_cookie: Option<u32>,
    current_context: Option<ITfContext>,
    composition: Option<ITfComposition>,
    composition_engine_generation: Option<[u8; 32]>,
    display_attribute_atom: Option<u32>,
    ending_composition: bool,
    candidate_ui: Option<CandidateUiLifecycle>,
    ipc_bridge: Option<IpcBridge>,
    layout_refresh: LayoutRefreshGate,
    frontend_session_id: u64,
    frontend_revision: u64,
    frontend_focused: bool,
    last_frontend_status: Option<Instant>,
    typing: TypingCounters,
    composition_started_at: Option<Instant>,
    active: bool,
    deactivating: bool,
    core: ImeCore,
    next_rank_request_id: u64,
    /// When the host was first asked for this generation; read while its answer is out.
    awaiting_since: Option<(ime_types::ContextEpoch, ime_types::Generation, Instant)>,
    /// When the oldest key now queued behind a pending pick was held back (docs/134).
    queued_keys_since: Option<Instant>,
    /// The document text around the open composition (docs/139); gone when it ends.
    surroundings: DocumentSurroundings,
    /// Which of the two document-text notes this activation has already written.
    surroundings_noted: SurroundingsNoted,
    /// What this input method itself typed into the bound context (docs/140). Memory only.
    commit_record: CommitRecord,
    /// What the text around compositions was, counted for the log.
    surroundings_tally: SurroundingsTally,
    /// The thread manager's keyboard open/close compartment (docs/157).
    open_close: Option<WatchedCompartment>,
    /// The bound context's keyboard-disabled and empty-context compartments (docs/157).
    context_disabled: Option<WatchedCompartment>,
    context_empty: Option<WatchedCompartment>,
    /// What the three said when last read: while any says so, every key goes to the application.
    keyboard_switches: KeyboardSwitches,
    /// This activation has bound a focused context (docs/160).
    focus_seen: bool,
    /// Desktop next-word prediction state when `core` is `ImeState::Idle`.
    prediction: Option<PredictionSession>,
    /// Contiguous simplified Chinese commit chain `(prev2, prev1)` for next-word prediction & learning.
    prediction_chain: Option<(String, String)>,
    /// Caret anchor captured right inside the triggering `Commit`/`Insert` edit session.
    pending_prediction_anchor: Option<(RECT, Option<HWND>)>,
    /// Most recent non-empty caret/composition anchor in `current_context`, used as an immediate
    /// fallback when Chromium/Electron transiently returns `TS_E_NOLAYOUT` right after a commit.
    last_valid_anchor: Option<(RECT, Option<HWND>, Instant)>,
    /// Rolling bounded ASCII tail tracked while idle in Chinese mode for `=` inline arithmetic.
    idle_left_ascii_tail: String,
    /// Immediately preceding committed Chinese word eligible for `Ctrl+Shift+R` reconvert.
    last_commit_snapshot: Option<WinLastCommitSnapshot>,
    /// Optional generation + rejected candidate ID to advance away from once host decode returns.
    reconvert_rejected_target: Option<(ime_types::Generation, CandidateId)>,
    /// Whether the currently focused TSF context is known to be a sensitive (password/PIN) scope.
    context_sensitive: bool,
}

/// The document text on both sides of the open composition, as the text store last gave it.
#[derive(Default)]
struct DocumentSurroundings {
    left: String,
    right: String,
    /// The text came from the commit record, the application having given none.
    from_record: bool,
}

/// How often compositions found text around them, and where it came from, since activation.
/// Counts only: enough to tell from the log which applications hand text to an input method,
/// and how well the commit record matches the ones that do (docs/140).
#[derive(Default)]
struct SurroundingsTally {
    compositions: u32,
    left_text: u32,
    left_empty: u32,
    left_unread: u32,
    right_text: u32,
    scope_withheld: u32,
    record_left: u32,
    record_right: u32,
    record_agreed: u32,
    record_contradicted: u32,
    record_dropped: u32,
    /// `compositions` when the tally was last written to the log.
    written_at: u32,
}

/// The tally goes to the log once per this many compositions, and when the IME is switched off.
const TALLY_EVERY_COMPOSITIONS: u32 = 200;

impl SurroundingsTally {
    /// The log line, if there is anything new to say; `due_only` waits for a full batch.
    fn take_line(&mut self, due_only: bool) -> Option<String> {
        let unwritten = self.compositions - self.written_at;
        if unwritten == 0 || (due_only && unwritten < TALLY_EVERY_COMPOSITIONS) {
            return None;
        }
        self.written_at = self.compositions;
        Some(format!(
            "process={} compositions={} left_text={} left_empty={} left_unread={} right_text={} \
             scope_withheld={} record_left={} record_right={} record_agreed={} \
             record_contradicted={} record_dropped={}",
            host_process_name(),
            self.compositions,
            self.left_text,
            self.left_empty,
            self.left_unread,
            self.right_text,
            self.scope_withheld,
            self.record_left,
            self.record_right,
            self.record_agreed,
            self.record_contradicted,
            self.record_dropped,
        ))
    }
}

/// The file name of the executable this TIP is loaded into, so the tally can be read per
/// application. Only plain ASCII name characters are kept; the path is not.
fn host_process_name() -> &'static str {
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(|| {
        let mut buffer = [0_u16; 520];
        // SAFETY: the buffer is writable for its whole length; no module names the executable.
        let length = unsafe { GetModuleFileNameW(None, &mut buffer) } as usize;
        let path = String::from_utf16_lossy(&buffer[..length.min(buffer.len())]);
        process_file_name(&path)
    })
}

fn process_file_name(path: &str) -> String {
    let name: String = path
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || "._-".contains(*character))
        .take(64)
        .collect();
    if name.is_empty() {
        "unknown".to_owned()
    } else {
        name.to_ascii_lowercase()
    }
}

/// The commit record's name for an action. Sequences start over with every context epoch.
pub(crate) fn action_id(action: &DocumentAction) -> ActionId {
    (action.context_epoch.0, action.operation_sequence.0)
}

/// Whether the key types `character` on the keyboard layout in use. The digit row types
/// other characters on some layouts, and then what went into the document is not known.
fn layout_types(virtual_key: u16, character: char) -> bool {
    // SAFETY: this Win32 function has no pointer preconditions.
    let typed = unsafe { MapVirtualKeyW(u32::from(virtual_key), MAPVK_VK_TO_CHAR) };
    typed == u32::from(character)
}

/// The clock and the pointer position the commit record is shown at every event it is told of.
fn commit_record_ambient() -> (u64, Option<(i32, i32)>) {
    static STARTED: OnceLock<Instant> = OnceLock::new();
    let elapsed = STARTED.get_or_init(Instant::now).elapsed().as_millis();
    let mut point = POINT::default();
    // SAFETY: `point` is a valid, writable POINT for the duration of the call.
    let pointer = unsafe { GetCursorPos(&mut point) }
        .is_ok()
        .then_some((point.x, point.y));
    (u64::try_from(elapsed).unwrap_or(u64::MAX), pointer)
}

/// Shows the commit record the pointer and the clock, and says whether the IME is at rest: no
/// composition open and no key waiting. `missed` is set when an event could not reach the
/// record; nothing it holds can be trusted after that.
fn reach_commit_record(missed: &Cell<bool>, state: &mut ActivationState) -> bool {
    if missed.replace(false) {
        state.commit_record.reset();
    }
    let (now, pointer) = commit_record_ambient();
    state.commit_record.observe(now, pointer);
    matches!(state.core.state(), ImeState::Idle | ImeState::Direct) && !state.core.has_queued_keys()
}

#[derive(Default)]
struct SurroundingsNoted {
    right_text_read: bool,
    remembered_text_used: bool,
}

/// Settles the text around the composition for one request.
///
/// The document outside a composition does not change while it is open, and every text store
/// answers before the first preedit character goes in. Some answer with nothing, or with less,
/// once the composition is live. Such an answer says nothing new, so the request keeps what was
/// read earlier in the same composition; an answer that differs is taken as the document itself
/// having changed. `left` is `None` when the read failed. The last value says whether remembered
/// text stood in for the answer on either side.
fn settle_surroundings(
    remembered: &mut DocumentSurroundings,
    composition_start: bool,
    left: Option<String>,
    right: String,
) -> (Option<String>, String, bool) {
    if composition_start {
        *remembered = DocumentSurroundings::default();
    }
    let mut stood_in = false;
    let left = match left {
        Some(text) if !remembered.left.ends_with(&text) => {
            remembered.left.clone_from(&text);
            Some(text)
        }
        left if remembered.left.is_empty() => left,
        left => {
            stood_in |= left.as_deref() != Some(remembered.left.as_str());
            Some(remembered.left.clone())
        }
    };
    let right = if remembered.right.starts_with(&right) {
        stood_in |= right != remembered.right;
        remembered.right.clone()
    } else {
        remembered.right.clone_from(&right);
        right
    };
    (left, right, stood_in)
}

#[implement(
    ITfTextInputProcessorEx,
    ITfKeyEventSink,
    ITfCompositionSink,
    ITfThreadMgrEventSink,
    ITfTextEditSink,
    ITfTextLayoutSink,
    ITfDisplayAttributeProvider,
    ITfCompartmentEventSink
)]
pub struct TextService {
    _counter: ObjectCounter,
    fatal_inert: Cell<bool>,
    state: RefCell<ActivationState>,
    input_settings: Rc<InputSettings>,
    shift_tap: RefCell<ShiftTapTracker>,
    /// Set while queued keys are being replayed, so an edit session or a message pumped inside
    /// it cannot start a second replay of the same queue.
    replaying_queued_keys: Cell<bool>,
    /// Set when something the commit record follows happened while it could not be reached.
    commit_record_missed: Cell<bool>,
    /// Origin snapshot of the most recent prediction-triggering Commit/Insert, used to tolerate
    /// immediate TSF `OnEndEdit` and Chromium/Electron async DOM-sync `OnEndEdit` echoes while
    /// still dismissing on touchpad taps or external document rewrites.
    prediction_origin: RefCell<Option<PredictionOriginGuard>>,
    /// Virtual key eaten on key-down by `PredictionSession`, matched on key-up for TSF symmetry.
    prediction_eaten_vk: Cell<Option<u16>>,
}

fn lone_consonant_operator_key(
    virtual_key: u16,
    shift: bool,
    unshifted_minus_as_char: bool,
) -> Option<Key> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_ADD, VK_MULTIPLY, VK_OEM_3, VK_OEM_5, VK_OEM_MINUS, VK_OEM_PLUS,
    };
    match (virtual_key, shift) {
        (0x32, true) => Some(Key::Literal("@")),
        (0x33, true) => Some(Key::Literal("#")),
        (0x35, true) => Some(Key::Literal("%")),
        (0x36, true) => Some(Key::Literal("^")),
        (0x37, true) => Some(Key::Literal("&")),
        (0x38, true) => Some(Key::Literal("*")),
        (vk, false) if vk == VK_MULTIPLY.0 => Some(Key::Literal("*")),
        (vk, true) if vk == VK_OEM_PLUS.0 => Some(Key::Literal("+")),
        (vk, false) if vk == VK_ADD.0 => Some(Key::Literal("+")),
        (vk, true) if vk == VK_OEM_5.0 => Some(Key::Literal("|")),
        (vk, true) if vk == VK_OEM_3.0 => Some(Key::Literal("~")),
        (vk, true) if vk == VK_OEM_MINUS.0 => Some(Key::Literal("_")),
        (vk, false) if vk == VK_OEM_MINUS.0 && unshifted_minus_as_char => Some(Key::Literal("-")),
        _ => None,
    }
}

fn maybe_advance_reconvert_selection(
    state: &mut ActivationState,
    generation: ime_types::Generation,
) -> bool {
    let Some((target_gen, rejected_id)) = state.reconvert_rejected_target else {
        return false;
    };
    if generation != target_gen {
        return false;
    }
    state.reconvert_rejected_target = None;
    let Some(snapshot) = state.core.candidate_snapshot() else {
        return false;
    };
    if snapshot.selected_id() != rejected_id || snapshot.entries().len() < 2 {
        return false;
    }
    let Some(alt_id) = snapshot
        .entries()
        .iter()
        .find(|entry| entry.id() != rejected_id)
        .map(ime_types::CandidateEntry::id)
    else {
        return false;
    };
    let rev = snapshot.revision();
    state.core.select_candidate(alt_id, rev)
}

fn push_idle_ascii_tail_str(tail: &mut String, text: &str) {
    for ch in text.chars() {
        if tail.chars().count() >= 48 {
            if let Some((idx, _)) = tail.char_indices().nth(1) {
                tail.drain(..idx);
            }
        }
        tail.push(ch);
    }
}

fn idle_passed_ascii_char(event: ime_types::KeyEvent) -> Option<char> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        VK_ADD, VK_DECIMAL, VK_DIVIDE, VK_MULTIPLY, VK_OEM_2, VK_OEM_MINUS, VK_OEM_PERIOD,
        VK_OEM_PLUS, VK_SPACE, VK_SUBTRACT,
    };
    if event.modifiers.has_system_modifier() {
        return None;
    }
    let vk = event.identity.virtual_key;
    match (vk, event.modifiers.shift) {
        (0x30..=0x39, false) => char::from_u32(u32::from(vk)),
        (0x60..=0x69, false) => char::from_u32(u32::from(vk - 0x60 + b'0' as u16)),
        (v, false) if v == VK_OEM_PERIOD.0 || v == VK_DECIMAL.0 => Some('.'),
        (v, false) if v == VK_OEM_MINUS.0 || v == VK_SUBTRACT.0 => Some('-'),
        (v, true) if v == VK_OEM_PLUS.0 => Some('+'),
        (v, false) if v == VK_ADD.0 => Some('+'),
        (0x38, true) => Some('*'),
        (v, false) if v == VK_MULTIPLY.0 => Some('*'),
        (v, false) if v == VK_OEM_2.0 || v == VK_DIVIDE.0 => Some('/'),
        (0x36, true) => Some('^'),
        (v, false) if v == VK_SPACE.0 => Some(' '),
        _ => None,
    }
}

impl TextService {
    pub fn new() -> Self {
        if !cfg!(test) {
            ime_preferences_windows::refresh_profile_on_activation();
            crate::diag_log::refresh_from_preferences();
        }
        let input_settings = Rc::new(InputSettings::default());
        Self {
            _counter: ObjectCounter::new(),
            fatal_inert: Cell::new(false),
            state: RefCell::new(ActivationState::default()),
            input_settings,
            shift_tap: RefCell::new(ShiftTapTracker::default()),
            replaying_queued_keys: Cell::new(false),
            commit_record_missed: Cell::new(false),
            prediction_origin: RefCell::new(None),
            prediction_eaten_vk: Cell::new(None),
        }
    }

    fn decode_key_event(&self, wparam: WPARAM, lparam: LPARAM) -> ime_types::KeyEvent {
        let mut event =
            decode_key_event(wparam, lparam, self.input_settings.full_width_punctuation());
        if matches!(event.key, Key::PageUp | Key::PageDown)
            && !ime_preferences_windows::current()
                .preferences
                .general
                .paging_key_allowed(event.identity.virtual_key)
        {
            event.key = Key::Other;
        }
        event
    }

    /// Decodes a key-down. Right after a digit, `.`, `:` and `/` keep their half-width form
    /// (docs/157): inside a composition when what it would commit ends with a digit, and outside
    /// one when the character before the caret is a digit this IME saw typed.
    fn decode_key_down(
        &self,
        wparam: WPARAM,
        lparam: LPARAM,
        from_test: bool,
    ) -> ime_types::KeyEvent {
        let mut event = self.decode_key_event(wparam, lparam);
        if matches!(event.key, Key::Other)
            && !event.modifiers.shift
            && !event.modifiers.has_system_modifier()
            && event.identity.virtual_key
                == windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_7.0
            && self
                .state
                .try_borrow()
                .is_ok_and(|state| state.core.incoming_key_accepts_syllable_separator())
        {
            event.key = Key::Literal("'");
        }
        let mut is_digit_sep = false;
        if matches!(event.key, Key::Literal(_))
            && !event.modifiers.has_system_modifier()
            && let Some(half) = digit_separator(event.identity.virtual_key, event.modifiers.shift)
            && self.key_follows_digit(lparam, event, from_test)
        {
            event.key = Key::Literal(half);
            is_digit_sep = true;
        }
        if !event.modifiers.has_system_modifier() && !is_digit_sep {
            let slash_allowed_from_idle = !ime_preferences_windows::active()
                || ime_preferences_windows::current()
                    .preferences
                    .general
                    .slash_symbols;
            if !event.modifiers.shift
                && event.identity.virtual_key
                    == windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_2.0
                && !self.key_follows_digit(lparam, event, from_test)
                && self.state.try_borrow().is_ok_and(|state| {
                    state.core.is_slash_composition()
                        || (slash_allowed_from_idle && state.core.state() == ImeState::Idle)
                })
            {
                event.key = Key::SlashLeader;
            } else if event.modifiers.shift
                && event.identity.virtual_key
                    == windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_MINUS.0
                && self
                    .state
                    .try_borrow()
                    .is_ok_and(|state| state.core.is_slash_composition())
            {
                event.key = Key::Literal("_");
            } else if !event.modifiers.shift
                && matches!(event.identity.virtual_key, vk if vk == windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_PERIOD.0
                    || vk == windows::Win32::UI::Input::KeyboardAndMouse::VK_DECIMAL.0)
                && self
                    .state
                    .try_borrow()
                    .is_ok_and(|state| state.core.slash_accepts_dot())
            {
                event.key = Key::Literal(".");
            } else if !event.modifiers.shift
                && event.identity.virtual_key
                    == windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_MINUS.0
                && self.state.try_borrow().is_ok_and(|state| {
                    state.core.is_slash_composition()
                        && (event.key == Key::Other
                            || state
                                .core
                                .candidate_snapshot()
                                .is_none_or(|snap| snap.page_start() == 0))
                })
            {
                event.key = Key::Literal("-");
            }
        }
        if !event.modifiers.has_system_modifier()
            && !is_digit_sep
            && self
                .state
                .try_borrow()
                .is_ok_and(|state| state.core.is_lone_consonant_unselected_input())
        {
            use windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_MINUS;
            let unshifted_minus_as_char = event.identity.virtual_key == VK_OEM_MINUS.0
                && !event.modifiers.shift
                && (event.key == Key::Other
                    || self.state.try_borrow().is_ok_and(|state| {
                        state
                            .core
                            .candidate_snapshot()
                            .is_none_or(|snap| snap.page_start() == 0)
                    }));
            if let Some(op_key) = lone_consonant_operator_key(
                event.identity.virtual_key,
                event.modifiers.shift,
                unshifted_minus_as_char,
            ) {
                event.key = op_key;
            }
        }
        event
    }

    fn key_follows_digit(
        &self,
        lparam: LPARAM,
        event: ime_types::KeyEvent,
        from_test: bool,
    ) -> bool {
        if let Ok(state) = self.state.try_borrow()
            && matches!(
                state.core.state(),
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting
            )
        {
            return state.core.composition_ends_with_digit();
        }
        let stamp = KeyStamp {
            virtual_key: event.identity.virtual_key,
            lparam: lparam.0,
            // SAFETY: this Win32 function has no preconditions.
            message_time: unsafe { GetMessageTime() },
            from_test,
        };
        let mut follows = false;
        self.tell_commit_record(|record, _| follows = record.follows_digit(stamp));
        follows
    }

    /// What the three keyboard switches say right now (docs/157), without acting on it.
    fn keyboard_switches_now(&self) -> KeyboardSwitches {
        let Ok(state) = self.state.try_borrow() else {
            return KeyboardSwitches::default();
        };
        KeyboardSwitches::from_flags(
            state.open_close.as_ref().and_then(WatchedCompartment::flag),
            state
                .context_disabled
                .as_ref()
                .and_then(WatchedCompartment::flag),
            state
                .context_empty
                .as_ref()
                .and_then(WatchedCompartment::flag),
        )
    }

    /// For a host asking about a key: what the switches say. A change that no notification
    /// reported is acted on from the message loop, never inside the question.
    fn keyboard_switches_for_test(&self) -> KeyboardSwitches {
        let now = self.keyboard_switches_now();
        if let Ok(state) = self.state.try_borrow()
            && state.keyboard_switches != now
            && let Some(bridge) = state.ipc_bridge.as_ref()
        {
            bridge.nudge();
        }
        now
    }

    /// What the switches said when last read.
    fn keyboard_switches_kept(&self) -> KeyboardSwitches {
        self.state.try_borrow().map_or_else(
            |_| KeyboardSwitches::default(),
            |state| state.keyboard_switches,
        )
    }

    fn keyboard_is_off(&self) -> bool {
        self.keyboard_switches_kept().off()
    }

    /// A key that goes to the application because the IME is off (docs/157). While only the
    /// open/close switch keeps it off, Shift presses are still watched, so that a lone tap can
    /// open it again (docs/160); otherwise none is.
    fn observe_key_while_off(
        &self,
        switches: KeyboardSwitches,
        event: ime_types::KeyEvent,
        lparam: LPARAM,
    ) {
        self.observe_key_while_off_with_stroke(switches, event, || ShiftStroke::read(lparam));
    }

    fn observe_key_while_off_with_stroke(
        &self,
        switches: KeyboardSwitches,
        event: ime_types::KeyEvent,
        stroke: impl FnOnce() -> ShiftStroke,
    ) {
        if switches.shift_tap_effect() != ShiftTapEffect::Reopen {
            self.shift_tap.borrow_mut().cancel();
            return;
        }
        let enabled = self.input_settings.shift_enabled_for(event.identity);
        self.shift_tap.borrow_mut().observe_key_down(
            event.identity.virtual_key,
            event.modifiers,
            enabled,
            stroke,
        );
    }

    /// Reads the switches and keeps what they say (docs/157). When they turn the IME off, the
    /// open composition and any keys queued behind it are cancelled as Escape would cancel them;
    /// the mode the user chose stays for when the application turns the IME on again.
    fn refresh_keyboard_switches(&self, owner: ComObject<TextService>) {
        let now = self.keyboard_switches_now();
        let (was, context) = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            if !state.active || state.deactivating {
                return;
            }
            (
                std::mem::replace(&mut state.keyboard_switches, now),
                state.current_context.clone(),
            )
        };
        if now == was {
            return;
        }
        if now.off() && !was.off() {
            if let Ok(mut shift_tap) = self.shift_tap.try_borrow_mut() {
                shift_tap.cancel();
            }
            let outcome = self.state.try_borrow_mut().map(|mut state| {
                state.queued_keys_since = None;
                state.core.cancel_composition()
            });
            if let (
                Ok(KeyOutcome::Consumed {
                    action: Some(action),
                }),
                Some(context),
            ) = (outcome, context)
            {
                self.reset_candidate_ui_for_pending_generation(&action);
                if request_document_action(owner, context, action).is_err() {
                    self.mark_action_fault(FaultReason::EditSessionRejected);
                }
            }
        }
        record_bridge_event(
            "keyboard_switches",
            &format!(
                "closed={} disabled={} empty={}",
                now.closed, now.disabled, now.empty
            ),
        );
        self.report_frontend_status(true);
    }

    /// Opens the IME again, as this TIP's client, when the open/close switch reads closed: the
    /// user asked for 中 on the status bar (docs/157) or with a Shift tap, or the close came before
    /// the thread's first focus (docs/160). A context that takes no keyboard input stays as it
    /// is. Says whether it opened, with `reason` in the log then.
    fn open_keyboard(&self, reason: &str) -> bool {
        let target = self.state.try_borrow().ok().and_then(|state| {
            let compartment = state.open_close.as_ref()?;
            (compartment.flag() == Some(false)).then(|| (compartment.handle(), state.client_id))
        });
        let Some((compartment, client_id)) = target else {
            return false;
        };
        record_bridge_event("keyboard_reopened", &format!("reason={reason}"));
        // The sink hears of the change at once, with the state free to update.
        crate::keyboard_switch::set_flag(&compartment, client_id, true).is_ok()
    }

    /// Ends the Shift press a release belongs to and says whether it switches the mode
    /// (docs/157). How long lone presses lasted goes to the log once per batch, as counts only.
    fn finish_shift_press(&self, virtual_key: u16, lparam: LPARAM, enabled: bool) -> bool {
        self.finish_shift_press_with_stroke(virtual_key, enabled, || ShiftStroke::read(lparam))
    }

    fn finish_shift_press_with_stroke(
        &self,
        virtual_key: u16,
        enabled: bool,
        release: impl FnOnce() -> ShiftStroke,
    ) -> bool {
        let (release, line) = {
            let mut shift_tap = self.shift_tap.borrow_mut();
            let release = shift_tap.complete_key_up(virtual_key, enabled, release);
            (release, shift_tap.take_tally_line(true))
        };
        if let Some(line) = line {
            record_shift_tally(&line);
        }
        release.switches()
    }

    /// A lone Shift tap, under what the switches said when its release came (docs/160).
    fn apply_shift_tap(
        &self,
        effect: ShiftTapEffect,
        owner: ComObject<TextService>,
        context: Option<ITfContext>,
    ) {
        match effect {
            ShiftTapEffect::Toggle => self.switch_mode_from_shift(owner, context, None),
            ShiftTapEffect::Reopen => {
                // The status bar said 英, so the tap means 中, whichever mode was kept.
                self.open_keyboard("shift_tap");
                self.switch_mode_from_shift(owner, context, Some(InputMode::Chinese));
            }
            ShiftTapEffect::Nothing => {}
        }
    }

    /// A lone Shift tap switches between Chinese and English, or to `target` when given; the
    /// release itself still goes to the application (docs/157). A composition open at the time
    /// is committed as docs/04 says.
    fn switch_mode_from_shift(
        &self,
        owner: ComObject<TextService>,
        context: Option<ITfContext>,
        target: Option<InputMode>,
    ) {
        let target_mode = match target {
            Some(mode) => {
                self.input_settings.set_mode(mode);
                mode
            }
            None => self.input_settings.toggle_mode(),
        };
        if target_mode != InputMode::Chinese {
            self.dismiss_prediction(true);
        }
        let shift_raw = ime_preferences_windows::current()
            .preferences
            .general
            .shift_raw;
        let outcome = {
            let mut state = self.state.borrow_mut();
            if shift_raw {
                state.core.set_input_mode_from_shift(target_mode)
            } else {
                state.core.set_input_mode(target_mode)
            }
        };
        self.report_frontend_status(true);
        match outcome {
            KeyOutcome::Consumed {
                action: Some(action),
            } => {
                let applied = context
                    .filter(|context| self.callback_context_matches(context))
                    .is_some_and(|context| {
                        request_document_action(owner.clone(), context, action).is_ok()
                    });
                if !applied {
                    // An action the document never takes would break the operation sequence.
                    self.mark_action_fault(FaultReason::EditSessionRejected);
                }
            }
            KeyOutcome::Consumed { action: None } => self.sync_candidate_ui(owner),
            KeyOutcome::PassedThrough => {}
        }
    }

    /// This IME is about to change the document itself: a selection change that follows is its
    /// own, not a Shift+click (docs/157).
    pub(crate) fn note_own_edit(&self) {
        if let Ok(mut shift_tap) = self.shift_tap.try_borrow_mut() {
            shift_tap.editing();
        }
    }

    fn synchronize_input_mode_without_action(&self) {
        let desired = self.input_settings.mode();
        if desired != InputMode::Chinese {
            self.dismiss_prediction(true);
        }
        let mut state = self.state.borrow_mut();
        if state.core.input_mode() != desired
            && matches!(
                state.core.state(),
                ImeState::Disabled | ImeState::Direct | ImeState::Idle
            )
        {
            let outcome = state.core.set_input_mode(desired);
            debug_assert!(matches!(outcome, KeyOutcome::Consumed { action: None }));
        }
    }

    fn report_frontend_status(&self, force: bool) {
        let now = Instant::now();
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        if state.frontend_session_id == 0
            || (!force
                && state.last_frontend_status.is_some_and(|last| {
                    now.saturating_duration_since(last) < FRONTEND_STATUS_INTERVAL
                }))
        {
            return;
        }
        let Some(client) = state
            .ipc_bridge
            .as_ref()
            .map(IpcBridge::frontend_status_client)
        else {
            return;
        };
        state.frontend_revision = state.frontend_revision.saturating_add(1).max(1);
        state.last_frontend_status = Some(now);
        let mut flags = ime_ipc_protocol::FRONTEND_STATUS_FLAG_SCRIPT_SWITCH;
        if self.input_settings.traditional() {
            flags |= ime_ipc_protocol::FRONTEND_STATUS_FLAG_TRADITIONAL;
        }
        if state.active && !state.deactivating {
            flags |= FRONTEND_STATUS_FLAG_ACTIVE;
        }
        if state.frontend_focused {
            flags |= FRONTEND_STATUS_FLAG_FOCUSED;
        }
        // While an application keeps the IME closed, keys go through as English and the status
        // bar says so; clicking it to 中 opens the IME again. A context that takes no keyboard
        // input (a page's blank area, a read-only view) passes keys too, but leaves the status
        // bar as it was, so it does not flicker with every click (docs/157).
        if self.input_settings.mode() == InputMode::Chinese && !state.keyboard_switches.closed {
            flags |= FRONTEND_STATUS_FLAG_CHINESE_MODE;
        }
        if self.input_settings.full_width_punctuation() {
            flags |= FRONTEND_STATUS_FLAG_FULL_WIDTH_PUNCTUATION;
        }
        if self.input_settings.shift_toggle() {
            flags |= FRONTEND_STATUS_FLAG_SHIFT_TOGGLE;
        }
        let thread_id = state.thread_id;
        let session_id = state.frontend_session_id;
        let revision = state.frontend_revision;
        let context = state.current_context.clone();
        let typing = state.typing;
        drop(state);
        let host_window = context
            .as_ref()
            .and_then(candidate_host_window)
            .map_or(0, |window| window.0 as usize as u64);
        let status = FrontendStatusPayload {
            flags,
            process_id: unsafe { GetCurrentProcessId() },
            thread_id,
            session_id,
            revision,
            host_window,
        };
        let _ = client.try_report(status, typing);
    }

    pub(crate) fn is_fatal_inert(&self) -> bool {
        self.fatal_inert.get()
    }

    pub(crate) fn mark_fatal_inert(&self, reason: FaultReason) {
        self.end_candidate_ui();
        self.fatal_inert.set(true);
        let mut ipc_bridge = None;
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.core.enter_fault(FaultLevel::Service, reason);
            replace_composition(&mut state, None);
            ipc_bridge = state.ipc_bridge.take();
        }
        if let Some(mut ipc_bridge) = ipc_bridge {
            self.input_settings.detach_client();
            let _ = ipc_bridge.stop();
        }
    }

    fn mark_action_fault(&self, reason: FaultReason) {
        self.end_candidate_ui();
        let had_composition = self
            .state
            .try_borrow()
            .is_ok_and(|state| state.composition.is_some());
        let cleanup_succeeded = !had_composition || self.cancel_current_composition();
        if let Ok(mut state) = self.state.try_borrow_mut() {
            let level = if cleanup_succeeded {
                FaultLevel::TransientAction
            } else {
                FaultLevel::Context
            };
            state.core.enter_fault(level, reason);
            replace_composition(&mut state, None);
            // After an action that failed, the document is not where the record has it.
            state.commit_record.reset();
        } else {
            self.commit_record_missed.set(true);
        }
    }

    fn cancel_current_composition(&self) -> bool {
        let snapshot = self.state.try_borrow().ok().and_then(|state| {
            Some((
                state.current_context.clone()?,
                state.composition.clone()?,
                state.client_id,
                state.thread_id,
            ))
        });
        let Some((context, composition, client_id, thread_id)) = snapshot else {
            return true;
        };
        // SAFETY: this Win32 function has no pointer preconditions.
        if unsafe { GetCurrentThreadId() } != thread_id {
            return false;
        }
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.ending_composition = true;
        } else {
            return false;
        }
        let result = request_composition_cleanup(&context, composition, client_id);
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.ending_composition = false;
            if result.is_ok() {
                replace_composition(&mut state, None);
            }
        } else {
            return false;
        }
        result.is_ok()
    }

    fn end_candidate_ui(&self) {
        let lifecycle = self
            .state
            .try_borrow_mut()
            .ok()
            .and_then(|mut state| {
                state.prediction = None;
                state.candidate_ui.take()
            });
        if let Some(mut lifecycle) = lifecycle {
            let _ = lifecycle.end();
        }
    }

    pub(crate) fn dismiss_prediction(&self, clear_chain: bool) {
        *self.prediction_origin.borrow_mut() = None;
        let lifecycle = self.state.try_borrow_mut().ok().and_then(|mut state| {
            let had_prediction = state.prediction.take().is_some();
            state.pending_prediction_anchor = None;
            if clear_chain {
                state.prediction_chain = None;
            }
            if let Some(bridge) = state.ipc_bridge.as_mut() {
                bridge.cancel_next_word();
            }
            if had_prediction && state.composition.is_none() {
                state.candidate_ui.take()
            } else {
                None
            }
        });
        if let Some(mut lifecycle) = lifecycle {
            let _ = lifecycle.end();
        }
    }

    pub(crate) fn on_ordinary_text_committed(
        &self,
        owner: ComObject<TextService>,
        action: &DocumentAction,
        committed_text: &str,
        document_committed_text: &str,
        anchor: Option<(RECT, Option<HWND>)>,
        pre_left: Option<String>,
    ) {
        if committed_text == "=" {
            let expr_left = {
                let Ok(mut state) = self.state.try_borrow_mut() else {
                    return;
                };
                if let Some((rect, win)) = anchor
                    && (rect.left != rect.right || rect.top != rect.bottom)
                {
                    state.last_valid_anchor = Some((rect, win, Instant::now()));
                }
                let fallback_tail = std::mem::take(&mut state.idle_left_ascii_tail);
                state.prediction_chain = None;
                match pre_left.as_deref() {
                    Some(left) if !left.is_empty() => left.to_owned(),
                    _ => fallback_tail,
                }
            };
            let prefs = ime_preferences_windows::current();
            if self.input_settings.mode() != InputMode::Chinese
                || !prefs.preferences.general.next_word_prediction
            {
                self.dismiss_prediction(true);
                return;
            }
            if let Some(result) =
                ime_desktop_engine::dynamic_companions::evaluate_idle_inline_arithmetic(&expr_left)
                && let Ok(entry) = CandidateEntry::new(
                    CandidateId(1),
                    result.clone(),
                    None,
                    0,
                    CandidateSource::Model,
                    0.0,
                    None,
                )
            {
                let entry = entry.with_subtitle(Some("算式结果".to_owned()));
                *self.prediction_origin.borrow_mut() = Some(PredictionOriginGuard::from_commit(
                    Instant::now(),
                    pre_left.as_deref(),
                    document_committed_text,
                ));
                self.show_prediction_popup(
                    owner,
                    action.context_id,
                    action.context_epoch,
                    action.generation,
                    ARITHMETIC_PREDICTION_HEADER_LABEL,
                    false,
                    vec![result],
                    vec![entry],
                    anchor,
                );
            } else {
                self.dismiss_prediction(true);
            }
            return;
        }
        if let Ok(mut state) = self.state.try_borrow_mut() {
            push_idle_ascii_tail_str(&mut state.idle_left_ascii_tail, committed_text);
        }
        let simplified = crate::output_script::model_context(committed_text);
        let prefs = ime_preferences_windows::current();
        if let Some(before_punct) = simplified
            .strip_suffix('，')
            .or_else(|| simplified.strip_suffix('；'))
        {
            if self.input_settings.mode() != InputMode::Chinese
                || !prefs.preferences.general.next_word_prediction
                || !prefs.preferences.general.classics_candidates
            {
                self.dismiss_prediction(true);
                return;
            }
            let req = {
                let Ok(mut state) = self.state.try_borrow_mut() else {
                    return;
                };
                if !state.active || state.deactivating || state.core.state() != ImeState::Idle {
                    return;
                }
                let flow_a_word =
                    trailing_han_word(before_punct, ime_ipc_protocol::MAX_NEXT_WORD_PREV_CHARS);
                let is_flow_a = !flow_a_word.is_empty();
                let (chain_prev2, prev1) = if is_flow_a {
                    let cp2 = state
                        .prediction_chain
                        .as_ref()
                        .map(|(_, prev1)| prev1.clone())
                        .unwrap_or_default();
                    (cp2, flow_a_word)
                } else if let Some((ref cp2, ref cp1)) = state.prediction_chain {
                    (cp2.clone(), cp1.clone())
                } else if let Some(ref left) = pre_left {
                    let left_simp = crate::output_script::model_context(left);
                    if left_simp.ends_with(['，', '；']) {
                        (String::new(), String::new())
                    } else {
                        (
                            String::new(),
                            trailing_han_word(&left_simp, ime_ipc_protocol::MAX_NEXT_WORD_PREV_CHARS),
                        )
                    }
                } else {
                    (String::new(), String::new())
                };
                state.prediction_chain = None;
                if prev1.is_empty() {
                    None
                } else {
                    if let Some((rect, win)) = anchor
                        && (rect.left != rect.right || rect.top != rect.bottom)
                    {
                        state.last_valid_anchor = Some((rect, win, Instant::now()));
                    }
                    state.pending_prediction_anchor = anchor;
                    let left_context = assemble_classics_left_context(
                        pre_left.as_deref(),
                        is_flow_a,
                        &chain_prev2,
                        &prev1,
                        &simplified,
                    );
                    Some(NextWordRequestPayload {
                        context_epoch: action.context_epoch.0,
                        pool_revision: action.generation.0,
                        deadline_ms: PREDICTION_DEADLINE_MS,
                        max_candidates: PREDICTION_MAX_CANDIDATES,
                        flags: NEXT_WORD_FLAG_CLASSICS_ONLY,
                        prev2: String::new(),
                        prev1,
                        left_context,
                        candidates: Vec::new(),
                    })
                }
            };
            let Some(req) = req else {
                self.dismiss_prediction(true);
                return;
            };
            *self.prediction_origin.borrow_mut() = Some(PredictionOriginGuard::from_commit(
                Instant::now(),
                pre_left.as_deref(),
                document_committed_text,
            ));
            if let Ok(mut state) = self.state.try_borrow_mut()
                && let Some(bridge) = state.ipc_bridge.as_mut()
            {
                bridge.request_next_word(
                    action.context_id,
                    action.context_epoch,
                    action.generation,
                    req,
                );
            }
            return;
        }

        let word = trailing_han_word(&simplified, ime_ipc_protocol::MAX_NEXT_WORD_PREV_CHARS);
        if word.is_empty()
            || !simplified.chars().next_back().is_some_and(is_han_char)
            || self.input_settings.mode() != InputMode::Chinese
            || !prefs.preferences.general.next_word_prediction
        {
            self.dismiss_prediction(true);
            return;
        }
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        if !state.active || state.deactivating || state.core.state() != ImeState::Idle {
            return;
        }
        let (prev2, record_pair) = match state.prediction_chain.as_ref() {
            Some((_, prev1)) if !prev1.is_empty() => (prev1.clone(), true),
            _ => (String::new(), false),
        };
        let prev1 = word;
        state.prediction_chain = Some((prev2.clone(), prev1.clone()));
        if let Some((rect, win)) = anchor
            && (rect.left != rect.right || rect.top != rect.bottom)
        {
            state.last_valid_anchor = Some((rect, win, Instant::now()));
        }
        state.pending_prediction_anchor = anchor;

        let origin_guard = PredictionOriginGuard::from_commit(
            Instant::now(),
            pre_left.as_deref(),
            document_committed_text,
        );
        let raw_left = match pre_left {
            Some(l) if !l.is_empty() => {
                format!("{}{}", crate::output_script::model_context(&l), simplified)
            }
            _ => format!("{prev2}{prev1}"),
        };
        let left_context = bounded_tail_chars(&raw_left, MAX_NEXT_WORD_CONTEXT_CHARS).to_owned();

        let req = NextWordRequestPayload {
            context_epoch: action.context_epoch.0,
            pool_revision: action.generation.0,
            deadline_ms: PREDICTION_DEADLINE_MS,
            max_candidates: PREDICTION_MAX_CANDIDATES,
            flags: if record_pair {
                NEXT_WORD_FLAG_RECORD_PAIR
            } else {
                0
            },
            prev2,
            prev1,
            left_context,
            candidates: Vec::new(),
        };
        *self.prediction_origin.borrow_mut() = Some(origin_guard);
        if let Some(bridge) = state.ipc_bridge.as_mut() {
            bridge.request_next_word(action.context_id, action.context_epoch, action.generation, req);
        }
    }

    fn apply_completed_next_word(
        &self,
        owner: ComObject<TextService>,
        nw: crate::ipc_bridge::CompletedNextWord,
    ) {
        if self.input_settings.mode() != InputMode::Chinese
            || !ime_preferences_windows::current()
                .preferences
                .general
                .next_word_prediction
            || nw.response.entries.is_empty()
        {
            return;
        }
        let traditional = self.input_settings.traditional();
        let (thread_mgr, context, page_size, anchor, existing_ui) = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            if !state.active
                || state.deactivating
                || state.composition.is_some()
                || state.core.state() != ImeState::Idle
                || state.core.context_id() != Some(nw.context_id)
                || state.core.context_epoch() != nw.context_epoch
                || state.core.generation() != nw.generation
            {
                return;
            }
            (
                state.thread_mgr.clone(),
                state.current_context.clone(),
                state.core.candidate_page_size(),
                state.pending_prediction_anchor,
                state.candidate_ui.take(),
            )
        };
        if let Some(mut old) = existing_ui {
            let _ = old.end();
        }
        let (Some(thread_mgr), Some(context)) = (thread_mgr, context) else {
            return;
        };
        let mut canonical_texts = Vec::with_capacity(nw.response.entries.len());
        let mut entries = Vec::with_capacity(nw.response.entries.len());
        for (idx, item) in nw.response.entries.iter().enumerate() {
            if item.text.is_empty() {
                continue;
            }
            let display_text = crate::output_script::display(&item.text, traditional);
            let display_subtitle = item
                .subtitle
                .as_deref()
                .map(|sub| crate::output_script::display(sub, traditional));
            let Ok(entry) = CandidateEntry::new(
                CandidateId((idx as u64) + 1),
                display_text,
                None,
                0,
                CandidateSource::Model,
                if item.score.is_finite() { item.score } else { 0.0 },
                None,
            ) else {
                continue;
            };
            let entry = entry.with_subtitle(display_subtitle);
            canonical_texts.push(item.text.clone());
            entries.push(entry);
        }
        if entries.is_empty() {
            return;
        }
        let is_classics = nw
            .response
            .entries
            .first()
            .is_some_and(|e| e.flags & NEXT_WORD_RESULT_FLAG_CLASSICS != 0);
        let header_label = if is_classics {
            CLASSICS_PREDICTION_HEADER_LABEL
        } else {
            PREDICTION_HEADER_LABEL
        };
        self.install_prediction_popup(
            owner,
            &context,
            &thread_mgr,
            nw.context_id,
            nw.context_epoch,
            nw.generation,
            page_size,
            header_label,
            is_classics,
            canonical_texts,
            entries,
            anchor,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn show_prediction_popup(
        &self,
        owner: ComObject<TextService>,
        context_id: ContextId,
        context_epoch: ContextEpoch,
        generation: ime_types::Generation,
        header_label: &'static str,
        space_commits: bool,
        canonical_texts: Vec<String>,
        entries: Vec<CandidateEntry>,
        anchor: Option<(RECT, Option<HWND>)>,
    ) {
        let (thread_mgr, context, page_size, existing_ui) = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            if !state.active
                || state.deactivating
                || state.composition.is_some()
                || state.core.state() != ImeState::Idle
            {
                return;
            }
            (
                state.thread_mgr.clone(),
                state.current_context.clone(),
                state.core.candidate_page_size(),
                state.candidate_ui.take(),
            )
        };
        if let Some(mut old) = existing_ui {
            let _ = old.end();
        }
        let (Some(thread_mgr), Some(context)) = (thread_mgr, context) else {
            return;
        };
        self.install_prediction_popup(
            owner,
            &context,
            &thread_mgr,
            context_id,
            context_epoch,
            generation,
            page_size,
            header_label,
            space_commits,
            canonical_texts,
            entries,
            anchor,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn install_prediction_popup(
        &self,
        owner: ComObject<TextService>,
        context: &ITfContext,
        thread_mgr: &ITfThreadMgr,
        context_id: ContextId,
        context_epoch: ContextEpoch,
        generation: ime_types::Generation,
        page_size: usize,
        header_label: &'static str,
        space_commits: bool,
        canonical_texts: Vec<String>,
        entries: Vec<CandidateEntry>,
        anchor: Option<(RECT, Option<HWND>)>,
    ) {
        let first_id = entries[0].id();
        let Ok(snapshot) = CandidateSnapshot::new(
            context_id,
            context_epoch,
            generation,
            1,
            entries,
            first_id,
            0,
            page_size,
            false,
        ) else {
            return;
        };
        // SAFETY: context is currently bound on the owning TSF thread.
        let Ok(document_mgr) = (unsafe { context.GetDocumentMgr() }) else {
            return;
        };
        let context_window = candidate_host_window(context);
        let fallback_anchor = self
            .state
            .try_borrow()
            .ok()
            .and_then(|state| fresh_last_valid_anchor(state.last_valid_anchor, Instant::now()))
            .filter(|(_, cached_win)| {
                cached_win.is_none() || context_window.is_none() || *cached_win == context_window
            });
        let effective_anchor = anchor.or(fallback_anchor);
        let host_window = effective_anchor
            .and_then(|(_, w)| w)
            .or(context_window);
        let Ok(mut lifecycle) = CandidateUiLifecycle::begin(
            thread_mgr,
            document_mgr,
            snapshot.clone(),
            header_label.to_owned(),
            0,
            owner.clone(),
            host_window,
        ) else {
            return;
        };
        // Yield gracefully when a host owns candidate rendering (Chrome Omnibox, Windows SearchBox).
        if !lifecycle.service_draws() {
            let _ = lifecycle.end();
            return;
        }
        lifecycle.set_prediction_style(true, false);
        if let Some((rect, win)) = effective_anchor {
            lifecycle.position(rect, win.or(host_window));
        }
        let installed = if let Ok(mut state) = self.state.try_borrow_mut()
            && state.active
            && !state.deactivating
            && state.composition.is_none()
            && state.core.state() == ImeState::Idle
            && state.core.context_id() == Some(context_id)
            && state.core.context_epoch() == context_epoch
            && state.core.generation() == generation
            && state.candidate_ui.is_none()
        {
            state.candidate_ui = Some(lifecycle);
            state.prediction = Some(PredictionSession {
                snapshot,
                canonical_texts,
                header_label,
                space_commits,
                highlight_selection: false,
            });
            true
        } else {
            let _ = lifecycle.end();
            false
        };
        if installed && anchor.is_none() {
            self.schedule_candidate_layout_refresh(owner, context.clone());
        }
    }

    fn commit_prediction_by_id(
        &self,
        owner: ComObject<TextService>,
        context: ITfContext,
        candidate_id: CandidateId,
    ) -> Result<bool> {
        let action = {
            let mut state = self
                .state
                .try_borrow_mut()
                .map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
            let Some(pred) = state.prediction.take() else {
                return Ok(false);
            };
            let picked_idx = pred
                .snapshot
                .entries()
                .iter()
                .position(|e| e.id() == candidate_id);
            let Some(idx) = picked_idx else {
                return Ok(false);
            };
            let Some(canonical) = pred.canonical_texts.get(idx).cloned() else {
                return Ok(false);
            };
            let old_ui = state.candidate_ui.take();
            let action = state.core.insert_predicted_text(canonical);
            drop(state);
            if let Some(mut lifecycle) = old_ui {
                let _ = lifecycle.end();
            }
            action
        };
        let Some(action) = action else {
            return Ok(false);
        };
        request_document_action(owner, context, action)?;
        Ok(true)
    }

    fn update_prediction_ui(&self) {
        let Ok(state) = self.state.try_borrow() else {
            return;
        };
        let (Some(pred), Some(lifecycle)) = (state.prediction.as_ref(), state.candidate_ui.as_ref())
        else {
            return;
        };
        let _ = lifecycle.update_with_preedit(
            pred.snapshot.clone(),
            pred.header_label.to_owned(),
            0,
        );
        lifecycle.set_prediction_style(true, pred.highlight_selection);
    }

    pub(crate) fn output_action_kind(&self, kind: &DocumentActionKind) -> DocumentActionKind {
        crate::output_script::document_action(kind, self.input_settings.traditional())
    }

    fn refresh_output_script(&self, owner: ComObject<TextService>) {
        // The decoder revision and candidate IDs stay unchanged. Recreate only presentation so
        // the UIElement's stale-revision protection is never relaxed for an unrelated response.
        self.end_candidate_ui();
        self.sync_candidate_ui(owner.clone());
        let target =
            self.state.try_borrow().ok().and_then(|state| {
                Some((state.current_context.clone()?, state.composition.clone()?))
            });
        if let Some((context, composition)) = target {
            let _ = crate::edit_session::request_output_script_refresh(owner, context, composition);
        }
        self.report_frontend_status(true);
    }

    pub(crate) fn output_script_preedit(
        &self,
        context: &ITfContext,
        composition: &ITfComposition,
    ) -> Option<String> {
        let state = self.state.try_borrow().ok()?;
        if !state.active
            || state.deactivating
            || state.ending_composition
            || state.current_context.as_ref() != Some(context)
            || state.composition.as_ref() != Some(composition)
            || !matches!(
                state.core.state(),
                ImeState::Composing | ImeState::Candidates | ImeState::Selecting
            )
        {
            return None;
        }
        Some(crate::output_script::display(
            &format!(
                "{}{}{}{}",
                state.core.converted_prefix(),
                state.core.raw(),
                state.core.trailing_ascii(),
                state.core.queued_display()
            ),
            self.input_settings.traditional(),
        ))
    }

    fn drain_ipc_results(&self, owner: ComObject<TextService>) {
        // A keyboard switch that changed without its notification reaching this IME is caught
        // here, on the owner thread and outside any key test (docs/157).
        self.refresh_keyboard_switches(owner.clone());
        let completed = self
            .state
            .try_borrow_mut()
            .ok()
            .and_then(|mut state| state.ipc_bridge.as_mut().map(IpcBridge::drain_completed))
            .unwrap_or_default();
        let old_script = self.input_settings.traditional();
        let mut input_config_changed = self.input_settings.refresh_preferences();
        for config in completed.input_configs {
            input_config_changed |= self
                .input_settings
                .apply_host_snapshot(config.snapshot, config.command);
        }
        if let Ok(mut state) = self.state.try_borrow_mut() {
            sync_core_appearance(&mut state.core);
            state
                .core
                .set_full_width_punctuation(self.input_settings.full_width_punctuation());
        }
        if input_config_changed {
            self.synchronize_input_mode_without_action();
        }
        if old_script != self.input_settings.traditional() {
            self.refresh_output_script(owner.clone());
        }
        for command in completed.frontend_commands {
            self.apply_frontend_command(owner.clone(), command);
        }
        for action in completed.candidate_ui_actions {
            self.apply_hosted_candidate_ui_action(owner.clone(), action);
        }
        if completed.decode_retries_scheduled > 0 {
            record_bridge_event(
                "decode_transport_retry_scheduled",
                &format!("count={}", completed.decode_retries_scheduled),
            );
        }
        for failure in completed.decode_failures {
            record_bridge_event(
                "decode_transport_rejected",
                &format!("path=async reason={failure:?}"),
            );
        }
        let mut changed = false;
        let decode_finished = completed.decode_finished;
        for rank in completed.ranks {
            // Main ordering is intentionally frozen to the baseline while comparison columns
            // are enabled. A legacy Rank reply must not provide a second path around that policy.
            if !AUTOMATIC_PRIMARY_RERANK {
                continue;
            }
            if let Ok(mut state) = self.state.try_borrow_mut() {
                if state.composition.is_none() {
                    continue;
                }
                if !accept_engine_generation(
                    &mut state.composition_engine_generation,
                    rank.engine_generation_id,
                ) {
                    continue;
                }
                let before_revision = state
                    .core
                    .candidate_snapshot()
                    .map(ime_types::CandidateSnapshot::revision);
                let accepted = state.core.apply_rank_response(
                    &rank.request,
                    &rank.response,
                    rank.total_elapsed,
                );
                let after_revision = state
                    .core
                    .candidate_snapshot()
                    .map(ime_types::CandidateSnapshot::revision);
                changed |= accepted && before_revision != after_revision;
            }
        }
        for decode in completed.decodes {
            if let Ok(mut state) = self.state.try_borrow_mut() {
                if state.composition.is_none() {
                    continue;
                }
                let before_revision = state
                    .core
                    .candidate_snapshot()
                    .map(ime_types::CandidateSnapshot::revision);
                let awaiting_before = state.core.awaiting_host_candidates();
                let ActivationState {
                    core,
                    composition_engine_generation,
                    ..
                } = &mut *state;
                let outcome = apply_engine_decode_response_detailed(
                    core,
                    composition_engine_generation,
                    &decode.request,
                    &decode.response,
                    decode.total_elapsed,
                );
                record_decode_rejection("async", outcome);
                // A final answer without candidates repaints the raw-pinyin placeholder.
                changed |= awaiting_before && !state.core.awaiting_host_candidates();
                if outcome.accepted()
                    && (decode.response.elapsed_us > 45_000
                        || decode.total_elapsed > std::time::Duration::from_millis(45))
                {
                    record_bridge_event(
                        "decode_completed_after_budget",
                        &format!(
                            "generation={} input_bytes={} engine_us={} total_us={}",
                            decode.request.composition_generation().0,
                            decode.request.raw_pinyin().len(),
                            decode.response.elapsed_us,
                            decode.total_elapsed.as_micros()
                        ),
                    );
                }
                if outcome.accepted() {
                    changed |= maybe_advance_reconvert_selection(
                        &mut state,
                        decode.request.composition_generation(),
                    );
                }
                let after_revision = state
                    .core
                    .candidate_snapshot()
                    .map(ime_types::CandidateSnapshot::revision);
                changed |= outcome.accepted() && before_revision != after_revision;
            }
        }
        for (context_epoch, generation) in completed.abandoned_decodes {
            if let Ok(mut state) = self.state.try_borrow_mut() {
                changed |= state.core.settle_host_candidates(context_epoch, generation);
            }
        }
        for (request, response) in completed.previews {
            if let Ok(mut state) = self.state.try_borrow_mut()
                && state.composition.is_some()
                && state.composition_engine_generation == Some(response.result.engine_generation_id)
                && state.core.raw() == request.raw_pinyin()
            {
                changed |= state.core.apply_context_preview(
                    request.context_id(),
                    request.context_epoch(),
                    request.composition_generation(),
                    context_preview_from_response(&response, request.raw_pinyin().len()),
                );
            }
        }
        if changed || decode_finished {
            self.sync_candidate_ui(owner.clone());
            if changed {
                let context = self
                    .state
                    .try_borrow()
                    .ok()
                    .and_then(|state| state.current_context.clone());
                if let Some(context) = context {
                    self.schedule_candidate_layout_refresh(owner.clone(), context);
                }
            }
        }
        if let Some(last_nw) = completed.next_words.into_iter().last() {
            self.apply_completed_next_word(owner.clone(), last_nw);
        }
        // Keys typed while the host was late go through now that it answered (docs/134).
        self.replay_queued_keys(owner);
        self.refresh_waiting_hint();
        self.retry_hosted_candidate_ui_if_emergency();
    }

    /// Applies the keys the core held back while the host had not answered (docs/134), now
    /// that it has. Each key reaches the document through the same edit-session path a live key
    /// takes, in the order typed. Keys behind a pick that again has to wait stay queued.
    fn replay_queued_keys(&self, owner: ComObject<TextService>) {
        if self.replaying_queued_keys.replace(true) {
            return;
        }
        let mut replayed_keys = 0_usize;
        let mut applied_actions = 0_usize;
        let mut failed = false;
        loop {
            let (actions, context, replayed) = {
                let Ok(mut state) = self.state.try_borrow_mut() else {
                    break;
                };
                if !state.active || state.deactivating || !state.core.has_queued_keys() {
                    break;
                }
                let before = state.core.queued_key_count();
                let actions = state.core.replay_queued_keys();
                let replayed = before.saturating_sub(state.core.queued_key_count());
                (actions, state.current_context.clone(), replayed)
            };
            if replayed == 0 && actions.is_empty() {
                break;
            }
            replayed_keys = replayed_keys.saturating_add(replayed);
            if actions.is_empty() {
                continue;
            }
            let Some(context) = context else {
                // Actions the document can never apply would break the operation sequence.
                self.mark_action_fault(FaultReason::EditSessionRejected);
                failed = true;
                break;
            };
            for action in actions {
                self.reset_candidate_ui_for_pending_generation(&action);
                if request_document_action(owner.clone(), context.clone(), action).is_err() {
                    self.mark_action_fault(FaultReason::EditSessionRejected);
                    failed = true;
                    break;
                }
                applied_actions = applied_actions.saturating_add(1);
            }
            if failed {
                break;
            }
        }
        self.replaying_queued_keys.set(false);
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        let remaining = state.core.queued_key_count();
        let waited_us = state
            .queued_keys_since
            .map_or(0, |since| since.elapsed().as_micros());
        // Keys still queued wait for the next answer; their wait starts now.
        state.queued_keys_since = (remaining > 0).then(Instant::now);
        drop(state);
        if replayed_keys > 0 {
            record_bridge_event(
                "queued_keys_replayed",
                &format!(
                    "keys={replayed_keys} actions={applied_actions} still_queued={remaining} waited_us={waited_us} failed={failed}"
                ),
            );
        }
    }

    /// Keys still queued after an edit (docs/134) are replayed from the message loop, outside the
    /// edit session, as soon as the owner thread drains results again.
    pub(crate) fn nudge_queued_replay(&self) {
        if let Ok(state) = self.state.try_borrow()
            && state.core.has_queued_keys()
            && let Some(bridge) = state.ipc_bridge.as_ref()
        {
            bridge.nudge();
        }
    }

    /// Says in the candidate window that the host's answer is late (docs/134): nothing at
    /// first, a muted "等候选…" after 300 ms, and how to go on without it after 2 s.
    fn refresh_waiting_hint(&self) {
        let (hint, lifecycle) = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            let current = (state.core.context_epoch(), state.core.generation());
            let waited = state
                .awaiting_since
                .filter(|(context_epoch, generation, _)| {
                    state.core.awaiting_host_candidates() && (*context_epoch, *generation) == current
                })
                .map(|(_, _, since)| since.elapsed());
            let Some(lifecycle) = state.candidate_ui.take() else {
                return;
            };
            (waiting_hint_for(waited), lifecycle)
        };
        lifecycle.set_waiting_hint(hint);
        if let Ok(mut state) = self.state.try_borrow_mut()
            && state.candidate_ui.is_none()
        {
            state.candidate_ui = Some(lifecycle);
            return;
        }
        let mut lifecycle = lifecycle;
        let _ = lifecycle.end();
    }

    fn retry_hosted_candidate_ui_if_emergency(&self) {
        let lifecycle = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            if !state
                .candidate_ui
                .as_ref()
                .is_some_and(CandidateUiLifecycle::needs_hosted_reconcile)
            {
                return;
            }
            let Some(lifecycle) = state.candidate_ui.take() else {
                return;
            };
            lifecycle
        };
        lifecycle.reconcile_hosted_presentation();
        if let Ok(mut state) = self.state.try_borrow_mut()
            && state.candidate_ui.is_none()
        {
            state.candidate_ui = Some(lifecycle);
            return;
        }
        let mut lifecycle = lifecycle;
        let _ = lifecycle.end();
    }

    pub(crate) fn probe_hosted_candidate_ui_reconnect(&self) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        if !state.active || state.deactivating {
            return;
        }
        if let Some(bridge) = state.ipc_bridge.as_mut() {
            let _ = bridge.probe_hosted_candidate_ui_reconnect();
        }
    }

    pub(crate) fn hosted_candidate_ui_unavailable_reason(
        &self,
        host_window: Option<HWND>,
    ) -> Option<&'static str> {
        if let Some(reason) = inproc_candidate_fallback_reason(host_window) {
            return Some(reason);
        }
        let Ok(state) = self.state.try_borrow() else {
            return Some("state_borrow_busy");
        };
        if !state.active || state.deactivating {
            return Some("inactive_or_deactivating");
        }
        if state.frontend_session_id == 0 {
            return Some("no_frontend_session");
        }
        let Some(bridge) = state.ipc_bridge.as_ref() else {
            return Some("no_ipc_bridge");
        };
        if !bridge.supports_hosted_candidate_ui() {
            return Some("bridge_no_hosted_ui_cap");
        }
        None
    }

    pub(crate) fn publish_hosted_candidate_ui_checked(
        &self,
        mut payload: CandidateUiUpdatePayload,
    ) -> std::result::Result<(), &'static str> {
        let Ok(state) = self.state.try_borrow() else {
            return Err("state_borrow_busy");
        };
        if !state.active || state.deactivating {
            return Err("inactive_or_deactivating");
        }
        if state.frontend_session_id == 0 {
            return Err("no_frontend_session");
        }
        let Some(bridge) = state.ipc_bridge.as_ref() else {
            return Err("no_ipc_bridge");
        };
        payload.frontend_session_id = state.frontend_session_id;
        payload.thread_id = state.thread_id;
        if payload.validate().is_err() {
            return Err("payload_invalid");
        }
        let sent = bridge.send_candidate_ui_update(payload);
        if sent {
            bridge.set_candidate_ui_action_watch(Some((state.frontend_session_id, state.thread_id)));
            Ok(())
        } else {
            Err("ipc_send_failed")
        }
    }

    pub(crate) fn hide_hosted_candidate_ui(
        &self,
        context_id: ContextId,
        context_epoch: ContextEpoch,
    ) {
        let Ok(state) = self.state.try_borrow() else {
            return;
        };
        if state.frontend_session_id == 0 {
            return;
        }
        let Some(bridge) = state.ipc_bridge.as_ref() else {
            return;
        };
        bridge.set_candidate_ui_action_watch(None);
        let payload = CandidateUiUpdatePayload {
            frontend_session_id: state.frontend_session_id,
            thread_id: state.thread_id,
            context_id: context_id.0,
            context_epoch: context_epoch.0,
            generation: 0,
            revision: 0,
            phase: CandidateUiPhase::Hide,
            host_hwnd: 0,
            anchor_rect: [0; 4],
            prediction_mode: false,
            highlight_selection: false,
            has_prev_page: false,
            has_next_page: false,
            selected_row: None,
            waiting_hint: CandidateUiWaitingHint::None,
            preedit: String::new(),
            rows: Vec::new(),
            rerank_preview: None,
        };
        let _ = bridge.send_candidate_ui_update(payload);
    }

    fn apply_hosted_candidate_ui_action(
        &self,
        owner: ComObject<TextService>,
        action: CandidateUiActionPayload,
    ) {
        if action.kind == CandidateUiActionKind::None {
            return;
        }
        let Ok(_) = ensure_owner_thread(self) else {
            return;
        };
        enum DispatchTarget {
            Prediction {
                context_id: u64,
                context_epoch: u64,
                revision: u64,
            },
            Composition {
                context_id: u64,
                context_epoch: u64,
                generation: u64,
                revision: u64,
            },
        }
        let target = {
            let Ok(state) = self.state.try_borrow() else {
                return;
            };
            if !state.active
                || state.deactivating
                || state.frontend_session_id != action.frontend_session_id
            {
                return;
            }
            if state.composition.is_none()
                && state.core.state() == ImeState::Idle
                && let Some(pred) = state.prediction.as_ref()
            {
                DispatchTarget::Prediction {
                    context_id: pred.snapshot.context_id().0,
                    context_epoch: pred.snapshot.context_epoch().0,
                    revision: pred.snapshot.revision(),
                }
            } else if let Some(snapshot) = state.core.candidate_snapshot()
                && !snapshot.carried_prefix()
            {
                DispatchTarget::Composition {
                    context_id: snapshot.context_id().0,
                    context_epoch: snapshot.context_epoch().0,
                    generation: snapshot.generation().0,
                    revision: snapshot.revision(),
                }
            } else {
                return;
            }
        };

        match target {
            DispatchTarget::Prediction {
                context_id,
                context_epoch,
                revision,
            } => {
                if context_id != action.context_id || context_epoch != action.context_epoch {
                    return;
                }
                match action.kind {
                    CandidateUiActionKind::None => {}
                    CandidateUiActionKind::Select => {
                        let _ = self.process_candidate_ui_command(
                            owner,
                            CandidateUiCommand::Select {
                                candidate_id: CandidateId(action.candidate_id),
                                revision,
                            },
                        );
                    }
                    CandidateUiActionKind::SelectAndFinalize => {
                        let _ = self.process_candidate_ui_command(
                            owner,
                            CandidateUiCommand::Finalize {
                                candidate_id: CandidateId(action.candidate_id),
                                revision,
                            },
                        );
                    }
                    CandidateUiActionKind::Abort => {
                        self.dismiss_prediction(true);
                    }
                    CandidateUiActionKind::PagePrev | CandidateUiActionKind::PageNext => {
                        let delta = if action.kind == CandidateUiActionKind::PagePrev {
                            -1
                        } else {
                            1
                        };
                        let moved = self.state.try_borrow_mut().is_ok_and(|mut state| {
                            if let Some(pred) = state.prediction.as_mut()
                                && pred.snapshot.move_page(delta)
                            {
                                pred.highlight_selection = true;
                                true
                            } else {
                                false
                            }
                        });
                        if moved {
                            self.update_prediction_ui();
                        }
                    }
                }
            }
            DispatchTarget::Composition {
                context_id,
                context_epoch,
                generation,
                revision,
            } => {
                if context_id != action.context_id
                    || context_epoch != action.context_epoch
                    || generation != action.generation
                {
                    return;
                }
                match action.kind {
                    CandidateUiActionKind::None => {}
                    CandidateUiActionKind::Select => {
                        let _ = self.process_candidate_ui_command(
                            owner,
                            CandidateUiCommand::Select {
                                candidate_id: CandidateId(action.candidate_id),
                                revision,
                            },
                        );
                    }
                    CandidateUiActionKind::SelectAndFinalize => {
                        if self
                            .process_candidate_ui_command(
                                owner.clone(),
                                CandidateUiCommand::Select {
                                    candidate_id: CandidateId(action.candidate_id),
                                    revision,
                                },
                            )
                            .is_err()
                        {
                            return;
                        }
                        let next_revision = self.state.try_borrow().ok().and_then(|state| {
                            let snapshot = state.core.candidate_snapshot()?;
                            if snapshot.context_id().0 == action.context_id
                                && snapshot.context_epoch().0 == action.context_epoch
                                && snapshot.generation().0 == action.generation
                                && !snapshot.carried_prefix()
                                && snapshot.selected_id().0 == action.candidate_id
                            {
                                Some(snapshot.revision())
                            } else {
                                None
                            }
                        });
                        if let Some(revision2) = next_revision {
                            let _ = self.process_candidate_ui_command(
                                owner,
                                CandidateUiCommand::Finalize {
                                    candidate_id: CandidateId(action.candidate_id),
                                    revision: revision2,
                                },
                            );
                        }
                    }
                    CandidateUiActionKind::Abort => {
                        let _ = self.process_candidate_ui_command(
                            owner,
                            CandidateUiCommand::Abort { revision },
                        );
                    }
                    CandidateUiActionKind::PagePrev | CandidateUiActionKind::PageNext => {
                        let (key, vk) = if action.kind == CandidateUiActionKind::PagePrev {
                            (Key::PageUp, 0x21)
                        } else {
                            (Key::PageDown, 0x22)
                        };
                        let consumed = self.state.try_borrow_mut().is_ok_and(|mut state| {
                            let event = KeyEvent {
                                key,
                                modifiers: Modifiers::default(),
                                identity: KeyIdentity {
                                    virtual_key: vk,
                                    scan_code: 0,
                                },
                            };
                            matches!(
                                state.core.handle_key_down(event),
                                KeyOutcome::Consumed { .. }
                            )
                        });
                        if consumed {
                            self.sync_candidate_ui(owner);
                        }
                    }
                }
            }
        }
    }

    fn apply_frontend_command(
        &self,
        owner: ComObject<TextService>,
        command: FrontendCommandPayload,
    ) {
        if command.kind == FrontendCommandKind::None
            || !self.state.try_borrow().is_ok_and(|state| {
                state.active
                    && !state.deactivating
                    && state.frontend_session_id == command.session_id
            })
        {
            return;
        }
        match command.kind {
            FrontendCommandKind::None => return,
            FrontendCommandKind::SetChinese | FrontendCommandKind::SetDirect => {
                let mode = if command.kind == FrontendCommandKind::SetChinese {
                    InputMode::Chinese
                } else {
                    InputMode::Direct
                };
                if mode == InputMode::Chinese {
                    self.open_keyboard("status_bar");
                }
                self.input_settings.set_mode(mode);
                let (outcome, context) = {
                    let mut state = self.state.borrow_mut();
                    (
                        state.core.set_input_mode(mode),
                        state.current_context.clone(),
                    )
                };
                match outcome {
                    KeyOutcome::Consumed {
                        action: Some(action),
                    } => {
                        if let Some(context) = context {
                            let _ = request_document_action(owner, context, action);
                        }
                    }
                    KeyOutcome::Consumed { action: None } => {
                        self.sync_candidate_ui(owner);
                    }
                    KeyOutcome::PassedThrough => {}
                }
            }
            FrontendCommandKind::TogglePunctuation => {
                let enabled = self.input_settings.toggle_full_width_punctuation();
                if let Ok(mut state) = self.state.try_borrow_mut() {
                    state.core.set_full_width_punctuation(enabled);
                }
            }
            FrontendCommandKind::ToggleShift => {
                self.input_settings.toggle_shift_toggle();
            }
            FrontendCommandKind::ToggleTraditional => {
                self.input_settings.toggle_traditional();
                self.refresh_output_script(owner);
            }
        }
        self.report_frontend_status(true);
    }

    /// Settles the document text an ordinary scope gave for this request against what the same
    /// composition read earlier (docs/139). `left_context` is `None` when its read failed.
    pub(crate) fn settle_document_surroundings(
        &self,
        composition_start: bool,
        left_context: Option<String>,
        right_context: String,
    ) -> (Option<String>, String) {
        let Ok(mut guard) = self.state.try_borrow_mut() else {
            self.commit_record_missed.set(true);
            return (left_context, right_context);
        };
        let state = &mut *guard;
        let right_text_read = composition_start && !right_context.is_empty();
        // Where the application gives no text at all, what this IME typed there itself stands
        // in (docs/140). Where it does give text, the two are only compared, and counted.
        let mut from_record = state.surroundings.from_record;
        let mut tally_line = None;
        let (left_context, right_context) = if composition_start {
            let tally = &mut state.surroundings_tally;
            tally.compositions += 1;
            match left_context.as_deref() {
                Some("") => tally.left_empty += 1,
                Some(_) => tally.left_text += 1,
                None => tally.left_unread += 1,
            }
            tally.right_text += u32::from(right_text_read);
            reach_commit_record(&self.commit_record_missed, state);
            let (left_context, right_context, note) = state
                .commit_record
                .surroundings_at_start(left_context, right_context);
            let tally = &mut state.surroundings_tally;
            tally.record_left += u32::from(note.record_gave_left);
            tally.record_right += u32::from(note.record_gave_right);
            tally.record_agreed += u32::from(note.agreement == Agreement::Agreed);
            tally.record_contradicted += u32::from(note.agreement == Agreement::Contradicted);
            tally.record_dropped += state.commit_record.take_dropped();
            tally_line = tally.take_line(true);
            from_record = note.record_gave_left || note.record_gave_right;
            (left_context, right_context)
        } else {
            (left_context, right_context)
        };
        let (left_context, right_context, stood_in) = settle_surroundings(
            &mut state.surroundings,
            composition_start,
            left_context,
            right_context,
        );
        state.surroundings.from_record = from_record;
        // Counts only, and once per activation each: enough to tell from the log whether an
        // application gives the text right of the caret, and whether it stops answering while a
        // composition is open.
        let noted = &mut state.surroundings_noted;
        let note_right_text =
            right_text_read && !std::mem::replace(&mut noted.right_text_read, true);
        let note_remembered =
            stood_in && !from_record && !std::mem::replace(&mut noted.remembered_text_used, true);
        drop(guard);
        if let Some(line) = tally_line {
            record_bridge_event("document_text_tally", &line);
        }
        if note_right_text {
            record_bridge_event(
                "document_right_text_read",
                &format!("chars={}", right_context.chars().count()),
            );
        }
        if note_remembered {
            record_bridge_event(
                "document_text_remembered",
                &format!(
                    "left_chars={} right_chars={}",
                    left_context
                        .as_deref()
                        .map_or(0, |text| text.chars().count()),
                    right_context.chars().count()
                ),
            );
        }
        (left_context, right_context)
    }

    /// Drops the remembered document text; a scope that is not known to be ordinary keeps none,
    /// and nothing typed into it is kept either.
    pub(crate) fn forget_document_surroundings(&self, composition_start: bool) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.surroundings = DocumentSurroundings::default();
            state.commit_record.reset();
            state.idle_left_ascii_tail.clear();
            state.last_commit_snapshot = None;
            state.reconvert_rejected_target = None;
            let tally = &mut state.surroundings_tally;
            tally.compositions += u32::from(composition_start);
            tally.scope_withheld += u32::from(composition_start);
        } else {
            self.commit_record_missed.set(true);
        }
    }

    pub(crate) fn clear_idle_left_ascii_tail(&self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.idle_left_ascii_tail.clear();
        }
    }

    pub(crate) fn set_context_sensitive(&self, sensitive: bool) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.context_sensitive = sensitive;
            if sensitive {
                state.idle_left_ascii_tail.clear();
                state.last_commit_snapshot = None;
                state.reconvert_rejected_target = None;
                state.prediction_chain = None;
            }
        }
        if sensitive {
            self.dismiss_prediction(true);
        }
    }

    pub(crate) fn update_context_sensitivity(&self, context: &ITfContext, sensitive: bool) {
        let matches_current = self
            .state
            .try_borrow()
            .ok()
            .and_then(|state| state.current_context.as_ref().map(|cur| cur == context))
            .unwrap_or(false);
        if matches_current {
            self.set_context_sensitive(sensitive);
        }
    }

    /// Runs `tell` on the commit record once it has been shown the pointer and the clock; the
    /// flag says whether the IME is at rest (docs/140).
    fn tell_commit_record(&self, tell: impl FnOnce(&mut CommitRecord, bool)) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            self.commit_record_missed.set(true);
            return;
        };
        let at_rest = reach_commit_record(&self.commit_record_missed, &mut state);
        tell(&mut state.commit_record, at_rest);
    }

    /// A key this IME did not take. The commit record follows the few it can, and drops what
    /// it holds for any other.
    fn note_passed_key(&self, lparam: LPARAM, event: ime_types::KeyEvent, from_test: bool) {
        let key = PassedKey::classify(
            event.identity.virtual_key,
            event.modifiers.shift,
            event.modifiers.has_system_modifier(),
        );
        let key = match key {
            PassedKey::Types(character) if !layout_types(event.identity.virtual_key, character) => {
                PassedKey::Unfollowed
            }
            key => key,
        };
        // Enter and Backspace that reach the application move the quote pairing (docs/157).
        if key != PassedKey::Modifier
            && let Ok(mut state) = self.state.try_borrow_mut()
        {
            state.core.key_passed_through(event.key);
            if !from_test && state.core.state() == ImeState::Idle {
                state.last_commit_snapshot = None;
                if state.context_sensitive {
                    state.idle_left_ascii_tail.clear();
                } else if let Some(ch) = idle_passed_ascii_char(event) {
                    push_idle_ascii_tail_str(&mut state.idle_left_ascii_tail, &ch.to_string());
                } else if matches!(key, PassedKey::Backspace) {
                    state.idle_left_ascii_tail.pop();
                } else {
                    state.idle_left_ascii_tail.clear();
                }
            }
        }
        let stamp = KeyStamp {
            virtual_key: event.identity.virtual_key,
            lparam: lparam.0,
            // SAFETY: this Win32 function has no preconditions.
            message_time: unsafe { GetMessageTime() },
            from_test,
        };
        self.tell_commit_record(|record, at_rest| record.passed_key(key, stamp, at_rest));
    }

    /// Any key going down, taken or not: the commit record tells a modifier tapped on its own
    /// from one held for another key.
    fn note_key_down(&self, virtual_key: u16) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.commit_record.key_down(virtual_key);
        } else {
            self.commit_record_missed.set(true);
        }
    }

    fn note_key_released(&self, virtual_key: u16) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.commit_record.key_released(virtual_key);
        } else {
            self.commit_record_missed.set(true);
        }
    }

    /// An action is on its way to the document; `settle_action` says how it ended.
    pub(crate) fn note_action_requested(&self, action: &DocumentAction) -> ActionId {
        let id = action_id(action);
        self.tell_commit_record(|record, _| record.action_requested(id));
        id
    }

    pub(crate) fn settle_action(&self, id: ActionId, landed: Landed<'_>) {
        self.tell_commit_record(|record, _| record.action_settled(id, landed));
    }

    pub(crate) fn request_current_enhancements(
        &self,
        left_context: Option<String>,
        document_right_context: &str,
        sensitive_base_only: bool,
    ) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        if !state.active || state.deactivating {
            return;
        }
        let asked_at = Instant::now();
        let current = (state.core.context_epoch(), state.core.generation());
        // Keys queued behind a pending pick (docs/134) only repaint the composition. The Decode
        // for this generation is already on its way; asking again would replace it and lose
        // the answer the queue is waiting for.
        if state.core.has_queued_keys()
            && state
                .ipc_bridge
                .as_ref()
                .is_some_and(|bridge| bridge.decode_in_flight_for(current.0, current.1))
        {
            return;
        }
        let left_context = left_context.map(|text| crate::output_script::model_context(&text));
        let decode_left_context = left_context.as_deref().unwrap_or_default();
        let document_right_context = crate::output_script::model_context(document_right_context);
        let foreground_decode = state.core.context_id().and_then(|context_id| {
            EngineDecodeRequest::product_foreground(
                context_id,
                state.core.context_epoch(),
                state.core.generation(),
                state.core.raw(),
                bounded_tail_chars(
                    decode_left_context,
                    ime_ipc_protocol::MAX_DECODE_CONTEXT_CHARS,
                ),
                bounded_tail_chars(
                    state.core.converted_prefix(),
                    ime_ipc_protocol::MAX_DECODE_PREFIX_CHARS,
                ),
                state.composition_engine_generation,
            )
            .and_then(|request| {
                request.with_right_context(decode_right_context(state.core.trailing_ascii()))
            })
            .and_then(|request| match left_context.as_deref() {
                Some(document_context) => request.with_document_context(document_context),
                None => Ok(request.without_document_context()),
            })
            .map(|request| request.with_document_right_context(&document_right_context))
            .map(|request| {
                if sensitive_base_only {
                    request.sensitive_base_only()
                } else {
                    request
                }
            })
            .ok()
        });
        let fallback_decode = state.core.context_id().and_then(|context_id| {
            EngineDecodeRequest::product_default(
                context_id,
                state.core.context_epoch(),
                state.core.generation(),
                state.core.raw(),
                bounded_tail_chars(
                    decode_left_context,
                    ime_ipc_protocol::MAX_DECODE_CONTEXT_CHARS,
                ),
                bounded_tail_chars(
                    state.core.converted_prefix(),
                    ime_ipc_protocol::MAX_DECODE_PREFIX_CHARS,
                ),
                state.composition_engine_generation,
            )
            .and_then(|request| {
                request.with_right_context(decode_right_context(state.core.trailing_ascii()))
            })
            .and_then(|request| match left_context.as_deref() {
                Some(document_context) => request.with_document_context(document_context),
                None => Ok(request.without_document_context()),
            })
            .map(|request| request.with_document_right_context(&document_right_context))
            .map(|request| {
                if sensitive_base_only {
                    request.sensitive_base_only()
                } else {
                    request
                }
            })
            .ok()
        });
        let mut foreground_applied = false;
        let mut foreground_final = false;
        if let Some(request) = foreground_decode.as_ref()
            && let Some(ipc_bridge) = state.ipc_bridge.as_mut()
        {
            match ipc_bridge.decode_foreground(request) {
                Ok(decoded) => {
                    // The bridge sends this generation as an interactive completion. A reply in
                    // hand is the newest result for the current input even when the 16 ms wait
                    // overran by timer granularity; rejecting it painted the pending frame until
                    // the same reply arrived again asynchronously (docs/104).
                    let sent = request.clone().for_interactive_completion();
                    let ActivationState {
                        core,
                        composition_engine_generation,
                        ..
                    } = &mut *state;
                    let outcome = apply_engine_decode_response_detailed(
                        core,
                        composition_engine_generation,
                        &sent,
                        &decoded.response,
                        decoded.total_elapsed,
                    );
                    record_decode_rejection("foreground", outcome);
                    foreground_applied = outcome.accepted();
                    foreground_final = outcome.is_final_rejection();
                    if foreground_applied {
                        let _ = maybe_advance_reconvert_selection(
                            &mut state,
                            sent.composition_generation(),
                        );
                    }
                }
                Err(
                    crate::ipc_worker::WorkerFailure::DeadlineExpired
                    | crate::ipc_worker::WorkerFailure::Backoff,
                ) => {}
                Err(failure) => record_bridge_event(
                    "decode_transport_rejected",
                    &format!("path=foreground reason={failure:?}"),
                ),
            }
        }
        state.next_rank_request_id = state.next_rank_request_id.saturating_add(1).max(1);
        let request_id = state.next_rank_request_id;
        let rank_request = (AUTOMATIC_PRIMARY_RERANK && !sensitive_base_only)
            .then_some(left_context)
            .flatten()
            .and_then(|left_context| {
                state
                    .core
                    .rank_request(
                        request_id,
                        bounded_tail_chars(&left_context, MAX_RANK_CONTEXT_CHARS),
                        MAX_RANK_DEADLINE_MS,
                    )
                    .ok()
            });
        if let Some(ipc_bridge) = state.ipc_bridge.as_mut() {
            // Preserve the 16 ms synchronous path for ordinary typing. If that bounded path is
            // cold or temporarily contended, retry the same generation asynchronously under the
            // protocol's 45 ms limit so a complete input cannot remain as raw pinyin until the
            // user presses Backspace.
            if foreground_applied || foreground_final {
                // The foreground result already started its independent model preview.
                // Only discard the obsolete fallback decode, not that current preview.
                // A final answer without candidates needs no second attempt either.
                ipc_bridge.finish_foreground_decode();
            } else if let Some(request) = fallback_decode {
                ipc_bridge.request_decode(request);
            } else {
                ipc_bridge.cancel_decode();
            }
            if let Some(request) = rank_request {
                ipc_bridge.request_rank(request);
            } else {
                ipc_bridge.cancel_rank();
            }
        }
        // With no reply on its way, the raw-pinyin placeholder is the settled list: Space then
        // commits the letters instead of waiting for a host that was never asked.
        if !state
            .ipc_bridge
            .as_ref()
            .is_some_and(IpcBridge::decode_in_flight)
        {
            let (context_epoch, generation) = (state.core.context_epoch(), state.core.generation());
            state.core.settle_host_candidates(context_epoch, generation);
        }
        // The waiting hint counts from the first request for this generation (docs/134).
        if state.core.awaiting_host_candidates()
            && state
                .awaiting_since
                .is_none_or(|(context_epoch, generation, _)| (context_epoch, generation) != current)
        {
            state.awaiting_since = Some((current.0, current.1, asked_at));
        }
    }

    pub(crate) fn note_composition_started(&self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.composition_started_at = Some(Instant::now());
        }
    }

    pub(crate) fn note_composition_ended(&self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.composition_started_at = None;
        }
    }

    /// Adds committed output to the session's typing counters (counts only, docs/120) and reports
    /// them at once, so the toolbar readout follows the commit instead of the next heartbeat.
    pub(crate) fn record_typed_output(&self, units: u32) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        let composing = state.composition_started_at.take().map_or(0, |started| {
            u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX)
        });
        state.typing.units = state.typing.units.wrapping_add(units);
        state.typing.composing_ms = state.typing.composing_ms.wrapping_add(composing);
        drop(state);
        self.report_frontend_status(true);
    }

    pub(crate) fn record_candidate_selection(
        &self,
        context_id: ContextId,
        generation: ime_types::Generation,
        candidate_id: CandidateId,
    ) {
        if let Ok(mut state) = self.state.try_borrow_mut()
            && let Some(ipc_bridge) = state.ipc_bridge.as_mut()
        {
            ipc_bridge.record_candidate_selection(context_id, generation, candidate_id);
        }
    }

    pub(crate) fn cancel_current_enhancements(&self) {
        if let Ok(mut state) = self.state.try_borrow_mut()
            && let Some(ipc_bridge) = state.ipc_bridge.as_mut()
        {
            ipc_bridge.cancel_rank();
            ipc_bridge.cancel_decode();
        }
    }

    fn process_ipc_result_ready(&self, owner: ComObject<TextService>) -> Result<()> {
        if self.is_fatal_inert() {
            return Ok(());
        }
        ensure_owner_thread(self)?;
        let active = self
            .state
            .try_borrow()
            .is_ok_and(|state| state.active && !state.deactivating);
        if active {
            self.drain_ipc_results(owner);
            self.report_frontend_status(false);
        }
        Ok(())
    }

    pub(crate) fn sync_candidate_ui(&self, owner: ComObject<TextService>) {
        let (
            snapshot,
            context_id,
            context_epoch,
            preedit,
            input_bytes,
            display_prefix,
            converted_prefix,
            trailing_ascii,
            thread_mgr,
            context,
            existing,
            retain_pending_session,
            awaiting_host,
        ) = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            // Until the host answers for the current pinyin, keep the last painted rows frozen
            // rather than repainting them as the raw-pinyin placeholder (docs/117).
            let awaiting_host = state.core.awaiting_host_candidates();
            let retain_pending_session =
                retain_candidate_ui_for_base_composition(state.core.state()) || awaiting_host;
            let raw = state.core.raw().to_owned();
            let display_prefix = state
                .core
                .mixed_ascii_prefix()
                .unwrap_or_default()
                .to_owned();
            let trailing_ascii = state.core.trailing_ascii().to_owned();
            // Keys queued behind a pending pick show after the pinyin (docs/134).
            let queued = state.core.queued_display();
            let preedit = format!("{display_prefix}{raw}{trailing_ascii}{queued}");
            (
                state.core.candidate_snapshot().cloned(),
                state.core.context_id(),
                state.core.context_epoch(),
                preedit,
                raw.len(),
                display_prefix,
                state.core.converted_prefix().to_owned(),
                trailing_ascii,
                state.thread_mgr.clone(),
                state.current_context.clone(),
                state.candidate_ui.take(),
                retain_pending_session,
                awaiting_host,
            )
        };

        let preedit = crate::output_script::display(&preedit, self.input_settings.traditional());
        if let Some(carried) = snapshot
            .as_ref()
            .filter(|snapshot| snapshot.carried_prefix())
        {
            let coverage = candidate_snapshot_coverage(carried, input_bytes);
            record_bridge_event(
                "candidate_ui_carried_prefix_hidden",
                &format!(
                    "generation={} revision={} input_bytes={} candidates={} maximum_consumed_input_bytes={}",
                    carried.generation().0,
                    carried.revision(),
                    input_bytes,
                    carried.entries().len(),
                    coverage.maximum_consumed_input_bytes,
                ),
            );
        }
        let snapshot = snapshot.filter(|snapshot| !awaiting_host && !snapshot.carried_prefix());
        let Some(snapshot) = snapshot else {
            let mut existing = existing;
            if retain_pending_session {
                if let Some(lifecycle) = existing.take()
                    && let Some(pending_context_id) = context_id
                    && self.pending_candidate_ui_is_current(pending_context_id, context_epoch)
                {
                    // The previous snapshot was produced for an older raw-pinyin generation.
                    // Keep the UIElement identity, logical rows and visible HWND stable, while
                    // marking them carried-prefix so neither host-owned behavior callbacks nor
                    // TIP pointer handling can select stale content before the replacement arrives.
                    if lifecycle.reset_pending(preedit.clone()).is_ok()
                        && self.pending_candidate_ui_is_current(pending_context_id, context_epoch)
                        && let Ok(mut state) = self.state.try_borrow_mut()
                        && state.candidate_ui.is_none()
                    {
                        state.candidate_ui = Some(lifecycle);
                        return;
                    }
                }
                let (Some(thread_mgr), Some(context), Some(context_id)) =
                    (thread_mgr, context, context_id)
                else {
                    return;
                };
                // SAFETY: this is the currently bound TSF context on its owning thread.
                let Ok(document_mgr) = (unsafe { context.GetDocumentMgr() }) else {
                    return;
                };
                let host_window = candidate_host_window(&context);
                let Ok(mut lifecycle) = CandidateUiLifecycle::begin_pending(
                    &thread_mgr,
                    document_mgr,
                    context_id,
                    context_epoch,
                    preedit,
                    owner,
                    host_window,
                ) else {
                    return;
                };
                if self.pending_candidate_ui_is_current(context_id, context_epoch)
                    && let Ok(mut state) = self.state.try_borrow_mut()
                    && state.candidate_ui.is_none()
                {
                    state.candidate_ui = Some(lifecycle);
                    return;
                }
                let _ = lifecycle.end();
                return;
            }
            if let Some(mut lifecycle) = existing {
                let _ = lifecycle.end();
            }
            return;
        };

        let coverage = candidate_snapshot_coverage(&snapshot, input_bytes);
        if coverage.full_candidates == 0 && coverage.partial_candidates > 0 {
            record_bridge_event(
                "candidate_ui_partial_only",
                &format!(
                    "generation={} revision={} input_bytes={} candidates={} partial_candidates={} maximum_consumed_input_bytes={}",
                    snapshot.generation().0,
                    snapshot.revision(),
                    input_bytes,
                    snapshot.entries().len(),
                    coverage.partial_candidates,
                    coverage.maximum_consumed_input_bytes,
                ),
            );
        }

        let display_snapshot = candidate_snapshot_for_output(
            &snapshot,
            &converted_prefix,
            !display_prefix.is_empty(),
            CandidateSuffix {
                text: &trailing_ascii,
                whole_input_bytes: input_bytes,
            },
            self.input_settings.traditional(),
        )
        .unwrap_or_else(|| snapshot.clone());

        if let Some(mut lifecycle) = existing {
            if lifecycle.matches(&display_snapshot) {
                if lifecycle
                    .update_with_preedit(display_snapshot.clone(), preedit.clone(), input_bytes)
                    .is_ok()
                    && self.candidate_snapshot_is_current(&snapshot)
                    && let Ok(mut state) = self.state.try_borrow_mut()
                    && state.candidate_ui.is_none()
                {
                    state.candidate_ui = Some(lifecycle);
                    return;
                }
                let _ = lifecycle.end();
                return;
            }
            let _ = lifecycle.end();
        }

        let (Some(thread_mgr), Some(context)) = (thread_mgr, context) else {
            return;
        };
        // SAFETY: this context is the currently bound TSF context on its owning thread.
        let Ok(document_mgr) = (unsafe { context.GetDocumentMgr() }) else {
            return;
        };
        let host_window = candidate_host_window(&context);
        let Ok(mut lifecycle) = CandidateUiLifecycle::begin(
            &thread_mgr,
            document_mgr,
            display_snapshot,
            preedit,
            input_bytes,
            owner,
            host_window,
        ) else {
            return;
        };
        // The lifecycle creates a non-activating HWND only when the host leaves `show` true.
        // A UI-less host takeover keeps only the logical UIElement.
        let _host_allows_service_draw = lifecycle.service_draws();
        if self.candidate_snapshot_is_current(&snapshot)
            && let Ok(mut state) = self.state.try_borrow_mut()
            && state.candidate_ui.is_none()
        {
            state.candidate_ui = Some(lifecycle);
            return;
        }
        let _ = lifecycle.end();
    }

    /// Clears a painted candidate generation before its replacement document edit is queued.
    ///
    /// TSF applies Start/Update through an asynchronous edit session. During that gap the core
    /// already owns the new raw-pinyin generation, while the popup still paints the prior rows.
    /// A carried-prefix snapshot is deliberately non-selectable; reset the logical UIElement and
    /// freeze pointer interaction without destroying the HWND, then update it in place.
    fn reset_candidate_ui_for_pending_generation(&self, action: &DocumentAction) {
        let (lifecycle, preedit) = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            if state.core.context_id() != Some(action.context_id)
                || state.core.context_epoch() != action.context_epoch
                || state.core.generation() != action.generation
                || !candidate_ui_needs_pending_reset(
                    &action.kind,
                    state.core.candidate_snapshot(),
                    state.core.awaiting_host_candidates(),
                )
            {
                return;
            }
            let preedit = format!(
                "{}{}{}{}",
                state.core.converted_prefix(),
                state.core.raw(),
                state.core.trailing_ascii(),
                state.core.queued_display()
            );
            (state.candidate_ui.take(), preedit)
        };
        let Some(mut lifecycle) = lifecycle else {
            return;
        };
        let preedit = crate::output_script::display(&preedit, self.input_settings.traditional());
        if lifecycle.reset_pending(preedit).is_err() {
            let _ = lifecycle.end();
            return;
        }
        if let Ok(mut state) = self.state.try_borrow_mut()
            && state.core.context_id() == Some(action.context_id)
            && state.core.context_epoch() == action.context_epoch
            && state.core.generation() == action.generation
            && state.candidate_ui.is_none()
        {
            state.candidate_ui = Some(lifecycle);
            return;
        }
        let _ = lifecycle.end();
    }

    fn candidate_snapshot_is_current(&self, expected: &ime_types::CandidateSnapshot) -> bool {
        self.state.try_borrow().is_ok_and(|state| {
            state.core.candidate_snapshot().is_some_and(|current| {
                current.context_id() == expected.context_id()
                    && current.context_epoch() == expected.context_epoch()
                    && current.generation() == expected.generation()
                    && current.revision() == expected.revision()
            })
        })
    }

    fn pending_candidate_ui_is_current(
        &self,
        expected_context_id: ContextId,
        expected_context_epoch: ime_types::ContextEpoch,
    ) -> bool {
        self.state.try_borrow().is_ok_and(|state| {
            state.core.context_id() == Some(expected_context_id)
                && state.core.context_epoch() == expected_context_epoch
                && candidate_ui_should_remain_attached(
                    state.core.state(),
                    state.core.candidate_snapshot().is_some(),
                )
        })
    }

    pub(crate) fn process_candidate_ui_command(
        &self,
        owner: ComObject<TextService>,
        command: CandidateUiCommand,
    ) -> Result<()> {
        if self.is_fatal_inert() {
            return Err(Error::from_hresult(E_UNEXPECTED));
        }
        ensure_owner_thread(self)?;
        if self.state.try_borrow().is_ok_and(|state| {
            state.prediction.is_some()
                && state.composition.is_none()
                && state.core.state() == ImeState::Idle
        }) {
            let context = self
                .state
                .try_borrow()
                .ok()
                .and_then(|state| state.current_context.clone())
                .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
            match command {
                CandidateUiCommand::Finalize { candidate_id, .. } => {
                    let _ = self.commit_prediction_by_id(owner, context, candidate_id)?;
                    return Ok(());
                }
                CandidateUiCommand::Select { candidate_id, .. } => {
                    if let Ok(mut state) = self.state.try_borrow_mut()
                        && let Some(pred) = state.prediction.as_mut()
                        && let Some(idx) = pred
                            .snapshot
                            .entries()
                            .iter()
                            .position(|e| e.id() == candidate_id)
                    {
                        pred.snapshot.select_index(idx);
                        pred.highlight_selection = true;
                    }
                    self.update_prediction_ui();
                    return Ok(());
                }
                CandidateUiCommand::Abort { .. } | CandidateUiCommand::FinalizeExact { .. } => {
                    self.dismiss_prediction(true);
                    return Ok(());
                }
            }
        }
        let (context, outcome) = {
            let mut state = self
                .state
                .try_borrow_mut()
                .map_err(|_| Error::from_hresult(E_UNEXPECTED))?;
            if !state.active || state.deactivating {
                return Err(Error::from_hresult(E_UNEXPECTED));
            }
            let context = state
                .current_context
                .clone()
                .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
            let outcome = match command {
                CandidateUiCommand::Select {
                    candidate_id,
                    revision,
                } => {
                    if !state.core.select_candidate(candidate_id, revision) {
                        return Err(Error::from_hresult(E_UNEXPECTED));
                    }
                    None
                }
                CandidateUiCommand::Finalize {
                    candidate_id,
                    revision,
                } => Some(
                    state
                        .core
                        .finalize_candidate(candidate_id, revision)
                        .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?,
                ),
                CandidateUiCommand::Abort { revision } => Some(
                    state
                        .core
                        .abort_candidates(revision)
                        .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?,
                ),
                CandidateUiCommand::FinalizeExact { revision } => Some(
                    state
                        .core
                        .finalize_exact_composition(revision)
                        .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?,
                ),
            };
            (context, outcome)
        };

        match outcome {
            Some(KeyOutcome::Consumed {
                action: Some(action),
            }) => {
                self.reset_candidate_ui_for_pending_generation(&action);
                // The edit session publishes the replacement snapshot after the composition range
                // has accepted this action. The reset above only removes the prior generation.
                if let Err(error) = request_document_action(owner, context, action) {
                    self.mark_action_fault(FaultReason::EditSessionRejected);
                    return Err(error);
                }
            }
            Some(KeyOutcome::Consumed { action: None }) | None => {
                self.sync_candidate_ui(owner);
            }
            Some(KeyOutcome::PassedThrough) => {}
        }
        Ok(())
    }

    pub(crate) fn process_integrated_key_down(
        &self,
        owner: ComObject<TextService>,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        if self.is_fatal_inert() {
            return Ok(BOOL(0));
        }
        ensure_owner_thread(self)?;
        self.drain_ipc_results(owner.clone());
        if self.keyboard_is_off() {
            let event = self.decode_key_event(wparam, lparam);
            self.note_key_down(event.identity.virtual_key);
            self.note_passed_key(lparam, event, false);
            return Ok(BOOL(0));
        }
        let event = self.decode_key_down(wparam, lparam, false);
        self.note_key_down(event.identity.virtual_key);
        if self.state.try_borrow().is_ok_and(|state| {
            state.prediction.is_some()
                && state.composition.is_none()
                && state.core.state() == ImeState::Idle
        }) {
            self.dismiss_prediction(true);
        }
        let (context, outcome) = {
            let mut state = self.state.borrow_mut();
            if !state.active || state.deactivating {
                return Ok(BOOL(0));
            }
            let context = state
                .current_context
                .clone()
                .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
            let outcome = state.core.handle_key_down(event);
            (context, outcome)
        };
        match outcome {
            KeyOutcome::PassedThrough => {
                self.note_passed_key(lparam, event, false);
                Ok(BOOL(0))
            }
            KeyOutcome::Consumed { action: None } => {
                self.sync_candidate_ui(owner);
                Ok(BOOL(1))
            }
            KeyOutcome::Consumed {
                action: Some(action),
            } => {
                self.reset_candidate_ui_for_pending_generation(&action);
                request_document_action(owner, context, action)?;
                Ok(BOOL(1))
            }
        }
    }

    fn set_candidate_window_position(&self, anchor: RECT, host_window: Option<HWND>) {
        let non_empty = anchor.left != anchor.right || anchor.top != anchor.bottom;
        let lifecycle = self.state.try_borrow_mut().ok().and_then(|mut state| {
            if non_empty {
                state.last_valid_anchor = Some((anchor, host_window, Instant::now()));
            }
            state.candidate_ui.take()
        });
        let Some(lifecycle) = lifecycle else {
            return;
        };
        lifecycle.position(anchor, host_window);
        if let Ok(mut state) = self.state.try_borrow_mut()
            && state.candidate_ui.is_none()
            && (state.prediction.is_some()
                || candidate_ui_should_remain_attached(
                    state.core.state(),
                    state.core.candidate_snapshot().is_some(),
                ))
        {
            state.candidate_ui = Some(lifecycle);
        }
    }

    fn hide_candidate_window(&self) {
        self.set_candidate_window_position(RECT::default(), None);
    }

    fn begin_candidate_layout_refresh(&self, context: &ITfContext) -> Option<u64> {
        let mut state = self.state.try_borrow_mut().ok()?;
        if !state.active
            || state.deactivating
            || state.layout_refresh.is_pending()
            || (state.composition.is_none() && state.prediction.is_none())
            || state.candidate_ui.is_none()
            || !state
                .current_context
                .as_ref()
                .is_some_and(|current| current == context)
        {
            return None;
        }
        state.layout_refresh.begin()
    }

    pub(crate) fn abandon_candidate_layout_refresh(&self, token: u64) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            let _ = state.layout_refresh.finish(token);
        }
    }

    fn schedule_candidate_layout_refresh(
        &self,
        owner: ComObject<TextService>,
        context: ITfContext,
    ) {
        let Some(token) = self.begin_candidate_layout_refresh(&context) else {
            return;
        };
        if request_candidate_layout_refresh(owner, context, token).is_err() {
            self.abandon_candidate_layout_refresh(token);
            // A host can transiently reject a read-only layout edit session while it is
            // applying the same keystroke. Keep the last valid popup position: the
            // composition/candidate lifecycle remains authoritative for closing it.
        }
    }

    pub(crate) fn complete_candidate_layout_refresh(
        &self,
        context: &ITfContext,
        token: u64,
        edit_cookie: u32,
    ) {
        let current = self.state.try_borrow_mut().is_ok_and(|mut state| {
            if !state.layout_refresh.finish(token) {
                return false;
            }
            state.active
                && !state.deactivating
                && state
                    .current_context
                    .as_ref()
                    .is_some_and(|bound| bound == context)
        });
        if current {
            self.refresh_candidate_window(context, edit_cookie);
        }
    }

    pub(crate) fn refresh_candidate_window(&self, context: &ITfContext, edit_cookie: u32) {
        let Some((is_current, composition, has_prediction)) = self.state.try_borrow().ok().map(|state| {
            (
                state
                    .current_context
                    .as_ref()
                    .is_some_and(|current| current == context),
                state.composition.clone(),
                state.prediction.is_some(),
            )
        }) else {
            return;
        };
        if !is_current {
            return;
        }
        let mut host_window = None;
        let anchor = if let Some(composition) = composition {
            // SAFETY: composition belongs to this service and the edit cookie is live for the
            // same context while this method is called from DoEditSession.
            let range = unsafe { composition.GetRange() }.ok();
            range.and_then(|range| {
                // SAFETY: context is the active edit-session context.
                let view = unsafe { context.GetActiveView() }.ok()?;
                // SAFETY: the active view owns the returned HWND when it exposes one.
                host_window = unsafe { view.GetWnd() }
                    .ok()
                    .filter(|window| !window.is_invalid());
                let mut rect = RECT::default();
                let mut clipped = BOOL(0);
                // SAFETY: range/view belong to this context and both output pointers are writable.
                unsafe { view.GetTextExt(edit_cookie, &range, &mut rect, &mut clipped) }.ok()?;
                (rect.left != rect.right || rect.top != rect.bottom).then_some(rect)
            })
        } else if has_prediction {
            let mut selections = [TF_SELECTION::default()];
            let mut fetched = 0_u32;
            // SAFETY: edit_cookie is live for this read edit session and selections has 1 slot.
            let got = unsafe {
                context.GetSelection(
                    edit_cookie,
                    TF_DEFAULT_SELECTION,
                    &mut selections,
                    &mut fetched,
                )
            };
            let range = if got.is_ok() && fetched > 0 {
                // SAFETY: Take ownership of the COM range from the ManuallyDrop ABI slot so it is
                // released exactly once when dropped.
                unsafe { ManuallyDrop::take(&mut selections[0].range) }
            } else {
                None
            };
            range.and_then(|range| {
                let view = unsafe { context.GetActiveView() }.ok()?;
                host_window = unsafe { view.GetWnd() }
                    .ok()
                    .filter(|window| !window.is_invalid());
                let mut rect = RECT::default();
                let mut clipped = BOOL(0);
                unsafe { view.GetTextExt(edit_cookie, &range, &mut rect, &mut clipped) }.ok()?;
                (rect.left != rect.right || rect.top != rect.bottom).then_some(rect)
            })
        } else {
            None
        };
        // GetTextExt can transiently return no usable rectangle while a host is
        // applying the same edit. Keep the last valid popup position instead of
        // hiding and re-showing it on the next layout callback.
        if let Some(anchor) = anchor {
            self.set_candidate_window_position(anchor, host_window);
        }
    }

    fn boundary<T>(&self, call: impl FnOnce() -> Result<T>) -> Result<T> {
        match catch_unwind(AssertUnwindSafe(call)) {
            Ok(result) => result,
            Err(_) => {
                self.mark_fatal_inert(FaultReason::PanicCaught);
                Err(Error::from_hresult(E_FAIL))
            }
        }
    }

    fn key_boundary(&self, call: impl FnOnce() -> Result<BOOL>) -> Result<BOOL> {
        match catch_unwind(AssertUnwindSafe(call)) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) => {
                self.mark_action_fault(FaultReason::EditSessionRejected);
                Ok(BOOL(0))
            }
            Err(_) => {
                self.mark_fatal_inert(FaultReason::PanicCaught);
                Ok(BOOL(0))
            }
        }
    }

    fn test_key_boundary(&self, call: impl FnOnce() -> Result<BOOL>) -> Result<BOOL> {
        match catch_unwind(AssertUnwindSafe(call)) {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(_)) => Ok(BOOL(0)),
            Err(_) => {
                self.mark_fatal_inert(FaultReason::PanicCaught);
                Ok(BOOL(0))
            }
        }
    }

    fn activate_inner(
        &self,
        owner: &TextService_Impl,
        thread_mgr: ITfThreadMgr,
        tid: u32,
        flags: u32,
    ) -> Result<()> {
        attach_diagnostics();
        self.deactivate_inner()?;
        self.fatal_inert.set(false);

        // Display attributes are optional for host rendering; composition remains functional
        // if the system category manager is unavailable.
        let display_attribute_atom = create_display_attribute_atom().ok();

        let key_mgr: ITfKeystrokeMgr = thread_mgr.cast()?;
        let key_sink: ITfKeyEventSink = owner.to_interface();
        // SAFETY: interfaces and client id are supplied by TSF on the owning thread.
        unsafe { key_mgr.AdviseKeyEventSink(tid, &key_sink, true)? };
        key_sink_advised();

        let thread_source: ITfSource = match thread_mgr.cast() {
            Ok(source) => source,
            Err(error) => {
                // SAFETY: the sink was successfully advised above with this client id.
                if unsafe { key_mgr.UnadviseKeyEventSink(tid) }.is_ok() {
                    key_sink_unadvised();
                }
                return Err(error);
            }
        };
        let thread_sink_unknown: IUnknown = owner.to_interface();
        // SAFETY: source and sink live through the stored thread manager reference.
        let thread_cookie = match unsafe {
            thread_source.AdviseSink(&ITfThreadMgrEventSink::IID, &thread_sink_unknown)
        } {
            Ok(cookie) => {
                thread_sink_advised();
                cookie
            }
            Err(error) => {
                // SAFETY: the key sink was advised above.
                if unsafe { key_mgr.UnadviseKeyEventSink(tid) }.is_ok() {
                    key_sink_unadvised();
                }
                return Err(error);
            }
        };

        {
            let mut state = self.state.borrow_mut();
            // SAFETY: this Win32 function has no pointer preconditions.
            state.thread_id = unsafe { GetCurrentThreadId() };
            state.thread_mgr = Some(thread_mgr.clone());
            state.client_id = tid;
            state.activation_flags = flags;
            state.key_sink_advised = true;
            state.thread_sink_cookie = Some(thread_cookie);
            state.display_attribute_atom = display_attribute_atom;
            state.frontend_session_id = NEXT_FRONTEND_SESSION_ID
                .fetch_add(1, Ordering::AcqRel)
                .max(1);
            state.frontend_revision = 0;
            state.typing = TypingCounters::default();
            state.composition_started_at = None;
            state.surroundings = DocumentSurroundings::default();
            state.surroundings_noted = SurroundingsNoted::default();
            state.commit_record = CommitRecord::default();
            state.surroundings_tally = SurroundingsTally::default();
            state.keyboard_switches = KeyboardSwitches::default();
            state.focus_seen = false;
            state.frontend_focused = true;
            state.last_frontend_status = None;
            state.active = false;
            state.deactivating = false;
        }

        // The switch applications turn the IME off with (docs/157). Like the reference text
        // services (Weasel, the Windows SampleIME), activation opens it; from then on the sink
        // follows what the application does with it.
        let open_close = WatchedCompartment::open_close(&thread_mgr, &thread_sink_unknown);
        if let Some(open_close) = open_close.as_ref() {
            if open_close.flag() != Some(true) {
                let _ = open_close.set(tid, true);
            }
            if open_close.watched() {
                thread_sink_advised();
            }
        }
        self.state.borrow_mut().open_close = open_close;

        // Do not register a GUID_LBI_INPUTMODE language-bar item here. Windows surfaces that TSF
        // item as a second notification-area mode icon; the per-user hosted status bar is the sole
        // dynamic "中/拼音" or "A/英文" mode UI.

        // A thread may activate before it owns a focus document. That is not fatal.
        if let Ok(document_mgr) = unsafe { thread_mgr.GetFocus() } {
            // Activated into a thread that is focused already: the IME was just opened above,
            // and any close from here on is the application's or the user's (docs/160).
            self.note_document_focus();
            if let Ok(context) = unsafe { document_mgr.GetTop() }
                && let Err(error) = self.bind_context(owner, context)
            {
                let _ = self.deactivate_inner();
                return Err(error);
            }
        }
        // One IPC bridge owns both the bounded foreground Decode and optional asynchronous work,
        // so this activation reserves at most one persistent data-pipe session. If the auxiliary
        // message-only HWND cannot be created, retain a headless bridge for foreground Decode.
        let ipc_callback =
            NotificationCallback::new(std::ptr::from_ref(owner).cast::<c_void>(), ipc_result_ready);
        let ipc_bridge = match IpcBridge::start(ipc_callback) {
            Ok(bridge) => Some(bridge),
            Err(error) => {
                record_bridge_event("async_bridge_start_failed", &format!("{error:?}"));
                match IpcBridge::start_headless() {
                    Ok(bridge) => Some(bridge),
                    Err(headless_error) => {
                        record_bridge_event(
                            "headless_bridge_start_failed",
                            &format!("{headless_error:?}"),
                        );
                        None
                    }
                }
            }
        };
        if let Some(bridge) = ipc_bridge.as_ref() {
            self.input_settings
                .attach_client(bridge.input_config_client());
            self.input_settings.request_refresh();
        } else {
            self.input_settings.detach_client();
        }
        {
            let mut state = self.state.borrow_mut();
            state.ipc_bridge = ipc_bridge;
            state.active = true;
        }
        service_activated();
        self.refresh_keyboard_switches(owner.to_object());
        self.report_frontend_status(true);
        Ok(())
    }

    fn deactivate_inner(&self) -> Result<()> {
        let shift_line = {
            let mut shift_tap = self.shift_tap.borrow_mut();
            shift_tap.cancel();
            shift_tap.take_tally_line(false)
        };
        if let Some(line) = shift_line {
            record_shift_tally(&line);
        }
        let mut tally_line = None;
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.active = false;
            state.deactivating = true;
            state.frontend_focused = false;
            state.commit_record.detach();
            let dropped = state.commit_record.take_dropped();
            state.surroundings_tally.record_dropped += dropped;
            tally_line = state.surroundings_tally.take_line(false);
        }
        if let Some(line) = tally_line {
            record_bridge_event("document_text_tally", &line);
        }
        self.report_frontend_status(true);
        self.input_settings.detach_client();
        self.end_candidate_ui();
        let ipc_bridge = self.state.borrow_mut().ipc_bridge.take();
        if let Some(mut ipc_bridge) = ipc_bridge {
            let _ = ipc_bridge.stop();
        }
        let _ = self.cancel_current_composition();
        let (
            was_active,
            thread_mgr,
            client_id,
            key_advised,
            thread_cookie,
            context,
            context_cookie,
            layout_cookie,
            open_close,
        ) = {
            let mut state = self.state.borrow_mut();
            let open_close = state.open_close.take();
            state.context_disabled = None;
            state.context_empty = None;
            state.keyboard_switches = KeyboardSwitches::default();
            if !state.active && state.thread_mgr.is_none() {
                state.core.deactivate();
                state.deactivating = false;
                state.layout_refresh.cancel();
                drop(state);
                release_open_close(open_close);
                return Ok(());
            }
            state.deactivating = true;
            let was_active = state.active;
            state.active = false;
            state.layout_refresh.cancel();
            replace_composition(&mut state, None);
            state.core.deactivate();
            (
                was_active,
                state.thread_mgr.take(),
                state.client_id,
                std::mem::take(&mut state.key_sink_advised),
                state.thread_sink_cookie.take(),
                state.current_context.take(),
                state.context_sink_cookie.take(),
                state.layout_sink_cookie.take(),
                open_close,
            )
        };

        if let Some(context) = context
            && let Ok(source) = context.cast::<ITfSource>()
        {
            for cookie in [context_cookie, layout_cookie].into_iter().flatten() {
                // SAFETY: each cookie came from this source when the context was bound.
                if unsafe { source.UnadviseSink(cookie) }.is_ok() {
                    context_sink_unadvised();
                }
            }
        }
        release_open_close(open_close);
        if let (Some(thread_mgr), Some(cookie)) = (thread_mgr.as_ref(), thread_cookie)
            && let Ok(source) = thread_mgr.cast::<ITfSource>()
        {
            // SAFETY: cookie came from this source during activation.
            if unsafe { source.UnadviseSink(cookie) }.is_ok() {
                thread_sink_unadvised();
            }
        }
        if key_advised
            && let Some(thread_mgr) = thread_mgr.as_ref()
            && let Ok(key_mgr) = thread_mgr.cast::<ITfKeystrokeMgr>()
        {
            // SAFETY: the key sink belongs to this client id.
            if unsafe { key_mgr.UnadviseKeyEventSink(client_id) }.is_ok() {
                key_sink_unadvised();
            }
        }

        let mut state = self.state.borrow_mut();
        state.client_id = 0;
        state.thread_id = 0;
        state.activation_flags = 0;
        state.display_attribute_atom = None;
        state.deactivating = false;
        drop(state);
        if was_active {
            service_deactivated();
        }
        Ok(())
    }

    fn bind_context(&self, owner: &TextService_Impl, context: ITfContext) -> Result<()> {
        let context_id = context_identity(&context)?;
        let same_context = self
            .state
            .borrow()
            .current_context
            .as_ref()
            .is_some_and(|current| current == &context);
        if same_context {
            return Ok(());
        }

        self.detach_context();
        let source: ITfSource = context.cast()?;
        let sink_unknown: IUnknown = owner.to_interface();
        // SAFETY: source and sink are valid COM interfaces on the TSF thread.
        let edit_cookie = unsafe { source.AdviseSink(&ITfTextEditSink::IID, &sink_unknown)? };
        context_sink_advised();
        // SAFETY: the same context source accepts the layout interface exposed by this service.
        let layout_cookie =
            match unsafe { source.AdviseSink(&ITfTextLayoutSink::IID, &sink_unknown) } {
                Ok(cookie) => {
                    context_sink_advised();
                    cookie
                }
                Err(error) => {
                    // SAFETY: edit_cookie was issued immediately above by this source.
                    if unsafe { source.UnadviseSink(edit_cookie) }.is_ok() {
                        context_sink_unadvised();
                    }
                    return Err(error);
                }
            };

        // Whether this context takes keyboard input at all (docs/157).
        let (context_disabled, context_empty) = WatchedCompartment::of_context(&context);

        let mut state = self.state.borrow_mut();
        match state.core.state() {
            ImeState::Disabled => state.core.activate(context_id),
            ImeState::Faulted => {
                if state.core.try_recover(context_id) == RecoveryResult::EnteredInert {
                    self.fatal_inert.set(true);
                }
            }
            _ => {
                state.core.focus_changed(context_id);
            }
        }
        state.current_context = Some(context.clone());
        state.context_sink_cookie = Some(edit_cookie);
        state.layout_sink_cookie = Some(layout_cookie);
        state.context_disabled = context_disabled;
        state.context_empty = context_empty;
        state.context_sensitive = false;
        drop(state);
        request_context_scope_probe(owner.to_object(), context);
        self.refresh_keyboard_switches(owner.to_object());
        Ok(())
    }

    /// A document of this thread has the focus. The first time, a closed IME is opened again
    /// (docs/160): that close is IMM32 copying the closed state of the thread's new default input
    /// context onto the compartment, which it does between pushing that context and focusing it.
    /// A context being pushed is therefore not a focus; only the thread manager's focus event is.
    fn note_document_focus(&self) {
        let closed_before_focus = {
            let Ok(mut state) = self.state.try_borrow_mut() else {
                return;
            };
            let first_focus = !std::mem::replace(&mut state.focus_seen, true);
            state
                .open_close
                .as_ref()
                .is_some_and(|compartment| reopens_at_first_focus(first_focus, compartment.flag()))
        };
        if closed_before_focus {
            self.open_keyboard("closed_before_first_focus");
        }
    }

    fn detach_context(&self) {
        self.dismiss_prediction(true);
        self.prediction_eaten_vk.set(None);
        let _ = self.cancel_current_composition();
        self.end_candidate_ui();
        let (context, edit_cookie, layout_cookie) = {
            let mut state = self.state.borrow_mut();
            if let Some(ipc_bridge) = state.ipc_bridge.as_mut() {
                ipc_bridge.cancel_rank();
                ipc_bridge.cancel_next_word();
            }
            state.layout_refresh.cancel();
            replace_composition(&mut state, None);
            state.core.focus_lost();
            // What was typed belongs to the context that is going away.
            state.commit_record.detach();
            state.idle_left_ascii_tail.clear();
            state.last_commit_snapshot = None;
            state.reconvert_rejected_target = None;
            state.last_valid_anchor = None;
            state.context_sensitive = false;
            // So do the switches it held; with no context bound, keys pass anyway.
            state.context_disabled = None;
            state.context_empty = None;
            state.keyboard_switches.disabled = false;
            state.keyboard_switches.empty = false;
            (
                state.current_context.take(),
                state.context_sink_cookie.take(),
                state.layout_sink_cookie.take(),
            )
        };
        if let Some(context) = context
            && let Ok(source) = context.cast::<ITfSource>()
        {
            for cookie in [edit_cookie, layout_cookie].into_iter().flatten() {
                // SAFETY: each cookie was issued by this context source.
                if unsafe { source.UnadviseSink(cookie) }.is_ok() {
                    context_sink_unadvised();
                }
            }
        }
    }

    fn ensure_callback_context(
        &self,
        owner: &TextService_Impl,
        context: &ITfContext,
    ) -> Result<()> {
        let (active, should_bind) = {
            let state = self.state.borrow();
            (
                state.active,
                state
                    .current_context
                    .as_ref()
                    .is_none_or(|current| current != context),
            )
        };
        if !active {
            return Err(Error::from_hresult(E_FAIL));
        }
        if should_bind {
            self.bind_context(owner, context.clone())?;
        }
        Ok(())
    }

    fn callback_context_matches(&self, context: &ITfContext) -> bool {
        let state = self.state.borrow();
        // SAFETY: this Win32 function has no pointer preconditions.
        let current_thread_id = unsafe { GetCurrentThreadId() };
        state.active
            && !state.deactivating
            && state.thread_id == current_thread_id
            && state
                .current_context
                .as_ref()
                .is_some_and(|current| current == context)
    }

    fn handle_key_down_inner(
        &self,
        owner: &TextService_Impl,
        context: ITfContext,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> Result<BOOL> {
        if self.is_fatal_inert() {
            return Ok(BOOL(0));
        }
        ensure_owner_thread(self)?;
        self.drain_ipc_results(owner.to_object());
        self.ensure_callback_context(owner, &context)?;
        let switches = self.keyboard_switches_kept();
        if switches.off() {
            // An application keeps the IME off (docs/157): the key is the application's.
            let event = self.decode_key_event(wparam, lparam);
            self.observe_key_while_off(switches, event, lparam);
            self.note_key_down(event.identity.virtual_key);
            self.note_passed_key(lparam, event, false);
            return Ok(BOOL(0));
        }
        self.synchronize_input_mode_without_action();
        let event = self.decode_key_down(wparam, lparam, false);
        self.note_key_down(event.identity.virtual_key);
        // Some hosts call Actual without Test, while others call Test more than once. Re-observing
        // the idempotent Shift tap state here covers both patterns without changing the document.
        self.shift_tap.borrow_mut().observe_key_down(
            event.identity.virtual_key,
            event.modifiers,
            self.input_settings.shift_enabled_for(event.identity),
            || ShiftStroke::read(lparam),
        );
        // Handle desktop next-word prediction keys before forwarding to `ImeCore`.
        let pred_decision = self.state.try_borrow().ok().and_then(|state| {
            let pred = state.prediction.as_ref()?;
            (state.composition.is_none() && state.core.state() == ImeState::Idle).then(|| {
                classify_prediction_key(pred.snapshot.page_entries().len(), pred.space_commits, event)
            })
        });
        let mut prediction_handled_pass_through = false;
        if let Some(decision) = pred_decision {
            match decision {
                PredictionKeyDecision::IgnoreModifier => {}
                PredictionKeyDecision::DismissConsumed => {
                    self.prediction_eaten_vk.set(Some(event.identity.virtual_key));
                    self.dismiss_prediction(true);
                    return Ok(BOOL(1));
                }
                PredictionKeyDecision::CommitPageSlot(slot) => {
                    self.prediction_eaten_vk.set(Some(event.identity.virtual_key));
                    let picked = self.state.try_borrow().ok().and_then(|s| {
                        s.prediction
                            .as_ref()
                            .and_then(|p| p.snapshot.page_entries().get(slot).map(|e| e.id()))
                    });
                    if let Some(id) = picked {
                        let _ = self.commit_prediction_by_id(owner.to_object(), context, id)?;
                    }
                    return Ok(BOOL(1));
                }
                PredictionKeyDecision::DismissAndPassThrough { keep_chain } => {
                    self.prediction_eaten_vk.set(None);
                    self.dismiss_prediction(!keep_chain);
                    prediction_handled_pass_through = true;
                }
            }
        }

        if let Some(action) = self.try_take_idle_arithmetic_action(event) {
            self.prediction_eaten_vk.set(Some(event.identity.virtual_key));
            request_document_action(owner.to_object(), context, action)?;
            return Ok(BOOL(1));
        }

        if let Some(snap) = self.take_idle_reconvert_snapshot(event) {
            self.prediction_eaten_vk.set(Some(event.identity.virtual_key));
            self.dismiss_prediction(true);
            request_reconvert_action(
                owner.to_object(),
                context,
                snap.committed_text,
                snap.raw_pinyin,
                snap.rejected_id,
            )?;
            return Ok(BOOL(1));
        }

        let queued_before = self
            .state
            .try_borrow()
            .map_or(0, |state| state.core.queued_key_count());
        // Once keys wait behind a pending pick (docs/134), later keys join the queue at once:
        // holding the application for each of them would only make the late host felt twice.
        let is_separator = event.key == Key::Literal("'")
            && self
                .state
                .try_borrow()
                .is_ok_and(|state| state.core.incoming_key_accepts_syllable_separator());
        let should_await_host = queued_before == 0
            && !is_separator
            && self.state.try_borrow().is_ok_and(|state| {
                if state.core.is_slash_composition() {
                    match event.key {
                        Key::Space => true,
                        Key::SlashLeader => state.core.raw() != "/",
                        Key::Digit(1..=9) => {
                            !ime_types::is_unicode_hex_slash_query(state.core.raw())
                                && !ime_types::is_rmb_slash_digit_extensible(state.core.raw())
                        }
                        Key::Literal(text) => {
                            !matches!(text, "_" | "-")
                                && !(text == "." && state.core.slash_accepts_dot())
                        }
                        _ => false,
                    }
                } else {
                    key_acts_on_candidates(event.key)
                }
            });
        if should_await_host {
            self.await_host_candidates(owner);
        }
        let outcome = self.state.borrow_mut().core.handle_key_down(event);
        self.note_queued_keys(queued_before);
        let eaten = match outcome {
            KeyOutcome::PassedThrough => {
                if !matches!(
                    PassedKey::classify(
                        event.identity.virtual_key,
                        event.modifiers.shift,
                        event.modifiers.has_system_modifier(),
                    ),
                    PassedKey::Modifier
                ) {
                    if !prediction_handled_pass_through {
                        self.dismiss_prediction(true);
                    }
                    if let Ok(mut state) = self.state.try_borrow_mut() {
                        state.last_valid_anchor = None;
                    }
                }
                self.note_passed_key(lparam, event, false);
                BOOL(0)
            }
            KeyOutcome::Consumed { action: None } => {
                self.sync_candidate_ui(owner.to_object());
                BOOL(1)
            }
            KeyOutcome::Consumed {
                action: Some(action),
            } => {
                self.reset_candidate_ui_for_pending_generation(&action);
                request_document_action(owner.to_object(), context, action)?;
                BOOL(1)
            }
        };
        self.refresh_waiting_hint();
        Ok(eaten)
    }

    fn can_handle_idle_arithmetic(&self, event: ime_types::KeyEvent) -> bool {
        let next_word_enabled = ime_preferences_windows::current()
            .preferences
            .general
            .next_word_prediction;
        self.can_handle_idle_arithmetic_with_pref(event, next_word_enabled)
    }

    fn can_handle_idle_arithmetic_with_pref(
        &self,
        event: ime_types::KeyEvent,
        next_word_prediction: bool,
    ) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_PLUS;
        if !next_word_prediction
            || self.replaying_queued_keys.get()
            || self.input_settings.mode() != InputMode::Chinese
            || event.modifiers.shift
            || event.modifiers.has_system_modifier()
            || event.identity.virtual_key != VK_OEM_PLUS.0
        {
            return false;
        }
        let Ok(state) = self.state.try_borrow() else {
            return false;
        };
        state.active
            && !state.deactivating
            && !state.context_sensitive
            && state.composition.is_none()
            && state.core.state() == ImeState::Idle
            && ime_desktop_engine::dynamic_companions::evaluate_idle_inline_arithmetic(
                &state.idle_left_ascii_tail,
            )
            .is_some()
    }

    fn try_take_idle_arithmetic_action(&self, event: ime_types::KeyEvent) -> Option<DocumentAction> {
        if !self.can_handle_idle_arithmetic(event) {
            return None;
        }
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return None;
        };
        state.last_commit_snapshot = None;
        state.core.insert_predicted_text("=".to_owned())
    }

    pub(crate) fn note_commit_reconvert_snapshot(
        &self,
        context_id: ContextId,
        committed_text: &str,
    ) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        let Some((raw_pinyin, rejected_id)) = state.core.take_last_commit_reconvert_source() else {
            state.last_commit_snapshot = None;
            return;
        };
        if committed_text.is_empty()
            || raw_pinyin.is_empty()
            || !committed_text.chars().any(is_han_char)
        {
            state.last_commit_snapshot = None;
            return;
        }
        state.last_commit_snapshot = Some(WinLastCommitSnapshot {
            committed_text: committed_text.to_owned(),
            raw_pinyin,
            context_id,
            rejected_id,
        });
    }

    pub(crate) fn clear_reconvert_snapshot(&self) {
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.last_commit_snapshot = None;
            state.reconvert_rejected_target = None;
        }
    }

    pub(crate) fn prepare_reconvert_start(
        &self,
        raw_pinyin: &str,
        rejected_id: Option<CandidateId>,
    ) -> Option<DocumentAction> {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return None;
        };
        if !state.active
            || state.deactivating
            || state.composition.is_some()
            || state.core.state() != ImeState::Idle
        {
            return None;
        }
        let action = state.core.start_reconvert_composition(raw_pinyin)?;
        state.reconvert_rejected_target = rejected_id.map(|id| (action.generation, id));
        Some(action)
    }

    pub(crate) fn rollback_failed_reconvert(&self, generation: ime_types::Generation) {
        if let Ok(mut state) = self.state.try_borrow_mut()
            && state.core.state() != ImeState::Idle
            && state.core.generation() == generation
        {
            let _ = state.core.cancel_composition();
            state.reconvert_rejected_target = None;
        }
    }

    fn can_handle_idle_reconvert(&self, event: ime_types::KeyEvent) -> bool {
        let reconvert_enabled = ime_preferences_windows::current()
            .preferences
            .general
            .reconvert_shortcut;
        self.can_handle_idle_reconvert_with_pref(event, reconvert_enabled)
    }

    fn can_handle_idle_reconvert_with_pref(
        &self,
        event: ime_types::KeyEvent,
        reconvert_shortcut: bool,
    ) -> bool {
        if !reconvert_shortcut
            || self.replaying_queued_keys.get()
            || self.input_settings.mode() != InputMode::Chinese
            || !event.modifiers.control
            || !event.modifiers.shift
            || event.modifiers.alt
            || event.modifiers.windows
            || event.identity.virtual_key != 0x52
        {
            return false;
        }
        let Ok(state) = self.state.try_borrow() else {
            return false;
        };
        state.active
            && !state.deactivating
            && !state.context_sensitive
            && state.composition.is_none()
            && state.core.state() == ImeState::Idle
            && state.last_commit_snapshot.as_ref().is_some_and(|snap| {
                Some(snap.context_id) == state.core.context_id() && !snap.committed_text.is_empty()
            })
    }

    fn note_mouse_selection_changed(&self) {
        if let Ok(mut shift_tap) = self.shift_tap.try_borrow_mut() {
            shift_tap.selection_changed();
        }
        if let Ok(mut state) = self.state.try_borrow_mut() {
            state.last_commit_snapshot = None;
            state.idle_left_ascii_tail.clear();
        }
    }

    fn take_idle_reconvert_snapshot(
        &self,
        event: ime_types::KeyEvent,
    ) -> Option<WinLastCommitSnapshot> {
        if !self.can_handle_idle_reconvert(event) {
            return None;
        }
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return None;
        };
        state.last_commit_snapshot.take()
    }

    /// Records the moment a pick is queued because the host has not answered (docs/134).
    fn note_queued_keys(&self, queued_before: usize) {
        let Ok(mut state) = self.state.try_borrow_mut() else {
            return;
        };
        let queued = state.core.queued_key_count();
        if queued == 0 {
            state.queued_keys_since = None;
            return;
        }
        if queued_before > 0 {
            return;
        }
        state.queued_keys_since = Some(Instant::now());
        let awaited_us = state
            .awaiting_since
            .map_or(0, |(_, _, since)| since.elapsed().as_micros());
        drop(state);
        record_bridge_event("commit_key_queued", &format!("awaited_us={awaited_us}"));
    }

    /// Space, punctuation and digits pick from the host's candidates. When one arrives before
    /// those candidates (the 16 ms foreground wait ran out, or the pipe is reconnecting), wait
    /// a bounded time for the reply. If it still has not come, the core keeps the composition
    /// instead of committing the raw-pinyin placeholder.
    fn await_host_candidates(&self, owner: &TextService_Impl) {
        let awaiting = |service: &Self| {
            service
                .state
                .try_borrow()
                .is_ok_and(|state| state.core.awaiting_host_candidates())
        };
        if !awaiting(self) {
            return;
        }
        let started = Instant::now();
        let deadline = started + COMMIT_KEY_HOST_WAIT;
        let mut settled = false;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let woke = !remaining.is_zero()
                && self.state.try_borrow().is_ok_and(|state| {
                    state
                        .ipc_bridge
                        .as_ref()
                        .is_some_and(|bridge| bridge.wait_for_decode_result(remaining))
                });
            if !woke {
                break;
            }
            self.drain_ipc_results(owner.to_object());
            if !awaiting(self) {
                settled = true;
                break;
            }
        }
        record_bridge_event(
            "commit_key_waited_for_host",
            &format!(
                "waited_us={} settled={settled}",
                started.elapsed().as_micros()
            ),
        );
    }
}

fn retain_candidate_ui_for_base_composition(state: ImeState) -> bool {
    state == ImeState::Composing
}

fn candidate_ui_needs_pending_reset(
    action: &DocumentActionKind,
    snapshot: Option<&CandidateSnapshot>,
    awaiting_host: bool,
) -> bool {
    matches!(
        action,
        DocumentActionKind::Start { .. } | DocumentActionKind::Update { .. }
    ) && (awaiting_host || snapshot.is_none_or(CandidateSnapshot::carried_prefix))
}

/// Keys that act on the host's candidates rather than on the pinyin itself.
fn key_acts_on_candidates(key: Key) -> bool {
    matches!(key, Key::Space | Key::Tab | Key::Literal(_) | Key::Digit(1..=9))
}

/// The candidate window's hint for a host answer outstanding this long (docs/134).
fn waiting_hint_for(waited: Option<Duration>) -> Option<&'static str> {
    match waited {
        Some(waited) if waited >= WAITING_HELP_AFTER => Some(WAITING_HELP),
        Some(waited) if waited >= WAITING_HINT_AFTER => Some(WAITING_HINT),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct CandidateSnapshotCoverage {
    full_candidates: usize,
    partial_candidates: usize,
    maximum_consumed_input_bytes: usize,
}

fn candidate_snapshot_coverage(
    snapshot: &CandidateSnapshot,
    input_bytes: usize,
) -> CandidateSnapshotCoverage {
    let mut coverage = CandidateSnapshotCoverage::default();
    for entry in snapshot.entries() {
        let consumed = entry.consumed_input_bytes();
        coverage.maximum_consumed_input_bytes = coverage.maximum_consumed_input_bytes.max(consumed);
        if consumed == input_bytes {
            coverage.full_candidates += 1;
        } else if consumed > 0 && consumed < input_bytes {
            coverage.partial_candidates += 1;
        }
    }
    coverage
}

/// Candidate entries keep tail-only text for Core selection and learning. For an explicit mixed
/// composition, clone a presentation-only snapshot whose strings include the locked Chinese/ASCII
/// prefix; stable IDs, revisions, coverage and callbacks remain unchanged.
#[cfg(test)]
fn candidate_snapshot_for_display(
    snapshot: &CandidateSnapshot,
    display_prefix: &str,
) -> Option<CandidateSnapshot> {
    candidate_snapshot_for_output(snapshot, display_prefix, true, CandidateSuffix::NONE, false)
}

/// ASCII typed after the unconverted pinyin. Only rows covering the whole pinyin are followed
/// by it in the document, so only those rows show it.
#[derive(Clone, Copy)]
struct CandidateSuffix<'a> {
    text: &'a str,
    whole_input_bytes: usize,
}

impl CandidateSuffix<'_> {
    #[cfg(test)]
    const NONE: CandidateSuffix<'static> = CandidateSuffix {
        text: "",
        whole_input_bytes: 0,
    };

    fn append(self, mut text: String, whole_input: bool) -> String {
        if whole_input {
            text.push_str(self.text);
        }
        text
    }
}

fn candidate_snapshot_for_output(
    snapshot: &CandidateSnapshot,
    converted_prefix: &str,
    show_prefix: bool,
    suffix: CandidateSuffix<'_>,
    traditional: bool,
) -> Option<CandidateSnapshot> {
    if (converted_prefix.is_empty() || !show_prefix) && suffix.text.is_empty() && !traditional {
        return Some(snapshot.clone());
    }
    let entries = snapshot
        .entries()
        .iter()
        .map(|entry| {
            CandidateEntry::new(
                entry.id(),
                suffix.append(
                    crate::output_script::candidate_text(
                        converted_prefix,
                        entry.text(),
                        show_prefix,
                        traditional,
                    ),
                    entry.consumed_input_bytes() == suffix.whole_input_bytes,
                ),
                entry.reading().map(str::to_owned),
                entry.consumed_input_bytes(),
                entry.source(),
                entry.base_score(),
                entry.annotation().map(str::to_owned),
            )
            .map(|converted| {
                converted.with_subtitle(
                    entry
                        .subtitle()
                        .map(|sub| crate::output_script::display(sub, traditional)),
                )
            })
        })
        .collect::<std::result::Result<Vec<_>, _>>()
        .ok()?;
    let mut decorated = CandidateSnapshot::new(
        snapshot.context_id(),
        snapshot.context_epoch(),
        snapshot.generation(),
        snapshot.revision(),
        entries,
        snapshot.selected_id(),
        snapshot.page_start(),
        snapshot.page_size(),
        snapshot.interaction_locked(),
    )
    .ok()?;
    if let Some(preview) = snapshot.context_preview() {
        let mut preview = preview.clone();
        for entry in &mut preview.entries {
            entry.text = suffix.append(
                crate::output_script::candidate_text(
                    converted_prefix,
                    &entry.text,
                    show_prefix,
                    traditional,
                ),
                !entry.partial,
            );
        }
        decorated.set_context_preview(preview);
    }
    if let Some(preview) = snapshot.rerank_preview() {
        let mut preview = preview.clone();
        for entry in &mut preview.entries {
            entry.text = suffix.append(
                crate::output_script::candidate_text(
                    converted_prefix,
                    &entry.text,
                    show_prefix,
                    traditional,
                ),
                !entry.partial,
            );
        }
        decorated.set_rerank_preview(preview);
    }
    Some(if snapshot.carried_prefix() {
        decorated.as_carried_prefix()
    } else {
        decorated
    })
}

fn candidate_ui_should_remain_attached(state: ImeState, snapshot_present: bool) -> bool {
    matches!(
        (state, snapshot_present),
        (ImeState::Composing, _) | (ImeState::Candidates | ImeState::Selecting, true)
    )
}

fn candidate_host_window(context: &ITfContext) -> Option<HWND> {
    // SAFETY: context is current on the TSF owner thread. GetWnd may legitimately be absent
    // for windowless controls, in which case Microsoft recommends the current focus HWND.
    let context_window = unsafe { context.GetActiveView() }
        .ok()
        .and_then(|view| unsafe { view.GetWnd() }.ok())
        .filter(|window| !window.is_invalid());
    context_window.or_else(|| {
        // SAFETY: GetFocus reads the calling thread's focus window and has no pointer inputs.
        let focused = unsafe { GetFocus() };
        (!focused.is_invalid()).then_some(focused)
    })
}

unsafe fn ipc_result_ready(context: *const c_void) {
    // SAFETY: NotificationCallback is installed from the live TextService_Impl during
    // activation and its window is destroyed before that implementation can be released.
    let Some(owner) = (unsafe { context.cast::<TextService_Impl>().as_ref() }) else {
        return;
    };
    let _ = owner.boundary(|| owner.process_ipc_result_ready(owner.to_object()));
}

impl ITfTextInputProcessor_Impl for TextService_Impl {
    fn Activate(&self, ptim: Ref<ITfThreadMgr>, tid: u32) -> Result<()> {
        self.boundary(|| {
            self.activate_inner(
                self,
                ptim.cloned().ok_or_else(|| Error::from_hresult(E_FAIL))?,
                tid,
                0,
            )
        })
    }

    fn Deactivate(&self) -> Result<()> {
        self.boundary(|| self.deactivate_inner())
    }
}

impl ITfTextInputProcessorEx_Impl for TextService_Impl {
    fn ActivateEx(&self, ptim: Ref<ITfThreadMgr>, tid: u32, dwflags: u32) -> Result<()> {
        self.boundary(|| {
            self.activate_inner(
                self,
                ptim.cloned().ok_or_else(|| Error::from_hresult(E_FAIL))?,
                tid,
                dwflags,
            )
        })
    }
}

impl ITfKeyEventSink_Impl for TextService_Impl {
    fn OnSetFocus(&self, fforeground: BOOL) -> Result<()> {
        self.boundary(|| {
            if let Ok(mut state) = self.state.try_borrow_mut() {
                state.frontend_focused = fforeground.as_bool();
                if fforeground.as_bool() {
                    if ime_preferences_windows::active() {
                        sync_core_appearance(&mut state.core);
                    }
                    state
                        .core
                        .set_full_width_punctuation(self.input_settings.full_width_punctuation());
                }
            }
            if fforeground.as_bool() {
                self.input_settings.request_refresh();
            } else {
                self.shift_tap.borrow_mut().cancel();
                self.detach_context();
            }
            self.report_frontend_status(true);
            Ok(())
        })
    }

    fn OnTestKeyDown(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        self.test_key_boundary(|| {
            if self.is_fatal_inert() {
                return Ok(BOOL(0));
            }
            let context = pic.cloned().ok_or_else(|| Error::from_hresult(E_FAIL))?;
            if !self.callback_context_matches(&context) {
                // A key for some other context: where it lands is not known here.
                self.tell_commit_record(|record, _| record.reset());
                return Ok(BOOL(0));
            }
            let switches = self.keyboard_switches_for_test();
            if switches.off() {
                // An application keeps the IME off (docs/157): the key is the application's.
                let event = self.decode_key_event(wparam, lparam);
                self.observe_key_while_off(switches, event, lparam);
                self.note_key_down(event.identity.virtual_key);
                self.note_passed_key(lparam, event, true);
                return Ok(BOOL(0));
            }
            self.synchronize_input_mode_without_action();
            let event = self.decode_key_down(wparam, lparam, true);
            self.note_key_down(event.identity.virtual_key);
            self.shift_tap.borrow_mut().observe_key_down(
                event.identity.virtual_key,
                event.modifiers,
                self.input_settings.shift_enabled_for(event.identity),
                || ShiftStroke::read(lparam),
            );
            if is_shift_key(event.identity.virtual_key) {
                return Ok(BOOL(0));
            }
            if let Some(decision) = self.state.try_borrow().ok().and_then(|state| {
                let pred = state.prediction.as_ref()?;
                (state.composition.is_none() && state.core.state() == ImeState::Idle).then(|| {
                    classify_prediction_key(
                        pred.snapshot.page_entries().len(),
                        pred.space_commits,
                        event,
                    )
                })
            }) {
                match decision {
                    PredictionKeyDecision::IgnoreModifier => {
                        self.note_passed_key(lparam, event, true);
                        return Ok(BOOL(0));
                    }
                    PredictionKeyDecision::DismissAndPassThrough { keep_chain } => {
                        if self.can_handle_idle_arithmetic(event)
                            || self.can_handle_idle_reconvert(event)
                        {
                            return Ok(BOOL(1));
                        }
                        let eaten = self.state.borrow().core.test_key_down(event);
                        if !eaten {
                            self.dismiss_prediction(!keep_chain);
                            if let Ok(mut state) = self.state.try_borrow_mut() {
                                state.last_valid_anchor = None;
                            }
                            self.note_passed_key(lparam, event, true);
                        }
                        return Ok(BOOL::from(eaten));
                    }
                    PredictionKeyDecision::DismissConsumed
                    | PredictionKeyDecision::CommitPageSlot(_) => return Ok(BOOL(1)),
                }
            }
            if self.can_handle_idle_arithmetic(event) || self.can_handle_idle_reconvert(event) {
                return Ok(BOOL(1));
            }
            let eaten = self.state.borrow().core.test_key_down(event);
            if !eaten {
                // A key that is not taken goes to the application without `OnKeyDown`.
                // Non-modifier passed keys (Enter/Space/Backspace/arrows/digits) break the chain.
                if !matches!(
                    PassedKey::classify(
                        event.identity.virtual_key,
                        event.modifiers.shift,
                        event.modifiers.has_system_modifier(),
                    ),
                    PassedKey::Modifier
                ) {
                    self.dismiss_prediction(true);
                    if let Ok(mut state) = self.state.try_borrow_mut() {
                        state.last_valid_anchor = None;
                    }
                }
                self.note_passed_key(lparam, event, true);
            }
            Ok(BOOL::from(eaten))
        })
    }

    fn OnTestKeyUp(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        self.test_key_boundary(|| {
            if self.is_fatal_inert() {
                return Ok(BOOL(0));
            }
            let event = self.decode_key_event(wparam, lparam);
            self.note_key_released(event.identity.virtual_key);
            if is_shift_key(event.identity.virtual_key) {
                // The release always reaches the application, so nothing there sees Shift stuck
                // down. A lone tap switches the mode the first time a host reports its release,
                // which for most hosts is this question (docs/157); with the IME closed it opens
                // it again in Chinese (docs/160).
                let effect = self.keyboard_switches_for_test().shift_tap_effect();
                let enabled = self.input_settings.shift_enabled_for(event.identity)
                    && effect != ShiftTapEffect::Nothing;
                if self.finish_shift_press(event.identity.virtual_key, lparam, enabled) {
                    ensure_owner_thread(self)?;
                    self.apply_shift_tap(effect, self.to_object(), pic.cloned());
                }
                return Ok(BOOL(0));
            }
            if self.prediction_eaten_vk.get() == Some(event.identity.virtual_key) {
                return Ok(BOOL(1));
            }
            Ok(BOOL::from(
                self.state.borrow().core.test_key_up(event.identity),
            ))
        })
    }

    fn OnKeyDown(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        self.key_boundary(|| {
            let context = pic.cloned().ok_or_else(|| Error::from_hresult(E_FAIL))?;
            self.handle_key_down_inner(self, context, wparam, lparam)
        })
    }

    fn OnKeyUp(&self, pic: Ref<ITfContext>, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        self.key_boundary(|| {
            if self.is_fatal_inert() {
                return Ok(BOOL(0));
            }
            ensure_owner_thread(self)?;
            self.drain_ipc_results(self.to_object());
            let event = self.decode_key_event(wparam, lparam);
            self.note_key_released(event.identity.virtual_key);
            if is_shift_key(event.identity.virtual_key) {
                // Reached by hosts that deliver the release without asking first; one that asked
                // already switched, and the press is over (docs/157).
                let effect = self.keyboard_switches_kept().shift_tap_effect();
                let enabled = self.input_settings.shift_enabled_for(event.identity)
                    && effect != ShiftTapEffect::Nothing;
                if self.finish_shift_press(event.identity.virtual_key, lparam, enabled) {
                    self.apply_shift_tap(effect, self.to_object(), pic.cloned());
                }
                return Ok(BOOL(0));
            }
            if self.prediction_eaten_vk.get() == Some(event.identity.virtual_key) {
                self.prediction_eaten_vk.set(None);
                return Ok(BOOL(1));
            }
            Ok(BOOL::from(
                self.state
                    .borrow_mut()
                    .core
                    .handle_key_up(event.identity)
                    .is_consumed(),
            ))
        })
    }

    fn OnPreservedKey(
        &self,
        _pic: Ref<ITfContext>,
        _rguid: *const windows::core::GUID,
    ) -> Result<BOOL> {
        self.test_key_boundary(|| Ok(BOOL(0)))
    }
}

impl ITfCompositionSink_Impl for TextService_Impl {
    fn OnCompositionTerminated(
        &self,
        ecwrite: u32,
        pcomposition: Ref<ITfComposition>,
    ) -> Result<()> {
        self.boundary(|| {
            let Some(terminated) = pcomposition.as_ref() else {
                return Ok(());
            };
            let (matches_current, ending_composition) = {
                let state = self.state.borrow();
                (
                    state
                        .composition
                        .as_ref()
                        .is_some_and(|current| current == terminated),
                    state.ending_composition,
                )
            };
            if !matches_current {
                return Ok(());
            }

            self.end_candidate_ui();

            // A host can terminate the composition before the key-event focus callback runs.
            // Without using this callback's write cookie, the raw preedit becomes ordinary text
            // and detach_context can no longer remove it. Our M0.1 focus policy is cancellation.
            let erase_result = if ending_composition {
                Ok(())
            } else {
                erase_terminated_composition(terminated, ecwrite)
            };

            let mut state = self.state.borrow_mut();
            replace_composition(&mut state, None);
            if !ending_composition {
                state.core.composition_terminated_by_host();
                // The application ended it for a reason of its own, a click among them.
                state.commit_record.reset();
            }
            erase_result
        })
    }
}

impl ITfThreadMgrEventSink_Impl for TextService_Impl {
    fn OnInitDocumentMgr(&self, _pdim: Ref<ITfDocumentMgr>) -> Result<()> {
        self.boundary(|| Ok(()))
    }

    fn OnUninitDocumentMgr(&self, _pdim: Ref<ITfDocumentMgr>) -> Result<()> {
        self.boundary(|| Ok(()))
    }

    fn OnSetFocus(
        &self,
        pdimfocus: Ref<ITfDocumentMgr>,
        _pdimprevfocus: Ref<ITfDocumentMgr>,
    ) -> Result<()> {
        self.boundary(|| {
            if let Some(document) = pdimfocus.cloned() {
                self.note_document_focus();
                // SAFETY: TSF supplied the document manager on the owning thread.
                if let Ok(context) = unsafe { document.GetTop() } {
                    return self.bind_context(self, context);
                }
            }
            self.detach_context();
            Ok(())
        })
    }

    fn OnPushContext(&self, pic: Ref<ITfContext>) -> Result<()> {
        self.boundary(|| {
            if let Some(context) = pic.cloned() {
                self.bind_context(self, context)?;
            }
            Ok(())
        })
    }

    fn OnPopContext(&self, pic: Ref<ITfContext>) -> Result<()> {
        self.boundary(|| {
            if let Some(context) = pic.as_ref() {
                let is_current = self
                    .state
                    .borrow()
                    .current_context
                    .as_ref()
                    .is_some_and(|current| current == context);
                if is_current {
                    self.detach_context();
                }
            }
            Ok(())
        })
    }
}

impl ITfTextEditSink_Impl for TextService_Impl {
    fn OnEndEdit(
        &self,
        pic: Ref<ITfContext>,
        ecreadonly: u32,
        peditrecord: Ref<ITfEditRecord>,
    ) -> Result<()> {
        self.boundary(|| {
            // Selection policy remains OD-003. Never write from this read notification.
            // The selection moving under a mouse button while Shift is down is a Shift+click, not
            // a tap that switches the mode (docs/157). Selection changes with no button down,
            // such as a terminal following its output, do not count.
            let held_mouse = crate::key::HeldKeys::now().mouse_button;
            let now = Instant::now();
            let origin = self.prediction_origin.borrow().clone();
            let probe = if !held_mouse
                && origin
                    .as_ref()
                    .is_some_and(|o| now.saturating_duration_since(o.committed_at) <= PREDICTION_ORIGIN_EDIT_GRACE)
            {
                probe_prediction_end_edit_context(pic.as_ref(), ecreadonly)
            } else {
                None
            };
            let suppressed =
                should_suppress_prediction_end_edit(origin.as_ref(), now, held_mouse, probe.as_ref());
            if let Ok(mut state) = self.state.try_borrow_mut()
                && (held_mouse || (!suppressed && state.composition.is_none()))
            {
                state.last_valid_anchor = None;
            }
            if !suppressed {
                self.dismiss_prediction(true);
            }
            if let Some(record) = peditrecord.as_ref()
                // SAFETY: TSF supplied the edit record for the duration of this notification.
                && unsafe { record.GetSelectionStatus() }.is_ok_and(|changed| changed.as_bool())
                && held_mouse
            {
                self.note_mouse_selection_changed();
            }
            Ok(())
        })
    }
}

impl ITfCompartmentEventSink_Impl for TextService_Impl {
    fn OnChange(&self, _rguid: *const windows::core::GUID) -> Result<()> {
        self.boundary(|| {
            // Only the owner thread's switches are this service's to follow (docs/157).
            let owner_thread = self.state.try_borrow().map_or(0, |state| state.thread_id);
            // SAFETY: this Win32 function has no pointer preconditions.
            if owner_thread == 0 || unsafe { GetCurrentThreadId() } != owner_thread {
                return Ok(());
            }
            self.refresh_keyboard_switches(self.to_object());
            Ok(())
        })
    }
}

impl ITfTextLayoutSink_Impl for TextService_Impl {
    fn OnLayoutChange(
        &self,
        pic: Ref<ITfContext>,
        lcode: TfLayoutCode,
        _pview: Ref<ITfContextView>,
    ) -> Result<()> {
        self.boundary(|| {
            ensure_owner_thread(self)?;
            let Some(context) = pic.cloned() else {
                self.hide_candidate_window();
                return Ok(());
            };
            if lcode == TF_LC_DESTROY {
                if let Ok(mut state) = self.state.try_borrow_mut() {
                    state.layout_refresh.cancel();
                }
                self.hide_candidate_window();
                return Ok(());
            }
            if lcode != TF_LC_CHANGE && lcode != TF_LC_CREATE {
                return Ok(());
            }
            self.schedule_candidate_layout_refresh(self.to_object(), context);
            Ok(())
        })
    }
}

impl ITfDisplayAttributeProvider_Impl for TextService_Impl {
    fn EnumDisplayAttributeInfo(&self) -> Result<IEnumTfDisplayAttributeInfo> {
        self.boundary(|| Ok(crate::display::enumerate()))
    }

    fn GetDisplayAttributeInfo(
        &self,
        guid: *const windows::core::GUID,
    ) -> Result<ITfDisplayAttributeInfo> {
        self.boundary(|| crate::display::get(guid))
    }
}

pub(crate) fn active_client_id(service: &TextService) -> Result<u32> {
    let state = service.state.borrow();
    // SAFETY: this Win32 function has no pointer preconditions.
    let current_thread_id = unsafe { GetCurrentThreadId() };
    if !state.active
        || state.deactivating
        || service.is_fatal_inert()
        || state.thread_id != current_thread_id
    {
        return Err(Error::from_hresult(E_FAIL));
    }
    Ok(state.client_id)
}

pub(crate) fn ensure_owner_thread(service: &TextService) -> Result<()> {
    let owner_thread_id = service.state.borrow().thread_id;
    // SAFETY: this Win32 function has no pointer preconditions.
    if owner_thread_id != 0 && unsafe { GetCurrentThreadId() } == owner_thread_id {
        return Ok(());
    }
    service.mark_fatal_inert(FaultReason::WrongThread);
    Err(Error::from_hresult(E_FAIL))
}

pub(crate) fn validate_action(
    service: &TextService,
    action: &DocumentAction,
) -> ime_types::ActionAck {
    service.state.borrow().core.validate_action(action)
}

pub(crate) fn acknowledge_action(
    service: &TextService,
    action: &DocumentAction,
) -> ime_types::ActionAck {
    service.state.borrow_mut().core.acknowledge_action(action)
}

pub(crate) fn fail_action(service: &TextService, reason: FaultReason) {
    let mut state = service.state.borrow_mut();
    state.core.enter_fault(FaultLevel::Context, reason);
    replace_composition(&mut state, None);
}

pub(crate) fn current_composition(service: &TextService) -> Option<ITfComposition> {
    service.state.borrow().composition.clone()
}

pub(crate) fn display_attribute_atom(service: &TextService) -> Option<u32> {
    service.state.borrow().display_attribute_atom
}

pub(crate) fn set_composition(service: &TextService, composition: Option<ITfComposition>) {
    replace_composition(&mut service.state.borrow_mut(), composition);
}

pub(crate) fn set_ending_composition(service: &TextService, value: bool) {
    service.state.borrow_mut().ending_composition = value;
}

/// How long lone Shift presses lasted in this application, as counts (docs/157).
fn record_shift_tally(line: &str) {
    record_bridge_event(
        "shift_tap_tally",
        &format!("process={} {line}", host_process_name()),
    );
}

/// Unadvises the sink on the thread manager's open/close compartment (docs/157).
fn release_open_close(open_close: Option<WatchedCompartment>) {
    if open_close.is_some_and(WatchedCompartment::release) {
        thread_sink_unadvised();
    }
}

fn replace_composition(state: &mut ActivationState, composition: Option<ITfComposition>) {
    let was_active = state.composition.is_some();
    let is_active = composition.is_some();
    state.composition = composition;
    match (was_active, is_active) {
        (false, true) => {
            state.composition_engine_generation = None;
            composition_started();
        }
        (true, false) => {
            state.composition_engine_generation = None;
            state.surroundings = DocumentSurroundings::default();
            composition_ended();
        }
        _ => {}
    }
}

pub(crate) fn record_bridge_event(event: &str, detail: &str) {
    let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let log_dir = std::path::PathBuf::from(local_app_data)
        .join("MaNongIme")
        .join("logs");
    if fs::create_dir_all(&log_dir).is_err() {
        return;
    }
    let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_dir.join("tip-bridge.log"))
    else {
        return;
    };
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis());
    let detail = detail.replace(['\r', '\n'], " ");
    // SAFETY: GetCurrentThreadId has no pointer preconditions.
    let thread_id = unsafe { GetCurrentThreadId() };
    let _ = writeln!(
        file,
        "timestamp_ms={timestamp_ms} pid={} tid={thread_id} event={event} detail={detail}",
        std::process::id()
    );
}

/// The ASCII adjacent to the raw pinyin matters for ranking, so keep its leading bytes.
fn decode_right_context(trailing_ascii: &str) -> &str {
    trailing_ascii
        .get(..ime_ipc_protocol::MAX_DECODE_RIGHT_CONTEXT_BYTES)
        .unwrap_or(trailing_ascii)
}

fn bounded_tail_chars(value: &str, max_chars: usize) -> String {
    let start = value
        .char_indices()
        .rev()
        .nth(max_chars)
        .map_or(0, |(index, character)| index + character.len_utf8());
    value[start..].to_owned()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DecodeApplyOutcome {
    Accepted,
    Rejected(DecodeRejectReason),
}

impl DecodeApplyOutcome {
    const fn accepted(self) -> bool {
        matches!(self, Self::Accepted)
    }

    /// The host answered this exact input and no candidates will follow: the input has no
    /// reading, the pinned engine is gone, or the payload is unusable. Timing, staleness and
    /// local interaction locks are not answers.
    const fn is_final_rejection(self) -> bool {
        matches!(
            self,
            Self::Rejected(
                DecodeRejectReason::NoCandidates
                    | DecodeRejectReason::GenerationUnavailable
                    | DecodeRejectReason::GenerationMismatch
                    | DecodeRejectReason::InvalidPayload
            )
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DecodeRejectReason {
    StaleRequest,
    Deadline,
    GenerationUnavailable,
    GenerationMismatch,
    NoCandidates,
    InteractionLocked,
    InvalidPayload,
    SnapshotRejected,
}

fn record_decode_rejection(path: &str, outcome: DecodeApplyOutcome) {
    let DecodeApplyOutcome::Rejected(reason) = outcome else {
        return;
    };
    // Stale responses and interaction locks are expected during fast typing/navigation. Persist
    // only actionable failures, without recording raw pinyin or surrounding application text.
    if matches!(
        reason,
        DecodeRejectReason::StaleRequest
            | DecodeRejectReason::NoCandidates
            | DecodeRejectReason::InteractionLocked
    ) {
        return;
    }
    record_bridge_event(
        "decode_response_rejected",
        &format!("path={path} reason={reason:?}"),
    );
}

fn apply_engine_decode_response_detailed(
    core: &mut ImeCore,
    pinned_engine_generation: &mut Option<[u8; 32]>,
    request: &EngineDecodeRequest,
    response: &DecodeResponsePayload,
    total_elapsed: std::time::Duration,
) -> DecodeApplyOutcome {
    let outcome = apply_engine_decode_response_to_core(
        core,
        pinned_engine_generation,
        request,
        response,
        total_elapsed,
    );
    if outcome.is_final_rejection() {
        // The raw-pinyin placeholder is now the settled list for this exact input.
        core.settle_host_candidates(request.context_epoch(), request.composition_generation());
    }
    outcome
}

fn apply_engine_decode_response_to_core(
    core: &mut ImeCore,
    pinned_engine_generation: &mut Option<[u8; 32]>,
    request: &EngineDecodeRequest,
    response: &DecodeResponsePayload,
    total_elapsed: std::time::Duration,
) -> DecodeApplyOutcome {
    if core.context_id() != Some(request.context_id())
        || core.context_epoch() != request.context_epoch()
        || core.generation() != request.composition_generation()
        || core.raw() != request.raw_pinyin()
        || bounded_tail_chars(
            core.converted_prefix(),
            ime_ipc_protocol::MAX_DECODE_PREFIX_CHARS,
        ) != request.converted_prefix()
        || decode_right_context(core.trailing_ascii()) != request.right_context()
        || response.context_epoch != request.context_epoch().0
    {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::StaleRequest);
    }
    if response.engine_generation_id == [0; 32] {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::InvalidPayload);
    }
    if !request.awaits_current_completion()
        && total_elapsed > std::time::Duration::from_millis(u64::from(request.deadline_ms()))
    {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::Deadline);
    }
    if request
        .expected_engine_generation_id()
        .is_some_and(|expected| expected != response.engine_generation_id)
    {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::GenerationMismatch);
    }
    if response.status == DecodeStatus::GenerationUnavailable {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::GenerationUnavailable);
    }
    if pinned_engine_generation.is_some_and(|pinned| pinned != response.engine_generation_id) {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::GenerationMismatch);
    }
    if response.status == DecodeStatus::NoCandidates {
        let _ = accept_engine_generation(
            pinned_engine_generation,
            Some(response.engine_generation_id),
        );
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::NoCandidates);
    }

    let current = core.candidate_snapshot().cloned();
    if current
        .as_ref()
        .is_some_and(CandidateSnapshot::interaction_locked)
    {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::InteractionLocked);
    }
    if response.status != DecodeStatus::Ready
        || response.candidates.is_empty()
        || response.candidates.len() > usize::from(request.max_candidates())
        || response.consumed_input_bytes == 0
        || usize::from(response.consumed_input_bytes) > request.raw_pinyin().len()
    {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::InvalidPayload);
    }
    let mut ids = BTreeSet::new();
    let mut texts = BTreeSet::new();
    // The thin bridge may keep prefix-compatible candidates visible while the next asynchronous
    // decode is pending. Once a matching Ready response arrives, however, the host list is the
    // authoritative product snapshot. Appending bridge candidates here leaks earlier shorter
    // input into the settled list (for example haidi candidates under haidilao) and bypasses the
    // host's product filtering.
    let mut entries = Vec::with_capacity(response.candidates.len());
    for candidate in &response.candidates {
        let id = CandidateId(candidate.stable_id);
        if !ids.insert(id) || !texts.insert(candidate.text.clone()) {
            return DecodeApplyOutcome::Rejected(DecodeRejectReason::InvalidPayload);
        }
        let Ok(entry) = CandidateEntry::new(
            id,
            candidate.text.clone(),
            Some(request.raw_pinyin().to_owned()),
            usize::from(candidate.consumed_input_bytes),
            CandidateSource::Model,
            candidate.score,
            Some(candidate_diagnostic_annotation(
                request, response, candidate,
            )),
        ) else {
            return DecodeApplyOutcome::Rejected(DecodeRejectReason::InvalidPayload);
        };
        let subtitle = response
            .candidate_subtitles
            .iter()
            .find(|(sid, _)| *sid == candidate.stable_id)
            .map(|(_, sub)| sub.clone());
        entries.push(entry.with_subtitle(subtitle));
    }
    let Some(selected_id) = entries.first().map(CandidateEntry::id) else {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::InvalidPayload);
    };
    let revision = current.as_ref().map_or_else(
        || core.generation().0.max(1),
        |snapshot| snapshot.revision().saturating_add(1),
    );
    let Ok(mut snapshot) = CandidateSnapshot::new(
        request.context_id(),
        request.context_epoch(),
        request.composition_generation(),
        revision,
        entries,
        selected_id,
        0,
        current
            .as_ref()
            .map_or(core.candidate_page_size(), CandidateSnapshot::page_size),
        false,
    ) else {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::InvalidPayload);
    };
    if request.raw_pinyin().len() == 1
        && ime_types::is_pinyin_consonant_initial(request.raw_pinyin().as_bytes()[0])
        && response.resolution == DecodeResolutionKind::Completion
    {
        snapshot = snapshot.as_single_initial_preview();
    }
    if request.raw_pinyin().starts_with('/')
        && response.resolution == DecodeResolutionKind::Completion
    {
        snapshot = snapshot.as_slash_digit_continuation();
    }
    if let Some(preview) = &response.rerank_preview {
        if !snapshot.set_rerank_preview(ime_types::ContextPreview {
            state: if preview.candidates.is_empty() {
                ime_types::ContextPreviewState::Unavailable
            } else {
                ime_types::ContextPreviewState::Ready
            },
            entries: preview
                .candidates
                .iter()
                .zip(&preview.primary_ranks)
                .take(CANDIDATE_PAGE_SIZE)
                .map(|(candidate, rank)| ime_types::ContextPreviewEntry {
                    partial: usize::from(candidate.consumed_input_bytes)
                        < request.raw_pinyin().len(),
                    text: candidate.text.clone(),
                    score: candidate.score,
                    original_rank: usize::from(*rank),
                    consumed_input_bytes: candidate.consumed_input_bytes,
                })
                .collect(),
        }) {
            return DecodeApplyOutcome::Rejected(DecodeRejectReason::InvalidPayload);
        }
    }
    if !core.accept_candidate_snapshot(snapshot) {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::SnapshotRejected);
    }
    core.apply_context_preview(
        request.context_id(),
        request.context_epoch(),
        request.composition_generation(),
        ime_types::ContextPreview {
            state: if response.context_rank_ticket == 0 {
                ime_types::ContextPreviewState::Unavailable
            } else {
                ime_types::ContextPreviewState::Pending
            },
            entries: Vec::new(),
        },
    );
    if !accept_engine_generation(
        pinned_engine_generation,
        Some(response.engine_generation_id),
    ) {
        return DecodeApplyOutcome::Rejected(DecodeRejectReason::GenerationMismatch);
    }
    DecodeApplyOutcome::Accepted
}

fn context_preview_from_response(
    response: &ime_ipc_protocol::ContextRankResponsePayload,
    input_bytes: usize,
) -> ime_types::ContextPreview {
    use ime_ipc_protocol::ContextRankStatus;
    use ime_types::{ContextPreview, ContextPreviewEntry, ContextPreviewState};
    ContextPreview {
        state: match response.status {
            ContextRankStatus::Ready => ContextPreviewState::Ready,
            ContextRankStatus::Pending => ContextPreviewState::Pending,
            ContextRankStatus::Unavailable => ContextPreviewState::Unavailable,
        },
        entries: response
            .result
            .candidates
            .iter()
            .zip(&response.original_ranks)
            .map(|(candidate, original_rank)| ContextPreviewEntry {
                partial: usize::from(candidate.consumed_input_bytes) < input_bytes,
                text: candidate.text.clone(),
                score: candidate.score,
                original_rank: usize::from(*original_rank),
                consumed_input_bytes: candidate.consumed_input_bytes,
            })
            .collect(),
    }
}

fn candidate_diagnostic_annotation(
    request: &EngineDecodeRequest,
    response: &DecodeResponsePayload,
    candidate: &DecodeCandidatePayload,
) -> String {
    let candidate_consumed = usize::from(candidate.consumed_input_bytes);
    let whole_consumed = usize::from(response.consumed_input_bytes);
    let rank = usize::from(candidate.base_rank).saturating_add(1);
    let weight = diagnostic_weight(candidate.score);
    if candidate_consumed < whole_consumed {
        let route = if candidate.text.chars().count() == 1 {
            "单字"
        } else {
            "前缀"
        };
        return format!("{route} {candidate_consumed}/{whole_consumed} #{rank} w{weight}");
    }

    if response.correction != DecodeCorrectionKind::None {
        let start = usize::from(response.correction_start);
        let end = usize::from(response.correction_end);
        let typed = request
            .raw_pinyin()
            .get(start..end)
            .filter(|value| !value.is_empty())
            .unwrap_or("?");
        let corrected = response.corrected_syllable.as_str();
        let route = match response.correction {
            DecodeCorrectionKind::KeyboardNeighbor => "键位",
            DecodeCorrectionKind::MissingLetter if corrected.len() > typed.len() => "漏键",
            DecodeCorrectionKind::MissingLetter if corrected.len() < typed.len() => "多键",
            DecodeCorrectionKind::MissingLetter => "增删",
            DecodeCorrectionKind::FuzzyInitial => "模糊声",
            DecodeCorrectionKind::FuzzyFinal => "模糊韵",
            DecodeCorrectionKind::None => "纠错",
        };
        return format!("{route} {typed}→{corrected} #{rank} w{weight}");
    }

    let route = match response.resolution {
        DecodeResolutionKind::Exact => "精确",
        DecodeResolutionKind::Decoded => "组合",
        DecodeResolutionKind::Completion => "补全",
        DecodeResolutionKind::None => "候选",
    };
    format!("{route} #{rank} w{weight}")
}

fn diagnostic_weight(weight: f32) -> String {
    let magnitude = weight.abs();
    if magnitude >= 100_000.0 || (magnitude > 0.0 && magnitude < 0.01) {
        format!("{weight:.2e}")
    } else {
        format!("{weight:.2}")
    }
}

#[cfg(test)]
fn apply_engine_decode_response(
    core: &mut ImeCore,
    pinned_engine_generation: &mut Option<[u8; 32]>,
    request: &EngineDecodeRequest,
    response: &DecodeResponsePayload,
    total_elapsed: std::time::Duration,
) -> bool {
    apply_engine_decode_response_detailed(
        core,
        pinned_engine_generation,
        request,
        response,
        total_elapsed,
    )
    .accepted()
}

fn accept_engine_generation(pinned: &mut Option<[u8; 32]>, incoming: Option<[u8; 32]>) -> bool {
    let incoming = incoming.unwrap_or([0_u8; 32]);
    match *pinned {
        Some(current) => current == incoming,
        None => {
            *pinned = Some(incoming);
            true
        }
    }
}

fn context_identity(context: &ITfContext) -> Result<ContextId> {
    let identity: IUnknown = context.cast()?;
    Ok(ContextId(Interface::as_raw(&identity) as usize as u64))
}

fn create_display_attribute_atom() -> Result<u32> {
    // SAFETY: TSF activates the service on a COM-initialized thread; no aggregation is used.
    let categories: ITfCategoryMgr = unsafe {
        CoCreateInstance(
            &CLSID_TF_CategoryMgr,
            None::<&IUnknown>,
            CLSCTX_INPROC_SERVER,
        )
    }?;
    // SAFETY: the engineering GUID is static and valid for the call.
    unsafe { categories.RegisterGUID(&crate::identity::DISPLAY_ATTRIBUTE_GUID) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_ipc_protocol::{
        DECODER_SCHEMA_VERSION, DecodeCandidatePayload, LEXICON_SCHEMA_VERSION,
    };
    use ime_types::{DocumentActionKind, Key, KeyEvent, KeyIdentity, Modifiers};

    fn type_raw(core: &mut ImeCore, raw: &str) {
        for (index, character) in raw.chars().enumerate() {
            let outcome = core.handle_key_down(KeyEvent {
                key: Key::Letter(character),
                modifiers: Modifiers::default(),
                identity: KeyIdentity {
                    virtual_key: u16::try_from(index + 1).unwrap(),
                    scan_code: 0,
                },
            });
            assert!(outcome.is_consumed());
        }
    }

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

    fn active_fixture() -> ImeCore {
        let mut core = ImeCore::with_test_fixture();
        core.activate(ContextId(41));
        type_raw(&mut core, "nihao");
        core
    }

    fn settle(
        remembered: &mut DocumentSurroundings,
        composition_start: bool,
        left: Option<&str>,
        right: &str,
    ) -> (Option<String>, String, bool) {
        settle_surroundings(
            remembered,
            composition_start,
            left.map(str::to_owned),
            right.to_owned(),
        )
    }

    #[test]
    fn a_composition_keeps_the_document_text_it_started_with() {
        let mut remembered = DocumentSurroundings::default();
        assert_eq!(
            settle(&mut remembered, true, Some("我整个"), "文档"),
            (Some("我整个".to_owned()), "文档".to_owned(), false)
        );
        // The text store answers with nothing once the composition is live.
        assert_eq!(
            settle(&mut remembered, false, Some(""), ""),
            (Some("我整个".to_owned()), "文档".to_owned(), true)
        );
        // Or refuses the read, or gives only the nearest part of what it gave before.
        assert_eq!(
            settle(&mut remembered, false, None, "文"),
            (Some("我整个".to_owned()), "文档".to_owned(), true)
        );
        assert_eq!(
            settle(&mut remembered, false, Some("个"), "文档"),
            (Some("我整个".to_owned()), "文档".to_owned(), true)
        );
        // The same answer again is no stand-in.
        assert_eq!(
            settle(&mut remembered, false, Some("我整个"), "文档"),
            (Some("我整个".to_owned()), "文档".to_owned(), false)
        );
    }

    #[test]
    fn document_text_that_changed_replaces_what_was_remembered() {
        let mut remembered = DocumentSurroundings::default();
        settle(&mut remembered, true, Some("我整个"), "文档");
        assert_eq!(
            settle(&mut remembered, false, Some("他们的"), "接口"),
            (Some("他们的".to_owned()), "接口".to_owned(), false)
        );
        assert_eq!(
            settle(&mut remembered, false, Some(""), ""),
            (Some("他们的".to_owned()), "接口".to_owned(), true)
        );
        // A longer answer is the fuller reading of the same place.
        assert_eq!(
            settle(&mut remembered, false, Some("给他们的"), "接口文档"),
            (Some("给他们的".to_owned()), "接口文档".to_owned(), false)
        );
    }

    #[test]
    fn the_next_composition_starts_from_what_its_own_read_gave() {
        let mut remembered = DocumentSurroundings::default();
        settle(&mut remembered, true, Some("我整个"), "文档");
        assert_eq!(
            settle(&mut remembered, true, Some(""), ""),
            (Some(String::new()), String::new(), false)
        );
        assert_eq!(
            settle(&mut remembered, false, None, ""),
            (None, String::new(), false)
        );
        // Text first read during the composition is remembered from then on.
        assert_eq!(
            settle(&mut remembered, false, Some("前文"), ""),
            (Some("前文".to_owned()), String::new(), false)
        );
        assert_eq!(
            settle(&mut remembered, false, None, ""),
            (Some("前文".to_owned()), String::new(), true)
        );
    }

    #[test]
    fn text_the_commit_record_stood_in_with_lasts_for_the_composition() {
        let mut record = CommitRecord::default();
        record.observe(0, Some((1, 1)));
        record.action_requested((0, 1));
        record.action_settled((0, 1), Landed::Text("我整个文档"));
        for time in [1, 2] {
            let stamp = KeyStamp {
                virtual_key: 0x25,
                lparam: 1,
                message_time: time,
                from_test: true,
            };
            record.passed_key(PassedKey::Left, stamp, true);
            record.key_released(0x25);
        }
        // The application reads nothing, at the start and while the composition is open.
        let (left, right, _) = record.surroundings_at_start(None, String::new());
        let mut remembered = DocumentSurroundings::default();
        let started = settle_surroundings(&mut remembered, true, left, right);
        assert_eq!(
            started,
            (Some("我整个".to_owned()), "文档".to_owned(), false)
        );
        assert_eq!(
            settle(&mut remembered, false, None, ""),
            (Some("我整个".to_owned()), "文档".to_owned(), true)
        );
    }

    #[test]
    fn the_tally_is_written_in_batches_and_names_no_text() {
        let mut tally = SurroundingsTally::default();
        assert_eq!(tally.take_line(false), None);
        tally.compositions = TALLY_EVERY_COMPOSITIONS - 1;
        tally.left_empty = 7;
        assert_eq!(tally.take_line(true), None);
        tally.compositions += 1;
        let line = tally.take_line(true).unwrap_or_default();
        assert!(line.contains(" compositions=200 left_text=0 left_empty=7 "));
        assert!(line.starts_with("process="));
        assert_eq!(tally.take_line(true), None);
        // Switching the IME off writes whatever is left.
        tally.compositions += 1;
        assert!(tally.take_line(false).is_some());
    }

    #[test]
    fn a_process_is_named_by_its_file_only() {
        assert_eq!(
            process_file_name(r"C:\Program Files\JetBrains\bin\idea64.exe"),
            "idea64.exe"
        );
        assert_eq!(process_file_name(r"D:\工具\微信 助手.EXE"), ".exe");
        assert_eq!(process_file_name(""), "unknown");
    }

    #[test]
    fn delayed_current_completion_preserves_latency_failure_and_all_freshness_guards() {
        let mut core = active_fixture();
        let strict = current_decode_request(&core, Some([7; 32]));
        let mut response = ready_response(&strict, [7; 32]);
        response.elapsed_us = 1_270_000;
        let slow = std::time::Duration::from_millis(1270);
        assert_eq!(
            apply_engine_decode_response_detailed(&mut core, &mut None, &strict, &response, slow),
            DecodeApplyOutcome::Rejected(DecodeRejectReason::Deadline)
        );
        let current = strict.for_interactive_completion();
        assert_eq!(
            apply_engine_decode_response_detailed(
                &mut core,
                &mut Some([8; 32]),
                &current,
                &response,
                slow
            ),
            DecodeApplyOutcome::Rejected(DecodeRejectReason::GenerationMismatch)
        );
        assert_eq!(
            apply_engine_decode_response_detailed(&mut core, &mut None, &current, &response, slow),
            DecodeApplyOutcome::Accepted
        );
        assert_eq!(response.elapsed_us, 1_270_000);
        type_raw(&mut core, "a");
        assert_eq!(
            apply_engine_decode_response_detailed(&mut core, &mut None, &current, &response, slow),
            DecodeApplyOutcome::Rejected(DecodeRejectReason::StaleRequest)
        );
    }

    fn current_decode_request(
        core: &ImeCore,
        expected_engine_generation_id: Option<[u8; 32]>,
    ) -> EngineDecodeRequest {
        EngineDecodeRequest::product_default(
            core.context_id().unwrap(),
            core.context_epoch(),
            core.generation(),
            core.raw(),
            "这个系统使用",
            core.converted_prefix(),
            expected_engine_generation_id,
        )
        .unwrap()
    }

    fn ready_response(
        request: &EngineDecodeRequest,
        generation: [u8; 32],
    ) -> DecodeResponsePayload {
        DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Exact,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: request.context_epoch().0,
            elapsed_us: 100,
            engine_generation_id: generation,
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 5,
            candidates: vec![
                DecodeCandidatePayload {
                    stable_id: 0x9001,
                    text: "您好".to_owned(),
                    score: 9.0,
                    base_rank: 0,
                    consumed_input_bytes: 5,
                },
                DecodeCandidatePayload {
                    stable_id: 0x4e49_0001,
                    text: "你好".to_owned(),
                    score: 8.0,
                    base_rank: 1,
                    consumed_input_bytes: 5,
                },
            ],
            candidate_subtitles: Vec::new(),
        }
    }

    #[test]
    fn layout_refresh_gate_coalesces_and_rejects_stale_tokens() {
        let mut gate = LayoutRefreshGate::default();
        let first = gate.begin().expect("first layout event schedules");
        assert!(
            gate.begin().is_none(),
            "only one edit session may be pending"
        );
        assert!(
            !gate.finish(first + 1),
            "a stale callback cannot clear the slot"
        );
        assert!(gate.is_pending());
        assert!(gate.finish(first));
        assert!(!gate.is_pending());

        let second = gate.begin().expect("slot can be reused after completion");
        assert!(second > first);
        gate.cancel();
        assert!(!gate.finish(second), "a canceled callback remains stale");
        let third = gate.begin().expect("cancel permits a fresh request");
        assert!(third > second);
    }

    #[test]
    fn active_composition_and_candidate_states_retain_one_ui_session() {
        assert!(retain_candidate_ui_for_base_composition(
            ImeState::Composing
        ));
        assert!(!retain_candidate_ui_for_base_composition(
            ImeState::Candidates
        ));
        assert!(!retain_candidate_ui_for_base_composition(ImeState::Idle));
        assert!(!retain_candidate_ui_for_base_composition(ImeState::Faulted));

        assert!(candidate_ui_should_remain_attached(
            ImeState::Composing,
            false
        ));
        assert!(candidate_ui_should_remain_attached(
            ImeState::Composing,
            true
        ));
        assert!(candidate_ui_should_remain_attached(
            ImeState::Candidates,
            true
        ));
        assert!(candidate_ui_should_remain_attached(
            ImeState::Selecting,
            true
        ));
        assert!(!candidate_ui_should_remain_attached(
            ImeState::Candidates,
            false
        ));
        assert!(!candidate_ui_should_remain_attached(ImeState::Idle, true));
    }

    #[test]
    fn candidate_snapshot_coverage_distinguishes_waiting_prefixes_from_full_results() {
        let mut core = ImeCore::new();
        core.activate(ContextId(901));
        type_raw(&mut core, "fencimoxing");
        let snapshot = CandidateSnapshot::new(
            ContextId(901),
            core.context_epoch(),
            core.generation(),
            1,
            vec![
                CandidateEntry::new(
                    CandidateId(1),
                    "分词",
                    None,
                    5,
                    CandidateSource::Model,
                    1.0,
                    None,
                )
                .unwrap(),
                CandidateEntry::new(
                    CandidateId(2),
                    "分词模型",
                    None,
                    "fencimoxing".len(),
                    CandidateSource::Model,
                    0.9,
                    None,
                )
                .unwrap(),
            ],
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap();
        assert_eq!(
            candidate_snapshot_coverage(&snapshot, "fencimoxing".len()),
            CandidateSnapshotCoverage {
                full_candidates: 1,
                partial_candidates: 1,
                maximum_consumed_input_bytes: "fencimoxing".len(),
            }
        );
    }

    #[test]
    fn mixed_ascii_candidate_display_includes_locked_prefix_without_changing_identity() {
        let snapshot = CandidateSnapshot::new(
            ContextId(903),
            ime_types::ContextEpoch(4),
            ime_types::Generation(8),
            12,
            vec![
                CandidateEntry::new(
                    CandidateId(10),
                    "时代",
                    Some("shi dai".to_owned()),
                    "shidai".len(),
                    CandidateSource::Model,
                    2.0,
                    None,
                )
                .unwrap(),
                CandidateEntry::new(
                    CandidateId(11),
                    "世代",
                    Some("shi dai".to_owned()),
                    "shidai".len(),
                    CandidateSource::Model,
                    1.0,
                    None,
                )
                .unwrap(),
            ],
            CandidateId(10),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap();

        let display = candidate_snapshot_for_display(&snapshot, "进入AI").unwrap();
        assert_eq!(display.entries()[0].text(), "进入AI时代");
        assert_eq!(display.entries()[1].text(), "进入AI世代");
        assert_eq!(display.selected_id(), snapshot.selected_id());
        assert_eq!(display.revision(), snapshot.revision());
        assert_eq!(display.entries()[0].consumed_input_bytes(), "shidai".len());
        assert_eq!(snapshot.entries()[0].text(), "时代");
    }

    #[test]
    fn reported_jishi_gb_rows_show_the_trailing_ascii_only_after_whole_input_rows() {
        let snapshot = CandidateSnapshot::new(
            ContextId(904),
            ime_types::ContextEpoch(4),
            ime_types::Generation(9),
            13,
            vec![
                CandidateEntry::new(
                    CandidateId(20),
                    "几十",
                    Some("ji shi".to_owned()),
                    "jishi".len(),
                    CandidateSource::Model,
                    2.0,
                    None,
                )
                .unwrap(),
                CandidateEntry::new(
                    CandidateId(21),
                    "几",
                    Some("ji".to_owned()),
                    "ji".len(),
                    CandidateSource::Model,
                    1.0,
                    None,
                )
                .unwrap(),
            ],
            CandidateId(20),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap();
        let suffix = CandidateSuffix {
            text: "GB",
            whole_input_bytes: "jishi".len(),
        };

        let display = candidate_snapshot_for_output(&snapshot, "", false, suffix, false).unwrap();
        assert_eq!(display.entries()[0].text(), "几十GB");
        assert_eq!(
            display.entries()[1].text(),
            "几",
            "a prefix row is not followed by GB"
        );
        assert_eq!(display.revision(), snapshot.revision());
        assert_eq!(
            snapshot.entries()[0].text(),
            "几十",
            "core keeps the pinyin-only text"
        );

        let traditional =
            candidate_snapshot_for_output(&snapshot, "", false, suffix, true).unwrap();
        assert_eq!(traditional.entries()[0].text(), "幾十GB");
        assert_eq!(
            decode_right_context(&"A".repeat(40)).len(),
            ime_ipc_protocol::MAX_DECODE_RIGHT_CONTEXT_BYTES
        );
    }

    #[test]
    fn traditional_presentation_preserves_paging_previews_and_core_selection() {
        use ime_types::{ContextPreview, ContextPreviewEntry, ContextPreviewState};
        let mut core = ImeCore::new();
        core.activate(ContextId(904));
        type_raw(&mut core, "toufafazhan");
        let mut snapshot = CandidateSnapshot::new(
            ContextId(904),
            core.context_epoch(),
            core.generation(),
            core.candidate_snapshot().unwrap().revision() + 1,
            (0..=CANDIDATE_PAGE_SIZE)
                .map(|index| {
                    let full = index == CANDIDATE_PAGE_SIZE;
                    CandidateEntry::new(
                        CandidateId(if full { 2 } else { 10 + index as u64 }),
                        if full { "头发发展" } else { "头发" },
                        None,
                        if full { 11 } else { 5 },
                        CandidateSource::Model,
                        1.0,
                        None,
                    )
                    .unwrap()
                })
                .collect(),
            CandidateId(2),
            CANDIDATE_PAGE_SIZE,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap();
        let preview = ContextPreview {
            state: ContextPreviewState::Ready,
            entries: vec![ContextPreviewEntry {
                partial: false,
                text: "头发发展".into(),
                score: 1.0,
                original_rank: CANDIDATE_PAGE_SIZE,
                consumed_input_bytes: 12,
            }],
        };
        assert!(snapshot.set_context_preview(preview.clone()));
        assert!(snapshot.set_rerank_preview(preview));
        assert!(core.accept_candidate_snapshot(snapshot.clone()));
        let displayed =
            candidate_snapshot_for_output(&snapshot, "", false, CandidateSuffix::NONE, true)
                .unwrap();
        assert_eq!(displayed.entries()[0].text(), "頭髮");
        assert_eq!(displayed.selected().text(), "頭髮發展");
        assert_eq!(displayed.page_start(), CANDIDATE_PAGE_SIZE);
        assert_eq!(displayed.page_size(), CANDIDATE_PAGE_SIZE);
        assert_eq!(displayed.selected_id(), snapshot.selected_id());
        assert_eq!(displayed.revision(), snapshot.revision());
        assert_eq!(displayed.generation(), snapshot.generation());
        assert_eq!(displayed.entries()[0].consumed_input_bytes(), 5);
        assert_eq!(
            displayed.context_preview().unwrap().entries[0].text,
            "頭髮發展"
        );
        assert_eq!(
            displayed.rerank_preview().unwrap().entries[0].text,
            "頭髮發展"
        );
        assert_eq!(
            candidate_snapshot_for_output(&snapshot, "", false, CandidateSuffix::NONE, false)
                .unwrap(),
            snapshot
        );
        let action = match core
            .finalize_candidate(displayed.selected_id(), displayed.revision())
            .unwrap()
        {
            KeyOutcome::Consumed {
                action: Some(action),
            } => action,
            other => panic!("unexpected selection: {other:?}"),
        };
        assert_eq!(action.selected_candidate_id, Some(CandidateId(2)));
        assert_eq!(
            action.kind,
            DocumentActionKind::Commit {
                text: "头发发展".into()
            }
        );
        assert_eq!(
            crate::output_script::document_action(&action.kind, true),
            DocumentActionKind::Commit {
                text: displayed.selected().text().into()
            }
        );
    }

    #[test]
    fn traditional_partial_selection_preserves_remaining_raw_and_shift_literal() {
        let mut core = ImeCore::new();
        core.activate(ContextId(905));
        type_raw(&mut core, "toufafazhan");
        let snapshot = CandidateSnapshot::new(
            ContextId(905),
            core.context_epoch(),
            core.generation(),
            core.candidate_snapshot().unwrap().revision() + 1,
            vec![
                CandidateEntry::new(
                    CandidateId(3),
                    "头发",
                    None,
                    5,
                    CandidateSource::Model,
                    1.0,
                    None,
                )
                .unwrap(),
            ],
            CandidateId(3),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap();
        assert!(core.accept_candidate_snapshot(snapshot.clone()));
        let action = match core
            .finalize_candidate(CandidateId(3), snapshot.revision())
            .unwrap()
        {
            KeyOutcome::Consumed {
                action: Some(action),
            } => action,
            other => panic!("unexpected partial selection: {other:?}"),
        };
        assert_eq!(core.raw(), "fazhan");
        assert_eq!(core.converted_prefix(), "头发");
        assert_eq!(
            crate::output_script::document_action(&action.kind, true),
            DocumentActionKind::Update {
                preedit: "頭髮fazhan".into()
            }
        );
        let mut raw_core = ImeCore::new();
        raw_core.activate(ContextId(906));
        type_raw(&mut raw_core, "wodaochuyyifen");
        let action = match raw_core.set_input_mode_from_shift(InputMode::Direct) {
            KeyOutcome::Consumed {
                action: Some(action),
            } => action,
            other => panic!("unexpected Shift result: {other:?}"),
        };
        assert_eq!(
            crate::output_script::document_action(&action.kind, true),
            DocumentActionKind::Commit {
                text: "wodaochuyyifen".into()
            }
        );
    }

    #[test]
    fn raw_generation_change_resets_only_a_pending_or_carried_candidate_list() {
        let snapshot = CandidateSnapshot::new(
            ContextId(902),
            ime_types::ContextEpoch(3),
            ime_types::Generation(7),
            11,
            vec![
                CandidateEntry::new(
                    CandidateId(1),
                    "有发现了新闻",
                    Some("youfaxianlexinwen".to_owned()),
                    "youfaxianlexinwen".len(),
                    CandidateSource::Model,
                    1.0,
                    None,
                )
                .unwrap(),
            ],
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap();
        let carried = snapshot.clone().as_carried_prefix();
        let update = DocumentActionKind::Update {
            preedit: "youfaxianlexinwenti".to_owned(),
        };

        assert!(candidate_ui_needs_pending_reset(&update, None, false));
        assert!(candidate_ui_needs_pending_reset(
            &update,
            Some(&carried),
            false
        ));
        assert!(!candidate_ui_needs_pending_reset(
            &update,
            Some(&snapshot),
            false
        ));
        // The raw-pinyin placeholder is an ordinary snapshot, but while the host has not
        // answered it must not replace the painted rows either.
        assert!(candidate_ui_needs_pending_reset(
            &update,
            Some(&snapshot),
            true
        ));
        assert!(!candidate_ui_needs_pending_reset(
            &DocumentActionKind::Commit {
                text: "有发现了新闻".to_owned(),
            },
            Some(&carried),
            true,
        ));
    }

    #[test]
    fn the_waiting_hint_appears_late_and_then_says_how_to_go_on() {
        assert_eq!(waiting_hint_for(None), None);
        assert_eq!(waiting_hint_for(Some(Duration::from_millis(16))), None);
        assert_eq!(waiting_hint_for(Some(Duration::from_millis(299))), None);
        assert_eq!(
            waiting_hint_for(Some(Duration::from_millis(300))),
            Some("等候选…")
        );
        assert_eq!(
            waiting_hint_for(Some(Duration::from_millis(1999))),
            Some("等候选…")
        );
        let help = waiting_hint_for(Some(Duration::from_secs(8))).unwrap();
        assert!(help.starts_with("等候选…"));
        assert!(help.contains("回车") && help.contains("Esc"));
    }

    #[test]
    fn only_candidate_picking_keys_wait_for_the_host() {
        assert!(key_acts_on_candidates(Key::Space));
        assert!(key_acts_on_candidates(Key::Literal("，")));
        assert!(key_acts_on_candidates(Key::Digit(2)));
        assert!(!key_acts_on_candidates(Key::Digit(0)));
        assert!(!key_acts_on_candidates(Key::KeypadDigit(2)));
        assert!(!key_acts_on_candidates(Key::Enter));
        assert!(!key_acts_on_candidates(Key::Letter('a')));
        assert!(!key_acts_on_candidates(Key::Backspace));
    }

    #[test]
    fn composition_pins_the_first_engine_generation_and_rejects_switches() {
        let first = [0x11; 32];
        let second = [0x22; 32];
        let mut pinned = None;
        assert!(accept_engine_generation(&mut pinned, Some(first)));
        assert_eq!(pinned, Some(first));
        assert!(accept_engine_generation(&mut pinned, Some(first)));
        assert!(!accept_engine_generation(&mut pinned, Some(second)));
        assert!(!accept_engine_generation(&mut pinned, None));
    }

    #[test]
    fn legacy_unversioned_engine_is_also_pinned_for_the_composition() {
        let mut pinned = None;
        assert!(accept_engine_generation(&mut pinned, None));
        assert_eq!(pinned, Some([0_u8; 32]));
        assert!(accept_engine_generation(&mut pinned, None));
        assert!(!accept_engine_generation(&mut pinned, Some([0x33; 32])));
    }

    #[test]
    fn m071c_engine_decode_replaces_the_unlocked_bridge_snapshot() {
        let mut core = active_fixture();
        let request = current_decode_request(&core, None);
        let generation = [0x44; 32];
        let response = ready_response(&request, generation);
        let mut pinned = None;

        assert!(apply_engine_decode_response(
            &mut core,
            &mut pinned,
            &request,
            &response,
            std::time::Duration::from_millis(1),
        ));
        let snapshot = core.candidate_snapshot().expect("enhanced candidates");
        assert_eq!(snapshot.entries()[0].text(), "您好");
        assert_eq!(snapshot.entries()[0].source(), CandidateSource::Model);
        assert_eq!(snapshot.entries()[1].text(), "你好");
        assert_eq!(
            snapshot
                .entries()
                .iter()
                .filter(|entry| entry.text() == "你好")
                .count(),
            1
        );
        assert_eq!(snapshot.entries().len(), response.candidates.len());
        assert!(
            snapshot
                .entries()
                .iter()
                .all(|entry| entry.source() == CandidateSource::Model)
        );
        assert_eq!(pinned, Some(generation));
    }

    #[test]
    fn matching_full_decode_drops_prefix_candidates_kept_only_while_pending() {
        let mut core = ImeCore::new();
        core.activate(ContextId(84));
        type_raw(&mut core, "haidi");
        let entries = vec![
            CandidateEntry::new(
                CandidateId(0x8401),
                "海底",
                Some("hai di".to_owned()),
                5,
                CandidateSource::Model,
                2.0,
                None,
            )
            .unwrap(),
            CandidateEntry::new(
                CandidateId(0x8402),
                "还低",
                Some("hai di".to_owned()),
                5,
                CandidateSource::Model,
                1.0,
                None,
            )
            .unwrap(),
        ];
        let prefix_snapshot = CandidateSnapshot::new(
            ContextId(84),
            core.context_epoch(),
            core.generation(),
            core.candidate_snapshot()
                .unwrap()
                .revision()
                .saturating_add(1),
            entries,
            CandidateId(0x8401),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .unwrap();
        assert!(core.accept_candidate_snapshot(prefix_snapshot));

        type_raw(&mut core, "lao");
        assert_eq!(core.raw(), "haidilao");
        assert!(
            core.candidate_snapshot()
                .unwrap()
                .entries()
                .iter()
                .any(|entry| entry.text() == "还低"),
            "the bridge may retain a compatible prefix only while the host result is pending"
        );

        let request = current_decode_request(&core, None);
        let generation = [0x84; 32];
        let response = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Exact,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: request.context_epoch().0,
            elapsed_us: 100,
            engine_generation_id: generation,
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 8,
            candidates: vec![
                DecodeCandidatePayload {
                    stable_id: 0x8410,
                    text: "海底捞".to_owned(),
                    score: 10.0,
                    base_rank: 0,
                    consumed_input_bytes: 8,
                },
                DecodeCandidatePayload {
                    stable_id: 0x8411,
                    text: "海".to_owned(),
                    score: 9.0,
                    base_rank: 1,
                    consumed_input_bytes: 3,
                },
            ],
            candidate_subtitles: Vec::new(),
        };
        let mut pinned = None;
        assert!(apply_engine_decode_response(
            &mut core,
            &mut pinned,
            &request,
            &response,
            std::time::Duration::from_millis(1),
        ));
        let visible = core
            .candidate_snapshot()
            .unwrap()
            .entries()
            .iter()
            .map(CandidateEntry::text)
            .collect::<Vec<_>>();
        assert_eq!(visible, vec!["海底捞", "海"]);
        assert_eq!(pinned, Some(generation));
    }

    #[test]
    fn engine_diagnostic_annotations_separate_whole_correction_from_partial_route() {
        let mut core = active_fixture();
        let request = current_decode_request(&core, None);
        let generation = [0x45; 32];
        let response = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Exact,
            correction: DecodeCorrectionKind::KeyboardNeighbor,
            correction_start: 2,
            correction_end: 5,
            corrected_syllable: "hao".to_owned(),
            context_epoch: request.context_epoch().0,
            elapsed_us: 100,
            engine_generation_id: generation,
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 5,
            candidates: vec![
                DecodeCandidatePayload {
                    stable_id: 0x9101,
                    text: "您好".to_owned(),
                    score: 9.0,
                    base_rank: 0,
                    consumed_input_bytes: 5,
                },
                DecodeCandidatePayload {
                    stable_id: 0x9102,
                    text: "你".to_owned(),
                    score: 8.0,
                    base_rank: 1,
                    consumed_input_bytes: 2,
                },
            ],
            candidate_subtitles: Vec::new(),
        };
        let mut pinned = None;
        assert!(apply_engine_decode_response(
            &mut core,
            &mut pinned,
            &request,
            &response,
            std::time::Duration::from_millis(1),
        ));
        let snapshot = core.candidate_snapshot().expect("corrected snapshot");
        assert_eq!(
            snapshot.entries()[0].annotation(),
            Some("键位 hao→hao #1 w9.00")
        );
        let partial = snapshot
            .entries()
            .iter()
            .find(|entry| entry.text() == "你")
            .expect("partial character");
        assert_eq!(partial.consumed_input_bytes(), 2);
        assert_eq!(partial.annotation(), Some("单字 2/5 #2 w8.00"));
        assert!(!partial.annotation().unwrap().contains("键位"));
    }

    #[test]
    fn reported_hoxuancide_annotation_exposes_weighted_edit_route() {
        let request = EngineDecodeRequest::product_default(
            ContextId(92),
            ime_types::ContextEpoch(3),
            ime_types::Generation(4),
            "hoxuancide",
            "可以，加上吧，另外",
            "",
            None,
        )
        .expect("weighted-edit request");
        let candidate = DecodeCandidatePayload {
            stable_id: 0x9201,
            text: "候选词的".to_owned(),
            score: 18.319_035,
            base_rank: 0,
            consumed_input_bytes: 10,
        };
        let response = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Decoded,
            correction: DecodeCorrectionKind::MissingLetter,
            correction_start: 0,
            correction_end: 2,
            corrected_syllable: "hou".to_owned(),
            context_epoch: request.context_epoch().0,
            elapsed_us: 100,
            engine_generation_id: [0x92; 32],
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 10,
            candidates: vec![candidate.clone()],
            candidate_subtitles: Vec::new(),
        };

        let annotation = candidate_diagnostic_annotation(&request, &response, &candidate);
        assert_eq!(annotation, "漏键 ho→hou #1 w18.32");
        assert!(annotation.encode_utf16().count() <= ime_types::MAX_CANDIDATE_ANNOTATION_UTF16);
    }

    #[test]
    fn m071c_engine_decode_rejects_stale_or_interaction_locked_results() {
        let generation = [0x55; 32];

        let mut stale = active_fixture();
        let stale_request = current_decode_request(&stale, None);
        let stale_response = ready_response(&stale_request, generation);
        assert!(
            stale
                .handle_key_down(key(Key::Letter('x'), 90))
                .is_consumed()
        );
        let mut stale_pin = None;
        assert!(!apply_engine_decode_response(
            &mut stale,
            &mut stale_pin,
            &stale_request,
            &stale_response,
            std::time::Duration::from_millis(1),
        ));
        assert_eq!(stale_pin, None);

        let mut locked = active_fixture();
        let locked_request = current_decode_request(&locked, None);
        let locked_response = ready_response(&locked_request, generation);
        let local = locked.candidate_snapshot().unwrap().clone();
        assert!(locked.select_candidate(local.selected_id(), local.revision()));
        let locked_snapshot = locked.candidate_snapshot().unwrap().clone();
        let mut locked_pin = None;
        assert!(!apply_engine_decode_response(
            &mut locked,
            &mut locked_pin,
            &locked_request,
            &locked_response,
            std::time::Duration::from_millis(1),
        ));
        assert_eq!(locked.candidate_snapshot(), Some(&locked_snapshot));
        assert_eq!(locked_pin, None);
    }

    #[test]
    fn m071c_generation_unavailable_preserves_raw_bridge_semantics() {
        let mut core = ImeCore::new();
        core.activate(ContextId(42));
        type_raw(&mut core, "nihao");
        let pinned_generation = [0x66; 32];
        let unavailable_generation = [0x77; 32];
        let request = current_decode_request(&core, Some(pinned_generation));
        let fallback = core.candidate_snapshot().expect("raw bridge fallback");
        assert_eq!(fallback.entries()[0].text(), "nihao");
        assert_eq!(fallback.entries()[0].source(), CandidateSource::Fallback);
        let unavailable = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::GenerationUnavailable,
            resolution: DecodeResolutionKind::None,
            correction: DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: request.context_epoch().0,
            elapsed_us: 10,
            engine_generation_id: unavailable_generation,
            lexicon_schema: LEXICON_SCHEMA_VERSION,
            decoder_schema: DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 0,
            candidates: Vec::new(),
            candidate_subtitles: Vec::new(),
        };
        let mut pinned = Some(pinned_generation);
        assert!(!apply_engine_decode_response(
            &mut core,
            &mut pinned,
            &request,
            &unavailable,
            std::time::Duration::from_millis(1),
        ));
        let fallback = core
            .candidate_snapshot()
            .expect("generation failure keeps raw fallback");
        assert_eq!(fallback.entries()[0].text(), "nihao");
        assert_eq!(fallback.entries()[0].source(), CandidateSource::Fallback);
        assert_eq!(pinned, Some(pinned_generation));

        let committed = core.handle_key_down(key(Key::Space, 32));
        let ime_types::KeyOutcome::Consumed {
            action: Some(action),
        } = committed
        else {
            panic!("Space must commit the raw bridge composition");
        };
        assert_eq!(
            action.kind,
            DocumentActionKind::Commit {
                text: "nihao".to_owned()
            }
        );
        assert_eq!(
            core.handle_key_down(key(Key::Space, 33)),
            ime_types::KeyOutcome::PassedThrough
        );

        let mut editing = ImeCore::new();
        editing.activate(ContextId(43));
        type_raw(&mut editing, "nihao");
        let editing_request = current_decode_request(&editing, Some(pinned_generation));
        let editing_unavailable = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            context_epoch: editing_request.context_epoch().0,
            ..unavailable
        };
        let mut editing_pin = Some(pinned_generation);
        assert!(!apply_engine_decode_response(
            &mut editing,
            &mut editing_pin,
            &editing_request,
            &editing_unavailable,
            std::time::Duration::from_millis(1),
        ));
        assert!(
            editing
                .handle_key_down(key(Key::Backspace, 8))
                .is_consumed()
        );
        assert_eq!(editing.raw(), "niha");
        assert!(editing.handle_key_down(key(Key::Escape, 27)).is_consumed());
        assert!(editing.raw().is_empty());
    }

    #[test]
    fn ordinary_key_error_is_not_a_fatal_service_fault() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let service = TextService::new();
        let eaten = service.key_boundary(|| Err(Error::from_hresult(E_FAIL)))?;
        assert!(!eaten.as_bool());
        assert!(!service.is_fatal_inert());
        Ok(())
    }

    /// A punctuation key-down as a host would deliver it, with no modifier held.
    fn decoded(service: &TextService, virtual_key: u16, time: isize) -> Key {
        let lparam = LPARAM(1 | (time << 16));
        service
            .decode_key_down(WPARAM(usize::from(virtual_key)), lparam, true)
            .key
    }

    #[test]
    fn separator_keys_stay_half_width_only_right_after_a_digit() {
        let _counter_guard = crate::counter::test_counter_guard();
        let service = TextService::new();
        const PERIOD: u16 = 0xbe;
        const SLASH: u16 = 0xbf;
        const BACKSLASH: u16 = 0xdc;
        const COMMA: u16 = 0xbc;
        {
            let mut state = service.state.borrow_mut();
            state.core = ImeCore::with_test_fixture();
            state.core.activate(ContextId(7));
        }
        // Nothing typed yet: `.` and `\` give Chinese marks, while `/` opens slash symbol mode.
        assert_eq!(decoded(&service, PERIOD, 1), Key::Literal("。"));
        assert_eq!(decoded(&service, BACKSLASH, 2), Key::Literal("、"));
        assert_eq!(decoded(&service, SLASH, 3), Key::SlashLeader);

        // A composition that ends with a typed digit: A1.
        {
            let mut state = service.state.borrow_mut();
            assert!(
                state
                    .core
                    .handle_key_down(key(Key::Letter('A'), 0x41))
                    .is_consumed()
            );
            assert!(
                state
                    .core
                    .handle_key_down(key(Key::Digit(1), 0x31))
                    .is_consumed()
            );
        }
        assert_eq!(decoded(&service, PERIOD, 4), Key::Literal("."));
        assert_eq!(decoded(&service, SLASH, 5), Key::Literal("/"));
        assert_eq!(
            decoded(&service, COMMA, 6),
            Key::Literal("，"),
            "commas stay Chinese"
        );

        // Pinyin at the end: the composition no longer ends with a digit, and `/` is normal `、`.
        {
            let mut state = service.state.borrow_mut();
            type_raw(&mut state.core, "ni");
        }
        assert_eq!(decoded(&service, PERIOD, 7), Key::Literal("。"));
        assert_eq!(decoded(&service, SLASH, 8), Key::Literal("、"));
    }

    #[test]
    fn slash_composition_maps_hyphen_on_page_one_and_preserves_paging_on_page_two() {
        let _counter_guard = crate::counter::test_counter_guard();
        let service = TextService::new();
        const SLASH: u16 = 0xbf;
        const MINUS: u16 = 0xbd;
        {
            let mut state = service.state.borrow_mut();
            state.core = ImeCore::with_test_fixture();
            state.core.activate(ContextId(8));
            assert!(
                state
                    .core
                    .handle_key_down(key(Key::SlashLeader, SLASH))
                    .is_consumed()
            );
            assert!(state.core.handle_key_down(key(Key::Letter('x'), 0x58)).is_consumed());
        }
        assert_eq!(
            decoded(&service, MINUS, 1),
            Key::Literal("-"),
            "page 1 hyphen extends custom slash code instead of paging"
        );
        {
            let mut state = service.state.borrow_mut();
            let entries: Vec<_> = ["α", "β", "γ", "δ", "ε", "ζ"]
                .into_iter()
                .enumerate()
                .map(|(i, s)| {
                    CandidateEntry::new(
                        CandidateId(u64::try_from(i + 1).unwrap()),
                        s,
                        None,
                        2,
                        CandidateSource::Model,
                        10.0 - i as f32,
                        None,
                    )
                    .unwrap()
                })
                .collect();
            let next_revision = state
                .core
                .candidate_snapshot()
                .map_or(1, |s| s.revision().saturating_add(1));
            let mut snap = CandidateSnapshot::new(
                ContextId(8),
                state.core.context_epoch(),
                state.core.generation(),
                next_revision,
                entries,
                CandidateId(1),
                0,
                5,
                false,
            )
            .unwrap();
            assert!(snap.move_page(1));
            assert!(snap.page_start() > 0);
            assert!(state.core.accept_candidate_snapshot(snap));
        }
        assert_eq!(
            decoded(&service, MINUS, 2),
            Key::PageUp,
            "page 2+ hyphen pages back up inside slash category lists"
        );
    }

    #[test]
    fn a_switch_turns_the_ime_off_only_once_a_compartment_says_so() {
        let _counter_guard = crate::counter::test_counter_guard();
        let service = TextService::new();
        assert!(!service.keyboard_is_off());
        service.state.borrow_mut().keyboard_switches = KeyboardSwitches {
            closed: true,
            ..KeyboardSwitches::default()
        };
        assert!(service.keyboard_is_off());
        // With no compartment to read, the IME is on: an application that never set them did not
        // turn it off.
        assert!(!service.keyboard_switches_for_test().off());
    }

    #[test]
    fn the_first_document_focus_is_noted_once() {
        let _counter_guard = crate::counter::test_counter_guard();
        let service = TextService::new();
        assert!(!service.state.borrow().focus_seen);
        // With no compartment (no thread manager here) there is nothing to open; the focus is
        // still the first one, so a later close is not undone.
        service.note_document_focus();
        assert!(service.state.borrow().focus_seen);
        service.note_document_focus();
        assert!(service.state.borrow().focus_seen);
    }

    #[test]
    fn a_shift_tap_while_closed_is_watched_and_opens_in_chinese() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT;
        let _counter_guard = crate::counter::test_counter_guard();
        let owner = ComObject::new(TextService::new());
        let service: &TextService = &owner;
        service.input_settings.set_mode(InputMode::Direct);
        let closed = KeyboardSwitches {
            closed: true,
            ..KeyboardSwitches::default()
        };
        service.state.borrow_mut().keyboard_switches = closed;
        let shift = KeyEvent {
            identity: KeyIdentity {
                virtual_key: VK_SHIFT.0,
                scan_code: 0x2A,
            },
            ..key(Key::Other, VK_SHIFT.0)
        };
        // Down and up as one quick, lone press; the key itself still goes to the application.
        // Inject deterministic timestamps and HeldKeys snapshots so the test does not depend on
        // live host keyboard/mouse state or thread scheduling jitter.
        let down_at = Instant::now();
        let up_at = down_at + Duration::from_millis(50);
        let clear = crate::key::HeldKeys::default();
        service.observe_key_while_off_with_stroke(closed, shift, || {
            ShiftStroke::from_lparam(LPARAM(0x002A_0001), down_at, clear)
        });
        assert!(service.finish_shift_press_with_stroke(VK_SHIFT.0, true, || {
            ShiftStroke::from_lparam(LPARAM(0xC02A_0001_u32 as isize), up_at, clear)
        }));
        // With no compartment to write (no thread manager here), the tap still means 中.
        service.apply_shift_tap(closed.shift_tap_effect(), owner.clone(), None);
        assert_eq!(service.input_settings.mode(), InputMode::Chinese);
        assert_eq!(service.state.borrow().core.input_mode(), InputMode::Chinese);

        // With another key or mouse button held in the snapshot, Shift is not treated as a lone tap.
        let held_other = crate::key::HeldKeys {
            other_key: true,
            mouse_button: false,
        };
        service.observe_key_while_off_with_stroke(closed, shift, || {
            ShiftStroke::from_lparam(LPARAM(0x002A_0001), down_at, held_other)
        });
        assert!(!service.finish_shift_press_with_stroke(VK_SHIFT.0, true, || {
            ShiftStroke::from_lparam(LPARAM(0xC02A_0001_u32 as isize), up_at, clear)
        }));

        // In a context that takes no keyboard input the press is not even watched.
        let blank = KeyboardSwitches {
            closed: true,
            empty: true,
            ..KeyboardSwitches::default()
        };
        service.observe_key_while_off_with_stroke(blank, shift, || {
            ShiftStroke::from_lparam(LPARAM(0x002A_0001), down_at, clear)
        });
        assert!(!service.finish_shift_press_with_stroke(VK_SHIFT.0, true, || {
            ShiftStroke::from_lparam(LPARAM(0xC02A_0001_u32 as isize), up_at, clear)
        }));
    }

    #[test]
    fn key_panic_enters_inert_and_passes_the_key_through() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let service = TextService::new();
        let eaten = service.key_boundary(|| panic!("injected test panic"))?;
        assert!(!eaten.as_bool());
        assert!(service.is_fatal_inert());
        assert_eq!(service.state.borrow().core.state(), ImeState::Inert);
        Ok(())
    }

    #[test]
    fn half_width_apostrophe_acts_as_separator_only_in_active_or_queued_pinyin() {
        use windows::Win32::UI::Input::KeyboardAndMouse::VK_OEM_7;
        let _counter_guard = crate::counter::test_counter_guard();
        let service = TextService::new();
        assert!(!service.input_settings.toggle_full_width_punctuation());
        {
            let mut state = service.state.borrow_mut();
            state.core = ImeCore::new();
            state.core.activate(ContextId(88));
        }
        // Half-width idle: `VK_OEM_7` passes through as `Key::Other`.
        assert_eq!(decoded(&service, VK_OEM_7.0, 1), Key::Other);

        // Open pinyin `xian`: `VK_OEM_7` becomes the syllable separator.
        {
            let mut state = service.state.borrow_mut();
            for (ch, vk) in [('x', 0x58), ('i', 0x49), ('a', 0x41), ('n', 0x4e)] {
                assert!(state.core.handle_key_down(key(Key::Letter(ch), vk)).is_consumed());
            }
        }
        assert_eq!(decoded(&service, VK_OEM_7.0, 2), Key::Literal("'"));

        // Queue `<Space>` while awaiting host: `VK_OEM_7` right after `<Space>` must NOT become
        // `Key::Literal("'")` (which would replay as full-width `‘` in half-width mode).
        {
            let mut state = service.state.borrow_mut();
            assert!(state.core.handle_key_down(key(Key::Space, 0x20)).is_consumed());
            assert!(state.core.has_queued_keys());
        }
        assert_eq!(decoded(&service, VK_OEM_7.0, 3), Key::Other);

        // Once lowercase pinyin letters follow in the queue, `VK_OEM_7` is a separator again.
        {
            let mut state = service.state.borrow_mut();
            assert!(state.core.handle_key_down(key(Key::Letter('g'), 0x47)).is_consumed());
        }
        assert_eq!(decoded(&service, VK_OEM_7.0, 4), Key::Literal("'"));
    }

    #[test]
    fn desktop_next_word_prediction_tab_commits_top1_and_digits_pass_through() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LMENU, VK_MENU, VK_TAB};
        let _counter_guard = crate::counter::test_counter_guard();

        let with_mods = |k: Key, vk: u16, shift: bool, alt: bool, control: bool| KeyEvent {
            key: k,
            modifiers: ime_types::Modifiers {
                control,
                alt,
                windows: false,
                shift,
            },
            identity: ime_types::KeyIdentity {
                virtual_key: vk,
                scan_code: 0,
            },
        };

        // Unmodified Tab commits Top-1 (`slot 0`), whereas Shift+Tab dismisses and passes through.
        assert_eq!(
            classify_prediction_key(1, false, key(Key::Other, VK_TAB.0)),
            PredictionKeyDecision::CommitPageSlot(0)
        );
        assert_eq!(
            classify_prediction_key(0, false, key(Key::Other, VK_TAB.0)),
            PredictionKeyDecision::DismissAndPassThrough { keep_chain: false }
        );
        assert_eq!(
            classify_prediction_key(1, false, with_mods(Key::Other, VK_TAB.0, true, false, false)),
            PredictionKeyDecision::DismissAndPassThrough { keep_chain: false }
        );

        // Lone modifier keys do not dismiss the popup prematurely.
        assert_eq!(
            classify_prediction_key(1, false, with_mods(Key::Other, VK_MENU.0, false, true, false)),
            PredictionKeyDecision::IgnoreModifier
        );
        assert_eq!(
            classify_prediction_key(
                1,
                false,
                with_mods(Key::Other, VK_LMENU.0, false, true, false)
            ),
            PredictionKeyDecision::IgnoreModifier
        );

        // Alt + digits now dismiss and pass through (single-candidate UX).
        assert_eq!(
            classify_prediction_key(1, false, with_mods(Key::Digit(1), 0x31, false, true, false)),
            PredictionKeyDecision::DismissAndPassThrough { keep_chain: false }
        );
        assert_eq!(
            classify_prediction_key(1, false, with_mods(Key::Digit(2), 0x32, false, true, false)),
            PredictionKeyDecision::DismissAndPassThrough { keep_chain: false }
        );
        assert_eq!(
            classify_prediction_key(1, false, with_mods(Key::Digit(2), 0x32, false, true, true)),
            PredictionKeyDecision::DismissAndPassThrough { keep_chain: false }
        );

        // Bare digits 0-9, Numpad digits, paging keys, Space (for normal next-word), Enter,
        // arrows, and punctuation all dismiss and pass through cleanly (never hijacking "做3D或2D").
        for ev in [
            key(Key::Digit(0), 0x30),
            key(Key::Digit(1), 0x31),
            key(Key::Digit(2), 0x32),
            key(Key::Digit(3), 0x33),
            key(Key::Digit(4), 0x34),
            key(Key::Digit(9), 0x39),
            key(Key::KeypadDigit(1), 0x61),
            key(Key::KeypadDigit(2), 0x62),
            key(Key::PageUp, 0x21),
            key(Key::PageDown, 0x22),
            key(Key::Space, 0x20),
            key(Key::Enter, 0x0D),
            key(Key::ArrowUp, 0x26),
            key(Key::ArrowDown, 0x28),
            key(Key::Literal("。"), 0xBE),
            with_mods(Key::Literal("《"), 0xBC, true, false, false),
        ] {
            assert_eq!(
                classify_prediction_key(3, false, ev),
                PredictionKeyDecision::DismissAndPassThrough { keep_chain: false },
                "key {ev:?} must dismiss and pass through cleanly"
            );
        }

        // Classics continuation (`space_commits = true`) accepts unmodified Space and Tab, while
        // keeping modified Space (Shift/Ctrl/Alt+Space), digits, and Enter passing through.
        assert_eq!(
            classify_prediction_key(1, true, key(Key::Space, 0x20)),
            PredictionKeyDecision::CommitPageSlot(0)
        );
        assert_eq!(
            classify_prediction_key(1, true, key(Key::Other, VK_TAB.0)),
            PredictionKeyDecision::CommitPageSlot(0)
        );
        assert_eq!(
            classify_prediction_key(0, true, key(Key::Space, 0x20)),
            PredictionKeyDecision::DismissAndPassThrough { keep_chain: false }
        );
        for ev in [
            with_mods(Key::Space, 0x20, true, false, false),
            with_mods(Key::Space, 0x20, false, true, false),
            with_mods(Key::Space, 0x20, false, false, true),
            key(Key::Enter, 0x0D),
            key(Key::Digit(1), 0x31),
        ] {
            assert_eq!(
                classify_prediction_key(1, true, ev),
                PredictionKeyDecision::DismissAndPassThrough { keep_chain: false },
                "classics key {ev:?} must dismiss and pass through"
            );
        }

        // Unshifted comma and semicolon preserve the prediction chain for Flow B continuation.
        for comma_ev in [key(Key::Literal("，"), 0xBC), key(Key::Literal("；"), 0xBA)] {
            assert_eq!(
                classify_prediction_key(3, false, comma_ev),
                PredictionKeyDecision::DismissAndPassThrough { keep_chain: true }
            );
            assert_eq!(
                classify_prediction_key(3, true, comma_ev),
                PredictionKeyDecision::DismissAndPassThrough { keep_chain: true }
            );
        }

        // Lowercase pinyin letter keeps the contiguous word chain alive for bigram learning.
        assert_eq!(
            classify_prediction_key(3, false, key(Key::Letter('a'), 0x41)),
            PredictionKeyDecision::DismissAndPassThrough { keep_chain: true }
        );
        assert_eq!(
            classify_prediction_key(3, true, key(Key::Letter('a'), 0x41)),
            PredictionKeyDecision::DismissAndPassThrough { keep_chain: true }
        );
        // Esc consumes and closes.
        assert_eq!(
            classify_prediction_key(3, false, key(Key::Escape, 0x1B)),
            PredictionKeyDecision::DismissConsumed
        );
        assert_eq!(
            classify_prediction_key(3, true, key(Key::Escape, 0x1B)),
            PredictionKeyDecision::DismissConsumed
        );

        // Chromium/Electron post-commit OnEndEdit echo tolerance vs touchpad tap / external edit:
        let t0 = Instant::now();
        let rich_origin = PredictionOriginGuard::from_commit(t0, Some("静夜思\n"), "床前明月光，");
        let term_origin = PredictionOriginGuard::from_commit(t0, None, "床前明月光，");
        let matching_probe = PredictionEndEditProbe {
            selection_collapsed: true,
            left_text: Some("静夜思\n床前明月光，".to_owned()),
            right_non_empty: false,
        };
        // Benign DOM sync echo within grace window preserves prediction.
        assert!(should_suppress_prediction_end_edit(
            Some(&rich_origin),
            t0 + Duration::from_millis(25),
            false,
            Some(&matching_probe),
        ));
        assert!(should_suppress_prediction_end_edit(
            Some(&rich_origin),
            t0 + PREDICTION_ORIGIN_EDIT_GRACE,
            false,
            Some(&matching_probe),
        ));
        // Transitory/xterm.js hidden `<textarea>` emptied after `compositionend` preserves prediction.
        let xterm_empty_probe = PredictionEndEditProbe {
            selection_collapsed: true,
            left_text: Some(String::new()),
            right_non_empty: false,
        };
        assert!(should_suppress_prediction_end_edit(
            Some(&term_origin),
            t0 + Duration::from_millis(15),
            false,
            Some(&xterm_empty_probe),
        ));
        // Transient unreadable selection probe during sync preserves prediction within grace window.
        assert!(should_suppress_prediction_end_edit(
            Some(&rich_origin),
            t0 + Duration::from_millis(10),
            false,
            None,
        ));
        // Laptop touchpad tap-to-click (`held_mouse == false`) moving caret inside document dismisses!
        let tapped_mid_probe = PredictionEndEditProbe {
            selection_collapsed: true,
            left_text: Some("静夜思\n床前".to_owned()),
            right_non_empty: true,
        };
        assert!(!should_suppress_prediction_end_edit(
            Some(&rich_origin),
            t0 + Duration::from_millis(30),
            false,
            Some(&tapped_mid_probe),
        ));
        // Touchpad tap to offset 0 of non-empty document (`left == ""`, `right_non_empty == true`) dismisses!
        let tapped_start_probe = PredictionEndEditProbe {
            selection_collapsed: true,
            left_text: Some(String::new()),
            right_non_empty: true,
        };
        assert!(!should_suppress_prediction_end_edit(
            Some(&term_origin),
            t0 + Duration::from_millis(30),
            false,
            Some(&tapped_start_probe),
        ));
        // Host app clearing/submitting a previously non-empty input box dismisses immediately!
        assert!(!should_suppress_prediction_end_edit(
            Some(&rich_origin),
            t0 + Duration::from_millis(30),
            false,
            Some(&xterm_empty_probe),
        ));
        // Non-collapsed selection (autocomplete highlight or selection range) dismisses immediately!
        let range_selected_probe = PredictionEndEditProbe {
            selection_collapsed: false,
            left_text: Some("静夜思\n床前明月光，".to_owned()),
            right_non_empty: false,
        };
        assert!(!should_suppress_prediction_end_edit(
            Some(&rich_origin),
            t0 + Duration::from_millis(10),
            false,
            Some(&range_selected_probe),
        ));
        // Expired grace window, held mouse button, or absent origin dismisses immediately.
        assert!(!should_suppress_prediction_end_edit(
            Some(&rich_origin),
            t0 + PREDICTION_ORIGIN_EDIT_GRACE + Duration::from_millis(1),
            false,
            Some(&matching_probe),
        ));
        assert!(!should_suppress_prediction_end_edit(
            Some(&rich_origin),
            t0 + Duration::from_millis(5),
            true,
            Some(&matching_probe),
        ));
        assert!(!should_suppress_prediction_end_edit(
            None,
            t0,
            false,
            Some(&matching_probe),
        ));

        // Traditional Chinese exact document text matches without lossy S2T->T2S round-trips
        // (e.g. `着` -> `著` where T2S preserves `著`).
        let trad_origin = PredictionOriginGuard::from_commit(t0, Some("看著"), "山重水復疑無路，");
        let trad_probe = PredictionEndEditProbe {
            selection_collapsed: true,
            left_text: Some("看著山重水復疑無路，".to_owned()),
            right_non_empty: false,
        };
        assert!(should_suppress_prediction_end_edit(
            Some(&trad_origin),
            t0 + Duration::from_millis(20),
            false,
            Some(&trad_probe),
        ));

        // Cached fallback anchor expires cleanly after LAST_VALID_ANCHOR_TTL.
        let sample_rect = RECT {
            left: 100,
            top: 200,
            right: 102,
            bottom: 220,
        };
        assert_eq!(
            fresh_last_valid_anchor(Some((sample_rect, None, t0)), t0 + LAST_VALID_ANCHOR_TTL),
            Some((sample_rect, None))
        );
        assert_eq!(
            fresh_last_valid_anchor(
                Some((sample_rect, None, t0)),
                t0 + LAST_VALID_ANCHOR_TTL + Duration::from_millis(1)
            ),
            None
        );

        // Flow A terminal fallback preserves chain_prev2 without duplicating prev1, while Flow B
        // combines chain_prev2 + prev1 + punctuation.
        assert_eq!(
            assemble_classics_left_context(None, true, "", "床前明月光", "床前明月光，"),
            "床前明月光，"
        );
        assert_eq!(
            assemble_classics_left_context(None, true, "床前", "明月光", "明月光，"),
            "床前明月光，"
        );
        assert_eq!(
            assemble_classics_left_context(None, false, "床前", "明月光", "，"),
            "床前明月光，"
        );
        assert_eq!(
            assemble_classics_left_context(Some("靜夜思\n床前"), true, "", "明月光", "明月光，"),
            "静夜思\n床前明月光，"
        );

        // Detaching context clears any stale prediction_eaten_vk left before key-up.
        let service = TextService::new();
        service.prediction_eaten_vk.set(Some(VK_TAB.0));
        service.detach_context();
        assert_eq!(service.prediction_eaten_vk.get(), None);

        // ImeCore::insert_predicted_text produces atomic DocumentActionKind::Insert from Idle.
        let mut core = ImeCore::new();
        core.activate(ContextId(77));
        let act = core.insert_predicted_text("输入法").expect("insert action");
        assert_eq!(
            act.kind,
            DocumentActionKind::Insert {
                text: "输入法".to_owned()
            }
        );
        assert_eq!(core.state(), ImeState::Idle);
    }

    #[test]
    fn lone_consonant_tip_decode_marks_preview_and_maps_code_operators() {
        let _counter_guard = crate::counter::test_counter_guard();
        let mut core = ImeCore::new();
        core.activate(ContextId(88));
        type_raw(&mut core, "c");
        let request = current_decode_request(&core, None);
        let mut response = ready_response(&request, [7; 32]);
        response.resolution = DecodeResolutionKind::Completion;
        response.candidates = vec![
            DecodeCandidatePayload {
                stable_id: 11,
                text: "次".to_owned(),
                score: -4.0,
                base_rank: 0,
                consumed_input_bytes: 1,
            },
            DecodeCandidatePayload {
                stable_id: 12,
                text: "从".to_owned(),
                score: -5.0,
                base_rank: 1,
                consumed_input_bytes: 1,
            },
        ];
        response.consumed_input_bytes = 1;

        let mut pinned = None;
        assert_eq!(
            apply_engine_decode_response_detailed(
                &mut core,
                &mut pinned,
                &request,
                &response,
                std::time::Duration::from_millis(1),
            ),
            DecodeApplyOutcome::Accepted
        );
        assert!(core.is_lone_consonant_preview());

        // Exact (custom phrase) response on single initial does NOT enter preview mode.
        let mut custom_core = ImeCore::new();
        custom_core.activate(ContextId(89));
        type_raw(&mut custom_core, "c");
        let custom_req = current_decode_request(&custom_core, None);
        let mut custom_resp = ready_response(&custom_req, [7; 32]);
        custom_resp.resolution = DecodeResolutionKind::Exact;
        custom_resp.candidates = vec![DecodeCandidatePayload {
            stable_id: 21,
            text: "const".to_owned(),
            score: 1.0,
            base_rank: 0,
            consumed_input_bytes: 1,
        }];
        custom_resp.consumed_input_bytes = 1;
        let mut custom_pinned = None;
        assert_eq!(
            apply_engine_decode_response_detailed(
                &mut custom_core,
                &mut custom_pinned,
                &custom_req,
                &custom_resp,
                std::time::Duration::from_millis(1),
            ),
            DecodeApplyOutcome::Accepted
        );
        assert!(!custom_core.is_lone_consonant_preview());

        // TextService::decode_key_down maps code operators on lone consonant unselected input, and Tab -> Key::Tab.
        let service = TextService::new();
        {
            let mut st = service.state.borrow_mut();
            st.core.activate(ContextId(90));
            type_raw(&mut st.core, "c");
            assert!(st.core.is_lone_consonant_unselected_input());
        }
        assert_eq!(
            crate::key::decode_key_event(
                WPARAM(usize::from(windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB.0)),
                LPARAM(0),
                true,
            )
            .key,
            Key::Tab
        );
        assert!(key_acts_on_candidates(Key::Tab));

        use windows::Win32::UI::Input::KeyboardAndMouse::{
            VK_ADD, VK_MULTIPLY, VK_OEM_3, VK_OEM_5, VK_OEM_MINUS, VK_OEM_PLUS,
        };
        assert_eq!(decoded(&service, VK_OEM_MINUS.0, 10), Key::Literal("-"));
        assert_eq!(decoded(&service, VK_ADD.0, 11), Key::Literal("+"));
        assert_eq!(decoded(&service, VK_MULTIPLY.0, 12), Key::Literal("*"));
        for (vk, shift, expected) in [
            (0x32_u16, true, "@"),
            (0x33, true, "#"),
            (0x35, true, "%"),
            (0x36, true, "^"),
            (0x37, true, "&"),
            (0x38, true, "*"),
            (VK_MULTIPLY.0, false, "*"),
            (VK_OEM_PLUS.0, true, "+"),
            (VK_ADD.0, false, "+"),
            (VK_OEM_5.0, true, "|"),
            (VK_OEM_3.0, true, "~"),
            (VK_OEM_MINUS.0, true, "_"),
            (VK_OEM_MINUS.0, false, "-"),
        ] {
            assert_eq!(
                lone_consonant_operator_key(vk, shift, true),
                Some(Key::Literal(expected))
            );
        }

        // Slash Completion marks snapshot with slash_digit_continuation().
        let mut slash_core = ImeCore::new();
        slash_core.activate(ContextId(91));
        assert!(slash_core.handle_key_down(key(Key::SlashLeader, 0xBF)).is_consumed());
        type_raw(&mut slash_core, "sup");
        let slash_req = current_decode_request(&slash_core, None);
        let mut slash_resp = ready_response(&slash_req, [7; 32]);
        slash_resp.resolution = DecodeResolutionKind::Completion;
        slash_resp.candidates = vec![DecodeCandidatePayload {
            stable_id: 31,
            text: "²".to_owned(),
            score: 100.0,
            base_rank: 0,
            consumed_input_bytes: 4,
        }];
        slash_resp.consumed_input_bytes = 4;
        let mut slash_pinned = None;
        assert_eq!(
            apply_engine_decode_response_detailed(
                &mut slash_core,
                &mut slash_pinned,
                &slash_req,
                &slash_resp,
                std::time::Duration::from_millis(1),
            ),
            DecodeApplyOutcome::Accepted
        );
        assert!(
            slash_core
                .candidate_snapshot()
                .is_some_and(CandidateSnapshot::slash_digit_continuation)
        );
    }

    #[test]
    fn decode_subtitles_and_traditional_presentation_map_cleanly() {
        let mut core = active_fixture();
        let request = current_decode_request(&core, None);
        let mut resp = ready_response(&request, [0xA1; 32]);
        resp.candidate_subtitles = vec![(0x9001, "杜甫·春望".to_owned())];
        let mut pinned = None;
        assert!(apply_engine_decode_response(
            &mut core,
            &mut pinned,
            &request,
            &resp,
            std::time::Duration::from_millis(1),
        ));
        let snap = core.candidate_snapshot().expect("snapshot");
        assert_eq!(snap.entries()[0].subtitle(), Some("杜甫·春望"));
        assert_eq!(snap.entries()[1].subtitle(), None);

        let trad = candidate_snapshot_for_output(
            snap,
            "",
            false,
            CandidateSuffix {
                text: "",
                whole_input_bytes: 5,
            },
            true,
        )
        .expect("traditional presentation");
        assert_eq!(trad.entries()[0].subtitle(), Some("杜甫·春望"));

        let mut resp_simplified_only = resp.clone();
        resp_simplified_only.candidate_subtitles = vec![(0x9001, "北朝民歌·木兰诗".to_owned())];
        let mut core2 = active_fixture();
        let req2 = current_decode_request(&core2, None);
        resp_simplified_only.context_epoch = req2.context_epoch().0;
        let mut pinned2 = None;
        assert!(apply_engine_decode_response(
            &mut core2,
            &mut pinned2,
            &req2,
            &resp_simplified_only,
            std::time::Duration::from_millis(1),
        ));
        let trad2 = candidate_snapshot_for_output(
            core2.candidate_snapshot().expect("snap2"),
            "",
            false,
            CandidateSuffix {
                text: "",
                whole_input_bytes: 5,
            },
            true,
        )
        .expect("traditional presentation 2");
        assert_eq!(trad2.entries()[0].subtitle(), Some("北朝民歌·木蘭詩"));
    }

    #[test]
    fn idle_arithmetic_respects_sensitive_scope_preference_and_mouse_jump() {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ADD, VK_OEM_PLUS};
        let _counter_guard = crate::counter::test_counter_guard();
        let service = TextService::new();
        {
            let mut state = service.state.borrow_mut();
            state.active = true;
            state.core = ImeCore::new();
            state.core.activate(ContextId(91));
        }

        let eq = key(Key::Literal("="), VK_OEM_PLUS.0);
        let k1 = key(Key::Digit(1), 0x31);
        let kplus = key(Key::Literal("+"), VK_ADD.0);
        let k2 = key(Key::Digit(2), 0x32);

        // Ordinary idle ASCII expression is tracked and eligible when next_word_prediction = true.
        for ev in [k1, kplus, k2] {
            service.note_passed_key(LPARAM(0), ev, false);
        }
        assert_eq!(service.state.borrow().idle_left_ascii_tail, "1+2");
        assert!(service.can_handle_idle_arithmetic_with_pref(eq, true));
        // Disabling next_word_prediction must prevent intercepting `=`.
        assert!(!service.can_handle_idle_arithmetic_with_pref(eq, false));

        // Mouse cursor jump clears idle_left_ascii_tail so `=` elsewhere cannot trigger stale math.
        service.note_mouse_selection_changed();
        assert!(service.state.borrow().idle_left_ascii_tail.is_empty());
        assert!(!service.can_handle_idle_arithmetic_with_pref(eq, true));

        // Sensitive context clears and blocks idle ASCII buffering and arithmetic interception.
        for ev in [k1, kplus, k2] {
            service.note_passed_key(LPARAM(0), ev, false);
        }
        assert_eq!(service.state.borrow().idle_left_ascii_tail, "1+2");
        service.set_context_sensitive(true);
        assert!(service.state.borrow().idle_left_ascii_tail.is_empty());
        for ev in [k1, kplus, k2] {
            service.note_passed_key(LPARAM(0), ev, false);
        }
        assert!(service.state.borrow().idle_left_ascii_tail.is_empty());
        assert!(!service.can_handle_idle_arithmetic_with_pref(eq, true));
    }

    #[test]
    fn traditional_reconvert_snapshot_matches_converted_text_and_respects_shortcut_toggle() {
        let _counter_guard = crate::counter::test_counter_guard();
        let service = TextService::new();
        assert!(service.input_settings.toggle_traditional());
        let ctx = ContextId(92);
        {
            let mut state = service.state.borrow_mut();
            state.active = true;
            state.core = ImeCore::with_test_fixture();
            state.core.activate(ctx);
            type_raw(&mut state.core, "ceshi");
            let request = current_decode_request(&state.core, None);
            let mut resp = ready_response(&request, [0x92; 32]);
            resp.candidates = vec![DecodeCandidatePayload {
                stable_id: 0x9201,
                text: "测试".to_owned(),
                score: 9.0,
                base_rank: 0,
                consumed_input_bytes: 5,
            }];
            let mut pinned = None;
            assert!(apply_engine_decode_response(
                &mut state.core,
                &mut pinned,
                &request,
                &resp,
                Duration::from_millis(1),
            ));
            let outcome = state.core.handle_key_down(key(Key::Space, 0x20));
            let KeyOutcome::Consumed {
                action: Some(action),
            } = outcome
            else {
                panic!("expected commit action");
            };
            let output_kind = service.output_action_kind(&action.kind);
            let output_committed = crate::edit_session::committed_text_for_reconvert(
                &action.kind,
                &output_kind,
                action.selected_candidate_id,
            )
            .expect("traditional commit eligible for reconvert");
            assert_eq!(output_committed, "測試");
            drop(state);
            service.note_commit_reconvert_snapshot(ctx, output_committed);
        }

        let ctrl_shift_r = KeyEvent {
            key: Key::Other,
            modifiers: Modifiers {
                control: true,
                alt: false,
                windows: false,
                shift: true,
            },
            identity: KeyIdentity {
                virtual_key: 0x52,
                scan_code: 0,
            },
        };
        // When reconvert_shortcut is disabled, Ctrl+Shift+R must pass through untouched.
        assert!(!service.can_handle_idle_reconvert_with_pref(ctrl_shift_r, false));
        // When enabled, the stored snapshot holds the Traditional document text ("測試").
        assert!(service.can_handle_idle_reconvert_with_pref(ctrl_shift_r, true));
        assert_eq!(
            service
                .state
                .borrow()
                .last_commit_snapshot
                .as_ref()
                .map(|s| s.committed_text.as_str()),
            Some("測試")
        );
        // Entering sensitive mode clears the reconvert snapshot and blocks Ctrl+Shift+R.
        service.set_context_sensitive(true);
        assert!(service.state.borrow().last_commit_snapshot.is_none());
        assert!(!service.can_handle_idle_reconvert_with_pref(ctrl_shift_r, true));
    }
}
