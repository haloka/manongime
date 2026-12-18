use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ime_ipc_protocol::{
    CandidateUiActionPayload, CandidateUiUpdatePayload, DecodeResponsePayload,
    FrontendCommandPayload, InputConfigCommand, InputConfigSnapshot, NextWordRequestPayload,
    NextWordResponsePayload,
};
use ime_model_api::{RankRequest, RankResponse};
use ime_types::{CandidateId, ContextEpoch, ContextId, Generation};
use windows::Win32::Foundation::{E_UNEXPECTED, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleHandleExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA, HWND_MESSAGE,
    KillTimer, PostMessageW, RegisterClassW, SetTimer, SetWindowLongPtrW, UnregisterClassW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_NCCREATE, WM_NCDESTROY, WM_TIMER, WNDCLASSW,
};
use windows::core::{Error, HSTRING, PCWSTR, Result, w};

use crate::counter;
use crate::ipc_worker::{
    DirectDecodeOutcome, EngineDecodeRequest, FrontendStatusClient, InputConfigClient,
    LifecycleObserver, NoopNotifier, ResultNotifier, StopReport, TipIpcWorker, WorkerFailure,
    WorkerResultStatus,
};

const CLASS_NAME_PREFIX: &str = "MaNongIme.CNIME.M03.IpcNotification";
const WM_IPC_RESULT_READY: u32 = WM_APP + 0x36;
const FRONTEND_STATUS_TIMER_ID: usize = 0x434E_5354;
const FRONTEND_STATUS_TIMER_MS: u32 = 250;
const HOSTED_UI_RECONNECT_PROBE_INTERVAL: Duration = Duration::from_millis(250);
// Recovery waits do not occupy either IPC worker. Each fresh attempt keeps the 45 ms budget;
// the bounded delays cover a transient outage without accepting any expired response.
const ASYNC_DECODE_RETRY_DELAYS: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(250),
    Duration::from_secs(1),
];
static NEXT_NOTIFICATION_TOKEN: AtomicUsize = AtomicUsize::new(1);

#[derive(Clone, Copy)]
struct NotificationTarget {
    hwnd: isize,
    token: usize,
}

struct HwndNotifier {
    target: Arc<Mutex<Option<NotificationTarget>>>,
}

impl ResultNotifier for HwndNotifier {
    fn notify(&self) {
        let target_guard = self
            .target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(target) = *target_guard else {
            return;
        };
        let hwnd = HWND(target.hwnd as *mut c_void);
        // SAFETY: keep the target mutex held through PostMessage. Drop needs the same mutex before
        // it can clear the target and destroy the HWND, so this cannot race HWND reuse.
        let _ = unsafe {
            PostMessageW(
                Some(hwnd),
                WM_IPC_RESULT_READY,
                WPARAM(target.token),
                LPARAM(0),
            )
        };
        drop(target_guard);
    }
}

struct MessageState {
    token: usize,
    delivered: AtomicU64,
    callback: Option<NotificationCallback>,
}

#[derive(Clone, Copy)]
pub(crate) struct NotificationCallback {
    context: *const c_void,
    invoke: unsafe fn(*const c_void),
}

impl NotificationCallback {
    pub(crate) fn new(context: *const c_void, invoke: unsafe fn(*const c_void)) -> Self {
        Self { context, invoke }
    }

    unsafe fn call(self) {
        // SAFETY: the creator guarantees that context remains live until the notification
        // window is destroyed and that invocation occurs only on that window's owner thread.
        unsafe { (self.invoke)(self.context) };
    }
}

struct ClassRegistry {
    instance: isize,
    leases: usize,
    class_name: Option<HSTRING>,
}

static CLASS_REGISTRY: Mutex<ClassRegistry> = Mutex::new(ClassRegistry {
    instance: 0,
    leases: 0,
    class_name: None,
});

struct WindowClassLease {
    class_name: HSTRING,
}

impl WindowClassLease {
    fn acquire() -> Result<Self> {
        let mut registry = CLASS_REGISTRY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if registry.leases == 0 {
            let instance = module_instance()?;
            let class_name =
                HSTRING::from(format!("{CLASS_NAME_PREFIX}.{:X}", instance.0 as usize));
            let class = WNDCLASSW {
                lpfnWndProc: Some(notification_wnd_proc),
                hInstance: instance,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            // SAFETY: the HSTRING owns the UTF-16 class name through the registration call and is
            // retained by the registry for the complete lease lifetime.
            if unsafe { RegisterClassW(&class) } == 0 {
                return Err(Error::from_thread());
            }
            registry.instance = instance.0 as isize;
            registry.class_name = Some(class_name);
        }
        registry.leases = registry.leases.saturating_add(1);
        let class_name = registry
            .class_name
            .clone()
            .ok_or_else(|| Error::from_hresult(E_UNEXPECTED))?;
        Ok(Self { class_name })
    }

    fn class_name(&self) -> PCWSTR {
        PCWSTR(self.class_name.as_ptr())
    }
}

impl Drop for WindowClassLease {
    fn drop(&mut self) {
        let mut registry = CLASS_REGISTRY
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        registry.leases = registry.leases.saturating_sub(1);
        if registry.leases == 0 && registry.instance != 0 {
            let instance = HINSTANCE(registry.instance as *mut c_void);
            // SAFETY: the final lease is released only after its message-only window is gone.
            if let Some(class_name) = registry.class_name.as_ref() {
                let _ = unsafe { UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(instance)) };
            }
            registry.instance = 0;
            registry.class_name = None;
        }
    }
}

fn module_instance() -> Result<HINSTANCE> {
    let mut module = HMODULE::default();
    let address = notification_wnd_proc as *const () as *const u16;
    // SAFETY: FROM_ADDRESS interprets this pointer as an address inside the current DLL.
    unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(address),
            &mut module,
        )?;
    }
    Ok(HINSTANCE(module.0))
}

struct NotificationWindow {
    hwnd: HWND,
    _state: Rc<MessageState>,
    target: Arc<Mutex<Option<NotificationTarget>>>,
    _class: WindowClassLease,
}

impl NotificationWindow {
    fn create(callback: Option<NotificationCallback>) -> Result<Self> {
        let class = WindowClassLease::acquire()?;
        let class_name = class.class_name();
        let token = NEXT_NOTIFICATION_TOKEN
            .fetch_add(1, Ordering::AcqRel)
            .max(1);
        let state = Rc::new(MessageState {
            token,
            delivered: AtomicU64::new(0),
            callback,
        });
        // SAFETY: the class belongs to this DLL; the Rc keeps the state pointer stable until the
        // message-only window is destroyed on its owner thread.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class_name,
                w!(""),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module_instance()?),
                Some(Rc::as_ptr(&state).cast()),
            )?
        };
        let target = Arc::new(Mutex::new(Some(NotificationTarget {
            hwnd: hwnd.0 as isize,
            token,
        })));
        if callback.is_some() {
            // A failed auxiliary timer must not disable decode or candidate delivery.
            let _ = unsafe {
                SetTimer(
                    Some(hwnd),
                    FRONTEND_STATUS_TIMER_ID,
                    FRONTEND_STATUS_TIMER_MS,
                    None,
                )
            };
        }
        Ok(Self {
            hwnd,
            _state: state,
            target,
            _class: class,
        })
    }

    fn notifier(&self) -> Arc<dyn ResultNotifier> {
        Arc::new(HwndNotifier {
            target: Arc::clone(&self.target),
        })
    }

    fn disable_notifications(&self) {
        *self
            .target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    #[cfg(test)]
    fn delivered(&self) -> u64 {
        self._state.delivered.load(Ordering::Acquire)
    }
}

