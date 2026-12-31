use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ime_p2p_host::{CrdtSyncV3Request, CrdtSyncV3Response};
use ime_user_data::{LearningOutcome, TermInput, UserData};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    BCRYPT_AES_GCM_ALG_HANDLE, BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO,
    BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION, BCRYPT_FLAGS, BCRYPT_KEY_HANDLE,
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptDecrypt, BCryptDestroyKey, BCryptEncrypt,
    BCryptGenRandom, BCryptGenerateSymmetricKey, CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN,
    CryptProtectData, CryptUnprotectData,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_MODE,
    OPEN_ALWAYS, REPLACEFILE_WRITE_THROUGH, ReplaceFileW,
};
use windows::core::PCWSTR;
use zeroize::Zeroize;

/// Format 2: the snapshot sealed with AES-256-GCM under a random key, the key itself sealed with
/// DPAPI for this Windows account and stored in the header. DPAPI runs once per store instead of
/// over the whole snapshot on every write (34 ms for 654 KB; docs/155 review).
const ENVELOPE_MAGIC: &[u8; 8] = b"CNIMEDP2";
const ENVELOPE_VERSION: u32 = 2;
/// Format 1 sealed the whole snapshot with DPAPI. Its learning is not carried over: the file is
/// kept aside under another name and learning starts over (the user chose this, 2026-11-24).
const RETIRED_ENVELOPE_MAGIC: &[u8; 8] = b"CNIMEDP1";
const DPAPI_ENTROPY: &[u8] = b"CNIME|user-data|v1";
const MAX_PROTECTED_BYTES: usize = 32 * 1024 * 1024;
const MAX_WRAPPED_KEY_BYTES: usize = 4096;
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const TAG_BYTES: usize = 16;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// The snapshot key, in memory for the store's lifetime and on disk only sealed by DPAPI.
struct SnapshotKey {
    key: [u8; KEY_BYTES],
    wrapped: Vec<u8>,
}

impl SnapshotKey {
    fn generate() -> io::Result<Self> {
        let mut key = [0_u8; KEY_BYTES];
        random_bytes(&mut key)?;
        let wrapped = protect(&key)?;
        Ok(Self { key, wrapped })
    }

    fn unwrap(wrapped: &[u8]) -> io::Result<Self> {
        let mut plain = unprotect(wrapped)?;
        let key = <[u8; KEY_BYTES]>::try_from(plain.as_slice())
            .map_err(|_| invalid_data("user data key has the wrong length"));
        plain.zeroize();
        Ok(Self {
            key: key?,
            wrapped: wrapped.to_vec(),
        })
    }
}

impl Drop for SnapshotKey {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

/// Owned writer-lock handle closed automatically on drop (including early errors during `open`).
struct WriterLockHandle(HANDLE);

impl Drop for WriterLockHandle {
    fn drop(&mut self) {
        // SAFETY: the handle was returned by CreateFileW and is owned exclusively by this guard.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Serialized, deadlock-free bridge that routes Wave 3 CRDT v3 sync requests onto
/// `PersonalizationState`'s single-threaded `UserDataStore` writer without lock inversion.
#[derive(Default)]
pub struct CrdtV3SyncBridge {
    call_lock: Mutex<()>,
    slot: Mutex<CrdtV3SlotState>,
}

#[derive(Default)]
struct CrdtV3SlotState {
    pending_req: Option<CrdtSyncV3Request>,
    last_resp: Option<io::Result<CrdtSyncV3Response>>,
}

impl CrdtV3SyncBridge {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn execute(
        &self,
        personalization: &ime_desktop_engine::PersonalizationState,
        req: CrdtSyncV3Request,
    ) -> io::Result<CrdtSyncV3Response> {
        let _call_guard = self.call_lock.lock().unwrap_or_else(PoisonError::into_inner);
        {
            let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
            slot.pending_req = Some(req);
            slot.last_resp = None;
        }
        struct ClearSlotGuard<'a>(&'a Mutex<CrdtV3SlotState>);
        impl Drop for ClearSlotGuard<'_> {
            fn drop(&mut self) {
                let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                slot.pending_req = None;
            }
        }
        let _clear = ClearSlotGuard(&self.slot);
        let _ = personalization.sync_crdt_chunks(&[], 0)?;
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        slot.pending_req = None;
        slot.last_resp
            .take()
            .unwrap_or_else(|| Err(io::Error::other("CRDT v3 sync bridge did not produce a response")))
    }

    fn take_pending_req(&self) -> Option<CrdtSyncV3Request> {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending_req
            .take()
    }

    fn store_response(&self, resp: io::Result<CrdtSyncV3Response>) {
        self.slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_resp = Some(resp);
    }
}

/// The model host is the sole writer for a per-user encrypted snapshot.
///
/// Mutations use copy-on-write and are published through an atomic file
/// replacement. A process-wide exclusive file handle prevents two hosts from
/// writing the same store concurrently.
///
/// Edits the user asks for (words, imports, clearing) are written before they return. Learning
/// from selections only changes the data in memory, where ranking reads it; the writer saves it
/// periodically and when it stops ([`Self::flush`]), never while the IME waits on an answer
/// (docs/155 review).
pub struct UserDataStore {
    path: PathBuf,
    _lock_handle: WriterLockHandle,
    data: UserData,
    recovered_corruption: bool,
    /// Learning changed the data since the last write.
    dirty: bool,
    key: SnapshotKey,
    crdt_v3_bridge: Option<Arc<CrdtV3SyncBridge>>,
}

impl UserDataStore {
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::open_inner(path, None)
    }

    pub fn open_with_crdt_v3_bridge(
        path: impl AsRef<Path>,
        bridge: Arc<CrdtV3SyncBridge>,
    ) -> io::Result<Self> {
        Self::open_inner(path, Some(bridge))
    }

