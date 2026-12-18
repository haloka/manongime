use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::panic::{AssertUnwindSafe, catch_unwind};

use ime_ipc_protocol::{MAX_CONTEXT_SNAPSHOT_CHARS, MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS};
use windows::Win32::Foundation::{E_FAIL, E_UNEXPECTED, HWND, RECT};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::TextServices::{
    GUID_PROP_ATTRIBUTE, GUID_PROP_INPUTSCOPE, INSERT_TEXT_AT_SELECTION_FLAGS, IS_ALPHANUMERIC_PIN,
    IS_ALPHANUMERIC_PIN_SET, IS_NUMERIC_PASSWORD, IS_NUMERIC_PIN, IS_PASSWORD, ITfComposition,
    ITfCompositionSink, ITfContext, ITfContextComposition, ITfEditSession, ITfEditSession_Impl,
    ITfInputScope, ITfInsertAtSelection, ITfRange, InputScope, TF_AE_END, TF_ANCHOR_END,
    TF_ANCHOR_START, TF_DEFAULT_SELECTION, TF_ES_ASYNCDONTCARE, TF_ES_READ, TF_ES_READWRITE,
    TF_ES_SYNC, TF_IAS_NO_DEFAULT_COMPOSITION, TF_IAS_QUERYONLY, TF_SELECTION, TF_SELECTIONSTYLE,
    TF_ST_CORRECTION,
};
use ime_types::{ActionAck, CandidateId, DocumentAction, DocumentActionKind, FaultReason};
use windows::core::{BOOL, ComObject, Error, IUnknown, Interface, Result, implement};

use crate::commit_record::{ActionId, Landed};
use crate::counter::ObjectCounter;
use crate::service::{
    TextService, acknowledge_action, active_client_id, current_composition, display_attribute_atom,
    ensure_owner_thread, fail_action, set_composition, set_ending_composition, validate_action,
};

const COMPOSITION_CORRECTION_FLAGS: u32 = TF_ST_CORRECTION;
const INITIAL_INSERT_FLAGS: INSERT_TEXT_AT_SELECTION_FLAGS = TF_IAS_NO_DEFAULT_COMPOSITION;
const DOCUMENT_CONTEXT_UTF16_LOOKBACK: i32 = 1024;
/// Enough UTF-16 units for the few characters right of the caret that a request carries.
const DOCUMENT_CONTEXT_UTF16_LOOKAHEAD: i32 = 2 * MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS as i32;
const MAX_INPUT_SCOPES: u32 = 64;

#[implement(ITfEditSession)]
struct EditSession {
    _counter: ObjectCounter,
    owner: ComObject<TextService>,
    context: ITfContext,
    action: DocumentAction,
}

#[derive(Debug, Eq, PartialEq)]
enum EnhancementContext {
    SensitiveBaseOnly,
    UnknownScope,
    WithoutContext,
    WithContext(String),
}

fn resolve_enhancement_context<E>(
    sensitive: std::result::Result<bool, E>,
    read_context: impl FnOnce() -> std::result::Result<String, E>,
) -> EnhancementContext {
    match sensitive {
        Ok(true) => EnhancementContext::SensitiveBaseOnly,
        Ok(false) => match read_context() {
            Ok(context) => EnhancementContext::WithContext(context),
            Err(_) => EnhancementContext::WithoutContext,
        },
        Err(_) => EnhancementContext::UnknownScope,
    }
}

pub fn request_document_action(
    owner: ComObject<TextService>,
    context: ITfContext,
    action: DocumentAction,
) -> Result<()> {
    let client_id = active_client_id(owner.get())?;
    // The commit record (docs/140) counts the action from here until its session reports back.
    let service = owner.clone();
    let pending = service.get().note_action_requested(&action);
    let session: ITfEditSession = EditSession {
        _counter: ObjectCounter::new(),
        owner,
        context: context.clone(),
        action,
    }
    .into();
    let flags = TF_ES_ASYNCDONTCARE | TF_ES_READWRITE;
    // SAFETY: session and context are owned references and the client id belongs to this TIP.
    let result = unsafe { context.RequestEditSession(client_id, &session, flags) }
        .and_then(|session_hr| session_hr.ok());
    if result.is_err() {
        // Refused, or run and failed: either way the document is not known to have taken it.
        service.get().settle_action(pending, Landed::Lost);
    }
    result
}

/// Reports an action as lost unless its session says otherwise before it ends.
struct PendingAction<'a> {
    service: &'a TextService,
    id: Option<ActionId>,
}

impl Drop for PendingAction<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.service.settle_action(id, Landed::Lost);
        }
    }
}

#[implement(ITfEditSession)]
struct CleanupEditSession {
    _counter: ObjectCounter,
    composition: ITfComposition,
}

#[implement(ITfEditSession)]
struct OutputScriptEditSession {
    _counter: ObjectCounter,
    owner: ComObject<TextService>,
    context: ITfContext,
    composition: ITfComposition,
}

pub(crate) fn request_output_script_refresh(
    owner: ComObject<TextService>,
    context: ITfContext,
    composition: ITfComposition,
) -> Result<()> {
    let client_id = active_client_id(owner.get())?;
    let session: ITfEditSession = OutputScriptEditSession {
        _counter: ObjectCounter::new(),
        owner,
        context: context.clone(),
        composition,
    }
    .into();
    // SAFETY: the session owns the exact context/composition and requests a TSF write cookie.
    unsafe {
        context.RequestEditSession(client_id, &session, TF_ES_ASYNCDONTCARE | TF_ES_READWRITE)?
    }
    .ok()
}

impl ITfEditSession_Impl for OutputScriptEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        catch_unwind(AssertUnwindSafe(|| {
            let service = self.owner.get();
            ensure_owner_thread(service)?;
            if service.is_fatal_inert() {
                return Ok(());
            }
            service.note_own_edit();
            // Read the current preedit at execution time. A retired/replaced composition cannot
            // be modified, and no core action is acknowledged by this presentation-only edit.
            if let Some(text) = service.output_script_preedit(&self.context, &self.composition) {
                let utf16: Vec<u16> = text.encode_utf16().collect();
                // SAFETY: TSF supplied write access to the still-current owned composition.
                let range = unsafe { self.composition.GetRange()? };
                // SAFETY: the owned range and UTF-16 buffer live through this write-cookie call.
                unsafe {
                    range.SetText(ec, COMPOSITION_CORRECTION_FLAGS, &utf16)?;
                }
                let _ = set_caret_after_range(&self.context, ec, &range);
                service.refresh_candidate_window(&self.context, ec);
            }
            Ok(())
        }))
        .unwrap_or_else(|_| Err(Error::from_hresult(E_FAIL)))
    }
}

