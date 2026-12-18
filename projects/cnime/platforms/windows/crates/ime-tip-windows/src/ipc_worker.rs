use std::collections::{BTreeMap, VecDeque};
use std::fmt::{self, Display, Formatter};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use ime_ipc_protocol::{
    CANDIDATE_FEEDBACK_PROTOCOL_MINOR, CAPABILITY_CANDIDATE_FEEDBACK, CAPABILITY_CANDIDATE_SUBTITLE,
    CAPABILITY_CONTEXT_SESSION, CAPABILITY_DECODE, CAPABILITY_FRONTEND_STATUS, CAPABILITY_HEALTH,
    CAPABILITY_HOSTED_CANDIDATE_UI, CAPABILITY_INPUT_CONFIG, CAPABILITY_NEXT_WORD, CAPABILITY_RANK,
    CAPABILITY_TYPING_STATS, CONTEXT_SESSION_PROTOCOL_MINOR, CandidateFeedbackRequestPayload,
    CandidateFeedbackResponsePayload, CandidateUiAckPayload, CandidateUiActionKind,
    CandidateUiActionPayload, CandidateUiActionWaitPayload, CandidateUiPhase,
    CandidateUiUpdatePayload, ContextSnapshotPayload, ContextSnapshotSource, DecodeRequestPayload,
    DecodeResponsePayload, DecodeStatus, Frame, FrontendCommandKind, FrontendCommandPayload,
    FrontendStatusPayload, HOSTED_CANDIDATE_UI_PROTOCOL_MINOR, Health, Hello, HelloAck,
    InputConfigCommand, InputConfigField, InputConfigSnapshot, MAX_DECODE_CANDIDATES,
    MAX_DECODE_DEADLINE_MS, MAX_FRAME_BYTES, MIN_COMPATIBLE_PROTOCOL_MINOR, MessageKind,
    NEXT_WORD_PROTOCOL_MINOR, NextWordRequestPayload, NextWordResponsePayload,
    OUTPUT_SCRIPT_PROTOCOL_MINOR, PROTOCOL_MINOR, ProtocolError, RankCandidatePayload,
    RankRequestPayload, RankResponsePayload, SENSITIVE_BASE_DECODE_PROTOCOL_MINOR, TypingCounters,
};
use ime_ipc_protocol::{
    CAPABILITY_CONTEXT_RANK, ContextRankRequestPayload, ContextRankResponsePayload,
    ContextRankStatus,
};
use ime_ipc_windows::{EndpointIdentity, PipeClient, TransportError};
use ime_model_api::{CandidateScore, RankRequest, RankResponse};
use ime_types::{CandidateId, ContextEpoch, ContextId, Generation};
use windows::Win32::Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows::core::HRESULT;

pub const COMMAND_CAPACITY: usize = 8;
pub const RESULT_CAPACITY: usize = 8;
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(20);
pub const IO_TIMEOUT: Duration = Duration::from_millis(45);
pub const CONTEXT_PREVIEW_DEADLINE: Duration = Duration::from_millis(250);
pub const HEALTH_DEADLINE: Duration = Duration::from_millis(45);
pub const STOP_BUDGET: Duration = Duration::from_millis(100);
pub const FOREGROUND_DECODE_DEADLINE_MS: u16 = 16;
// A safety bound for one background operation, not a performance acceptance threshold.
// UI waiting remains 16 ms and normal decode performance is still measured against 45 ms.
pub const INTERACTIVE_COMPLETION_LIFETIME: Duration = Duration::from_secs(30);
pub const CANDIDATE_FEEDBACK_DEADLINE: Duration = Duration::from_millis(100);
pub const CANDIDATE_UI_UPDATE_DEADLINE: Duration = Duration::from_millis(120);
pub const CANDIDATE_UI_ACTION_POLL_MS: u16 = 60;
pub const INPUT_CONFIG_DEADLINE: Duration = Duration::from_millis(100);
pub const FRONTEND_STATUS_DEADLINE: Duration = Duration::from_millis(100);
const FRONTEND_COMMAND_DELIVERY_TTL: Duration = Duration::from_secs(1);

const TIP_BUILD_ID: [u8; 16] = *b"CNIME-M04-TIP001";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnqueueError {
    Full,
    Stopping,
}

impl Display for EnqueueError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => formatter.write_str("TIP IPC command queue is full"),
            Self::Stopping => formatter.write_str("TIP IPC worker is stopping"),
        }
    }
}

impl std::error::Error for EnqueueError {}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkerFailure {
    DeadlineExpired,
    ServiceUnavailable,
    Backoff,
    Protocol,
    CircuitOpen,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WorkerResultStatus {
    ContextPreview {
        response: ContextRankResponsePayload,
    },
    HealthAck {
        round_trip: Duration,
    },
    Ranked {
        response: RankResponse,
        engine_generation_id: Option<[u8; 32]>,
        round_trip: Duration,
    },
    Decoded {
        response: DecodeResponsePayload,
        round_trip: Duration,
    },
    NextWord {
        response: NextWordResponsePayload,
        round_trip: Duration,
    },
    InputConfig {
        snapshot: InputConfigSnapshot,
        command: Option<InputConfigCommand>,
    },
    FrontendCommand {
        command: FrontendCommandPayload,
    },
    CandidateUiAction {
        action: CandidateUiActionPayload,
    },
    Failed(WorkerFailure),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EngineDecodeRequest {
    context_id: ContextId,
    context_epoch: ContextEpoch,
    composition_generation: Generation,
    raw_pinyin: String,
    left_context: String,
    converted_prefix: String,
    right_context: String,
    document_right_context: String,
    context_snapshot: ContextSnapshotPayload,
    expected_engine_generation_id: Option<[u8; 32]>,
    deadline_ms: u16,
    max_candidates: u8,
    await_current_completion: bool,
}

impl EngineDecodeRequest {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        context_id: ContextId,
        context_epoch: ContextEpoch,
        composition_generation: Generation,
        raw_pinyin: impl Into<String>,
        left_context: impl Into<String>,
        converted_prefix: impl Into<String>,
        expected_engine_generation_id: Option<[u8; 32]>,
        deadline_ms: u16,
        max_candidates: u8,
    ) -> Result<Self, ProtocolError> {
        if context_id.0 == 0 || composition_generation.0 == 0 {
            return Err(ProtocolError::InvalidDecodeRequest("zero frame identity"));
        }
        let left_context = left_context.into();
        let request = Self {
            context_id,
            context_epoch,
            composition_generation,
            raw_pinyin: raw_pinyin.into(),
            context_snapshot: ContextSnapshotPayload {
                context_epoch: context_epoch.0,
                revision: composition_generation.0,
                source: ContextSnapshotSource::SuffixOnly,
                text: left_context.clone(),
            },
            left_context,
            converted_prefix: converted_prefix.into(),
            right_context: String::new(),
            document_right_context: String::new(),
            expected_engine_generation_id,
            deadline_ms,
            max_candidates,
            await_current_completion: false,
        };
        request.payload().encode()?;
        request.context_snapshot.validate()?;
        Ok(request)
    }

    pub fn with_document_context(mut self, text: impl Into<String>) -> Result<Self, ProtocolError> {
        self.context_snapshot.source = ContextSnapshotSource::DocumentSnapshot;
        self.context_snapshot.text = text.into();
        self.context_snapshot.validate()?;
        Ok(self)
    }

    /// Adds the explicit ASCII typed right after the raw pinyin, so the host ranks the pinyin
    /// together with what follows it.
    pub fn with_right_context(mut self, text: impl Into<String>) -> Result<Self, ProtocolError> {
        self.right_context = text.into();
        self.payload().encode()?;
        Ok(self)
    }

    /// Adds the document text directly right of the caret (docs/139), cut to what the protocol
    /// carries: a few characters, ending before the first control character. Text the protocol
    /// would still refuse is dropped rather than failing the request, so the page then ranks as
    /// it did without it.
    #[must_use]
    pub fn with_document_right_context(mut self, text: &str) -> Self {
        self.document_right_context = text
            .chars()
            .take(ime_ipc_protocol::MAX_DECODE_DOCUMENT_RIGHT_CONTEXT_CHARS)
            .take_while(|character| !character.is_control())
            .collect();
        if self.payload().encode().is_err() {
            self.document_right_context.clear();
        }
        self
    }

    #[must_use]
    pub fn without_document_context(mut self) -> Self {
        self.context_snapshot.source = ContextSnapshotSource::Unavailable;
        self.context_snapshot.text.clear();
        self
    }

    #[must_use]
    pub const fn context_id(&self) -> ContextId {
        self.context_id
    }

    /// Marks this request as password/PIN-sensitive while preserving base lexicon conversion.
    /// Surrounding document text is always erased before the request can reach the host.
    #[must_use]
    pub fn sensitive_base_only(mut self) -> Self {
        self.left_context.clear();
        self.document_right_context.clear();
        self.context_snapshot.source = ContextSnapshotSource::SensitiveBaseOnly;
        self.context_snapshot.text.clear();
        self
    }

    #[must_use]
    pub const fn context_epoch(&self) -> ContextEpoch {
        self.context_epoch
    }

    #[must_use]
    pub const fn composition_generation(&self) -> Generation {
        self.composition_generation
    }

    #[must_use]
    pub fn raw_pinyin(&self) -> &str {
        &self.raw_pinyin
    }

    #[must_use]
    pub fn left_context(&self) -> &str {
        &self.left_context
    }

    #[must_use]
    pub fn converted_prefix(&self) -> &str {
        &self.converted_prefix
    }

    #[must_use]
    pub fn right_context(&self) -> &str {
        &self.right_context
    }

    #[must_use]
    pub fn document_right_context(&self) -> &str {
        &self.document_right_context
    }

    #[must_use]
    pub const fn context_snapshot(&self) -> &ContextSnapshotPayload {
        &self.context_snapshot
    }

    #[must_use]
    pub const fn expected_engine_generation_id(&self) -> Option<[u8; 32]> {
        self.expected_engine_generation_id
    }

    #[must_use]
    pub const fn deadline_ms(&self) -> u16 {
        self.deadline_ms
    }

    #[must_use]
    pub const fn max_candidates(&self) -> u8 {
        self.max_candidates
    }

    fn payload(&self) -> DecodeRequestPayload {
        DecodeRequestPayload {
            context_epoch: self.context_epoch.0,
            deadline_ms: self.deadline_ms,
            max_candidates: self.max_candidates,
            raw_pinyin: self.raw_pinyin.clone(),
            left_context: self.left_context.clone(),
            converted_prefix: self.converted_prefix.clone(),
            right_context: self.right_context.clone(),
            document_right_context: self.document_right_context.clone(),
            expected_engine_generation_id: self.expected_engine_generation_id,
        }
    }
}

impl EngineDecodeRequest {
    /// Allows delivery of a still-current background result after the normal performance budget.
    /// The wire budget remains unchanged; identity and cancellation checks are still mandatory.
    pub fn for_interactive_completion(mut self) -> Self {
        self.deadline_ms = MAX_DECODE_DEADLINE_MS;
        self.await_current_completion = true;
        self
    }

    pub(crate) const fn awaits_current_completion(&self) -> bool {
        self.await_current_completion
    }

    pub fn product_foreground(
        context_id: ContextId,
        context_epoch: ContextEpoch,
        composition_generation: Generation,
        raw_pinyin: impl Into<String>,
        left_context: impl Into<String>,
        converted_prefix: impl Into<String>,
        expected_engine_generation_id: Option<[u8; 32]>,
    ) -> Result<Self, ProtocolError> {
        Self::new(
            context_id,
            context_epoch,
            composition_generation,
            raw_pinyin,
            left_context,
            converted_prefix,
            expected_engine_generation_id,
            FOREGROUND_DECODE_DEADLINE_MS,
            u8::try_from(MAX_DECODE_CANDIDATES).expect("decode candidate bound fits u8"),
        )
    }

    pub fn product_default(
        context_id: ContextId,
        context_epoch: ContextEpoch,
        composition_generation: Generation,
        raw_pinyin: impl Into<String>,
        left_context: impl Into<String>,
        converted_prefix: impl Into<String>,
        expected_engine_generation_id: Option<[u8; 32]>,
    ) -> Result<Self, ProtocolError> {
        Self::new(
            context_id,
            context_epoch,
            composition_generation,
            raw_pinyin,
            left_context,
            converted_prefix,
            expected_engine_generation_id,
            MAX_DECODE_DEADLINE_MS,
            u8::try_from(MAX_DECODE_CANDIDATES).expect("decode candidate bound fits u8"),
        )
    }
}

#[derive(Clone, Debug)]
pub struct WorkerResult {
    pub token: u64,
    pub connection_epoch: u64,
    pub session_nonce: u64,
    pub request_id: u64,
    pub completed_at: Instant,
    pub deadline: Instant,
    pub status: WorkerResultStatus,
}

impl WorkerResult {
    #[must_use]
    pub fn is_fresh(&self) -> bool {
        self.completed_at <= self.deadline
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StopDisposition {
    Joined,
    TimedOut,
    AlreadyStopped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StopReport {
    pub disposition: StopDisposition,
    pub elapsed: Duration,
    pub snapshot: WorkerSnapshot,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkerSnapshot {
    pub running: bool,
    pub connected: bool,
    pub queue_depth: usize,
    pub result_depth: usize,
    pub active_requests: usize,
    pub completed_requests: u64,
    pub dropped_results: u64,
    pub protocol_failures: u64,
    pub last_negotiated_protocol_minor: Option<u16>,
    pub minor_fallbacks: u64,
    pub panicked: bool,
}

pub trait ResultNotifier: Send + Sync + 'static {
    fn notify(&self);
}

#[derive(Debug, Default)]
pub struct NoopNotifier;

impl ResultNotifier for NoopNotifier {
    fn notify(&self) {}
}

pub trait LifecycleObserver: Send + Sync + 'static {
    fn worker_started(&self) {}
    fn worker_stopped(&self) {}
    fn request_started(&self) {}
    fn request_stopped(&self) {}
}

#[derive(Debug, Default)]
pub struct NoopObserver;

impl LifecycleObserver for NoopObserver {}

#[derive(Clone, Debug)]
pub struct WorkerConfig {
    pub endpoint_scope: Option<String>,
    pub connect_timeout: Duration,
    pub io_timeout: Duration,
    pub health_deadline: Duration,
    pub stop_budget: Duration,
    pub retry_backoff: [Duration; 4],
    pub protocol_failure_limit: u32,
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            endpoint_scope: None,
            connect_timeout: CONNECT_TIMEOUT,
            io_timeout: IO_TIMEOUT,
            health_deadline: HEALTH_DEADLINE,
            stop_budget: STOP_BUDGET,
            retry_backoff: [
                Duration::from_millis(250),
                Duration::from_secs(1),
                Duration::from_secs(5),
                Duration::from_secs(30),
            ],
            protocol_failure_limit: 3,
        }
    }
}

#[derive(Clone, Debug)]
pub struct DirectDecodeOutcome {
    pub response: DecodeResponsePayload,
    pub round_trip: Duration,
    pub total_elapsed: Duration,
}

#[derive(Debug)]
pub struct WorkerStartError(std::io::Error);

impl Display for WorkerStartError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "cannot start TIP IPC worker: {}", self.0)
    }
}

impl std::error::Error for WorkerStartError {}

/// Cloneable, non-blocking handle used by the language-bar item and the text service. All pipe IO
/// remains on the management worker, independently of latency-critical Decode.
#[derive(Clone)]
pub(crate) struct InputConfigClient {
    queue: Arc<CommandQueue>,
    next_token: Arc<AtomicU64>,
}

/// Cloneable handle used by the TSF owner thread to enqueue session heartbeats without doing pipe
/// IO or waiting inside a key callback.
#[derive(Clone)]
pub(crate) struct FrontendStatusClient {
    queue: Arc<CommandQueue>,
    next_token: Arc<AtomicU64>,
}

impl FrontendStatusClient {
    pub(crate) fn try_report(
        &self,
        status: FrontendStatusPayload,
        typing: TypingCounters,
    ) -> Result<(), EnqueueError> {
        status.validate().map_err(|_| EnqueueError::Full)?;
        let token = self
            .next_token
            .fetch_add(1, Ordering::AcqRel)
            .max(1_u64 << 62);
        self.queue.push(WorkerCommand::FrontendStatus {
            token,
            deadline: Instant::now() + FRONTEND_STATUS_DEADLINE,
            status,
            typing,
        })
    }
}

impl InputConfigClient {
    pub(crate) fn try_refresh(&self) -> Result<(), EnqueueError> {
        let token = self.next_token();
        self.queue.push(WorkerCommand::InputConfigGet {
            token,
            deadline: Instant::now() + INPUT_CONFIG_DEADLINE,
        })
    }

    pub(crate) fn try_update(
        &self,
        field: InputConfigField,
        enabled: bool,
    ) -> Result<(), EnqueueError> {
        let command = InputConfigCommand { field, enabled };
        let token = self.next_token();
        self.queue.push(WorkerCommand::InputConfigUpdate {
            token,
            deadline: Instant::now() + INPUT_CONFIG_DEADLINE,
            command,
        })
    }

    fn next_token(&self) -> u64 {
        self.next_token
            .fetch_add(1, Ordering::AcqRel)
            .max(1_u64 << 63)
    }
}

pub struct TipIpcWorker {
    queue: Arc<CommandQueue>,
    results: Arc<ResultSlot>,
    stats: Arc<WorkerStats>,
    stopped_rx: mpsc::Receiver<()>,
    join: Option<JoinHandle<()>>,
    control: ControlWorker,
    health_deadline: Duration,
    stop_budget: Duration,
    stopped: bool,
    input_config_tokens: Arc<AtomicU64>,
    frontend_status_tokens: Arc<AtomicU64>,
    foreground_decode_tokens: AtomicU64,
    candidate_ui_waiter: CandidateUiWaiter,
    shared_connection: SharedConnectionState,
}

impl TipIpcWorker {
    pub fn start(
        notifier: Arc<dyn ResultNotifier>,
        observer: Arc<dyn LifecycleObserver>,
    ) -> Result<Self, WorkerStartError> {
        Self::start_with_config(notifier, observer, WorkerConfig::default())
    }

