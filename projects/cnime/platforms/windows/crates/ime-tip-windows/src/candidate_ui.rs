use std::cell::{Cell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;

use ime_ipc_protocol::{
    CandidateUiPhase, CandidateUiRowPayload, CandidateUiUpdatePayload, CandidateUiWaitingHint,
    DecodeCandidatePayload, MAX_CANDIDATES, MAX_CANDIDATE_SUBTITLE_UTF8_BYTES,
    MAX_CANDIDATE_UI_ANNOTATION_UTF8_BYTES, MAX_CANDIDATE_UI_PREEDIT_UTF8_BYTES,
    MAX_DECODE_CANDIDATES, MAX_DECODE_CANDIDATE_CHARS, MAX_DECODE_CANDIDATE_UTF8_BYTES,
    MAX_DECODE_PINYIN_BYTES, RerankPreviewPayload,
};
use ime_types::{CandidateId, CandidateSnapshot, ContextEpoch, ContextId, ContextPreviewState, Key};
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, E_UNEXPECTED, HWND, LPARAM, RECT, WPARAM,
};
use windows::Win32::UI::TextServices::{
    GUID_INTEGRATIONSTYLE_SEARCHBOX, ITfCandidateListUIElement_Impl,
    ITfCandidateListUIElementBehavior, ITfCandidateListUIElementBehavior_Impl, ITfDocumentMgr,
    ITfIntegratableCandidateListUIElement, ITfIntegratableCandidateListUIElement_Impl,
    ITfThreadMgr, ITfUIElement, ITfUIElement_Impl, ITfUIElementMgr, STYLE_ACTIVE_SELECTION,
    TF_CLUIE_COUNT, TF_CLUIE_CURRENTPAGE, TF_CLUIE_DOCUMENTMGR, TF_CLUIE_PAGEINDEX,
    TF_CLUIE_SELECTION, TF_CLUIE_STRING, TfIntegratableCandidateListSelectionStyle,
};
use windows::core::{BOOL, BSTR, ComObject, Error, GUID, Interface, Result, implement};

use crate::counter::{CandidateUiElementCounter, ObjectCounter};
use crate::emergency_candidate_strip::{
    EmergencyCandidateStrip, InprocCandidateRow, InprocCandidateView, is_empty_anchor,
    to_physical_anchor_rect,
};
use crate::identity::{CANDIDATE_UI_GUID, ENGINEERING_DISPLAY_NAME};
use crate::service::{TextService, record_bridge_event};

const ALL_UPDATED_FLAGS: u32 = TF_CLUIE_DOCUMENTMGR
    | TF_CLUIE_COUNT
    | TF_CLUIE_SELECTION
    | TF_CLUIE_STRING
    | TF_CLUIE_PAGEINDEX
    | TF_CLUIE_CURRENTPAGE;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateUiCommand {
    Select {
        candidate_id: CandidateId,
        revision: u64,
    },
    Finalize {
        candidate_id: CandidateId,
        revision: u64,
    },
    Abort {
        revision: u64,
    },
    FinalizeExact {
        revision: u64,
    },
}

fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if let Some((byte_idx, _)) = text.char_indices().nth(max_chars) {
        text[..byte_idx].to_owned()
    } else {
        text.to_owned()
    }
}

fn sanitize_subtitle(text: &str) -> Option<String> {
    let cleaned: String = text.chars().filter(|ch| !ch.is_control()).collect();
    let truncated = truncate_utf8(&cleaned, MAX_CANDIDATE_SUBTITLE_UTF8_BYTES);
    (!truncated.is_empty()).then_some(truncated)
}

fn entry_is_partial(entry: &ime_types::CandidateEntry, input_bytes: usize) -> bool {
    entry.source() != ime_types::CandidateSource::Fallback
        && entry.consumed_input_bytes() > 0
        && entry.consumed_input_bytes() < input_bytes
}

fn to_rerank_preview_payload(preview: &ime_types::ContextPreview) -> Option<RerankPreviewPayload> {
    if preview.state != ContextPreviewState::Ready || preview.entries.is_empty() {
        return None;
    }
    let max_consumed = u16::try_from(MAX_DECODE_PINYIN_BYTES).unwrap_or(u16::MAX);
    let count = preview.entries.len().min(MAX_DECODE_CANDIDATES);
    let mut candidates = Vec::with_capacity(count);
    let mut primary_ranks = Vec::with_capacity(count);
    for (idx, entry) in preview.entries.iter().take(MAX_DECODE_CANDIDATES).enumerate() {
        let text = truncate_utf8(
            &truncate_chars(&entry.text, MAX_DECODE_CANDIDATE_CHARS),
            MAX_DECODE_CANDIDATE_UTF8_BYTES,
        );
        if text.is_empty() || !entry.score.is_finite() {
            return None;
        }
        candidates.push(DecodeCandidatePayload {
            stable_id: u64::try_from(idx + 1).unwrap_or(u64::MAX),
            text,
            score: entry.score,
            base_rank: u8::try_from(idx).unwrap_or(u8::MAX),
            consumed_input_bytes: entry.consumed_input_bytes.clamp(1, max_consumed),
        });
        primary_ranks.push(
            u8::try_from(entry.original_rank.min(MAX_DECODE_CANDIDATES)).unwrap_or(0),
        );
    }
    Some(RerankPreviewPayload {
        candidates,
        primary_ranks,
    })
}

fn waiting_hint_wire(hint: Option<&'static str>) -> CandidateUiWaitingHint {
    match hint {
        None => CandidateUiWaitingHint::None,
        Some(text) if text.contains("回车") => CandidateUiWaitingHint::WaitingHelp,
        Some(_) => CandidateUiWaitingHint::Waiting,
    }
}

struct CandidateUiShared {
    context_id: ContextId,
    context_epoch: ContextEpoch,
    snapshot: RefCell<Option<CandidateSnapshot>>,
    preedit: RefCell<String>,
    input_bytes: Cell<usize>,
    updated_flags: Cell<u32>,
    owner: RefCell<Option<ComObject<TextService>>>,
    service_draws: Cell<bool>,
    emergency_window: RefCell<Option<EmergencyCandidateStrip>>,
    hosted_active: Cell<bool>,
    last_ui_route: Cell<Option<&'static str>>,
    anchor: Cell<Option<(RECT, RECT, Option<HWND>)>>,
    pending: Cell<bool>,
    waiting_hint: Cell<Option<&'static str>>,
    requested_visible: Cell<bool>,
    terminal_commanded: Cell<bool>,
    search_integration: Cell<bool>,
    prediction_mode: Cell<bool>,
    highlight_selection: Cell<bool>,
    command: RefCell<Option<CandidateUiCommand>>,
}

impl CandidateUiShared {
    fn new(snapshot: CandidateSnapshot) -> Self {
        Self::with_preedit(snapshot, String::new(), 0)
    }

    fn with_preedit(snapshot: CandidateSnapshot, preedit: String, input_bytes: usize) -> Self {
        let context_id = snapshot.context_id();
        let context_epoch = snapshot.context_epoch();
        let pending = snapshot.carried_prefix();
        Self {
            context_id,
            context_epoch,
            snapshot: RefCell::new(Some(snapshot)),
            preedit: RefCell::new(preedit),
            input_bytes: Cell::new(input_bytes),
            updated_flags: Cell::new(ALL_UPDATED_FLAGS),
            owner: RefCell::new(None),
            service_draws: Cell::new(false),
            emergency_window: RefCell::new(None),
            hosted_active: Cell::new(false),
            last_ui_route: Cell::new(None),
            anchor: Cell::new(None),
            pending: Cell::new(pending),
            waiting_hint: Cell::new(None),
            requested_visible: Cell::new(true),
            terminal_commanded: Cell::new(false),
            search_integration: Cell::new(false),
            prediction_mode: Cell::new(false),
            highlight_selection: Cell::new(true),
            command: RefCell::new(None),
        }
    }

    fn pending(context_id: ContextId, context_epoch: ContextEpoch, preedit: String) -> Self {
        Self {
            context_id,
            context_epoch,
            snapshot: RefCell::new(None),
            preedit: RefCell::new(preedit),
            input_bytes: Cell::new(0),
            updated_flags: Cell::new(ALL_UPDATED_FLAGS),
            owner: RefCell::new(None),
            service_draws: Cell::new(false),
            emergency_window: RefCell::new(None),
            hosted_active: Cell::new(false),
            last_ui_route: Cell::new(None),
            anchor: Cell::new(None),
            pending: Cell::new(true),
            waiting_hint: Cell::new(None),
            requested_visible: Cell::new(true),
            terminal_commanded: Cell::new(false),
            search_integration: Cell::new(false),
            prediction_mode: Cell::new(false),
            highlight_selection: Cell::new(true),
            command: RefCell::new(None),
        }
    }

