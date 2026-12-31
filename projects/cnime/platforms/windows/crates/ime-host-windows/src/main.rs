mod app_container;
mod candidate_render;
mod candidate_skin;
#[path = "hosted_candidate_ui.rs"]
mod candidate_window;
mod clipboard_watcher;
mod daily_use_log;
mod diag_log;
#[allow(dead_code)]
mod dpi_util;
mod engine_current;
mod input_config_store;
mod settings_window;
mod speed_readout;
mod status_bar;
mod supervisor;
mod system_fonts;
mod typing_speed;

pub use ime_desktop_engine::{
    abbreviation_order, ascii_adjacency, candidate_path, completion_policy, context_session,
    mixed_abbreviation, mixed_english, primary_personalization, product_candidates, repeated_key,
    spoken_collocations, standalone_characters, typo_repair, world_names, classics,
};
pub use ime_desktop_engine::*;

pub mod p2p_credentials_store;
pub mod p2p_host_bridge;
pub mod user_data_store;

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::io;
use std::path::PathBuf;
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use context_session::ContextSessionStore;
use daily_use_log::DailyUseRecorder;
use ime_ipc_protocol::{
    CANDIDATE_FEEDBACK_PROTOCOL_MINOR, CAPABILITY_CANDIDATE_FEEDBACK,
    CAPABILITY_CANDIDATE_SUBTITLE, CAPABILITY_CONTEXT_SESSION, CAPABILITY_DECODE,
    CAPABILITY_FRONTEND_STATUS, CAPABILITY_HEALTH, CAPABILITY_HOSTED_CANDIDATE_UI,
    CAPABILITY_INPUT_CONFIG, CAPABILITY_NEXT_WORD, CAPABILITY_PARTIAL_DECODE_CANDIDATES,
    CAPABILITY_SHUTDOWN, CAPABILITY_TYPING_STATS, CandidateFeedbackOutcome,
    CandidateFeedbackRequestPayload, CandidateFeedbackResponsePayload, CandidateUiAckPayload,
    CandidateUiActionWaitPayload, CandidateUiUpdatePayload, ContextSnapshotSource,
    FRONTEND_STATUS_PROTOCOL_MINOR, Frame, FrontendCommandPayload, FrontendStatusPayload, Health,
    Hello, HelloAck, INPUT_CONFIG_PROTOCOL_MINOR, InputConfigCommand, InputConfigSnapshot,
    MAX_FRAME_BYTES, MIN_COMPATIBLE_PROTOCOL_MINOR, MessageKind, NEXT_WORD_PROTOCOL_MINOR,
    NextWordRequestPayload, NextWordResponsePayload, PROTOCOL_MINOR, RequestSequence,
};
use ime_ipc_windows::{
    ClientIdentity, MAX_PIPE_INSTANCES, PipeClient, PipeServer, TransportError,
    random_session_nonce,
};
use ime_lexicon::{IncrementalDecoder, Lexicon};
use input_config_store::InputConfigStore;
use user_data_store::UserDataStore;
use windows::Win32::System::Threading::GetCurrentProcessId;

#[cfg(test)]
use {
    candidate_path::ACTIVE_DECODER_RECALL_BUDGET,
    context_session::ContextSessionView,
    ime_context::ContextFeaturesV2,
    ime_ipc_protocol::{
        DECODER_SCHEMA_VERSION, DecodeCorrectionKind, DecodeRequestPayload, DecodeResolutionKind,
        DecodeResponsePayload, DecodeStatus, LEXICON_SCHEMA_VERSION,
    },
    ime_lexicon::{
        Candidate, CandidateResolution, CandidateResolutionKind, DEFAULT_BEAM_WIDTH,
        LexiconLayerRole, TolerancePolicy,
    },
    ime_types::CANDIDATE_PAGE_SIZE,
    ime_user_data::{LearningOutcome, UserData},
    std::collections::HashSet,
};

pub(crate) trait PersonalizationStateWinExt {
    #[cfg(test)]
    fn open_configured(
        path: &std::path::Path,
        learning_enabled: bool,
        daily_use_log: Option<&std::path::Path>,
    ) -> io::Result<PersonalizationState>;

    fn open_configured_with_crdt_v3(
        path: &std::path::Path,
        learning_enabled: bool,
        daily_use_log: Option<&std::path::Path>,
    ) -> io::Result<(PersonalizationState, Arc<user_data_store::CrdtV3SyncBridge>)>;
}

impl PersonalizationStateWinExt for PersonalizationState {
    #[cfg(test)]
    fn open_configured(
        path: &std::path::Path,
        learning_enabled: bool,
        daily_use_log: Option<&std::path::Path>,
    ) -> io::Result<Self> {
        let sink: Option<Arc<dyn ime_desktop_engine::DailyUseSink>> = daily_use_log
            .map(DailyUseRecorder::open)
            .transpose()?
            .map(|r| Arc::new(r) as Arc<dyn ime_desktop_engine::DailyUseSink>);
        let owned = path.to_owned();
        PersonalizationState::open_with_backend(
            move || Ok(Box::new(UserDataStore::open(owned)?)),
            learning_enabled,
            sink,
        )
    }

    fn open_configured_with_crdt_v3(
        path: &std::path::Path,
        learning_enabled: bool,
        daily_use_log: Option<&std::path::Path>,
    ) -> io::Result<(Self, Arc<user_data_store::CrdtV3SyncBridge>)> {
        let sink: Option<Arc<dyn ime_desktop_engine::DailyUseSink>> = daily_use_log
            .map(DailyUseRecorder::open)
            .transpose()?
            .map(|r| Arc::new(r) as Arc<dyn ime_desktop_engine::DailyUseSink>);
        let owned = path.to_owned();
        let bridge = Arc::new(user_data_store::CrdtV3SyncBridge::new());
        let bridge_for_store = Arc::clone(&bridge);
        let state = PersonalizationState::open_with_backend(
            move || {
                Ok(Box::new(UserDataStore::open_with_crdt_v3_bridge(
                    owned,
                    bridge_for_store,
                )?))
            },
            learning_enabled,
            sink,
        )?;
        Ok((state, bridge))
    }
}

const HOST_BUILD_ID: [u8; 16] = *b"CNIME-M05-HOST01";
const PERSISTENT_WAIT: Duration = Duration::from_millis(u32::MAX as u64);
pub(crate) const WINDOWS_SENSITIVE_COOLDOWN: Duration = Duration::from_millis(1_500);
const WINDOWS_SENSITIVE_WATCHDOG_POLL: Duration = Duration::from_millis(250);

fn prod_foreground_hwnd() -> isize {
    // SAFETY: Win32 `GetForegroundWindow` takes no pointers and returns the foreground HWND (or null).
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 as isize }
}

#[derive(Clone, Copy, Debug)]
struct SensitiveConnEntry {
    #[allow(dead_code)]
    client_pid: u32,
    context_id: u64,
    registered_fg_hwnd: isize,
    currently_foreground: bool,
    #[allow(dead_code)]
    last_seen: Instant,
}

struct WindowsSensitiveTrackerInner {
    active_by_conn: HashMap<u64, SensitiveConnEntry>,
    cooldown_until: Option<Instant>,
    last_pushed_active: bool,
    stopped: bool,
    sink: Option<Arc<dyn Fn(bool) + Send + Sync>>,
}

/// Single-mutex Windows sensitive-field focus tracker that anchors each connection's
/// `SensitiveBaseOnly` entry to the foreground `HWND` observed at registration time.
///
/// Design invariants:
/// - Compatible with UWP (`ApplicationFrameHost.exe`), WebView2, and console hosts where
///   foreground window PID differs from the TSF client PID (`fg_pid != client_pid`).
/// - Cross-window focus loss suspends (`currently_foreground = false`) + starts the `1,500 ms`
///   sticky cooldown WITHOUT deleting the entry, so Alt-Tabbing back and pressing `Ctrl+C`
///   without typing immediately re-engages sensitive mode on `refresh_foreground()`.
/// - Only a same-connection non-sensitive snapshot/decode or pipe disconnect (`Drop`) deletes
///   the connection's entry (also starting the `1,500 ms` cooldown if foreground).
/// - Invokes `set_sensitive_input_active(effective_active)` atomically inside the tracker mutex
///   so concurrent IPC threads can never invert transitions.
pub(crate) struct WindowsSensitiveFocusTracker {
    inner: Mutex<WindowsSensitiveTrackerInner>,
    wake: Condvar,
    foreground_hwnd_probe: fn() -> isize,
}

impl WindowsSensitiveFocusTracker {
    pub(crate) fn new_production() -> Self {
        Self {
            inner: Mutex::new(WindowsSensitiveTrackerInner {
                active_by_conn: HashMap::new(),
                cooldown_until: None,
                last_pushed_active: false,
                stopped: false,
                sink: None,
            }),
            wake: Condvar::new(),
            foreground_hwnd_probe: prod_foreground_hwnd,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_probe_and_sink(
        foreground_hwnd_probe: fn() -> isize,
        sink: Arc<dyn Fn(bool) + Send + Sync>,
    ) -> Self {
        Self {
            inner: Mutex::new(WindowsSensitiveTrackerInner {
                active_by_conn: HashMap::new(),
                cooldown_until: None,
                last_pushed_active: false,
                stopped: false,
                sink: Some(sink),
            }),
            wake: Condvar::new(),
            foreground_hwnd_probe,
        }
    }

    pub(crate) fn attach_phone_link(&self, phone_link: Arc<p2p_host_bridge::P2pSwitch>) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.sink = Some(Arc::new(move |active| {
            phone_link.set_sensitive_input_active(active);
        }));
        let fg_hwnd = (self.foreground_hwnd_probe)();
        let effective = Self::recompute_locked(&mut inner, fg_hwnd, Instant::now());
        if effective != inner.last_pushed_active {
            inner.last_pushed_active = effective;
            diag_log::log_info(
                "privacy",
                "sensitive_context",
                if effective {
                    "active=true"
                } else {
                    "active=false"
                },
            );
        }
        if let Some(sink) = inner.sink.as_ref() {
            sink(effective);
        }
    }

    pub(crate) fn detach_sink(&self) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.stopped = true;
        inner.sink = None;
        self.wake.notify_all();
    }

    fn start_cooldown_locked(inner: &mut WindowsSensitiveTrackerInner, now: Instant) {
        let next_until = now + WINDOWS_SENSITIVE_COOLDOWN;
        inner.cooldown_until = Some(match inner.cooldown_until {
            Some(existing) if existing > next_until => existing,
            _ => next_until,
        });
    }

    fn recompute_locked(
        inner: &mut WindowsSensitiveTrackerInner,
        fg_hwnd: isize,
        now: Instant,
    ) -> bool {
        let mut any_left_foreground = false;
        for entry in inner.active_by_conn.values_mut() {
            let is_fg = if entry.registered_fg_hwnd == 0 {
                // Fail-closed while unanchored until a sensitive refresh anchors a non-zero HWND
                // or another connection's non-sensitive activity displaces it.
                entry.currently_foreground
            } else if fg_hwnd == 0 {
                // Transient NULL foreground window during focus handoff or secure desktop:
                // preserve current state instead of flickering.
                entry.currently_foreground
            } else {
                fg_hwnd == entry.registered_fg_hwnd
            };
            if entry.currently_foreground && !is_fg {
                any_left_foreground = true;
            }
            entry.currently_foreground = is_fg;
        }
        if any_left_foreground {
            Self::start_cooldown_locked(inner, now);
        }
        if inner.cooldown_until.is_some_and(|until| now >= until) {
            inner.cooldown_until = None;
        }
        let any_fg = inner
            .active_by_conn
            .values()
            .any(|entry| entry.currently_foreground);
        let in_cooldown = inner.cooldown_until.is_some_and(|until| now < until);
        any_fg || in_cooldown
    }

    fn recompute_and_push_locked(
        inner: &mut WindowsSensitiveTrackerInner,
        fg_hwnd: isize,
        now: Instant,
    ) -> bool {
        let effective_active = Self::recompute_locked(inner, fg_hwnd, now);
        if effective_active != inner.last_pushed_active {
            inner.last_pushed_active = effective_active;
            // SAFE-001: redacted edge-only diagnostic marker; zero plaintext, HWND, PID, or title.
            diag_log::log_info(
                "privacy",
                "sensitive_context",
                if effective_active {
                    "active=true"
                } else {
                    "active=false"
                },
            );
            if let Some(sink) = inner.sink.as_ref() {
                sink(effective_active);
            }
        }
        effective_active
    }

    pub(crate) fn observe_context_activity(
        &self,
        connection_id: u64,
        client_pid: u32,
        context_id: u64,
        is_sensitive: bool,
    ) -> bool {
        self.observe_context_activity_at(
            connection_id,
            client_pid,
            context_id,
            is_sensitive,
            Instant::now(),
        )
    }

    pub(crate) fn observe_context_activity_at(
        &self,
        connection_id: u64,
        client_pid: u32,
        context_id: u64,
        is_sensitive: bool,
        now: Instant,
    ) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fg_hwnd = (self.foreground_hwnd_probe)();
        if is_sensitive {
            let anchored_hwnd = if fg_hwnd != 0 {
                fg_hwnd
            } else if let Some(prev) = inner.active_by_conn.get(&connection_id)
                && prev.context_id == context_id
                && prev.registered_fg_hwnd != 0
            {
                prev.registered_fg_hwnd
            } else {
                0
            };
            inner.active_by_conn.insert(
                connection_id,
                SensitiveConnEntry {
                    client_pid,
                    context_id,
                    registered_fg_hwnd: anchored_hwnd,
                    currently_foreground: true,
                    last_seen: now,
                },
            );
        } else if let Some(removed) = inner.active_by_conn.remove(&connection_id) {
            if removed.currently_foreground
                || (removed.registered_fg_hwnd != 0 && fg_hwnd == removed.registered_fg_hwnd)
            {
                Self::start_cooldown_locked(&mut inner, now);
            }
        } else if fg_hwnd != 0 {
            let mut suspended_unanchored = false;
            for entry in inner.active_by_conn.values_mut() {
                if entry.registered_fg_hwnd == 0 && entry.currently_foreground {
                    entry.currently_foreground = false;
                    suspended_unanchored = true;
                }
            }
            if suspended_unanchored {
                Self::start_cooldown_locked(&mut inner, now);
            }
        }
        let active = Self::recompute_and_push_locked(&mut inner, fg_hwnd, now);
        if !inner.active_by_conn.is_empty() || inner.cooldown_until.is_some() {
            self.wake.notify_one();
        }
        active
    }

    pub(crate) fn disconnect_connection(&self, connection_id: u64) -> bool {
        self.disconnect_connection_at(connection_id, Instant::now())
    }

    pub(crate) fn disconnect_connection_at(&self, connection_id: u64, now: Instant) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fg_hwnd = (self.foreground_hwnd_probe)();
        if let Some(removed) = inner.active_by_conn.remove(&connection_id)
            && (removed.currently_foreground
                || (removed.registered_fg_hwnd != 0 && fg_hwnd == removed.registered_fg_hwnd))
        {
            Self::start_cooldown_locked(&mut inner, now);
        }
        let active = Self::recompute_and_push_locked(&mut inner, fg_hwnd, now);
        if !inner.active_by_conn.is_empty() || inner.cooldown_until.is_some() {
            self.wake.notify_one();
        }
        active
    }

    pub(crate) fn refresh_foreground(&self) -> bool {
        self.refresh_foreground_at(Instant::now())
    }

    pub(crate) fn refresh_foreground_at(&self, now: Instant) -> bool {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fg_hwnd = (self.foreground_hwnd_probe)();
        Self::recompute_and_push_locked(&mut inner, fg_hwnd, now)
    }

    pub(crate) fn spawn_watchdog(self: &Arc<Self>) -> io::Result<JoinHandle<()>> {
        let tracker = Arc::clone(self);
        thread::Builder::new()
            .name("cnime-sensitive-focus-watchdog".to_owned())
            .spawn(move || {
                let mut inner = tracker
                    .inner
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                loop {
                    if inner.stopped {
                        break;
                    }
                    if inner.active_by_conn.is_empty() && inner.cooldown_until.is_none() {
                        inner = tracker
                            .wake
                            .wait(inner)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        continue;
                    }
                    let now = Instant::now();
                    let wait_for = inner
                        .cooldown_until
                        .map(|until| {
                            until
                                .saturating_duration_since(now)
                                .min(WINDOWS_SENSITIVE_WATCHDOG_POLL)
                                .max(Duration::from_millis(1))
                        })
                        .unwrap_or(WINDOWS_SENSITIVE_WATCHDOG_POLL);
                    let (guard, _) = tracker
                        .wake
                        .wait_timeout(inner, wait_for)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    inner = guard;
                    if inner.stopped {
                        break;
                    }
                    let fg_hwnd = (tracker.foreground_hwnd_probe)();
                    let _ = Self::recompute_and_push_locked(&mut inner, fg_hwnd, Instant::now());
                }
            })
    }

    #[cfg(test)]
    pub(crate) fn tracked_entry_count(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_by_conn
            .len()
    }
}