    pub fn start_with_config(
        notifier: Arc<dyn ResultNotifier>,
        observer: Arc<dyn LifecycleObserver>,
        config: WorkerConfig,
    ) -> Result<Self, WorkerStartError> {
        let health_deadline = config.health_deadline;
        let stop_budget = config.stop_budget;
        let queue = Arc::new(CommandQueue::new(COMMAND_CAPACITY));
        let results = Arc::new(ResultSlot::new(RESULT_CAPACITY));
        let stats = Arc::new(WorkerStats::default());
        let input_config_tokens = Arc::new(AtomicU64::new(1_u64 << 63));
        let frontend_status_tokens = Arc::new(AtomicU64::new(1_u64 << 62));
        let (stopped_tx, stopped_rx) = mpsc::sync_channel(1);
        let thread_queue = Arc::clone(&queue);
        let thread_results = Arc::clone(&results);
        let thread_stats = Arc::clone(&stats);
        let thread_observer = Arc::clone(&observer);
        let shared_connection = shared_connection_state(config.endpoint_scope.as_ref());
        stats.connected.store(
            shared_connection.flags.connected.load(Ordering::Acquire),
            Ordering::Release,
        );
        stats.hosted_candidate_ui.store(
            shared_connection
                .flags
                .hosted_candidate_ui
                .load(Ordering::Acquire),
            Ordering::Release,
        );
        let thread_shared_connection = Arc::clone(&shared_connection);
        // Settings and status-bar IO can wait for disk or a busy control listener. Neither may
        // occupy the only Decode executor, even when the data pipe and decoder are healthy.
        let mut control =
            ControlWorker::start(Arc::clone(&notifier), Arc::clone(&observer), config.clone())?;

        let candidate_ui_waiter = CandidateUiWaiter::new(
            Arc::clone(&notifier),
            Arc::clone(&observer),
            Arc::clone(&results),
            Arc::clone(&stats),
            config.clone(),
        );

        observer.worker_started();
        let spawn = thread::Builder::new()
            .name("cnime-tip-ipc".to_owned())
            .spawn(move || {
                let _exit = WorkerExitGuard {
                    stats: Arc::clone(&thread_stats),
                    observer: thread_observer,
                    stopped_tx: Some(stopped_tx),
                };
                thread_stats.running.store(true, Ordering::Release);
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    worker_loop(
                        &thread_queue,
                        &thread_results,
                        &thread_stats,
                        notifier.as_ref(),
                        _exit.observer.as_ref(),
                        &config,
                        &thread_shared_connection,
                    );
                }));
                if outcome.is_err() {
                    thread_stats.panicked.store(true, Ordering::Release);
                }
            });

        let join = match spawn {
            Ok(join) => join,
            Err(error) => {
                observer.worker_stopped();
                control.queue.stop_and_clear();
                let _ = control.join_until(Instant::now() + stop_budget);
                return Err(WorkerStartError(error));
            }
        };

        Ok(Self {
            queue,
            results,
            stats,
            stopped_rx,
            join: Some(join),
            control,
            health_deadline,
            stop_budget,
            stopped: false,
            input_config_tokens,
            frontend_status_tokens,
            foreground_decode_tokens: AtomicU64::new(1),
            candidate_ui_waiter,
            shared_connection,
        })
    }

    /// Runs the latency-critical base Decode on the worker-owned transport and waits only for the
    /// request's protocol deadline. Foreground and background work therefore share one negotiated
    /// data-pipe session instead of reserving two long-lived pipe instances per TIP service.
    pub fn decode_foreground(
        &self,
        request: &EngineDecodeRequest,
    ) -> Result<DirectDecodeOutcome, WorkerFailure> {
        if self.stopped {
            return Err(WorkerFailure::ServiceUnavailable);
        }
        let started_at = Instant::now();
        let deadline = started_at + Duration::from_millis(u64::from(request.deadline_ms()));
        let token = self
            .foreground_decode_tokens
            .fetch_add(1, Ordering::AcqRel)
            .max(1);
        let (response_tx, response_rx) = mpsc::sync_channel(1);
        self.queue
            .push(WorkerCommand::ForegroundDecode {
                token,
                deadline,
                request: request.clone(),
                response: response_tx,
            })
            .map_err(|_| WorkerFailure::ServiceUnavailable)?;
        let wait = deadline.saturating_duration_since(Instant::now());
        match response_rx.recv_timeout(wait) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(WorkerFailure::DeadlineExpired),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(WorkerFailure::ServiceUnavailable),
        }
    }

    pub fn try_send_health(&self, token: u64) -> Result<(), EnqueueError> {
        self.try_send_health_with_deadline(token, Instant::now() + self.health_deadline())
    }

    pub(crate) fn decode_interactive_foreground(
        &self,
        token: u64,
        request: &EngineDecodeRequest,
    ) -> Result<Result<DirectDecodeOutcome, WorkerFailure>, EnqueueError> {
        let started = Instant::now();
        let (response, received) = mpsc::sync_channel(1);
        self.queue.push(WorkerCommand::ForegroundDecode {
            token,
            deadline: started + INTERACTIVE_COMPLETION_LIFETIME,
            request: request.clone(),
            response,
        })?;
        // Only the caller's synchronous wait expires here. The same work and response mailbox
        // remain alive; the bridge must not issue a duplicate async Decode after this timeout.
        Ok(
            match received.recv_timeout(
                Duration::from_millis(u64::from(FOREGROUND_DECODE_DEADLINE_MS))
                    .saturating_sub(started.elapsed()),
            ) {
                Ok(outcome) => outcome,
                Err(mpsc::RecvTimeoutError::Timeout) => Err(WorkerFailure::DeadlineExpired),
                Err(mpsc::RecvTimeoutError::Disconnected) => Err(WorkerFailure::ServiceUnavailable),
            },
        )
    }

    pub fn try_send_health_with_deadline(
        &self,
        token: u64,
        deadline: Instant,
    ) -> Result<(), EnqueueError> {
        self.queue.push(WorkerCommand::Health { token, deadline })
    }

    pub fn try_send_rank(&self, token: u64, request: RankRequest) -> Result<(), EnqueueError> {
        let deadline = Instant::now() + Duration::from_millis(u64::from(request.deadline_ms()));
        self.queue.push(WorkerCommand::Rank {
            token,
            deadline,
            request,
        })
    }

    pub fn try_send_decode(
        &self,
        token: u64,
        request: EngineDecodeRequest,
    ) -> Result<(), EnqueueError> {
        let deadline = Instant::now()
            + if request.awaits_current_completion() {
                INTERACTIVE_COMPLETION_LIFETIME
            } else {
                Duration::from_millis(u64::from(request.deadline_ms()))
            };
        self.queue.push(WorkerCommand::Decode {
            token,
            deadline,
            request,
        })
    }

    pub fn try_send_context_preview(
        &self,
        token: u64,
        request: EngineDecodeRequest,
        ticket: u64,
        engine_generation: [u8; 32],
    ) -> Result<(), EnqueueError> {
        self.queue.push(WorkerCommand::ContextPreview {
            token,
            request,
            ticket,
            engine_generation,
            deadline: Instant::now() + CONTEXT_PREVIEW_DEADLINE,
        })
    }

    pub fn try_send_next_word(
        &self,
        token: u64,
        context_id: ContextId,
        generation: Generation,
        request: NextWordRequestPayload,
    ) -> Result<(), EnqueueError> {
        let deadline = Instant::now() + Duration::from_millis(u64::from(request.deadline_ms.max(45)));
        self.queue.push(WorkerCommand::NextWord {
            token,
            deadline,
            context_id,
            generation,
            request,
        })
    }

    pub fn try_send_candidate_feedback(
        &self,
        context_id: ContextId,
        composition_generation: Generation,
        stable_id: u64,
    ) -> Result<(), EnqueueError> {
        CandidateFeedbackRequestPayload { stable_id }
            .encode()
            .map_err(|_| EnqueueError::Full)?;
        self.queue.push(WorkerCommand::CandidateFeedback {
            deadline: Instant::now() + CANDIDATE_FEEDBACK_DEADLINE,
            context_id,
            composition_generation,
            stable_id,
        })
    }

    #[must_use]
    pub fn supports_hosted_candidate_ui(&self) -> bool {
        !self.stopped
            && !self.queue.is_stopping()
            && !self.stats.panicked.load(Ordering::Acquire)
            && self
                .shared_connection
                .flags
                .hosted_candidate_ui
                .load(Ordering::Acquire)
    }

    pub fn try_send_candidate_ui_update(
        &self,
        payload: CandidateUiUpdatePayload,
    ) -> Result<(), EnqueueError> {
        if self.stopped {
            return Err(EnqueueError::Stopping);
        }
        payload.validate().map_err(|_| EnqueueError::Full)?;
        self.queue.push(WorkerCommand::CandidateUiUpdate {
            deadline: Instant::now() + CANDIDATE_UI_UPDATE_DEADLINE,
            payload,
        })
    }

    pub fn set_candidate_ui_action_watch(&self, target: Option<(u64, u32)>) {
        if self.stopped {
            return;
        }
        self.candidate_ui_waiter.set_target(target);
    }

    #[must_use]
    pub(crate) fn input_config_client(&self) -> InputConfigClient {
        InputConfigClient {
            queue: Arc::clone(&self.control.queue),
            next_token: Arc::clone(&self.input_config_tokens),
        }
    }

    #[must_use]
    pub(crate) fn frontend_status_client(&self) -> FrontendStatusClient {
        FrontendStatusClient {
            queue: Arc::clone(&self.control.queue),
            next_token: Arc::clone(&self.frontend_status_tokens),
        }
    }

    pub fn cancel_queued_rank(&self) {
        self.queue.remove_rank();
    }

    pub fn cancel_queued_decode(&self) {
        self.queue.remove_decode();
    }

    pub(crate) fn cancel_queued_fallback_decode(&self) {
        self.queue.remove_fallback_decode();
    }

    /// Blocks until the data worker queues a result or `timeout` passes.
    #[must_use]
    pub fn wait_for_results(&self, timeout: Duration) -> bool {
        self.results.wait_for_value(timeout)
    }

    #[must_use]
    pub fn take_results(&self) -> Vec<WorkerResult> {
        let mut results = self.results.take_all();
        results.extend(self.control.results.take_all());
        results
    }

    #[must_use]
    pub fn snapshot(&self) -> WorkerSnapshot {
        WorkerSnapshot {
            running: self.stats.running.load(Ordering::Acquire)
                || self.control.stats.running.load(Ordering::Acquire),
            connected: !self.stopped
                && !self.queue.is_stopping()
                && !self.stats.panicked.load(Ordering::Acquire)
                && self.shared_connection.flags.connected.load(Ordering::Acquire),
            queue_depth: self.queue.len() + self.control.queue.len(),
            result_depth: self.results.len() + self.control.results.len(),
            active_requests: self.stats.active_requests.load(Ordering::Acquire)
                + self.control.stats.active_requests.load(Ordering::Acquire),
            completed_requests: self.stats.completed_requests.load(Ordering::Acquire)
                + self
                    .control
                    .stats
                    .completed_requests
                    .load(Ordering::Acquire),
            dropped_results: self.stats.dropped_results.load(Ordering::Acquire)
                + self.control.stats.dropped_results.load(Ordering::Acquire),
            protocol_failures: self.stats.protocol_failures.load(Ordering::Acquire),
            last_negotiated_protocol_minor: self
                .stats
                .negotiated_minor_valid
                .load(Ordering::Acquire)
                .then(|| {
                    u16::try_from(
                        self.stats
                            .last_negotiated_protocol_minor
                            .load(Ordering::Acquire),
                    )
                    .expect("stored protocol minor fits u16")
                }),
            minor_fallbacks: self.stats.minor_fallbacks.load(Ordering::Acquire),
            panicked: self.stats.panicked.load(Ordering::Acquire)
                || self.control.stats.panicked.load(Ordering::Acquire),
        }
    }

    pub fn stop(&mut self) -> StopReport {
        if self.stopped {
            return StopReport {
                disposition: StopDisposition::AlreadyStopped,
                elapsed: Duration::ZERO,
                snapshot: self.snapshot(),
            };
        }
        self.stopped = true;
        let started = Instant::now();
        self.queue.stop_and_clear();
        self.control.queue.stop_and_clear();
        self.candidate_ui_waiter.signal_stop();
        self.results.clear();
        self.control.results.clear();

        let disposition = match self.stopped_rx.recv_timeout(self.stop_budget) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(join) = self.join.take() {
                    let _ = join.join();
                }
                StopDisposition::Joined
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // A detached worker remains counted by the TIP lifecycle observer until its
                // bounded transport operation unwinds. DllCanUnloadNow therefore stays false.
                crate::counter::note_worker_detached();
                self.join.take();
                StopDisposition::TimedOut
            }
        };
        let control_joined = self.control.join_until(started + self.stop_budget);
        let waiter_joined = self.candidate_ui_waiter.join_until(started + self.stop_budget);
        let disposition = if control_joined && waiter_joined {
            disposition
        } else {
            StopDisposition::TimedOut
        };
        self.results.clear();
        self.control.results.clear();
        StopReport {
            disposition,
            elapsed: started.elapsed(),
            snapshot: self.snapshot(),
        }
    }

    fn health_deadline(&self) -> Duration {
        self.health_deadline
    }
}

impl Drop for TipIpcWorker {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

#[derive(Clone, Debug)]
enum WorkerCommand {
    ContextPreview {
        token: u64,
        deadline: Instant,
        request: EngineDecodeRequest,
        ticket: u64,
        engine_generation: [u8; 32],
    },
    ForegroundDecode {
        token: u64,
        deadline: Instant,
        request: EngineDecodeRequest,
        response: mpsc::SyncSender<Result<DirectDecodeOutcome, WorkerFailure>>,
    },
    Health {
        token: u64,
        deadline: Instant,
    },
    Rank {
        token: u64,
        deadline: Instant,
        request: RankRequest,
    },
    Decode {
        token: u64,
        deadline: Instant,
        request: EngineDecodeRequest,
    },
    NextWord {
        token: u64,
        deadline: Instant,
        context_id: ContextId,
        generation: Generation,
        request: NextWordRequestPayload,
    },
    CandidateFeedback {
        deadline: Instant,
        context_id: ContextId,
        composition_generation: Generation,
        stable_id: u64,
    },
    CandidateUiUpdate {
        deadline: Instant,
        payload: CandidateUiUpdatePayload,
    },
    InputConfigGet {
        token: u64,
        deadline: Instant,
    },
    InputConfigUpdate {
        token: u64,
        deadline: Instant,
        command: InputConfigCommand,
    },
    FrontendStatus {
        token: u64,
        deadline: Instant,
        status: FrontendStatusPayload,
        typing: TypingCounters,
    },
}

struct QueueState {
    commands: VecDeque<WorkerCommand>,
    shutdown_frontend: Option<WorkerCommand>,
    shutdown_candidate_hides: Vec<CandidateUiUpdatePayload>,
    stopping: bool,
}

struct CommandQueue {
    capacity: usize,
    state: Mutex<QueueState>,
    ready: Condvar,
}

impl CommandQueue {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            state: Mutex::new(QueueState {
                commands: VecDeque::with_capacity(capacity),
                shutdown_frontend: None,
                shutdown_candidate_hides: Vec::new(),
                stopping: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn push(&self, command: WorkerCommand) -> Result<(), EnqueueError> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.stopping {
            return Err(EnqueueError::Stopping);
        }
        let foreground = matches!(&command, WorkerCommand::ForegroundDecode { .. });
        if foreground {
            // Once typing continues, only the latest unsent generation has any value. Keep
            // the in-flight operation alive to avoid rebuilding decoder state under IO pressure.
            state
                .commands
                .retain(|queued| !matches!(queued, WorkerCommand::ForegroundDecode { .. }));
        }
        if matches!(
            &command,
            WorkerCommand::ForegroundDecode { .. }
                | WorkerCommand::Decode { .. }
                | WorkerCommand::ContextPreview { .. }
        ) {
            state.commands.retain(|queued| {
                !matches!(
                    queued,
                    WorkerCommand::ContextPreview { .. } | WorkerCommand::NextWord { .. }
                )
            });
        }
        if matches!(&command, WorkerCommand::NextWord { .. }) {
            state
                .commands
                .retain(|queued| !matches!(queued, WorkerCommand::NextWord { .. }));
        }
        if foreground {
            state
                .commands
                .retain(|queued| !matches!(queued, WorkerCommand::Decode { .. }));
            if state.commands.len() >= self.capacity
                && let Some(index) = state.commands.iter().rposition(|queued| {
                    matches!(
                        queued,
                        WorkerCommand::Rank { .. }
                            | WorkerCommand::NextWord { .. }
                            | WorkerCommand::Health { .. }
                            | WorkerCommand::InputConfigGet { .. }
                            | WorkerCommand::FrontendStatus { .. }
                    )
                })
            {
                state.commands.remove(index);
            }
        }
        if let WorkerCommand::CandidateUiUpdate { payload, .. } = &command {
            let key = (payload.frontend_session_id, payload.thread_id);
            state.commands.retain(|queued| {
                !matches!(
                    queued,
                    WorkerCommand::CandidateUiUpdate {
                        payload: queued_payload,
                        ..
                    } if (queued_payload.frontend_session_id, queued_payload.thread_id) == key
                )
            });
            if state.commands.len() >= self.capacity
                && let Some(index) = state.commands.iter().position(|queued| {
                    matches!(
                        queued,
                        WorkerCommand::Rank { .. }
                            | WorkerCommand::NextWord { .. }
                            | WorkerCommand::Health { .. }
                            | WorkerCommand::ContextPreview { .. }
                    )
                })
            {
                state.commands.remove(index);
            }
        }
        if matches!(&command, WorkerCommand::Rank { .. }) {
            state
                .commands
                .retain(|queued| !matches!(queued, WorkerCommand::Rank { .. }));
        }
        if matches!(&command, WorkerCommand::Decode { .. }) {
            state.commands.retain(|queued| {
                !matches!(
                    queued,
                    WorkerCommand::Decode { .. } | WorkerCommand::ForegroundDecode { .. }
                )
            });
        }
        if matches!(&command, WorkerCommand::InputConfigGet { .. }) {
            state
                .commands
                .retain(|queued| !matches!(queued, WorkerCommand::InputConfigGet { .. }));
        }
        if let WorkerCommand::InputConfigUpdate { command, .. } = &command {
            state.commands.retain(|queued| {
                !matches!(
                    queued,
                    WorkerCommand::InputConfigUpdate {
                        command: queued_command,
                        ..
                    } if queued_command.field == command.field
                )
            });
        }
        if matches!(&command, WorkerCommand::FrontendStatus { .. }) {
            state
                .commands
                .retain(|queued| !matches!(queued, WorkerCommand::FrontendStatus { .. }));
        }
        if matches!(&command, WorkerCommand::CandidateFeedback { .. })
            && state.commands.len() >= self.capacity
            && let Some(index) = state.commands.iter().position(|queued| {
                matches!(
                    queued,
                    WorkerCommand::Rank { .. } | WorkerCommand::Decode { .. }
                )
            })
        {
            state.commands.remove(index);
        }
        if matches!(
            &command,
            WorkerCommand::InputConfigGet { .. } | WorkerCommand::InputConfigUpdate { .. }
        ) && state.commands.len() >= self.capacity
            && let Some(index) = state.commands.iter().position(|queued| {
                matches!(
                    queued,
                    WorkerCommand::InputConfigGet { .. }
                        | WorkerCommand::Rank { .. }
                        | WorkerCommand::Decode { .. }
                )
            })
        {
            state.commands.remove(index);
        }
        if state.commands.len() >= self.capacity {
            return Err(EnqueueError::Full);
        }
        if foreground {
            state.commands.push_front(command);
        } else {
            state.commands.push_back(command);
        }
        self.ready.notify_one();
        Ok(())
    }

    fn pop(&self) -> Option<WorkerCommand> {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while state.commands.is_empty() && !state.stopping {
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        if state.stopping {
            None
        } else {
            state.commands.pop_front()
        }
    }

    fn remove_rank(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state
            .commands
            .retain(|command| !matches!(command, WorkerCommand::Rank { .. }));
    }

    fn remove_decode(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.commands.retain(|command| {
            !matches!(
                command,
                WorkerCommand::Decode { .. }
                    | WorkerCommand::ForegroundDecode { .. }
                    | WorkerCommand::ContextPreview { .. }
            )
        });
    }

    fn remove_fallback_decode(&self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .commands
            .retain(|command| !matches!(command, WorkerCommand::Decode { .. }));
    }

    fn wait_preview_retry(&self) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.stopping || !state.commands.is_empty() {
            return false;
        }
        let (state, _) = self
            .ready
            .wait_timeout(state, Duration::from_millis(8))
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.stopping && state.commands.is_empty()
    }

    fn is_stopping(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .stopping
    }

    fn stop_and_clear(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.stopping = true;
        state.shutdown_frontend = state
            .commands
            .iter()
            .rev()
            .find_map(|command| match command {
                WorkerCommand::FrontendStatus { status, .. } if !status.active() => {
                    Some(command.clone())
                }
                _ => None,
            });
        state.shutdown_candidate_hides = state
            .commands
            .iter()
            .filter_map(|command| match command {
                WorkerCommand::CandidateUiUpdate { payload, .. }
                    if payload.phase == CandidateUiPhase::Hide =>
                {
                    Some(payload.clone())
                }
                _ => None,
            })
            .collect();
        state.commands.clear();
        self.ready.notify_all();
    }

    fn take_shutdown_frontend(&self) -> Option<WorkerCommand> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .shutdown_frontend
            .take()
    }