    fn take_command(&self) -> Option<CandidateUiCommand> {
        self.command.borrow_mut().take()
    }

    #[cfg(test)]
    fn replace_snapshot(&self, snapshot: CandidateSnapshot) -> bool {
        let preedit = self.preedit.borrow().clone();
        self.replace_snapshot_with_preedit(snapshot, preedit, self.input_bytes.get())
    }

    fn replace_snapshot_with_preedit(
        &self,
        snapshot: CandidateSnapshot,
        preedit: String,
        input_bytes: usize,
    ) -> bool {
        let mut current = self.snapshot.borrow_mut();
        let comparison_only = current.as_ref().is_some_and(|current| {
            current.context_id() == snapshot.context_id()
                && current.context_epoch() == snapshot.context_epoch()
                && current.generation() == snapshot.generation()
                && current.revision() == snapshot.revision()
                && current.entries() == snapshot.entries()
                && current.selected_id() == snapshot.selected_id()
                && current.page_start() == snapshot.page_start()
                && current.interaction_locked() == snapshot.interaction_locked()
                && current.carried_prefix() == snapshot.carried_prefix()
                && (current.context_preview() != snapshot.context_preview()
                    || current.rerank_preview() != snapshot.rerank_preview())
                && preedit == *self.preedit.borrow()
                && input_bytes == self.input_bytes.get()
        });
        if snapshot.context_id() != self.context_id
            || snapshot.context_epoch() != self.context_epoch
            || current.as_ref().is_some_and(|current| {
                snapshot.generation() < current.generation()
                    || (snapshot.revision() <= current.revision() && !comparison_only)
            })
        {
            return false;
        }
        let starts_new_generation = current
            .as_ref()
            .is_none_or(|current| snapshot.generation() > current.generation());
        self.pending.set(snapshot.carried_prefix());
        self.waiting_hint.set(None);
        *current = Some(snapshot);
        drop(current);
        *self.preedit.borrow_mut() = preedit;
        self.input_bytes.set(input_bytes);
        if starts_new_generation {
            self.terminal_commanded.set(false);
            self.command.borrow_mut().take();
        }
        self.updated_flags.set(ALL_UPDATED_FLAGS);
        self.sync_presentation();
        true
    }

    fn reset_pending(&self, preedit: String) {
        let retained = self
            .snapshot
            .borrow_mut()
            .take()
            .map(CandidateSnapshot::as_carried_prefix);
        *self.snapshot.borrow_mut() = retained;
        *self.preedit.borrow_mut() = preedit;
        self.pending.set(true);
        self.waiting_hint.set(None);
        self.command.borrow_mut().take();
        self.terminal_commanded.set(false);
        self.updated_flags.set(ALL_UPDATED_FLAGS);
        // Keep both host-owned and TIP-owned candidate windows visually stable while the next
        // generation is pending. The retained snapshot is marked carried-prefix, so behavior
        // callbacks cannot select or finalize its stale rows; the hosted popup and emergency strip
        // also disable hit testing until update() installs the replacement generation.
        self.sync_presentation();
    }

    fn set_prediction_style(&self, prediction_mode: bool, highlight_selection: bool) {
        if self.prediction_mode.get() == prediction_mode
            && self.highlight_selection.get() == highlight_selection
        {
            return;
        }
        self.prediction_mode.set(prediction_mode);
        self.highlight_selection.set(highlight_selection);
        self.sync_presentation();
    }

    fn request_visibility(&self, visible: bool) {
        self.requested_visible.set(visible);
        if !self.service_draws.get() {
            return;
        }
        self.sync_presentation();
    }

    fn position(&self, anchor: RECT, host_window: Option<HWND>) {
        if is_empty_anchor(anchor) {
            self.anchor.set(None);
        } else {
            let physical = to_physical_anchor_rect(anchor, host_window);
            self.anchor.set(Some((anchor, physical, host_window)));
        }
        if !self.service_draws.get() {
            return;
        }
        self.sync_presentation();
    }

    fn set_waiting_hint(&self, hint: Option<&'static str>) {
        if self.waiting_hint.get() == hint {
            return;
        }
        self.waiting_hint.set(hint);
        if !self.service_draws.get() {
            return;
        }
        self.sync_presentation();
    }

    fn sync_presentation(&self) {
        if !self.service_draws.get() {
            return;
        }
        let Some(owner) = self.owner.borrow().clone() else {
            return;
        };
        let anchor_triple = self.anchor.get();
        let should_show = self.requested_visible.get()
            && anchor_triple.is_some_and(|(raw, _, _)| !is_empty_anchor(raw));
        if !should_show {
            if let Some(strip) = self.emergency_window.borrow_mut().as_mut() {
                strip.hide();
            }
            if self.hosted_active.replace(false) {
                owner
                    .get()
                    .hide_hosted_candidate_ui(self.context_id, self.context_epoch);
            }
            return;
        }
        let (raw_anchor, physical_anchor, host_window) = anchor_triple.expect("checked above");
        let fallback_reason = match owner.get().hosted_candidate_ui_unavailable_reason(host_window)
        {
            Some(reason) => Some(reason),
            None => match self.build_hosted_update(physical_anchor, host_window) {
                Some(payload) => match owner.get().publish_hosted_candidate_ui_checked(payload) {
                    Ok(()) => {
                        if self.last_ui_route.replace(Some("hosted")) != Some("hosted") {
                            crate::diag_log::log_info(
                                "ui_route",
                                "hosted_active",
                                &format!(
                                    "host_hwnd=0x{:x} context_id={} epoch={}",
                                    host_window.map_or(0, |h| h.0 as usize),
                                    self.context_id.0,
                                    self.context_epoch.0
                                ),
                            );
                        }
                        self.hosted_active.set(true);
                        drop(self.emergency_window.borrow_mut().take());
                        return;
                    }
                    Err(reason) => Some(reason),
                },
                None => Some("build_payload_none"),
            },
        };
        if let Some(reason) = fallback_reason
            && self.last_ui_route.replace(Some(reason)) != Some(reason)
        {
            let detail = format!(
                "reason={reason} host_hwnd=0x{:x} context_id={} epoch={}",
                host_window.map_or(0, |h| h.0 as usize),
                self.context_id.0,
                self.context_epoch.0
            );
            if matches!(reason, "elevated_band" | "elevated_topmost") {
                crate::diag_log::log_info("ui_route", "fallback_emergency", &detail);
            } else {
                crate::diag_log::log_warn("ui_route", "fallback_emergency", &detail);
            }
        }
        if self.hosted_active.replace(false) {
            owner
                .get()
                .hide_hosted_candidate_ui(self.context_id, self.context_epoch);
        }
        self.sync_emergency_strip(raw_anchor, host_window, owner.clone());
        if fallback_reason == Some("bridge_no_hosted_ui_cap") {
            owner.get().probe_hosted_candidate_ui_reconnect();
        }
    }