impl Drop for NotificationWindow {
    fn drop(&mut self) {
        // Exclude a concurrent PostMessage before destroying the HWND. A notifier that already
        // held the mutex finishes posting while the window is still alive; all later calls see
        // None and become no-ops.
        self.disable_notifications();
        let _ = unsafe { KillTimer(Some(self.hwnd), FRONTEND_STATUS_TIMER_ID) };
        // SAFETY: this object owns the message-only window and drops on its creating TIP thread.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

unsafe extern "system" fn notification_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match catch_unwind(AssertUnwindSafe(|| {
        if message == WM_NCCREATE {
            let create = lparam.0 as *const CREATESTRUCTW;
            if create.is_null() {
                return LRESULT(0);
            }
            // SAFETY: WM_NCCREATE provides the exact pointer supplied to CreateWindowExW.
            let state = unsafe { (*create).lpCreateParams } as isize;
            // SAFETY: GWLP_USERDATA is reserved for this window's stable MessageState pointer.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state) };
            return LRESULT(1);
        }
        if message == WM_NCDESTROY {
            // SAFETY: the window is being destroyed and must no longer expose its state.
            unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
            // SAFETY: the platform owns final non-client destruction processing.
            return unsafe { DefWindowProcW(hwnd, message, wparam, lparam) };
        }
        if message == WM_IPC_RESULT_READY {
            let pointer = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
            } as *const MessageState;
            if !pointer.is_null() {
                // SAFETY: the pointer is installed from the live Rc and cleared before it drops.
                let state = unsafe { &*pointer };
                if wparam.0 == state.token {
                    state.delivered.fetch_add(1, Ordering::AcqRel);
                    if let Some(callback) = state.callback {
                        // SAFETY: CreateWindowExW and message dispatch stay on the creating
                        // thread; the bridge owner destroys this window before its context dies.
                        unsafe { callback.call() };
                    }
                }
            }
            return LRESULT(0);
        }
        if message == WM_TIMER && wparam.0 == FRONTEND_STATUS_TIMER_ID {
            let pointer = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(hwnd, GWLP_USERDATA)
            } as *const MessageState;
            if !pointer.is_null() {
                let state = unsafe { &*pointer };
                if let Some(callback) = state.callback {
                    unsafe { callback.call() };
                }
            }
            return LRESULT(0);
        }
        // SAFETY: unhandled messages are delegated to the platform default procedure.
        unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
    })) {
        Ok(result) => result,
        Err(_) => LRESULT(0),
    }
}

#[derive(Debug)]
struct TipLifecycleObserver;

impl LifecycleObserver for TipLifecycleObserver {
    fn worker_started(&self) {
        counter::ipc_worker_started();
    }

    fn worker_stopped(&self) {
        counter::ipc_worker_stopped();
    }

    fn request_started(&self) {
        counter::ipc_request_started();
    }

    fn request_stopped(&self) {
        counter::ipc_request_stopped();
    }
}

pub(crate) struct IpcBridge {
    pending_preview: Option<PendingPreview>,
    // Worker drops before the HWND so a normal Drop also preserves notification lifetime.
    worker: TipIpcWorker,
    window: Option<NotificationWindow>,
    next_token: u64,
    accepted_results: u64,
    pending_rank: Option<PendingRank>,
    pending_decode: Option<PendingDecode>,
    pending_decode_retry: Option<PendingDecodeRetry>,
    pending_next_word: Option<PendingNextWord>,
    last_hosted_ui_probe: Option<Instant>,
}

struct PendingNextWord {
    token: u64,
    context_id: ContextId,
    context_epoch: ContextEpoch,
    generation: Generation,
}

struct PendingDecodeRetry {
    request: EngineDecodeRequest,
    retries: u8,
    due: Instant,
}

struct PendingPreview {
    token: u64,
    request: EngineDecodeRequest,
    deadline: Instant,
    unavailable: ime_ipc_protocol::ContextRankResponsePayload,
}

struct PendingRank {
    token: u64,
    request: RankRequest,
    started_at: Instant,
}

struct PendingDecode {
    token: u64,
    request: EngineDecodeRequest,
    started_at: Instant,
    deadline_retries: u8,
}

impl PendingDecode {
    fn matches_result(&self, token: u64) -> bool {
        self.token == token
    }
}

pub(crate) struct CompletedRank {
    pub(crate) request: RankRequest,
    pub(crate) response: RankResponse,
    pub(crate) engine_generation_id: Option<[u8; 32]>,
    pub(crate) total_elapsed: Duration,
}

pub(crate) struct CompletedDecode {
    pub(crate) request: EngineDecodeRequest,
    pub(crate) response: DecodeResponsePayload,
    pub(crate) total_elapsed: Duration,
}

pub(crate) struct CompletedInputConfig {
    pub(crate) snapshot: InputConfigSnapshot,
    pub(crate) command: Option<InputConfigCommand>,
}

pub(crate) struct CompletedNextWord {
    pub(crate) context_id: ContextId,
    pub(crate) context_epoch: ContextEpoch,
    pub(crate) generation: Generation,
    pub(crate) response: NextWordResponsePayload,
}

#[derive(Default)]
pub(crate) struct CompletedIpc {
    pub(crate) previews: Vec<(
        EngineDecodeRequest,
        ime_ipc_protocol::ContextRankResponsePayload,
    )>,
    pub(crate) ranks: Vec<CompletedRank>,
    pub(crate) decodes: Vec<CompletedDecode>,
    pub(crate) next_words: Vec<CompletedNextWord>,
    pub(crate) decode_failures: Vec<WorkerFailure>,
    /// Generations whose Decode ended without a reply after every retry. The core may then
    /// treat its raw-pinyin placeholder as the settled list.
    pub(crate) abandoned_decodes: Vec<(ContextEpoch, Generation)>,
    pub(crate) decode_retries_scheduled: usize,
    pub(crate) decode_finished: bool,
    pub(crate) input_configs: Vec<CompletedInputConfig>,
    pub(crate) frontend_commands: Vec<FrontendCommandPayload>,
    pub(crate) candidate_ui_actions: Vec<CandidateUiActionPayload>,
}

impl IpcBridge {
    pub(crate) fn start(callback: NotificationCallback) -> Result<Self> {
        Self::start_inner(true, Some(callback))
    }