    fn take_shutdown_candidate_hides(&self) -> Vec<CandidateUiUpdatePayload> {
        std::mem::take(
            &mut self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .shutdown_candidate_hides,
        )
    }

    fn len(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .commands
            .len()
    }
}

struct ResultSlot {
    capacity: usize,
    values: Mutex<ResultBuffer>,
    ready: Condvar,
}

struct ResultBuffer {
    values: VecDeque<WorkerResult>,
    frontend_commands: VecDeque<WorkerResult>,
}

impl ResultSlot {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            values: Mutex::new(ResultBuffer {
                values: VecDeque::with_capacity(capacity),
                frontend_commands: VecDeque::with_capacity(capacity),
            }),
            ready: Condvar::new(),
        }
    }

    fn push(&self, value: WorkerResult) -> bool {
        let dropped = self.push_inner(value);
        self.ready.notify_all();
        dropped
    }

    /// Waits until a candidate-lane result is queued. Control commands are not awaited.
    fn wait_for_value(&self, timeout: Duration) -> bool {
        let values = self
            .values
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (values, _) = self
            .ready
            .wait_timeout_while(values, timeout, |buffer| buffer.values.is_empty())
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !values.values.is_empty()
    }

    fn push_inner(&self, value: WorkerResult) -> bool {
        let mut buffer = self
            .values
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let WorkerResultStatus::CandidateUiAction { action } = &value.status
            && action.kind == CandidateUiActionKind::None
        {
            return false;
        }
        if let WorkerResultStatus::FrontendCommand { command } = &value.status {
            if command.kind == FrontendCommandKind::None {
                // A heartbeat without an action must not erase an unhandled click.
                return false;
            }
            let now = Instant::now();
            buffer.frontend_commands.retain(|queued| {
                now.saturating_duration_since(queued.completed_at) < FRONTEND_COMMAND_DELIVERY_TTL
            });
            // Control actions have a separate bounded lane: neither candidate
            // results nor input-config snapshots may evict them, or vice versa.
            if buffer.frontend_commands.len() >= self.capacity {
                return true;
            }
            buffer.frontend_commands.push_back(value);
            return false;
        }
        let values = &mut buffer.values;
        if matches!(value.status, WorkerResultStatus::ContextPreview { .. })
            && values.len() >= self.capacity
        {
            return true;
        }
        let dropped = if values.len() >= self.capacity {
            if let Some(index) = values.iter().position(|queued| {
                matches!(queued.status, WorkerResultStatus::ContextPreview { .. })
            }) {
                values.remove(index);
            } else {
                values.pop_front();
            }
            true
        } else {
            false
        };
        values.push_back(value);
        dropped
    }

    fn take_all(&self) -> Vec<WorkerResult> {
        let mut values = self
            .values
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = Instant::now();
        let mut results: Vec<_> = values
            .frontend_commands
            .drain(..)
            .filter(|value| {
                now.saturating_duration_since(value.completed_at) < FRONTEND_COMMAND_DELIVERY_TTL
            })
            .collect();
        results.extend(values.values.drain(..));
        results
    }

    fn clear(&self) {
        let mut values = self
            .values
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        values.frontend_commands.clear();
        values.values.clear();
    }

    fn len(&self) -> usize {
        let values = self
            .values
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        values.values.len() + values.frontend_commands.len()
    }
}

#[derive(Default)]
struct WorkerStats {
    running: AtomicBool,
    connected: AtomicBool,
    hosted_candidate_ui: AtomicBool,
    active_requests: AtomicUsize,
    completed_requests: AtomicU64,
    dropped_results: AtomicU64,
    protocol_failures: AtomicU64,
    last_negotiated_protocol_minor: AtomicU64,
    negotiated_minor_valid: AtomicBool,
    minor_fallbacks: AtomicU64,
    panicked: AtomicBool,
}

struct WorkerExitGuard {
    stats: Arc<WorkerStats>,
    observer: Arc<dyn LifecycleObserver>,
    stopped_tx: Option<mpsc::SyncSender<()>>,
}

impl Drop for WorkerExitGuard {
    fn drop(&mut self) {
        self.stats.connected.store(false, Ordering::Release);
        self.stats
            .hosted_candidate_ui
            .store(false, Ordering::Release);
        self.stats.running.store(false, Ordering::Release);
        if let Some(sender) = self.stopped_tx.take() {
            let _ = sender.try_send(());
        }
        self.observer.worker_stopped();
    }
}

struct RequestGuard<'a> {
    stats: &'a WorkerStats,
    observer: &'a dyn LifecycleObserver,
}

impl<'a> RequestGuard<'a> {
    fn new(stats: &'a WorkerStats, observer: &'a dyn LifecycleObserver) -> Self {
        stats.active_requests.fetch_add(1, Ordering::AcqRel);
        observer.request_started();
        Self { stats, observer }
    }
}

impl Drop for RequestGuard<'_> {
    fn drop(&mut self) {
        self.stats.active_requests.fetch_sub(1, Ordering::AcqRel);
        self.observer.request_stopped();
    }
}

struct ConnectedSession {
    client: PipeClient,
    server_process_id: u32,
    protocol_minor: u16,
    engine_generation_id: Option<[u8; 32]>,
    nonce: u64,
    capabilities: u64,
    next_request_id: u64,
    epoch: u64,
    last_context_snapshot: Option<SentContextSnapshot>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SentContextSnapshot {
    context_id: u64,
    context_epoch: u64,
    source: ContextSnapshotSource,
    text: String,
}

impl SentContextSnapshot {
    fn from_request(request: &EngineDecodeRequest) -> Self {
        let snapshot = request.context_snapshot();
        Self {
            context_id: request.context_id().0,
            context_epoch: snapshot.context_epoch,
            source: snapshot.source,
            text: snapshot.text.clone(),
        }
    }
}

struct ConnectionState {
    session: Option<ConnectedSession>,
    last_hosted_candidate_ui: bool,
    next_epoch: u64,
    retry_index: usize,
    retry_at: Option<Instant>,
    consecutive_protocol_failures: u32,
    circuit_open: bool,
    circuit_server_process_id: Option<u32>,
}

impl ConnectionState {
    fn hosted_ui_available(&self) -> bool {
        if let Some(session) = self.session.as_ref() {
            session_supports_hosted_candidate_ui(session)
        } else {
            self.last_hosted_candidate_ui && !self.circuit_open && self.retry_at.is_none()
        }
    }
}

#[derive(Default)]
struct SharedSessionFlags {
    connected: AtomicBool,
    hosted_candidate_ui: AtomicBool,
}

impl SharedSessionFlags {
    fn sync_from(&self, connection: &ConnectionState) {
        self.connected
            .store(connection.session.is_some(), Ordering::Release);
        self.hosted_candidate_ui
            .store(connection.hosted_ui_available(), Ordering::Release);
    }

    fn mark_connected(&self, hosted_candidate_ui: bool) {
        self.connected.store(true, Ordering::Release);
        self.hosted_candidate_ui
            .store(hosted_candidate_ui, Ordering::Release);
    }
}

#[derive(Default)]
struct SharedConnection {
    state: Mutex<ConnectionState>,
    flags: SharedSessionFlags,
}

impl SharedConnection {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, ConnectionState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

type SharedConnectionState = Arc<SharedConnection>;
type ProcessConnectionRegistry = Mutex<BTreeMap<Option<String>, Weak<SharedConnection>>>;

static PROCESS_CONNECTIONS: OnceLock<ProcessConnectionRegistry> = OnceLock::new();

fn shared_connection_state(endpoint_scope: Option<&String>) -> SharedConnectionState {
    let registry = PROCESS_CONNECTIONS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut registry = registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    registry.retain(|_, connection| connection.strong_count() != 0);
    let key = endpoint_scope.cloned();
    if let Some(connection) = registry.get(&key).and_then(Weak::upgrade) {
        return connection;
    }
    let connection = Arc::new(SharedConnection::default());
    registry.insert(key, Arc::downgrade(&connection));
    connection
}

impl Default for ConnectionState {
    fn default() -> Self {
        Self {
            session: None,
            last_hosted_candidate_ui: false,
            next_epoch: 1,
            retry_index: 0,
            retry_at: None,
            consecutive_protocol_failures: 0,
            circuit_open: false,
            circuit_server_process_id: None,
        }
    }
}

// Separate queue and result capacity prevent optional management work from evicting a
// candidate result. Both threads retain the DLL lifecycle lease until their IO actually ends.
struct ControlWorker {
    queue: Arc<CommandQueue>,
    results: Arc<ResultSlot>,
    stats: Arc<WorkerStats>,
    stopped_rx: mpsc::Receiver<()>,
    join: Option<JoinHandle<()>>,
}

impl ControlWorker {
    fn start(
        notifier: Arc<dyn ResultNotifier>,
        observer: Arc<dyn LifecycleObserver>,
        config: WorkerConfig,
    ) -> Result<Self, WorkerStartError> {
        let queue = Arc::new(CommandQueue::new(COMMAND_CAPACITY));
        let results = Arc::new(ResultSlot::new(RESULT_CAPACITY));
        let stats = Arc::new(WorkerStats::default());
        let (stopped_tx, stopped_rx) = mpsc::sync_channel(1);
        let thread_queue = Arc::clone(&queue);
        let thread_results = Arc::clone(&results);
        let thread_stats = Arc::clone(&stats);
        let thread_observer = Arc::clone(&observer);

        observer.worker_started();
        let join = thread::Builder::new()
            .name("cnime-tip-control".into())
            .spawn(move || {
                let exit = WorkerExitGuard {
                    stats: Arc::clone(&thread_stats),
                    observer: thread_observer,
                    stopped_tx: Some(stopped_tx),
                };
                thread_stats.running.store(true, Ordering::Release);
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    control_worker_loop(
                        &thread_queue,
                        &thread_results,
                        &thread_stats,
                        notifier.as_ref(),
                        exit.observer.as_ref(),
                        &config,
                    );
                }));
                if outcome.is_err() {
                    thread_stats.panicked.store(true, Ordering::Release);
                }
            });
        let join = match join {
            Ok(join) => join,
            Err(error) => {
                observer.worker_stopped();
                return Err(WorkerStartError(error));
            }
        };
        Ok(Self {
            queue,
            results,
            stats,
            stopped_rx,
            join: Some(join),
        })
    }

    fn join_until(&mut self, deadline: Instant) -> bool {
        let joined = match self
            .stopped_rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(join) = self.join.take() {
                    let _ = join.join();
                }
                true
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                crate::counter::note_worker_detached();
                self.join.take();
                false
            }
        };
        self.results.clear();
        joined
    }
}

fn control_worker_loop(
    queue: &CommandQueue,
    results: &ResultSlot,
    stats: &WorkerStats,
    notifier: &dyn ResultNotifier,
    observer: &dyn LifecycleObserver,
    config: &WorkerConfig,
) {
    while let Some(command) = queue.pop() {
        if queue.is_stopping() {
            break;
        }
        match command {
            WorkerCommand::InputConfigGet { token, deadline } => {
                if !cfg!(test) && config.endpoint_scope.is_none() {
                    ime_preferences_windows::refresh_profile();
                    crate::diag_log::refresh_from_preferences();
                }
                let _request = RequestGuard::new(stats, observer);
                let result = process_input_config(queue, token, deadline, None, config);
                stats.completed_requests.fetch_add(1, Ordering::AcqRel);
                if !queue.is_stopping() {
                    if results.push(result) {
                        stats.dropped_results.fetch_add(1, Ordering::AcqRel);
                    }
                    notifier.notify();
                }
            }
            WorkerCommand::InputConfigUpdate {
                token,
                deadline,
                command,
            } => {
                let _request = RequestGuard::new(stats, observer);
                let result = process_input_config(queue, token, deadline, Some(command), config);
                stats.completed_requests.fetch_add(1, Ordering::AcqRel);
                if !queue.is_stopping() {
                    if results.push(result) {
                        stats.dropped_results.fetch_add(1, Ordering::AcqRel);
                    }
                    notifier.notify();
                }
            }
            WorkerCommand::FrontendStatus {
                token,
                deadline,
                status,
                typing,
            } => {
                if !cfg!(test) && config.endpoint_scope.is_none() {
                    ime_preferences_windows::refresh_profile();
                    crate::diag_log::refresh_from_preferences();
                }
                let _request = RequestGuard::new(stats, observer);
                let result = process_frontend_status(
                    queue,
                    token,
                    deadline,
                    (status, typing),
                    config,
                    !status.active(),
                );
                stats.completed_requests.fetch_add(1, Ordering::AcqRel);
                if !queue.is_stopping() {
                    if results.push(result) {
                        stats.dropped_results.fetch_add(1, Ordering::AcqRel);
                    }
                    notifier.notify();
                }
            }
            _ => unreachable!("data command in control queue"),
        }
    }

    if let Some(WorkerCommand::FrontendStatus {
        token,
        deadline,
        status,
        typing,
    }) = queue.take_shutdown_frontend()
    {
        let _ = process_frontend_status(queue, token, deadline, (status, typing), config, true);
    }

    results.clear();
}

fn worker_loop(
    queue: &CommandQueue,
    results: &ResultSlot,
    stats: &WorkerStats,
    notifier: &dyn ResultNotifier,
    observer: &dyn LifecycleObserver,
    config: &WorkerConfig,
    shared_connection: &SharedConnectionState,
) {
    while let Some(command) = queue.pop() {
        if queue.is_stopping() {
            break;
        }
        match command {
            WorkerCommand::ContextPreview {
                token,
                deadline,
                request,
                ticket,
                engine_generation,
            } => {
                if let Some(result) = process_context_preview(
                    queue,
                    shared_connection,
                    token,
                    deadline,
                    &request,
                    ticket,
                    engine_generation,
                ) {
                    if !queue.is_stopping() {
                        results.push(result);
                        notifier.notify();
                    }
                }
            }
            WorkerCommand::ForegroundDecode {
                token,
                deadline,
                request,
                response,
            } => {
                let _request = RequestGuard::new(stats, observer);
                let started_at = Instant::now();
                let result = {
                    let mut connection = shared_connection.lock_state();
                    let result = process_decode(
                        queue,
                        stats,
                        &shared_connection.flags,
                        &mut connection,
                        token,
                        deadline,
                        &request,
                        config,
                    );
                    sync_session_stats(stats, &shared_connection.flags, &connection);
                    result
                };
                stats.completed_requests.fetch_add(1, Ordering::AcqRel);
                let outcome = worker_result_to_decode_outcome(result.clone(), started_at);
                let _ = response.try_send(outcome);
                if request.awaits_current_completion() && !queue.is_stopping() {
                    if results.push(result) {
                        stats.dropped_results.fetch_add(1, Ordering::AcqRel);
                    }
                    notifier.notify();
                }
            }
            WorkerCommand::Health { token, deadline } => {
                let _request = RequestGuard::new(stats, observer);
                let result = {
                    let mut connection = shared_connection.lock_state();
                    let result = process_health(
                        queue,
                        stats,
                        &shared_connection.flags,
                        &mut connection,
                        token,
                        deadline,
                        config,
                    );
                    sync_session_stats(stats, &shared_connection.flags, &connection);
                    result
                };
                stats.completed_requests.fetch_add(1, Ordering::AcqRel);
                if !queue.is_stopping() {
                    if results.push(result) {
                        stats.dropped_results.fetch_add(1, Ordering::AcqRel);
                    }
                    notifier.notify();
                }
            }
            WorkerCommand::Rank {
                token,
                deadline,
                request,
            } => {
                let _request = RequestGuard::new(stats, observer);
                let result = {
                    let mut connection = shared_connection.lock_state();
                    let result = process_rank(
                        queue,
                        stats,
                        &shared_connection.flags,
                        &mut connection,
                        token,
                        deadline,
                        &request,
                        config,
                    );
                    sync_session_stats(stats, &shared_connection.flags, &connection);
                    result
                };
                stats.completed_requests.fetch_add(1, Ordering::AcqRel);
                if !queue.is_stopping() {
                    if results.push(result) {
                        stats.dropped_results.fetch_add(1, Ordering::AcqRel);
                    }
                    notifier.notify();
                }
            }
            WorkerCommand::Decode {
                token,
                deadline,
                request,
            } => {
                let _request = RequestGuard::new(stats, observer);
                let result = {
                    let mut connection = shared_connection.lock_state();
                    let result = process_decode(
                        queue,
                        stats,
                        &shared_connection.flags,
                        &mut connection,
                        token,
                        deadline,
                        &request,
                        config,
                    );
                    sync_session_stats(stats, &shared_connection.flags, &connection);
                    result
                };
                stats.completed_requests.fetch_add(1, Ordering::AcqRel);
                if !queue.is_stopping() {
                    if results.push(result) {
                        stats.dropped_results.fetch_add(1, Ordering::AcqRel);
                    }
                    notifier.notify();
                }
            }
            WorkerCommand::NextWord {
                token,
                deadline,
                context_id,
                generation,
                request,
            } => {
                let _request = RequestGuard::new(stats, observer);
                let result = {
                    let mut connection = shared_connection.lock_state();
                    let result = process_next_word(
                        queue,
                        stats,
                        &shared_connection.flags,
                        &mut connection,
                        token,
                        deadline,
                        context_id,
                        generation,
                        &request,
                        config,
                    );
                    sync_session_stats(stats, &shared_connection.flags, &connection);
                    result
                };
                stats.completed_requests.fetch_add(1, Ordering::AcqRel);
                if !queue.is_stopping() {
                    if results.push(result) {
                        stats.dropped_results.fetch_add(1, Ordering::AcqRel);
                    }
                    notifier.notify();
                }
            }
            WorkerCommand::CandidateFeedback {
                deadline,
                context_id,
                composition_generation,
                stable_id,
            } => {
                let _request = RequestGuard::new(stats, observer);
                {
                    let mut connection = shared_connection.lock_state();
                    process_candidate_feedback(
                        queue,
                        stats,
                        &shared_connection.flags,
                        &mut connection,
                        deadline,
                        context_id,
                        composition_generation,
                        stable_id,
                        config,
                    );
                    sync_session_stats(stats, &shared_connection.flags, &connection);
                }
                stats.completed_requests.fetch_add(1, Ordering::AcqRel);
            }
            WorkerCommand::CandidateUiUpdate { deadline, payload } => {
                let _request = RequestGuard::new(stats, observer);
                let (delivered, hosted_available) = {
                    let mut connection = shared_connection.lock_state();
                    let delivered = process_candidate_ui_update(
                        queue,
                        stats,
                        &shared_connection.flags,
                        &mut connection,
                        deadline,
                        &payload,
                        config,
                        false,
                    );
                    sync_session_stats(stats, &shared_connection.flags, &connection);
                    (delivered, connection.hosted_ui_available())
                };
                stats.completed_requests.fetch_add(1, Ordering::AcqRel);
                if !delivered
                    && payload.phase != CandidateUiPhase::Hide
                    && !hosted_available
                    && !queue.is_stopping()
                {
                    notifier.notify();
                }
            }
            WorkerCommand::InputConfigGet { .. }
            | WorkerCommand::InputConfigUpdate { .. }
            | WorkerCommand::FrontendStatus { .. } => unreachable!("control command in data queue"),
        }
    }

    for hide_payload in queue.take_shutdown_candidate_hides() {
        let mut connection = shared_connection.lock_state();
        process_candidate_ui_update(
            queue,
            stats,
            &shared_connection.flags,
            &mut connection,
            Instant::now() + Duration::from_millis(40),
            &hide_payload,
            config,
            true,
        );
        sync_session_stats(stats, &shared_connection.flags, &connection);
    }

    // PROCESS_CONNECTIONS stores only Weak references. The final worker for this endpoint drops
    // the shared state here, closing the pipe handle; stopping one of several TIP services cannot
    // tear down the process-wide transport still used by the others.
    stats.connected.store(false, Ordering::Release);
    stats
        .hosted_candidate_ui
        .store(false, Ordering::Release);
    results.clear();
}