pub fn request_composition_cleanup(
    context: &ITfContext,
    composition: ITfComposition,
    client_id: u32,
) -> Result<()> {
    let session: ITfEditSession = CleanupEditSession {
        _counter: ObjectCounter::new(),
        composition,
    }
    .into();
    let flags = TF_ES_SYNC | TF_ES_READWRITE;
    // SAFETY: the session owns the composition reference and client id belongs to this TIP.
    let session_hr = unsafe { context.RequestEditSession(client_id, &session, flags)? };
    session_hr.ok()
}

#[implement(ITfEditSession)]
struct ReconvertEditSession {
    _counter: ObjectCounter,
    owner: ComObject<TextService>,
    context: ITfContext,
    expected_text: String,
    raw_pinyin: String,
    rejected_id: Option<CandidateId>,
}

pub fn request_reconvert_action(
    owner: ComObject<TextService>,
    context: ITfContext,
    expected_text: String,
    raw_pinyin: String,
    rejected_id: Option<CandidateId>,
) -> Result<()> {
    let client_id = active_client_id(owner.get())?;
    let session: ITfEditSession = ReconvertEditSession {
        _counter: ObjectCounter::new(),
        owner,
        context: context.clone(),
        expected_text,
        raw_pinyin,
        rejected_id,
    }
    .into();
    let flags = TF_ES_SYNC | TF_ES_READWRITE;
    // SAFETY: the session/context are owned references and the client id belongs to this TIP.
    let session_hr = unsafe { context.RequestEditSession(client_id, &session, flags)? };
    session_hr.ok()
}

impl ITfEditSession_Impl for ReconvertEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        match catch_unwind(AssertUnwindSafe(|| self.do_reconvert(ec))) {
            Ok(result) => result,
            Err(_) => {
                self.owner.get().mark_fatal_inert(FaultReason::PanicCaught);
                Err(Error::from_hresult(E_FAIL))
            }
        }
    }
}

impl ReconvertEditSession {
    fn do_reconvert(&self, ec: u32) -> Result<()> {
        let service = self.owner.get();
        ensure_owner_thread(service)?;
        if service.is_fatal_inert() || current_composition(service).is_some() {
            return Ok(());
        }
        let expected_utf16: Vec<u16> = self.expected_text.encode_utf16().collect();
        if expected_utf16.is_empty() || expected_utf16.len() > 256 {
            return Ok(());
        }
        let mut selection = [TF_SELECTION::default()];
        let mut fetched = 0_u32;
        // SAFETY: `selection` and `fetched` are valid writable buffers and `ec` is a write cookie.
        let sel_res = unsafe {
            self.context
                .GetSelection(ec, TF_DEFAULT_SELECTION, &mut selection, &mut fetched)
        };
        let sel_range = unsafe { ManuallyDrop::take(&mut selection[0].range) };
        if sel_res.is_err() || fetched != 1 {
            return Ok(());
        }
        let Some(sel_range) = sel_range else {
            return Ok(());
        };
        // SAFETY: `sel_range` belongs to this edit session context.
        if unsafe { sel_range.IsEmpty(ec) }.map(BOOL::as_bool) != Ok(true) {
            return Ok(());
        }
        if !matches!(input_scope_is_sensitive(&self.context, &sel_range, ec), Ok(false)) {
            return Ok(());
        }
        // SAFETY: `sel_range` is valid in this edit cookie.
        let check_range = unsafe { sel_range.Clone()? };
        let wanted = -(expected_utf16.len() as i32);
        let mut shifted = 0_i32;
        // SAFETY: null halt condition performs a bounded character shift inside the context.
        if unsafe { check_range.ShiftStart(ec, wanted, &mut shifted, std::ptr::null()) }.is_err()
            || shifted != wanted
        {
            return Ok(());
        }
        let mut buf = vec![0_u16; expected_utf16.len()];
        let mut read = 0_u32;
        // SAFETY: `buf` matches `expected_utf16.len()` and `read` receives written count.
        if unsafe { check_range.GetText(ec, 0, &mut buf, &mut read) }.is_err()
            || read as usize != expected_utf16.len()
            || buf != expected_utf16
        {
            return Ok(());
        }

        let (enhancement_context, right_context) =
            surroundings_for_range(&self.context, &check_range, ec);
        if matches!(
            enhancement_context,
            EnhancementContext::SensitiveBaseOnly | EnhancementContext::UnknownScope
        ) {
            return Ok(());
        }
        let Some(action) = service.prepare_reconvert_start(&self.raw_pinyin, self.rejected_id)
        else {
            return Ok(());
        };

        service.note_own_edit();
        let raw_utf16: Vec<u16> = self.raw_pinyin.encode_utf16().collect();
        // SAFETY: `check_range` exactly spans the verified committed text in this write session.
        if let Err(err) = unsafe { check_range.SetText(ec, COMPOSITION_CORRECTION_FLAGS, &raw_utf16) }
        {
            service.rollback_failed_reconvert(action.generation);
            return Err(err);
        }
        let composition_context: ITfContextComposition = self.context.cast()?;
        let sink: ITfCompositionSink = self.owner.to_interface();
        // SAFETY: interfaces belong to this context and write edit session.
        let composition = match unsafe { composition_context.StartComposition(ec, &check_range, &sink) } {
            Ok(comp) => comp,
            Err(err) => {
                // SAFETY: revert to exact pre-reconvert text if host refuses composition.
                let _ = unsafe { check_range.SetText(ec, COMPOSITION_CORRECTION_FLAGS, &expected_utf16) };
                let _ = set_caret_after_range(&self.context, ec, &check_range);
                service.rollback_failed_reconvert(action.generation);
                return Err(err);
            }
        };
        apply_display_attribute_to_range(service, &self.context, ec, &check_range);
        set_composition(service, Some(composition));
        let _ = set_caret_after_range(&self.context, ec, &check_range);
        let _ = acknowledge_action(service, &action);
        service.note_composition_started();
        dispatch_surroundings_and_ui(
            self.owner.clone(),
            &self.context,
            ec,
            true,
            enhancement_context,
            right_context,
        );
        Ok(())
    }
}

#[implement(ITfEditSession)]
struct ContextScopeProbeEditSession {
    _counter: ObjectCounter,
    owner: ComObject<TextService>,
    context: ITfContext,
}

pub fn request_context_scope_probe(owner: ComObject<TextService>, context: ITfContext) {
    let Ok(client_id) = active_client_id(owner.get()) else {
        return;
    };
    let session: ITfEditSession = ContextScopeProbeEditSession {
        _counter: ObjectCounter::new(),
        owner,
        context: context.clone(),
    }
    .into();
    let flags = TF_ES_ASYNCDONTCARE | TF_ES_READ;
    // SAFETY: best-effort read-only probe of the newly focused context's InputScope.
    let _ = unsafe { context.RequestEditSession(client_id, &session, flags) };
}