    /// Starts the transport without a message-only notification window. This degraded mode keeps
    /// the synchronous base Decode path available in hosts that reject auxiliary HWND creation;
    /// asynchronous ranking and control notifications remain disabled for that activation.
    pub(crate) fn start_headless() -> Result<Self> {
        Self::start_with_window(false, None)
    }

    fn start_inner(
        request_initial_health: bool,
        callback: Option<NotificationCallback>,
    ) -> Result<Self> {
        let window = NotificationWindow::create(callback)?;
        Self::start_with_window(request_initial_health, Some(window))
    }

    fn start_with_window(
        request_initial_health: bool,
        window: Option<NotificationWindow>,
    ) -> Result<Self> {
        let notifier: Arc<dyn ResultNotifier> = window
            .as_ref()
            .map_or_else(|| Arc::new(NoopNotifier), NotificationWindow::notifier);
        let worker = TipIpcWorker::start(notifier, Arc::new(TipLifecycleObserver))
            .map_err(|_| Error::from_hresult(windows::Win32::Foundation::E_FAIL))?;
        let mut bridge = Self {
            pending_preview: None,
            worker,
            window,
            next_token: 1,
            accepted_results: 0,
            pending_rank: None,
            pending_decode: None,
            pending_decode_retry: None,
            pending_next_word: None,
            last_hosted_ui_probe: None,
        };
        if request_initial_health {
            bridge.request_health();
        }
        Ok(bridge)
    }

    pub(crate) fn decode_foreground(
        &mut self,
        request: &EngineDecodeRequest,
    ) -> std::result::Result<DirectDecodeOutcome, WorkerFailure> {
        self.pending_preview = None;
        self.pending_decode_retry = None;
        let request = request.clone().for_interactive_completion();
        let token = self.next_token();
        self.pending_decode = Some(PendingDecode {
            token,
            request: request.clone(),
            started_at: Instant::now(),
            deadline_retries: 0,
        });
        let mut result = match self.worker.decode_interactive_foreground(token, &request) {
            Ok(result) => result,
            Err(_) => {
                self.pending_decode = None;
                Err(WorkerFailure::ServiceUnavailable)
            }
        };
        if let Ok(outcome) = &mut result {
            if !self.request_preview(request.clone(), &outcome.response) {
                outcome.response.context_rank_ticket = 0;
            }
        }
        result
    }

    fn request_preview(
        &mut self,
        request: EngineDecodeRequest,
        response: &ime_ipc_protocol::DecodeResponsePayload,
    ) -> bool {
        if response.context_rank_ticket == 0 || self.window.is_none() {
            return false;
        }
        let token = self.next_token();
        let deadline = Instant::now() + crate::ipc_worker::CONTEXT_PREVIEW_DEADLINE;
        if self
            .worker
            .try_send_context_preview(
                token,
                request.clone(),
                response.context_rank_ticket,
                response.engine_generation_id,
            )
            .is_ok()
        {
            self.pending_preview = Some(PendingPreview {
                token,
                request,
                deadline,
                unavailable: ime_ipc_protocol::ContextRankResponsePayload::unavailable(
                    response.context_rank_ticket,
                    response.context_epoch,
                    response.engine_generation_id,
                ),
            });
            true
        } else {
            false
        }
    }

    pub(crate) fn request_health(&mut self) {
        let token = self.next_token();
        let _ = self.worker.try_send_health(token);
    }

    pub(crate) fn request_rank(&mut self, request: RankRequest) {
        let token = self.next_token();
        let started_at = Instant::now();
        if self.worker.try_send_rank(token, request.clone()).is_ok() {
            self.pending_rank = Some(PendingRank {
                token,
                request,
                started_at,
            });
        }
    }

    pub(crate) fn request_decode(&mut self, request: EngineDecodeRequest) {
        let request = request.for_interactive_completion();
        if self
            .pending_decode
            .as_ref()
            .is_some_and(|pending| pending.request == request)
            || self
                .pending_decode_retry
                .as_ref()
                .is_some_and(|pending| pending.request == request)
        {
            return;
        }
        self.pending_decode_retry = None;
        let _ = self.enqueue_decode(request, 0);
    }

    fn retry_decode(&mut self, pending: PendingDecode, failure: WorkerFailure) -> bool {
        let Some((retries, delay)) = next_async_decode_retry(failure, pending.deadline_retries)
        else {
            return false;
        };
        if delay.is_zero() {
            self.enqueue_decode(pending.request, retries)
        } else {
            // The owner thread's existing heartbeat resumes this exact request, even if the
            // user stops typing. A new key, cancellation or successful foreground decode clears it.
            self.pending_decode_retry = Some(PendingDecodeRetry {
                request: pending.request,
                retries,
                due: Instant::now() + delay,
            });
            true
        }
    }

    fn enqueue_decode(&mut self, request: EngineDecodeRequest, deadline_retries: u8) -> bool {
        self.pending_preview = None;
        let token = self.next_token();
        let started_at = Instant::now();
        if self.worker.try_send_decode(token, request.clone()).is_ok() {
            self.pending_decode = Some(PendingDecode {
                token,
                request,
                started_at,
                deadline_retries,
            });
            true
        } else {
            false
        }
    }

    pub(crate) fn request_next_word(
        &mut self,
        context_id: ContextId,
        context_epoch: ContextEpoch,
        generation: Generation,
        request: NextWordRequestPayload,
    ) {
        if self.window.is_none() {
            return;
        }
        let token = self.next_token();
        if self
            .worker
            .try_send_next_word(token, context_id, generation, request)
            .is_ok()
        {
            self.pending_next_word = Some(PendingNextWord {
                token,
                context_id,
                context_epoch,
                generation,
            });
        }
    }

    pub(crate) fn cancel_next_word(&mut self) {
        self.pending_next_word = None;
    }

    pub(crate) fn record_candidate_selection(
        &mut self,
        context_id: ContextId,
        generation: Generation,
        candidate_id: CandidateId,
    ) {
        let _ = self
            .worker
            .try_send_candidate_feedback(context_id, generation, candidate_id.0);
    }

    pub(crate) fn supports_hosted_candidate_ui(&self) -> bool {
        self.worker.supports_hosted_candidate_ui()
    }

    /// Triggers a throttled health probe when the hosted candidate UI capability is unavailable
    /// and no Decode is already driving reconnection (e.g. slash symbols, paging, or idle
    /// arithmetic), so an emergency fallback strip upgrades back to the skinned hosted window.
    pub(crate) fn probe_hosted_candidate_ui_reconnect(&mut self) -> bool {
        if self.window.is_none()
            || self.worker.supports_hosted_candidate_ui()
            || self.decode_in_flight()
        {
            return false;
        }
        let now = Instant::now();
        if self.last_hosted_ui_probe.is_some_and(|last| {
            now.saturating_duration_since(last) < HOSTED_UI_RECONNECT_PROBE_INTERVAL
        }) {
            return false;
        }
        self.last_hosted_ui_probe = Some(now);
        self.request_health();
        true
    }