struct SensitiveConnectionCleanupGuard<'a> {
    connection_id: u64,
    tracker: Option<&'a WindowsSensitiveFocusTracker>,
}

impl Drop for SensitiveConnectionCleanupGuard<'_> {
    fn drop(&mut self) {
        if let Some(tracker) = self.tracker {
            let _ = tracker.disconnect_connection(self.connection_id);
        }
    }
}

fn create_data_server(
    endpoint_scope: Option<&str>,
    first_instance: bool,
) -> Result<PipeServer, TransportError> {
    match (endpoint_scope, first_instance) {
        (Some(scope), true) => PipeServer::create_scoped_current_user(scope),
        (Some(scope), false) => PipeServer::create_additional_scoped_current_user(scope),
        (None, true) => PipeServer::create_current_user(),
        (None, false) => PipeServer::create_additional_current_user(),
    }
}

fn create_control_server(
    endpoint_scope: Option<&str>,
    first_instance: bool,
) -> Result<PipeServer, TransportError> {
    match (endpoint_scope, first_instance) {
        (Some(scope), true) => PipeServer::create_control_scoped_current_user(scope),
        (Some(scope), false) => PipeServer::create_additional_control_scoped_current_user(scope),
        (None, true) => PipeServer::create_control_current_user(),
        (None, false) => PipeServer::create_additional_control_current_user(),
    }
}

fn connect_data_client(
    endpoint_scope: Option<&str>,
    timeout: Duration,
) -> Result<PipeClient, TransportError> {
    endpoint_scope.map_or_else(
        || PipeClient::connect_current_user(timeout),
        |scope| PipeClient::connect_scoped_current_user(scope, timeout),
    )
}

fn connect_control_client(
    endpoint_scope: Option<&str>,
    timeout: Duration,
) -> Result<PipeClient, TransportError> {
    endpoint_scope.map_or_else(
        || PipeClient::connect_control_current_user(timeout),
        |scope| PipeClient::connect_control_scoped_current_user(scope, timeout),
    )
}

fn connect_candidate_ui_client(
    endpoint_scope: Option<&str>,
    timeout: Duration,
) -> Result<PipeClient, TransportError> {
    endpoint_scope.map_or_else(
        || PipeClient::connect_candidate_ui_current_user(timeout),
        |scope| PipeClient::connect_candidate_ui_scoped_current_user(scope, timeout),
    )
}

fn main() {
    dpi_util::enable_per_monitor_v2();
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    let result = if supervisor::requested(&arguments) {
        supervisor::run(&arguments)
    } else {
        run(arguments.into_iter())
    };
    if let Err(error) = result {
        eprintln!("ime-host-windows error: {error}");
        std::process::exit(1);
    }
}

/// Opts the service out of execution-speed power throttling. Without a visible window Windows may
/// treat it as background work and, on hybrid CPUs, run it on efficiency cores, where requests took
/// about twice as long (docs/103); high QoS keeps typing latency on the performance cores. A failure
/// only costs speed, so it is logged and startup continues.
fn request_high_qos() {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
        ProcessPowerThrottling, SetProcessInformation,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: the pointer and size describe a live PROCESS_POWER_THROTTLING_STATE.
    let result = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const state).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    match result {
        Ok(()) => println!("qos=high"),
        Err(error) => println!("qos_error={error}"),
    }
}

/// The per-user scheduled task starts the service with Task Scheduler's default priority 7, the
/// background profile: below-normal CPU class, memory priority 2 and low I/O priority. Windows trims
/// and repurposes such pages first, so after a pause the next keystroke had to fault thousands of
/// lexicon and model pages back in, at low I/O priority (45-150 ms decodes, docs/104). Raise all
/// three to normal, as for any interactive program; a priority deliberately set higher is kept.
/// A failure only costs speed, so it is logged and startup continues.
fn request_interactive_priority() {
    use std::ffi::c_void;
    use windows::Win32::Foundation::{HANDLE, NTSTATUS};
    use windows::Win32::System::Threading::{
        BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetPriorityClass, GetProcessInformation,
        IDLE_PRIORITY_CLASS, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_NORMAL,
        NORMAL_PRIORITY_CLASS, ProcessMemoryPriority, SetPriorityClass, SetProcessInformation,
    };
    // PROCESSINFOCLASS ProcessIoPriority and IO_PRIORITY_HINT IoPriorityNormal (winternl/wdm).
    const PROCESS_IO_PRIORITY: i32 = 33;
    const IO_PRIORITY_NORMAL: u32 = 2;
    windows::core::link!("ntdll.dll" "system" fn NtQueryInformationProcess(process: HANDLE, class: i32, information: *mut c_void, length: u32, returned: *mut u32) -> NTSTATUS);
    windows::core::link!("ntdll.dll" "system" fn NtSetInformationProcess(process: HANDLE, class: i32, information: *const c_void, length: u32) -> NTSTATUS);

    // SAFETY: the pseudo handle always refers to this process and needs no cleanup.
    let process = unsafe { GetCurrentProcess() };

    // SAFETY: the handle is valid; the call only reads the priority class.
    let class = unsafe { GetPriorityClass(process) };
    let background_class = match class {
        value if value == IDLE_PRIORITY_CLASS.0 => Some("idle"),
        value if value == BELOW_NORMAL_PRIORITY_CLASS.0 => Some("below_normal"),
        _ => None,
    };
    let cpu = match background_class {
        // SAFETY: the handle is valid and NORMAL_PRIORITY_CLASS is a documented class.
        Some(name) => match unsafe { SetPriorityClass(process, NORMAL_PRIORITY_CLASS) } {
            Ok(()) => format!("{name}->normal"),
            Err(error) => format!("error:{error}"),
        },
        None => "kept".to_owned(),
    };

    let size = std::mem::size_of::<MEMORY_PRIORITY_INFORMATION>() as u32;
    let mut current = MEMORY_PRIORITY_INFORMATION::default();
    // SAFETY: the pointer and size describe a writable MEMORY_PRIORITY_INFORMATION.
    let read = unsafe {
        GetProcessInformation(
            process,
            ProcessMemoryPriority,
            (&raw mut current).cast(),
            size,
        )
    };
    let memory = match read {
        Ok(()) if current.MemoryPriority.0 < MEMORY_PRIORITY_NORMAL.0 => {
            let normal = MEMORY_PRIORITY_INFORMATION {
                MemoryPriority: MEMORY_PRIORITY_NORMAL,
            };
            // SAFETY: the pointer and size describe a live MEMORY_PRIORITY_INFORMATION.
            match unsafe {
                SetProcessInformation(
                    process,
                    ProcessMemoryPriority,
                    (&raw const normal).cast(),
                    size,
                )
            } {
                Ok(()) => format!("{}->{}", current.MemoryPriority.0, MEMORY_PRIORITY_NORMAL.0),
                Err(error) => format!("error:{error}"),
            }
        }
        Ok(()) => "kept".to_owned(),
        Err(error) => format!("error:{error}"),
    };

    let mut io_priority = 0_u32;
    let mut returned = 0_u32;
    // SAFETY: the buffer is a writable u32, the size of an IO_PRIORITY_HINT.
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            PROCESS_IO_PRIORITY,
            (&raw mut io_priority).cast(),
            4,
            &raw mut returned,
        )
    };
    let io = if status.0 < 0 {
        format!("error:0x{:08X}", status.0)
    } else if io_priority < IO_PRIORITY_NORMAL {
        let normal = IO_PRIORITY_NORMAL;
        // SAFETY: the buffer is a live u32 holding IoPriorityNormal; lowering or restoring the
        // normal I/O priority of the calling process needs no privilege.
        let status = unsafe {
            NtSetInformationProcess(process, PROCESS_IO_PRIORITY, (&raw const normal).cast(), 4)
        };
        if status.0 < 0 {
            format!("error:0x{:08X}", status.0)
        } else {
            format!("{io_priority}->{IO_PRIORITY_NORMAL}")
        }
    } else {
        "kept".to_owned()
    };
    println!("priority=interactive cpu={cpu} memory={memory} io={io}");
}

/// Keeps the loaded lexicon and models in RAM (docs/134). When system commit runs out, Windows
/// trims working sets while it grows the page file; a trimmed Host then faults its pages back in
/// from a disk busy with page-file writes, and one keystroke's decode took seconds (11-05). A
/// hard minimum working set of what is resident once loading finishes stops the memory manager
/// from trimming the Host below it. That RAM stays taken while the Host runs, so this applies
/// only where at least 16 GiB of physical memory is installed and to at most 1 GiB, and
/// `CNIME_HOST_KEEP_RESIDENT=0` turns it off. An explicit EmptyWorkingSet call still bypasses it.
fn keep_loaded_engine_resident() {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::SystemInformation::{
        GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx, MEMORYSTATUSEX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;
    const MIB: usize = 1024 * 1024;
    const MAXIMUM_RESIDENT: usize = 1024 * MIB;
    const QUOTA_LIMITS_HARDWS_MIN_ENABLE: u32 = 0x1;
    const QUOTA_LIMITS_HARDWS_MAX_DISABLE: u32 = 0x8;
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }
    windows::core::link!("kernel32.dll" "system" fn K32GetProcessMemoryInfo(process: HANDLE, counters: *mut ProcessMemoryCounters, size: u32) -> i32);
    windows::core::link!("kernel32.dll" "system" fn SetProcessWorkingSetSizeEx(process: HANDLE, minimum: usize, maximum: usize, flags: u32) -> i32);

    if !std::env::var("CNIME_HOST_KEEP_RESIDENT").is_ok_and(|value| value.trim() == "1") {
        println!("resident=off reason=opt_in_only");
        return;
    }
    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the structure is writable and carries its own size.
    if let Err(error) = unsafe { GlobalMemoryStatusEx(&raw mut status) } {
        println!("resident=off reason=memory_status_error error={error}");
        return;
    }
    let physical_mb = status.ullTotalPhys / MIB as u64;
    let mut installed_kb = 0_u64;
    // SAFETY: the output is writable.
    let installed = unsafe { GetPhysicallyInstalledSystemMemory(&raw mut installed_kb) }
        .ok()
        .map(|()| installed_kb.saturating_mul(1024));
    if !enough_memory_to_stay_resident(installed, status.ullTotalPhys) {
        println!(
            "resident=off reason=small_ram physical_mb={physical_mb} installed_mb={}",
            installed.map_or_else(
                || "unknown".to_owned(),
                |bytes| (bytes / MIB as u64).to_string()
            )
        );
        return;
    }
    // SAFETY: the pseudo handle always refers to this process and needs no cleanup.
    let process = unsafe { GetCurrentProcess() };
    let mut counters = ProcessMemoryCounters {
        cb: std::mem::size_of::<ProcessMemoryCounters>() as u32,
        ..Default::default()
    };
    // SAFETY: the counters are writable and `cb` states their size.
    if unsafe { K32GetProcessMemoryInfo(process, &raw mut counters, counters.cb) } == 0 {
        println!(
            "resident=off reason=working_set_unknown error={}",
            std::io::Error::last_os_error()
        );
        return;
    }
    let minimum = (counters.working_set_size / MIB * MIB).min(MAXIMUM_RESIDENT);
    if minimum < 64 * MIB {
        println!("resident=off reason=nothing_loaded working_set_mb={}", counters.working_set_size / MIB);
        return;
    }
    // SAFETY: plain sizes for this process; the maximum is advisory once disabled.
    let applied = unsafe {
        SetProcessWorkingSetSizeEx(
            process,
            minimum,
            minimum + 256 * MIB,
            QUOTA_LIMITS_HARDWS_MIN_ENABLE | QUOTA_LIMITS_HARDWS_MAX_DISABLE,
        )
    };
    if applied == 0 {
        println!(
            "resident=off reason=set_failed minimum_mb={} error={}",
            minimum / MIB,
            std::io::Error::last_os_error()
        );
    } else {
        println!(
            "resident=on minimum_mb={} working_set_mb={} physical_mb={physical_mb}",
            minimum / MIB,
            counters.working_set_size / MIB
        );
    }
}

/// Whether the machine has the 16 GiB that [`keep_loaded_engine_resident`] asks for. Windows
/// reports less than what is installed, because firmware and integrated graphics keep some back:
/// 16 GB shows as about 15.8 GiB, or 13.9 where graphics take 2 GB. The installed size comes from
/// the firmware tables instead. Where they give nothing usable, the visible size stands in, with
/// 1 GiB allowed for what was kept back.
fn enough_memory_to_stay_resident(installed: Option<u64>, visible: u64) -> bool {
    const GIB: u64 = 1024 * 1024 * 1024;
    let physical = match installed {
        Some(installed) if installed >= visible => installed,
        _ => visible.saturating_add(GIB),
    };
    physical >= 16 * GIB
}