impl ITfEditSession_Impl for ContextScopeProbeEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        match catch_unwind(AssertUnwindSafe(|| {
            let service = self.owner.get();
            ensure_owner_thread(service)?;
            if service.is_fatal_inert() {
                return Ok(());
            }
            let mut selection = [TF_SELECTION::default()];
            let mut fetched = 0_u32;
            // SAFETY: `selection` and `fetched` are valid writable buffers and `ec` is a read cookie.
            let sel_res = unsafe {
                self.context
                    .GetSelection(ec, TF_DEFAULT_SELECTION, &mut selection, &mut fetched)
            };
            let sel_range = unsafe { ManuallyDrop::take(&mut selection[0].range) };
            if sel_res.is_ok()
                && fetched == 1
                && let Some(range) = sel_range
                && let Ok(sensitive) = input_scope_is_sensitive(&self.context, &range, ec)
            {
                service.update_context_sensitivity(&self.context, sensitive);
            }
            Ok(())
        })) {
            Ok(result) => result,
            Err(_) => {
                self.owner.get().mark_fatal_inert(FaultReason::PanicCaught);
                Err(Error::from_hresult(E_FAIL))
            }
        }
    }
}

#[implement(ITfEditSession)]
struct LayoutRefreshEditSession {
    _counter: ObjectCounter,
    owner: ComObject<TextService>,
    context: ITfContext,
    token: u64,
}

pub fn request_candidate_layout_refresh(
    owner: ComObject<TextService>,
    context: ITfContext,
    token: u64,
) -> Result<()> {
    let client_id = active_client_id(owner.get())?;
    let session: ITfEditSession = LayoutRefreshEditSession {
        _counter: ObjectCounter::new(),
        owner,
        context: context.clone(),
        token,
    }
    .into();
    let flags = TF_ES_ASYNCDONTCARE | TF_ES_READ;
    // SAFETY: the session/context are owned references and the client id belongs to this TIP.
    let session_hr = unsafe { context.RequestEditSession(client_id, &session, flags)? };
    session_hr.ok()
}

pub fn erase_terminated_composition(composition: &ITfComposition, ec: u32) -> Result<()> {
    // SAFETY: OnCompositionTerminated supplies a write cookie for the context that owns this
    // composition. TSF explicitly permits the sink to erase the affected text in that callback.
    let range = unsafe { composition.GetRange()? };
    // SAFETY: range belongs to the terminated composition and ec is its callback write cookie.
    unsafe { range.SetText(ec, COMPOSITION_CORRECTION_FLAGS, &[]) }
}

impl Drop for LayoutRefreshEditSession {
    fn drop(&mut self) {
        self.owner
            .get()
            .abandon_candidate_layout_refresh(self.token);
    }
}

impl ITfEditSession_Impl for LayoutRefreshEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        match catch_unwind(AssertUnwindSafe(|| {
            let service = self.owner.get();
            ensure_owner_thread(service)?;
            if service.is_fatal_inert() {
                service.abandon_candidate_layout_refresh(self.token);
                return Ok(());
            }
            service.complete_candidate_layout_refresh(&self.context, self.token, ec);
            Ok(())
        })) {
            Ok(result) => result,
            Err(_) => {
                self.owner.get().mark_fatal_inert(FaultReason::PanicCaught);
                Err(Error::from_hresult(E_FAIL))
            }
        }
    }
}

impl ITfEditSession_Impl for CleanupEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: composition belongs to the exact context that granted this write cookie.
            let range = unsafe { self.composition.GetRange()? };
            // SAFETY: an empty slice deletes only the owned composition range.
            unsafe { range.SetText(ec, COMPOSITION_CORRECTION_FLAGS, &[])? };
            // SAFETY: the write cookie belongs to this synchronous edit session.
            unsafe { self.composition.EndComposition(ec) }
        }))
        .unwrap_or_else(|_| Err(Error::from_hresult(E_FAIL)))
    }
}

impl ITfEditSession_Impl for EditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> Result<()> {
        match catch_unwind(AssertUnwindSafe(|| self.do_edit_session(ec))) {
            Ok(result) => result,
            Err(_) => {
                self.owner.get().mark_fatal_inert(FaultReason::PanicCaught);
                Err(Error::from_hresult(E_FAIL))
            }
        }
    }
}