fn worker_result_to_decode_outcome(
    result: WorkerResult,
    started_at: Instant,
) -> Result<DirectDecodeOutcome, WorkerFailure> {
    if !result.is_fresh() {
        return Err(WorkerFailure::DeadlineExpired);
    }
    match result.status {
        WorkerResultStatus::Decoded {
            response,
            round_trip,
        } => Ok(DirectDecodeOutcome {
            response,
            round_trip,
            total_elapsed: result.completed_at.saturating_duration_since(started_at),
        }),
        WorkerResultStatus::Failed(failure) => Err(failure),
        WorkerResultStatus::HealthAck { .. }
        | WorkerResultStatus::ContextPreview { .. }
        | WorkerResultStatus::Ranked { .. }
        | WorkerResultStatus::NextWord { .. }
        | WorkerResultStatus::InputConfig { .. }
        | WorkerResultStatus::FrontendCommand { .. }
        | WorkerResultStatus::CandidateUiAction { .. } => Err(WorkerFailure::Protocol),
    }
}

fn process_input_config(
    queue: &CommandQueue,
    token: u64,
    deadline: Instant,
    command: Option<InputConfigCommand>,
    config: &WorkerConfig,
) -> WorkerResult {
    if Instant::now() >= deadline {
        return failed_result(token, deadline, WorkerFailure::DeadlineExpired);
    }
    let operation = (|| -> Result<(InputConfigSnapshot, u64, u64), OperationError> {
        let connect_timeout = remaining(deadline, config.connect_timeout)?;
        let client = config
            .endpoint_scope
            .as_deref()
            .map_or_else(
                || PipeClient::connect_control_current_user(connect_timeout),
                |scope| PipeClient::connect_control_scoped_current_user(scope, connect_timeout),
            )
            .map_err(classify_transport)?;
        if queue.is_stopping() {
            return Err(OperationError::Transport);
        }
        let endpoint = client.endpoint().clone();
        let server_process_id = client.server().process_id;
        let hello = Hello {
            max_frame_bytes: MAX_FRAME_BYTES as u32,
            capabilities: CAPABILITY_HEALTH | CAPABILITY_INPUT_CONFIG,
            // SAFETY: this Win32 function has no pointer preconditions.
            process_id: unsafe { GetCurrentProcessId() },
            session_id: endpoint.session_id,
            build_id: TIP_BUILD_ID,
        };
        let hello_frame = Frame::new_with_minor(
            OUTPUT_SCRIPT_PROTOCOL_MINOR,
            MessageKind::Hello,
            hello
                .encode()
                .map_err(|_| OperationError::Protocol)?
                .to_vec(),
            0,
            0,
            0,
            0,
        )
        .map_err(|_| OperationError::Protocol)?;
        client
            .write_frame(&hello_frame, remaining(deadline, config.io_timeout)?)
            .map_err(classify_transport)?;
        let ack_frame = client
            .read_frame(remaining(deadline, config.io_timeout)?)
            .map_err(classify_transport)?;
        if ack_frame.header.kind != MessageKind::HelloAck
            || ack_frame.header.protocol_minor != OUTPUT_SCRIPT_PROTOCOL_MINOR
            || ack_frame.header.request_id != 0
            || ack_frame.header.context_id != 0
            || ack_frame.header.generation != 0
        {
            return Err(OperationError::Protocol);
        }
        let ack = HelloAck::decode_for_minor(&ack_frame.payload, OUTPUT_SCRIPT_PROTOCOL_MINOR)
            .map_err(|_| OperationError::Protocol)?;
        if ack.status != 0
            || ack.selected_minor != OUTPUT_SCRIPT_PROTOCOL_MINOR
            || ack.session_nonce == 0
            || ack.session_nonce != ack_frame.header.session_nonce
            || ack.process_id != server_process_id
            || ack.session_id != endpoint.session_id
            || ack.capabilities & !hello.capabilities != 0
            || ack.capabilities & CAPABILITY_INPUT_CONFIG == 0
        {
            return Err(OperationError::Protocol);
        }
        if queue.is_stopping() {
            return Err(OperationError::Transport);
        }
        let request_id = 1;
        let (kind, payload) = command
            .map_or((MessageKind::InputConfigGet, Vec::new()), |command| {
                (MessageKind::InputConfigUpdate, command.encode().to_vec())
            });
        let request = Frame::new_with_minor(
            OUTPUT_SCRIPT_PROTOCOL_MINOR,
            kind,
            payload,
            ack.session_nonce,
            request_id,
            0,
            0,
        )
        .map_err(|_| OperationError::Protocol)?;
        client
            .write_frame(&request, remaining(deadline, config.io_timeout)?)
            .map_err(classify_transport)?;
        let response = client
            .read_frame(remaining(deadline, config.io_timeout)?)
            .map_err(classify_transport)?;
        if response.header.kind != MessageKind::InputConfigSnapshot
            || response.header.protocol_minor != OUTPUT_SCRIPT_PROTOCOL_MINOR
            || response.header.session_nonce != ack.session_nonce
            || response.header.request_id != request_id
            || response.header.context_id != 0
            || response.header.generation != 0
        {
            return Err(OperationError::Protocol);
        }
        let snapshot =
            InputConfigSnapshot::decode(&response.payload).map_err(|_| OperationError::Protocol)?;
        if Instant::now() > deadline {
            return Err(OperationError::Deadline);
        }
        Ok((snapshot, ack.session_nonce, request_id))
    })();

    match operation {
        Ok((snapshot, session_nonce, request_id)) => WorkerResult {
            token,
            connection_epoch: 0,
            session_nonce,
            request_id,
            completed_at: Instant::now(),
            deadline,
            status: WorkerResultStatus::InputConfig { snapshot, command },
        },
        Err(error) => failed_result(token, deadline, error.worker_failure()),
    }
}

fn process_frontend_status(
    queue: &CommandQueue,
    token: u64,
    deadline: Instant,
    (status, typing): (FrontendStatusPayload, TypingCounters),
    config: &WorkerConfig,
    allow_stopping: bool,
) -> WorkerResult {
    if Instant::now() >= deadline {
        return failed_result(token, deadline, WorkerFailure::DeadlineExpired);
    }
    let operation = (|| -> Result<(FrontendCommandPayload, u64, u64), OperationError> {
        let connect_timeout = remaining(deadline, config.connect_timeout)?;
        let client = config
            .endpoint_scope
            .as_deref()
            .map_or_else(
                || PipeClient::connect_control_current_user(connect_timeout),
                |scope| PipeClient::connect_control_scoped_current_user(scope, connect_timeout),
            )
            .map_err(classify_transport)?;
        if queue.is_stopping() && !allow_stopping {
            return Err(OperationError::Transport);
        }
        let endpoint = client.endpoint().clone();
        let server_process_id = client.server().process_id;
        let hello = Hello {
            max_frame_bytes: MAX_FRAME_BYTES as u32,
            capabilities: CAPABILITY_HEALTH | CAPABILITY_FRONTEND_STATUS | CAPABILITY_TYPING_STATS,
            process_id: unsafe { GetCurrentProcessId() },
            session_id: endpoint.session_id,
            build_id: TIP_BUILD_ID,
        };
        let hello_frame = Frame::new_with_minor(
            OUTPUT_SCRIPT_PROTOCOL_MINOR,
            MessageKind::Hello,
            hello
                .encode()
                .map_err(|_| OperationError::Protocol)?
                .to_vec(),
            0,
            0,
            0,
            0,
        )
        .map_err(|_| OperationError::Protocol)?;
        client
            .write_frame(&hello_frame, remaining(deadline, config.io_timeout)?)
            .map_err(classify_transport)?;
        let ack_frame = client
            .read_frame(remaining(deadline, config.io_timeout)?)
            .map_err(classify_transport)?;
        if ack_frame.header.kind != MessageKind::HelloAck
            || ack_frame.header.protocol_minor != OUTPUT_SCRIPT_PROTOCOL_MINOR
            || ack_frame.header.request_id != 0
            || ack_frame.header.context_id != 0
            || ack_frame.header.generation != 0
        {
            return Err(OperationError::Protocol);
        }
        let ack = HelloAck::decode_for_minor(&ack_frame.payload, OUTPUT_SCRIPT_PROTOCOL_MINOR)
            .map_err(|_| OperationError::Protocol)?;
        if ack.status != 0
            || ack.selected_minor != OUTPUT_SCRIPT_PROTOCOL_MINOR
            || ack.session_nonce == 0
            || ack.session_nonce != ack_frame.header.session_nonce
            || ack.process_id != server_process_id
            || ack.session_id != endpoint.session_id
            || ack.capabilities & !hello.capabilities != 0
            || ack.capabilities & CAPABILITY_FRONTEND_STATUS == 0
        {
            return Err(OperationError::Protocol);
        }
        if queue.is_stopping() && !allow_stopping {
            return Err(OperationError::Transport);
        }
        let request_id = 1;
        // Hosts that did not acknowledge the counters keep receiving the original schema.
        let payload = if ack.capabilities & CAPABILITY_TYPING_STATS != 0 {
            status
                .encode_with_typing(typing)
                .map(|bytes| bytes.to_vec())
        } else {
            status.encode().map(|bytes| bytes.to_vec())
        }
        .map_err(|_| OperationError::Protocol)?;
        let request = Frame::new_with_minor(
            OUTPUT_SCRIPT_PROTOCOL_MINOR,
            MessageKind::FrontendStatusUpdate,
            payload,
            ack.session_nonce,
            request_id,
            0,
            0,
        )
        .map_err(|_| OperationError::Protocol)?;
        client
            .write_frame(&request, remaining(deadline, config.io_timeout)?)
            .map_err(classify_transport)?;
        let response = client
            .read_frame(remaining(deadline, config.io_timeout)?)
            .map_err(classify_transport)?;
        if response.header.kind != MessageKind::FrontendCommand
            || response.header.protocol_minor != OUTPUT_SCRIPT_PROTOCOL_MINOR
            || response.header.session_nonce != ack.session_nonce
            || response.header.request_id != request_id
            || response.header.context_id != 0
            || response.header.generation != 0
        {
            return Err(OperationError::Protocol);
        }
        let command = FrontendCommandPayload::decode(&response.payload)
            .map_err(|_| OperationError::Protocol)?;
        if command.session_id != status.session_id || Instant::now() > deadline {
            return Err(OperationError::Protocol);
        }
        Ok((command, ack.session_nonce, request_id))
    })();

    match operation {
        Ok((command, session_nonce, request_id)) => WorkerResult {
            token,
            connection_epoch: 0,
            session_nonce,
            request_id,
            completed_at: Instant::now(),
            deadline,
            status: WorkerResultStatus::FrontendCommand { command },
        },
        Err(error) => failed_result(token, deadline, error.worker_failure()),
    }
}

#[allow(clippy::too_many_arguments)]
fn process_candidate_feedback(
    queue: &CommandQueue,
    stats: &WorkerStats,
    shared_flags: &SharedSessionFlags,
    connection: &mut ConnectionState,
    deadline: Instant,
    context_id: ContextId,
    composition_generation: Generation,
    stable_id: u64,
    config: &WorkerConfig,
) {
    if Instant::now() >= deadline || connection.circuit_open {
        return;
    }
    if connection
        .retry_at
        .is_some_and(|retry_at| Instant::now() < retry_at)
    {
        return;
    }
    if connection.session.is_none() {
        match connect_and_handshake(queue, stats, shared_flags, connection, deadline, config) {
            Ok(session) => {
                stats
                    .last_negotiated_protocol_minor
                    .store(u64::from(session.protocol_minor), Ordering::Release);
                stats.negotiated_minor_valid.store(true, Ordering::Release);
                connection.session = Some(session);
                connection.retry_at = None;
                stats.connected.store(true, Ordering::Release);
            }
            Err(error) => {
                register_failure(
                    connection,
                    stats,
                    error.error,
                    error.server_process_id,
                    config,
                );
                return;
            }
        }
    }
    if queue.is_stopping() {
        return;
    }
    let Some(session) = connection.session.as_mut() else {
        return;
    };
    // Rolling compatibility: a new TIP connected to a minor-0..2 host simply does not emit the
    // new message. Candidate conversion remains fully functional and learning resumes after the
    // host is updated.
    if session.protocol_minor < CANDIDATE_FEEDBACK_PROTOCOL_MINOR
        || session.capabilities & CAPABILITY_CANDIDATE_FEEDBACK == 0
    {
        return;
    }
    let server_process_id = session.server_process_id;
    let request_id = session.next_request_id;
    session.next_request_id = session.next_request_id.saturating_add(1).max(1);
    let payload = match (CandidateFeedbackRequestPayload { stable_id }).encode() {
        Ok(payload) => payload.to_vec(),
        Err(_) => return,
    };
    let request = match Frame::new_with_minor(
        session.protocol_minor,
        MessageKind::CandidateFeedbackRequest,
        payload,
        session.nonce,
        request_id,
        context_id.0,
        composition_generation.0,
    ) {
        Ok(request) => request,
        Err(_) => return,
    };
    let operation = (|| {
        let write_timeout = remaining(deadline, config.io_timeout)?;
        session
            .client
            .write_frame(&request, write_timeout)
            .map_err(classify_transport)?;
        if queue.is_stopping() {
            return Err(OperationError::Transport);
        }
        let read_timeout = remaining(deadline, config.io_timeout)?;
        let response = session
            .client
            .read_frame(read_timeout)
            .map_err(classify_transport)?;
        if response.header.kind != MessageKind::CandidateFeedbackResponse
            || response.header.protocol_minor != session.protocol_minor
            || response.header.session_nonce != session.nonce
            || response.header.request_id != request_id
            || response.header.context_id != context_id.0
            || response.header.generation != composition_generation.0
        {
            return Err(OperationError::Protocol);
        }
        CandidateFeedbackResponsePayload::decode(&response.payload)
            .map_err(|_| OperationError::Protocol)?;
        if Instant::now() > deadline {
            return Err(OperationError::Deadline);
        }
        Ok(())
    })();
    match operation {
        Ok(()) => {
            connection.retry_index = 0;
            connection.retry_at = None;
            connection.consecutive_protocol_failures = 0;
        }
        Err(error) => register_failure(connection, stats, error, Some(server_process_id), config),
    }
}

fn session_supports_hosted_candidate_ui(session: &ConnectedSession) -> bool {
    session.protocol_minor >= HOSTED_CANDIDATE_UI_PROTOCOL_MINOR
        && (session.capabilities & CAPABILITY_HOSTED_CANDIDATE_UI != 0)
}

fn sync_session_stats(
    stats: &WorkerStats,
    shared_flags: &SharedSessionFlags,
    connection: &ConnectionState,
) {
    let connected = connection.session.is_some();
    let hosted_candidate_ui = connection.hosted_ui_available();
    stats.connected.store(connected, Ordering::Release);
    stats
        .hosted_candidate_ui
        .store(hosted_candidate_ui, Ordering::Release);
    shared_flags.sync_from(connection);
}