fn run(arguments: impl Iterator<Item = String>) -> Result<(), Box<dyn Error>> {
    p2p_host_bridge::init_windows_local_timezone_offset();
    let options = Options::parse(arguments)?;
    if let (Some(input), Some(output)) = (
        options.daily_use_export.as_deref(),
        options.daily_use_export_output.as_deref(),
    ) {
        return daily_use_log::export_structured_cases(input, output).map_err(Into::into);
    }
    if let Some(path) = options.daily_use_report.as_deref() {
        return daily_use_log::print_report(path).map_err(Into::into);
    }
    if options.shutdown_existing {
        return shutdown_existing(&options);
    }
    if options.status_bar_preview {
        return status_bar::run_preview();
    }
    request_high_qos();
    request_interactive_priority();
    let startup_begin = Instant::now();
    let startup_tracing = std::env::var_os("CNIME_TRACE_STARTUP").is_some();
    let trace_startup = |stage: &str| {
        if startup_tracing {
            eprintln!(
                "trace=startup stage={stage} elapsed_us={}",
                startup_begin.elapsed().as_micros()
            );
        }
    };
    let resolved_engine = options
        .engine_current
        .as_deref()
        .map(engine_current::load)
        .transpose()?;
    if let Some(engine) = resolved_engine.as_ref() {
        mixed_english::initialize_from_paths(&engine.english_tokens, &engine.english_associations)?;
        ascii_adjacency::initialize_from_path(&engine.ascii_adjacency)?;
        world_names::initialize_from_path(&engine.world_names)?;
        if let Some(classics_path) = engine.classics.as_deref() {
            classics::initialize_from_path(classics_path)?;
        }
    }
    let spoken_collocations_override = options.spoken_collocations_experiment.clone().or_else(|| {
        options
            .endpoint_scope
            .as_ref()
            .and_then(|_| std::env::var_os("CNIME_TEST_SPOKEN_COLLOCATIONS_PATH"))
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
    });
    let spoken_collocations_path = spoken_collocations_override.as_deref().or_else(|| {
        resolved_engine
            .as_ref()
            .and_then(|engine| engine.spoken_collocations.as_deref())
    });
    if let Some(spoken_path) = spoken_collocations_path {
        spoken_collocations::initialize_from_path(spoken_path)?;
    }
    trace_startup("validated-assets");
    if let Some(path) = resolved_engine
        .as_ref()
        .and_then(|engine| engine.lattice_lm.as_deref())
    {
        let lm = Arc::new(ime_lexicon::hybrid_lm::HybridLanguageModel::open(path)?);
        let bytes = lm.file_bytes();
        LATTICE_LM
            .set(lm)
            .map_err(|_| "lattice language model already initialized")?;
        println!("lattice_lm={} bytes={bytes} activation=validated-generation", path.display());
    }
    let neural_paths = match options.primary_neural_experiment.as_deref() {
        Some(directory) => Some((
            directory.join("primary-neural.onnx"),
            directory.join("primary-neural-vocab.json"),
            "scoped-experiment",
        )),
        None => resolved_engine
            .as_ref()
            .and_then(|engine| engine.primary_neural.as_ref())
            .map(|neural| {
                (
                    neural.model.clone(),
                    neural.vocabulary.clone(),
                    "validated-generation",
                )
            }),
    };
    if let Some((model_path, vocabulary_path, activation)) = neural_paths {
        let runtime = &resolved_engine
            .as_ref()
            .ok_or("the neural language model needs the engine's ONNX Runtime")?
            .onnx_runtime;
        let threads = options
            .primary_neural_threads
            .or_else(|| {
                options
                    .endpoint_scope
                    .as_ref()
                    .and_then(|_| std::env::var("CNIME_TEST_NEURAL_THREADS").ok())
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or_else(|| ime_model_ort::recommended_desktop_threads(&model_path));
        match ime_model_ort::NeuralLanguageModel::load(
            runtime,
            &model_path,
            &vocabulary_path,
            threads,
        ) {
            Ok(model) => {
                let is_large = model.is_large_tier();
                PRIMARY_NEURAL
                    .set(Mutex::new(model))
                    .map_err(|_| "primary neural model already initialized")?;
                PRIMARY_NEURAL_IS_LARGE.store(is_large, std::sync::atomic::Ordering::Relaxed);
                // Production follows the user's enhanced-model preference per request.
                let forced = options.primary_neural_experiment.is_some()
                    || (options.endpoint_scope.is_some()
                        && std::env::var_os("CNIME_TEST_ENHANCED_MODEL").is_some());
                PRIMARY_NEURAL_FORCED.store(forced, std::sync::atomic::Ordering::Relaxed);
                if !options.validate_engine_current {
                    p2p_host_bridge::spawn_primary_neural_benchmark();
                }
                println!(
                    "primary_neural={} activation={activation} enabled={} threads={threads}",
                    model_path.display(),
                    if forced { "forced" } else { "preference" }
                );
            }
            Err(error) if options.primary_neural_experiment.is_some() => {
                return Err(error.into());
            }
            Err(error) => {
                println!("primary_neural_error={error} activation={activation}");
            }
        }
    }
    trace_startup("primary-language");
    let abbreviation_lexicon = resolved_engine
        .as_ref()
        .and_then(|engine| engine.abbreviation_lexicon.as_deref())
        .map(|path| Lexicon::open(path).map(Arc::new))
        .transpose()?;
    trace_startup("abbreviation-lexicon");
    if options.validate_engine_current {
        let resolved = resolved_engine
            .as_ref()
            .ok_or("--validate-engine-current requires --engine-current")?;
        println!(
            "status=passed generation={} lexicon={} abbreviation_lexicon={} runtime={} lattice_lm={} primary_neural={} nextword=retired",
            resolved.generation_id,
            resolved.lexicon.display(),
            resolved
                .abbreviation_lexicon
                .as_deref()
                .map_or_else(|| "none".to_owned(), |path| path.display().to_string()),
            resolved.onnx_runtime.display(),
            resolved
                .lattice_lm
                .as_deref()
                .map_or_else(|| "none".to_owned(), |path| path.display().to_string()),
            resolved
                .primary_neural
                .as_ref()
                .map_or_else(|| "none".to_owned(), |neural| neural.model.display().to_string()),
        );
        return Ok(());
    }
    let (personalization, crdt_v3_bridge) = match options
        .user_data_store
        .as_deref()
        .map(|path| {
            PersonalizationState::open_configured_with_crdt_v3(
                path,
                options.personalization_learning,
                options.daily_use_log.as_deref(),
            )
        })
        .transpose()?
    {
        Some((state, bridge)) => (Some(Arc::new(state)), Some(bridge)),
        None => (None, None),
    };
    let input_config = options
        .input_config
        .as_deref()
        .map(InputConfigStore::open)
        .transpose()?
        .map(|mut store| {
            if store.recovered_corruption() {
                eprintln!("input configuration was corrupt and has been quarantined");
            }
            if options.endpoint_scope.is_none() || store.has_preferences() {
                store.enable_runtime();
            }
            Arc::new(Mutex::new(store))
        });
    {
        let data_dir = options
            .input_config
            .as_deref()
            .and_then(|p| p.parent());
        let diag_enabled = input_config.as_ref().is_some_and(|store| {
            store
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .document()
                .preferences
                .privacy
                .diagnostic_log
        });
        diag_log::init(data_dir, diag_enabled);
    }
    let engine_generation = resolved_engine
        .as_ref()
        .map(|engine| engine.generation_id.clone());
    let engine_generation_id = resolved_engine
        .as_ref()
        .map(|engine| engine.generation_id_bytes);
    let mut lexicon = resolved_engine
        .as_ref()
        .map(|engine| Lexicon::open(&engine.lexicon).map(Arc::new))
        .transpose()?;
    if let Some(lexicon) = lexicon.as_mut() {
        let rule = standalone_characters::DEFAULT_STANDALONE_TERMS;
        let reach = standalone_characters::STANDALONE_REACH;
        let characters = standalone_characters::characters(&rule);
        println!(
            "standalone_terms=on minimum_change={} increase_cap={} edges={} results={} reach={reach} characters={}",
            rule.minimum_change,
            rule.increase_cap,
            rule.edges,
            rule.results,
            characters.len()
        );
        Arc::get_mut(lexicon)
            .ok_or("the system lexicon is already shared")?
            .set_standalone_extension(Some(ime_lexicon::StandaloneExtension {
                characters,
                reach,
                edges: rule.edges,
                results: rule.results,
            }));
    }
    trace_startup("system-lexicon");
    REPEATED_KEY_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_REPEATED_KEY_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    EXACT_POOLS.store(
        options.endpoint_scope.is_some() && std::env::var_os("CNIME_TEST_EXACT_POOLS").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    TRAILING_SPACE_BOUNDARY.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_TRAILING_SPACE_BOUNDARY").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ENTRY_IDENTITY.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_ENTRY_IDENTITY").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ENTRY_HOLDS.store(
        options.endpoint_scope.is_some() && std::env::var_os("CNIME_TEST_ENTRY_HOLDS").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ENTRY_SCORE.store(
        options.endpoint_scope.is_some() && std::env::var_os("CNIME_TEST_ENTRY_SCORE").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ENTRY_YIELD_RULE_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_ENTRY_YIELD_RULE_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    DECODER_ENTRY_SYLLABLES.store(
        if options.endpoint_scope.is_none() {
            DECODER_ENTRY_MINIMUM_SYLLABLES
        } else if std::env::var_os("CNIME_TEST_DECODER_ENTRY_OFF").is_some() {
            0
        } else if std::env::var_os("CNIME_TEST_DECODER_ENTRY3").is_some() {
            3
        } else {
            DECODER_ENTRY_MINIMUM_SYLLABLES
        },
        std::sync::atomic::Ordering::Relaxed,
    );
    VOWEL_REWRITE.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_VOWEL_REWRITE").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    OWN_TERM_SPANS.store(
        options
            .endpoint_scope
            .as_ref()
            .and_then(|_| std::env::var("CNIME_TEST_OWN_TERM_SPANS").ok())
            .and_then(|mode| mode.parse::<u8>().ok())
            .filter(|mode| *mode <= 5)
            .unwrap_or(5),
        std::sync::atomic::Ordering::Relaxed,
    );
    RESPLIT_PREDICTIONS.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_RESPLIT_PREDICTIONS").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ABBREVIATION_HOMEPAGE.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_ABBREVIATION_HOMEPAGE").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    ABBREVIATION_ORDER_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_ABBREVIATION_ORDER_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    TYPO_TRACE.store(
        options.endpoint_scope.is_some() && std::env::var_os("CNIME_TEST_TYPO_TRACE").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    TYPO_REPAIR_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_TYPO_REPAIR_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    SUBWORD_LEARNING_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SUBWORD_LEARNING_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    COMPLETION_CONTEXT_ORDER_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_COMPLETION_CONTEXT_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    mixed_abbreviation::MIXED_ABBREVIATION_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_MIXED_ABBREVIATION_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    SOFT_TYPO_REPAIR_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SOFT_TYPO_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    world_names::WORLD_NAMES_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_WORLD_NAMES_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    world_names::WORLD_NAMES_TOP1_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_WORLD_NAMES_TOP1_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    classics::CLASSICS_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_CLASSICS_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    spoken_collocations::SPOKEN_COLLOCATIONS_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SPOKEN_COLLOCATIONS_OFF")
                .is_some_and(|v| !v.is_empty() && v != "0"),
        std::sync::atomic::Ordering::Relaxed,
    );
    spoken_collocations::SPOKEN_RECALL_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SPOKEN_RECALL_OFF")
                .is_some_and(|v| !v.is_empty() && v != "0"),
        std::sync::atomic::Ordering::Relaxed,
    );
    SERVED_PREFIX_WORDS_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SERVED_PREFIX_WORDS_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    CHAT_CARRY_OFF.store(
        options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_CHAT_CARRY_OFF").is_some(),
        std::sync::atomic::Ordering::Relaxed,
    );
    let test_nw_millis = options
        .endpoint_scope
        .as_ref()
        .and_then(|_| std::env::var("CNIME_TEST_NEURAL_WEIGHT").ok())
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|w| w.is_finite() && *w > 0.0 && *w <= 10.0)
        .map_or(0, |w| (w * 1000.0).round() as u32);
    ime_desktop_engine::pipeline::TEST_NEURAL_WEIGHT_MILLIS
        .store(test_nw_millis, std::sync::atomic::Ordering::Relaxed);
    let test_pm_p1 = options
        .endpoint_scope
        .as_ref()
        .and_then(|_| std::env::var("CNIME_TEST_PROMOTION_MARGIN").ok())
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|m| m.is_finite() && *m >= 0.0 && *m <= 10.0)
        .map_or(0, |m| (m * 1000.0).round() as u32 + 1);
    ime_desktop_engine::pipeline::TEST_PROMOTION_MARGIN_MILLIS_PLUS1
        .store(test_pm_p1, std::sync::atomic::Ordering::Relaxed);
    let test_top_k = options
        .endpoint_scope
        .as_ref()
        .and_then(|_| std::env::var("CNIME_TEST_NEURAL_TOP_K").ok())
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|&k| (1..=16).contains(&k))
        .unwrap_or(0);
    ime_desktop_engine::pipeline::TEST_NEURAL_TOP_K
        .store(test_top_k, std::sync::atomic::Ordering::Relaxed);
    if let Some(lexicon) = lexicon.as_mut()
        && let Some(lexicon) = Arc::get_mut(lexicon)
        && !(options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_SENTENCE_TRANSITIONS_OFF").is_some())
        && let Some(lm) = LATTICE_LM.get()
    {
        lexicon.set_word_transition_model(
            Arc::clone(lm) as Arc<dyn ime_lexicon::WordTransitionModel>,
        );
    }
    let mut supported_capabilities = CAPABILITY_HEALTH;
    if lexicon.is_some() && engine_generation_id.is_some() {
        supported_capabilities |= CAPABILITY_DECODE
            | CAPABILITY_PARTIAL_DECODE_CANDIDATES
            | CAPABILITY_CONTEXT_SESSION
            | ime_ipc_protocol::CAPABILITY_DOCUMENT_RIGHT_CONTEXT
            | CAPABILITY_NEXT_WORD
            | CAPABILITY_CANDIDATE_SUBTITLE;
    }
    if personalization.is_some() {
        supported_capabilities |= CAPABILITY_CANDIDATE_FEEDBACK;
    }
    if options.persistent {
        trace_startup("before-listeners");
        supported_capabilities |= CAPABILITY_SHUTDOWN;
        return run_persistent(
            options,
            PersistentRuntime {
                lexicon,
                abbreviation_lexicon,
                personalization,
                crdt_v3_bridge,
                input_config,
                supported_capabilities,
                engine_generation,
                engine_generation_id,
            },
        );
    }
    let mut server = create_data_server(options.endpoint_scope.as_deref(), true)?;
    println!(
        "ready pipe={} session={} connections={} expected_client_pid={} capabilities={} engine_generation={}",
        server.endpoint().pipe_name,
        server.endpoint().session_id,
        options.connections,
        options
            .expected_client_pid
            .map_or_else(|| "any".to_owned(), |pid| pid.to_string()),
        supported_capabilities,
        engine_generation.as_deref().unwrap_or("none"),
    );

    let dialogue_memory = Mutex::new(context_session::RecentDialogueMemory::default());
    let mut connection_index = 0_u32;
    while connection_index < options.connections {
        let client = server.accept(options.accept_timeout)?;
        let hello_frame = server.read_frame(options.io_timeout)?;
        if hello_frame.header.kind != MessageKind::Hello
            || hello_frame.header.session_nonce != 0
            || hello_frame.header.request_id != 0
            || hello_frame.header.context_id != 0
            || hello_frame.header.generation != 0
        {
            return Err("invalid Hello frame header".into());
        }
        let hello = Hello::decode(&hello_frame.payload)?;
        if hello.process_id != client.process_id || hello.session_id != client.session_id {
            return Err("Hello identity does not match kernel pipe identity".into());
        }
        if options
            .expected_client_pid
            .is_some_and(|expected| client.process_id != expected)
        {
            println!(
                "ignored pid={} expected_client_pid={}",
                client.process_id,
                options.expected_client_pid.unwrap_or_default()
            );
            server.disconnect()?;
            continue;
        }

        let nonce = random_session_nonce()?;
        let selected_minor = hello_frame.header.protocol_minor;
        let negotiated_max = hello.max_frame_bytes.min(MAX_FRAME_BYTES as u32);
        let session_capabilities = capabilities_for_minor(supported_capabilities, selected_minor);
        let ack = HelloAck {
            status: 0,
            selected_minor,
            max_frame_bytes: negotiated_max,
            capabilities: hello.capabilities & session_capabilities,
            session_nonce: nonce,
            // SAFETY: this Win32 function has no pointer preconditions.
            process_id: unsafe { GetCurrentProcessId() },
            session_id: server.endpoint().session_id,
            build_id: HOST_BUILD_ID,
            engine_generation_id,
        };
        let ack_frame = Frame::new_with_minor(
            selected_minor,
            MessageKind::HelloAck,
            ack.encode_for_minor(selected_minor)?,
            nonce,
            0,
            0,
            0,
        )?;
        server.write_frame(&ack_frame, options.io_timeout)?;
        let negotiated_capabilities = ack.capabilities;

        let mut sequence = RequestSequence::new_with_minor(nonce, selected_minor)?;
        let mut decoder = IncrementalDecoder::default();
        let mut context_sessions = ContextSessionStore::default();
        let mut health_count = 0_u32;
        let mut decode_count = 0_u32;
        loop {
            let frame = server.read_frame(options.io_timeout)?;
            sequence.accept(&frame.header)?;
            match frame.header.kind {
                MessageKind::Health => {
                    let health = Health::decode(&frame.payload)?;
                    let response = Frame::new_with_minor(
                        selected_minor,
                        MessageKind::HealthAck,
                        health.encode().to_vec(),
                        nonce,
                        frame.header.request_id,
                        frame.header.context_id,
                        frame.header.generation,
                    )?;
                    server.write_frame(&response, options.io_timeout)?;
                    health_count = health_count.saturating_add(1);
                }
                MessageKind::RankRequest => {
                    return Err("legacy rank request is retired".into());
                }
                MessageKind::DecodeRequest if negotiated_capabilities & CAPABILITY_DECODE != 0 => {
                    let lexicon = lexicon
                        .as_deref()
                        .ok_or("decode capability was negotiated without a lexicon")?;
                    let generation = engine_generation_id
                        .ok_or("decode capability was negotiated without a generation")?;
                    let context_view = context_sessions.view(frame.header.context_id);
                    let response = process_decode_request(
                        &frame,
                        nonce,
                        selected_minor,
                        lexicon,
                        abbreviation_lexicon.as_deref(),
                        &mut decoder,
                        DecodeModels {
                            engine_generation_id: generation,
                            personalization: personalization.as_deref(),
                            context_session: context_view.as_ref(),
                            dialogue_memory: Some(&dialogue_memory),
                        },
                    )?;
                    server.write_frame(&response, options.io_timeout)?;
                    decode_count = decode_count.saturating_add(1);
                }
                MessageKind::ContextSnapshotUpdate
                    if negotiated_capabilities & CAPABILITY_CONTEXT_SESSION != 0 =>
                {
                    process_context_snapshot_update(
                        &frame,
                        &mut context_sessions,
                        Some(&dialogue_memory),
                    )?;
                }
                MessageKind::CandidateFeedbackRequest
                    if negotiated_capabilities & CAPABILITY_CANDIDATE_FEEDBACK != 0 =>
                {
                    let response = handle_candidate_feedback_frame(
                        &frame,
                        nonce,
                        selected_minor,
                        &context_sessions,
                        Some(&dialogue_memory),
                        personalization.as_deref(),
                    )?;
                    server.write_frame(&response, options.io_timeout)?;
                }
                MessageKind::NextWordRequest
                    if negotiated_capabilities & CAPABILITY_NEXT_WORD != 0 =>
                {
                    let response = handle_next_word_frame(
                        &frame,
                        nonce,
                        selected_minor,
                        &context_sessions,
                        personalization.as_deref(),
                    )?;
                    server.write_frame(&response, options.io_timeout)?;
                }
                MessageKind::Cancel if frame.payload.is_empty() => break,
                _ => return Err("unexpected post-handshake message".into()),
            }
        }
        server.disconnect()?;
        println!(
            "connection={} client_pid={} health={} rank=0 decode={} status=passed",
            connection_index + 1,
            client.process_id,
            health_count,
            decode_count,
        );
        connection_index = connection_index.saturating_add(1);
    }
    println!("status=passed");
    Ok(())
}