    fn build_hosted_update(
        &self,
        physical_anchor: RECT,
        host_window: Option<HWND>,
    ) -> Option<CandidateUiUpdatePayload> {
        let snapshot_ref = self.snapshot.borrow();
        let preedit = truncate_utf8(&self.preedit.borrow(), MAX_CANDIDATE_UI_PREEDIT_UTF8_BYTES);
        let input_bytes = self.input_bytes.get();
        let prediction_mode = self.prediction_mode.get();
        let waiting_hint = waiting_hint_wire(self.waiting_hint.get());
        let host_hwnd = host_window.map_or(0, |h| h.0 as usize as u64);
        let anchor_rect = [
            physical_anchor.left,
            physical_anchor.top,
            physical_anchor.right,
            physical_anchor.bottom,
        ];
        if let Some(snapshot) = snapshot_ref.as_ref() {
            let phase = if self.pending.get() || snapshot.carried_prefix() {
                CandidateUiPhase::Pending
            } else {
                CandidateUiPhase::Show
            };
            let page_entries = snapshot.page_entries();
            let rows = page_entries
                .iter()
                .take(MAX_CANDIDATES)
                .enumerate()
                .map(|(index, entry)| CandidateUiRowPayload {
                    number: u8::try_from(index + 1).unwrap_or(u8::MAX),
                    candidate_id: entry.id().0,
                    partial: !prediction_mode && entry_is_partial(entry, input_bytes),
                    text: truncate_utf8(entry.text(), MAX_DECODE_CANDIDATE_UTF8_BYTES),
                    annotation: entry
                        .annotation()
                        .map(|ann| truncate_utf8(ann, MAX_CANDIDATE_UI_ANNOTATION_UTF8_BYTES))
                        .filter(|ann| !ann.is_empty()),
                    subtitle: entry.subtitle().and_then(sanitize_subtitle),
                })
                .collect::<Vec<_>>();
            let selected_row = snapshot
                .selected_index()
                .checked_sub(snapshot.page_start())
                .filter(|idx| *idx < rows.len())
                .and_then(|idx| u8::try_from(idx).ok());
            let has_prev_page = snapshot.page_start() > 0;
            let has_next_page = snapshot
                .page_start()
                .saturating_add(page_entries.len())
                < snapshot.entries().len();
            let rerank_preview = snapshot
                .rerank_preview()
                .and_then(to_rerank_preview_payload);
            Some(CandidateUiUpdatePayload {
                frontend_session_id: 0,
                thread_id: 0,
                context_id: snapshot.context_id().0,
                context_epoch: snapshot.context_epoch().0,
                generation: snapshot.generation().0,
                revision: snapshot.revision(),
                phase,
                host_hwnd,
                anchor_rect,
                prediction_mode,
                highlight_selection: self.highlight_selection.get(),
                has_prev_page,
                has_next_page,
                selected_row,
                waiting_hint,
                preedit,
                rows,
                rerank_preview,
            })
        } else {
            Some(CandidateUiUpdatePayload {
                frontend_session_id: 0,
                thread_id: 0,
                context_id: self.context_id.0,
                context_epoch: self.context_epoch.0,
                generation: 0,
                revision: 0,
                phase: CandidateUiPhase::Pending,
                host_hwnd,
                anchor_rect,
                prediction_mode,
                highlight_selection: self.highlight_selection.get(),
                has_prev_page: false,
                has_next_page: false,
                selected_row: None,
                waiting_hint,
                preedit,
                rows: Vec::new(),
                rerank_preview: None,
            })
        }
    }

    fn sync_emergency_strip(
        &self,
        raw_anchor: RECT,
        host_window: Option<HWND>,
        owner: ComObject<TextService>,
    ) {
        let mut strip = self.emergency_window.borrow_mut().take();
        if strip
            .as_ref()
            .is_some_and(|existing| !existing.matches_host_window(host_window))
        {
            strip = None;
        }
        if strip.is_none() {
            let click_owner = owner.clone();
            let on_finalize = Rc::new(move |candidate_id: CandidateId, revision: u64| {
                let _ = click_owner.get().process_candidate_ui_command(
                    click_owner.clone(),
                    CandidateUiCommand::Finalize {
                        candidate_id,
                        revision,
                    },
                );
            });
            match EmergencyCandidateStrip::create_for_host(host_window, Some(on_finalize)) {
                Ok(created) => strip = Some(created),
                Err(error) => {
                    crate::diag_log::log_warn(
                        "ui_route",
                        "emergency_strip_create_failed",
                        &format!("hresult=0x{:08X}", error.code().0 as u32),
                    );
                    record_bridge_event(
                        "candidate_window_create_failed",
                        &format!("hresult=0x{:08X}", error.code().0 as u32),
                    );
                    return;
                }
            }
        }
        let Some(mut strip) = strip else {
            return;
        };
        let preedit = self.preedit.borrow().clone();
        let snapshot_ref = self.snapshot.borrow();
        let input_bytes = self.input_bytes.get();
        let prediction_mode = self.prediction_mode.get();
        let (rows, selected_row, has_prev_page, has_next_page, revision, pending) =
            if let Some(snapshot) = snapshot_ref.as_ref() {
                let page_entries = snapshot.page_entries();
                let rows: Vec<InprocCandidateRow> = page_entries
                    .iter()
                    .take(MAX_CANDIDATES)
                    .enumerate()
                    .map(|(idx, entry)| InprocCandidateRow {
                        number: idx + 1,
                        candidate_id: entry.id(),
                        partial: !prediction_mode && entry_is_partial(entry, input_bytes),
                        text: truncate_utf8(entry.text(), MAX_DECODE_CANDIDATE_UTF8_BYTES),
                        annotation: entry
                            .annotation()
                            .map(|ann| truncate_utf8(ann, MAX_CANDIDATE_UI_ANNOTATION_UTF8_BYTES))
                            .filter(|ann| !ann.is_empty()),
                        subtitle: entry.subtitle().and_then(sanitize_subtitle),
                    })
                    .collect();
                let selected_row = if self.highlight_selection.get() {
                    snapshot
                        .selected_index()
                        .checked_sub(snapshot.page_start())
                        .filter(|idx| *idx < rows.len())
                } else {
                    None
                };
                let has_prev_page = snapshot.page_start() > 0;
                let has_next_page = snapshot
                    .page_start()
                    .saturating_add(page_entries.len())
                    < snapshot.entries().len();
                let pending = self.pending.get() || snapshot.carried_prefix();
                (
                    rows,
                    selected_row,
                    has_prev_page,
                    has_next_page,
                    snapshot.revision(),
                    pending,
                )
            } else {
                (Vec::new(), None, false, false, 0, true)
            };
        drop(snapshot_ref);
        let view = InprocCandidateView {
            preedit,
            rows,
            selected_row,
            waiting_hint: self.waiting_hint.get(),
            has_prev_page,
            has_next_page,
            revision,
            pending,
            prediction_mode: self.prediction_mode.get(),
        };
        let visible = self.requested_visible.get();
        strip.sync(view, visible, raw_anchor);
        let mut slot = self.emergency_window.borrow_mut();
        if slot.is_none() {
            *slot = Some(strip);
        }
    }

    fn is_window_shown(&self) -> bool {
        (self.hosted_active.get() && self.requested_visible.get())
            || self
                .emergency_window
                .borrow()
                .as_ref()
                .is_some_and(EmergencyCandidateStrip::is_shown)
    }

    fn is_using_emergency_strip(&self) -> bool {
        self.service_draws.get()
            && !self.hosted_active.get()
            && self.emergency_window.borrow().is_some()
    }

    fn is_hosted_active(&self) -> bool {
        self.service_draws.get() && self.hosted_active.get()
    }

    fn needs_hosted_reconcile(&self) -> bool {
        self.is_using_emergency_strip() || self.is_hosted_active()
    }

    fn reconcile_hosted_presentation(&self) {
        if !self.service_draws.get() {
            return;
        }
        let Some(owner) = self.owner.borrow().clone() else {
            return;
        };
        let Some((_, _, host_window)) = self.anchor.get() else {
            return;
        };
        let unavailable = owner
            .get()
            .hosted_candidate_ui_unavailable_reason(host_window);
        if self.is_using_emergency_strip() {
            match unavailable {
                None => self.sync_presentation(),
                Some("bridge_no_hosted_ui_cap") => {
                    owner.get().probe_hosted_candidate_ui_reconnect();
                }
                Some(_) => {}
            }
        } else if self.hosted_active.get() && unavailable.is_some() {
            self.sync_presentation();
        }
    }

    fn close_window(&self) {
        self.service_draws.set(false);
        self.anchor.set(None);
        drop(self.emergency_window.borrow_mut().take());
        let owner = self.owner.borrow_mut().take();
        if self.hosted_active.replace(false)
            && let Some(owner) = owner
        {
            owner
                .get()
                .hide_hosted_candidate_ui(self.context_id, self.context_epoch);
        }
    }

    fn set_command(&self, command: CandidateUiCommand, terminal: bool) -> Result<()> {
        if self.terminal_commanded.get() || self.command.borrow().is_some() {
            return Err(Error::from_hresult(E_UNEXPECTED));
        }
        if terminal {
            self.terminal_commanded.set(true);
        }
        *self.command.borrow_mut() = Some(command);
        Ok(())
    }
}

