use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Memory::{
    FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW,
    UnmapViewOfFile,
};
use windows::core::HSTRING;

use crate::counter::CounterSnapshot;

pub const MAGIC: u32 = u32::from_le_bytes(*b"CNIM");
pub const SCHEMA_VERSION: u32 = 2;
pub const WORD_COUNT: usize = 16;

const MAGIC_INDEX: usize = 0;
const VERSION_INDEX: usize = 1;
const SEQUENCE_INDEX: usize = 2;
const PROCESS_ID_INDEX: usize = 3;
const ACTIVE_OBJECTS_INDEX: usize = 4;
const SERVER_LOCKS_INDEX: usize = 5;
const KEY_SINKS_INDEX: usize = 6;
const THREAD_SINKS_INDEX: usize = 7;
const CONTEXT_SINKS_INDEX: usize = 8;
const COMPOSITIONS_INDEX: usize = 9;
const ACTIVE_SERVICES_INDEX: usize = 10;
const CAN_UNLOAD_INDEX: usize = 11;
const TARGET_PROCESS_ID_INDEX: usize = 12;
const CANDIDATE_UI_ELEMENTS_INDEX: usize = 13;
const CANDIDATE_WINDOWS_INDEX: usize = 14;
const POINTER_CAPTURES_INDEX: usize = 15;

static SHARED: SharedView = SharedView::new();

/// The collector's mapped view, and the flag that orders its writers against unmapping it.
struct SharedView {
    view: AtomicPtr<AtomicU32>,
    publishing: AtomicBool,
}

impl SharedView {
    const fn new() -> Self {
        Self {
            view: AtomicPtr::new(std::ptr::null_mut()),
            publishing: AtomicBool::new(false),
        }
    }

    fn is_attached(&self) -> bool {
        !self.view.load(Ordering::Acquire).is_null()
    }

    /// Keeps `pointer` as the view unless one is already attached.
    fn install(&self, pointer: *mut AtomicU32) -> bool {
        self.view
            .compare_exchange(
                std::ptr::null_mut(),
                pointer,
                Ordering::Release,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// Runs `write` on the attached view. Nothing happens while another thread is publishing,
    /// or once the view is detached.
    fn publish_with(&self, write: impl FnOnce(*mut AtomicU32)) {
        if !self.is_attached() {
            return;
        }
        let Some(_publishing) = Publishing::try_begin(&self.publishing) else {
            return;
        };
        // Read under the flag: `detach_with` releases the view only while it holds the flag, so
        // this pointer stays mapped for as long as `write` runs.
        let view = self.view.load(Ordering::Acquire);
        if !view.is_null() {
            write(view);
        }
    }

    /// Detaches the view and hands it to `release` once no publisher is writing to it.
    fn detach_with(&self, release: impl FnOnce(*mut AtomicU32)) {
        if !self.is_attached() {
            return;
        }
        // A publisher holds the flag for a few dozen stores.
        let _publishing = loop {
            if let Some(publishing) = Publishing::try_begin(&self.publishing) {
                break publishing;
            }
            std::thread::yield_now();
        };
        let view = self.view.swap(std::ptr::null_mut(), Ordering::AcqRel);
        if !view.is_null() {
            release(view);
        }
    }
}

/// Holds the publishing flag; dropping it lets the next publisher, or a detach, in.
struct Publishing<'a>(&'a AtomicBool);

impl<'a> Publishing<'a> {
    fn try_begin(flag: &'a AtomicBool) -> Option<Self> {
        // The holder is built only once the flag is taken: dropping one releases the flag.
        flag.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Self(flag))
    }
}

impl Drop for Publishing<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub fn mapping_name() -> &'static str {
    r"Local\CNIME-M0.1-Diagnostics"
}

pub fn attach() -> bool {
    if SHARED.is_attached() {
        return true;
    }

    let name = HSTRING::from(mapping_name());
    // SAFETY: the collector owns a named, page-backed mapping with this fixed schema.
    let Ok(handle) =
        (unsafe { OpenFileMappingW((FILE_MAP_READ | FILE_MAP_WRITE).0, false, &name) })
    else {
        return false;
    };
    // SAFETY: handle names the collector mapping and the requested size is the complete schema.
    let mapped = unsafe {
        MapViewOfFile(
            handle,
            FILE_MAP_READ | FILE_MAP_WRITE,
            0,
            0,
            WORD_COUNT * size_of::<u32>(),
        )
    };
    // SAFETY: MapViewOfFile keeps its own section reference; the opening handle is no longer used.
    let _ = unsafe { CloseHandle(handle) };
    if mapped.Value.is_null() {
        return false;
    }

    let pointer = mapped.Value.cast::<AtomicU32>();
    if !SHARED.install(pointer) {
        // SAFETY: this call owns the losing mapped view and no publisher can observe it.
        let _ = unsafe { UnmapViewOfFile(mapped) };
    }
    true
}

pub fn publish(snapshot: CounterSnapshot) {
    SHARED.publish_with(|view| {
        // SAFETY: attach maps WORD_COUNT naturally aligned u32 words, and the view stays mapped
        // while this publisher holds the flag.
        unsafe { write_snapshot(view, snapshot) }
    });
}