struct PersistentRuntime {
    lexicon: Option<Arc<Lexicon>>,
    abbreviation_lexicon: Option<Arc<Lexicon>>,
    personalization: Option<Arc<PersonalizationState>>,
    crdt_v3_bridge: Option<Arc<user_data_store::CrdtV3SyncBridge>>,
    input_config: Option<Arc<Mutex<InputConfigStore>>>,
    supported_capabilities: u64,
    engine_generation: Option<String>,
    engine_generation_id: Option<[u8; 32]>,
}

fn run_persistent(options: Options, runtime: PersistentRuntime) -> Result<(), Box<dyn Error>> {
    let PersistentRuntime {
        lexicon,
        abbreviation_lexicon,
        personalization,
        crdt_v3_bridge,
        input_config,
        supported_capabilities,
        engine_generation,
        engine_generation_id,
    } = runtime;
    // Accepting clients and executing the engine are separate concerns. Connections stay
    // available at the transport layer while expensive Decode work remains bounded, matching the
    // proven broker pattern used by mature Windows IMEs.
    let decode_gate = Arc::new(Mutex::new(()));
    let shutting_down = Arc::new(AtomicBool::new(false));
    let mut frontend_registry = status_bar::FrontendRegistry::default();
    let desktop_surface = options.endpoint_scope.is_none();
    let enable_hosted_candidate_ui = desktop_surface
        || (options.endpoint_scope.is_some()
            && std::env::var_os("CNIME_TEST_HOSTED_CANDIDATE_UI").is_some());
    let mut hosted_candidate_handle = None;
    let hosted_candidate_hub = if enable_hosted_candidate_ui {
        let hub = candidate_window::HostedCandidateHub::new(
            options.engine_current.clone(),
            input_config.clone(),
        );
        match candidate_window::HostedCandidateHandle::start(hub.clone()) {
            Ok(handle) => {
                hosted_candidate_handle = Some(handle);
                Some(hub)
            }
            Err(error) => {
                eprintln!("hosted candidate UI unavailable; falling back: {error}");
                diag_log::log_warn(
                    "lifecycle",
                    "hosted_candidate_ui_start_failed",
                    &format!("err={error}"),
                );
                None
            }
        }
    } else {
        None
    };
    let sensitive_tracker = Arc::new(WindowsSensitiveFocusTracker::new_production());
    let mut sensitive_watchdog: Option<JoinHandle<()>> = None;
    let mut phone_link: Option<Arc<p2p_host_bridge::P2pSwitch>> = None;
    if desktop_surface && let Some(store) = &input_config {
        let directory = options
            .input_config
            .as_ref()
            .and_then(|p| p.parent())
            .unwrap_or(std::path::Path::new("."))
            .to_owned();
        if let Some(lua_ext) = p2p_host_bridge::HostLuaExtension::load_if_present(&directory) {
            *HOST_LUA_EXTENSION
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(lua_ext);
        }
        let p2p_bind = std::env::var("CNIME_P2P_BIND_ADDR")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or_else(|| {
                std::net::SocketAddr::from((
                    std::net::Ipv6Addr::UNSPECIFIED,
                    p2p_host_bridge::DEFAULT_P2P_PORT,
                ))
            });
        if let Some(ref p_state) = personalization {
            if let Ok(Some(blob)) = p2p_credentials_store::load_credentials(&directory.join("p2p-credentials.dpapi")) {
                p_state.set_node_id(ime_user_data::derive_node_id(&blob.device_id));
            }
        }
        let weak_tracker = Arc::downgrade(&sensitive_tracker);
        let refresh_sensitive_hook: clipboard_watcher::SensitiveRefreshHook =
            Arc::new(move || {
                if let Some(tracker) = weak_tracker.upgrade() {
                    let _ = tracker.refresh_foreground();
                }
            });
        let crdt_sync_cb: Option<p2p_host_bridge::CrdtSyncHandler> = personalization
            .as_ref()
            .zip(crdt_v3_bridge.as_ref())
            .map(|(p_state, bridge)| {
                let p_sync = Arc::clone(p_state);
                let v3_bridge = Arc::clone(bridge);
                let tracker_for_crdt = Arc::clone(&sensitive_tracker);
                Arc::new(move |req: p2p_host_bridge::CrdtSyncV3Request| {
                    if tracker_for_crdt.refresh_foreground() {
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "busy_retry_later",
                        ));
                    }
                    v3_bridge.execute(&p_sync, req)
                }) as p2p_host_bridge::CrdtSyncHandler
            });
        let node_id_cb: Option<p2p_host_bridge::NodeIdChangeHandler> =
            personalization.as_ref().map(|p_state| {
                let p_read = Arc::clone(p_state);
                let _ = HOST_USER_DATA_READER.set(Arc::new(move || p_read.snapshot()));
                let p_node = Arc::clone(p_state);
                Arc::new(move |node_id: [u8; 8]| {
                    p_node.set_node_id(node_id);
                }) as p2p_host_bridge::NodeIdChangeHandler
            });
        let lua_apply_cb: p2p_host_bridge::LuaApplyHandler =
            Arc::new(|script: &str| install_host_lua_extension(script));
        // Phone collaboration listens only while the user's switch is on (off by default): until
        // then no port is opened and no device credentials are created (docs/mobile-p2p M3).
        let switch = Arc::new(
            p2p_host_bridge::P2pSwitch::new_with_all_hooks_and_sensitive_refresh(
                directory.clone(),
                p2p_bind,
                crdt_sync_cb,
                Some(lua_apply_cb),
                node_id_cb,
                Some(refresh_sensitive_hook),
            ),
        );
        sensitive_tracker.attach_phone_link(Arc::clone(&switch));
        match sensitive_tracker.spawn_watchdog() {
            Ok(handle) => sensitive_watchdog = Some(handle),
            Err(error) => {
                diag_log::log_warn(
                    "lifecycle",
                    "sensitive_focus_watchdog_start_failed",
                    &format!("err={error}"),
                );
            }
        }
        let collab = store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .document()
            .preferences
            .collaboration;
        switch.apply_collaboration_config(collab.listen, collab.clipboard_sync, collab.port_mapping);
        phone_link = Some(Arc::clone(&switch));
        let switch_for_actions = Arc::clone(&switch);
        let store_for_actions = Arc::clone(store);
        let speed = typing_speed::TypingSpeed::open(Some(
            directory.join("stats").join("typing-speed-v1.json"),
        ));
        frontend_registry.attach_typing_speed(speed.clone());
        let settings_personalization = personalization.clone();
        let diag_directory = directory.clone();
        let hosted_ui_ready = hosted_candidate_hub.is_some();
        let actions: Arc<settings_window::ActionHandler> = Arc::new(move |action| {
            use settings_window::DataAction;
            match action {
                DataAction::UndoLearning => {
                    let restored = settings_personalization
                        .as_ref()
                        .ok_or_else(|| io::Error::other("学习存储不可用"))?
                        .undo_learning()?;
                    Ok(if restored {
                        "已撤销上次学习，手动词条保持不变"
                    } else {
                        "当前会话没有可撤销的学习记录"
                    }
                    .into())
                }
                DataAction::ClearLearning => {
                    settings_personalization
                        .as_ref()
                        .ok_or_else(|| io::Error::other("学习存储不可用"))?
                        .clear_learning()?;
                    Ok("学习记录已清空".into())
                }
                DataAction::ClearObservations => {
                    settings_personalization
                        .as_ref()
                        .and_then(|p| p.daily_use_recorder.as_ref())
                        .ok_or_else(|| io::Error::other("观察记录服务不可用"))?
                        .clear()?;
                    Ok("观察记录已清空".into())
                }
                DataAction::ExportObservations(path) => {
                    settings_personalization
                        .as_ref()
                        .and_then(|p| p.daily_use_recorder.as_ref())
                        .ok_or_else(|| io::Error::other("观察记录服务不可用"))?
                        .export_encrypted(path)?;
                    Ok("加密记录已导出".into())
                }
                DataAction::ClearTypingStats => {
                    speed.clear()?;
                    Ok("测速记录已清空".into())
                }
                DataAction::TypingStatsSummary => Ok(speed.summary().settings_line()),
                DataAction::Diagnostics => {
                    diag_log::refresh_override();
                    let config = ime_preferences_windows::current();
                    let skin_id = config.preferences.appearance.skin;
                    let skin_name = ime_preferences_windows::SKIN_NAMES
                        .get(usize::from(skin_id))
                        .copied()
                        .unwrap_or("未知");
                    let sys_dark = candidate_skin::system_dark();
                    let recent = diag_log::recent_logs_for_summary(&diag_directory, 120);
                    Ok(format!(
                        "宿主进程：{}\n配置版本：{}\n网络协议版本：v{}\n皮肤：{} ({})\n系统深色：{}\n宿主候选窗：{}\n个性化学习：{}\n观察记录：{}\n故障诊断日志开关：{}\n{}\n{}\n",
                        std::process::id(),
                        config.revision,
                        ime_p2p_quic::local_net_protocol_version(),
                        skin_name,
                        skin_id,
                        sys_dark,
                        hosted_ui_ready,
                        config.preferences.privacy.learning,
                        config.preferences.privacy.observations,
                        config.preferences.privacy.diagnostic_log,
                        switch_for_actions.status_line(),
                        recent,
                    ))
                }
                DataAction::PhoneLinkStatus => Ok(switch_for_actions.status_line()),
                DataAction::P2pCredentialsStatus => {
                    let creds_path = diag_directory.join("p2p-credentials.dpapi");
                    let status = p2p_credentials_store::inspect_credentials_status(&creds_path)?;
                    let payload = serde_json::json!({
                        "needs_repairing": status.needs_repairing(),
                        "status": status.status_slug(),
                        "message": status.message(),
                    });
                    serde_json::to_string(&payload).map_err(io::Error::other)
                }
                DataAction::ResetLegacyP2pCredentials => {
                    let creds_path = diag_directory.join("p2p-credentials.dpapi");
                    switch_for_actions.stop();
                    let reset_res = p2p_credentials_store::reset_legacy_credentials(&creds_path);
                    let collab = store_for_actions
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .document()
                        .preferences
                        .collaboration;
                    if collab.listen {
                        switch_for_actions.apply_collaboration_config(
                            collab.listen,
                            collab.clipboard_sync,
                            collab.port_mapping,
                        );
                    }
                    let reset = reset_res?;
                    Ok(format!("{{\"reset\":{reset}}}"))
                }
                DataAction::StartPhonePairing => {
                    let ticket = switch_for_actions
                        .begin_pairing_window(std::time::Duration::from_secs(120))?;
                    serde_json::to_string(&ticket).map_err(io::Error::other)
                }
                DataAction::PollPhonePairing => {
                    let state = switch_for_actions.poll_pairing_state();
                    serde_json::to_string(&state).map_err(io::Error::other)
                }
                DataAction::RespondPhonePairing { request_id, accept } => {
                    switch_for_actions.respond_pairing(request_id, accept)?;
                    Ok("{\"ok\":true}".into())
                }
                DataAction::CancelPhonePairing => {
                    switch_for_actions.cancel_pairing();
                    Ok("{\"ok\":true}".into())
                }
                DataAction::ListPairedPhones => {
                    let items = switch_for_actions.list_paired_phones()?;
                    serde_json::to_string(&items).map_err(io::Error::other)
                }
                DataAction::UnpairPhone(device_id_hex) => {
                    let removed = switch_for_actions.unpair_phone(&device_id_hex)?;
                    Ok(format!("{{\"removed\":{removed}}}"))
                }
                DataAction::HubAccountStatus => {
                    let view = switch_for_actions.hub_account_status()?;
                    serde_json::to_string(&view).map_err(io::Error::other)
                }
                DataAction::StartHubAccountLink => {
                    let view = switch_for_actions.start_hub_account_link()?;
                    serde_json::to_string(&view).map_err(io::Error::other)
                }
                DataAction::PollHubAccountLink => {
                    let view = switch_for_actions.poll_hub_account_link()?;
                    serde_json::to_string(&view).map_err(io::Error::other)
                }
                DataAction::UnlinkHubAccount => {
                    let unlinked = switch_for_actions.unlink_hub_account()?;
                    Ok(format!("{{\"unlinked\":{unlinked}}}"))
                }
                DataAction::RefreshHubDirectory => {
                    let result = switch_for_actions.request_hub_directory_refresh()?;
                    serde_json::to_string(&result).map_err(io::Error::other)
                }
                DataAction::RespondPendingLua {
                    accept,
                    expected_sha384_hex,
                } => {
                    let applied =
                        switch_for_actions.respond_pending_lua(accept, &expected_sha384_hex)?;
                    Ok(format!("{{\"applied\":{applied}}}"))
                }
            }
        });
        let hub_for_settings = hosted_candidate_hub.clone();
        let service = Arc::new(settings_window::SettingsService {
            config: Arc::clone(store),
            actions: Some(actions),
            generation: engine_generation.clone().unwrap_or_else(|| "开发版".into()),
            directory,
            // The switch takes effect at once: saving it starts or stops the listener,
            // toggles diagnostic logging, and refreshes the hosted candidate window skin.
            on_change: Some(Arc::new(move |config: &ime_preferences_windows::Configuration| {
                switch.apply_collaboration_config(
                    config.preferences.collaboration.listen,
                    config.preferences.collaboration.clipboard_sync,
                    config.preferences.collaboration.port_mapping,
                );
                diag_log::set_config_enabled(config.preferences.privacy.diagnostic_log);
                if let Some(hub) = &hub_for_settings {
                    hub.refresh_skin();
                }
            })),
        });
        frontend_registry.attach_settings(
            Arc::clone(store),
            Arc::new(move || {
                settings_window::open(Arc::clone(&service));
            }),
            Arc::new(settings_window::close_owned),
            Arc::new(settings_window::translate_message),
        );
        if let Some(hub) = hosted_candidate_hub.clone() {
            frontend_registry.attach_appearance_refresh(Arc::new(move || {
                hub.refresh_skin();
            }));
        }
    }
    let effective_capabilities = if hosted_candidate_hub.is_some() {
        supported_capabilities | CAPABILITY_HOSTED_CANDIDATE_UI
    } else {
        supported_capabilities
    };
    let mut status_bar = if desktop_surface {
        match status_bar::StatusBarHandle::start(frontend_registry.clone()) {
            Ok(handle) => Some(handle),
            Err(error) => {
                eprintln!("status bar unavailable; input remains active: {error}");
                diag_log::log_warn(
                    "lifecycle",
                    "status_bar_start_failed",
                    &format!("err={error}"),
                );
                None
            }
        }
    } else {
        None
    };
    let data_shared = Arc::new(DataEndpointShared {
        decode_gate,
        lexicon,
        abbreviation_lexicon,
        personalization,
        dialogue_memory: Arc::new(Mutex::new(context_session::RecentDialogueMemory::default())),
        hosted_candidate_hub: hosted_candidate_hub.clone(),
        phone_link: phone_link.clone(),
        sensitive_tracker: Arc::clone(&sensitive_tracker),
        shutting_down: Arc::clone(&shutting_down),
        expected_client_pid: options.expected_client_pid,
        io_timeout: options.io_timeout,
        supported_capabilities: effective_capabilities,
        endpoint_scope: options.endpoint_scope.clone(),
        engine_generation_id,
        next_connection_id: AtomicU64::new(1),
    });
    let control_endpoint = ControlEndpoint {
        io_timeout: options.io_timeout,
        endpoint_scope: options.endpoint_scope.clone(),
        engine_generation_id,
        input_config,
        frontend_registry,
        shutting_down: Arc::clone(&shutting_down),
        allow_shutdown: true,
        admit: None,
    };
    let listener = create_data_server(options.endpoint_scope.as_deref(), true)?;
    let control_listener = create_control_server(options.endpoint_scope.as_deref(), true)?;
    let control_pipe_name = control_listener.endpoint().pipe_name.clone();
    let desktop_control = control_endpoint.clone();
    let control_handle = thread::Builder::new()
        .name("cnime-host-control".to_owned())
        .spawn(move || {
            let endpoint_scope = desktop_control.endpoint_scope.clone();
            run_control_listener(
                control_listener,
                &|| create_control_server(endpoint_scope.as_deref(), false),
                &desktop_control,
            )
            .map_err(|error| error.to_string())
        })?;
    let candidate_ui_handle = if let Some(hub) = hosted_candidate_hub.clone() {
        let cui_listener = PipeServer::create_candidate_ui(options.endpoint_scope.as_deref(), true)?;
        let cui_scope = options.endpoint_scope.clone();
        let cui_shutting_down = Arc::clone(&shutting_down);
        let cui_io_timeout = options.io_timeout;
        let cui_expected_pid = options.expected_client_pid;
        Some(
            thread::Builder::new()
                .name("cnime-host-candidate-ui-pipe".to_owned())
                .spawn(move || {
                    let create = || PipeServer::create_candidate_ui(cui_scope.as_deref(), false);
                    run_candidate_ui_listener(
                        cui_listener,
                        &create,
                        &hub,
                        &cui_shutting_down,
                        cui_io_timeout,
                        cui_expected_pid,
                        engine_generation_id,
                        effective_capabilities,
                    )
                    .map_err(|error| error.to_string())
                })?,
        )
    } else {
        None
    };
    // TIPs inside AppContainers (Windows Search, Xbox Game Bar, Store apps) reach the Host only
    // through the AppContainer endpoints (docs/158). A failure there leaves desktop input intact.
    let app_container_endpoints =
        app_container::start(&options, &data_shared, &control_endpoint, effective_capabilities);
    keep_loaded_engine_resident();
    println!(
        "ready pipe={} control_pipe={} session={} mode=persistent pipe_instance_limit={} connection_model=shared-per-tip-process expected_client_pid={} capabilities={} engine_generation={} tray=disabled-rime-compatible status_bar={}",
        listener.endpoint().pipe_name,
        control_pipe_name,
        listener.endpoint().session_id,
        MAX_PIPE_INSTANCES,
        options
            .expected_client_pid
            .map_or_else(|| "any".to_owned(), |pid| pid.to_string()),
        effective_capabilities,
        engine_generation.as_deref().unwrap_or("none"),
        if status_bar.is_some() {
            "hosted"
        } else {
            "disabled"
        },
    );

    diag_log::log_info(
        "lifecycle",
        "host_ready",
        &format!(
            "gen={} hosted_ui={} status_bar={} caps=0x{:x} sys_dark={}",
            engine_generation.as_deref().unwrap_or("none"),
            hosted_candidate_hub.is_some(),
            status_bar.is_some(),
            effective_capabilities,
            candidate_skin::system_dark()
        ),
    );
    let data_scope = options.endpoint_scope.clone();
    let data_result = run_data_listener(
        &data_shared,
        listener,
        &|| create_data_server(data_scope.as_deref(), false),
        effective_capabilities,
        None,
    );

    if data_result.is_err() {
        shutting_down.store(true, Ordering::Release);
        let _wake_control =
            connect_control_client(options.endpoint_scope.as_deref(), options.io_timeout);
    }
    let control_result = control_handle
        .join()
        .map_err(|_| "control listener thread panicked".to_owned())?;
    shutting_down.store(true, Ordering::Release);
    if let Some(hub) = hosted_candidate_hub.as_ref() {
        hub.notify_shutdown();
    }
    if let Some(handle) = candidate_ui_handle {
        let _wake_cui =
            connect_candidate_ui_client(options.endpoint_scope.as_deref(), options.io_timeout);
        let _ = handle.join();
    }
    sensitive_tracker.detach_sink();
    if let Some(handle) = sensitive_watchdog {
        let _ = handle.join();
    }
    if let Some(switch) = phone_link {
        switch.stop();
    }
    app_container::stop(app_container_endpoints, &options, options.io_timeout);
    if let Some(handle) = hosted_candidate_handle.as_mut() {
        handle.stop();
    }
    if let Some(handle) = status_bar.as_mut() {
        handle.stop();
    }
    data_result?;
    control_result.map_err(Box::<dyn Error>::from)?;
    diag_log::log_info("lifecycle", "host_shutdown", "clean=true");
    diag_log::flush();
    println!("status=shutdown");
    Ok(())
}