#[implement(
    ITfCandidateListUIElementBehavior,
    ITfIntegratableCandidateListUIElement
)]
pub struct CandidateUiElement {
    _counter: ObjectCounter,
    _ui_counter: CandidateUiElementCounter,
    document_mgr: Option<ITfDocumentMgr>,
    shared: Rc<CandidateUiShared>,
    owner: Option<ComObject<TextService>>,
}

impl CandidateUiElement {
    pub fn new(snapshot: CandidateSnapshot, document_mgr: Option<ITfDocumentMgr>) -> Self {
        Self::with_shared(
            Rc::new(CandidateUiShared::new(snapshot)),
            document_mgr,
            None,
        )
    }

    fn with_shared(
        shared: Rc<CandidateUiShared>,
        document_mgr: Option<ITfDocumentMgr>,
        owner: Option<ComObject<TextService>>,
    ) -> Self {
        Self {
            _counter: ObjectCounter::new(),
            _ui_counter: CandidateUiElementCounter::new(),
            document_mgr,
            shared,
            owner,
        }
    }

    pub fn take_command(&self) -> Option<CandidateUiCommand> {
        self.shared.take_command()
    }

    fn dispatch_command(&self, command: CandidateUiCommand, terminal: bool) -> Result<()> {
        self.shared.set_command(command, terminal)?;
        if let Some(owner) = self.owner.as_ref() {
            let queued = self
                .shared
                .take_command()
                .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
            owner
                .get()
                .process_candidate_ui_command(owner.clone(), queued)?;
        }
        Ok(())
    }
}

pub struct CandidateUiLifecycle {
    manager: ITfUIElementMgr,
    shared: Rc<CandidateUiShared>,
    element_id: Option<u32>,
    service_draws: bool,
}

#[cfg(test)]
fn same_candidate_ui_session(current: &CandidateSnapshot, replacement: &CandidateSnapshot) -> bool {
    current.context_id() == replacement.context_id()
        && current.context_epoch() == replacement.context_epoch()
}

impl CandidateUiLifecycle {
    pub fn begin(
        thread_mgr: &ITfThreadMgr,
        document_mgr: ITfDocumentMgr,
        snapshot: CandidateSnapshot,
        preedit: String,
        input_bytes: usize,
        owner: ComObject<TextService>,
        _host_window: Option<HWND>,
    ) -> Result<Self> {
        let manager: ITfUIElementMgr = thread_mgr.cast()?;
        Self::begin_with_manager(
            manager,
            Some(document_mgr),
            snapshot,
            preedit,
            input_bytes,
            owner,
            _host_window,
        )
    }

    pub fn begin_pending(
        thread_mgr: &ITfThreadMgr,
        document_mgr: ITfDocumentMgr,
        context_id: ContextId,
        context_epoch: ContextEpoch,
        preedit: String,
        owner: ComObject<TextService>,
        _host_window: Option<HWND>,
    ) -> Result<Self> {
        let manager: ITfUIElementMgr = thread_mgr.cast()?;
        Self::begin_pending_with_manager(
            manager,
            Some(document_mgr),
            context_id,
            context_epoch,
            preedit,
            owner,
            _host_window,
        )
    }

    fn begin_with_manager(
        manager: ITfUIElementMgr,
        document_mgr: Option<ITfDocumentMgr>,
        snapshot: CandidateSnapshot,
        preedit: String,
        input_bytes: usize,
        owner: ComObject<TextService>,
        _host_window: Option<HWND>,
    ) -> Result<Self> {
        let shared = Rc::new(CandidateUiShared::with_preedit(
            snapshot,
            preedit,
            input_bytes,
        ));
        Self::begin_shared(manager, document_mgr, shared, owner, _host_window)
    }

    fn begin_pending_with_manager(
        manager: ITfUIElementMgr,
        document_mgr: Option<ITfDocumentMgr>,
        context_id: ContextId,
        context_epoch: ContextEpoch,
        preedit: String,
        owner: ComObject<TextService>,
        _host_window: Option<HWND>,
    ) -> Result<Self> {
        let shared = Rc::new(CandidateUiShared::pending(
            context_id,
            context_epoch,
            preedit,
        ));
        Self::begin_shared(manager, document_mgr, shared, owner, _host_window)
    }

    fn begin_shared(
        manager: ITfUIElementMgr,
        document_mgr: Option<ITfDocumentMgr>,
        shared: Rc<CandidateUiShared>,
        owner: ComObject<TextService>,
        _host_window: Option<HWND>,
    ) -> Result<Self> {
        let element = ComObject::new(CandidateUiElement::with_shared(
            shared.clone(),
            document_mgr,
            Some(owner.clone()),
        ));
        let behavior = element.to_interface::<ITfCandidateListUIElementBehavior>();
        let interface: ITfUIElement = behavior.cast()?;
        let mut show = BOOL(1);
        let mut element_id = 0;
        // SAFETY: interfaces are live on the owning TSF thread and out values are writable.
        if let Err(error) =
            unsafe { manager.BeginUIElement(&interface, &mut show, &mut element_id) }
        {
            record_bridge_event(
                "candidate_ui_begin_failed",
                &format!("hresult=0x{:08X}", error.code().0 as u32),
            );
            return Err(error);
        }
        let service_draws = show.as_bool();
        shared.service_draws.set(service_draws);
        if service_draws {
            *shared.owner.borrow_mut() = Some(owner);
            shared.sync_presentation();
        }
        Ok(Self {
            manager,
            shared,
            element_id: Some(element_id),
            service_draws,
        })
    }

    #[must_use]
    pub const fn service_draws(&self) -> bool {
        self.service_draws
    }

    #[must_use]
    pub fn matches(&self, snapshot: &CandidateSnapshot) -> bool {
        self.shared.context_id == snapshot.context_id()
            && self.shared.context_epoch == snapshot.context_epoch()
    }

    #[cfg(test)]
    pub fn update(&self, snapshot: CandidateSnapshot) -> Result<bool> {
        let preedit = self.shared.preedit.borrow().clone();
        self.update_with_preedit(snapshot, preedit, self.shared.input_bytes.get())
    }

    pub fn update_with_preedit(
        &self,
        snapshot: CandidateSnapshot,
        preedit: String,
        input_bytes: usize,
    ) -> Result<bool> {
        if !self
            .shared
            .replace_snapshot_with_preedit(snapshot, preedit, input_bytes)
        {
            return Ok(false);
        }
        let Some(element_id) = self.element_id else {
            return Ok(false);
        };
        // SAFETY: id came from BeginUIElement on this manager and remains active.
        unsafe { self.manager.UpdateUIElement(element_id)? };
        Ok(true)
    }

    pub fn position(&self, anchor: RECT, host_window: Option<HWND>) {
        self.shared.position(anchor, host_window);
    }

    /// Shows or clears the waiting hint in the TIP-drawn window (docs/134). A host that draws
    /// its own candidate list gets no hint.
    pub fn set_waiting_hint(&self, hint: Option<&'static str>) {
        self.shared.set_waiting_hint(hint);
    }

    pub fn set_prediction_style(&self, prediction_mode: bool, highlight_selection: bool) {
        self.shared
            .set_prediction_style(prediction_mode, highlight_selection);
    }

    pub fn reset_pending(&self, preedit: String) -> Result<bool> {
        self.shared.reset_pending(preedit);
        let Some(element_id) = self.element_id else {
            return Ok(false);
        };
        // SAFETY: id came from BeginUIElement on this manager and remains active.
        unsafe { self.manager.UpdateUIElement(element_id)? };
        Ok(true)
    }

    #[must_use]
    pub fn needs_hosted_reconcile(&self) -> bool {
        self.shared.needs_hosted_reconcile()
    }

    pub fn reconcile_hosted_presentation(&self) {
        self.shared.reconcile_hosted_presentation();
    }

    pub fn end(&mut self) -> Result<()> {
        self.shared.close_window();
        let Some(element_id) = self.element_id.take() else {
            return Ok(());
        };
        // SAFETY: taking the BeginUIElement id first makes EndUIElement at-most-once.
        unsafe { self.manager.EndUIElement(element_id) }
    }
}

#[cfg(test)]
fn end_ui_element_on_failure(
    manager: &ITfUIElementMgr,
    element_id: u32,
    operation: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if let Err(error) = operation() {
        // SAFETY: the caller invokes this only after BeginUIElement succeeded
        // with this manager and ID.
        let _ = unsafe { manager.EndUIElement(element_id) };
        return Err(error);
    }
    Ok(())
}