    fn open_inner(
        path: impl AsRef<Path>,
        crdt_v3_bridge: Option<Arc<CrdtV3SyncBridge>>,
    ) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let parent = path
            .parent()
            .ok_or_else(|| invalid_input("user data path has no parent"))?;
        fs::create_dir_all(parent)?;
        let lock_handle = WriterLockHandle(acquire_writer_lock(&path.with_extension("writer.lock"))?);
        let (data, key, recovered_corruption) = load_with_recovery(&path)?;
        Ok(Self {
            path,
            _lock_handle: lock_handle,
            data,
            recovered_corruption,
            dirty: false,
            key,
            crdt_v3_bridge,
        })
    }

    pub const fn data(&self) -> &UserData {
        &self.data
    }

    pub const fn recovered_corruption(&self) -> bool {
        self.recovered_corruption
    }

    pub fn add_explicit(&mut self, input: TermInput) -> io::Result<u64> {
        self.transact(|data| data.add_explicit(input))
    }

    pub fn replace_import_source(
        &mut self,
        source_id: &str,
        inputs: Vec<TermInput>,
    ) -> io::Result<usize> {
        self.transact(|data| data.replace_import_source(source_id, inputs))
    }

    pub fn revoke_source(&mut self, source_id: &str) -> io::Result<usize> {
        self.transact(|data| Ok(data.revoke_source(source_id)))
    }

    pub fn remove_term(&mut self, entry_id: u64) -> io::Result<bool> {
        self.transact(|data| Ok(data.remove_term(entry_id)))
    }

    pub fn clear_learned(&mut self) -> io::Result<()> {
        self.transact(|data| {
            data.clear_learned();
            Ok(())
        })
    }
    /// Learning only; written by the next [`Self::flush`].
    pub fn restore_learning_from(&mut self, checkpoint: &UserData) -> io::Result<()> {
        self.learn(|data| data.restore_learning_from(checkpoint));
        Ok(())
    }
    /// Learning only; written by the next [`Self::flush`].
    pub fn set_learning_enabled(&mut self, enabled: bool) -> io::Result<()> {
        if self.data.learning_enabled() != enabled {
            self.learn(|data| data.set_learning_enabled(enabled));
        }
        Ok(())
    }

    pub fn clear_all(&mut self) -> io::Result<()> {
        self.transact(|data| {
            data.clear_all();
            Ok(())
        })
    }

    /// Learning only; written by the next [`Self::flush`].
    pub fn record_term_selection(
        &mut self,
        entry_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        Ok(self.learn(|data| data.record_term_selection(entry_id, time_bucket, false)))
    }

    /// Learning only; written by the next [`Self::flush`].
    pub fn record_candidate_selection(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        Ok(self.learn(|data| data.record_candidate_selection(stable_id, time_bucket, false)))
    }

    /// Learning only; written by the next [`Self::flush`].
    #[allow(clippy::too_many_arguments)]
    pub fn record_candidate_selection_with_context(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
        context: &str,
        semantic_tokens: &[String],
        raw_pinyin: &str,
        selected_text: &str,
        selected_pinyin: &str,
        selected_is_composed_path: bool,
        rejected_top_text: Option<&str>,
    ) -> io::Result<LearningOutcome> {
        Ok(self.learn(|data| {
            let outcome = data.record_candidate_selection(stable_id, time_bucket, false);
            if outcome == LearningOutcome::Updated {
                if let Some(rejected_top_text) = rejected_top_text {
                    let _ = data.record_contextual_correction_with_tokens(
                        time_bucket,
                        context,
                        semantic_tokens,
                        raw_pinyin,
                        selected_text,
                        rejected_top_text,
                        false,
                    );
                }
                let _ = data.record_new_term_evidence(
                    time_bucket,
                    context,
                    selected_text,
                    selected_pinyin,
                    selected_is_composed_path,
                    false,
                );
                let _ = data.record_global_domain_selection(time_bucket, selected_text, false);
            }
            outcome
        }))
    }

    /// Learning only; written by the next [`Self::flush`].
    pub fn record_candidate_choice(
        &mut self,
        stable_id: u64,
        with_context: bool,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        Ok(self.learn(|data| data.record_candidate_choice(stable_id, with_context, time_bucket, false)))
    }

    /// Learning only; written by the next [`Self::flush`].
    pub fn record_subword_choice(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        Ok(self.learn(|data| data.record_subword_choice(stable_id, time_bucket, false)))
    }

    /// Learning only; written by the next [`Self::flush`].
    pub fn record_composed_term(
        &mut self,
        time_bucket: u32,
        text: &str,
        pinyin: &str,
    ) -> io::Result<LearningOutcome> {
        Ok(self.learn(|data| data.record_composed_term(time_bucket, text, pinyin, false)))
    }

    /// Records a contiguous Chinese bigram `(prev_word, next_word)` for next-word prediction;
    /// flushed periodically by the background personalization writer.
    pub fn record_next_word_pair(
        &mut self,
        prev_word: &str,
        next_word: &str,
        time_bucket: u32,
    ) -> LearningOutcome {
        self.learn(|data| data.record_next_word_pair(prev_word, next_word, time_bucket, false))
    }

    /// Binds this device's stable 8-byte CRDT node ID, rekeying any pre-link `[0; 8]` counts once.
    pub fn set_node_id(&mut self, node_id: [u8; 8]) {
        if self.data.node_id() != node_id {
            self.learn(|data| data.set_node_id(node_id));
        }
    }

    /// Executes a Wave 3 CRDT v3 causal sync round with atomic persistence BEFORE export/ACK
    /// and full rollback on disk persistence failure.
    pub fn sync_crdt_v3(&mut self, req: &CrdtSyncV3Request) -> io::Result<CrdtSyncV3Response> {
        let mut candidate = self.data.clone();
        let mut persisted_any = false;
        let resp = ime_p2p_host::execute_crdt_sync_v3_on_userdata(
            &mut candidate,
            |data| {
                persist(&self.path, data, &self.key)?;
                persisted_any = true;
                Ok(())
            },
            req,
        )?;
        self.data = candidate;
        if persisted_any {
            self.dirty = false;
        }
        Ok(resp)
    }

    /// Merges remote CRDT sync chunks into live memory; when a `CrdtV3SyncBridge` request is
    /// pending, executes the causal v3 sync round with durable persistence before export/ACK.
    pub fn sync_crdt_chunks(
        &mut self,
        incoming_chunks: &[Vec<u8>],
        since_bucket: u32,
    ) -> io::Result<(bool, Vec<Vec<u8>>)> {
        if let Some(bridge) = self.crdt_v3_bridge.clone()
            && let Some(req) = bridge.take_pending_req()
        {
            let res = self.sync_crdt_v3(&req);
            let changed = matches!(
                &res,
                Ok(CrdtSyncV3Response::Ok { changed: true, .. })
            );
            bridge.store_response(res);
            return Ok((changed, Vec::new()));
        }
        let changed = if incoming_chunks.is_empty() {
            false
        } else {
            let updated = self.data.apply_sync_chunks(incoming_chunks)?;
            if updated {
                self.dirty = true;
            }
            updated
        };
        let outgoing = self.data.export_sync_chunks(since_bucket, 1024 * 1024)?;
        Ok((changed, outgoing))
    }

    /// Replaces the local `UserData` snapshot (preserving this device's non-zero CRDT node ID and
    /// learning switch), rotates `store_id` so peer causal watermarks force a safe full resync,
    /// and writes the result atomically to disk.
    pub fn replace_snapshot(&mut self, mut restored: UserData) -> io::Result<()> {
        let local_node = self.data.node_id();
        let learning_enabled = self.data.learning_enabled();
        self.transact(|data| {
            if local_node != [0_u8; 8] {
                restored.set_node_id(local_node);
            }
            restored.set_learning_enabled(learning_enabled);
            restored.rotate_store_id();
            *data = restored;
            Ok(())
        })
    }

    /// Learning changed the data since the last write.
    pub const fn has_unwritten_learning(&self) -> bool {
        self.dirty
    }

    /// Writes the learning changed since the last write, if any. On failure the changes stay in
    /// memory (still used for ranking) and the next flush or edit writes them.
    pub fn flush(&mut self) -> io::Result<()> {
        if !self.dirty && !self.data.needs_snapshot_persist() {
            return Ok(());
        }
        persist(&self.path, &self.data, &self.key)?;
        self.data.mark_persisted();
        self.dirty = false;
        Ok(())
    }

    /// Learning mutations cannot fail, so they change the live data in place.
    fn learn<T>(&mut self, mutation: impl FnOnce(&mut UserData) -> T) -> T {
        let result = mutation(&mut self.data);
        self.dirty = true;
        result
    }

    fn transact<T>(
        &mut self,
        mutation: impl FnOnce(&mut UserData) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut candidate = self.data.clone();
        let result = mutation(&mut candidate)?;
        // The snapshot also carries any learning not yet written.
        persist(&self.path, &candidate, &self.key)?;
        candidate.mark_persisted();
        self.data = candidate;
        self.dirty = false;
        Ok(result)
    }
}