/// # Safety
///
/// `view` must be a live mapping of [`WORD_COUNT`] naturally aligned `u32` words.
unsafe fn write_snapshot(view: *mut AtomicU32, snapshot: CounterSnapshot) {
    // SAFETY: the caller guarantees the mapping; every index below is a schema constant.
    unsafe {
        let target_process_id = slot(view, TARGET_PROCESS_ID_INDEX).load(Ordering::Acquire);
        if target_process_id != 0 && target_process_id != snapshot.process_id {
            return;
        }
        let sequence = slot(view, SEQUENCE_INDEX);
        let started = sequence.load(Ordering::Relaxed).wrapping_add(1) | 1;
        sequence.store(started, Ordering::Release);
        slot(view, MAGIC_INDEX).store(MAGIC, Ordering::Relaxed);
        slot(view, VERSION_INDEX).store(SCHEMA_VERSION, Ordering::Relaxed);
        slot(view, PROCESS_ID_INDEX).store(snapshot.process_id, Ordering::Relaxed);
        slot(view, ACTIVE_OBJECTS_INDEX).store(snapshot.active_objects, Ordering::Relaxed);
        slot(view, SERVER_LOCKS_INDEX).store(snapshot.server_locks, Ordering::Relaxed);
        slot(view, KEY_SINKS_INDEX).store(snapshot.key_sinks, Ordering::Relaxed);
        slot(view, THREAD_SINKS_INDEX).store(snapshot.thread_sinks, Ordering::Relaxed);
        slot(view, CONTEXT_SINKS_INDEX).store(snapshot.context_sinks, Ordering::Relaxed);
        slot(view, COMPOSITIONS_INDEX).store(snapshot.compositions, Ordering::Relaxed);
        slot(view, ACTIVE_SERVICES_INDEX).store(snapshot.active_services, Ordering::Relaxed);
        slot(view, CAN_UNLOAD_INDEX).store(u32::from(snapshot.can_unload), Ordering::Relaxed);
        slot(view, CANDIDATE_UI_ELEMENTS_INDEX)
            .store(snapshot.candidate_ui_elements, Ordering::Relaxed);
        slot(view, CANDIDATE_WINDOWS_INDEX).store(snapshot.candidate_windows, Ordering::Relaxed);
        slot(view, POINTER_CAPTURES_INDEX).store(snapshot.pointer_captures, Ordering::Relaxed);
        sequence.store(started.wrapping_add(1), Ordering::Release);
    }
}

pub fn detach() {
    SHARED.detach_with(|view| {
        // SAFETY: the view came from MapViewOfFile in `attach`, and no publisher is writing it.
        let _ = unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: view.cast::<c_void>(),
            })
        };
    });
}

unsafe fn slot<'a>(view: *mut AtomicU32, index: usize) -> &'a AtomicU32 {
    debug_assert!(index < WORD_COUNT);
    // SAFETY: the caller guarantees a live WORD_COUNT-word mapping and a bounded index.
    unsafe { &*view.add(index) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Duration;

    /// Heap words standing in for the collector's mapping.
    fn words() -> *mut AtomicU32 {
        Box::into_raw(Box::new([const { AtomicU32::new(0) }; WORD_COUNT])).cast()
    }

    fn free(view: *mut AtomicU32) {
        // SAFETY: `view` came from `words` and nothing refers to it any more.
        drop(unsafe { Box::from_raw(view.cast::<[AtomicU32; WORD_COUNT]>()) });
    }

    #[test]
    fn a_view_is_written_only_while_it_is_attached() {
        let shared = SharedView::new();
        let mut writes = 0;
        shared.publish_with(|_| writes += 1);
        assert_eq!(writes, 0);

        let view = words();
        assert!(shared.install(view));
        assert!(!shared.install(view), "one view at a time");
        shared.publish_with(|pointer| {
            assert_eq!(pointer, view);
            writes += 1;
        });
        assert_eq!(writes, 1);

        let mut released = Vec::new();
        shared.detach_with(|pointer| released.push(pointer));
        assert_eq!(released, vec![view]);
        shared.publish_with(|_| writes += 1);
        shared.detach_with(|pointer| released.push(pointer));
        assert_eq!((writes, released.len()), (1, 1));
        free(view);
    }

    #[test]
    fn detaching_waits_for_a_publisher_that_is_writing() {
        let shared = &SharedView::new();
        let view = words();
        assert!(shared.install(view));
        let (entered_tx, entered) = mpsc::channel();
        let (finish, may_finish) = mpsc::channel::<()>();
        let written = &AtomicBool::new(false);
        let released = &AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(move || {
                shared.publish_with(|_| {
                    entered_tx.send(()).unwrap();
                    may_finish.recv().unwrap();
                    written.store(true, Ordering::Release);
                });
            });
            entered.recv().unwrap();
            let detacher = scope.spawn(move || {
                shared.detach_with(|_| {
                    assert!(written.load(Ordering::Acquire), "released under a writer");
                    released.store(true, Ordering::Release);
                });
            });
            // Long enough for a detach that did not wait to have released the view.
            thread::sleep(Duration::from_millis(50));
            assert!(!released.load(Ordering::Acquire));
            finish.send(()).unwrap();
            detacher.join().unwrap();
        });
        assert!(released.load(Ordering::Acquire));
        free(view);
    }

    #[test]
    fn mapping_name_is_session_local() {
        assert_eq!(mapping_name(), r"Local\CNIME-M0.1-Diagnostics");
    }

    #[test]
    fn schema_is_fixed_width_and_text_free() {
        assert_eq!(MAGIC.to_le_bytes(), *b"CNIM");
        assert_eq!(SCHEMA_VERSION, 2);
        assert_eq!(WORD_COUNT * size_of::<u32>(), 64);
    }
}