impl EditSession_Impl {
    fn do_edit_session(&self, ec: u32) -> Result<()> {
        let service = self.owner.get();
        ensure_owner_thread(service)?;
        // The selection this session moves is not a Shift+click (docs/157).
        service.note_own_edit();
        // Every way out of this session below tells the commit record how the action ended.
        let mut pending_action = PendingAction {
            service,
            id: Some(crate::service::action_id(&self.action)),
        };
        if service.is_fatal_inert() {
            return Err(Error::from_hresult(E_FAIL));
        }
        match validate_action(service, &self.action) {
            ActionAck::StaleContext => return Ok(()),
            ActionAck::SequenceViolation => {
                service.mark_fatal_inert(FaultReason::SequenceViolation);
                return Err(Error::from_hresult(E_UNEXPECTED));
            }
            ActionAck::Applied => {}
        }

        // Read the input scope while the composition range still exists. Any lookup failure is
        // fail-closed: conversion may continue, but the selection is never learned.
        let selection_learning_allowed =
            self.action.selected_candidate_id.is_some() && self.selection_learning_allowed(ec);
        // Typing-speed counts (docs/120) fail closed the same way and skip password/PIN scopes.
        let typing_counted = match &self.action.kind {
            DocumentActionKind::Commit { text } | DocumentActionKind::Insert { text }
                if !text.is_empty()
                    && ime_preferences_windows::current()
                        .preferences
                        .toolbar
                        .speedometer =>
            {
                selection_learning_allowed || self.output_scope_is_ordinary(ec)
            }
            _ => false,
        };
        let output_scope_sensitive = matches!(
            self.action.kind,
            DocumentActionKind::Commit { .. } | DocumentActionKind::Insert { .. }
        )
        .then(|| self.output_scope_sensitivity(ec))
        .flatten();
        // What this IME typed is kept in memory (docs/140) on the same terms, whatever the
        // speedometer setting: only where the scope is known to be ordinary.
        let output_kept = matches!(
            self.action.kind,
            DocumentActionKind::Commit { .. } | DocumentActionKind::Insert { .. }
        ) && (selection_learning_allowed
            || typing_counted
            || output_scope_sensitive == Some(false));

        // Read surrounding text before the first preedit character mutates the document. Some
        // Chromium/Electron text stores allow a query-only insertion range to move into preceding
        // text, but restrict that movement once the returned range belongs to a live composition.
        // Updates already have a composition and use its current start before replacement.
        // The text right of the caret is read at the same moment and from the same range.
        let pre_mutation_surroundings = match self.action.kind {
            DocumentActionKind::Start { .. } => Some(self.selection_surroundings(ec)),
            DocumentActionKind::Update { .. } => Some(self.composition_surroundings(ec)),
            DocumentActionKind::Commit { .. }
            | DocumentActionKind::Insert { .. }
            | DocumentActionKind::Cancel => None,
        };

        let output_kind = service.output_action_kind(&self.action.kind);
        let capture_post_commit = output_kept
            && match &output_kind {
                DocumentActionKind::Commit { text } | DocumentActionKind::Insert { text } => {
                    should_capture_post_commit(text)
                }
                _ => false,
            };
        let mut post_commit_anchor: Option<(RECT, Option<HWND>)> = None;
        let mut post_commit_left: Option<String> = None;
        let result = match &output_kind {
            DocumentActionKind::Start { preedit } => self.start(ec, preedit),
            DocumentActionKind::Update { preedit } => self.replace(ec, preedit),
            DocumentActionKind::Commit { text } => {
                self.finish_capturing(ec, text, capture_post_commit, &mut post_commit_anchor, &mut post_commit_left)
            }
            DocumentActionKind::Insert { text } => {
                self.insert_capturing(ec, text, capture_post_commit, &mut post_commit_anchor, &mut post_commit_left)
            }
            DocumentActionKind::Cancel => self.finish(ec, ""),
        };
        if let Err(error) = result {
            fail_action(service, FaultReason::InvalidRange);
            return Err(error);
        }
        if acknowledge_action(service, &self.action) != ActionAck::Applied {
            service.mark_fatal_inert(FaultReason::SequenceViolation);
            return Err(Error::from_hresult(E_UNEXPECTED));
        }
        if let Some(id) = pending_action.id.take() {
            let landed = match &output_kind {
                DocumentActionKind::Commit { text } | DocumentActionKind::Insert { text } => {
                    if output_kept {
                        Landed::Text(text)
                    } else {
                        Landed::Lost
                    }
                }
                DocumentActionKind::Start { .. }
                | DocumentActionKind::Update { .. }
                | DocumentActionKind::Cancel => Landed::Nothing,
            };
            service.settle_action(id, landed);
        }
        if selection_learning_allowed && let Some(candidate_id) = self.action.selected_candidate_id
        {
            service.record_candidate_selection(
                self.action.context_id,
                self.action.generation,
                candidate_id,
            );
        }
        match &output_kind {
            DocumentActionKind::Start { .. } => service.note_composition_started(),
            DocumentActionKind::Update { .. } => {}
            DocumentActionKind::Commit { text } | DocumentActionKind::Insert { text } => {
                if typing_counted {
                    service.record_typed_output(crate::typing_stats::output_units(text));
                }
                service.note_composition_ended();
            }
            DocumentActionKind::Cancel => service.note_composition_ended(),
        }
        match self.action.kind {
            DocumentActionKind::Start { .. } | DocumentActionKind::Update { .. } => {
                // Base conversion is authoritative and must not disappear just because a host
                // rejects optional surrounding-text reads. Explicit password/PIN scopes get a
                // base-only Decode: no surrounding text, contextual or personal ranking,
                // observation, or learning crosses the TIP boundary. IS_PRIVATE is ordinary.
                let (enhancement_context, right_context) = pre_mutation_surroundings.map_or_else(
                    || self.composition_surroundings(ec),
                    |(context, right_context)| {
                        let mut retried_right_context = None;
                        let context = retry_enhancement_context_without_context(context, || {
                            let (context, right_context) = self.composition_surroundings(ec);
                            retried_right_context = Some(right_context);
                            context
                        });
                        let right_context = if right_context.is_empty() {
                            retried_right_context.unwrap_or_default()
                        } else {
                            right_context
                        };
                        (context, right_context)
                    },
                );
                dispatch_surroundings_and_ui(
                    self.owner.clone(),
                    &self.context,
                    ec,
                    matches!(self.action.kind, DocumentActionKind::Start { .. }),
                    enhancement_context,
                    right_context,
                );
            }
            DocumentActionKind::Commit { .. } | DocumentActionKind::Insert { .. } => {
                service.cancel_current_enhancements();
                service.sync_candidate_ui(self.owner.clone());
                if let Some(sensitive) = output_scope_sensitive {
                    service.update_context_sensitivity(&self.context, sensitive);
                }
                if output_kept {
                    let committed = match &self.action.kind {
                        DocumentActionKind::Commit { text }
                        | DocumentActionKind::Insert { text } => text.as_str(),
                        _ => "",
                    };
                    let document_committed = match &output_kind {
                        DocumentActionKind::Commit { text }
                        | DocumentActionKind::Insert { text } => text.as_str(),
                        _ => committed,
                    };
                    if let Some(output_committed) = committed_text_for_reconvert(
                        &self.action.kind,
                        &output_kind,
                        self.action.selected_candidate_id,
                    ) {
                        service.note_commit_reconvert_snapshot(
                            self.action.context_id,
                            output_committed,
                        );
                    }
                    service.on_ordinary_text_committed(
                        self.owner.clone(),
                        &self.action,
                        committed,
                        document_committed,
                        post_commit_anchor,
                        post_commit_left,
                    );
                } else {
                    service.clear_reconvert_snapshot();
                    service.clear_idle_left_ascii_tail();
                    service.dismiss_prediction(true);
                }
            }
            DocumentActionKind::Cancel => {
                service.cancel_current_enhancements();
                service.sync_candidate_ui(self.owner.clone());
                service.dismiss_prediction(true);
            }
        }
        Ok(())
    }

    fn selection_learning_allowed(&self, ec: u32) -> bool {
        let Some(composition) = current_composition(self.owner.get()) else {
            return false;
        };
        // SAFETY: the service owns this live composition for the current edit session.
        let Ok(range) = (unsafe { composition.GetRange() }) else {
            return false;
        };
        matches!(
            input_scope_is_sensitive(&self.context, &range, ec),
            Ok(false)
        )
    }

