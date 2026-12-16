use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
#[cfg(test)]
use std::sync::{Mutex, MutexGuard};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::core::PCWSTR;

static ACTIVE_OBJECTS: AtomicU32 = AtomicU32::new(0);
static SERVER_LOCKS: AtomicU32 = AtomicU32::new(0);
static KEY_SINKS: AtomicU32 = AtomicU32::new(0);
static THREAD_SINKS: AtomicU32 = AtomicU32::new(0);
static CONTEXT_SINKS: AtomicU32 = AtomicU32::new(0);
static COMPOSITIONS: AtomicU32 = AtomicU32::new(0);
static ACTIVE_SERVICES: AtomicU32 = AtomicU32::new(0);
static CANDIDATE_UI_ELEMENTS: AtomicU32 = AtomicU32::new(0);
static CANDIDATE_WINDOWS: AtomicU32 = AtomicU32::new(0);
static POINTER_CAPTURES: AtomicU32 = AtomicU32::new(0);
static IPC_WORKERS: AtomicU32 = AtomicU32::new(0);
static IPC_REQUESTS: AtomicU32 = AtomicU32::new(0);
static DETACHED_WORKERS: AtomicUsize = AtomicUsize::new(0);
static MODULE_PINNED: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static TEST_COUNTER_GUARD: Mutex<()> = Mutex::new(());

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CounterSnapshot {
    pub process_id: u32,
    pub active_objects: u32,
    pub server_locks: u32,
    pub key_sinks: u32,
    pub thread_sinks: u32,
    pub context_sinks: u32,
    pub compositions: u32,
    pub active_services: u32,
    pub candidate_ui_elements: u32,
    pub candidate_windows: u32,
    pub pointer_captures: u32,
    pub ipc_workers: u32,
    pub ipc_requests: u32,
    pub can_unload: bool,
}

#[derive(Debug)]
pub struct ObjectCounter;

impl ObjectCounter {
    pub fn new() -> Self {
        ACTIVE_OBJECTS.fetch_add(1, Ordering::Relaxed);
        publish_snapshot();
        Self
    }
}

impl Drop for ObjectCounter {
    fn drop(&mut self) {
        let previous = ACTIVE_OBJECTS.fetch_sub(1, Ordering::Release);
        debug_assert!(previous > 0, "COM object counter underflow");
        publish_snapshot();
    }
}

#[derive(Debug)]
pub struct CandidateUiElementCounter;

impl CandidateUiElementCounter {
    pub fn new() -> Self {
        increment(&CANDIDATE_UI_ELEMENTS);
        Self
    }
}

impl Drop for CandidateUiElementCounter {
    fn drop(&mut self) {
        decrement(&CANDIDATE_UI_ELEMENTS);
    }
}

#[derive(Debug)]
pub struct CandidateWindowCounter;

impl CandidateWindowCounter {
    pub fn new() -> Self {
        increment(&CANDIDATE_WINDOWS);
        Self
    }
}

impl Drop for CandidateWindowCounter {
    fn drop(&mut self) {
        decrement(&CANDIDATE_WINDOWS);
    }
}

pub fn lock_server() {
    SERVER_LOCKS.fetch_add(1, Ordering::Relaxed);
    publish_snapshot();
}

pub fn unlock_server() -> bool {
    let updated = SERVER_LOCKS
        .try_update(Ordering::Release, Ordering::Relaxed, |value| {
            value.checked_sub(1)
        })
        .is_ok();
    publish_snapshot();
    updated
}

pub fn can_unload_now() -> bool {
    snapshot().can_unload
}

pub fn attach_diagnostics() {
    if crate::diagnostics::attach() {
        publish_snapshot();
    }
}

pub fn publish_snapshot() {
    crate::diagnostics::publish(snapshot());
}

pub fn key_sink_advised() {
    increment(&KEY_SINKS);
}

pub fn key_sink_unadvised() {
    decrement(&KEY_SINKS);
}

pub fn thread_sink_advised() {
    increment(&THREAD_SINKS);
}

pub fn thread_sink_unadvised() {
    decrement(&THREAD_SINKS);
}

pub fn context_sink_advised() {
    increment(&CONTEXT_SINKS);
}

pub fn context_sink_unadvised() {
    decrement(&CONTEXT_SINKS);
}

pub fn composition_started() {
    increment(&COMPOSITIONS);
}

pub fn composition_ended() {
    decrement(&COMPOSITIONS);
}

pub fn service_activated() {
    increment(&ACTIVE_SERVICES);
}

pub fn service_deactivated() {
    decrement(&ACTIVE_SERVICES);
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn pointer_capture_started() {
    increment(&POINTER_CAPTURES);
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn pointer_capture_ended() {
    decrement(&POINTER_CAPTURES);
}

pub fn ipc_worker_started() {
    increment(&IPC_WORKERS);
}

pub fn ipc_worker_stopped() {
    decrement(&IPC_WORKERS);
}

pub fn ipc_request_started() {
    increment(&IPC_REQUESTS);
}

pub fn ipc_request_stopped() {
    decrement(&IPC_REQUESTS);
}

/// Records that an IPC worker timed out during stop and outlived its owning guard, pinning the
/// DLL in memory so `FreeLibrary` cannot unmap pages while the detached thread is still running.
pub fn note_worker_detached() {
    DETACHED_WORKERS.fetch_add(1, Ordering::AcqRel);
    if MODULE_PINNED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let mut module = HMODULE::default();
        // SAFETY: `note_worker_detached` is a static function inside this module; PIN prevents
        // FreeLibrary from unloading code pages while a detached background thread still executes.
        let pinned = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
                PCWSTR(note_worker_detached as *const () as *const u16),
                &raw mut module,
            )
        }
        .is_ok();
        if !pinned {
            MODULE_PINNED.store(false, Ordering::Release);
        }
    }
    publish_snapshot();
}