/// What every data connection shares, whichever endpoint accepted it.
struct DataEndpointShared {
    decode_gate: Arc<Mutex<()>>,
    lexicon: Option<Arc<Lexicon>>,
    abbreviation_lexicon: Option<Arc<Lexicon>>,
    personalization: Option<Arc<PersonalizationState>>,
    dialogue_memory: Arc<Mutex<context_session::RecentDialogueMemory>>,
    hosted_candidate_hub: Option<candidate_window::HostedCandidateHub>,
    phone_link: Option<Arc<p2p_host_bridge::P2pSwitch>>,
    sensitive_tracker: Arc<WindowsSensitiveFocusTracker>,
    shutting_down: Arc<AtomicBool>,
    expected_client_pid: Option<u32>,
    io_timeout: Duration,
    supported_capabilities: u64,
    endpoint_scope: Option<String>,
    engine_generation_id: Option<[u8; 32]>,
    next_connection_id: AtomicU64,
}

/// Accepts data clients on one endpoint until shutdown. `create_instance` arms the next pipe
/// instance; `capabilities` is what this endpoint may offer, so the AppContainer endpoint can
/// withhold Shutdown; `admit` sees every client first and may turn it away. The endpoint name is
/// held throughout: the next instance exists before a connected one is handed over, and a
/// turned-away client's instance is reused.
fn run_data_listener(
    shared: &Arc<DataEndpointShared>,
    mut listener: PipeServer,
    create_instance: &dyn Fn() -> Result<PipeServer, TransportError>,
    capabilities: u64,
    admit: Option<&ClientAdmission>,
) -> Result<(), Box<dyn Error>> {
    let (finished_tx, finished_rx) = mpsc::channel::<(u64, String)>();
    let mut connections = BTreeMap::<u64, JoinHandle<()>>::new();
    let loop_result: Result<(), Box<dyn Error>> = 'data: loop {
        reap_finished_connections(&finished_rx, &mut connections, false)?;
        let client = loop {
            match listener.accept(PERSISTENT_WAIT) {
                Ok(client) => break client,
                Err(_) if shared.shutting_down.load(Ordering::Acquire) => {
                    break 'data Ok(());
                }
                Err(error) if error.is_recoverable_listener_accept_error() => {
                    eprintln!("data listener recovered transient peer disconnect: {error}");
                    listener = match create_instance() {
                        Ok(next) => next,
                        Err(err) => break 'data Err(Box::<dyn Error>::from(err)),
                    };
                }
                Err(error) => break 'data Err(Box::<dyn Error>::from(error)),
            }
        };
        if shared.shutting_down.load(Ordering::Acquire) {
            break Ok(());
        }
        if admit.is_some_and(|admit| !admit(&client)) {
            if listener.reset().is_err() {
                listener = match create_instance() {
                    Ok(next) => next,
                    Err(err) => break 'data Err(Box::<dyn Error>::from(err)),
                };
            }
            continue;
        }
        let connection_id = shared.next_connection_id.fetch_add(1, Ordering::Relaxed);
        let connected_server = listener;
        let connection = Arc::clone(shared);
        let finished_tx = finished_tx.clone();
        let handle = match thread::Builder::new()
            .name(format!("cnime-host-client-{connection_id}"))
            .spawn(move || {
                let result = serve_persistent_connection(
                    connected_server,
                    client,
                    PersistentConnectionContext {
                        connection_id,
                        expected_client_pid: connection.expected_client_pid,
                        io_timeout: connection.io_timeout,
                        supported_capabilities: connection.supported_capabilities & capabilities,
                        endpoint_scope: connection.endpoint_scope.as_deref(),
                        engine_generation_id: connection.engine_generation_id,
                        decode_gate: &connection.decode_gate,
                        lexicon: connection.lexicon.as_deref(),
                        abbreviation_lexicon: connection.abbreviation_lexicon.as_deref(),
                        personalization: connection.personalization.as_deref(),
                        dialogue_memory: Some(&connection.dialogue_memory),
                        hosted_candidate_hub: connection.hosted_candidate_hub.as_ref(),
                        phone_link: connection.phone_link.as_deref(),
                        sensitive_tracker: Some(&connection.sensitive_tracker),
                        shutting_down: &connection.shutting_down,
                    },
                );
                // A connection the Host itself ended with an error is reported at once: the
                // listener only reaps finished connections when it runs out of pipe instances,
                // so the reason a client lost its pipe used to stay out of the log (docs/143).
                // A client that simply went away is the ordinary end and stays quiet.
                let departed = result.as_ref().err().is_some_and(|error| {
                    error
                        .downcast_ref::<ime_ipc_windows::TransportError>()
                        .is_some_and(ime_ipc_windows::TransportError::is_transient_peer_disconnect)
                });
                let status = match result {
                    Ok(()) => "passed".to_owned(),
                    Err(error) => format!("failed:{error}"),
                };
                if status != "passed" && !departed {
                    println!("connection={connection_id} status={status}");
                }
                let _ = finished_tx.send((connection_id, status));
            }) {
            Ok(handle) => handle,
            Err(error) => break 'data Err(Box::<dyn Error>::from(error)),
        };
        connections.insert(connection_id, handle);
        let next_listener = loop {
            match create_instance() {
                Ok(listener) => break Some(listener),
                Err(error) if error.is_pipe_capacity_exhausted() => {
                    // This is the Windows kernel ceiling (currently 255), not the old
                    // eight-client software gate. Reap one closed client and immediately arm
                    // the next accept instead of terminating the host.
                    if let Err(err) = reap_finished_connections(&finished_rx, &mut connections, true)
                    {
                        break 'data Err(err);
                    }
                    if shared.shutting_down.load(Ordering::Acquire) {
                        break None;
                    }
                }
                Err(error) => break 'data Err(Box::<dyn Error>::from(error)),
            }
        };
        let Some(next_listener) = next_listener else {
            break Ok(());
        };
        listener = next_listener;
    };
    for (_, handle) in connections {
        let _ = handle.join();
    }
    loop_result
}