    /// Commit reads the scope of the live composition, Insert the scope at the selection.
    fn output_scope_sensitivity(&self, ec: u32) -> Option<bool> {
        if let Some(composition) = current_composition(self.owner.get()) {
            // SAFETY: the service owns this live composition for the current edit session.
            let range = unsafe { composition.GetRange() }.ok()?;
            return input_scope_is_sensitive(&self.context, &range, ec).ok();
        }
        let insert = self.context.cast::<ITfInsertAtSelection>().ok()?;
        let empty = [];
        // SAFETY: QUERYONLY does not mutate the document; the range belongs to this edit cookie.
        let range = unsafe { insert.InsertTextAtSelection(ec, TF_IAS_QUERYONLY, &empty) }.ok()?;
        input_scope_is_sensitive(&self.context, &range, ec).ok()
    }

    fn output_scope_is_ordinary(&self, ec: u32) -> bool {
        self.output_scope_sensitivity(ec) == Some(false)
    }

    /// The text before the open composition and the few characters after it.
    fn composition_surroundings(&self, ec: u32) -> (EnhancementContext, String) {
        let Some(composition) = current_composition(self.owner.get()) else {
            return (EnhancementContext::UnknownScope, String::new());
        };
        // SAFETY: the service owns this composition and ec is live for its exact context.
        let Ok(range) = (unsafe { composition.GetRange() }) else {
            return (EnhancementContext::UnknownScope, String::new());
        };
        self.surroundings(&range, ec)
    }

    /// The same around the place where the first preedit character is about to be inserted.
    fn selection_surroundings(&self, ec: u32) -> (EnhancementContext, String) {
        let Ok(insert) = self.context.cast::<ITfInsertAtSelection>() else {
            return (EnhancementContext::UnknownScope, String::new());
        };
        let empty = [];
        // SAFETY: QUERYONLY does not mutate the document. The returned range identifies where the
        // first preedit character would be inserted and belongs to this live edit cookie.
        let Ok(range) = (unsafe { insert.InsertTextAtSelection(ec, TF_IAS_QUERYONLY, &empty) })
        else {
            return (EnhancementContext::UnknownScope, String::new());
        };
        self.surroundings(&range, ec)
    }

    fn surroundings(&self, range: &ITfRange, ec: u32) -> (EnhancementContext, String) {
        surroundings_for_range(&self.context, range, ec)
    }
}

fn surroundings_for_range(
    context_obj: &ITfContext,
    range: &ITfRange,
    ec: u32,
) -> (EnhancementContext, String) {
    let context =
        resolve_enhancement_context(input_scope_is_sensitive(context_obj, range, ec), || {
            read_left_context(range, ec)
        });
    // Only a scope known to be ordinary is read on its other side as well. A text store that
    // refuses the read leaves the request as it was before the right side was read at all.
    let right_context = match context {
        EnhancementContext::WithContext(_) | EnhancementContext::WithoutContext => {
            read_right_context(range, ec).unwrap_or_default()
        }
        EnhancementContext::SensitiveBaseOnly | EnhancementContext::UnknownScope => String::new(),
    };
    (context, right_context)
}

fn apply_display_attribute_to_range(
    service: &TextService,
    context: &ITfContext,
    ec: u32,
    range: &ITfRange,
) {
    let Some(atom) = display_attribute_atom(service) else {
        return;
    };
    // SAFETY: the context and property identifier belong to this write edit session.
    if let Ok(property) = unsafe { context.GetProperty(&GUID_PROP_ATTRIBUTE) } {
        let value = VARIANT::from(atom as i32);
        // SAFETY: range belongs to this context and value lives for the call.
        let _ = unsafe { property.SetValue(ec, range, &value) };
    }
}

pub(crate) fn committed_text_for_reconvert<'a>(
    raw_kind: &DocumentActionKind,
    output_kind: &'a DocumentActionKind,
    selected_candidate_id: Option<CandidateId>,
) -> Option<&'a str> {
    if !matches!(raw_kind, DocumentActionKind::Commit { .. }) || selected_candidate_id.is_none() {
        return None;
    }
    match output_kind {
        DocumentActionKind::Commit { text } | DocumentActionKind::Insert { text } => {
            Some(text.as_str())
        }
        _ => None,
    }
}

fn dispatch_surroundings_and_ui(
    owner: ComObject<TextService>,
    context: &ITfContext,
    ec: u32,
    starts_composition: bool,
    enhancement_context: EnhancementContext,
    right_context: String,
) {
    let service = owner.get();
    let explicit_sensitive = matches!(enhancement_context, EnhancementContext::SensitiveBaseOnly);
    let left_context = match enhancement_context {
        EnhancementContext::SensitiveBaseOnly | EnhancementContext::UnknownScope => None,
        EnhancementContext::WithoutContext => Some(None),
        EnhancementContext::WithContext(left_context) => Some(Some(left_context)),
    };
    match left_context {
        None => {
            if explicit_sensitive {
                service.update_context_sensitivity(context, true);
            }
            service.forget_document_surroundings(starts_composition);
            service.request_current_enhancements(None, "", true);
        }
        Some(left_context) => {
            service.update_context_sensitivity(context, false);
            let (left_context, right_context) =
                service.settle_document_surroundings(starts_composition, left_context, right_context);
            service.request_current_enhancements(left_context, &right_context, false);
        }
    }
    service.sync_candidate_ui(owner.clone());
    service.refresh_candidate_window(context, ec);
    service.nudge_queued_replay();
}

fn retry_enhancement_context_without_context(
    context: EnhancementContext,
    fallback: impl FnOnce() -> EnhancementContext,
) -> EnhancementContext {
    match context {
        EnhancementContext::WithoutContext => match fallback() {
            // The pre-mutation range already proved this is not a sensitive input scope. Preserve
            // that knowledge if only the compatibility range itself becomes unavailable.
            EnhancementContext::UnknownScope => EnhancementContext::WithoutContext,
            result => result,
        },
        EnhancementContext::UnknownScope => match fallback() {
            // Neither acquisition path could establish the input scope. Keep base conversion but
            // fail closed for cached context, personalization, observation, and learning.
            EnhancementContext::UnknownScope => EnhancementContext::SensitiveBaseOnly,
            result => result,
        },
        result => result,
    }
}