impl ime_desktop_engine::UserDataBackend for UserDataStore {
    fn data(&self) -> &UserData {
        Self::data(self)
    }

    fn has_unwritten_learning(&self) -> bool {
        Self::has_unwritten_learning(self)
    }

    fn flush(&mut self) -> io::Result<()> {
        Self::flush(self)
    }

    fn clear_learned(&mut self) -> io::Result<()> {
        Self::clear_learned(self)
    }

    fn restore_learning_from(&mut self, checkpoint: &UserData) -> io::Result<()> {
        Self::restore_learning_from(self, checkpoint)
    }

    fn replace_snapshot(&mut self, restored: UserData) -> io::Result<()> {
        Self::replace_snapshot(self, restored)
    }

    fn set_node_id(&mut self, node_id: [u8; 8]) {
        Self::set_node_id(self, node_id)
    }

    fn record_next_word_pair(
        &mut self,
        prev_word: &str,
        next_word: &str,
        time_bucket: u32,
    ) -> LearningOutcome {
        Self::record_next_word_pair(self, prev_word, next_word, time_bucket)
    }

    fn sync_crdt_chunks(
        &mut self,
        incoming_chunks: &[Vec<u8>],
        since_bucket: u32,
    ) -> io::Result<(bool, Vec<Vec<u8>>)> {
        Self::sync_crdt_chunks(self, incoming_chunks, since_bucket)
    }

    fn set_learning_enabled(&mut self, enabled: bool) -> io::Result<()> {
        Self::set_learning_enabled(self, enabled)
    }

    fn record_candidate_selection_with_context(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
        context: &str,
        semantic_tokens: &[String],
        raw_pinyin: &str,
        selected_text: &str,
        selected_pinyin: &str,
        selected_is_composed_path: bool,
        rejected_top_text: Option<&str>,
    ) -> io::Result<LearningOutcome> {
        Self::record_candidate_selection_with_context(
            self,
            stable_id,
            time_bucket,
            context,
            semantic_tokens,
            raw_pinyin,
            selected_text,
            selected_pinyin,
            selected_is_composed_path,
            rejected_top_text,
        )
    }

    fn record_candidate_selection(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        Self::record_candidate_selection(self, stable_id, time_bucket)
    }

    fn record_composed_term(
        &mut self,
        time_bucket: u32,
        text: &str,
        pinyin: &str,
    ) -> io::Result<LearningOutcome> {
        Self::record_composed_term(self, time_bucket, text, pinyin)
    }

    fn record_candidate_choice(
        &mut self,
        stable_id: u64,
        with_context: bool,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        Self::record_candidate_choice(self, stable_id, with_context, time_bucket)
    }

    fn record_subword_choice(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        Self::record_subword_choice(self, stable_id, time_bucket)
    }
}

impl Drop for UserDataStore {
    fn drop(&mut self) {
        if let Err(error) = self.flush() {
            eprintln!("learning could not be written before the store closed: {error}");
        }
    }
}