#[allow(clippy::too_many_arguments)]
fn process_candidate_ui_update(
    queue: &CommandQueue,
    stats: &WorkerStats,
    shared_flags: &SharedSessionFlags,
    connection: &mut ConnectionState,
    deadline: Instant,
    payload: &CandidateUiUpdatePayload,
    config: &WorkerConfig,
    allow_stopping: bool,
) -> bool {
    let effective_deadline = if allow_stopping {
        deadline
    } else {
        deadline.max(Instant::now() + config.io_timeout)
    };
    if Instant::now() >= effective_deadline || connection.circuit_open {
        crate::diag_log::log_throttled(
            "candidate_ui_update_dropped_circuit",
            Duration::from_secs(2),
            crate::diag_log::Level::Warn,
            "ipc",
            "candidate_ui_update_skipped",
            &format!(
                "circuit_open={} expired={}",
                connection.circuit_open,
                Instant::now() >= effective_deadline
            ),
        );
        return false;
    }
    if connection
        .retry_at
        .is_some_and(|retry_at| Instant::now() < retry_at)
    {
        crate::diag_log::log_throttled(
            "candidate_ui_update_dropped_backoff",
            Duration::from_secs(2),
            crate::diag_log::Level::Warn,
            "ipc",
            "candidate_ui_update_skipped",
            "reason=retry_backoff",
        );
        return false;
    }
    if connection.session.is_none() {
        if allow_stopping {
            return false;
        }
        match connect_and_handshake(
            queue,
            stats,
            shared_flags,
            connection,
            effective_deadline,
            config,
        ) {
            Ok(session) => {
                stats
                    .last_negotiated_protocol_minor
                    .store(u64::from(session.protocol_minor), Ordering::Release);
                stats.negotiated_minor_valid.store(true, Ordering::Release);
                connection.session = Some(session);
                connection.retry_at = None;
                sync_session_stats(stats, shared_flags, connection);
            }
            Err(error) => {
                register_failure(
                    connection,
                    stats,
                    error.error,
                    error.server_process_id,
                    config,
                );
                return false;
            }
        }
    }
    if !allow_stopping && queue.is_stopping() {
        return false;
    }
    let Some(session) = connection.session.as_mut() else {
        return false;
    };
    if !session_supports_hosted_candidate_ui(session) {
        connection.last_hosted_candidate_ui = false;
        stats.hosted_candidate_ui.store(false, Ordering::Release);
        crate::diag_log::log_throttled(
            "candidate_ui_no_cap",
            Duration::from_secs(5),
            crate::diag_log::Level::Warn,
            "ipc",
            "candidate_ui_update_skipped",
            &format!(
                "reason=no_hosted_cap minor={} caps=0x{:x}",
                session.protocol_minor, session.capabilities
            ),
        );
        return false;
    }
    let server_process_id = session.server_process_id;
    let request_id = session.next_request_id;
    session.next_request_id = session.next_request_id.saturating_add(1).max(1);
    let encoded = match payload.encode_for_minor(session.protocol_minor) {
        Ok(bytes) => bytes,
        Err(error) => {
            crate::diag_log::log_throttled(
                "candidate_ui_encode_failed",
                Duration::from_secs(2),
                crate::diag_log::Level::Warn,
                "ipc",
                "candidate_ui_update_encode_failed",
                &format!("minor={} error={error}", session.protocol_minor),
            );
            return false;
        }
    };
    let request = match Frame::new_with_minor(
        session.protocol_minor,
        MessageKind::CandidateUiUpdate,
        encoded,
        session.nonce,
        request_id,
        payload.context_id,
        payload.generation,
    ) {
        Ok(frame) => frame,
        Err(error) => {
            crate::diag_log::log_throttled(
                "candidate_ui_frame_failed",
                Duration::from_secs(2),
                crate::diag_log::Level::Warn,
                "ipc",
                "candidate_ui_update_frame_failed",
                &format!("minor={} error={error}", session.protocol_minor),
            );
            return false;
        }
    };
    let operation = (|| {
        let write_timeout = remaining(effective_deadline, config.io_timeout)?;
        session
            .client
            .write_frame(&request, write_timeout)
            .map_err(classify_transport)?;
        if !allow_stopping && queue.is_stopping() {
            return Err(OperationError::Transport);
        }
        let read_timeout = remaining(effective_deadline, config.io_timeout)?;
        let response = session
            .client
            .read_frame(read_timeout)
            .map_err(classify_transport)?;
        if response.header.kind != MessageKind::CandidateUiAck
            || response.header.protocol_minor != session.protocol_minor
            || response.header.session_nonce != session.nonce
            || response.header.request_id != request_id
            || response.header.context_id != payload.context_id
            || response.header.generation != payload.generation
        {
            return Err(OperationError::Protocol);
        }
        let _ack = CandidateUiAckPayload::decode(&response.payload)
            .map_err(|_| OperationError::Protocol)?;
        if Instant::now() > effective_deadline {
            return Err(OperationError::Deadline);
        }
        Ok(())
    })();
    match operation {
        Ok(()) => {
            connection.retry_index = 0;
            connection.retry_at = None;
            connection.consecutive_protocol_failures = 0;
            true
        }
        Err(error) => {
            if payload.phase != CandidateUiPhase::Hide {
                // If a visible hosted candidate update fails (even by deadline), drop cached
                // hosted availability so the TIP UI thread falls back instead of staying invisible.
                connection.last_hosted_candidate_ui = false;
            }
            register_failure(connection, stats, error, Some(server_process_id), config);
            false
        }
    }
}

struct CandidateUiWaitState {
    target: Option<(u64, u32)>,
    started: bool,
    stopping: bool,
}

struct CandidateUiWaitRuntime {
    join: Option<JoinHandle<()>>,
    stopped_rx: Option<mpsc::Receiver<()>>,
}

struct CandidateUiWaiter {
    shared: Arc<(Mutex<CandidateUiWaitState>, Condvar)>,
    runtime: Mutex<CandidateUiWaitRuntime>,
    notifier: Arc<dyn ResultNotifier>,
    observer: Arc<dyn LifecycleObserver>,
    results: Arc<ResultSlot>,
    stats: Arc<WorkerStats>,
    config: WorkerConfig,
}

struct CandidateUiWaitExitGuard {
    observer: Arc<dyn LifecycleObserver>,
    stopped_tx: mpsc::SyncSender<()>,
}

impl Drop for CandidateUiWaitExitGuard {
    fn drop(&mut self) {
        let _ = self.stopped_tx.try_send(());
        self.observer.worker_stopped();
    }
}

impl CandidateUiWaiter {
    fn new(
        notifier: Arc<dyn ResultNotifier>,
        observer: Arc<dyn LifecycleObserver>,
        results: Arc<ResultSlot>,
        stats: Arc<WorkerStats>,
        config: WorkerConfig,
    ) -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(CandidateUiWaitState {
                    target: None,
                    started: false,
                    stopping: false,
                }),
                Condvar::new(),
            )),
            runtime: Mutex::new(CandidateUiWaitRuntime {
                join: None,
                stopped_rx: None,
            }),
            notifier,
            observer,
            results,
            stats,
            config,
        }
    }

    fn set_target(&self, target: Option<(u64, u32)>) {
        let should_spawn = {
            let mut state = self
                .shared
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.stopping {
                return;
            }
            if state.target == target {
                return;
            }
            state.target = target;
            self.shared.1.notify_all();
            if target.is_some() && !state.started {
                state.started = true;
                true
            } else {
                false
            }
        };
        if !should_spawn {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let notifier = Arc::clone(&self.notifier);
        let observer = Arc::clone(&self.observer);
        let results = Arc::clone(&self.results);
        let stats = Arc::clone(&self.stats);
        let config = self.config.clone();
        let (stopped_tx, stopped_rx) = mpsc::sync_channel(1);
        observer.worker_started();
        let spawn = thread::Builder::new()
            .name("cnime-tip-cand-ui".into())
            .spawn(move || {
                let _exit = CandidateUiWaitExitGuard {
                    observer,
                    stopped_tx,
                };
                let outcome = catch_unwind(AssertUnwindSafe(|| {
                    candidate_ui_wait_loop(
                        &shared,
                        notifier.as_ref(),
                        &results,
                        &stats,
                        &config,
                    );
                }));
                if outcome.is_err() {
                    stats.panicked.store(true, Ordering::Release);
                }
            });
        match spawn {
            Ok(join) => {
                let mut runtime = self
                    .runtime
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                runtime.join = Some(join);
                runtime.stopped_rx = Some(stopped_rx);
            }
            Err(_) => {
                let mut state = self
                    .shared
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.started = false;
                self.observer.worker_stopped();
            }
        }
    }

    fn signal_stop(&self) {
        let mut state = self
            .shared
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.stopping = true;
        state.target = None;
        self.shared.1.notify_all();
    }

    fn join_until(&self, deadline: Instant) -> bool {
        let (join, stopped_rx) = {
            let mut runtime = self
                .runtime
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (runtime.join.take(), runtime.stopped_rx.take())
        };
        let Some(stopped_rx) = stopped_rx else {
            return true;
        };
        match stopped_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(join) = join {
                    let _ = join.join();
                }
                true
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                crate::counter::note_worker_detached();
                false
            }
        }
    }
}