/// Which clients an endpoint serves, beyond the user and session checks of the pipe itself. The
/// AppContainer endpoints serve every client and use it to note which containers connected.
type ClientAdmission = Arc<dyn Fn(&ClientIdentity) -> bool + Send + Sync>;

/// What a control endpoint serves with. The AppContainer endpoint sets `allow_shutdown` to false.
#[derive(Clone)]
struct ControlEndpoint {
    io_timeout: Duration,
    endpoint_scope: Option<String>,
    engine_generation_id: Option<[u8; 32]>,
    input_config: Option<Arc<Mutex<InputConfigStore>>>,
    frontend_registry: status_bar::FrontendRegistry,
    shutting_down: Arc<AtomicBool>,
    allow_shutdown: bool,
    admit: Option<ClientAdmission>,
}

/// Serves the single-instance control endpoint. The one instance is disconnected and reused
/// after every client instead of being closed and created again: closing it left the name absent
/// for a moment (every 200 ms with a TIP's status updates), long enough for another process that
/// may create pipes there to take it, after which creating it again failed and control stopped
/// for good (docs/156). `create` is only the fallback for an instance that cannot be reset.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_candidate_ui_listener(
    mut listener: PipeServer,
    create: &dyn Fn() -> Result<PipeServer, TransportError>,
    hub: &candidate_window::HostedCandidateHub,
    shutting_down: &AtomicBool,
    io_timeout: Duration,
    expected_client_pid: Option<u32>,
    engine_generation_id: Option<[u8; 32]>,
    supported_capabilities: u64,
) -> Result<(), Box<dyn Error>> {
    let (finished_tx, finished_rx) = mpsc::channel::<(u64, String)>();
    let mut connections = BTreeMap::<u64, JoinHandle<()>>::new();
    let mut next_id = 1_u64;
    let loop_result: Result<(), Box<dyn Error>> = 'cui: loop {
        reap_finished_connections(&finished_rx, &mut connections, false)?;
        let client = loop {
            match listener.accept(PERSISTENT_WAIT) {
                Ok(client) => break client,
                Err(_) if shutting_down.load(Ordering::Acquire) => break 'cui Ok(()),
                Err(error) if error.is_recoverable_listener_accept_error() => {
                    listener = match create() {
                        Ok(next) => next,
                        Err(err) => break 'cui Err(Box::<dyn Error>::from(err)),
                    };
                }
                Err(error) => break 'cui Err(Box::<dyn Error>::from(error)),
            }
        };
        if shutting_down.load(Ordering::Acquire) {
            break Ok(());
        }
        let connection_id = next_id;
        next_id = next_id.saturating_add(1);
        let connected = listener;
        let hub = hub.clone();
        let finished_tx = finished_tx.clone();
        // Wait flags on this pipe use an Arc<AtomicBool>? `shutting_down` is borrowed here, so check via hub or pass Arc?
        // Actually `hub` holds `inner.shutting_down` too! So `serve_candidate_ui_connection` checks `hub` shutdown!
        let handle = match thread::Builder::new()
            .name(format!("cnime-host-cui-{connection_id}"))
            .spawn(move || {
                let result = serve_candidate_ui_connection(
                    connected,
                    client,
                    &hub,
                    io_timeout,
                    expected_client_pid,
                    engine_generation_id,
                    supported_capabilities,
                );
                let status = match result {
                    Ok(()) => "passed".to_owned(),
                    Err(error) => format!("failed:{error}"),
                };
                let _ = finished_tx.send((connection_id, status));
            }) {
            Ok(handle) => handle,
            Err(error) => break 'cui Err(Box::<dyn Error>::from(error)),
        };
        connections.insert(connection_id, handle);
        let next_listener = loop {
            match create() {
                Ok(next) => break Some(next),
                Err(error) if error.is_pipe_capacity_exhausted() => {
                    if let Err(err) = reap_finished_connections(&finished_rx, &mut connections, true)
                    {
                        break 'cui Err(err);
                    }
                    if shutting_down.load(Ordering::Acquire) {
                        break None;
                    }
                }
                Err(error) => break 'cui Err(Box::<dyn Error>::from(error)),
            }
        };
        let Some(next_listener) = next_listener else {
            break Ok(());
        };
        listener = next_listener;
    };
    for (_, handle) in connections {
        let _ = handle.join();
    }
    loop_result
}

fn serve_candidate_ui_connection(
    mut server: PipeServer,
    client: ClientIdentity,
    hub: &candidate_window::HostedCandidateHub,
    io_timeout: Duration,
    expected_client_pid: Option<u32>,
    engine_generation_id: Option<[u8; 32]>,
    supported_capabilities: u64,
) -> Result<(), Box<dyn Error>> {
    let hello_frame = server.read_frame(io_timeout)?;
    if hello_frame.header.kind != MessageKind::Hello
        || hello_frame.header.session_nonce != 0
        || hello_frame.header.request_id != 0
        || hello_frame.header.context_id != 0
        || hello_frame.header.generation != 0
    {
        return Err("invalid CandidateUi Hello frame header".into());
    }
    let hello = Hello::decode(&hello_frame.payload)?;
    if hello.process_id != client.process_id || hello.session_id != client.session_id {
        return Err("CandidateUi Hello identity does not match kernel pipe identity".into());
    }
    if expected_client_pid.is_some_and(|expected| client.process_id != expected) {
        server.disconnect()?;
        return Ok(());
    }
    let nonce = random_session_nonce()?;
    let selected_minor = hello_frame.header.protocol_minor;
    let negotiated_max = hello.max_frame_bytes.min(MAX_FRAME_BYTES as u32);
    let session_capabilities = capabilities_for_minor(supported_capabilities, selected_minor);
    let ack = HelloAck {
        status: 0,
        selected_minor,
        max_frame_bytes: negotiated_max,
        capabilities: hello.capabilities & session_capabilities,
        session_nonce: nonce,
        // SAFETY: GetCurrentProcessId has no pointer preconditions.
        process_id: unsafe { GetCurrentProcessId() },
        session_id: server.endpoint().session_id,
        build_id: HOST_BUILD_ID,
        engine_generation_id,
    };
    let ack_frame = Frame::new_with_minor(
        selected_minor,
        MessageKind::HelloAck,
        ack.encode_for_minor(selected_minor)?,
        nonce,
        0,
        0,
        0,
    )?;
    server.write_frame(&ack_frame, io_timeout)?;

    let local_stop = AtomicBool::new(false);
    let mut sequence = RequestSequence::new_with_minor(nonce, selected_minor)?;
    loop {
        let frame = match server.read_frame_until_cancelled(io_timeout, || hub.is_shutting_down()) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) if hub.is_shutting_down() => break,
            Err(error) if error.is_transient_peer_disconnect() => break,
            Err(error) => return Err(error.into()),
        };
        sequence.accept(&frame.header)?;
        match frame.header.kind {
            MessageKind::Health => {
                let health = Health::decode(&frame.payload)?;
                let response = Frame::new_with_minor(
                    selected_minor,
                    MessageKind::HealthAck,
                    health.encode().to_vec(),
                    nonce,
                    frame.header.request_id,
                    frame.header.context_id,
                    frame.header.generation,
                )?;
                server.write_frame(&response, io_timeout)?;
            }
            MessageKind::CandidateUiActionWait
                if ack.capabilities & CAPABILITY_HOSTED_CANDIDATE_UI != 0 =>
            {
                let wait = CandidateUiActionWaitPayload::decode(&frame.payload)?;
                let action = hub.wait_action(client.process_id, wait, &local_stop);
                let response = Frame::new_with_minor(
                    selected_minor,
                    MessageKind::CandidateUiAction,
                    action.encode()?,
                    nonce,
                    frame.header.request_id,
                    frame.header.context_id,
                    frame.header.generation,
                )?;
                server.write_frame(&response, io_timeout)?;
            }
            MessageKind::Cancel if frame.payload.is_empty() => break,
            _ => return Err("unexpected CandidateUi message".into()),
        }
    }
    server.disconnect()?;
    Ok(())
}

fn reap_control_connections(
    finished_rx: &mpsc::Receiver<u64>,
    connections: &mut BTreeMap<u64, JoinHandle<()>>,
    wait_for_one: bool,
) -> Result<(), Box<dyn Error>> {
    let first = if wait_for_one {
        Some(finished_rx.recv()?)
    } else {
        finished_rx.try_recv().ok()
    };
    let Some(id) = first else {
        return Ok(());
    };
    if let Some(handle) = connections.remove(&id) {
        let _ = handle.join();
    }
    while let Ok(id) = finished_rx.try_recv() {
        if let Some(handle) = connections.remove(&id) {
            let _ = handle.join();
        }
    }
    Ok(())
}

fn run_control_listener(
    mut listener: PipeServer,
    create_additional: &dyn Fn() -> Result<PipeServer, TransportError>,
    endpoint: &ControlEndpoint,
) -> Result<(), Box<dyn Error>> {
    let shutting_down = endpoint.shutting_down.as_ref();
    let (finished_tx, finished_rx) = mpsc::channel::<u64>();
    let mut connections = BTreeMap::<u64, JoinHandle<()>>::new();
    let mut next_id = 1_u64;
    let loop_result: Result<(), Box<dyn Error>> = 'ctrl: loop {
        reap_control_connections(&finished_rx, &mut connections, false)?;
        let client = loop {
            match listener.accept(PERSISTENT_WAIT) {
                Ok(client) => break client,
                Err(_) if shutting_down.load(Ordering::Acquire) => break 'ctrl Ok(()),
                Err(error) if error.is_recoverable_listener_accept_error() => {
                    eprintln!("control listener recovered transient peer disconnect: {error}");
                    listener = match create_additional() {
                        Ok(next) => next,
                        Err(err) if err.is_pipe_capacity_exhausted() => {
                            if let Err(reap_err) =
                                reap_control_connections(&finished_rx, &mut connections, true)
                            {
                                break 'ctrl Err(reap_err);
                            }
                            if shutting_down.load(Ordering::Acquire) {
                                break 'ctrl Ok(());
                            }
                            match create_additional() {
                                Ok(next) => next,
                                Err(err2) => break 'ctrl Err(Box::<dyn Error>::from(err2)),
                            }
                        }
                        Err(err) => break 'ctrl Err(Box::<dyn Error>::from(err)),
                    };
                }
                Err(error) => break 'ctrl Err(Box::<dyn Error>::from(error)),
            }
        };
        if shutting_down.load(Ordering::Acquire) {
            break Ok(());
        }
        if endpoint.admit.as_ref().is_some_and(|admit| !admit(&client)) {
            if listener.reset().is_err() {
                listener = match create_additional() {
                    Ok(next) => next,
                    Err(err) => break 'ctrl Err(Box::<dyn Error>::from(err)),
                };
            }
            continue;
        }
        let connection_id = next_id;
        next_id = next_id.saturating_add(1);
        let mut connected_server = listener;
        let conn_endpoint = endpoint.clone();
        let conn_finished_tx = finished_tx.clone();
        let handle = match thread::Builder::new()
            .name(format!("cnime-host-control-{connection_id}"))
            .spawn(move || {
                let served = serve_control_connection(
                    &mut connected_server,
                    client,
                    conn_endpoint.io_timeout,
                    ControlConnectionContext {
                        endpoint_scope: conn_endpoint.endpoint_scope.as_deref(),
                        engine_generation_id: conn_endpoint.engine_generation_id,
                        input_config: conn_endpoint.input_config.as_deref(),
                        frontend_registry: &conn_endpoint.frontend_registry,
                        shutting_down: conn_endpoint.shutting_down.as_ref(),
                        allow_shutdown: conn_endpoint.allow_shutdown,
                    },
                );
                match served {
                    Ok(true) => {
                        let _ = connect_control_client(
                            conn_endpoint.endpoint_scope.as_deref(),
                            conn_endpoint.io_timeout,
                        );
                    }
                    Ok(false) => {}
                    Err(error) => {
                        eprintln!("control connection rejected: {error}");
                    }
                }
                drop(connected_server);
                let _ = conn_finished_tx.send(connection_id);
            }) {
            Ok(handle) => handle,
            Err(error) => break 'ctrl Err(Box::<dyn Error>::from(error)),
        };
        connections.insert(connection_id, handle);
        let next_listener = loop {
            match create_additional() {
                Ok(next) => break Some(next),
                Err(error) if error.is_pipe_capacity_exhausted() => {
                    if let Err(reap_err) =
                        reap_control_connections(&finished_rx, &mut connections, true)
                    {
                        break 'ctrl Err(reap_err);
                    }
                    if shutting_down.load(Ordering::Acquire) {
                        break None;
                    }
                }
                Err(error) => break 'ctrl Err(Box::<dyn Error>::from(error)),
            }
        };
        let Some(next_listener) = next_listener else {
            break Ok(());
        };
        listener = next_listener;
    };
    for (_, handle) in connections {
        let _ = handle.join();
    }
    loop_result
}

struct ControlConnectionContext<'a> {
    endpoint_scope: Option<&'a str>,
    engine_generation_id: Option<[u8; 32]>,
    input_config: Option<&'a Mutex<InputConfigStore>>,
    frontend_registry: &'a status_bar::FrontendRegistry,
    shutting_down: &'a AtomicBool,
    allow_shutdown: bool,
}