impl Drop for CandidateUiLifecycle {
    fn drop(&mut self) {
        let _ = self.end();
    }
}

impl ITfUIElement_Impl for CandidateUiElement_Impl {
    fn GetDescription(&self) -> Result<BSTR> {
        ffi_boundary(|| Ok(BSTR::from(format!("{ENGINEERING_DISPLAY_NAME}候选词"))))
    }

    fn GetGUID(&self) -> Result<GUID> {
        ffi_boundary(|| Ok(CANDIDATE_UI_GUID))
    }

    fn Show(&self, bshow: BOOL) -> Result<()> {
        ffi_boundary(|| {
            self.shared.request_visibility(bshow.as_bool());
            Ok(())
        })
    }

    fn IsShown(&self) -> Result<BOOL> {
        ffi_boundary(|| Ok(BOOL::from(self.shared.is_window_shown())))
    }
}

impl ITfCandidateListUIElement_Impl for CandidateUiElement_Impl {
    fn GetUpdatedFlags(&self) -> Result<u32> {
        ffi_boundary(|| Ok(self.shared.updated_flags.replace(0)))
    }

    fn GetDocumentMgr(&self) -> Result<ITfDocumentMgr> {
        ffi_boundary(|| {
            self.document_mgr
                .clone()
                .ok_or_else(|| Error::from_hresult(E_FAIL))
        })
    }

    fn GetCount(&self) -> Result<u32> {
        ffi_boundary(|| {
            self.shared
                .snapshot
                .borrow()
                .as_ref()
                .map_or(0, |snapshot| snapshot.entries().len())
                .try_into()
                .map_err(|_| Error::from_hresult(E_FAIL))
        })
    }

    fn GetSelection(&self) -> Result<u32> {
        ffi_boundary(|| {
            self.shared
                .snapshot
                .borrow()
                .as_ref()
                .map_or(0, CandidateSnapshot::selected_index)
                .try_into()
                .map_err(|_| Error::from_hresult(E_FAIL))
        })
    }

    fn GetString(&self, uindex: u32) -> Result<BSTR> {
        ffi_boundary(|| {
            let index = usize::try_from(uindex).map_err(|_| Error::from_hresult(E_INVALIDARG))?;
            let snapshot = self.shared.snapshot.borrow();
            let entry = snapshot
                .as_ref()
                .ok_or_else(|| Error::from_hresult(E_INVALIDARG))?
                .entries()
                .get(index)
                .ok_or_else(|| Error::from_hresult(E_INVALIDARG))?;
            Ok(BSTR::from(entry.text()))
        })
    }

    fn GetPageIndex(&self, pindex: *mut u32, capacity: u32, pupagecnt: *mut u32) -> Result<()> {
        if pupagecnt.is_null() || (capacity > 0 && pindex.is_null()) {
            return Err(Error::from_hresult(E_POINTER));
        }
        // SAFETY: required pointers were checked and COM supplies writable output storage.
        unsafe { pupagecnt.write(0) };
        ffi_boundary(|| {
            let snapshot = self.shared.snapshot.borrow();
            let Some(snapshot) = snapshot.as_ref() else {
                return Ok(());
            };
            let page_count = snapshot.page_count();
            // SAFETY: the mandatory output pointer was checked above.
            unsafe {
                pupagecnt.write(
                    page_count
                        .try_into()
                        .map_err(|_| Error::from_hresult(E_FAIL))?,
                )
            };
            let capacity =
                usize::try_from(capacity).map_err(|_| Error::from_hresult(E_INVALIDARG))?;
            for page in 0..page_count.min(capacity) {
                let start: u32 = (page * snapshot.page_size())
                    .try_into()
                    .map_err(|_| Error::from_hresult(E_FAIL))?;
                // SAFETY: pindex references at least `capacity` entries supplied by COM.
                unsafe { pindex.add(page).write(start) };
            }
            Ok(())
        })
    }

    fn SetPageIndex(&self, pindex: *const u32, upagecnt: u32) -> Result<()> {
        if upagecnt > 0 && pindex.is_null() {
            return Err(Error::from_hresult(E_POINTER));
        }
        ffi_boundary(|| {
            let count = usize::try_from(upagecnt).map_err(|_| Error::from_hresult(E_INVALIDARG))?;
            let snapshot = self.shared.snapshot.borrow();
            let Some(snapshot) = snapshot.as_ref() else {
                return if count == 0 {
                    Ok(())
                } else {
                    Err(Error::from_hresult(E_INVALIDARG))
                };
            };
            if count != snapshot.page_count() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            for page in 0..count {
                // SAFETY: pindex references `upagecnt` readable entries supplied by COM.
                let supplied = unsafe { pindex.add(page).read() };
                let expected: u32 = (page * snapshot.page_size())
                    .try_into()
                    .map_err(|_| Error::from_hresult(E_FAIL))?;
                if supplied != expected {
                    return Err(Error::from_hresult(E_INVALIDARG));
                }
            }
            Ok(())
        })
    }

    fn GetCurrentPage(&self) -> Result<u32> {
        ffi_boundary(|| {
            self.shared
                .snapshot
                .borrow()
                .as_ref()
                .map_or(0, CandidateSnapshot::current_page)
                .try_into()
                .map_err(|_| Error::from_hresult(E_FAIL))
        })
    }
}

impl ITfCandidateListUIElementBehavior_Impl for CandidateUiElement_Impl {
    fn SetSelection(&self, nindex: u32) -> Result<()> {
        ffi_boundary(|| {
            let index = usize::try_from(nindex).map_err(|_| Error::from_hresult(E_INVALIDARG))?;
            let (candidate_id, revision) = {
                let snapshot = self.shared.snapshot.borrow();
                let snapshot = snapshot
                    .as_ref()
                    .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
                if snapshot.carried_prefix() {
                    return Err(Error::from_hresult(E_UNEXPECTED));
                }
                let entry = snapshot
                    .entries()
                    .get(index)
                    .ok_or_else(|| Error::from_hresult(E_INVALIDARG))?;
                (entry.id(), snapshot.revision())
            };
            if self.owner.is_none() {
                let mut snapshot = self.shared.snapshot.borrow_mut();
                let snapshot = snapshot
                    .as_mut()
                    .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
                if !snapshot.select_index(index) {
                    return Err(Error::from_hresult(E_INVALIDARG));
                }
                self.shared
                    .updated_flags
                    .set(TF_CLUIE_SELECTION | TF_CLUIE_CURRENTPAGE);
                return self.shared.set_command(
                    CandidateUiCommand::Select {
                        candidate_id: snapshot.selected_id(),
                        revision: snapshot.revision(),
                    },
                    false,
                );
            }
            self.dispatch_command(
                CandidateUiCommand::Select {
                    candidate_id,
                    revision,
                },
                false,
            )
        })
    }

    fn Finalize(&self) -> Result<()> {
        ffi_boundary(|| {
            let (candidate_id, revision) = {
                let snapshot = self.shared.snapshot.borrow();
                let snapshot = snapshot
                    .as_ref()
                    .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
                if snapshot.carried_prefix() {
                    return Err(Error::from_hresult(E_UNEXPECTED));
                }
                (snapshot.selected_id(), snapshot.revision())
            };
            self.dispatch_command(
                CandidateUiCommand::Finalize {
                    candidate_id,
                    revision,
                },
                true,
            )
        })
    }

    fn Abort(&self) -> Result<()> {
        ffi_boundary(|| {
            let revision = self
                .shared
                .snapshot
                .borrow()
                .as_ref()
                .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?
                .revision();
            self.dispatch_command(CandidateUiCommand::Abort { revision }, true)
        })
    }
}

impl ITfIntegratableCandidateListUIElement_Impl for CandidateUiElement_Impl {
    fn SetIntegrationStyle(&self, integration_style: &GUID) -> Result<()> {
        ffi_boundary(|| {
            if *integration_style != GUID_INTEGRATIONSTYLE_SEARCHBOX {
                return Err(Error::from_hresult(E_NOTIMPL));
            }
            self.shared.search_integration.set(true);
            Ok(())
        })
    }

    fn GetSelectionStyle(&self) -> Result<TfIntegratableCandidateListSelectionStyle> {
        ffi_boundary(|| Ok(STYLE_ACTIVE_SELECTION))
    }