fn acquire_writer_lock(path: &Path) -> io::Result<HANDLE> {
    let wide = wide_path(path);
    // SAFETY: all pointers refer to live, NUL-terminated buffers and no aliases
    // to the returned owned handle are created.
    unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
            FILE_SHARE_MODE(0),
            None,
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            None,
        )
        .map_err(win_error)
    }
}

fn load_with_recovery(path: &Path) -> io::Result<(UserData, SnapshotKey, bool)> {
    if !path.exists() {
        return Ok((UserData::default(), SnapshotKey::generate()?, false));
    }
    if starts_with(path, RETIRED_ENVELOPE_MAGIC)? {
        retire_format_1(path)?;
        return Ok((UserData::default(), SnapshotKey::generate()?, false));
    }
    match load(path) {
        Ok((mut data, key)) => {
            // Legacy v1..v4 snapshots receive a fresh random v5 `store_id` in memory on decode;
            // persist the upgraded v5 snapshot immediately so restarts keep a stable `store_id`.
            if data.needs_snapshot_persist() {
                persist(path, &data, &key)?;
                data.mark_persisted();
            }
            Ok((data, key, false))
        }
        Err(primary_error) => {
            let backup = backup_path(path);
            let recovered = backup.exists().then(|| load(&backup)).transpose();
            let quarantine = quarantine_path(path);
            fs::rename(path, &quarantine)?;
            match recovered {
                Ok(Some((mut data, key))) => {
                    // Rotating `store_id` on backup recovery prevents peer causal watermarks
                    // from skipping mutations that were lost in the corrupted primary snapshot.
                    data.rotate_store_id();
                    persist(path, &data, &key)?;
                    data.mark_persisted();
                    Ok((data, key, true))
                }
                Ok(None) | Err(_) => {
                    let _ = primary_error;
                    Ok((UserData::default(), SnapshotKey::generate()?, true))
                }
            }
        }
    }
}

fn starts_with(path: &Path, magic: &[u8]) -> io::Result<bool> {
    let mut head = vec![0_u8; magic.len()];
    let mut file = fs::File::open(path)?;
    Ok(std::io::Read::read_exact(&mut file, &mut head).is_ok() && head == magic)
}

/// Keeps a format-1 store and its backup aside under names the store never touches; nothing of
/// them is read or deleted, and learning starts over in format 2.
fn retire_format_1(path: &Path) -> io::Result<()> {
    for (from, extension) in [
        (path.to_path_buf(), "dpapi-v1-retired"),
        (backup_path(path), "dpapi.bak-v1-retired"),
    ] {
        if !from.exists() {
            continue;
        }
        let mut target = path.with_extension(extension);
        if target.exists() {
            let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            target = path.with_extension(format!("{extension}-{}-{sequence}", std::process::id()));
        }
        fs::rename(&from, &target)?;
    }
    Ok(())
}

fn load(path: &Path) -> io::Result<(UserData, SnapshotKey)> {
    let bytes = fs::read(path)?;
    let (key, snapshot) = open_envelope(&bytes)?;
    Ok((UserData::decode_snapshot(&snapshot)?, key))
}

fn persist(path: &Path, data: &UserData, key: &SnapshotKey) -> io::Result<()> {
    let snapshot = data.encode_snapshot()?;
    let envelope = seal_envelope(key, &snapshot)?;
    let temporary = temporary_path(path, "new");
    if let Err(error) = write_through(&temporary, &envelope) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }

    if path.exists() {
        let backup = backup_path(path);
        let current_wide = wide_path(path);
        let temporary_wide = wide_path(&temporary);
        let backup_wide = wide_path(&backup);
        // SAFETY: the three NUL-terminated path buffers are live for the call.
        // ReplaceFileW atomically replaces any existing backup without deleting it beforehand.
        let replaced = unsafe {
            ReplaceFileW(
                PCWSTR(current_wide.as_ptr()),
                PCWSTR(temporary_wide.as_ptr()),
                PCWSTR(backup_wide.as_ptr()),
                REPLACEFILE_WRITE_THROUGH,
                None,
                None,
            )
        };
        if let Err(error) = replaced {
            let _ = fs::remove_file(&temporary);
            return Err(win_error(error));
        }
    } else if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    sync_parent(path)
}

fn write_through(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn sync_parent(path: &Path) -> io::Result<()> {
    let _ = path;
    // The payload file is flushed before publication and ReplaceFileW uses
    // REPLACEFILE_WRITE_THROUGH. std::fs::File cannot open directories for
    // sync on Windows, so there is no additional portable parent flush.
    Ok(())
}

fn protect(plain: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(plain)?;
    let entropy = blob(DPAPI_ENTROPY)?;
    let description = "CNIME user data"
        .encode_utf16()
        .chain([0])
        .collect::<Vec<_>>();
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the input and entropy buffers remain live, output is initialized
    // by DPAPI, and the returned LocalAlloc buffer is copied then freed below.
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR(description.as_ptr()),
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(win_error)?;
        copy_and_free(output, false)
    }
}

fn unprotect(protected: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(protected)?;
    let entropy = blob(DPAPI_ENTROPY)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the input and entropy buffers remain live, output is initialized
    // by DPAPI, and the returned LocalAlloc buffer is copied, zeroized, then freed below.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
        .map_err(win_error)?;
        copy_and_free(output, true)
    }
}

fn blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len())
            .map_err(|_| invalid_data("DPAPI payload exceeds u32"))?,
        pbData: bytes.as_ptr().cast_mut(),
    })
}

unsafe fn copy_and_free(output: CRYPT_INTEGER_BLOB, zeroize_heap: bool) -> io::Result<Vec<u8>> {
    if output.pbData.is_null() {
        return Err(invalid_data("DPAPI returned a null buffer"));
    }
    if output.cbData == 0 {
        // SAFETY: non-null LocalAlloc buffer must still be freed even when length is 0.
        let _ = unsafe { LocalFree(Some(HLOCAL(output.pbData.cast()))) };
        return Err(invalid_data("DPAPI returned an empty buffer"));
    }
    // SAFETY: DPAPI returned cbData readable/writable bytes at pbData.
    let slice_mut = unsafe { slice::from_raw_parts_mut(output.pbData, output.cbData as usize) };
    let bytes = slice_mut.to_vec();
    if zeroize_heap {
        slice_mut.zeroize();
    }
    // SAFETY: DPAPI documents that the returned buffer must be released by LocalFree.
    let remaining = unsafe { LocalFree(Some(HLOCAL(output.pbData.cast()))) };
    if !remaining.is_invalid() {
        return Err(io::Error::other("LocalFree failed for DPAPI buffer"));
    }
    Ok(bytes)
}