fn serve_control_connection(
    server: &mut PipeServer,
    client: ClientIdentity,
    io_timeout: Duration,
    context: ControlConnectionContext<'_>,
) -> Result<bool, Box<dyn Error>> {
    let ControlConnectionContext {
        endpoint_scope,
        engine_generation_id,
        input_config,
        frontend_registry,
        shutting_down,
        allow_shutdown,
    } = context;
    let hello_frame = server.read_frame(io_timeout)?;
    if hello_frame.header.kind != MessageKind::Hello
        || hello_frame.header.session_nonce != 0
        || hello_frame.header.request_id != 0
        || hello_frame.header.context_id != 0
        || hello_frame.header.generation != 0
    {
        return Err("invalid control Hello frame header".into());
    }
    let hello = Hello::decode(&hello_frame.payload)?;
    if hello.process_id != client.process_id || hello.session_id != client.session_id {
        return Err("control Hello identity does not match kernel pipe identity".into());
    }

    let nonce = random_session_nonce()?;
    let selected_minor = hello_frame.header.protocol_minor;
    // An AppContainer endpoint serves a sandboxed shell's TIP, which never stops the Host.
    let control_capabilities = CAPABILITY_HEALTH
        | if allow_shutdown { CAPABILITY_SHUTDOWN } else { 0 }
        | if input_config.is_some() && selected_minor >= INPUT_CONFIG_PROTOCOL_MINOR {
            CAPABILITY_INPUT_CONFIG
        } else {
            0
        }
        | if selected_minor >= FRONTEND_STATUS_PROTOCOL_MINOR {
            CAPABILITY_FRONTEND_STATUS
        } else {
            0
        }
        | if frontend_registry.counts_typing() && selected_minor >= FRONTEND_STATUS_PROTOCOL_MINOR {
            CAPABILITY_TYPING_STATS
        } else {
            0
        };
    let ack = HelloAck {
        status: 0,
        selected_minor,
        max_frame_bytes: hello.max_frame_bytes.min(MAX_FRAME_BYTES as u32),
        capabilities: hello.capabilities & control_capabilities,
        session_nonce: nonce,
        // SAFETY: this Win32 function has no pointer preconditions.
        process_id: unsafe { GetCurrentProcessId() },
        session_id: server.endpoint().session_id,
        build_id: HOST_BUILD_ID,
        engine_generation_id,
    };
    let ack_frame = Frame::new_with_minor(
        selected_minor,
        MessageKind::HelloAck,
        ack.encode_for_minor(selected_minor)?,
        nonce,
        0,
        0,
        0,
    )?;
    server.write_frame(&ack_frame, io_timeout)?;

    let mut sequence = RequestSequence::new_with_minor(nonce, selected_minor)?;
    let frame = server.read_frame(io_timeout)?;
    sequence.accept(&frame.header)?;
    let shutdown_requested = match frame.header.kind {
        MessageKind::Health if ack.capabilities & CAPABILITY_HEALTH != 0 => {
            let health = Health::decode(&frame.payload)?;
            let response = Frame::new_with_minor(
                selected_minor,
                MessageKind::HealthAck,
                health.encode().to_vec(),
                nonce,
                frame.header.request_id,
                frame.header.context_id,
                frame.header.generation,
            )?;
            server.write_frame(&response, io_timeout)?;
            false
        }
        MessageKind::ShutdownRequest
            if ack.capabilities & CAPABILITY_SHUTDOWN != 0 && frame.payload.is_empty() =>
        {
            let response = Frame::new_with_minor(
                selected_minor,
                MessageKind::ShutdownAck,
                Vec::new(),
                nonce,
                frame.header.request_id,
                frame.header.context_id,
                frame.header.generation,
            )?;
            server.write_frame(&response, io_timeout)?;
            shutting_down.store(true, Ordering::Release);
            let _wake_listener = connect_data_client(endpoint_scope, io_timeout);
            true
        }
        MessageKind::InputConfigGet
            if ack.capabilities & CAPABILITY_INPUT_CONFIG != 0 && frame.payload.is_empty() =>
        {
            let snapshot = input_config
                .ok_or("input configuration negotiated without a store")?
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .snapshot()?;
            write_input_config_snapshot(
                server,
                selected_minor,
                nonce,
                &frame,
                snapshot,
                io_timeout,
            )?;
            false
        }
        MessageKind::InputConfigUpdate if ack.capabilities & CAPABILITY_INPUT_CONFIG != 0 => {
            let command = InputConfigCommand::decode(&frame.payload)?;
            let mut store = input_config
                .ok_or("input configuration negotiated without a store")?
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let snapshot = if command.field == ime_ipc_protocol::InputConfigField::Mode {
                if let Some(app) = settings_client_application(client.process_id) {
                    store.remember_application_mode(app, command.enabled)?
                } else {
                    store.snapshot()?
                }
            } else {
                store.apply(command)?
            };
            drop(store);
            write_input_config_snapshot(
                server,
                selected_minor,
                nonce,
                &frame,
                snapshot,
                io_timeout,
            )?;
            false
        }
        MessageKind::FrontendStatusUpdate if ack.capabilities & CAPABILITY_FRONTEND_STATUS != 0 => {
            let (status, typing) = if ack.capabilities & CAPABILITY_TYPING_STATS != 0 {
                FrontendStatusPayload::decode_with_typing(&frame.payload)?
            } else {
                (FrontendStatusPayload::decode(&frame.payload)?, None)
            };
            let command = frontend_registry
                .apply_status_with_typing(client.process_id, status, typing)
                .map_err(std::io::Error::other)?;
            write_frontend_command(
                server,
                selected_minor,
                nonce,
                &frame,
                command,
                io_timeout,
            )?;
            false
        }
        _ => return Err("non-management message on control endpoint".into()),
    };
    // DisconnectNamedPipe discards unread response bytes. Wait briefly for the one-shot control
    // client to consume the response and close its end before disconnecting.
    let _ = server.read_frame(io_timeout.min(Duration::from_millis(15)));
    server.disconnect()?;
    Ok(shutdown_requested)
}

fn settings_client_application(process_id: u32) -> Option<String> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process_id) }.ok()?;
    let mut text = vec![0_u16; 32_768];
    let mut length = text.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(text.as_mut_ptr()),
            &raw mut length,
        )
    };
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(process) };
    result.ok()?;
    std::path::Path::new(&String::from_utf16_lossy(&text[..length as usize]))
        .file_name()
        .map(|name| name.to_string_lossy().to_lowercase())
}

fn write_frontend_command(
    server: &mut PipeServer,
    protocol_minor: u16,
    nonce: u64,
    request: &Frame,
    command: FrontendCommandPayload,
    io_timeout: Duration,
) -> Result<(), Box<dyn Error>> {
    let response = Frame::new_with_minor(
        protocol_minor,
        MessageKind::FrontendCommand,
        command.encode()?.to_vec(),
        nonce,
        request.header.request_id,
        request.header.context_id,
        request.header.generation,
    )?;
    server.write_frame(&response, io_timeout)?;
    Ok(())
}

fn write_input_config_snapshot(
    server: &mut PipeServer,
    protocol_minor: u16,
    nonce: u64,
    request: &Frame,
    snapshot: InputConfigSnapshot,
    io_timeout: Duration,
) -> Result<(), Box<dyn Error>> {
    let response = Frame::new_with_minor(
        protocol_minor,
        MessageKind::InputConfigSnapshot,
        snapshot.encode_for_minor(protocol_minor)?.to_vec(),
        nonce,
        request.header.request_id,
        request.header.context_id,
        request.header.generation,
    )?;
    server.write_frame(&response, io_timeout)?;
    Ok(())
}

fn reap_finished_connections(
    finished_rx: &mpsc::Receiver<(u64, String)>,
    connections: &mut BTreeMap<u64, JoinHandle<()>>,
    wait_for_one: bool,
) -> Result<(), Box<dyn Error>> {
    let first = if wait_for_one {
        Some(finished_rx.recv()?)
    } else {
        finished_rx.try_recv().ok()
    };
    let Some((connection_id, status)) = first else {
        return Ok(());
    };
    finish_connection(connection_id, status, connections);
    while let Ok((connection_id, status)) = finished_rx.try_recv() {
        finish_connection(connection_id, status, connections);
    }
    Ok(())
}

fn finish_connection(
    connection_id: u64,
    status: String,
    connections: &mut BTreeMap<u64, JoinHandle<()>>,
) {
    if let Some(handle) = connections.remove(&connection_id) {
        let joined = handle.join().is_ok();
        println!("connection={connection_id} status={status} joined={joined}");
    }
}

struct PersistentConnectionContext<'a> {
    connection_id: u64,
    expected_client_pid: Option<u32>,
    io_timeout: Duration,
    supported_capabilities: u64,
    endpoint_scope: Option<&'a str>,
    engine_generation_id: Option<[u8; 32]>,
    decode_gate: &'a Mutex<()>,
    lexicon: Option<&'a Lexicon>,
    abbreviation_lexicon: Option<&'a Lexicon>,
    personalization: Option<&'a PersonalizationState>,
    dialogue_memory: Option<&'a Mutex<context_session::RecentDialogueMemory>>,
    hosted_candidate_hub: Option<&'a candidate_window::HostedCandidateHub>,
    phone_link: Option<&'a p2p_host_bridge::P2pSwitch>,
    sensitive_tracker: Option<&'a WindowsSensitiveFocusTracker>,
    shutting_down: &'a AtomicBool,
}

struct CandidateDisconnectGuard<'a> {
    client_pid: u32,
    connection_id: u64,
    hub: Option<&'a candidate_window::HostedCandidateHub>,
}

impl Drop for CandidateDisconnectGuard<'_> {
    fn drop(&mut self) {
        if let Some(hub) = self.hub {
            hub.client_disconnected(self.client_pid, self.connection_id);
        }
    }
}

fn serve_persistent_connection(
    mut server: PipeServer,
    client: ClientIdentity,
    context: PersistentConnectionContext<'_>,
) -> Result<(), Box<dyn Error>> {
    let PersistentConnectionContext {
        connection_id,
        expected_client_pid,
        io_timeout,
        supported_capabilities,
        endpoint_scope,
        engine_generation_id,
        decode_gate,
        lexicon,
        abbreviation_lexicon,
        personalization,
        dialogue_memory,
        hosted_candidate_hub,
        phone_link,
        sensitive_tracker,
        shutting_down,
    } = context;
    let _ = phone_link;
    let _sensitive_disconnect = SensitiveConnectionCleanupGuard {
        connection_id,
        tracker: sensitive_tracker,
    };
    let _candidate_disconnect = CandidateDisconnectGuard {
        client_pid: client.process_id,
        connection_id,
        hub: hosted_candidate_hub,
    };
    let hello_frame = server.read_frame(io_timeout)?;
    if hello_frame.header.kind != MessageKind::Hello
        || hello_frame.header.session_nonce != 0
        || hello_frame.header.request_id != 0
        || hello_frame.header.context_id != 0
        || hello_frame.header.generation != 0
    {
        return Err("invalid Hello frame header".into());
    }
    let hello = Hello::decode(&hello_frame.payload)?;
    if hello.process_id != client.process_id || hello.session_id != client.session_id {
        return Err("Hello identity does not match kernel pipe identity".into());
    }
    if expected_client_pid.is_some_and(|expected| client.process_id != expected) {
        server.disconnect()?;
        return Ok(());
    }

    let nonce = random_session_nonce()?;
    let selected_minor = hello_frame.header.protocol_minor;
    let negotiated_max = hello.max_frame_bytes.min(MAX_FRAME_BYTES as u32);
    let session_capabilities = capabilities_for_minor(supported_capabilities, selected_minor);
    let ack = HelloAck {
        status: 0,
        selected_minor,
        max_frame_bytes: negotiated_max,
        capabilities: hello.capabilities & session_capabilities,
        session_nonce: nonce,
        // SAFETY: this Win32 function has no pointer preconditions.
        process_id: unsafe { GetCurrentProcessId() },
        session_id: server.endpoint().session_id,
        build_id: HOST_BUILD_ID,
        engine_generation_id,
    };
    let ack_frame = Frame::new_with_minor(
        selected_minor,
        MessageKind::HelloAck,
        ack.encode_for_minor(selected_minor)?,
        nonce,
        0,
        0,
        0,
    )?;
    server.write_frame(&ack_frame, io_timeout)?;

    let mut sequence = RequestSequence::new_with_minor(nonce, selected_minor)?;
    let mut decoder = IncrementalDecoder::default();
    let mut context_sessions = ContextSessionStore::default();
    loop {
        let frame = match server.read_frame_until_cancelled(io_timeout, || {
            shutting_down.load(Ordering::Acquire)
        }) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) if shutting_down.load(Ordering::Acquire) => break,
            Err(error) => return Err(error.into()),
        };
        sequence.accept(&frame.header)?;
        match frame.header.kind {
            MessageKind::Health => {
                let health = Health::decode(&frame.payload)?;
                let response = Frame::new_with_minor(
                    selected_minor,
                    MessageKind::HealthAck,
                    health.encode().to_vec(),
                    nonce,
                    frame.header.request_id,
                    frame.header.context_id,
                    frame.header.generation,
                )?;
                server.write_frame(&response, io_timeout)?;
            }
            MessageKind::RankRequest => {
                return Err("legacy rank request is retired".into());
            }
            MessageKind::DecodeRequest if ack.capabilities & CAPABILITY_DECODE != 0 => {
                let lexicon =
                    lexicon.ok_or("decode capability was negotiated without a lexicon")?;
                let generation = engine_generation_id
                    .ok_or("decode capability was negotiated without a generation")?;
                let context_view = context_sessions.view(frame.header.context_id);
                if let Some(tracker) = sensitive_tracker {
                    let sensitive = context_view
                        .as_ref()
                        .is_some_and(|view| view.source == ContextSnapshotSource::SensitiveBaseOnly);
                    let _ = tracker.observe_context_activity(
                        connection_id,
                        client.process_id,
                        frame.header.context_id,
                        sensitive,
                    );
                }
                let gate = decode_gate
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let response = process_decode_request(
                    &frame,
                    nonce,
                    selected_minor,
                    lexicon,
                    abbreviation_lexicon,
                    &mut decoder,
                    DecodeModels {
                        engine_generation_id: generation,
                        personalization,
                        context_session: context_view.as_ref(),
                        dialogue_memory,
                    },
                )?;
                drop(gate);
                server.write_frame(&response, io_timeout)?;
            }
            MessageKind::ContextSnapshotUpdate
                if ack.capabilities & CAPABILITY_CONTEXT_SESSION != 0 =>
            {
                process_context_snapshot_update(&frame, &mut context_sessions, dialogue_memory)?;
                if let Some(tracker) = sensitive_tracker {
                    let sensitive = is_sensitive_context(&context_sessions, frame.header.context_id);
                    let _ = tracker.observe_context_activity(
                        connection_id,
                        client.process_id,
                        frame.header.context_id,
                        sensitive,
                    );
                }
            }
            MessageKind::CandidateFeedbackRequest
                if ack.capabilities & CAPABILITY_CANDIDATE_FEEDBACK != 0 =>
            {
                let response = handle_candidate_feedback_frame(
                    &frame,
                    nonce,
                    selected_minor,
                    &context_sessions,
                    dialogue_memory,
                    personalization,
                )?;
                server.write_frame(&response, io_timeout)?;
            }
            MessageKind::NextWordRequest if ack.capabilities & CAPABILITY_NEXT_WORD != 0 => {
                let response = handle_next_word_frame(
                    &frame,
                    nonce,
                    selected_minor,
                    &context_sessions,
                    personalization,
                )?;
                server.write_frame(&response, io_timeout)?;
            }
            MessageKind::CandidateUiUpdate
                if ack.capabilities & CAPABILITY_HOSTED_CANDIDATE_UI != 0 =>
            {
                let update = CandidateUiUpdatePayload::decode_for_minor(&frame.payload, selected_minor)?;
                if let Some(hub) = hosted_candidate_hub {
                    hub.apply_update_for_connection(client.process_id, connection_id, update);
                }
                let ack_frame = Frame::new_with_minor(
                    selected_minor,
                    MessageKind::CandidateUiAck,
                    CandidateUiAckPayload {
                        accepted: hosted_candidate_hub.is_some(),
                    }
                    .encode(),
                    nonce,
                    frame.header.request_id,
                    frame.header.context_id,
                    frame.header.generation,
                )?;
                server.write_frame(&ack_frame, io_timeout)?;
            }
            MessageKind::ShutdownRequest
                if ack.capabilities & CAPABILITY_SHUTDOWN != 0 && frame.payload.is_empty() =>
            {
                let response = Frame::new_with_minor(
                    selected_minor,
                    MessageKind::ShutdownAck,
                    Vec::new(),
                    nonce,
                    frame.header.request_id,
                    frame.header.context_id,
                    frame.header.generation,
                )?;
                server.write_frame(&response, io_timeout)?;
                shutting_down.store(true, Ordering::Release);
                let _wake_listener = connect_data_client(endpoint_scope, io_timeout);
                let _wake_control = connect_control_client(endpoint_scope, io_timeout);
                break;
            }
            MessageKind::Cancel if frame.payload.is_empty() => break,
            _ => return Err("unexpected post-handshake message".into()),
        }
    }
    server.disconnect()?;
    Ok(())
}