impl EditSession_Impl {
    fn start(&self, ec: u32, raw: &str) -> Result<()> {
        if current_composition(self.owner.get()).is_some() {
            return Err(Error::from_hresult(E_UNEXPECTED));
        }
        let utf16: Vec<u16> = raw.encode_utf16().collect();
        let insert: ITfInsertAtSelection = self.context.cast()?;
        // SAFETY: the edit cookie belongs to this write session; the buffer lives for the call.
        // Suppressing TSF's default composition lets this service attach the first inserted
        // character to its own composition before the write lock is released.
        let range = unsafe { insert.InsertTextAtSelection(ec, INITIAL_INSERT_FLAGS, &utf16)? };
        let composition_context: ITfContextComposition = self.context.cast()?;
        let sink: ITfCompositionSink = self.owner.to_interface();
        // SAFETY: all interfaces belong to the same context and write edit session.
        let composition = match unsafe { composition_context.StartComposition(ec, &range, &sink) } {
            Ok(composition) => composition,
            Err(error) => {
                // TF_IAS_NO_DEFAULT_COMPOSITION requires the caller to establish a composition
                // before releasing the context lock. If the host rejects it, remove the inserted
                // text so a failed start cannot leak an unowned first character into the document.
                let _ = unsafe { range.SetText(ec, COMPOSITION_CORRECTION_FLAGS, &[]) };
                let _ = self.set_caret_after_range(ec, &range);
                return Err(error);
            }
        };
        let _ = self.apply_display_attribute(ec, &range);
        set_composition(self.owner.get(), Some(composition));
        let _ = self.set_caret_after_range(ec, &range);
        Ok(())
    }

    fn apply_display_attribute(&self, ec: u32, range: &ITfRange) -> Result<()> {
        let Some(atom) = display_attribute_atom(self.owner.get()) else {
            return Ok(());
        };
        // SAFETY: the context and property identifier belong to this write edit session.
        let property = unsafe { self.context.GetProperty(&GUID_PROP_ATTRIBUTE)? };
        let value = VARIANT::from(atom as i32);
        // SAFETY: range belongs to this context and value lives for the call.
        unsafe { property.SetValue(ec, range, &value) }
    }

    fn replace(&self, ec: u32, text: &str) -> Result<()> {
        let composition = current_composition(self.owner.get())
            .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
        // SAFETY: composition is owned by this service and ec is the current write cookie.
        let range = unsafe { composition.GetRange()? };
        let utf16: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: range belongs to this composition and UTF-16 is valid for the call.
        unsafe { range.SetText(ec, COMPOSITION_CORRECTION_FLAGS, &utf16)? };
        let _ = self.set_caret_after_range(ec, &range);
        Ok(())
    }

    fn insert_capturing(
        &self,
        ec: u32,
        text: &str,
        capture: bool,
        anchor_out: &mut Option<(RECT, Option<HWND>)>,
        left_out: &mut Option<String>,
    ) -> Result<()> {
        if current_composition(self.owner.get()).is_some() {
            return Err(Error::from_hresult(E_UNEXPECTED));
        }
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let insert: ITfInsertAtSelection = self.context.cast()?;
        // SAFETY: the edit cookie and buffer are valid for this write session. Suppressing a
        // default composition makes punctuation an ordinary atomic document insertion.
        let range = unsafe { insert.InsertTextAtSelection(ec, INITIAL_INSERT_FLAGS, &utf16)? };
        if capture {
            *left_out = read_left_context(&range, ec).ok();
        }
        // Console hosts (Windows Terminal and conhost) forward only text that leaves a
        // composition; a bare insertion waits in their TSF buffer until some later composition
        // ends. Pass the punctuation through a composition that ends inside this same edit
        // session so every host receives it as finalized text. A host that refuses compositions
        // keeps the plain insertion above.
        let composed =
            self.context
                .cast::<ITfContextComposition>()
                .and_then(|composition_context| {
                    let sink: ITfCompositionSink = self.owner.to_interface();
                    // SAFETY: the range was just inserted in this context under this write cookie.
                    unsafe { composition_context.StartComposition(ec, &range, &sink) }
                });
        if let Ok(composition) = composed {
            // SAFETY: this service started the composition under the same write cookie. It is
            // never registered as the service's live composition, so no callback can target it.
            let _ = unsafe { composition.EndComposition(ec) };
        }
        let _ = self.set_caret_after_range(ec, &range);
        if capture {
            *anchor_out = read_caret_anchor_after_range(&self.context, ec, &range);
        }
        Ok(())
    }

    fn finish_capturing(
        &self,
        ec: u32,
        text: &str,
        capture: bool,
        anchor_out: &mut Option<(RECT, Option<HWND>)>,
        left_out: &mut Option<String>,
    ) -> Result<()> {
        let composition = current_composition(self.owner.get())
            .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
        // SAFETY: composition is owned by this service and ec is the current write cookie.
        let range = unsafe { composition.GetRange()? };
        let utf16: Vec<u16> = text.encode_utf16().collect();
        // SAFETY: range belongs to this composition and UTF-16 is valid for the call.
        unsafe { range.SetText(ec, COMPOSITION_CORRECTION_FLAGS, &utf16)? };
        let _ = self.set_caret_after_range(ec, &range);
        if capture {
            *left_out = read_left_context(&range, ec).ok();
            *anchor_out = read_caret_anchor_after_range(&self.context, ec, &range);
        }
        set_ending_composition(self.owner.get(), true);
        // SAFETY: this service owns the composition and ec is a write cookie.
        let end_result = unsafe { composition.EndComposition(ec) };
        set_ending_composition(self.owner.get(), false);
        if end_result.is_ok() {
            set_composition(self.owner.get(), None);
        }
        end_result
    }

    fn finish(&self, ec: u32, text: &str) -> Result<()> {
        let mut unused_anchor = None;
        let mut unused_left = None;
        self.finish_capturing(ec, text, false, &mut unused_anchor, &mut unused_left)
    }

    fn set_caret_after_range(&self, ec: u32, range: &ITfRange) -> Result<()> {
        set_caret_after_range(&self.context, ec, range)
    }
}

fn should_capture_post_commit(text: &str) -> bool {
    text == "="
        || text.ends_with(['，', '；'])
        || text
            .chars()
            .next_back()
            .is_some_and(crate::service::is_han_char)
}