    fn OnKeyDown(&self, wparam: WPARAM, lparam: LPARAM) -> Result<BOOL> {
        ffi_boundary(|| {
            if !self.shared.search_integration.get() {
                return Ok(BOOL(0));
            }
            // Integrated search hosts only route candidate-navigation keys through this callback;
            // punctuation remains on the owning text service's normal key path.
            let event = crate::key::decode_key_event(wparam, lparam, false);
            if !matches!(
                event.key,
                Key::Escape
                    | Key::Space
                    | Key::Enter
                    | Key::Tab
                    | Key::ArrowUp
                    | Key::ArrowDown
                    | Key::ArrowLeft
                    | Key::ArrowRight
                    | Key::PageUp
                    | Key::PageDown
                    | Key::Digit(_)
            ) {
                return Ok(BOOL(0));
            }
            let Some(owner) = self.owner.as_ref() else {
                return Ok(BOOL(0));
            };
            owner
                .get()
                .process_integrated_key_down(owner.clone(), wparam, lparam)
        })
    }

    fn ShowCandidateNumbers(&self) -> Result<BOOL> {
        ffi_boundary(|| Ok(BOOL(1)))
    }

    fn FinalizeExactCompositionString(&self) -> Result<()> {
        ffi_boundary(|| {
            let revision = self
                .shared
                .snapshot
                .borrow()
                .as_ref()
                .filter(|snapshot| !snapshot.carried_prefix())
                .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?
                .revision();
            self.dispatch_command(CandidateUiCommand::FinalizeExact { revision }, true)
        })
    }
}