/// `magic | version | wrapped key length | wrapped key | nonce | sealed length | sealed | tag`.
/// The header up to the wrapped key is authenticated with the snapshot, and every write draws a
/// fresh nonce.
fn seal_envelope(key: &SnapshotKey, snapshot: &[u8]) -> io::Result<Vec<u8>> {
    if snapshot.is_empty() || snapshot.len() > MAX_PROTECTED_BYTES {
        return Err(invalid_data("user data snapshot exceeds size limit"));
    }
    let wrapped_length = u32::try_from(key.wrapped.len())
        .map_err(|_| invalid_data("wrapped user data key exceeds u32"))?;
    let sealed_length =
        u32::try_from(snapshot.len()).map_err(|_| invalid_data("user data snapshot exceeds u32"))?;
    let mut output =
        Vec::with_capacity(16 + key.wrapped.len() + NONCE_BYTES + 4 + snapshot.len() + TAG_BYTES);
    output.extend_from_slice(ENVELOPE_MAGIC);
    output.extend_from_slice(&ENVELOPE_VERSION.to_le_bytes());
    output.extend_from_slice(&wrapped_length.to_le_bytes());
    output.extend_from_slice(&key.wrapped);
    let header_end = output.len();
    let mut nonce = [0_u8; NONCE_BYTES];
    random_bytes(&mut nonce)?;
    let (sealed, tag) = aes_gcm_seal(&key.key, &nonce, &output[..header_end], snapshot)?;
    output.extend_from_slice(&nonce);
    output.extend_from_slice(&sealed_length.to_le_bytes());
    output.extend_from_slice(&sealed);
    output.extend_from_slice(&tag);
    Ok(output)
}

fn open_envelope(bytes: &[u8]) -> io::Result<(SnapshotKey, Vec<u8>)> {
    let invalid = || invalid_data("invalid user data envelope");
    if bytes.len() < 16
        || &bytes[..8] != ENVELOPE_MAGIC
        || u32::from_le_bytes(bytes[8..12].try_into().map_err(|_| invalid())?) != ENVELOPE_VERSION
    {
        return Err(invalid());
    }
    let wrapped_length =
        u32::from_le_bytes(bytes[12..16].try_into().map_err(|_| invalid())?) as usize;
    if wrapped_length == 0 || wrapped_length > MAX_WRAPPED_KEY_BYTES {
        return Err(invalid());
    }
    let header_end = 16 + wrapped_length;
    let body = bytes.get(header_end..).ok_or_else(invalid)?;
    if body.len() < NONCE_BYTES + 4 + TAG_BYTES {
        return Err(invalid());
    }
    let nonce = <[u8; NONCE_BYTES]>::try_from(&body[..NONCE_BYTES]).map_err(|_| invalid())?;
    let sealed_length = u32::from_le_bytes(
        body[NONCE_BYTES..NONCE_BYTES + 4]
            .try_into()
            .map_err(|_| invalid())?,
    ) as usize;
    let sealed_start = NONCE_BYTES + 4;
    if sealed_length == 0
        || sealed_length > MAX_PROTECTED_BYTES
        || body.len() != sealed_start + sealed_length + TAG_BYTES
    {
        return Err(invalid());
    }
    let sealed = &body[sealed_start..sealed_start + sealed_length];
    let tag = <[u8; TAG_BYTES]>::try_from(&body[sealed_start + sealed_length..])
        .map_err(|_| invalid())?;
    let key = SnapshotKey::unwrap(&bytes[16..header_end])?;
    let snapshot = aes_gcm_open(&key.key, &nonce, &bytes[..header_end], sealed, &tag)?;
    Ok((key, snapshot))
}