    pub(crate) fn send_candidate_ui_update(&self, payload: CandidateUiUpdatePayload) -> bool {
        self.worker.try_send_candidate_ui_update(payload).is_ok()
    }

    pub(crate) fn set_candidate_ui_action_watch(&self, target: Option<(u64, u32)>) {
        self.worker.set_candidate_ui_action_watch(target);
    }

    pub(crate) fn input_config_client(&self) -> InputConfigClient {
        self.worker.input_config_client()
    }

    pub(crate) fn frontend_status_client(&self) -> FrontendStatusClient {
        self.worker.frontend_status_client()
    }

    pub(crate) fn drain_completed(&mut self) -> CompletedIpc {
        let mut completed = CompletedIpc::default();
        for result in self.worker.take_results() {
            if self
                .pending_preview
                .as_ref()
                .is_some_and(|pending| pending.token == result.token)
            {
                let pending = self
                    .pending_preview
                    .take()
                    .expect("matched context preview");
                let response = if result.is_fresh()
                    && let WorkerResultStatus::ContextPreview { response } = result.status
                {
                    response
                } else {
                    pending.unavailable
                };
                completed.previews.push((pending.request, response));
                continue;
            }
            if self
                .pending_next_word
                .as_ref()
                .is_some_and(|pending| pending.token == result.token)
            {
                let pending = self
                    .pending_next_word
                    .take()
                    .expect("matched pending next word");
                if result.is_fresh()
                    && let WorkerResultStatus::NextWord { response, .. } = result.status
                {
                    self.accepted_results = self.accepted_results.saturating_add(1);
                    completed.next_words.push(CompletedNextWord {
                        context_id: pending.context_id,
                        context_epoch: pending.context_epoch,
                        generation: pending.generation,
                        response,
                    });
                }
                continue;
            }
            if result.is_fresh()
                && let WorkerResultStatus::FrontendCommand { command } = &result.status
            {
                completed.frontend_commands.push(*command);
                continue;
            }
            if result.is_fresh()
                && let WorkerResultStatus::CandidateUiAction { action } = &result.status
            {
                completed.candidate_ui_actions.push(*action);
                continue;
            }
            if result.is_fresh()
                && let WorkerResultStatus::InputConfig { snapshot, command } = &result.status
            {
                completed.input_configs.push(CompletedInputConfig {
                    snapshot: *snapshot,
                    command: *command,
                });
                continue;
            }
            if self
                .pending_rank
                .as_ref()
                .is_some_and(|pending| result.token == pending.token)
            {
                let pending = self.pending_rank.take().expect("matched pending rank");
                if result.is_fresh()
                    && let WorkerResultStatus::Ranked {
                        response,
                        engine_generation_id,
                        ..
                    } = result.status
                {
                    self.accepted_results = self.accepted_results.saturating_add(1);
                    completed.ranks.push(CompletedRank {
                        request: pending.request,
                        response,
                        engine_generation_id,
                        total_elapsed: result
                            .completed_at
                            .saturating_duration_since(pending.started_at),
                    });
                }
                continue;
            }
            if self
                .pending_decode
                .as_ref()
                .is_some_and(|pending| pending.matches_result(result.token))
            {
                let pending = self.pending_decode.take().expect("matched pending decode");
                let fresh = result.is_fresh();
                match result.status {
                    WorkerResultStatus::Decoded { mut response, .. } if fresh => {
                        if !self.request_preview(pending.request.clone(), &response) {
                            response.context_rank_ticket = 0;
                        }
                        completed.decode_finished = true;
                        self.accepted_results = self.accepted_results.saturating_add(1);
                        completed.decodes.push(CompletedDecode {
                            request: pending.request,
                            response,
                            total_elapsed: result
                                .completed_at
                                .saturating_duration_since(pending.started_at),
                        });
                    }
                    WorkerResultStatus::Failed(failure) => {
                        // Deadline failure discards the possibly desynchronized pipe session and
                        // clears transport backoff. Re-enqueueing here therefore uses a fresh
                        // connection and deadline without accepting a late response from attempt 1.
                        let generation = decode_generation(&pending.request);
                        if self.retry_decode(pending, failure) {
                            completed.decode_retries_scheduled =
                                completed.decode_retries_scheduled.saturating_add(1);
                        } else {
                            completed.decode_finished = true;
                            completed.decode_failures.push(failure);
                            completed.abandoned_decodes.push(generation);
                        }
                    }
                    WorkerResultStatus::Decoded { .. } => {
                        let generation = decode_generation(&pending.request);
                        if self.retry_decode(pending, WorkerFailure::DeadlineExpired) {
                            completed.decode_retries_scheduled =
                                completed.decode_retries_scheduled.saturating_add(1);
                        } else {
                            completed.decode_finished = true;
                            completed
                                .decode_failures
                                .push(WorkerFailure::DeadlineExpired);
                            completed.abandoned_decodes.push(generation);
                        }
                    }
                    _ => {
                        completed.decode_finished = true;
                    }
                }
            }
        }
        if self
            .pending_decode_retry
            .as_ref()
            .is_some_and(|retry| Instant::now() >= retry.due)
        {
            let retry = self.pending_decode_retry.take().expect("due decode retry");
            let generation = decode_generation(&retry.request);
            if !self.enqueue_decode(retry.request, retry.retries) {
                completed.decode_finished = true;
                completed
                    .decode_failures
                    .push(WorkerFailure::ServiceUnavailable);
                completed.abandoned_decodes.push(generation);
            }
        }
        // The notification window also calls this on its 250 ms heartbeat. Lost, expired,
        // or evicted optional replies must end the visible pending state, even with no new key.
        if self
            .pending_preview
            .as_ref()
            .is_some_and(|pending| Instant::now() >= pending.deadline)
        {
            let pending = self
                .pending_preview
                .take()
                .expect("expired context preview");
            completed
                .previews
                .push((pending.request, pending.unavailable));
        }
        completed
    }

    pub(crate) fn cancel_rank(&mut self) {
        self.pending_rank = None;
        self.worker.cancel_queued_rank();
    }

    pub(crate) fn cancel_decode(&mut self) {
        self.pending_decode_retry = None;
        self.pending_preview = None;
        self.pending_decode = None;
        self.worker.cancel_queued_decode();
    }

    /// A Decode for the current input is queued, running, or waiting for its retry.
    pub(crate) fn decode_in_flight(&self) -> bool {
        self.pending_decode.is_some() || self.pending_decode_retry.is_some()
    }

    /// The Decode in flight was asked for this exact generation. Keys queued behind it
    /// (docs/134) must not ask again: a new request would replace it and drop its answer.
    pub(crate) fn decode_in_flight_for(
        &self,
        context_epoch: ContextEpoch,
        generation: Generation,
    ) -> bool {
        let wanted = (context_epoch, generation);
        self.pending_decode
            .as_ref()
            .is_some_and(|pending| decode_generation(&pending.request) == wanted)
            || self
                .pending_decode_retry
                .as_ref()
                .is_some_and(|retry| decode_generation(&retry.request) == wanted)
    }