fn candidate_ui_wait_loop(
    shared: &(Mutex<CandidateUiWaitState>, Condvar),
    notifier: &dyn ResultNotifier,
    results: &ResultSlot,
    stats: &WorkerStats,
    config: &WorkerConfig,
) {
    struct CandidateUiSession {
        client: PipeClient,
        nonce: u64,
        next_request_id: u64,
    }

    let mut session: Option<CandidateUiSession> = None;
    loop {
        let target = {
            let mut guard = shared
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !guard.stopping && guard.target.is_none() {
                drop(session.take());
                guard = shared
                    .1
                    .wait(guard)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            if guard.stopping {
                break;
            }
            guard.target
        };
        let Some((frontend_session_id, thread_id)) = target else {
            continue;
        };
        if session.is_none() {
            match connect_candidate_ui_session(config) {
                Ok(connected) => {
                    session = Some(CandidateUiSession {
                        client: connected.0,
                        nonce: connected.1,
                        next_request_id: 1,
                    });
                }
                Err(_) => {
                    let guard = shared
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if !guard.stopping && guard.target.is_some() {
                        let _ = shared
                            .1
                            .wait_timeout(guard, Duration::from_millis(50))
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    continue;
                }
            }
        }
        let Some(active_session) = session.as_mut() else {
            continue;
        };
        let request_id = active_session.next_request_id;
        active_session.next_request_id = active_session.next_request_id.saturating_add(1).max(1);
        let poll_ms = CANDIDATE_UI_ACTION_POLL_MS.min(250);
        let wait_payload = CandidateUiActionWaitPayload {
            frontend_session_id,
            thread_id,
            wait_timeout_ms: poll_ms,
        };
        let Ok(encoded) = wait_payload.encode() else {
            session = None;
            continue;
        };
        let Ok(frame) = Frame::new_with_minor(
            HOSTED_CANDIDATE_UI_PROTOCOL_MINOR,
            MessageKind::CandidateUiActionWait,
            encoded,
            active_session.nonce,
            request_id,
            0,
            0,
        ) else {
            session = None;
            continue;
        };
        let io_timeout = Duration::from_millis(u64::from(poll_ms) + 600);
        if active_session
            .client
            .write_frame(&frame, config.io_timeout)
            .is_err()
        {
            session = None;
            continue;
        }
        let Ok(reply) = active_session.client.read_frame_cancellable(io_timeout, || {
            shared
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .stopping
        }) else {
            session = None;
            continue;
        };
        if reply.header.kind != MessageKind::CandidateUiAction
            || reply.header.protocol_minor != HOSTED_CANDIDATE_UI_PROTOCOL_MINOR
            || reply.header.session_nonce != active_session.nonce
            || reply.header.request_id != request_id
        {
            session = None;
            continue;
        }
        let Ok(action) = CandidateUiActionPayload::decode(&reply.payload) else {
            session = None;
            continue;
        };
        if action.kind != CandidateUiActionKind::None {
            let now = Instant::now();
            let result = WorkerResult {
                token: 0,
                connection_epoch: 0,
                session_nonce: active_session.nonce,
                request_id,
                completed_at: now,
                deadline: now + Duration::from_secs(5),
                status: WorkerResultStatus::CandidateUiAction { action },
            };
            if results.push(result) {
                stats.dropped_results.fetch_add(1, Ordering::AcqRel);
            }
            notifier.notify();
        }
    }
    drop(session);
}

fn connect_candidate_ui_session(config: &WorkerConfig) -> Result<(PipeClient, u64), ()> {
    let client = config
        .endpoint_scope
        .as_deref()
        .map_or_else(
            || PipeClient::connect_candidate_ui_current_user(config.connect_timeout),
            |scope| PipeClient::connect_candidate_ui_scoped_current_user(scope, config.connect_timeout),
        )
        .map_err(|_| ())?;
    let endpoint = client.endpoint().clone();
    let server_process_id = client.server().process_id;
    let hello = Hello {
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        capabilities: CAPABILITY_HEALTH | CAPABILITY_HOSTED_CANDIDATE_UI,
        // SAFETY: Win32 GetCurrentProcessId has no pointer preconditions.
        process_id: unsafe { GetCurrentProcessId() },
        session_id: endpoint.session_id,
        build_id: TIP_BUILD_ID,
    };
    let hello_frame = Frame::new_with_minor(
        HOSTED_CANDIDATE_UI_PROTOCOL_MINOR,
        MessageKind::Hello,
        hello.encode().map_err(|_| ())?.to_vec(),
        0,
        0,
        0,
        0,
    )
    .map_err(|_| ())?;
    client
        .write_frame(&hello_frame, config.io_timeout)
        .map_err(|_| ())?;
    let ack_frame = client.read_frame(config.io_timeout).map_err(|_| ())?;
    if ack_frame.header.kind != MessageKind::HelloAck
        || ack_frame.header.protocol_minor != HOSTED_CANDIDATE_UI_PROTOCOL_MINOR
        || ack_frame.header.request_id != 0
        || ack_frame.header.context_id != 0
        || ack_frame.header.generation != 0
    {
        return Err(());
    }
    let ack = HelloAck::decode_for_minor(&ack_frame.payload, HOSTED_CANDIDATE_UI_PROTOCOL_MINOR)
        .map_err(|_| ())?;
    if ack.status != 0
        || ack.selected_minor != HOSTED_CANDIDATE_UI_PROTOCOL_MINOR
        || ack.session_nonce == 0
        || ack.session_nonce != ack_frame.header.session_nonce
        || ack.process_id != server_process_id
        || ack.session_id != endpoint.session_id
        || ack.capabilities & !hello.capabilities != 0
        || ack.capabilities & CAPABILITY_HOSTED_CANDIDATE_UI == 0
    {
        return Err(());
    }
    Ok((client, ack.session_nonce))
}

fn process_health(
    queue: &CommandQueue,
    stats: &WorkerStats,
    shared_flags: &SharedSessionFlags,
    connection: &mut ConnectionState,
    token: u64,
    deadline: Instant,
    config: &WorkerConfig,
) -> WorkerResult {
    if Instant::now() >= deadline {
        return failed_result(token, deadline, WorkerFailure::DeadlineExpired);
    }
    if connection.circuit_open {
        if connection
            .circuit_server_process_id
            .is_some_and(|process_id| !process_is_running(process_id))
        {
            connection.circuit_open = false;
            connection.circuit_server_process_id = None;
            connection.consecutive_protocol_failures = 0;
            connection.retry_index = 0;
            connection.retry_at = None;
        } else {
            return failed_result(token, deadline, WorkerFailure::CircuitOpen);
        }
    }
    if connection
        .retry_at
        .is_some_and(|retry_at| Instant::now() < retry_at)
    {
        return failed_result(token, deadline, WorkerFailure::Backoff);
    }

    if connection.session.is_none() {
        match connect_and_handshake(queue, stats, shared_flags, connection, deadline, config) {
            Ok(session) => {
                stats
                    .last_negotiated_protocol_minor
                    .store(u64::from(session.protocol_minor), Ordering::Release);
                stats.negotiated_minor_valid.store(true, Ordering::Release);
                connection.session = Some(session);
                connection.retry_at = None;
                stats.connected.store(true, Ordering::Release);
            }
            Err(error) => {
                register_failure(
                    connection,
                    stats,
                    error.error,
                    error.server_process_id,
                    config,
                );
                return failed_result(token, deadline, error.error.worker_failure());
            }
        }
    }

    if queue.is_stopping() {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    }
    let Some(session) = connection.session.as_mut() else {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    };
    if session.capabilities & CAPABILITY_HEALTH == 0 {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    }
    let server_process_id = session.server_process_id;
    let request_id = session.next_request_id;
    session.next_request_id = session.next_request_id.saturating_add(1).max(1);
    let health = Health {
        client_ticks: token,
    };
    let request = match Frame::new_with_minor(
        session.protocol_minor,
        MessageKind::Health,
        health.encode().to_vec(),
        session.nonce,
        request_id,
        0,
        0,
    ) {
        Ok(frame) => frame,
        Err(_) => {
            let error = OperationError::Protocol;
            register_failure(connection, stats, error, Some(server_process_id), config);
            return failed_result(token, deadline, error.worker_failure());
        }
    };
    let started = Instant::now();
    let operation = (|| {
        let write_timeout = remaining(deadline, config.io_timeout)?;
        session
            .client
            .write_frame(&request, write_timeout)
            .map_err(classify_transport)?;
        if queue.is_stopping() {
            return Err(OperationError::Transport);
        }
        let read_timeout = remaining(deadline, config.io_timeout)?;
        let response = session
            .client
            .read_frame(read_timeout)
            .map_err(classify_transport)?;
        if response.header.kind != MessageKind::HealthAck
            || response.header.protocol_minor != session.protocol_minor
            || response.header.session_nonce != session.nonce
            || response.header.request_id != request_id
            || response.header.context_id != 0
            || response.header.generation != 0
            || Health::decode(&response.payload).map_err(|_| OperationError::Protocol)? != health
        {
            return Err(OperationError::Protocol);
        }
        if Instant::now() > deadline {
            return Err(OperationError::Deadline);
        }
        Ok(())
    })();

    match operation {
        Ok(()) => {
            connection.retry_index = 0;
            connection.retry_at = None;
            connection.consecutive_protocol_failures = 0;
            WorkerResult {
                token,
                connection_epoch: session.epoch,
                session_nonce: session.nonce,
                request_id,
                completed_at: Instant::now(),
                deadline,
                status: WorkerResultStatus::HealthAck {
                    round_trip: started.elapsed(),
                },
            }
        }
        Err(error) => {
            register_failure(connection, stats, error, Some(server_process_id), config);
            failed_result(token, deadline, error.worker_failure())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn process_decode(
    queue: &CommandQueue,
    stats: &WorkerStats,
    shared_flags: &SharedSessionFlags,
    connection: &mut ConnectionState,
    token: u64,
    deadline: Instant,
    decode_request: &EngineDecodeRequest,
    config: &WorkerConfig,
) -> WorkerResult {
    if Instant::now() >= deadline {
        return failed_result(token, deadline, WorkerFailure::DeadlineExpired);
    }
    if connection.circuit_open {
        if connection
            .circuit_server_process_id
            .is_some_and(|process_id| !process_is_running(process_id))
        {
            connection.circuit_open = false;
            connection.circuit_server_process_id = None;
            connection.consecutive_protocol_failures = 0;
            connection.retry_index = 0;
            connection.retry_at = None;
        } else {
            return failed_result(token, deadline, WorkerFailure::CircuitOpen);
        }
    }
    if connection
        .retry_at
        .is_some_and(|retry_at| Instant::now() < retry_at)
    {
        return failed_result(token, deadline, WorkerFailure::Backoff);
    }
    if connection.session.is_none() {
        match connect_and_handshake(queue, stats, shared_flags, connection, deadline, config) {
            Ok(session) => {
                stats
                    .last_negotiated_protocol_minor
                    .store(u64::from(session.protocol_minor), Ordering::Release);
                stats.negotiated_minor_valid.store(true, Ordering::Release);
                connection.session = Some(session);
                connection.retry_at = None;
                stats.connected.store(true, Ordering::Release);
            }
            Err(error) => {
                register_failure(
                    connection,
                    stats,
                    error.error,
                    error.server_process_id,
                    config,
                );
                return failed_result(token, deadline, error.error.worker_failure());
            }
        }
    }
    if queue.is_stopping() {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    }
    let Some(session) = connection.session.as_mut() else {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    };
    let Some(advertised_generation) = session.engine_generation_id else {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    };
    if session.protocol_minor == 0
        || session.capabilities & CAPABILITY_DECODE == 0
        || advertised_generation == [0; 32]
    {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    }
    if decode_request.context_snapshot().source == ContextSnapshotSource::SensitiveBaseOnly
        && session.protocol_minor < SENSITIVE_BASE_DECODE_PROTOCOL_MINOR
    {
        // A pre-v7 host cannot distinguish an unavailable context from an explicitly sensitive
        // password/PIN scope and could therefore apply personalization. Preserve fail-closed
        // behavior during a rolling host/TIP transition instead of leaking an observation.
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    }
    let server_process_id = session.server_process_id;
    let context_snapshot_key = SentContextSnapshot::from_request(decode_request);
    let context_update = if session.protocol_minor >= CONTEXT_SESSION_PROTOCOL_MINOR
        && session.capabilities & CAPABILITY_CONTEXT_SESSION != 0
        && session.last_context_snapshot.as_ref() != Some(&context_snapshot_key)
    {
        let context_request_id = session.next_request_id;
        session.next_request_id = session.next_request_id.saturating_add(1).max(1);
        let payload = match decode_request.context_snapshot().encode() {
            Ok(payload) => payload,
            Err(_) => {
                register_failure(
                    connection,
                    stats,
                    OperationError::Protocol,
                    Some(server_process_id),
                    config,
                );
                return failed_result(token, deadline, WorkerFailure::Protocol);
            }
        };
        let frame = match Frame::new_with_minor(
            session.protocol_minor,
            MessageKind::ContextSnapshotUpdate,
            payload,
            session.nonce,
            context_request_id,
            decode_request.context_id().0,
            decode_request.composition_generation().0,
        ) {
            Ok(frame) => frame,
            Err(_) => {
                register_failure(
                    connection,
                    stats,
                    OperationError::Protocol,
                    Some(server_process_id),
                    config,
                );
                return failed_result(token, deadline, WorkerFailure::Protocol);
            }
        };
        session.last_context_snapshot = Some(context_snapshot_key);
        Some(frame)
    } else {
        None
    };
    let request_id = session.next_request_id;
    session.next_request_id = session.next_request_id.saturating_add(1).max(1);
    let mut decode_payload = decode_request.payload();
    if session.capabilities & ime_ipc_protocol::CAPABILITY_DOCUMENT_RIGHT_CONTEXT == 0 {
        // A host from before docs/139 refuses the field instead of ignoring it.
        decode_payload.document_right_context.clear();
    }
    let payload = match decode_payload.encode() {
        Ok(payload) => payload,
        Err(_) => {
            register_failure(
                connection,
                stats,
                OperationError::Protocol,
                Some(server_process_id),
                config,
            );
            return failed_result(token, deadline, WorkerFailure::Protocol);
        }
    };
    let request = match Frame::new_with_minor(
        session.protocol_minor,
        MessageKind::DecodeRequest,
        payload,
        session.nonce,
        request_id,
        decode_request.context_id().0,
        decode_request.composition_generation().0,
    ) {
        Ok(frame) => frame,
        Err(_) => {
            register_failure(
                connection,
                stats,
                OperationError::Protocol,
                Some(server_process_id),
                config,
            );
            return failed_result(token, deadline, WorkerFailure::Protocol);
        }
    };
    let started = Instant::now();
    let operation = (|| {
        if let Some(context_update) = context_update.as_ref() {
            let write_timeout = remaining(deadline, config.io_timeout)?;
            session
                .client
                .write_frame(context_update, write_timeout)
                .map_err(classify_transport)?;
        }
        let write_timeout = remaining(deadline, config.io_timeout)?;
        session
            .client
            .write_frame(&request, write_timeout)
            .map_err(classify_transport)?;
        if queue.is_stopping() {
            return Err(OperationError::Transport);
        }
        let response = if decode_request.awaits_current_completion() {
            session.client.read_frame_cancellable(
                remaining(deadline, INTERACTIVE_COMPLETION_LIFETIME)?,
                || queue.is_stopping(),
            )
        } else {
            session
                .client
                .read_frame(remaining(deadline, config.io_timeout)?)
        }
        .map_err(classify_transport)?;
        if response.header.kind != MessageKind::DecodeResponse
            || response.header.protocol_minor != session.protocol_minor
            || response.header.session_nonce != session.nonce
            || response.header.request_id != request_id
            || response.header.context_id != decode_request.context_id().0
            || response.header.generation != decode_request.composition_generation().0
        {
            return Err(OperationError::Protocol);
        }
        let payload =
            DecodeResponsePayload::decode_for_minor(&response.payload, session.protocol_minor)
                .map_err(|_| OperationError::Protocol)?;
        let expected_generation_matches = decode_request
            .expected_engine_generation_id()
            .is_none_or(|expected| expected == advertised_generation);
        let valid_status_generation = match payload.status {
            DecodeStatus::GenerationUnavailable => decode_request
                .expected_engine_generation_id()
                .is_some_and(|expected| expected != advertised_generation),
            DecodeStatus::Ready | DecodeStatus::NoCandidates => expected_generation_matches,
        };
        if payload.context_epoch != decode_request.context_epoch().0
            || payload.engine_generation_id != advertised_generation
            || !valid_status_generation
            || usize::from(payload.consumed_input_bytes) > decode_request.raw_pinyin().len()
            || usize::from(payload.correction_end) > decode_request.raw_pinyin().len()
            || payload.candidates.len() > usize::from(decode_request.max_candidates())
        {
            return Err(OperationError::Protocol);
        }
        // A structurally valid response that missed the component budget is a performance miss,
        // not a protocol violation. Treating it as Protocol used to advance the circuit breaker;
        // the next, usually exact, keystroke was then rejected during backoff even when it decoded
        // in a few milliseconds.
        if !decode_request.awaits_current_completion()
            && payload.elapsed_us > u64::from(decode_request.deadline_ms()) * 1_000
        {
            return Err(OperationError::Deadline);
        }
        if Instant::now() > deadline {
            return Err(OperationError::Deadline);
        }
        Ok(payload)
    })();
    match operation {
        Ok(response) => {
            connection.retry_index = 0;
            connection.retry_at = None;
            connection.consecutive_protocol_failures = 0;
            WorkerResult {
                token,
                connection_epoch: session.epoch,
                session_nonce: session.nonce,
                request_id,
                completed_at: Instant::now(),
                deadline,
                status: WorkerResultStatus::Decoded {
                    response,
                    round_trip: started.elapsed(),
                },
            }
        }
        Err(error) => {
            register_failure(connection, stats, error, Some(server_process_id), config);
            failed_result(token, deadline, error.worker_failure())
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn process_next_word(
    queue: &CommandQueue,
    stats: &WorkerStats,
    shared_flags: &SharedSessionFlags,
    connection: &mut ConnectionState,
    token: u64,
    deadline: Instant,
    context_id: ContextId,
    generation: Generation,
    request: &NextWordRequestPayload,
    config: &WorkerConfig,
) -> WorkerResult {
    if Instant::now() >= deadline {
        return failed_result(token, deadline, WorkerFailure::DeadlineExpired);
    }
    if connection.circuit_open {
        if connection
            .circuit_server_process_id
            .is_some_and(|process_id| !process_is_running(process_id))
        {
            connection.circuit_open = false;
            connection.circuit_server_process_id = None;
            connection.consecutive_protocol_failures = 0;
            connection.retry_index = 0;
            connection.retry_at = None;
        } else {
            return failed_result(token, deadline, WorkerFailure::CircuitOpen);
        }
    }
    if connection
        .retry_at
        .is_some_and(|retry_at| Instant::now() < retry_at)
    {
        return failed_result(token, deadline, WorkerFailure::Backoff);
    }
    if connection.session.is_none() {
        match connect_and_handshake(queue, stats, shared_flags, connection, deadline, config) {
            Ok(session) => {
                stats
                    .last_negotiated_protocol_minor
                    .store(u64::from(session.protocol_minor), Ordering::Release);
                stats.negotiated_minor_valid.store(true, Ordering::Release);
                connection.session = Some(session);
                connection.retry_at = None;
                stats.connected.store(true, Ordering::Release);
            }
            Err(error) => {
                register_failure(
                    connection,
                    stats,
                    error.error,
                    error.server_process_id,
                    config,
                );
                return failed_result(token, deadline, error.error.worker_failure());
            }
        }
    }
    if queue.is_stopping() {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    }
    let Some(session) = connection.session.as_mut() else {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    };
    if session.protocol_minor < NEXT_WORD_PROTOCOL_MINOR
        || session.capabilities & CAPABILITY_NEXT_WORD == 0
    {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    }
    let started = Instant::now();
    let request_id = session.next_request_id;
    session.next_request_id = session.next_request_id.saturating_add(1);
    let server_process_id = session.server_process_id;

    let operation = (|| -> Result<NextWordResponsePayload, OperationError> {
        let payload = request.encode().map_err(|_| OperationError::Protocol)?;
        let frame = Frame::new_with_minor(
            session.protocol_minor,
            MessageKind::NextWordRequest,
            payload,
            session.nonce,
            request_id,
            context_id.0,
            generation.0,
        )
        .map_err(|_| OperationError::Protocol)?;
        let write_timeout = remaining(deadline, config.io_timeout)?;
        session
            .client
            .write_frame(&frame, write_timeout)
            .map_err(classify_transport)?;
        let read_timeout = remaining(deadline, config.io_timeout)?;
        let response = session
            .client
            .read_frame(read_timeout)
            .map_err(classify_transport)?;
        if response.header.protocol_minor != session.protocol_minor
            || response.header.kind != MessageKind::NextWordResponse
            || response.header.session_nonce != session.nonce
            || response.header.request_id != request_id
            || response.header.context_id != context_id.0
            || response.header.generation != generation.0
        {
            return Err(OperationError::Protocol);
        }
        let decoded =
            NextWordResponsePayload::decode_for_minor(&response.payload, session.protocol_minor)
                .map_err(|_| OperationError::Protocol)?;
        if decoded.context_epoch != request.context_epoch
            || decoded.pool_revision != request.pool_revision
        {
            return Err(OperationError::Protocol);
        }
        if Instant::now() > deadline {
            return Err(OperationError::Deadline);
        }
        Ok(decoded)
    })();

    match operation {
        Ok(response) => {
            connection.retry_index = 0;
            connection.retry_at = None;
            connection.consecutive_protocol_failures = 0;
            WorkerResult {
                token,
                connection_epoch: session.epoch,
                session_nonce: session.nonce,
                request_id,
                completed_at: Instant::now(),
                deadline,
                status: WorkerResultStatus::NextWord {
                    response,
                    round_trip: started.elapsed(),
                },
            }
        }
        Err(error) => {
            register_failure(connection, stats, error, Some(server_process_id), config);
            failed_result(token, deadline, error.worker_failure())
        }
    }
}

fn process_context_preview(
    queue: &CommandQueue,
    shared: &SharedConnectionState,
    token: u64,
    deadline: Instant,
    request: &EngineDecodeRequest,
    ticket: u64,
    engine_generation: [u8; 32],
) -> Option<WorkerResult> {
    let unavailable = || {
        ContextRankResponsePayload::unavailable(
            ticket,
            request.context_epoch().0,
            engine_generation,
        )
    };
    let mut final_response = unavailable();
    let mut last_identity = (0, 0, 0);
    for attempt in 0..12 {
        if queue.is_stopping() || Instant::now() >= deadline {
            break;
        }
        let operation = {
            let mut connection = shared.lock_state();
            let Some(session) = connection.session.as_mut() else {
                break;
            };
            if session.capabilities & CAPABILITY_CONTEXT_RANK == 0
                || session.engine_generation_id != Some(engine_generation)
            {
                break;
            }
            let request_id = session.next_request_id;
            session.next_request_id = session.next_request_id.saturating_add(1);
            last_identity = (session.epoch, session.nonce, request_id);
            let operation = (|| -> Result<ContextRankResponsePayload, OperationError> {
                let payload = ContextRankRequestPayload {
                    ticket,
                    context_epoch: request.context_epoch().0,
                }
                .encode()
                .map_err(|_| OperationError::Protocol)?;
                let frame = Frame::new_with_minor(
                    session.protocol_minor,
                    MessageKind::ContextRankRequest,
                    payload,
                    session.nonce,
                    request_id,
                    request.context_id().0,
                    request.composition_generation().0,
                )
                .map_err(|_| OperationError::Protocol)?;
                // This optional read has a shorter budget than the 45 ms main decode path.
                let poll_deadline = deadline.min(Instant::now() + Duration::from_millis(8));
                session
                    .client
                    .write_frame(&frame, remaining(poll_deadline, Duration::from_millis(8))?)
                    .map_err(classify_transport)?;
                let response = session
                    .client
                    .read_frame(remaining(poll_deadline, Duration::from_millis(8))?)
                    .map_err(classify_transport)?;
                if response.header.kind != MessageKind::ContextRankResponse
                    || response.header.protocol_minor != session.protocol_minor
                    || response.header.session_nonce != session.nonce
                    || response.header.request_id != request_id
                    || response.header.context_id != request.context_id().0
                    || response.header.generation != request.composition_generation().0
                {
                    return Err(OperationError::Protocol);
                }
                let preview = ContextRankResponsePayload::decode(&response.payload)
                    .map_err(|_| OperationError::Protocol)?;
                if preview.result.context_rank_ticket != ticket
                    || preview.result.context_epoch != request.context_epoch().0
                    || preview.result.engine_generation_id != engine_generation
                {
                    return Err(OperationError::Protocol);
                }
                Ok(preview)
            })();
            // A failed optional poll must not leave unread bytes in the shared data pipe.
            // Main input may reconnect normally, without opening its failure backoff/circuit.
            if let Err(error) = &operation {
                connection.session = None;
                if *error != OperationError::Deadline {
                    connection.last_hosted_candidate_ui = false;
                }
                shared.flags.sync_from(&connection);
            }
            operation
        };
        match operation {
            Ok(response) if response.status != ContextRankStatus::Pending => {
                final_response = response;
                break;
            }
            Ok(_) => {
                if attempt == 11 {
                    break;
                }
                if !queue.wait_preview_retry() {
                    if !queue.is_stopping() && Instant::now() < deadline {
                        let _ = queue.push(WorkerCommand::ContextPreview {
                            token,
                            deadline,
                            request: request.clone(),
                            ticket,
                            engine_generation,
                        });
                    }
                    return None;
                }
            }
            Err(_) => break,
        }
    }
    Some(WorkerResult {
        token,
        connection_epoch: last_identity.0,
        session_nonce: last_identity.1,
        request_id: last_identity.2,
        completed_at: Instant::now(),
        deadline,
        status: WorkerResultStatus::ContextPreview {
            response: final_response,
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn process_rank(
    queue: &CommandQueue,
    stats: &WorkerStats,
    shared_flags: &SharedSessionFlags,
    connection: &mut ConnectionState,
    token: u64,
    deadline: Instant,
    rank_request: &RankRequest,
    config: &WorkerConfig,
) -> WorkerResult {
    if Instant::now() >= deadline {
        return failed_result(token, deadline, WorkerFailure::DeadlineExpired);
    }
    if connection.circuit_open {
        if connection
            .circuit_server_process_id
            .is_some_and(|process_id| !process_is_running(process_id))
        {
            connection.circuit_open = false;
            connection.circuit_server_process_id = None;
            connection.consecutive_protocol_failures = 0;
            connection.retry_index = 0;
            connection.retry_at = None;
        } else {
            return failed_result(token, deadline, WorkerFailure::CircuitOpen);
        }
    }
    if connection
        .retry_at
        .is_some_and(|retry_at| Instant::now() < retry_at)
    {
        return failed_result(token, deadline, WorkerFailure::Backoff);
    }
    if connection.session.is_none() {
        match connect_and_handshake(queue, stats, shared_flags, connection, deadline, config) {
            Ok(session) => {
                stats
                    .last_negotiated_protocol_minor
                    .store(u64::from(session.protocol_minor), Ordering::Release);
                stats.negotiated_minor_valid.store(true, Ordering::Release);
                connection.session = Some(session);
                connection.retry_at = None;
                stats.connected.store(true, Ordering::Release);
            }
            Err(error) => {
                register_failure(
                    connection,
                    stats,
                    error.error,
                    error.server_process_id,
                    config,
                );
                return failed_result(token, deadline, error.error.worker_failure());
            }
        }
    }
    if queue.is_stopping() {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    }
    let Some(session) = connection.session.as_mut() else {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    };
    if session.capabilities & CAPABILITY_RANK == 0 {
        return failed_result(token, deadline, WorkerFailure::ServiceUnavailable);
    }
    let server_process_id = session.server_process_id;
    let request_id = session.next_request_id;
    session.next_request_id = session.next_request_id.saturating_add(1).max(1);
    let identity = rank_request.identity();
    let payload = RankRequestPayload {
        context_epoch: identity.pool.context_epoch.0,
        pool_revision: identity.pool.pool_revision,
        deadline_ms: rank_request.deadline_ms(),
        syllable_count: match u8::try_from(rank_request.syllable_count()) {
            Ok(value) => value,
            Err(_) => {
                register_failure(
                    connection,
                    stats,
                    OperationError::Protocol,
                    Some(server_process_id),
                    config,
                );
                return failed_result(token, deadline, WorkerFailure::Protocol);
            }
        },
        normalized_pinyin: rank_request.normalized_pinyin().to_owned(),
        left_context: rank_request.left_context().to_owned(),
        candidates: match rank_request
            .candidates()
            .iter()
            .map(|candidate| {
                Ok(RankCandidatePayload {
                    stable_id: candidate.stable_id().0,
                    text: candidate.text().to_owned(),
                    base_score: candidate.base_score(),
                    base_rank: candidate.base_rank(),
                    consumed_input_bytes: u16::try_from(candidate.consumed_input_bytes())
                        .map_err(|_| ())?,
                })
            })
            .collect::<Result<Vec<_>, ()>>()
        {
            Ok(candidates) => candidates,
            Err(()) => {
                register_failure(
                    connection,
                    stats,
                    OperationError::Protocol,
                    Some(server_process_id),
                    config,
                );
                return failed_result(token, deadline, WorkerFailure::Protocol);
            }
        },
    };
    let payload = match payload.encode() {
        Ok(payload) => payload,
        Err(_) => {
            register_failure(
                connection,
                stats,
                OperationError::Protocol,
                Some(server_process_id),
                config,
            );
            return failed_result(token, deadline, WorkerFailure::Protocol);
        }
    };
    let request = match Frame::new_with_minor(
        session.protocol_minor,
        MessageKind::RankRequest,
        payload,
        session.nonce,
        request_id,
        identity.pool.context_id.0,
        identity.pool.generation.0,
    ) {
        Ok(frame) => frame,
        Err(_) => {
            register_failure(
                connection,
                stats,
                OperationError::Protocol,
                Some(server_process_id),
                config,
            );
            return failed_result(token, deadline, WorkerFailure::Protocol);
        }
    };
    let started = Instant::now();
    let operation = (|| {
        let write_timeout = remaining(deadline, config.io_timeout)?;
        session
            .client
            .write_frame(&request, write_timeout)
            .map_err(classify_transport)?;
        if queue.is_stopping() {
            return Err(OperationError::Transport);
        }
        let read_timeout = remaining(deadline, config.io_timeout)?;
        let response = session
            .client
            .read_frame(read_timeout)
            .map_err(classify_transport)?;
        if response.header.kind != MessageKind::RankResponse
            || response.header.protocol_minor != session.protocol_minor
            || response.header.session_nonce != session.nonce
            || response.header.request_id != request_id
            || response.header.context_id != identity.pool.context_id.0
            || response.header.generation != identity.pool.generation.0
        {
            return Err(OperationError::Protocol);
        }
        let payload =
            RankResponsePayload::decode(&response.payload).map_err(|_| OperationError::Protocol)?;
        if payload.context_epoch != identity.pool.context_epoch.0
            || payload.pool_revision != identity.pool.pool_revision
        {
            return Err(OperationError::Protocol);
        }
        let scores = payload
            .scores
            .into_iter()
            .map(|score| CandidateScore {
                stable_id: CandidateId(score.stable_id),
                score: score.score,
            })
            .collect();
        let response = RankResponse::new(
            identity,
            payload.model_id,
            payload.model_version,
            scores,
            payload.inference_us,
        )
        .map_err(|_| OperationError::Protocol)?;
        if Instant::now() > deadline {
            return Err(OperationError::Deadline);
        }
        Ok(response)
    })();
    match operation {
        Ok(response) => {
            connection.retry_index = 0;
            connection.retry_at = None;
            connection.consecutive_protocol_failures = 0;
            WorkerResult {
                token,
                connection_epoch: session.epoch,
                session_nonce: session.nonce,
                request_id,
                completed_at: Instant::now(),
                deadline,
                status: WorkerResultStatus::Ranked {
                    response,
                    engine_generation_id: session.engine_generation_id,
                    round_trip: started.elapsed(),
                },
            }
        }
        Err(error) => {
            register_failure(connection, stats, error, Some(server_process_id), config);
            failed_result(token, deadline, error.worker_failure())
        }
    }
}

fn connect_and_handshake(
    queue: &CommandQueue,
    stats: &WorkerStats,
    shared_flags: &SharedSessionFlags,
    connection: &mut ConnectionState,
    deadline: Instant,
    config: &WorkerConfig,
) -> Result<ConnectedSession, ConnectFailure> {
    let mut last_failure = None;
    for protocol_minor in (MIN_COMPATIBLE_PROTOCOL_MINOR..=PROTOCOL_MINOR).rev() {
        match connect_and_handshake_at_minor(queue, connection, deadline, config, protocol_minor) {
            Ok(session) => {
                let hosted = session_supports_hosted_candidate_ui(&session);
                connection.last_hosted_candidate_ui = hosted;
                stats.hosted_candidate_ui.store(hosted, Ordering::Release);
                shared_flags.mark_connected(hosted);
                crate::diag_log::log_info(
                    "ipc",
                    "connected",
                    &format!(
                        "minor={} caps=0x{:x} hosted_ui={} server_pid={}",
                        session.protocol_minor,
                        session.capabilities,
                        hosted,
                        session.server_process_id
                    ),
                );
                return Ok(session);
            }
            Err(failure) => {
                let connected_to_server = failure.server_process_id.is_some();
                last_failure = Some(failure);
                if !connected_to_server || queue.is_stopping() || Instant::now() >= deadline {
                    break;
                }
                if protocol_minor > MIN_COMPATIBLE_PROTOCOL_MINOR {
                    stats.minor_fallbacks.fetch_add(1, Ordering::AcqRel);
                }
            }
        }
    }
    Err(last_failure.unwrap_or_else(|| ConnectFailure::new(OperationError::Transport)))
}

fn connect_and_handshake_at_minor(
    queue: &CommandQueue,
    connection: &mut ConnectionState,
    deadline: Instant,
    config: &WorkerConfig,
    protocol_minor: u16,
) -> Result<ConnectedSession, ConnectFailure> {
    let connect_timeout =
        remaining(deadline, config.connect_timeout).map_err(ConnectFailure::new)?;
    let client = config
        .endpoint_scope
        .as_deref()
        .map_or_else(
            || PipeClient::connect_current_user(connect_timeout),
            |scope| PipeClient::connect_scoped_current_user(scope, connect_timeout),
        )
        .map_err(classify_transport)
        .map_err(ConnectFailure::new)?;
    let server_process_id = client.server().process_id;
    if queue.is_stopping() {
        return Err(ConnectFailure::for_server(
            OperationError::Transport,
            server_process_id,
        ));
    }
    let endpoint = client.endpoint().clone();
    let hello = make_hello(&endpoint);
    let hello_frame = Frame::new_with_minor(
        protocol_minor,
        MessageKind::Hello,
        hello
            .encode()
            .map_err(|_| ConnectFailure::for_server(OperationError::Protocol, server_process_id))?
            .to_vec(),
        0,
        0,
        0,
        0,
    )
    .map_err(|_| ConnectFailure::for_server(OperationError::Protocol, server_process_id))?;
    let write_timeout = remaining(deadline, config.io_timeout)
        .map_err(|error| ConnectFailure::for_server(error, server_process_id))?;
    client
        .write_frame(&hello_frame, write_timeout)
        .map_err(classify_transport)
        .map_err(|error| ConnectFailure::for_server(error, server_process_id))?;
    if queue.is_stopping() {
        return Err(ConnectFailure::for_server(
            OperationError::Transport,
            server_process_id,
        ));
    }
    let read_timeout = remaining(deadline, config.io_timeout)
        .map_err(|error| ConnectFailure::for_server(error, server_process_id))?;
    let ack_frame = client
        .read_frame(read_timeout)
        .map_err(classify_transport)
        .map_err(|error| ConnectFailure::for_server(error, server_process_id))?;
    if ack_frame.header.kind != MessageKind::HelloAck
        || ack_frame.header.protocol_minor != protocol_minor
        || ack_frame.header.request_id != 0
        || ack_frame.header.context_id != 0
        || ack_frame.header.generation != 0
    {
        return Err(ConnectFailure::for_server(
            OperationError::Protocol,
            server_process_id,
        ));
    }
    let ack = HelloAck::decode_for_minor(&ack_frame.payload, protocol_minor)
        .map_err(|_| ConnectFailure::for_server(OperationError::Protocol, server_process_id))?;
    if ack.status != 0
        || ack.selected_minor != protocol_minor
        || ack.max_frame_bytes < (ime_ipc_protocol::HEADER_BYTES + Hello::PAYLOAD_BYTES) as u32
        || ack.max_frame_bytes > MAX_FRAME_BYTES as u32
        || ack.session_nonce == 0
        || ack.session_nonce != ack_frame.header.session_nonce
        || ack.process_id != server_process_id
        || ack.session_id != endpoint.session_id
        || ack.capabilities & !hello.capabilities != 0
        || ack.capabilities & CAPABILITY_HEALTH == 0
    {
        return Err(ConnectFailure::for_server(
            OperationError::Protocol,
            server_process_id,
        ));
    }
    let epoch = connection.next_epoch;
    connection.next_epoch = connection.next_epoch.saturating_add(1).max(1);
    Ok(ConnectedSession {
        client,
        server_process_id,
        protocol_minor,
        engine_generation_id: ack.engine_generation_id,
        nonce: ack.session_nonce,
        capabilities: ack.capabilities,
        next_request_id: 1,
        epoch,
        last_context_snapshot: None,
    })
}

fn make_hello(endpoint: &EndpointIdentity) -> Hello {
    Hello {
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        capabilities: CAPABILITY_HEALTH
            | CAPABILITY_RANK
            | CAPABILITY_DECODE
            | CAPABILITY_CONTEXT_SESSION
            | CAPABILITY_CONTEXT_RANK
            | CAPABILITY_CANDIDATE_FEEDBACK
            | CAPABILITY_NEXT_WORD
            | ime_ipc_protocol::CAPABILITY_DOCUMENT_RIGHT_CONTEXT
            | CAPABILITY_HOSTED_CANDIDATE_UI
            | CAPABILITY_CANDIDATE_SUBTITLE,
        // SAFETY: this Win32 function has no pointer preconditions.
        process_id: unsafe { GetCurrentProcessId() },
        session_id: endpoint.session_id,
        build_id: TIP_BUILD_ID,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OperationError {
    Deadline,
    Protocol,
    Transport,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ConnectFailure {
    error: OperationError,
    server_process_id: Option<u32>,
}

impl ConnectFailure {
    const fn new(error: OperationError) -> Self {
        Self {
            error,
            server_process_id: None,
        }
    }

    const fn for_server(error: OperationError, server_process_id: u32) -> Self {
        Self {
            error,
            server_process_id: Some(server_process_id),
        }
    }
}

impl OperationError {
    const fn worker_failure(self) -> WorkerFailure {
        match self {
            Self::Deadline => WorkerFailure::DeadlineExpired,
            Self::Protocol => WorkerFailure::Protocol,
            Self::Transport => WorkerFailure::ServiceUnavailable,
        }
    }
}

fn classify_transport(error: TransportError) -> OperationError {
    match error {
        TransportError::Protocol(_)
        | TransportError::ClientSessionMismatch { .. }
        | TransportError::ClientUserMismatch
        | TransportError::ServerSessionMismatch { .. }
        | TransportError::ServerUserMismatch => OperationError::Protocol,
        TransportError::Timeout => OperationError::Deadline,
        _ => OperationError::Transport,
    }
}

fn remaining(deadline: Instant, maximum: Duration) -> Result<Duration, OperationError> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or(OperationError::Deadline)?;
    if remaining.is_zero() {
        Err(OperationError::Deadline)
    } else {
        Ok(remaining.min(maximum))
    }
}

fn register_failure(
    connection: &mut ConnectionState,
    stats: &WorkerStats,
    error: OperationError,
    server_process_id: Option<u32>,
    config: &WorkerConfig,
) {
    let had_live_session = connection.session.take().is_some();
    if error != OperationError::Deadline || !had_live_session {
        connection.last_hosted_candidate_ui = false;
    }
    stats.connected.store(false, Ordering::Release);
    crate::diag_log::log_throttled(
        "ipc_register_failure",
        Duration::from_secs(2),
        crate::diag_log::Level::Warn,
        "ipc",
        "connection_failed",
        &format!(
            "error={error:?} server_pid={server_process_id:?} retry_idx={}",
            connection.retry_index
        ),
    );
    if error == OperationError::Deadline {
        // The timed-out pipe is discarded because a late frame may still arrive on it, but a
        // deadline miss does not indicate that the host is unhealthy. Reconnect immediately for
        // the next generation instead of hiding a fast exact result behind exponential backoff.
        connection.retry_index = 0;
        connection.retry_at = None;
        stats
            .hosted_candidate_ui
            .store(connection.hosted_ui_available(), Ordering::Release);
        return;
    }
    stats
        .hosted_candidate_ui
        .store(false, Ordering::Release);
    if error == OperationError::Protocol {
        connection.consecutive_protocol_failures =
            connection.consecutive_protocol_failures.saturating_add(1);
        stats.protocol_failures.fetch_add(1, Ordering::AcqRel);
        if connection.consecutive_protocol_failures >= config.protocol_failure_limit {
            connection.circuit_open = true;
            connection.circuit_server_process_id = server_process_id;
            connection.retry_at = None;
            return;
        }
    }
    let index = connection.retry_index.min(config.retry_backoff.len() - 1);
    connection.retry_at = Some(Instant::now() + config.retry_backoff[index]);
    connection.retry_index = (index + 1).min(config.retry_backoff.len() - 1);
}

fn process_is_running(process_id: u32) -> bool {
    // SAFETY: this opens a non-mutating synchronization handle to a PID obtained from the pipe
    // kernel API. Access denial cannot prove exit, so it conservatively keeps the circuit open.
    let handle = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process_id) } {
        Ok(handle) => handle,
        Err(error) if error.code() == HRESULT::from_win32(ERROR_INVALID_PARAMETER.0) => {
            return false;
        }
        Err(_) => return true,
    };
    // SAFETY: the handle is live and a zero timeout is a non-blocking liveness query.
    let wait = unsafe { WaitForSingleObject(handle, 0) };
    // SAFETY: this function owns the synchronization handle.
    let _ = unsafe { CloseHandle(handle) };
    wait == WAIT_TIMEOUT
}

fn failed_result(token: u64, deadline: Instant, failure: WorkerFailure) -> WorkerResult {
    WorkerResult {
        token,
        connection_epoch: 0,
        session_nonce: 0,
        request_id: 0,
        completed_at: Instant::now(),
        deadline,
        status: WorkerResultStatus::Failed(failure),
    }
}

#[cfg(test)]
#[path = "ipc_worker_reliability_tests.rs"]
pub(crate) mod reliability_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use ime_model_api::{PoolIdentity, RankCandidate, WholeCandidatePool};
    use ime_types::{ContextEpoch, ContextId, Generation};

    #[derive(Default)]
    struct CountingObserver {
        workers: AtomicUsize,
        requests: AtomicUsize,
    }

    impl LifecycleObserver for CountingObserver {
        fn worker_started(&self) {
            self.workers.fetch_add(1, Ordering::AcqRel);
        }

        fn worker_stopped(&self) {
            self.workers.fetch_sub(1, Ordering::AcqRel);
        }

        fn request_started(&self) {
            self.requests.fetch_add(1, Ordering::AcqRel);
        }

        fn request_stopped(&self) {
            self.requests.fetch_sub(1, Ordering::AcqRel);
        }
    }

    fn fast_config() -> WorkerConfig {
        WorkerConfig {
            endpoint_scope: None,
            connect_timeout: Duration::from_millis(2),
            io_timeout: Duration::from_millis(2),
            health_deadline: Duration::from_millis(5),
            stop_budget: STOP_BUDGET,
            retry_backoff: [Duration::ZERO; 4],
            protocol_failure_limit: 3,
        }
    }

    fn rank_request(request_id: u64, generation: u64) -> RankRequest {
        let pool = WholeCandidatePool::new(
            PoolIdentity {
                context_id: ContextId(1),
                context_epoch: ContextEpoch(2),
                generation: Generation(generation),
                pool_revision: generation,
            },
            "xian jin",
            7,
            2,
            vec![
                RankCandidate::new(CandidateId(1), "现金", 3.0, 0, 7).unwrap(),
                RankCandidate::new(CandidateId(2), "先进", 2.0, 1, 7).unwrap(),
            ],
        )
        .unwrap();
        RankRequest::from_pool(
            request_id,
            &pool,
            "这个系统使用",
            ime_model_api::MAX_RANK_DEADLINE_MS,
        )
        .unwrap()
    }

    fn decode_request(raw_pinyin: &str, generation: u64) -> EngineDecodeRequest {
        EngineDecodeRequest::product_default(
            ContextId(1),
            ContextEpoch(2),
            Generation(generation),
            raw_pinyin,
            "这个系统使用",
            "",
            None,
        )
        .unwrap()
    }

    #[test]
    fn foreground_decode_is_bounded_to_one_sixty_hertz_frame() {
        let request = EngineDecodeRequest::product_foreground(
            ContextId(1),
            ContextEpoch(2),
            Generation(3),
            "nihao",
            "",
            "",
            None,
        )
        .expect("valid foreground request");
        assert_eq!(request.deadline_ms(), FOREGROUND_DECODE_DEADLINE_MS);
        assert_eq!(request.max_candidates(), MAX_DECODE_CANDIDATES as u8);
    }

    #[test]
    fn decode_request_carries_document_context_separately_from_legacy_context() {
        let document_context = "段落".repeat(200);
        let request = EngineDecodeRequest::product_foreground(
            ContextId(1),
            ContextEpoch(2),
            Generation(3),
            "houxuan",
            "旧接口前文",
            "",
            None,
        )
        .expect("legacy request is valid")
        .with_document_context(document_context.clone())
        .expect("bounded document context is valid");

        assert_eq!(request.left_context(), "旧接口前文");
        assert_eq!(request.context_snapshot().text, document_context);
        assert_eq!(
            request.context_snapshot().source,
            ContextSnapshotSource::DocumentSnapshot
        );

        let unavailable = request.without_document_context();
        assert_eq!(
            unavailable.context_snapshot().source,
            ContextSnapshotSource::Unavailable
        );
        assert!(unavailable.context_snapshot().text.is_empty());

        let sensitive = EngineDecodeRequest::product_default(
            ContextId(7),
            ContextEpoch(8),
            Generation(9),
            "nihao",
            "绝不能传给宿主",
            "",
            None,
        )
        .expect("sensitive request is valid")
        .with_document_context("整段敏感前文")
        .expect("document context is valid")
        .sensitive_base_only();
        assert_eq!(
            sensitive.context_snapshot().source,
            ContextSnapshotSource::SensitiveBaseOnly
        );
        assert!(sensitive.context_snapshot().text.is_empty());
        assert!(sensitive.left_context().is_empty());
    }

    #[test]
    fn decode_request_carries_a_short_run_of_the_text_right_of_the_caret() {
        let request = || {
            EngineDecodeRequest::product_foreground(
                ContextId(1),
                ContextEpoch(2),
                Generation(3),
                "jiekou",
                "我整个",
                "",
                None,
            )
            .expect("request is valid")
        };
        assert!(request().document_right_context().is_empty());
        assert!(request().payload().document_right_context.is_empty());

        let adjacent = request().with_document_right_context("文档还没写完，明天再说");
        assert_eq!(adjacent.document_right_context(), "文档还没写完，明");
        assert_eq!(
            adjacent.payload().document_right_context,
            "文档还没写完，明"
        );
        adjacent.payload().encode().expect("the cut text encodes");

        // The line ends at the caret: nothing right of it belongs to this sentence.
        assert!(
            request()
                .with_document_right_context("\r\n下一段")
                .document_right_context()
                .is_empty()
        );
        assert_eq!(
            request()
                .with_document_right_context("文档\n下一段")
                .document_right_context(),
            "文档"
        );
        // Eight four-byte characters are the most the field carries.
        assert_eq!(
            request()
                .with_document_right_context(&"𠀀".repeat(12))
                .document_right_context(),
            "𠀀".repeat(8)
        );

        let sensitive = request()
            .with_document_right_context("绝不能传")
            .sensitive_base_only();
        assert!(sensitive.document_right_context().is_empty());
        assert!(sensitive.payload().document_right_context.is_empty());
    }

    #[test]
    fn foreground_decode_is_bounded_without_a_notification_window_or_host() {
        let mut config = fast_config();
        config.endpoint_scope = Some(format!(
            "cnime-direct-missing-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let mut worker =
            TipIpcWorker::start_with_config(Arc::new(NoopNotifier), Arc::new(NoopObserver), config)
                .expect("headless worker starts");
        let started_at = Instant::now();
        let error = worker
            .decode_foreground(&decode_request("nihao", 1))
            .expect_err("an isolated endpoint has no model host");
        assert!(matches!(
            error,
            WorkerFailure::ServiceUnavailable | WorkerFailure::DeadlineExpired
        ));
        assert!(started_at.elapsed() <= Duration::from_millis(100));
        assert_eq!(worker.stop().disposition, StopDisposition::Joined);
    }

    #[test]
    fn idle_worker_stops_with_zero_owned_state_without_touching_the_product_endpoint() {
        let observer = Arc::new(CountingObserver::default());
        let observer_trait: Arc<dyn LifecycleObserver> = observer.clone();
        let mut worker =
            TipIpcWorker::start_with_config(Arc::new(NoopNotifier), observer_trait, fast_config())
                .expect("worker starts");
        let report = worker.stop();
        assert_eq!(report.disposition, StopDisposition::Joined);
        assert!(report.elapsed <= STOP_BUDGET);
        assert!(!report.snapshot.running);
        assert!(!report.snapshot.connected);
        assert_eq!(report.snapshot.queue_depth, 0);
        assert_eq!(report.snapshot.result_depth, 0);
        assert_eq!(report.snapshot.active_requests, 0);
        assert_eq!(observer.workers.load(Ordering::Acquire), 0);
        assert_eq!(observer.requests.load(Ordering::Acquire), 0);
    }

    #[test]
    fn expired_command_never_attempts_io_and_returns_no_fresh_success() {
        let mut worker = TipIpcWorker::start_with_config(
            Arc::new(NoopNotifier),
            Arc::new(NoopObserver),
            fast_config(),
        )
        .expect("worker starts");
        worker
            .try_send_health_with_deadline(11, Instant::now())
            .expect("expired health still enters bounded queue");
        let limit = Instant::now() + Duration::from_millis(100);
        let result = loop {
            if let Some(result) = worker.take_results().into_iter().next() {
                break result;
            }
            assert!(Instant::now() < limit, "expired result timed out");
            thread::yield_now();
        };
        assert_eq!(
            result.status,
            WorkerResultStatus::Failed(WorkerFailure::DeadlineExpired)
        );
        assert!(!result.is_fresh());
        assert_eq!(worker.stop().disposition, StopDisposition::Joined);
    }

    #[test]
    fn stopped_worker_rejects_new_commands_and_stop_is_idempotent() {
        let mut worker = TipIpcWorker::start_with_config(
            Arc::new(NoopNotifier),
            Arc::new(NoopObserver),
            fast_config(),
        )
        .expect("worker starts");
        assert_eq!(worker.stop().disposition, StopDisposition::Joined);
        assert_eq!(worker.try_send_health(1), Err(EnqueueError::Stopping));
        assert_eq!(worker.stop().disposition, StopDisposition::AlreadyStopped);
    }

    #[test]
    fn command_queue_is_fixed_capacity_and_wakes_without_polling() {
        let queue = CommandQueue::new(COMMAND_CAPACITY);
        let deadline = Instant::now() + Duration::from_secs(1);
        for token in 0..COMMAND_CAPACITY as u64 {
            assert_eq!(
                queue.push(WorkerCommand::Health { token, deadline }),
                Ok(())
            );
        }
        assert_eq!(
            queue.push(WorkerCommand::Health {
                token: 99,
                deadline
            }),
            Err(EnqueueError::Full)
        );
        assert_eq!(queue.len(), COMMAND_CAPACITY);
        queue.stop_and_clear();
        assert_eq!(queue.len(), 0);
        assert!(queue.pop().is_none());
    }

    #[test]
    fn foreground_decode_preempts_background_decode_and_queue_pressure() {
        let queue = CommandQueue::new(2);
        let deadline = Instant::now() + Duration::from_secs(1);
        queue
            .push(WorkerCommand::Decode {
                token: 1,
                deadline,
                request: decode_request("nihao", 1),
            })
            .expect("background decode queued");
        queue
            .push(WorkerCommand::Health { token: 2, deadline })
            .expect("health queued");
        let (response, _receiver) = mpsc::sync_channel(1);
        queue
            .push(WorkerCommand::ForegroundDecode {
                token: 3,
                deadline,
                request: decode_request("zhongwen", 2),
                response,
            })
            .expect("foreground decode must enter a pressured queue");

        assert_eq!(queue.len(), 2);
        assert!(matches!(
            queue.pop(),
            Some(WorkerCommand::ForegroundDecode { token: 3, .. })
        ));
        assert!(matches!(
            queue.pop(),
            Some(WorkerCommand::Health { token: 2, .. })
        ));
    }

    #[test]
    fn workers_for_the_same_endpoint_share_one_process_connection_state() {
        let scope = format!(
            "cnime-shared-connection-{}-{:?}",
            std::process::id(),
            Instant::now()
        );
        let first = shared_connection_state(Some(&scope));
        let second = shared_connection_state(Some(&scope));
        let other_scope = format!("{scope}-other");
        let other = shared_connection_state(Some(&other_scope));

        assert!(Arc::ptr_eq(&first, &second));
        assert!(!Arc::ptr_eq(&first, &other));
    }

    #[test]
    fn frontend_heartbeat_never_evicts_foreground_work() {
        let queue = CommandQueue::new(2);
        let deadline = Instant::now() + Duration::from_secs(1);
        queue
            .push(WorkerCommand::Decode {
                token: 1,
                deadline,
                request: decode_request("nihao", 1),
            })
            .expect("decode queued");
        queue
            .push(WorkerCommand::Health { token: 2, deadline })
            .expect("health queued");
        let heartbeat = FrontendStatusPayload {
            flags: ime_ipc_protocol::FRONTEND_STATUS_FLAG_ACTIVE,
            process_id: 41,
            thread_id: 7,
            session_id: 9,
            revision: 1,
            host_window: 0,
        };
        assert_eq!(
            queue.push(WorkerCommand::FrontendStatus {
                token: 3,
                deadline,
                status: heartbeat,
                typing: TypingCounters::default(),
            }),
            Err(EnqueueError::Full)
        );
        assert!(matches!(queue.pop(), Some(WorkerCommand::Decode { .. })));
        assert!(matches!(queue.pop(), Some(WorkerCommand::Health { .. })));
    }

    #[test]
    fn worker_shutdown_preserves_only_the_final_inactive_frontend_notice() {
        let queue = CommandQueue::new(2);
        let deadline = Instant::now() + Duration::from_secs(1);
        let inactive = FrontendStatusPayload {
            flags: 0,
            process_id: 41,
            thread_id: 7,
            session_id: 9,
            revision: 2,
            host_window: 0,
        };
        queue
            .push(WorkerCommand::FrontendStatus {
                token: 3,
                deadline,
                status: inactive,
                typing: TypingCounters::default(),
            })
            .expect("inactive notice queued");
        queue.stop_and_clear();
        assert!(queue.pop().is_none());
        let Some(WorkerCommand::FrontendStatus { status, .. }) = queue.take_shutdown_frontend()
        else {
            panic!("inactive notice was not preserved");
        };
        assert_eq!(status, inactive);
        assert!(queue.take_shutdown_frontend().is_none());
    }

    #[test]
    fn newest_rank_command_replaces_queued_older_generations() {
        let queue = CommandQueue::new(COMMAND_CAPACITY);
        let deadline = Instant::now() + Duration::from_secs(1);
        queue
            .push(WorkerCommand::Rank {
                token: 1,
                deadline,
                request: rank_request(1, 1),
            })
            .unwrap();
        queue
            .push(WorkerCommand::Rank {
                token: 2,
                deadline,
                request: rank_request(2, 2),
            })
            .unwrap();
        assert_eq!(queue.len(), 1);
        let Some(WorkerCommand::Rank { token, request, .. }) = queue.pop() else {
            panic!("latest rank command was not retained");
        };
        assert_eq!(token, 2);
        assert_eq!(request.identity().pool.generation, Generation(2));

        queue
            .push(WorkerCommand::Rank {
                token: 3,
                deadline,
                request: rank_request(3, 3),
            })
            .unwrap();
        queue.remove_rank();
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn newest_decode_command_replaces_queued_older_generations() {
        let queue = CommandQueue::new(COMMAND_CAPACITY);
        let deadline = Instant::now() + Duration::from_secs(1);
        for (token, raw) in ["n", "ni", "nih", "niha", "nihao"].into_iter().enumerate() {
            queue
                .push(WorkerCommand::Decode {
                    token: token as u64 + 1,
                    deadline,
                    request: decode_request(raw, token as u64 + 1),
                })
                .unwrap();
        }
        assert_eq!(queue.len(), 1);
        let Some(WorkerCommand::Decode { token, request, .. }) = queue.pop() else {
            panic!("latest decode command was not retained");
        };
        assert_eq!(token, 5);
        assert_eq!(request.raw_pinyin(), "nihao");
        assert_eq!(request.composition_generation(), Generation(5));

        queue
            .push(WorkerCommand::Decode {
                token: 6,
                deadline,
                request: decode_request("zhongwen", 6),
            })
            .unwrap();
        queue.remove_decode();
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn result_slot_keeps_latest_bounded_values() {
        let slot = ResultSlot::new(2);
        let deadline = Instant::now() + Duration::from_secs(1);
        assert!(!slot.push(failed_result(1, deadline, WorkerFailure::Backoff)));
        assert!(!slot.push(failed_result(2, deadline, WorkerFailure::Backoff)));
        assert!(slot.push(failed_result(3, deadline, WorkerFailure::Backoff)));
        let tokens: Vec<u64> = slot
            .take_all()
            .into_iter()
            .map(|value| value.token)
            .collect();
        assert_eq!(tokens, [2, 3]);
        assert_eq!(slot.len(), 0);
    }

    #[test]
    fn frontend_result_never_evicts_decode_or_management_results() {
        let slot = ResultSlot::new(2);
        let deadline = Instant::now() + Duration::from_secs(1);
        assert!(!slot.push(failed_result(1, deadline, WorkerFailure::Backoff)));
        assert!(!slot.push(failed_result(2, deadline, WorkerFailure::Backoff)));
        let frontend = WorkerResult {
            token: 3,
            connection_epoch: 0,
            session_nonce: 1,
            request_id: 1,
            completed_at: Instant::now(),
            deadline,
            status: WorkerResultStatus::FrontendCommand {
                command: FrontendCommandPayload::none(9),
            },
        };
        assert!(!slot.push(frontend), "empty heartbeats need no result slot");
        assert_eq!(
            slot.take_all()
                .into_iter()
                .map(|value| value.token)
                .collect::<Vec<_>>(),
            [1, 2]
        );

        let slot = ResultSlot::new(2);
        assert!(!slot.push(WorkerResult {
            token: 3,
            connection_epoch: 0,
            session_nonce: 1,
            request_id: 1,
            completed_at: Instant::now(),
            deadline,
            status: WorkerResultStatus::FrontendCommand {
                command: FrontendCommandPayload::none(9),
            },
        }));
        assert!(!slot.push(failed_result(1, deadline, WorkerFailure::Backoff)));
        assert!(!slot.push(failed_result(2, deadline, WorkerFailure::Backoff)));
        assert_eq!(
            slot.take_all()
                .into_iter()
                .map(|value| value.token)
                .collect::<Vec<_>>(),
            [1, 2]
        );
    }

    #[test]
    fn reported_mouse_command_survives_empty_heartbeats_and_result_pressure() {
        let slot = ResultSlot::new(2);
        let deadline = Instant::now() + Duration::from_secs(1);
        let result = |id, kind| WorkerResult {
            token: id,
            connection_epoch: 0,
            session_nonce: 1,
            request_id: id,
            completed_at: Instant::now(),
            deadline,
            status: WorkerResultStatus::FrontendCommand {
                command: FrontendCommandPayload {
                    kind,
                    session_id: 9,
                    command_id: if kind == FrontendCommandKind::None {
                        0
                    } else {
                        id
                    },
                },
            },
        };
        assert!(!slot.push(result(10, FrontendCommandKind::SetDirect)));
        assert!(!slot.push(result(11, FrontendCommandKind::None)));
        assert!(!slot.push(failed_result(1, deadline, WorkerFailure::Backoff)));
        assert!(!slot.push(failed_result(2, deadline, WorkerFailure::Backoff)));
        assert!(slot.push(failed_result(3, deadline, WorkerFailure::Backoff)));
        assert!(!slot.push(result(12, FrontendCommandKind::SetChinese)));
        assert!(
            slot.push(result(13, FrontendCommandKind::TogglePunctuation)),
            "control lane is bounded independently"
        );
        let values = slot.take_all();
        assert_eq!(
            values.iter().map(|value| value.token).collect::<Vec<_>>(),
            [10, 12, 2, 3]
        );
        assert_eq!(slot.len(), 0);
        assert!(!slot.push(result(14, FrontendCommandKind::ToggleShift)));
        slot.clear();
        assert!(slot.take_all().is_empty());
    }

    #[test]
    fn stalled_owner_never_applies_an_expired_mouse_command() {
        let slot = ResultSlot::new(2);
        let completed_at = Instant::now() - FRONTEND_COMMAND_DELIVERY_TTL;
        let result = WorkerResult {
            token: 1,
            connection_epoch: 0,
            session_nonce: 1,
            request_id: 1,
            completed_at,
            deadline: completed_at + Duration::from_millis(100),
            status: WorkerResultStatus::FrontendCommand {
                command: FrontendCommandPayload {
                    kind: FrontendCommandKind::SetDirect,
                    session_id: 9,
                    command_id: 1,
                },
            },
        };
        assert!(
            result.is_fresh(),
            "the IPC operation itself completed on time"
        );
        assert!(!slot.push(result));
        assert!(
            slot.take_all().is_empty(),
            "a delayed UI drain must not execute the stale click"
        );
    }

    #[test]
    fn process_liveness_distinguishes_current_process_from_an_invalid_pid() {
        // SAFETY: this Win32 function has no pointer preconditions.
        assert!(process_is_running(unsafe { GetCurrentProcessId() }));
        assert!(!process_is_running(u32::MAX));
    }

    #[test]
    fn decode_deadline_miss_reconnects_without_backoff_or_protocol_circuit() {
        let mut connection = ConnectionState {
            retry_index: 2,
            retry_at: Some(Instant::now() + Duration::from_secs(1)),
            consecutive_protocol_failures: 2,
            ..ConnectionState::default()
        };
        let stats = WorkerStats::default();
        let config = WorkerConfig::default();

        register_failure(
            &mut connection,
            &stats,
            OperationError::Deadline,
            Some(std::process::id()),
            &config,
        );

        assert!(connection.session.is_none());
        assert_eq!(connection.retry_index, 0);
        assert_eq!(connection.retry_at, None);
        assert!(!connection.circuit_open);
        assert_eq!(connection.consecutive_protocol_failures, 2);
        assert_eq!(stats.protocol_failures.load(Ordering::Acquire), 0);
    }
    #[test]
    fn discarding_fallback_decode_preserves_current_preview_but_cancel_discards_both() {
        let queue = CommandQueue::new(4);
        let deadline = Instant::now() + Duration::from_secs(1);
        let enqueue = || {
            queue
                .push(WorkerCommand::Decode {
                    token: 1,
                    deadline,
                    request: decode_request("nihao", 1),
                })
                .unwrap();
            queue
                .push(WorkerCommand::ContextPreview {
                    token: 2,
                    deadline,
                    request: decode_request("nihao", 1),
                    ticket: 3,
                    engine_generation: [1; 32],
                })
                .unwrap();
            queue
                .push(WorkerCommand::Health { token: 4, deadline })
                .unwrap();
        };
        enqueue();
        queue.remove_fallback_decode();
        assert!(matches!(
            queue.pop(),
            Some(WorkerCommand::ContextPreview { token: 2, .. })
        ));
        assert!(matches!(
            queue.pop(),
            Some(WorkerCommand::Health { token: 4, .. })
        ));
        enqueue();
        queue.remove_decode();
        assert!(matches!(
            queue.pop(),
            Some(WorkerCommand::Health { token: 4, .. })
        ));
    }

    #[test]
    fn stop_and_clear_preserves_shutdown_candidate_hide_but_drops_show() {
        let queue = CommandQueue::new(4);
        let deadline = Instant::now() + Duration::from_secs(1);
        let make_payload = |session_id, phase| CandidateUiUpdatePayload {
            frontend_session_id: session_id,
            thread_id: 1,
            context_id: 2,
            context_epoch: 3,
            generation: 4,
            revision: 5,
            phase,
            host_hwnd: 0,
            anchor_rect: [0; 4],
            prediction_mode: false,
            highlight_selection: false,
            has_prev_page: false,
            has_next_page: false,
            selected_row: None,
            waiting_hint: ime_ipc_protocol::CandidateUiWaitingHint::None,
            preedit: String::new(),
            rows: Vec::new(),
            rerank_preview: None,
        };
        queue
            .push(WorkerCommand::CandidateUiUpdate {
                deadline,
                payload: make_payload(10, CandidateUiPhase::Show),
            })
            .unwrap();
        queue
            .push(WorkerCommand::CandidateUiUpdate {
                deadline,
                payload: make_payload(11, CandidateUiPhase::Hide),
            })
            .unwrap();

        queue.stop_and_clear();
        let hides = queue.take_shutdown_candidate_hides();
        assert_eq!(hides.len(), 1);
        assert_eq!(hides[0].frontend_session_id, 11);
        assert_eq!(hides[0].phase, CandidateUiPhase::Hide);
    }
}