fn random_bytes(buffer: &mut [u8]) -> io::Result<()> {
    // SAFETY: `buffer` is a live, writable slice for the duration of the call.
    unsafe { BCryptGenRandom(None, buffer, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(win_error)
}

/// One AES-256-GCM key object, destroyed with this value.
struct AesGcmKey(BCRYPT_KEY_HANDLE);

impl AesGcmKey {
    fn new(key: &[u8; KEY_BYTES]) -> io::Result<Self> {
        let mut handle = BCRYPT_KEY_HANDLE::default();
        // SAFETY: the GCM pseudo-handle needs no opening; BCrypt copies `key` into a key object
        // it allocates and returns in `handle`, released by `Drop`.
        unsafe { BCryptGenerateSymmetricKey(BCRYPT_AES_GCM_ALG_HANDLE, &mut handle, None, key, 0) }
            .ok()
            .map_err(win_error)?;
        Ok(Self(handle))
    }
}

impl Drop for AesGcmKey {
    fn drop(&mut self) {
        // SAFETY: the handle was created by BCryptGenerateSymmetricKey and is destroyed once.
        let _ = unsafe { BCryptDestroyKey(self.0) };
    }
}

fn aes_gcm_seal(
    key: &[u8; KEY_BYTES],
    nonce: &[u8; NONCE_BYTES],
    associated: &[u8],
    plain: &[u8],
) -> io::Result<(Vec<u8>, [u8; TAG_BYTES])> {
    let key = AesGcmKey::new(key)?;
    let mut nonce = *nonce;
    let mut associated = associated.to_vec();
    let mut tag = [0_u8; TAG_BYTES];
    let info = authenticated_info(&mut nonce, &mut associated, &mut tag)?;
    let mut sealed = vec![0_u8; plain.len()];
    let mut written = 0_u32;
    // SAFETY: `info` points into `nonce`, `associated` and `tag`, which outlive the call; the
    // input and output slices are live and of equal length, as GCM requires.
    unsafe {
        BCryptEncrypt(
            key.0,
            Some(plain),
            Some(std::ptr::from_ref(&info).cast()),
            None,
            Some(&mut sealed),
            &mut written,
            BCRYPT_FLAGS(0),
        )
    }
    .ok()
    .map_err(win_error)?;
    if written as usize != plain.len() {
        return Err(invalid_data("AES-GCM sealed a different length"));
    }
    Ok((sealed, tag))
}

fn aes_gcm_open(
    key: &[u8; KEY_BYTES],
    nonce: &[u8; NONCE_BYTES],
    associated: &[u8],
    sealed: &[u8],
    tag: &[u8; TAG_BYTES],
) -> io::Result<Vec<u8>> {
    let key = AesGcmKey::new(key)?;
    let mut nonce = *nonce;
    let mut associated = associated.to_vec();
    let mut tag = *tag;
    let info = authenticated_info(&mut nonce, &mut associated, &mut tag)?;
    let mut plain = vec![0_u8; sealed.len()];
    let mut written = 0_u32;
    // SAFETY: as in `aes_gcm_seal`; BCrypt checks the tag and fails without releasing plaintext.
    unsafe {
        BCryptDecrypt(
            key.0,
            Some(sealed),
            Some(std::ptr::from_ref(&info).cast()),
            None,
            Some(&mut plain),
            &mut written,
            BCRYPT_FLAGS(0),
        )
    }
    .ok()
    .map_err(|_| invalid_data("user data failed authentication"))?;
    if written as usize != sealed.len() {
        return Err(invalid_data("AES-GCM opened a different length"));
    }
    Ok(plain)
}

fn authenticated_info(
    nonce: &mut [u8; NONCE_BYTES],
    associated: &mut [u8],
    tag: &mut [u8; TAG_BYTES],
) -> io::Result<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO> {
    Ok(BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO {
        cbSize: u32::try_from(std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>())
            .map_err(|_| invalid_data("AES-GCM mode info size"))?,
        dwInfoVersion: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO_VERSION,
        pbNonce: nonce.as_mut_ptr(),
        cbNonce: NONCE_BYTES as u32,
        pbAuthData: associated.as_mut_ptr(),
        cbAuthData: u32::try_from(associated.len())
            .map_err(|_| invalid_data("AES-GCM associated data exceeds u32"))?,
        pbTag: tag.as_mut_ptr(),
        cbTag: TAG_BYTES as u32,
        ..Default::default()
    })
}

fn backup_path(path: &Path) -> PathBuf {
    path.with_extension("dpapi.bak")
}

fn quarantine_path(path: &Path) -> PathBuf {
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("corrupt-{}-{sequence}", std::process::id()))
}

fn temporary_path(path: &Path, purpose: &str) -> PathBuf {
    let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("{purpose}-{}-{sequence}.tmp", std::process::id()))
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn invalid_input(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn win_error(error: windows::core::Error) -> io::Error {
    io::Error::other(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

    fn test_directory(name: &str) -> PathBuf {
        let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "cnime-user-data-{name}-{}-{sequence}",
            std::process::id()
        ))
    }

    #[test]
    fn dpapi_round_trip_is_not_plaintext() {
        let plain = b"CNIME private payload";
        let protected = protect(plain).unwrap();
        assert_ne!(protected, plain);
        assert!(!protected.windows(plain.len()).any(|window| window == plain));
        assert_eq!(unprotect(&protected).unwrap(), plain);
    }

    #[test]
    fn sealed_snapshot_round_trips_and_rejects_any_changed_byte() {
        let key = SnapshotKey::generate().unwrap();
        let snapshot = "星河计划 xing he ji hua".repeat(64).into_bytes();
        let envelope = seal_envelope(&key, &snapshot).unwrap();
        assert_eq!(&envelope[..8], ENVELOPE_MAGIC);
        assert!(!envelope.windows(12).any(|window| window == "星河计划".as_bytes()));
        let (reopened, plain) = open_envelope(&envelope).unwrap();
        assert_eq!(plain, snapshot);
        assert_eq!(reopened.key, key.key);
        // Each write draws a fresh nonce.
        assert_ne!(seal_envelope(&key, &snapshot).unwrap(), envelope);
        // The sealed body, the tag and the authenticated header are all checked.
        let header_end = 16 + key.wrapped.len();
        for index in [header_end + NONCE_BYTES + 4 + 3, envelope.len() - 1, 9] {
            let mut tampered = envelope.clone();
            tampered[index] ^= 0x01;
            assert!(open_envelope(&tampered).is_err(), "byte {index} changed unnoticed");
        }
    }

    #[test]
    fn written_store_is_format_two_and_reopens() {
        let directory = test_directory("format-two");
        let path = directory.join("user-data.dpapi");
        let mut store = UserDataStore::open(&path).unwrap();
        store
            .add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        drop(store);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[..8], ENVELOPE_MAGIC);
        assert!(!bytes.windows(12).any(|window| window == "星河计划".as_bytes()));
        let reopened = UserDataStore::open(&path).unwrap();
        assert_eq!(
            reopened.data().query("xing he ji hua", 8, false).unwrap()[0]
                .entry
                .text,
            "星河计划"
        );
        drop(reopened);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn format_one_store_is_kept_aside_and_learning_starts_over() {
        let directory = test_directory("format-one");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("user-data.dpapi");
        let old_primary = [RETIRED_ENVELOPE_MAGIC.as_slice(), b"old snapshot"].concat();
        let old_backup = [RETIRED_ENVELOPE_MAGIC.as_slice(), b"old backup"].concat();
        fs::write(&path, &old_primary).unwrap();
        fs::write(backup_path(&path), &old_backup).unwrap();

        let mut store = UserDataStore::open(&path).unwrap();
        assert!(!store.recovered_corruption());
        assert_eq!(store.data().term_count(), 0);
        assert_eq!(
            fs::read(path.with_extension("dpapi-v1-retired")).unwrap(),
            old_primary
        );
        assert_eq!(
            fs::read(path.with_extension("dpapi.bak-v1-retired")).unwrap(),
            old_backup
        );
        store
            .add_explicit(TermInput::new("新词", "xin ci"))
            .unwrap();
        drop(store);
        assert_eq!(&fs::read(&path).unwrap()[..8], ENVELOPE_MAGIC);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn one_host_owns_writer_and_reopen_preserves_data() {
        let directory = test_directory("single-writer");
        let path = directory.join("user-data.dpapi");
        let mut store = UserDataStore::open(&path).unwrap();
        let id = store
            .add_explicit(TermInput::new("星河计划", "xing he ji hua"))
            .unwrap();
        assert!(UserDataStore::open(&path).is_err());
        drop(store);

        let mut reopened = UserDataStore::open(&path).unwrap();
        assert_eq!(
            reopened.data().query("xing he ji hua", 8, false).unwrap()[0]
                .entry
                .entry_id,
            id
        );
        assert!(reopened.remove_term(id).unwrap());
        assert!(
            reopened
                .data()
                .query("xing he ji hua", 8, false)
                .unwrap()
                .is_empty()
        );
        drop(reopened);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn import_revoke_delete_and_clear_are_atomic_and_immediate() {
        let directory = test_directory("lifecycle");
        let path = directory.join("user-data.dpapi");
        let mut store = UserDataStore::open(&path).unwrap();
        assert_eq!(
            store
                .replace_import_source(
                    "contacts/work",
                    vec![
                        TermInput::new("曹山", "cao shan"),
                        TermInput::new("曹珊", "cao shan"),
                    ],
                )
                .unwrap(),
            2
        );
        assert_eq!(store.data().query("cao shan", 8, false).unwrap().len(), 2);
        assert_eq!(store.revoke_source("contacts/work").unwrap(), 2);
        let explicit = store
            .add_explicit(TermInput::new("本地模型", "ben di mo xing"))
            .unwrap();
        assert!(store.remove_term(explicit).unwrap());
        store.clear_learned().unwrap();
        store.clear_all().unwrap();
        assert_eq!(store.data().term_count(), 0);
        drop(store);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn corrupt_primary_is_quarantined_and_backup_is_restored() {
        let directory = test_directory("recovery");
        let path = directory.join("user-data.dpapi");
        let mut store = UserDataStore::open(&path).unwrap();
        store
            .add_explicit(TermInput::new("第一版", "di yi ban"))
            .unwrap();
        store
            .add_explicit(TermInput::new("第二版", "di er ban"))
            .unwrap();
        drop(store);
        fs::write(&path, b"malicious-corruption").unwrap();

        let recovered = UserDataStore::open(&path).unwrap();
        assert!(recovered.recovered_corruption());
        assert_eq!(recovered.data().term_count(), 1);
        assert_eq!(
            recovered.data().query("di yi ban", 8, false).unwrap()[0]
                .entry
                .text,
            "第一版"
        );
        assert!(directory.read_dir().unwrap().any(|entry| {
            entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains("corrupt-")
        }));
        drop(recovered);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn invalid_mutation_never_replaces_the_last_good_snapshot() {
        let directory = test_directory("transaction");
        let path = directory.join("user-data.dpapi");
        let mut store = UserDataStore::open(&path).unwrap();
        store
            .replace_import_source("contacts", vec![TermInput::new("曹山", "cao shan")])
            .unwrap();
        assert!(
            store
                .replace_import_source("contacts", vec![TermInput::new("invalid", "cao-shan")],)
                .is_err()
        );
        drop(store);
        let reopened = UserDataStore::open(&path).unwrap();
        assert_eq!(
            reopened.data().query("cao shan", 8, false).unwrap().len(),
            1
        );
        drop(reopened);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn replace_snapshot_and_corruption_backup_recovery_rotate_store_id() {
        let directory = test_directory("rotate-store-id");
        let path = directory.join("user-data.dpapi");
        let mut store = UserDataStore::open(&path).unwrap();
        let initial_store_id = store.data().store_id();
        store
            .add_explicit(TermInput::new("原始词条", "yuan shi ci tiao"))
            .unwrap();
        assert_eq!(
            store.data().persisted_mutation_seq(),
            store.data().next_mutation_seq()
        );

        // 1. Replacing with a backup snapshot MUST rotate `store_id` away from both the current
        //    live store_id and the restored backup's embedded store_id.
        let mut backup_snapshot = UserData::default();
        let backup_orig_id = backup_snapshot.store_id();
        backup_snapshot
            .add_explicit(TermInput::new("恢复词条", "hui fu ci tiao"))
            .unwrap();
        store.replace_snapshot(backup_snapshot).unwrap();
        let after_replace_id = store.data().store_id();
        assert_ne!(after_replace_id, initial_store_id);
        assert_ne!(after_replace_id, backup_orig_id);
        assert_eq!(
            store.data().persisted_mutation_seq(),
            store.data().next_mutation_seq()
        );
        assert!(store.data().next_mutation_seq() > 0);

        // Perform a second write so `.dpapi.bak` holds `after_replace_id`.
        store
            .add_explicit(TermInput::new("后续词条", "hou xu ci tiao"))
            .unwrap();
        drop(store);

        // 2. Corrupt primary -> backup recovery MUST also rotate `store_id` so peer watermarks
        //    force a clean full sync rather than missing lost mutations.
        fs::write(&path, b"corrupted-primary-bytes").unwrap();
        let recovered = UserDataStore::open(&path).unwrap();
        assert!(recovered.recovered_corruption());
        assert_ne!(recovered.data().store_id(), after_replace_id);
        assert_eq!(
            recovered.data().persisted_mutation_seq(),
            recovered.data().next_mutation_seq()
        );
        assert_eq!(
            recovered.data().query("hui fu ci tiao", 4, false).unwrap().len(),
            1
        );
        drop(recovered);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn sync_crdt_v3_persists_unflushed_learning_before_export_and_survives_reopen() {
        let directory = test_directory("crdt-v3-persist");
        let path = directory.join("user-data.dpapi");
        let mut store = UserDataStore::open(&path).unwrap();
        store.set_node_id(ime_user_data::derive_node_id(b"win-pc-v3"));
        let tid = store
            .add_explicit(TermInput::new("桌面词条", "zhuo mian ci tiao"))
            .unwrap();
        // Record in-memory learning without calling `flush()`.
        store.record_term_selection(tid, 300).unwrap();
        assert!(store.has_unwritten_learning());
        assert!(store.data().persisted_mutation_seq() < store.data().next_mutation_seq());

        // Prepare one remote CNIMEUDZ chunk from a synthetic phone replica.
        let mut phone = UserData::default();
        phone.set_node_id(ime_user_data::derive_node_id(b"phone-v3"));
        phone
            .add_explicit(TermInput::new("手机词条", "shou ji ci tiao"))
            .unwrap();
        phone.mark_persisted();
        let phone_batch = phone
            .export_sync_chunks_v2(0, None, None, None, 64 * 1024)
            .unwrap();

        let resp = store
            .sync_crdt_v3(&CrdtSyncV3Request {
                incoming_chunks_v2: phone_batch.chunks,
                peer_since_seq: 0,
                expected_store_id_hex: None,
                expected_clear_epoch: None,
                expected_clear_all_epoch: None,
            })
            .unwrap();

        let CrdtSyncV3Response::Ok {
            changed,
            outgoing_chunks_v2,
            batch_max_seq,
            has_more,
            ..
        } = resp
        else {
            panic!("expected CrdtSyncV3Response::Ok");
        };
        assert!(changed);
        assert!(!has_more);
        assert!(!store.has_unwritten_learning());
        assert_eq!(store.data().persisted_mutation_seq(), store.data().next_mutation_seq());
        assert_eq!(batch_max_seq, store.data().persisted_mutation_seq());
        assert!(phone.apply_sync_chunks_v2(&outgoing_chunks_v2).unwrap());
        assert_eq!(
            phone.query("zhuo mian ci tiao", 4, false).unwrap()[0]
                .entry
                .selection_count,
            1
        );

        // Reopen from disk without calling `flush()` explicitly: merged phone term + local learning
        // MUST already be durably persisted before `sync_crdt_v3` returned.
        drop(store);
        let reopened = UserDataStore::open(&path).unwrap();
        assert_eq!(
            reopened.data().query("shou ji ci tiao", 4, false).unwrap().len(),
            1
        );
        assert_eq!(
            reopened.data().query("zhuo mian ci tiao", 4, false).unwrap()[0]
                .entry
                .selection_count,
            1
        );
        drop(reopened);
        fs::remove_dir_all(directory).unwrap();
    }

    fn test_crc32_ieee(bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for &b in bytes {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn encode_synthetic_v4_snapshot(ud: &UserData) -> Vec<u8> {
        let v5 = ud.encode_snapshot().unwrap();
        let mut val: serde_json::Value = serde_json::from_slice(&v5[16..]).unwrap();
        let obj = val.as_object_mut().unwrap();
        obj.insert("schema_version".to_owned(), serde_json::json!(4));
        for v5_key in [
            "store_id",
            "next_mutation_seq",
            "tombstone_seqs",
            "source_revocation_seqs",
            "term_seqs",
            "learned_candidate_seqs",
            "contextual_entry_seqs",
            "new_term_evidence_seqs",
            "next_word_pair_seqs",
        ] {
            obj.remove(v5_key);
        }
        let payload = serde_json::to_vec(&val).unwrap();
        let mut raw = Vec::with_capacity(16 + payload.len());
        raw.extend_from_slice(&v5[..8]);
        raw.extend_from_slice(&4_u32.to_le_bytes());
        raw.extend_from_slice(&test_crc32_ieee(&payload).to_le_bytes());
        raw.extend_from_slice(&payload);
        raw
    }

    #[test]
    fn v4_to_v5_upgrade_persists_immediately_and_keeps_store_id_stable_across_restarts() {
        for (case_name, with_term) in [("nonempty", true), ("empty", false)] {
            let directory = test_directory(&format!("v4-upgrade-{case_name}"));
            fs::create_dir_all(&directory).unwrap();
            let path = directory.join("user-data.dpapi");

            let mut seed = UserData::default();
            seed.set_node_id(ime_user_data::derive_node_id(b"win-v4-upgrade"));
            if with_term {
                seed.add_explicit(TermInput::new("升级词", "sheng ji ci"))
                    .unwrap();
            }
            let v4_snapshot = encode_synthetic_v4_snapshot(&seed);
            let key = SnapshotKey::generate().unwrap();
            let sealed_v4 = seal_envelope(&key, &v4_snapshot).unwrap();
            fs::write(&path, sealed_v4).unwrap();

            // Opening a legacy v4 file MUST atomically upgrade to v5 on disk and mark persisted.
            let store = UserDataStore::open(&path).unwrap();
            assert!(!store.recovered_corruption());
            assert!(!store.data().needs_snapshot_persist());
            assert_eq!(
                store.data().persisted_mutation_seq(),
                store.data().next_mutation_seq()
            );
            let upgraded_store_id = store.data().store_id();
            if with_term {
                assert_eq!(
                    store.data().query("sheng ji ci", 4, false).unwrap().len(),
                    1
                );
            }
            drop(store);

            // Reopening after restart MUST observe the exact same persisted `store_id` and v5 format.
            let reopened = UserDataStore::open(&path).unwrap();
            assert_eq!(reopened.data().store_id(), upgraded_store_id);
            assert!(!reopened.data().needs_snapshot_persist());
            if with_term {
                assert_eq!(
                    reopened.data().query("sheng ji ci", 4, false).unwrap().len(),
                    1
                );
            }
            drop(reopened);
            fs::remove_dir_all(directory).unwrap();
        }
    }
}