fn ffi_boundary<T>(call: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(call)).unwrap_or_else(|_| Err(Error::from_hresult(E_FAIL)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_types::{
        CANDIDATE_PAGE_SIZE, CandidateEntry, CandidateSource, ContextEpoch, ContextId, Generation,
    };
    use windows::Win32::Foundation::{E_NOTIMPL, E_POINTER};
    use windows::Win32::UI::TextServices::{IEnumTfUIElements, ITfUIElementMgr_Impl};
    use windows::core::Ref;

    fn snapshot_at(generation: u64, revision: u64) -> CandidateSnapshot {
        let entries = [(1, "你好"), (2, "你号"), (3, "泥豪")]
            .into_iter()
            .map(|(id, text)| {
                CandidateEntry::new(
                    CandidateId(id),
                    text,
                    None,
                    1,
                    CandidateSource::Fixture,
                    1.0,
                    None,
                )
                .expect("valid entry")
            })
            .collect();
        CandidateSnapshot::new(
            ContextId(1),
            ContextEpoch(2),
            Generation(generation),
            revision,
            entries,
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid snapshot")
    }

    fn snapshot() -> CandidateSnapshot {
        snapshot_at(3, 4)
    }

    #[test]
    fn typing_generation_updates_reuse_the_same_candidate_ui_session() {
        let initial = snapshot_at(3, 4);
        let replacement = snapshot_at(4, 5);
        assert!(same_candidate_ui_session(&initial, &replacement));

        let shared = CandidateUiShared::new(initial);
        assert!(shared.replace_snapshot(replacement));
        let current = shared.snapshot.borrow();
        let current = current.as_ref().expect("updated snapshot");
        assert_eq!(current.generation(), Generation(4));
        assert_eq!(current.revision(), 5);
    }

    #[test]
    fn late_comparison_redraws_same_revision_without_changing_baseline_or_click_token() {
        let initial = snapshot();
        let shared = CandidateUiShared::new(initial.clone());
        let mut preview = initial.clone();
        preview.set_context_preview(ime_types::ContextPreview {
            state: ime_types::ContextPreviewState::Ready,
            entries: vec![ime_types::ContextPreviewEntry {
                text: "你号".into(),
                score: 0.7,
                original_rank: 2,
                partial: false,
                consumed_input_bytes: 5,
            }],
        });
        assert!(shared.replace_snapshot(preview.clone()));
        assert_eq!(
            shared.snapshot.borrow().as_ref().unwrap().revision(),
            initial.revision()
        );
        assert_eq!(
            shared.snapshot.borrow().as_ref().unwrap().entries(),
            initial.entries()
        );
        assert!(
            !shared.replace_snapshot(preview),
            "duplicate model result need not repaint"
        );
        assert!(
            !shared.replace_snapshot(snapshot_at(2, 3)),
            "old generations remain rejected"
        );
    }

    #[test]
    fn active_candidate_session_keeps_context_identity_across_snapshot_generations() {
        let shared = CandidateUiShared::new(snapshot_at(3, 4));
        shared.set_prediction_style(true, false);

        assert!(shared.replace_snapshot(snapshot_at(4, 5)));
        assert_eq!(shared.context_id, ContextId(1));
        assert_eq!(shared.context_epoch, ContextEpoch(2));
        assert!(shared.prediction_mode.get());
        assert!(!shared.highlight_selection.get());
    }

    #[test]
    fn partial_finalize_opens_the_reused_ui_for_the_next_generation() {
        let shared = CandidateUiShared::new(snapshot_at(3, 4));
        shared
            .set_command(
                CandidateUiCommand::Finalize {
                    candidate_id: CandidateId(1),
                    revision: 4,
                },
                true,
            )
            .expect("first finalize is accepted");
        assert!(shared.take_command().is_some());

        assert!(shared.replace_snapshot(snapshot_at(4, 5)));
        shared
            .set_command(
                CandidateUiCommand::Finalize {
                    candidate_id: CandidateId(1),
                    revision: 5,
                },
                true,
            )
            .expect("new generation accepts another finalize");
    }

    #[test]
    fn next_generation_replaces_a_nonzero_page_with_its_first_page() {
        let entries = (1..=12)
            .map(|id| {
                CandidateEntry::new(
                    CandidateId(id),
                    format!("候选{id}"),
                    None,
                    1,
                    CandidateSource::Fixture,
                    1.0,
                    None,
                )
                .expect("valid entry")
            })
            .collect::<Vec<_>>();
        let second_page = CandidateSnapshot::new(
            ContextId(1),
            ContextEpoch(2),
            Generation(3),
            20,
            entries,
            CandidateId(10),
            CANDIDATE_PAGE_SIZE,
            CANDIDATE_PAGE_SIZE,
            true,
        )
        .expect("valid second page");
        let shared = CandidateUiShared::new(second_page);

        assert!(shared.replace_snapshot(snapshot_at(4, 21)));
        let current = shared.snapshot.borrow();
        let current = current.as_ref().expect("updated snapshot");
        assert_eq!(current.generation(), Generation(4));
        assert_eq!(current.revision(), 21);
        assert_eq!(current.page_start(), 0);
        assert_eq!(current.current_page(), 0);
        assert_eq!(current.selected_index(), 0);
    }

    #[test]
    fn exposes_candidate_list_without_claiming_a_window() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let object = ComObject::new(CandidateUiElement::new(snapshot(), None));
        let list = object.to_interface::<ITfCandidateListUIElementBehavior>();
        // SAFETY: generated wrappers call the live in-process test COM object.
        unsafe {
            assert_eq!(list.GetCount()?, 3);
            assert_eq!(list.GetSelection()?, 0);
            assert_eq!(list.GetString(0)?.to_string(), "你好");
            assert!(list.GetString(3).is_err());
            list.Show(true)?;
            assert!(!list.IsShown()?.as_bool());
        }
        Ok(())
    }

    #[test]
    fn behavior_queues_one_stable_id_and_rejects_duplicate_finalize() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let object = ComObject::new(CandidateUiElement::new(snapshot(), None));
        let behavior = object.to_interface::<ITfCandidateListUIElementBehavior>();
        // SAFETY: generated wrappers call the live in-process test COM object.
        unsafe {
            behavior.SetSelection(2)?;
            assert_eq!(behavior.GetSelection()?, 2);
            assert_eq!(
                behavior.GetUpdatedFlags()?,
                TF_CLUIE_SELECTION | TF_CLUIE_CURRENTPAGE
            );
        }
        assert!(matches!(
            object.get().take_command(),
            Some(CandidateUiCommand::Select {
                candidate_id: CandidateId(3),
                ..
            })
        ));
        // SAFETY: generated wrapper calls the live in-process test COM object.
        unsafe { behavior.Finalize()? };
        assert!(matches!(
            object.get().take_command(),
            Some(CandidateUiCommand::Finalize {
                candidate_id: CandidateId(3),
                ..
            })
        ));
        // SAFETY: duplicate terminal behavior must fail without queuing another action.
        assert!(unsafe { behavior.Finalize() }.is_err());
        assert_eq!(object.get().take_command(), None);
        Ok(())
    }

    #[test]
    fn exposes_windows_search_integration_contract() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let object = ComObject::new(CandidateUiElement::new(snapshot(), None));
        let integrated = object.to_interface::<ITfIntegratableCandidateListUIElement>();

        // SAFETY: generated wrappers call the live in-process test COM object.
        unsafe {
            let unsupported = integrated
                .SetIntegrationStyle(GUID::from_u128(1))
                .expect_err("unknown integration styles are not claimed");
            assert_eq!(unsupported.code(), E_NOTIMPL);
            integrated.SetIntegrationStyle(GUID_INTEGRATIONSTYLE_SEARCHBOX)?;
            assert_eq!(integrated.GetSelectionStyle()?, STYLE_ACTIVE_SELECTION);
            assert!(integrated.ShowCandidateNumbers()?.as_bool());
            assert!(
                !integrated
                    .OnKeyDown(WPARAM(0x28), LPARAM(0))
                    .expect("ownerless test element cannot consume navigation")
                    .as_bool()
            );
            integrated.FinalizeExactCompositionString()?;
        }
        assert!(matches!(
            object.get().take_command(),
            Some(CandidateUiCommand::FinalizeExact { revision: 4 })
        ));
        Ok(())
    }

    #[test]
    fn popup_failure_ends_the_already_begun_ui_element() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let manager_object = ComObject::new(TakeoverManager::new());
        let manager = manager_object.to_interface::<ITfUIElementMgr>();
        let element_object = ComObject::new(CandidateUiElement::new(snapshot(), None));
        let behavior = element_object.to_interface::<ITfCandidateListUIElementBehavior>();
        let element: ITfUIElement = behavior.cast()?;
        let mut show = BOOL(1);
        let mut element_id = u32::MAX;

        // SAFETY: all interfaces and writable output values belong to this
        // in-process test.
        unsafe { manager.BeginUIElement(&element, &mut show, &mut element_id)? };
        let error =
            end_ui_element_on_failure(&manager, element_id, || Err(Error::from_hresult(E_FAIL)))
                .expect_err("the injected popup failure must escape");

        assert_eq!(error.code(), E_FAIL);
        assert_eq!(manager_object.get().begin_count.get(), 1);
        assert_eq!(manager_object.get().end_count.get(), 1);
        assert!(manager_object.get().element.borrow().is_none());
        Ok(())
    }

    #[implement(ITfUIElementMgr)]
    struct TakeoverManager {
        _counter: ObjectCounter,
        fail_begin: bool,
        fail_update: bool,
        begin_count: Cell<u32>,
        update_count: Cell<u32>,
        end_count: Cell<u32>,
        element: RefCell<Option<ITfUIElement>>,
    }

    impl TakeoverManager {
        fn new() -> Self {
            Self::with_failures(false, false)
        }

        fn with_failures(fail_begin: bool, fail_update: bool) -> Self {
            Self {
                _counter: ObjectCounter::new(),
                fail_begin,
                fail_update,
                begin_count: Cell::new(0),
                update_count: Cell::new(0),
                end_count: Cell::new(0),
                element: RefCell::new(None),
            }
        }

        fn behavior(&self) -> Result<ITfCandidateListUIElementBehavior> {
            self.element
                .borrow()
                .as_ref()
                .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?
                .cast()
        }
    }

    impl ITfUIElementMgr_Impl for TakeoverManager_Impl {
        fn BeginUIElement(
            &self,
            element: Ref<ITfUIElement>,
            show: *mut BOOL,
            element_id: *mut u32,
        ) -> Result<()> {
            if show.is_null() || element_id.is_null() {
                return Err(Error::from_hresult(E_POINTER));
            }
            if self.fail_begin {
                return Err(Error::from_hresult(E_FAIL));
            }
            let element = element
                .cloned()
                .ok_or_else(|| Error::from_hresult(E_POINTER))?;
            self.begin_count
                .set(self.begin_count.get().saturating_add(1));
            *self.element.borrow_mut() = Some(element);
            // Host takeover is expressed by returning FALSE. The TIP must retain the logical
            // UIElement and must not create a fallback candidate HWND.
            unsafe {
                show.write(BOOL(0));
                element_id.write(0x4D02);
            }
            Ok(())
        }

        fn UpdateUIElement(&self, element_id: u32) -> Result<()> {
            if element_id != 0x4D02 || self.element.borrow().is_none() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            if self.fail_update {
                return Err(Error::from_hresult(E_FAIL));
            }
            self.update_count
                .set(self.update_count.get().saturating_add(1));
            Ok(())
        }

        fn EndUIElement(&self, element_id: u32) -> Result<()> {
            if element_id != 0x4D02 || self.element.borrow_mut().take().is_none() {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            self.end_count.set(self.end_count.get().saturating_add(1));
            Ok(())
        }

        fn GetUIElement(&self, element_id: u32) -> Result<ITfUIElement> {
            if element_id != 0x4D02 {
                return Err(Error::from_hresult(E_INVALIDARG));
            }
            self.element
                .borrow()
                .clone()
                .ok_or_else(|| Error::from_hresult(E_INVALIDARG))
        }

        fn EnumUIElements(&self) -> Result<IEnumTfUIElements> {
            Err(Error::from_hresult(E_NOTIMPL))
        }
    }

    #[test]
    fn host_takeover_keeps_logical_element_without_creating_a_window() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let manager_object = ComObject::new(TakeoverManager::new());
        let manager = manager_object.to_interface::<ITfUIElementMgr>();
        let owner = ComObject::new(TextService::new());
        let mut lifecycle = CandidateUiLifecycle::begin_with_manager(
            manager,
            None,
            snapshot(),
            "nihao".to_owned(),
            "nihao".len(),
            owner,
            None,
        )?;

        assert!(!lifecycle.service_draws());
        assert_eq!(crate::counter::counts().candidate_windows, 0);
        assert_eq!(manager_object.get().begin_count.get(), 1);

        let behavior = manager_object.get().behavior()?;
        // SAFETY: the manager owns the live in-process UIElement for this lifecycle.
        unsafe {
            assert_eq!(behavior.GetCount()?, 3);
            behavior.Show(true)?;
            assert!(!behavior.IsShown()?.as_bool());
        }

        let mut updated = snapshot();
        assert!(updated.select_index(1));
        assert!(lifecycle.update(updated)?);
        assert_eq!(manager_object.get().update_count.get(), 1);
        // SAFETY: UpdateUIElement kept the same live logical UIElement identity.
        unsafe {
            assert_eq!(behavior.GetSelection()?, 1);
            assert_eq!(behavior.GetString(1)?.to_string(), "你号");
        }
        drop(behavior);

        lifecycle.end()?;
        assert_eq!(manager_object.get().end_count.get(), 1);
        assert_eq!(crate::counter::counts().candidate_ui_elements, 0);
        assert_eq!(crate::counter::counts().candidate_windows, 0);
        // Drop is idempotent and must not send a second EndUIElement.
        drop(lifecycle);
        assert_eq!(manager_object.get().end_count.get(), 1);
        Ok(())
    }

    #[test]
    fn pending_decode_begins_one_empty_logical_element_then_updates_it_in_place() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let manager_object = ComObject::new(TakeoverManager::new());
        let manager = manager_object.to_interface::<ITfUIElementMgr>();
        let owner = ComObject::new(TextService::new());
        let mut lifecycle = CandidateUiLifecycle::begin_pending_with_manager(
            manager,
            None,
            ContextId(1),
            ContextEpoch(2),
            "n".to_owned(),
            owner,
            None,
        )?;

        let behavior = manager_object.get().behavior()?;
        // SAFETY: the manager owns the live in-process UIElement for this lifecycle.
        unsafe {
            assert_eq!(behavior.GetCount()?, 0);
            assert_eq!(behavior.GetSelection()?, 0);
            assert_eq!(behavior.GetCurrentPage()?, 0);
            assert!(behavior.GetString(0).is_err());
            assert!(behavior.Finalize().is_err());
        }
        assert_eq!(manager_object.get().begin_count.get(), 1);
        assert_eq!(manager_object.get().update_count.get(), 0);
        assert_eq!(crate::counter::counts().candidate_windows, 0);

        assert!(lifecycle.matches(&snapshot()));
        assert!(lifecycle.update_with_preedit(snapshot(), "nihao".to_owned(), "nihao".len())?);
        assert_eq!(manager_object.get().begin_count.get(), 1);
        assert_eq!(manager_object.get().update_count.get(), 1);
        // SAFETY: UpdateUIElement kept the same live logical UIElement identity.
        unsafe {
            assert_eq!(behavior.GetCount()?, 3);
            assert_eq!(behavior.GetString(0)?.to_string(), "你好");
        }

        assert!(lifecycle.reset_pending("nihaox".to_owned())?);
        assert_eq!(manager_object.get().begin_count.get(), 1);
        assert_eq!(manager_object.get().update_count.get(), 2);
        unsafe {
            assert_eq!(behavior.GetCount()?, 3);
            assert_eq!(behavior.GetString(0)?.to_string(), "你好");
            assert!(behavior.SetSelection(0).is_err());
            assert!(behavior.Finalize().is_err());
        }
        drop(behavior);

        lifecycle.end()?;
        assert_eq!(manager_object.get().end_count.get(), 1);
        Ok(())
    }

    #[test]
    fn async_generations_emit_one_begin_many_updates_and_one_end() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let manager_object = ComObject::new(TakeoverManager::new());
        let manager = manager_object.to_interface::<ITfUIElementMgr>();
        let owner = ComObject::new(TextService::new());
        let mut lifecycle = CandidateUiLifecycle::begin_with_manager(
            manager,
            None,
            snapshot_at(3, 4),
            "nih".to_owned(),
            "nih".len(),
            owner,
            None,
        )?;

        assert!(lifecycle.update(snapshot_at(4, 5))?);
        assert!(lifecycle.update(snapshot_at(5, 6))?);
        assert_eq!(manager_object.get().begin_count.get(), 1);
        assert_eq!(manager_object.get().update_count.get(), 2);
        assert_eq!(manager_object.get().end_count.get(), 0);

        lifecycle.end()?;
        assert_eq!(manager_object.get().begin_count.get(), 1);
        assert_eq!(manager_object.get().update_count.get(), 2);
        assert_eq!(manager_object.get().end_count.get(), 1);
        Ok(())
    }

    #[test]
    fn host_begin_failure_leaks_no_candidate_ui_or_window() {
        let _counter_guard = crate::counter::test_counter_guard();
        let manager_object = ComObject::new(TakeoverManager::with_failures(true, false));
        let manager = manager_object.to_interface::<ITfUIElementMgr>();
        let owner = ComObject::new(TextService::new());

        assert!(
            CandidateUiLifecycle::begin_with_manager(
                manager,
                None,
                snapshot(),
                String::new(),
                0,
                owner,
                None
            )
            .is_err()
        );
        assert_eq!(manager_object.get().begin_count.get(), 0);
        assert_eq!(crate::counter::counts().candidate_ui_elements, 0);
        assert_eq!(crate::counter::counts().candidate_windows, 0);
    }

    #[test]
    fn host_update_failure_can_end_once_and_release_candidate_ui() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let manager_object = ComObject::new(TakeoverManager::with_failures(false, true));
        let manager = manager_object.to_interface::<ITfUIElementMgr>();
        let owner = ComObject::new(TextService::new());
        let mut lifecycle = CandidateUiLifecycle::begin_with_manager(
            manager,
            None,
            snapshot(),
            String::new(),
            0,
            owner,
            None,
        )?;

        let mut updated = snapshot();
        assert!(updated.select_index(1));
        assert!(lifecycle.update(updated).is_err());
        lifecycle.end()?;
        assert_eq!(manager_object.get().end_count.get(), 1);
        assert_eq!(crate::counter::counts().candidate_ui_elements, 0);
        assert_eq!(crate::counter::counts().candidate_windows, 0);
        drop(lifecycle);
        assert_eq!(manager_object.get().end_count.get(), 1);
        Ok(())
    }

    #[test]
    fn host_takeover_lifecycle_100_has_no_candidate_object_drift() -> Result<()> {
        let _counter_guard = crate::counter::test_counter_guard();
        let manager_object = ComObject::new(TakeoverManager::new());
        let manager = manager_object.to_interface::<ITfUIElementMgr>();

        for round in 0..100 {
            let owner = ComObject::new(TextService::new());
            let mut lifecycle = CandidateUiLifecycle::begin_with_manager(
                manager.clone(),
                None,
                snapshot(),
                String::new(),
                0,
                owner,
                None,
            )?;
            let mut updated = snapshot();
            assert!(updated.select_index((round % 3) as usize));
            assert!(lifecycle.update(updated)?);
            lifecycle.end()?;
            assert_eq!(crate::counter::counts().candidate_ui_elements, 0);
            assert_eq!(crate::counter::counts().candidate_windows, 0);
        }

        assert_eq!(manager_object.get().begin_count.get(), 100);
        assert_eq!(manager_object.get().update_count.get(), 100);
        assert_eq!(manager_object.get().end_count.get(), 100);
        Ok(())
    }

    #[test]
    fn ready_rerank_preview_payload_encodes_and_validates_with_bounds() {
        let mut snap = snapshot();
        snap.set_rerank_preview(ime_types::ContextPreview {
            state: ime_types::ContextPreviewState::Ready,
            entries: vec![ime_types::ContextPreviewEntry {
                text: "字".repeat(MAX_DECODE_CANDIDATE_CHARS + 12),
                score: 0.9,
                original_rank: 1,
                partial: false,
                consumed_input_bytes: 0,
            }],
        });
        let payload = to_rerank_preview_payload(&snap.rerank_preview().unwrap()).expect("preview");
        assert_eq!(
            payload.candidates[0].text.chars().count(),
            MAX_DECODE_CANDIDATE_CHARS
        );
        assert_eq!(payload.candidates[0].consumed_input_bytes, 1);

        let shared = CandidateUiShared::new(snap);
        let mut update = shared
            .build_hosted_update(
                RECT {
                    left: 10,
                    top: 20,
                    right: 10,
                    bottom: 40,
                },
                None,
            )
            .expect("update payload");
        update.frontend_session_id = 1;
        update.thread_id = 1;
        let encoded = update.encode().expect("encode CandidateUiUpdatePayload");
        let decoded = CandidateUiUpdatePayload::decode(&encoded).expect("decode validates");
        let rerank = decoded.rerank_preview.expect("rerank present");
        assert_eq!(
            rerank.candidates[0].text.chars().count(),
            MAX_DECODE_CANDIDATE_CHARS
        );
        assert_eq!(rerank.candidates[0].consumed_input_bytes, 1);
    }

    #[test]
    fn build_hosted_update_sanitizes_oversized_text_empty_annotation_and_control_subtitle() {
        let entry = CandidateEntry::new(
            CandidateId(1),
            "测".repeat(120),
            Some(String::new()),
            1,
            CandidateSource::Fixture,
            1.0,
            None,
        )
        .expect("valid entry")
        .with_subtitle(Some("李白\n《静夜思》\t".repeat(10)));
        let snap = CandidateSnapshot::new(
            ContextId(1),
            ContextEpoch(2),
            Generation(1),
            1,
            vec![entry],
            CandidateId(1),
            0,
            CANDIDATE_PAGE_SIZE,
            false,
        )
        .expect("valid snapshot");
        let shared = CandidateUiShared::new(snap);
        let mut update = shared
            .build_hosted_update(
                RECT {
                    left: 10,
                    top: 20,
                    right: 12,
                    bottom: 40,
                },
                None,
            )
            .expect("update payload");
        update.frontend_session_id = 1;
        update.thread_id = 1;

        assert!(update.validate().is_ok());
        assert!(update.encode().is_ok());
        assert_eq!(update.rows.len(), 1);
        let row = &update.rows[0];
        assert!(!row.text.is_empty());
        assert!(row.text.len() <= MAX_DECODE_CANDIDATE_UTF8_BYTES);
        assert_eq!(row.annotation, None);
        let subtitle = row.subtitle.as_deref().expect("sanitized subtitle present");
        assert!(!subtitle.is_empty());
        assert!(subtitle.len() <= MAX_CANDIDATE_SUBTITLE_UTF8_BYTES);
        assert!(!subtitle.chars().any(char::is_control));
    }
}