fn read_caret_anchor_after_range(
    context: &ITfContext,
    ec: u32,
    range: &ITfRange,
) -> Option<(RECT, Option<HWND>)> {
    // SAFETY: context and range belong to this live edit session.
    let view = unsafe { context.GetActiveView() }.ok()?;
    let host_window = unsafe { view.GetWnd() }
        .ok()
        .filter(|window| !window.is_invalid());
    if let Ok(caret) = unsafe { range.Clone() }
        && unsafe { caret.Collapse(ec, TF_ANCHOR_END) }.is_ok()
    {
        let mut rect = RECT::default();
        let mut clipped = BOOL(0);
        if unsafe { view.GetTextExt(ec, &caret, &mut rect, &mut clipped) }.is_ok()
            && (rect.left != rect.right || rect.top != rect.bottom)
        {
            return Some((rect, host_window));
        }
    }
    // Chromium/Electron fallback: collapsed range right after commit can transiently return an
    // empty rect; anchor to the right edge of the just-committed text range instead.
    let mut rect = RECT::default();
    let mut clipped = BOOL(0);
    if unsafe { view.GetTextExt(ec, range, &mut rect, &mut clipped) }.is_ok()
        && (rect.left != rect.right || rect.top != rect.bottom)
    {
        let edge = RECT {
            left: rect.right,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        return Some((edge, host_window));
    }
    None
}

fn set_caret_after_range(context: &ITfContext, ec: u32, range: &ITfRange) -> Result<()> {
    // SAFETY: range belongs to this context and the current edit cookie permits writes.
    let caret = unsafe { range.Clone()? };
    // SAFETY: caret is an owned clone in the current write edit session.
    unsafe { caret.Collapse(ec, TF_ANCHOR_END)? };
    let mut selection = TF_SELECTION {
        range: ManuallyDrop::new(Some(caret)),
        style: end_selection_style(),
    };
    // SAFETY: the selection range belongs to this context and lives through the call.
    let result = unsafe { context.SetSelection(ec, std::slice::from_ref(&selection)) };
    // SAFETY: TF_SELECTION uses ManuallyDrop for COM ABI layout; this local value owns the
    // cloned range and must release it exactly once after SetSelection returns.
    unsafe { ManuallyDrop::drop(&mut selection.range) };
    result
}

fn end_selection_style() -> TF_SELECTIONSTYLE {
    TF_SELECTIONSTYLE {
        ase: TF_AE_END,
        fInterimChar: BOOL(0),
    }
}

struct InputScopeBuffer(*mut InputScope);

impl Drop for InputScopeBuffer {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: a successful GetInputScopes call returns this CoTaskMemAlloc-owned buffer.
            unsafe { CoTaskMemFree(Some(self.0.cast::<c_void>())) };
        }
    }
}

fn input_scope_is_sensitive(context: &ITfContext, range: &ITfRange, ec: u32) -> Result<bool> {
    // SAFETY: this application property is read with a live cookie and range from the context.
    let property = unsafe { context.GetAppProperty(&GUID_PROP_INPUTSCOPE)? };
    // SAFETY: property/range belong to this context and ec is the active edit-session cookie.
    let value = unsafe { property.GetValue(ec, range)? };
    if value.is_empty() {
        return Ok(false);
    }
    let unknown = IUnknown::try_from(&value)?;
    let input_scope: ITfInputScope = unknown.cast()?;
    let mut scopes = std::ptr::null_mut();
    let mut count = 0_u32;
    // SAFETY: both out pointers are writable. The returned buffer is owned by the guard below.
    unsafe { input_scope.GetInputScopes(&mut scopes, &mut count)? };
    let _buffer = InputScopeBuffer(scopes);
    if count == 0 {
        return Ok(false);
    }
    if scopes.is_null() || count > MAX_INPUT_SCOPES {
        return Err(Error::from_hresult(E_UNEXPECTED));
    }
    // SAFETY: GetInputScopes returned count initialized InputScope values and the count is bounded.
    let scopes = unsafe { std::slice::from_raw_parts(scopes, count as usize) };
    Ok(scopes.iter().copied().any(is_sensitive_input_scope))
}

fn is_sensitive_input_scope(scope: InputScope) -> bool {
    matches!(
        scope,
        IS_PASSWORD
            | IS_NUMERIC_PASSWORD
            | IS_NUMERIC_PIN
            | IS_ALPHANUMERIC_PIN
            | IS_ALPHANUMERIC_PIN_SET
    )
}

fn read_left_context(composition_range: &ITfRange, ec: u32) -> Result<String> {
    // SAFETY: the range belongs to the live edit session; the clone is independently owned.
    let preceding = unsafe { composition_range.Clone()? };
    // SAFETY: the clone belongs to the same context and ec permits reads.
    unsafe { preceding.Collapse(ec, TF_ANCHOR_START)? };
    let mut shifted = 0_i32;
    // SAFETY: a null halt condition requests a bounded plain-text shift within this context.
    unsafe {
        preceding.ShiftStart(
            ec,
            -DOCUMENT_CONTEXT_UTF16_LOOKBACK,
            &mut shifted,
            std::ptr::null(),
        )?;
    }
    let mut utf16 = [0_u16; DOCUMENT_CONTEXT_UTF16_LOOKBACK as usize];
    let mut read = 0_u32;
    // SAFETY: the buffer and count pointer are writable and preceding is a readable range.
    unsafe { preceding.GetText(ec, 0, &mut utf16, &mut read)? };
    let read = usize::try_from(read)
        .ok()
        .filter(|count| *count <= utf16.len())
        .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
    Ok(take_context_suffix(
        &String::from_utf16_lossy(&utf16[..read]),
        MAX_CONTEXT_SNAPSHOT_CHARS,
    ))
}

fn read_right_context(composition_range: &ITfRange, ec: u32) -> Result<String> {
    // SAFETY: the range belongs to the live edit session; the clone is independently owned.
    let following = unsafe { composition_range.Clone()? };
    // SAFETY: the clone belongs to the same context and ec permits reads.
    unsafe { following.Collapse(ec, TF_ANCHOR_END)? };
    let mut shifted = 0_i32;
    // SAFETY: a null halt condition requests a bounded plain-text shift within this context.
    unsafe {
        following.ShiftEnd(
            ec,
            DOCUMENT_CONTEXT_UTF16_LOOKAHEAD,
            &mut shifted,
            std::ptr::null(),
        )?;
    }
    let mut utf16 = [0_u16; DOCUMENT_CONTEXT_UTF16_LOOKAHEAD as usize];
    let mut read = 0_u32;
    // SAFETY: the buffer and count pointer are writable and following is a readable range.
    unsafe { following.GetText(ec, 0, &mut utf16, &mut read)? };
    let read = usize::try_from(read)
        .ok()
        .filter(|count| *count <= utf16.len())
        .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
    Ok(take_right_context(&String::from_utf16_lossy(
        &utf16[..read],
    )))
}

/// The run right of the caret a request carries: a few characters of the same line.
fn take_right_context(text: &str) -> String {
    text.chars()
        .take(MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS)
        .take_while(|character| !character.is_control())
        .collect()
}