    /// Asks the owner thread to drain results once more after the current callback returns,
    /// so work that became possible inside an edit session runs outside it.
    pub(crate) fn nudge(&self) {
        if let Some(window) = self.window.as_ref() {
            window.notifier().notify();
        }
    }

    /// Blocks the owner thread until the worker publishes any result or `timeout` passes.
    /// Returns false at once when no Decode is running, so a caller never waits for nothing.
    pub(crate) fn wait_for_decode_result(&self, timeout: Duration) -> bool {
        self.pending_decode.is_some() && self.worker.wait_for_results(timeout)
    }

    pub(crate) fn finish_foreground_decode(&mut self) {
        self.pending_decode_retry = None;
        self.pending_decode = None;
        self.worker.cancel_queued_fallback_decode();
    }

    pub(crate) fn stop(&mut self) -> StopReport {
        self.pending_decode_retry = None;
        self.last_hosted_ui_probe = None;
        if let Some(window) = self.window.as_ref() {
            window.disable_notifications();
        }
        self.pending_rank = None;
        self.pending_decode = None;
        self.pending_preview = None;
        let report = self.worker.stop();
        let _ = self.worker.take_results();
        report
    }

    #[cfg(test)]
    fn delivered_notifications(&self) -> u64 {
        self.window
            .as_ref()
            .map_or(0, NotificationWindow::delivered)
    }

    fn next_token(&mut self) -> u64 {
        let token = self.next_token;
        self.next_token = self.next_token.saturating_add(1).max(1);
        token
    }
}

fn decode_generation(request: &EngineDecodeRequest) -> (ContextEpoch, Generation) {
    (request.context_epoch(), request.composition_generation())
}

fn next_async_decode_retry(failure: WorkerFailure, current: u8) -> Option<(u8, Duration)> {
    let delay = *ASYNC_DECODE_RETRY_DELAYS.get(usize::from(current))?;
    let delay = match failure {
        WorkerFailure::DeadlineExpired => delay,
        WorkerFailure::ServiceUnavailable | WorkerFailure::Backoff => {
            delay.max(Duration::from_millis(250))
        }
        WorkerFailure::Protocol | WorkerFailure::CircuitOpen => return None,
    };
    Some((current + 1, delay))
}