fn increment(counter: &AtomicU32) {
    counter.fetch_add(1, Ordering::Relaxed);
    publish_snapshot();
}

fn decrement(counter: &AtomicU32) {
    let updated = counter
        .try_update(Ordering::Release, Ordering::Relaxed, |value| {
            value.checked_sub(1)
        })
        .is_ok();
    debug_assert!(updated, "lifecycle counter underflow");
    publish_snapshot();
}

fn snapshot() -> CounterSnapshot {
    // SAFETY: this Win32 function has no pointer preconditions.
    let process_id = unsafe { GetCurrentProcessId() };
    let active_objects = ACTIVE_OBJECTS.load(Ordering::Acquire);
    let server_locks = SERVER_LOCKS.load(Ordering::Acquire);
    let key_sinks = KEY_SINKS.load(Ordering::Acquire);
    let thread_sinks = THREAD_SINKS.load(Ordering::Acquire);
    let context_sinks = CONTEXT_SINKS.load(Ordering::Acquire);
    let compositions = COMPOSITIONS.load(Ordering::Acquire);
    let active_services = ACTIVE_SERVICES.load(Ordering::Acquire);
    let candidate_ui_elements = CANDIDATE_UI_ELEMENTS.load(Ordering::Acquire);
    let candidate_windows = CANDIDATE_WINDOWS.load(Ordering::Acquire);
    let pointer_captures = POINTER_CAPTURES.load(Ordering::Acquire);
    let ipc_workers = IPC_WORKERS.load(Ordering::Acquire);
    let ipc_requests = IPC_REQUESTS.load(Ordering::Acquire);
    let detached_workers = DETACHED_WORKERS.load(Ordering::Acquire);
    CounterSnapshot {
        process_id,
        active_objects,
        server_locks,
        key_sinks,
        thread_sinks,
        context_sinks,
        compositions,
        active_services,
        candidate_ui_elements,
        candidate_windows,
        pointer_captures,
        ipc_workers,
        ipc_requests,
        can_unload: active_objects == 0
            && server_locks == 0
            && key_sinks == 0
            && thread_sinks == 0
            && context_sinks == 0
            && compositions == 0
            && active_services == 0
            && candidate_ui_elements == 0
            && candidate_windows == 0
            && pointer_captures == 0
            && ipc_workers == 0
            && ipc_requests == 0
            && detached_workers == 0,
    }
}

#[cfg(test)]
pub fn counts() -> CounterSnapshot {
    snapshot()
}

#[cfg(test)]
pub fn test_counter_guard() -> MutexGuard<'static, ()> {
    TEST_COUNTER_GUARD
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_lock_round_trips() {
        let _counter_guard = test_counter_guard();
        let before = counts().server_locks;
        lock_server();
        assert_eq!(counts().server_locks, before + 1);
        assert!(unlock_server());
        assert_eq!(counts().server_locks, before);
    }

    #[test]
    fn lifecycle_counters_gate_unload_and_round_trip() {
        let _counter_guard = test_counter_guard();
        let before = counts();
        key_sink_advised();
        composition_started();
        assert_eq!(counts().key_sinks, before.key_sinks + 1);
        assert_eq!(counts().compositions, before.compositions + 1);
        assert!(!counts().can_unload);
        composition_ended();
        key_sink_unadvised();
        assert_eq!(counts().key_sinks, before.key_sinks);
        assert_eq!(counts().compositions, before.compositions);
    }

    #[test]
    fn candidate_ui_counters_gate_unload_and_round_trip() {
        let _counter_guard = test_counter_guard();
        let before = counts();
        let ui = CandidateUiElementCounter::new();
        let window = CandidateWindowCounter::new();
        pointer_capture_started();
        assert_eq!(
            counts().candidate_ui_elements,
            before.candidate_ui_elements + 1
        );
        assert_eq!(counts().candidate_windows, before.candidate_windows + 1);
        assert_eq!(counts().pointer_captures, before.pointer_captures + 1);
        assert!(!counts().can_unload);
        pointer_capture_ended();
        drop(window);
        drop(ui);
        assert_eq!(counts().candidate_ui_elements, before.candidate_ui_elements);
        assert_eq!(counts().candidate_windows, before.candidate_windows);
        assert_eq!(counts().pointer_captures, before.pointer_captures);
    }

    #[test]
    fn ipc_lifecycle_counters_gate_unload_and_round_trip() {
        let _counter_guard = test_counter_guard();
        let before = counts();
        ipc_worker_started();
        ipc_request_started();
        assert_eq!(counts().ipc_workers, before.ipc_workers + 1);
        assert_eq!(counts().ipc_requests, before.ipc_requests + 1);
        assert!(!counts().can_unload);
        ipc_request_stopped();
        ipc_worker_stopped();
        assert_eq!(counts().ipc_workers, before.ipc_workers);
        assert_eq!(counts().ipc_requests, before.ipc_requests);
    }
}