fn shutdown_existing(options: &Options) -> Result<(), Box<dyn Error>> {
    match shutdown_existing_via(options, true) {
        Ok(()) => Ok(()),
        Err(control_error) => {
            eprintln!("control shutdown unavailable, trying legacy data endpoint: {control_error}");
            shutdown_existing_via(options, false)
        }
    }
}

fn shutdown_existing_via(
    options: &Options,
    use_control_endpoint: bool,
) -> Result<(), Box<dyn Error>> {
    let mut failures = Vec::new();
    for protocol_minor in (MIN_COMPATIBLE_PROTOCOL_MINOR..=PROTOCOL_MINOR).rev() {
        match shutdown_existing_at_minor(options, use_control_endpoint, protocol_minor) {
            Ok(()) => return Ok(()),
            Err(error) => failures.push(format!("minor={protocol_minor}:{error}")),
        }
    }
    Err(format!(
        "all compatible shutdown handshakes failed: {}",
        failures.join(", ")
    )
    .into())
}

fn shutdown_existing_at_minor(
    options: &Options,
    use_control_endpoint: bool,
    protocol_minor: u16,
) -> Result<(), Box<dyn Error>> {
    let client = if use_control_endpoint {
        connect_control_client(options.endpoint_scope.as_deref(), options.accept_timeout)?
    } else {
        connect_data_client(options.endpoint_scope.as_deref(), options.accept_timeout)?
    };
    let hello = Hello {
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        capabilities: CAPABILITY_HEALTH | CAPABILITY_SHUTDOWN,
        process_id: std::process::id(),
        session_id: client.endpoint().session_id,
        build_id: HOST_BUILD_ID,
    };
    let hello_frame = Frame::new_with_minor(
        protocol_minor,
        MessageKind::Hello,
        hello.encode()?.to_vec(),
        0,
        0,
        0,
        0,
    )?;
    client.write_frame(&hello_frame, options.io_timeout)?;
    let ack_frame = client.read_frame(options.io_timeout)?;
    if ack_frame.header.kind != MessageKind::HelloAck || ack_frame.header.request_id != 0 {
        return Err("invalid shutdown HelloAck frame header".into());
    }
    let ack = HelloAck::decode_for_minor(&ack_frame.payload, protocol_minor)?;
    if ack.status != 0
        || ack.selected_minor != protocol_minor
        || ack_frame.header.protocol_minor != ack.selected_minor
        || ack.session_nonce == 0
        || ack.session_nonce != ack_frame.header.session_nonce
        || ack.process_id != client.server().process_id
        || ack.session_id != client.endpoint().session_id
        || ack.capabilities & CAPABILITY_SHUTDOWN == 0
    {
        return Err("host did not negotiate the shutdown capability".into());
    }
    let request = Frame::new_with_minor(
        ack.selected_minor,
        MessageKind::ShutdownRequest,
        Vec::new(),
        ack.session_nonce,
        1,
        0,
        0,
    )?;
    client.write_frame(&request, options.io_timeout)?;
    let response = client.read_frame(options.io_timeout)?;
    if response.header.kind != MessageKind::ShutdownAck
        || response.header.session_nonce != ack.session_nonce
        || response.header.request_id != 1
        || response.header.context_id != 0
        || response.header.generation != 0
        || response.header.protocol_minor != ack.selected_minor
        || !response.payload.is_empty()
    {
        return Err("invalid shutdown acknowledgement".into());
    }
    println!(
        "status=shutdown_requested server_pid={} endpoint={}",
        ack.process_id,
        if use_control_endpoint {
            "control"
        } else {
            "legacy_data"
        }
    );
    Ok(())
}


fn is_sensitive_context(context_sessions: &ContextSessionStore, context_id: u64) -> bool {
    context_sessions
        .view(context_id)
        .is_some_and(|view| view.source == ContextSnapshotSource::SensitiveBaseOnly)
}

fn handle_candidate_feedback_frame(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    context_sessions: &ContextSessionStore,
    dialogue_memory: Option<&Mutex<context_session::RecentDialogueMemory>>,
    personalization: Option<&PersonalizationState>,
) -> Result<Frame, Box<dyn Error>> {
    if is_sensitive_context(context_sessions, frame.header.context_id) {
        if protocol_minor < CANDIDATE_FEEDBACK_PROTOCOL_MINOR {
            return Err("candidate feedback requires protocol minor 3".into());
        }
        let _ = CandidateFeedbackRequestPayload::decode(&frame.payload)?;
        return Frame::new_with_minor(
            protocol_minor,
            MessageKind::CandidateFeedbackResponse,
            CandidateFeedbackResponsePayload {
                outcome: CandidateFeedbackOutcome::SuppressedDisabled,
            }
            .encode()
            .to_vec(),
            nonce,
            frame.header.request_id,
            frame.header.context_id,
            frame.header.generation,
        )
        .map_err(Into::into);
    }
    if let Some(memory) = dialogue_memory
        && let Ok(req) = CandidateFeedbackRequestPayload::decode(&frame.payload)
    {
        memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .record_committed_candidate(req.stable_id, Instant::now());
    }
    let personalization =
        personalization.ok_or("candidate feedback negotiated without a user data store")?;
    process_candidate_feedback_request(frame, nonce, protocol_minor, personalization)
}

fn handle_next_word_frame(
    frame: &Frame,
    nonce: u64,
    protocol_minor: u16,
    context_sessions: &ContextSessionStore,
    personalization: Option<&PersonalizationState>,
) -> Result<Frame, Box<dyn Error>> {
    if is_sensitive_context(context_sessions, frame.header.context_id) {
        if protocol_minor < NEXT_WORD_PROTOCOL_MINOR {
            return Err("next-word request requires protocol minor 11".into());
        }
        let req = NextWordRequestPayload::decode(&frame.payload)?;
        let empty = NextWordResponsePayload {
            context_epoch: req.context_epoch,
            pool_revision: req.pool_revision,
            inference_us: 0,
            entries: Vec::new(),
        };
        return Frame::new_with_minor(
            protocol_minor,
            MessageKind::NextWordResponse,
            empty.encode_for_minor(protocol_minor)?,
            nonce,
            frame.header.request_id,
            frame.header.context_id,
            frame.header.generation,
        )
        .map_err(Into::into);
    }
    process_next_word_request(frame, nonce, protocol_minor, personalization)
}

struct Options {
    connections: u32,
    persistent: bool,
    shutdown_existing: bool,
    validate_engine_current: bool,
    endpoint_scope: Option<String>,
    primary_neural_experiment: Option<PathBuf>,
    primary_neural_threads: Option<usize>,
    spoken_collocations_experiment: Option<PathBuf>,
    expected_client_pid: Option<u32>,
    accept_timeout: Duration,
    io_timeout: Duration,
    engine_current: Option<PathBuf>,
    user_data_store: Option<PathBuf>,
    input_config: Option<PathBuf>,
    daily_use_log: Option<PathBuf>,
    daily_use_report: Option<PathBuf>,
    daily_use_export: Option<PathBuf>,
    daily_use_export_output: Option<PathBuf>,
    personalization_learning: bool,
    status_bar_preview: bool,
}

impl Options {
    fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let mut options = Self {
            connections: 1,
            persistent: false,
            shutdown_existing: false,
            validate_engine_current: false,
            endpoint_scope: None,
            primary_neural_experiment: None,
            primary_neural_threads: None,
            spoken_collocations_experiment: None,
            expected_client_pid: None,
            accept_timeout: Duration::from_secs(10),
            io_timeout: Duration::from_millis(500),
            engine_current: None,
            user_data_store: None,
            input_config: None,
            daily_use_log: None,
            daily_use_report: None,
            daily_use_export: None,
            daily_use_export_output: None,
            personalization_learning: true,
            status_bar_preview: false,
        };
        while let Some(argument) = arguments.next() {
            let value = arguments
                .next()
                .ok_or_else(|| format!("missing value for {argument}"))?;
            match argument.as_str() {
                "--connections" => options.connections = value.parse()?,
                "--persistent" => options.persistent = value.parse()?,
                "--shutdown-existing" => options.shutdown_existing = value.parse()?,
                "--validate-engine-current" => options.validate_engine_current = value.parse()?,
                "--test-endpoint-scope" => options.endpoint_scope = Some(value),
                "--primary-neural-experiment" => {
                    options.primary_neural_experiment = Some(PathBuf::from(value))
                }
                "--primary-neural-threads" => options.primary_neural_threads = Some(value.parse()?),
                "--spoken-collocations-experiment" => {
                    options.spoken_collocations_experiment = Some(PathBuf::from(value))
                }
                "--engine-current" => options.engine_current = Some(PathBuf::from(value)),
                "--user-data-store" => options.user_data_store = Some(PathBuf::from(value)),
                "--input-config" => options.input_config = Some(PathBuf::from(value)),
                "--daily-use-log" => options.daily_use_log = Some(PathBuf::from(value)),
                "--daily-use-report" => options.daily_use_report = Some(PathBuf::from(value)),
                "--daily-use-export" => options.daily_use_export = Some(PathBuf::from(value)),
                "--daily-use-export-output" => {
                    options.daily_use_export_output = Some(PathBuf::from(value));
                }
                "--personalization-learning" => options.personalization_learning = value.parse()?,
                "--status-bar-preview" => options.status_bar_preview = value.parse()?,
                "--expected-client-pid" => options.expected_client_pid = Some(value.parse()?),
                "--accept-timeout-ms" => {
                    options.accept_timeout = Duration::from_millis(value.parse()?)
                }
                "--io-timeout-ms" => options.io_timeout = Duration::from_millis(value.parse()?),
                _ => return Err(format!("unknown argument: {argument}").into()),
            }
        }
        if options.connections == 0 {
            return Err("--connections must be positive".into());
        }
        if (options.primary_neural_experiment.is_some()
            || options.primary_neural_threads.is_some()
            || options.spoken_collocations_experiment.is_some())
            && options.endpoint_scope.is_none()
        {
            return Err("language experiments require a private test endpoint".into());
        }
        if options.expected_client_pid == Some(0) {
            return Err("--expected-client-pid must be positive".into());
        }
        if options
            .endpoint_scope
            .as_ref()
            .is_some_and(|scope| scope.is_empty() || scope.len() > 128)
        {
            return Err("--test-endpoint-scope must contain 1..=128 UTF-8 bytes".into());
        }
        let export_requested =
            options.daily_use_export.is_some() || options.daily_use_export_output.is_some();
        if export_requested {
            if options.daily_use_export.is_none() || options.daily_use_export_output.is_none() {
                return Err(
                    "--daily-use-export and --daily-use-export-output must be provided together"
                        .into(),
                );
            }
            if options.connections != 1
                || options.persistent
                || options.shutdown_existing
                || options.validate_engine_current
                || options.endpoint_scope.is_some()
                || options.spoken_collocations_experiment.is_some()
                || options.expected_client_pid.is_some()
                || options.accept_timeout != Duration::from_secs(10)
                || options.io_timeout != Duration::from_millis(500)
                || options.engine_current.is_some()
                || options.user_data_store.is_some()
                || options.input_config.is_some()
                || options.daily_use_log.is_some()
                || options.daily_use_report.is_some()
                || !options.personalization_learning
                || options.status_bar_preview
            {
                return Err("--daily-use-export must be used alone with its output path".into());
            }
        }
        if options.shutdown_existing
            && (options.persistent
                || options.validate_engine_current
                || options.spoken_collocations_experiment.is_some()
                || options.expected_client_pid.is_some()
                || options.user_data_store.is_some()
                || options.input_config.is_some()
                || options.daily_use_log.is_some()
                || options.daily_use_report.is_some()
                || !options.personalization_learning
                || options.status_bar_preview)
        {
            return Err("--shutdown-existing cannot be combined with server/model options".into());
        }
        if options.validate_engine_current
            && (options.engine_current.is_none()
                || options.persistent
                || options.expected_client_pid.is_some()
                || options.user_data_store.is_some()
                || options.input_config.is_some()
                || options.daily_use_log.is_some()
                || options.daily_use_report.is_some()
                || !options.personalization_learning
                || options.status_bar_preview)
        {
            return Err(
                "--validate-engine-current requires only --engine-current and timeout/test-scope options"
                    .into(),
            );
        }
        if options.input_config.is_some() && !options.persistent {
            return Err("--input-config requires --persistent true".into());
        }
        if options.status_bar_preview
            && (options.connections != 1
                || options.persistent
                || options.shutdown_existing
                || options.validate_engine_current
                || options.endpoint_scope.is_some()
                || options.spoken_collocations_experiment.is_some()
                || options.expected_client_pid.is_some()
                || options.engine_current.is_some()
                || options.user_data_store.is_some()
                || options.input_config.is_some()
                || options.daily_use_log.is_some()
                || options.daily_use_report.is_some()
                || !options.personalization_learning)
        {
            return Err("--status-bar-preview must be used alone".into());
        }
        if options.daily_use_log.is_some()
            && (!options.persistent
                || options.user_data_store.is_none()
                || options.spoken_collocations_experiment.is_some())
        {
            return Err("--daily-use-log requires --persistent true and --user-data-store".into());
        }
        if !options.personalization_learning && options.user_data_store.is_none() {
            return Err("--personalization-learning false requires --user-data-store".into());
        }
        if options.daily_use_report.is_some()
            && (options.connections != 1
                || options.persistent
                || options.expected_client_pid.is_some()
                || options.engine_current.is_some()
                || options.user_data_store.is_some()
                || options.input_config.is_some()
                || options.daily_use_log.is_some()
                || options.daily_use_export.is_some()
                || options.daily_use_export_output.is_some()
                || !options.personalization_learning
                || options.endpoint_scope.is_some()
                || options.spoken_collocations_experiment.is_some()
                || options.accept_timeout != Duration::from_secs(10)
                || options.io_timeout != Duration::from_millis(500))
        {
            return Err("--daily-use-report must be used alone".into());
        }
        Ok(options)
    }
}

#[cfg(test)]
mod tests;