fn take_context_suffix(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let start = text
        .char_indices()
        .rev()
        .nth(max_chars - 1)
        .map_or(0, |(index, _)| index);
    text[start..].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composition_replacements_are_corrections() {
        assert_eq!(COMPOSITION_CORRECTION_FLAGS, TF_ST_CORRECTION);
    }

    #[test]
    fn initial_insert_is_claimed_by_the_service_composition() {
        assert_eq!(INITIAL_INSERT_FLAGS, TF_IAS_NO_DEFAULT_COMPOSITION);
        assert_ne!(INITIAL_INSERT_FLAGS, TF_IAS_QUERYONLY);
    }

    #[test]
    fn committed_selection_uses_a_non_interim_end_caret() {
        let style = end_selection_style();
        assert_eq!(style.ase, TF_AE_END);
        assert!(!style.fInterimChar.as_bool());
    }

    #[test]
    fn password_and_pin_scopes_are_sensitive_but_private_is_ordinary() {
        for scope in [
            IS_PASSWORD,
            IS_NUMERIC_PASSWORD,
            IS_NUMERIC_PIN,
            IS_ALPHANUMERIC_PIN,
            IS_ALPHANUMERIC_PIN_SET,
        ] {
            assert!(is_sensitive_input_scope(scope));
        }
        assert!(!is_sensitive_input_scope(
            windows::Win32::UI::TextServices::IS_PRIVATE
        ));
        assert!(!is_sensitive_input_scope(
            windows::Win32::UI::TextServices::IS_TEXT
        ));
    }

    #[test]
    fn context_suffix_is_unicode_scalar_bounded() {
        let text = format!("prefix-{}", "𠀀测".repeat(MAX_CONTEXT_SNAPSHOT_CHARS));
        let suffix = take_context_suffix(&text, MAX_CONTEXT_SNAPSHOT_CHARS);
        assert_eq!(suffix.chars().count(), MAX_CONTEXT_SNAPSHOT_CHARS);
        assert_eq!(suffix, "𠀀测".repeat(MAX_CONTEXT_SNAPSHOT_CHARS / 2));
        assert_eq!(
            take_context_suffix("短文本", MAX_CONTEXT_SNAPSHOT_CHARS),
            "短文本"
        );
        assert!(take_context_suffix("不会泄漏", 0).is_empty());
    }

    #[test]
    fn right_context_is_a_short_run_of_the_same_line() {
        assert_eq!(take_right_context("文档"), "文档");
        assert_eq!(
            take_right_context("文档还没写完，明天再说"),
            "文档还没写完，明"
        );
        assert_eq!(take_right_context("文档\r\n下一段"), "文档");
        assert!(take_right_context("\r下一段").is_empty());
        assert!(take_right_context("").is_empty());
        // A surrogate cut in half by the lookahead window lies beyond what is kept.
        let window = "𠀀".repeat(MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS);
        assert_eq!(
            window.encode_utf16().count(),
            DOCUMENT_CONTEXT_UTF16_LOOKAHEAD as usize
        );
        assert_eq!(take_right_context(&window), window);
    }

    #[test]
    fn sensitive_scope_keeps_base_decode_without_reading_context() {
        let mut context_read = false;
        let result = resolve_enhancement_context(Ok::<_, ()>(true), || {
            context_read = true;
            Ok("secret".to_owned())
        });
        assert_eq!(result, EnhancementContext::SensitiveBaseOnly);
        assert!(!context_read);
    }

    #[test]
    fn unknown_scope_is_base_only_but_known_ordinary_read_failure_can_use_cache() {
        assert_eq!(
            resolve_enhancement_context(Err::<bool, _>(()), || Ok("ignored".to_owned())),
            EnhancementContext::UnknownScope
        );
        assert_eq!(
            resolve_enhancement_context(Ok::<_, ()>(false), || Err(())),
            EnhancementContext::WithoutContext
        );
        assert_eq!(
            resolve_enhancement_context(Ok::<_, ()>(false), || Ok("上一句".to_owned())),
            EnhancementContext::WithContext("上一句".to_owned())
        );
    }

    #[test]
    fn pre_mutation_context_wins_and_only_unavailable_reads_retry() {
        let mut fallback_calls = 0;
        let captured = retry_enhancement_context_without_context(
            EnhancementContext::WithContext("这个选项".to_owned()),
            || {
                fallback_calls += 1;
                EnhancementContext::WithContext("错误后文".to_owned())
            },
        );
        assert_eq!(
            captured,
            EnhancementContext::WithContext("这个选项".to_owned())
        );
        assert_eq!(fallback_calls, 0);

        let sensitive = retry_enhancement_context_without_context(
            EnhancementContext::SensitiveBaseOnly,
            || {
                fallback_calls += 1;
                EnhancementContext::WithContext("secret".to_owned())
            },
        );
        assert_eq!(sensitive, EnhancementContext::SensitiveBaseOnly);
        assert_eq!(fallback_calls, 0);

        let retried =
            retry_enhancement_context_without_context(EnhancementContext::WithoutContext, || {
                fallback_calls += 1;
                EnhancementContext::WithContext("这个选项".to_owned())
            });
        assert_eq!(
            retried,
            EnhancementContext::WithContext("这个选项".to_owned())
        );
        assert_eq!(fallback_calls, 1);

        let failed_scope =
            retry_enhancement_context_without_context(EnhancementContext::UnknownScope, || {
                fallback_calls += 1;
                EnhancementContext::UnknownScope
            });
        assert_eq!(failed_scope, EnhancementContext::SensitiveBaseOnly);
        assert_eq!(fallback_calls, 2);

        let known_ordinary =
            retry_enhancement_context_without_context(EnhancementContext::WithoutContext, || {
                fallback_calls += 1;
                EnhancementContext::UnknownScope
            });
        assert_eq!(known_ordinary, EnhancementContext::WithoutContext);
        assert_eq!(fallback_calls, 3);
    }

    #[test]
    fn committed_text_for_reconvert_uses_converted_traditional_output() {
        let raw = DocumentActionKind::Commit {
            text: "测试".to_owned(),
        };
        let converted = crate::output_script::document_action(&raw, true);
        assert_eq!(
            committed_text_for_reconvert(&raw, &converted, Some(CandidateId(7))),
            Some("測試")
        );
        // Inserts or commits without a selected candidate are not eligible for reconvert.
        assert_eq!(committed_text_for_reconvert(&raw, &converted, None), None);
        let insert = DocumentActionKind::Insert {
            text: "=".to_owned(),
        };
        assert_eq!(
            committed_text_for_reconvert(&insert, &insert, Some(CandidateId(1))),
            None
        );
    }

    #[test]
    fn post_commit_capture_includes_han_equals_and_classics_punctuation() {
        assert!(should_capture_post_commit("床前明月光"));
        assert!(should_capture_post_commit("床前明月光，"));
        assert!(should_capture_post_commit("，"));
        assert!(should_capture_post_commit("；"));
        assert!(should_capture_post_commit("="));
        assert!(!should_capture_post_commit("。"));
        assert!(!should_capture_post_commit("hello"));
        assert!(!should_capture_post_commit(" "));
    }
}