#[cfg(test)]
mod tests {
    use std::thread;
    use std::time::{Duration, Instant};

    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };

    use super::*;
    use crate::ipc_worker::StopDisposition;

    fn scoped_bridge(scope: &str) -> IpcBridge {
        let worker = TipIpcWorker::start_with_config(
            Arc::new(NoopNotifier),
            Arc::new(crate::ipc_worker::NoopObserver),
            crate::ipc_worker::WorkerConfig {
                endpoint_scope: Some(scope.into()),
                ..crate::ipc_worker::WorkerConfig::default()
            },
        )
        .unwrap();
        IpcBridge {
            pending_preview: None,
            worker,
            window: None,
            next_token: 1,
            accepted_results: 0,
            pending_rank: None,
            pending_decode: None,
            pending_decode_retry: None,
            pending_next_word: None,
            last_hosted_ui_probe: None,
        }
    }

    #[test]
    fn slow_inflight_decode_coalesces_typing_and_delivers_only_latest_generation() {
        let scope = format!("slow-coalesce-{}", std::process::id());
        let (server, received) = crate::ipc_worker::reliability_tests::start_delayed_fixture(
            &scope,
            Duration::from_millis(180),
        );
        let mut bridge = scoped_bridge(&scope);
        let inputs = ["bing", "binggeng", "binggengxin", "binggengxinwangyeshuju"];
        for (i, raw) in inputs.iter().enumerate() {
            let request = EngineDecodeRequest::product_foreground(
                ContextId(1),
                ime_types::ContextEpoch(2),
                Generation(i as u64 + 1),
                *raw,
                "",
                "",
                None,
            )
            .unwrap();
            let _ = bridge.decode_foreground(&request);
            bridge.request_decode(request);
        }
        let until = Instant::now() + Duration::from_secs(3);
        let completed = loop {
            let completed = bridge.drain_completed();
            if !completed.decodes.is_empty() {
                break completed;
            }
            assert!(
                Instant::now() < until,
                "latest request was lost after slow work"
            );
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(completed.decodes.len(), 1);
        assert_eq!(completed.decodes[0].request.raw_pinyin(), inputs[3]);
        assert_eq!(
            completed.decodes[0].request.composition_generation(),
            Generation(4)
        );
        bridge.stop();
        server.join().unwrap();
        assert_eq!(
            received.lock().unwrap().as_slice(),
            [inputs[0], inputs[3]],
            "unsent obsolete prefixes were recomputed"
        );
    }

    #[test]
    fn stopping_slow_completion_cancels_io_without_waiting_for_the_background_lifetime() {
        let scope = format!("slow-stop-{}", std::process::id());
        let (server, received) = crate::ipc_worker::reliability_tests::start_delayed_fixture(
            &scope,
            Duration::from_millis(300),
        );
        let mut bridge = scoped_bridge(&scope);
        bridge.request_decode(decode_request(1));
        let until = Instant::now() + Duration::from_secs(2);
        while received.lock().unwrap().is_empty() {
            assert!(Instant::now() < until);
            thread::sleep(Duration::from_millis(1));
        }
        let stop = bridge.stop();
        assert_eq!(stop.disposition, StopDisposition::Joined);
        assert!(stop.elapsed <= crate::ipc_worker::STOP_BUDGET);
        assert_eq!(stop.snapshot.active_requests, 0);
        assert_eq!(stop.snapshot.result_depth, 0);
        server.join().unwrap();
    }

    #[test]
    fn slow_current_decode_survives_foreground_timeout_without_reconnecting_or_recomputing() {
        use crate::ipc_worker::{NoopObserver, WorkerConfig};
        let scope = format!("slow-current-{}", std::process::id());
        let (server, received) = crate::ipc_worker::reliability_tests::start_delayed_fixture(
            &scope,
            Duration::from_millis(180),
        );
        let worker = TipIpcWorker::start_with_config(
            Arc::new(NoopNotifier),
            Arc::new(NoopObserver),
            WorkerConfig {
                endpoint_scope: Some(scope),
                ..WorkerConfig::default()
            },
        )
        .unwrap();
        let mut bridge = IpcBridge {
            pending_preview: None,
            worker,
            window: None,
            next_token: 1,
            accepted_results: 0,
            pending_rank: None,
            pending_decode: None,
            pending_decode_retry: None,
            pending_next_word: None,
            last_hosted_ui_probe: None,
        };
        let foreground = EngineDecodeRequest::product_foreground(
            ContextId(1),
            ime_types::ContextEpoch(2),
            Generation(3),
            "binggengxinwangyeshuju",
            "今日周五 完整采集指标",
            "",
            None,
        )
        .unwrap();
        let started = Instant::now();
        let foreground_result = bridge.decode_foreground(&foreground);
        assert!(
            started.elapsed() < Duration::from_millis(60),
            "owner thread blocked on slow IO"
        );
        assert!(foreground_result.is_err());
        let fallback = EngineDecodeRequest::product_default(
            ContextId(1),
            ime_types::ContextEpoch(2),
            Generation(3),
            "binggengxinwangyeshuju",
            "今日周五 完整采集指标",
            "",
            None,
        )
        .unwrap();
        bridge.request_decode(fallback);
        let until = Instant::now() + Duration::from_secs(3);
        let mut decoded = Vec::new();
        while Instant::now() < until {
            let completed = bridge.drain_completed();
            decoded.extend(completed.decodes);
            if !decoded.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        bridge.stop();
        server.join().unwrap();
        assert_eq!(
            decoded.len(),
            1,
            "current candidate was discarded solely because storage was slow"
        );
        assert_eq!(decoded[0].request.raw_pinyin(), "binggengxinwangyeshuju");
        assert_eq!(decoded[0].response.candidates[0].text, "并更新网页数据");
        assert!(
            decoded[0].response.elapsed_us > 45_000,
            "slow work remains a recorded performance miss"
        );
        assert_eq!(
            received.lock().unwrap().as_slice(),
            ["binggengxinwangyeshuju"]
        );
    }

    fn decode_request(generation: u64) -> EngineDecodeRequest {
        EngineDecodeRequest::product_default(
            ContextId(1),
            ime_types::ContextEpoch(2),
            Generation(generation),
            "nihao",
            "",
            "",
            None,
        )
        .expect("valid bridge decode request")
    }

    #[test]
    fn commit_key_wait_returns_when_a_late_foreground_reply_lands() {
        use crate::ipc_worker::{NoopObserver, WorkerConfig};
        let scope = format!("commit-wait-{}", std::process::id());
        let (server, _received) = crate::ipc_worker::reliability_tests::start_delayed_fixture(
            &scope,
            Duration::from_millis(60),
        );
        let worker = TipIpcWorker::start_with_config(
            Arc::new(NoopNotifier),
            Arc::new(NoopObserver),
            WorkerConfig {
                endpoint_scope: Some(scope),
                ..WorkerConfig::default()
            },
        )
        .unwrap();
        let mut bridge = IpcBridge {
            pending_preview: None,
            worker,
            window: None,
            next_token: 1,
            accepted_results: 0,
            pending_rank: None,
            pending_decode: None,
            pending_decode_retry: None,
            pending_next_word: None,
            last_hosted_ui_probe: None,
        };
        let started = Instant::now();
        assert!(
            !bridge.wait_for_decode_result(Duration::from_millis(100)),
            "nothing in flight"
        );
        assert!(started.elapsed() < Duration::from_millis(10));

        let foreground = EngineDecodeRequest::product_foreground(
            ContextId(1),
            ime_types::ContextEpoch(2),
            Generation(3),
            "binggengxinwangyeshuju",
            "",
            "",
            None,
        )
        .unwrap();
        assert!(bridge.decode_foreground(&foreground).is_err());
        assert!(bridge.decode_in_flight());
        let until = Instant::now() + Duration::from_secs(3);
        let mut decoded = Vec::new();
        while decoded.is_empty() && Instant::now() < until {
            if bridge.wait_for_decode_result(Duration::from_millis(100)) {
                decoded.extend(bridge.drain_completed().decodes);
            }
        }
        bridge.stop();
        server.join().unwrap();
        assert_eq!(decoded.len(), 1, "the late reply is the current answer");
        assert_eq!(decoded[0].request.raw_pinyin(), "binggengxinwangyeshuju");
        assert!(!bridge.decode_in_flight());
    }

    #[test]
    fn a_reply_seconds_late_still_lands_for_the_keys_queued_behind_it() {
        use crate::ipc_worker::{NoopObserver, WorkerConfig};
        let scope = format!("queued-wait-{}", std::process::id());
        let (server, _received) = crate::ipc_worker::reliability_tests::start_delayed_fixture(
            &scope,
            Duration::from_millis(1500),
        );
        let worker = TipIpcWorker::start_with_config(
            Arc::new(NoopNotifier),
            Arc::new(NoopObserver),
            WorkerConfig {
                endpoint_scope: Some(scope),
                ..WorkerConfig::default()
            },
        )
        .unwrap();
        let mut bridge = IpcBridge {
            pending_preview: None,
            worker,
            window: None,
            next_token: 1,
            accepted_results: 0,
            pending_rank: None,
            pending_decode: None,
            pending_decode_retry: None,
            pending_next_word: None,
            last_hosted_ui_probe: None,
        };
        let foreground = EngineDecodeRequest::product_foreground(
            ContextId(1),
            ime_types::ContextEpoch(2),
            Generation(3),
            "women",
            "",
            "",
            None,
        )
        .unwrap();
        let asked = Instant::now();
        assert!(bridge.decode_foreground(&foreground).is_err());
        // The first commit key waits a bounded time and gives the thread back.
        let waited = Instant::now();
        assert!(!bridge.wait_for_decode_result(Duration::from_millis(100)));
        assert!(waited.elapsed() < Duration::from_millis(400));
        // Only this generation counts as already asked for; a queued key must not ask again.
        assert!(bridge.decode_in_flight_for(ime_types::ContextEpoch(2), Generation(3)));
        assert!(!bridge.decode_in_flight_for(ime_types::ContextEpoch(2), Generation(4)));
        assert!(!bridge.decode_in_flight_for(ime_types::ContextEpoch(1), Generation(3)));
        let until = Instant::now() + Duration::from_secs(6);
        let mut decoded = Vec::new();
        while decoded.is_empty() && Instant::now() < until {
            if bridge.wait_for_decode_result(Duration::from_millis(100)) {
                decoded.extend(bridge.drain_completed().decodes);
            }
        }
        bridge.stop();
        server.join().unwrap();
        assert_eq!(decoded.len(), 1, "the late reply is still the current answer");
        assert_eq!(decoded[0].request.raw_pinyin(), "women");
        assert!(asked.elapsed() >= Duration::from_millis(1400));
        assert!(!bridge.decode_in_flight_for(ime_types::ContextEpoch(2), Generation(3)));
    }

    #[test]
    fn async_decode_retries_transient_failures_with_bounded_delays_and_fresh_budgets() {
        assert_eq!(
            next_async_decode_retry(WorkerFailure::DeadlineExpired, 0),
            Some((1, Duration::ZERO))
        );
        assert_eq!(
            next_async_decode_retry(WorkerFailure::DeadlineExpired, 1),
            Some((2, Duration::from_millis(250)))
        );
        assert_eq!(
            next_async_decode_retry(WorkerFailure::Backoff, 0),
            Some((1, Duration::from_millis(250)))
        );
        for failure in [
            WorkerFailure::DeadlineExpired,
            WorkerFailure::Backoff,
            WorkerFailure::ServiceUnavailable,
        ] {
            assert_eq!(
                next_async_decode_retry(failure, 2),
                Some((3, Duration::from_secs(1)))
            );
            assert_eq!(next_async_decode_retry(failure, 3), None);
        }
        for failure in [WorkerFailure::Protocol, WorkerFailure::CircuitOpen] {
            assert_eq!(next_async_decode_retry(failure, 0), None);
        }
    }

    #[test]
    fn deferred_recovery_preserves_raw_input_and_is_cancelled_by_edit_completion_and_stop()
    -> Result<()> {
        let _counter_guard = counter::test_counter_guard();
        let mut bridge = IpcBridge::start_headless()?;
        let request = EngineDecodeRequest::product_default(
            ContextId(1),
            ime_types::ContextEpoch(2),
            Generation(3),
            "zaijieshixia",
            "",
            "",
            None,
        )
        .unwrap();
        for action in 0..4 {
            assert!(bridge.retry_decode(
                PendingDecode {
                    token: 10,
                    request: request.clone(),
                    started_at: Instant::now(),
                    deadline_retries: 1
                },
                WorkerFailure::DeadlineExpired
            ));
            let retry = bridge.pending_decode_retry.as_ref().unwrap();
            assert_eq!(retry.request.raw_pinyin(), "zaijieshixia");
            assert_eq!(retry.request.composition_generation(), Generation(3));
            assert_eq!(retry.request.deadline_ms(), 45);
            assert!(!bridge.drain_completed().decode_finished);
            assert!(
                bridge.pending_decode.is_none(),
                "no busy-wait or early request during delay"
            );
            match action {
                0 => bridge.cancel_decode(),
                1 => bridge.finish_foreground_decode(),
                2 => {
                    bridge.request_decode(decode_request(4));
                    bridge.cancel_decode();
                }
                _ => {
                    bridge.stop();
                }
            }
            assert!(bridge.pending_decode_retry.is_none());
        }
        Ok(())
    }

    #[test]
    fn newer_decode_token_preempts_an_older_deadline_result() {
        let pending = PendingDecode {
            token: 12,
            request: decode_request(4),
            started_at: Instant::now(),
            deadline_retries: 0,
        };

        assert!(!pending.matches_result(11));
        assert!(pending.matches_result(12));
        assert_eq!(pending.request.composition_generation(), Generation(4));
    }

    #[test]
    fn unavailable_service_recovers_same_raw_generation_on_heartbeat_without_another_key() {
        use crate::ipc_worker::{NoopObserver, WorkerConfig};
        let scope = format!("bridge-outage-{}", std::process::id());
        let worker = TipIpcWorker::start_with_config(
            Arc::new(NoopNotifier),
            Arc::new(NoopObserver),
            WorkerConfig {
                endpoint_scope: Some(scope.clone()),
                ..WorkerConfig::default()
            },
        )
        .unwrap();
        let mut bridge = IpcBridge {
            pending_preview: None,
            worker,
            window: None,
            next_token: 1,
            accepted_results: 0,
            pending_rank: None,
            pending_decode: None,
            pending_decode_retry: None,
            pending_next_word: None,
            last_hosted_ui_probe: None,
        };
        let request = EngineDecodeRequest::product_default(
            ContextId(1),
            ime_types::ContextEpoch(2),
            Generation(3),
            "zaijieshixia",
            "",
            "",
            None,
        )
        .unwrap();
        bridge.request_decode(request.clone());
        let limit = Instant::now() + Duration::from_secs(2);
        while bridge.pending_decode_retry.is_none() {
            let result = bridge.drain_completed();
            assert!(
                !result.decode_finished,
                "a transient outage must retain recovery for this composition"
            );
            assert!(
                Instant::now() < limit,
                "failed to schedule delayed recovery"
            );
            thread::sleep(Duration::from_millis(1));
        }
        let server = crate::ipc_worker::reliability_tests::start_decode_fixture(&scope);
        // These ticks model the existing owner-window heartbeat; no request_decode/new key follows.
        let completed = loop {
            let completed = bridge.drain_completed();
            if completed.decode_finished {
                break completed;
            }
            assert!(
                Instant::now() < limit,
                "service became healthy but candidates never recovered"
            );
            thread::sleep(Duration::from_millis(5));
        };
        assert!(completed.decode_failures.is_empty());
        assert_eq!(completed.decodes.len(), 1);
        assert_eq!(
            completed.decodes[0].request,
            request.for_interactive_completion()
        );
        assert_eq!(completed.decodes[0].response.candidates[0].text, "再解释下");
        assert!(completed.decodes[0].total_elapsed <= Duration::from_millis(45));
        assert!(bridge.pending_decode_retry.is_none());
        bridge.stop();
        server.join().unwrap();
    }

    unsafe fn count_notification(context: *const c_void) {
        // SAFETY: the test keeps this AtomicU64 alive until after the window is destroyed.
        let counter = unsafe { &*context.cast::<AtomicU64>() };
        counter.fetch_add(1, Ordering::AcqRel);
    }

    fn pump_window_until(window: &NotificationWindow, expected: u64) {
        let deadline = Instant::now() + Duration::from_millis(250);
        while window.delivered() < expected {
            let mut message = MSG::default();
            // SAFETY: the output MSG is writable and filtering to this live HWND is valid.
            while unsafe { PeekMessageW(&mut message, Some(window.hwnd), 0, 0, PM_REMOVE) }
                .as_bool()
            {
                // SAFETY: PeekMessageW initialized this message for the current owner thread.
                let _ = unsafe { TranslateMessage(&message) };
                // SAFETY: dispatch stays on the window's creating thread.
                unsafe { DispatchMessageW(&message) };
            }
            assert!(Instant::now() < deadline, "notification message timed out");
            thread::yield_now();
        }
    }

    #[test]
    fn worker_notification_crosses_threads_through_private_message() -> Result<()> {
        let _counter_guard = counter::test_counter_guard();
        let callbacks = AtomicU64::new(0);
        let callback = NotificationCallback::new(
            std::ptr::from_ref(&callbacks).cast::<c_void>(),
            count_notification,
        );
        let window = NotificationWindow::create(Some(callback))?;
        let notifier = window.notifier();
        thread::spawn(move || notifier.notify())
            .join()
            .expect("notifier thread joins");
        pump_window_until(&window, 1);
        assert_eq!(window.delivered(), 1);
        assert_eq!(callbacks.load(Ordering::Acquire), 1);
        Ok(())
    }

    #[test]
    fn idle_bridge_deactivation_is_bounded_without_touching_the_product_endpoint() -> Result<()> {
        let _counter_guard = counter::test_counter_guard();
        let before = counter::counts();
        let mut bridge = IpcBridge::start_inner(false, None)?;
        assert_eq!(counter::counts().ipc_workers, before.ipc_workers + 2);
        let report = bridge.stop();
        assert_eq!(report.disposition, StopDisposition::Joined);
        assert!(report.elapsed <= crate::ipc_worker::STOP_BUDGET);
        assert_eq!(report.snapshot.queue_depth, 0);
        assert_eq!(report.snapshot.result_depth, 0);
        assert_eq!(report.snapshot.active_requests, 0);
        assert_eq!(counter::counts().ipc_workers, before.ipc_workers);
        assert_eq!(counter::counts().ipc_requests, before.ipc_requests);
        assert_eq!(bridge.delivered_notifications(), 0);
        Ok(())
    }
    fn reported_preview_request() -> EngineDecodeRequest {
        EngineDecodeRequest::product_default(
            ContextId(1),
            ime_types::ContextEpoch(2),
            Generation(3),
            "qinglimeiyongdewenjian",
            "",
            "",
            None,
        )
        .unwrap()
    }

    #[test]
    fn foreground_completion_keeps_preview_and_a_missing_reply_eventually_finishes() -> Result<()> {
        let _counter_guard = counter::test_counter_guard();
        let mut bridge = IpcBridge::start_headless()?;
        let request = reported_preview_request();
        bridge.pending_decode = Some(PendingDecode {
            token: 10,
            request: request.clone(),
            started_at: Instant::now(),
            deadline_retries: 0,
        });
        bridge.pending_preview = Some(PendingPreview {
            token: 11,
            request: request.clone(),
            deadline: Instant::now() + crate::ipc_worker::CONTEXT_PREVIEW_DEADLINE,
            unavailable: ime_ipc_protocol::ContextRankResponsePayload::unavailable(7, 2, [1; 32]),
        });
        bridge.finish_foreground_decode();
        assert!(bridge.pending_decode.is_none());
        assert_eq!(bridge.pending_preview.as_ref().unwrap().token, 11);
        assert!(bridge.drain_completed().previews.is_empty());
        bridge.pending_preview.as_mut().unwrap().deadline =
            Instant::now() - Duration::from_millis(1);
        let completed = bridge.drain_completed();
        assert_eq!(completed.previews.len(), 1);
        assert_eq!(completed.previews[0].0, request);
        assert_eq!(
            completed.previews[0].1.status,
            ime_ipc_protocol::ContextRankStatus::Unavailable
        );
        assert!(bridge.pending_preview.is_none());
        assert!(
            bridge.drain_completed().previews.is_empty(),
            "terminal state is emitted once"
        );
        bridge.stop();
        Ok(())
    }

    #[test]
    fn cancelling_the_composition_still_discards_its_preview() -> Result<()> {
        let _counter_guard = counter::test_counter_guard();
        let mut bridge = IpcBridge::start_headless()?;
        bridge.pending_preview = Some(PendingPreview {
            token: 11,
            request: reported_preview_request(),
            deadline: Instant::now() - Duration::from_millis(1),
            unavailable: ime_ipc_protocol::ContextRankResponsePayload::unavailable(7, 2, [1; 32]),
        });
        bridge.cancel_decode();
        assert!(bridge.pending_preview.is_none());
        assert!(bridge.drain_completed().previews.is_empty());
        bridge.stop();
        Ok(())
    }

    #[test]
    fn hosted_ui_reconnect_probe_throttles_and_recovers_without_decode() -> Result<()> {
        let _counter_guard = counter::test_counter_guard();
        let scope = format!("bridge-hosted-probe-{}", std::process::id());
        let window = NotificationWindow::create(None)?;
        let notifier = window.notifier();
        let worker = TipIpcWorker::start_with_config(
            notifier,
            Arc::new(crate::ipc_worker::NoopObserver),
            crate::ipc_worker::WorkerConfig {
                endpoint_scope: Some(scope.clone()),
                ..crate::ipc_worker::WorkerConfig::default()
            },
        )
        .expect("worker starts");
        let mut bridge = IpcBridge {
            pending_preview: None,
            worker,
            window: Some(window),
            next_token: 1,
            accepted_results: 0,
            pending_rank: None,
            pending_decode: None,
            pending_decode_retry: None,
            pending_next_word: None,
            last_hosted_ui_probe: None,
        };

        // First probe sends Health; an immediate second call within the throttle window is skipped.
        assert!(bridge.probe_hosted_candidate_ui_reconnect());
        assert!(!bridge.probe_hosted_candidate_ui_reconnect());

        // Start a hosted-UI capable server and allow the next probe to reconnect via Health.
        let mut server = ime_ipc_windows::PipeServer::create_scoped_current_user(&scope).unwrap();
        let server_thread = std::thread::spawn(move || {
            let wait = Duration::from_secs(2);
            server.accept(wait).unwrap();
            let hello_frame = server.read_frame(wait).unwrap();
            let hello = ime_ipc_protocol::Hello::decode(&hello_frame.payload).unwrap();
            let minor = hello_frame.header.protocol_minor;
            let nonce = 99;
            let ack = ime_ipc_protocol::HelloAck {
                status: 0,
                selected_minor: minor,
                max_frame_bytes: ime_ipc_protocol::MAX_FRAME_BYTES as u32,
                capabilities: hello.capabilities
                    & (ime_ipc_protocol::CAPABILITY_HEALTH
                        | ime_ipc_protocol::CAPABILITY_HOSTED_CANDIDATE_UI),
                session_nonce: nonce,
                process_id: std::process::id(),
                session_id: server.endpoint().session_id,
                build_id: *b"CNIME-M04-TIP001",
                engine_generation_id: Some([3; 32]),
            };
            server
                .write_frame(
                    &ime_ipc_protocol::Frame::new_with_minor(
                        minor,
                        ime_ipc_protocol::MessageKind::HelloAck,
                        ack.encode_for_minor(minor).unwrap(),
                        nonce,
                        0,
                        0,
                        0,
                    )
                    .unwrap(),
                    wait,
                )
                .unwrap();
            let health = server.read_frame(wait).unwrap();
            assert_eq!(health.header.kind, ime_ipc_protocol::MessageKind::Health);
            server
                .write_frame(
                    &ime_ipc_protocol::Frame::new_with_minor(
                        minor,
                        ime_ipc_protocol::MessageKind::HealthAck,
                        health.payload,
                        nonce,
                        health.header.request_id,
                        health.header.context_id,
                        health.header.generation,
                    )
                    .unwrap(),
                    wait,
                )
                .unwrap();
            std::thread::sleep(Duration::from_millis(50));
        });

        let limit = Instant::now() + Duration::from_secs(3);
        while !bridge.supports_hosted_candidate_ui() {
            let _ = bridge.drain_completed();
            let _ = bridge.probe_hosted_candidate_ui_reconnect();
            assert!(
                Instant::now() < limit,
                "probe_hosted_candidate_ui_reconnect must recover hosted UI capability"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!bridge.probe_hosted_candidate_ui_reconnect());
        bridge.stop();
        server_thread.join().unwrap();
        Ok(())
    }
}
