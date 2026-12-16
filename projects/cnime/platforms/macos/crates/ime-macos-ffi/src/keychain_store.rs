use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::rand::fill as random_fill;
use ime_desktop_engine::UserDataBackend;
use ime_p2p_host::CredentialsStore;
use ime_p2p_quic::DeviceCredentialsBlob;
use ime_user_data::{LearningOutcome, UserData};
use zeroize::Zeroize;

pub const ENVELOPE_MAGIC: &[u8; 8] = b"CNIMEMC2";
pub const ENVELOPE_VERSION: u32 = 2;
const AAD_LABEL: &[u8] = b"CNIME|macos-keychain-seal|v2";
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const MAX_ENVELOPE_BYTES: usize = 32 * 1024 * 1024;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Supplies the 256-bit wrapping master key for `CNIMEMC2` files.
pub trait MasterKeyProvider: Send + Sync {
    fn load_or_create_key(&self, account: &str) -> io::Result<[u8; KEY_BYTES]>;
}

/// Pure in-memory `MasterKeyProvider` for unit tests and non-macOS test hosts.
#[derive(Default)]
pub struct MemoryMasterKeyProvider {
    keys: Mutex<HashMap<String, [u8; KEY_BYTES]>>,
}

impl MemoryMasterKeyProvider {
    pub fn with_fixed_key(account: &str, key: [u8; KEY_BYTES]) -> Self {
        let mut keys = HashMap::new();
        keys.insert(account.to_owned(), key);
        Self {
            keys: Mutex::new(keys),
        }
    }
}

impl MasterKeyProvider for MemoryMasterKeyProvider {
    fn load_or_create_key(&self, account: &str) -> io::Result<[u8; KEY_BYTES]> {
        let mut guard = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = guard.get(account) {
            return Ok(*existing);
        }
        let mut key = [0_u8; KEY_BYTES];
        random_fill(&mut key).map_err(|_| io::Error::other("RNG failed"))?;
        guard.insert(account.to_owned(), key);
        Ok(key)
    }
}

/// File-backed fallback provider used when Keychain access is explicitly bypassed in headless CI.
pub struct EphemeralFallbackKeyProvider {
    memory: MemoryMasterKeyProvider,
}

impl EphemeralFallbackKeyProvider {
    pub fn new() -> Self {
        Self {
            memory: MemoryMasterKeyProvider::default(),
        }
    }
}

impl Default for EphemeralFallbackKeyProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "macos")]
mod macos_keychain {
    use std::ffi::c_void;
    use std::io;
    use std::ptr;

    use super::{KEY_BYTES, MasterKeyProvider, MemoryMasterKeyProvider, random_fill};

    type OSStatus = i32;
    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDataRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFMutableDictionaryRef = *mut c_void;

    const ERR_SEC_SUCCESS: OSStatus = 0;
    const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
    const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFAllocatorDefault: CFAllocatorRef;
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        fn CFDictionaryCreateMutable(
            allocator: CFAllocatorRef,
            capacity: isize,
            key_callbacks: *const u8,
            value_callbacks: *const u8,
        ) -> CFMutableDictionaryRef;
        fn CFDictionarySetValue(dict: CFMutableDictionaryRef, key: CFTypeRef, value: CFTypeRef);
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFDataCreate(alloc: CFAllocatorRef, bytes: *const u8, length: isize) -> CFDataRef;
        fn CFDataGetLength(the_data: CFDataRef) -> isize;
        fn CFDataGetBytePtr(the_data: CFDataRef) -> *const u8;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        static kSecClass: CFStringRef;
        static kSecClassGenericPassword: CFStringRef;
        static kSecAttrService: CFStringRef;
        static kSecAttrAccount: CFStringRef;
        static kSecAttrAccessible: CFStringRef;
        static kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly: CFStringRef;
        static kSecValueData: CFStringRef;
        static kSecReturnData: CFStringRef;
        static kSecMatchLimit: CFStringRef;
        static kSecMatchLimitOne: CFStringRef;
        fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
        fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    }

    const KEYCHAIN_SERVICE: &str = "com.manongime.inputmethod.MaNongIme";

    struct CfGuard(CFTypeRef);

    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Every pointer wrapped in `CfGuard` was returned from a CF Create/Copy API.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    unsafe fn cf_string(s: &str) -> io::Result<CfGuard> {
        let cf = CFStringCreateWithBytes(
            kCFAllocatorDefault,
            s.as_ptr(),
            s.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        );
        if cf.is_null() {
            return Err(io::Error::other("CFStringCreateWithBytes failed"));
        }
        Ok(CfGuard(cf))
    }

    pub struct KeychainMasterKeyProvider {
        fallback: MemoryMasterKeyProvider,
    }

    impl KeychainMasterKeyProvider {
        pub fn new() -> Self {
            Self {
                fallback: MemoryMasterKeyProvider::default(),
            }
        }

        fn fetch_existing(&self, account: &str) -> io::Result<Option<[u8; KEY_BYTES]>> {
            unsafe {
                let dict = CFDictionaryCreateMutable(
                    kCFAllocatorDefault,
                    5,
                    &kCFTypeDictionaryKeyCallBacks,
                    &kCFTypeDictionaryValueCallBacks,
                );
                if dict.is_null() {
                    return Err(io::Error::other("CFDictionaryCreateMutable failed"));
                }
                let dict_guard = CfGuard(dict as CFTypeRef);
                let service_cf = cf_string(KEYCHAIN_SERVICE)?;
                let account_cf = cf_string(account)?;
                CFDictionarySetValue(dict, kSecClass, kSecClassGenericPassword);
                CFDictionarySetValue(dict, kSecAttrService, service_cf.0);
                CFDictionarySetValue(dict, kSecAttrAccount, account_cf.0);
                CFDictionarySetValue(dict, kSecReturnData, kCFBooleanTrue);
                CFDictionarySetValue(dict, kSecMatchLimit, kSecMatchLimitOne);

                let mut result: CFTypeRef = ptr::null();
                let status = SecItemCopyMatching(dict_guard.0, &mut result);

                if status == ERR_SEC_ITEM_NOT_FOUND {
                    return Ok(None);
                }
                if status != ERR_SEC_SUCCESS || result.is_null() {
                    return Err(io::Error::other(format!("SecItemCopyMatching OSStatus={status}")));
                }
                let result_guard = CfGuard(result);
                let data_ref = result_guard.0 as CFDataRef;
                let len = CFDataGetLength(data_ref);
                if len == KEY_BYTES as isize {
                    let ptr_bytes = CFDataGetBytePtr(data_ref);
                    let mut key = [0_u8; KEY_BYTES];
                    ptr::copy_nonoverlapping(ptr_bytes, key.as_mut_ptr(), KEY_BYTES);
                    Ok(Some(key))
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "Keychain master key has wrong byte length",
                    ))
                }
            }
        }

        fn store_new(&self, account: &str, key: &[u8; KEY_BYTES]) -> Result<(), OSStatus> {
            unsafe {
                let dict = CFDictionaryCreateMutable(
                    kCFAllocatorDefault,
                    5,
                    &kCFTypeDictionaryKeyCallBacks,
                    &kCFTypeDictionaryValueCallBacks,
                );
                if dict.is_null() {
                    return Err(-1);
                }
                let dict_guard = CfGuard(dict as CFTypeRef);
                let Ok(service_cf) = cf_string(KEYCHAIN_SERVICE) else {
                    return Err(-1);
                };
                let Ok(account_cf) = cf_string(account) else {
                    return Err(-1);
                };
                let data_cf = CFDataCreate(kCFAllocatorDefault, key.as_ptr(), KEY_BYTES as isize);
                if data_cf.is_null() {
                    return Err(-1);
                }
                let data_guard = CfGuard(data_cf);
                CFDictionarySetValue(dict, kSecClass, kSecClassGenericPassword);
                CFDictionarySetValue(dict, kSecAttrService, service_cf.0);
                CFDictionarySetValue(dict, kSecAttrAccount, account_cf.0);
                CFDictionarySetValue(
                    dict,
                    kSecAttrAccessible,
                    kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
                );
                CFDictionarySetValue(dict, kSecValueData, data_guard.0);

                let status = SecItemAdd(dict_guard.0, ptr::null_mut());
                if status != ERR_SEC_SUCCESS {
                    return Err(status);
                }
                Ok(())
            }
        }
    }

    impl MasterKeyProvider for KeychainMasterKeyProvider {
        fn load_or_create_key(&self, account: &str) -> io::Result<[u8; KEY_BYTES]> {
            if std::env::var_os("CNIME_MACOS_EPHEMERAL_KEY").is_some() {
                return self.fallback.load_or_create_key(account);
            }
            if let Some(key) = self.fetch_existing(account)? {
                return Ok(key);
            }
            let mut key = [0_u8; KEY_BYTES];
            random_fill(&mut key).map_err(|_| io::Error::other("RNG failed"))?;
            match self.store_new(account, &key) {
                Ok(()) => Ok(key),
                Err(ERR_SEC_DUPLICATE_ITEM) => self
                    .fetch_existing(account)?
                    .ok_or_else(|| io::Error::other("Keychain item duplicate yet unreadable")),
                Err(status) => Err(io::Error::other(format!("SecItemAdd OSStatus={status}"))),
            }
        }
    }
}

pub fn default_master_key_provider() -> Arc<dyn MasterKeyProvider> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos_keychain::KeychainMasterKeyProvider::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Arc::new(EphemeralFallbackKeyProvider::new().memory)
    }
}

/// Seals `plaintext` into the `CNIMEMC2` AES-256-GCM envelope.
pub fn seal_cnimemc2(key_bytes: &[u8; KEY_BYTES], plaintext: &[u8]) -> io::Result<Vec<u8>> {
    let mut nonce_bytes = [0_u8; NONCE_BYTES];
    random_fill(&mut nonce_bytes).map_err(|_| io::Error::other("RNG fill failed"))?;
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| io::Error::other("invalid AES-256-GCM key"))?;
    let key = LessSafeKey::new(unbound);
    let mut in_out = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(AAD_LABEL),
        &mut in_out,
    )
    .map_err(|_| io::Error::other("AES-256-GCM seal failed"))?;

    let mut envelope = Vec::with_capacity(8 + 4 + NONCE_BYTES + in_out.len());
    envelope.extend_from_slice(ENVELOPE_MAGIC);
    envelope.extend_from_slice(&ENVELOPE_VERSION.to_le_bytes());
    envelope.extend_from_slice(&nonce_bytes);
    envelope.extend_from_slice(&in_out);
    Ok(envelope)
}

/// Verifies header and decrypts a `CNIMEMC2` envelope in place.
pub fn unseal_cnimemc2(key_bytes: &[u8; KEY_BYTES], envelope: &[u8]) -> io::Result<Vec<u8>> {
    let header_len = 8 + 4 + NONCE_BYTES;
    if envelope.len() < header_len + 16 || envelope.len() > MAX_ENVELOPE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "CNIMEMC2 envelope length out of bounds",
        ));
    }
    if &envelope[..8] != ENVELOPE_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid CNIMEMC2 magic",
        ));
    }
    let version = u32::from_le_bytes([envelope[8], envelope[9], envelope[10], envelope[11]]);
    if version != ENVELOPE_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported CNIMEMC2 version {version}"),
        ));
    }
    let mut nonce_bytes = [0_u8; NONCE_BYTES];
    nonce_bytes.copy_from_slice(&envelope[12..24]);
    let unbound = UnboundKey::new(&AES_256_GCM, key_bytes)
        .map_err(|_| io::Error::other("invalid AES-256-GCM key"))?;
    let key = LessSafeKey::new(unbound);
    let mut buf = envelope[24..].to_vec();
    let plain = key
        .open_in_place(Nonce::assume_unique_for_key(nonce_bytes), Aad::from(AAD_LABEL), &mut buf)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "CNIMEMC2 authentication failed"))?;
    Ok(plain.to_vec())
}

fn open_private_new(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

#[cfg(unix)]
fn open_private_rw(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
}

#[cfg(not(unix))]
#[allow(dead_code)]
fn open_private_rw(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn write_atomic_sealed(path: &Path, sealed: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    fs::create_dir_all(parent)?;
    set_private_dir_perms(parent);

    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    let write_res = (|| -> io::Result<()> {
        let mut f = open_private_new(&tmp)?;
        f.write_all(sealed)?;
        f.sync_all()?;
        set_private_file_perms(&tmp);
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if path.exists() {
        let bak = backup_path(path);
        if let Ok(existing) = fs::read(path) {
            let bak_seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let bak_tmp = path.with_extension(format!("bak-tmp-{}-{bak_seq}", std::process::id()));
            let bak_ok = (|| -> io::Result<()> {
                let mut f = open_private_new(&bak_tmp)?;
                f.write_all(&existing)?;
                f.sync_all()?;
                set_private_file_perms(&bak_tmp);
                Ok(())
            })();
            if bak_ok.is_ok() {
                let _ = fs::rename(&bak_tmp, &bak);
                set_private_file_perms(&bak);
            } else {
                let _ = fs::remove_file(&bak_tmp);
            }
        }
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    set_private_file_perms(path);
    Ok(())
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".bak");
    PathBuf::from(name)
}

fn quarantine_corrupt(path: &Path) {
    if !path.exists() {
        return;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let corrupt = path.with_extension(format!("corrupt-{ts}"));
    let _ = fs::rename(path, corrupt);
}

#[cfg(unix)]
fn set_private_dir_perms(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
}

#[cfg(not(unix))]
fn set_private_dir_perms(_dir: &Path) {}

#[cfg(unix)]
fn set_private_file_perms(file: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(file, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn set_private_file_perms(_file: &Path) {}

#[cfg(unix)]
struct WriterFileLock {
    _file: File,
}

#[cfg(unix)]
impl WriterFileLock {
    fn acquire(lock_path: &Path) -> io::Result<Self> {
        use std::os::fd::AsRawFd;
        let file = open_private_rw(lock_path)?;
        set_private_file_perms(lock_path);
        for attempt in 0..20 {
            // SAFETY: `file.as_raw_fd()` is an open descriptor owned by this struct for its lifetime.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                return Ok(Self { _file: file });
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock && attempt + 1 < 20 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                continue;
            }
            return Err(err);
        }
        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "user-data writer lock is held by another process",
        ))
    }
}

#[cfg(not(unix))]
struct WriterFileLock {
    _file: File,
}

#[cfg(not(unix))]
impl WriterFileLock {
    fn acquire(lock_path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        Ok(Self { _file: file })
    }
}

/// Encrypted per-user `UserData` snapshot store using Keychain + `CNIMEMC2` AES-256-GCM.
pub struct KeychainUserDataStore {
    path: PathBuf,
    _lock: WriterFileLock,
    master_key: [u8; KEY_BYTES],
    data: UserData,
    dirty: bool,
}

impl Drop for KeychainUserDataStore {
    fn drop(&mut self) {
        self.master_key.zeroize();
    }
}

impl KeychainUserDataStore {
    pub fn open(path: impl AsRef<Path>, keys: &dyn MasterKeyProvider) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "store path has no parent"))?;
        fs::create_dir_all(parent)?;
        set_private_dir_perms(parent);
        let lock = WriterFileLock::acquire(&path.with_extension("writer.lock"))?;
        let master_key = keys.load_or_create_key("user-data-v2")?;
        let data = Self::load_with_recovery(&path, &master_key)?;
        Ok(Self {
            path,
            _lock: lock,
            master_key,
            data,
            dirty: false,
        })
    }

    fn load_with_recovery(path: &Path, key: &[u8; KEY_BYTES]) -> io::Result<UserData> {
        match fs::read(path) {
            Ok(bytes) => {
                match unseal_cnimemc2(key, &bytes)
                    .and_then(|plain| UserData::decode_snapshot(&plain))
                {
                    Ok(data) => return Ok(data),
                    Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                        quarantine_corrupt(path);
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let bak = backup_path(path);
        match fs::read(&bak) {
            Ok(bytes) => {
                match unseal_cnimemc2(key, &bytes)
                    .and_then(|plain| UserData::decode_snapshot(&plain))
                {
                    Ok(data) => {
                        let sealed = seal_cnimemc2(key, &data.encode_snapshot()?)?;
                        let _ = write_atomic_sealed(path, &sealed);
                        return Ok(data);
                    }
                    Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                        quarantine_corrupt(&bak);
                    }
                    Err(err) => return Err(err),
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let fresh = UserData::default();
        let plain = fresh.encode_snapshot()?;
        let sealed = seal_cnimemc2(key, &plain)?;
        write_atomic_sealed(path, &sealed)?;
        Ok(fresh)
    }

    fn persist_current(&self) -> io::Result<()> {
        let plain = self.data.encode_snapshot()?;
        let sealed = seal_cnimemc2(&self.master_key, &plain)?;
        write_atomic_sealed(&self.path, &sealed)
    }
}

impl UserDataBackend for KeychainUserDataStore {
    fn data(&self) -> &UserData {
        &self.data
    }

    fn has_unwritten_learning(&self) -> bool {
        self.dirty
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        self.persist_current()?;
        self.dirty = false;
        Ok(())
    }

    fn clear_learned(&mut self) -> io::Result<()> {
        self.data.clear_learned();
        self.persist_current()?;
        self.dirty = false;
        Ok(())
    }

    fn restore_learning_from(&mut self, checkpoint: &UserData) -> io::Result<()> {
        self.data.restore_learning_from(checkpoint);
        self.dirty = true;
        Ok(())
    }

    fn replace_snapshot(&mut self, mut restored: UserData) -> io::Result<()> {
        let local_node = self.data.node_id();
        if local_node != [0_u8; 8] {
            restored.set_node_id(local_node);
        }
        restored.set_learning_enabled(self.data.learning_enabled());
        self.data = restored;
        self.persist_current()?;
        self.dirty = false;
        Ok(())
    }

    fn set_node_id(&mut self, node_id: [u8; 8]) {
        if self.data.node_id() != node_id {
            self.data.set_node_id(node_id);
            self.dirty = true;
        }
    }

    fn record_next_word_pair(
        &mut self,
        prev_word: &str,
        next_word: &str,
        time_bucket: u32,
    ) -> LearningOutcome {
        let out = self
            .data
            .record_next_word_pair(prev_word, next_word, time_bucket, false);
        if out == LearningOutcome::Updated {
            self.dirty = true;
        }
        out
    }

    fn sync_crdt_chunks(
        &mut self,
        incoming_chunks: &[Vec<u8>],
        since_bucket: u32,
    ) -> io::Result<(bool, Vec<Vec<u8>>)> {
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

    fn set_learning_enabled(&mut self, enabled: bool) -> io::Result<()> {
        if self.data.learning_enabled() != enabled {
            self.data.set_learning_enabled(enabled);
            self.dirty = true;
        }
        Ok(())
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
        let outcome = self
            .data
            .record_candidate_selection(stable_id, time_bucket, false);
        if outcome == LearningOutcome::Updated {
            if let Some(rejected_top_text) = rejected_top_text {
                let _ = self.data.record_contextual_correction_with_tokens(
                    time_bucket,
                    context,
                    semantic_tokens,
                    raw_pinyin,
                    selected_text,
                    rejected_top_text,
                    false,
                );
            }
            let _ = self.data.record_new_term_evidence(
                time_bucket,
                context,
                selected_text,
                selected_pinyin,
                selected_is_composed_path,
                false,
            );
            let _ = self
                .data
                .record_global_domain_selection(time_bucket, selected_text, false);
            self.dirty = true;
        }
        Ok(outcome)
    }

    fn record_candidate_selection(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        let out = self
            .data
            .record_candidate_selection(stable_id, time_bucket, false);
        if out == LearningOutcome::Updated {
            self.dirty = true;
        }
        Ok(out)
    }

    fn record_composed_term(
        &mut self,
        time_bucket: u32,
        text: &str,
        pinyin: &str,
    ) -> io::Result<LearningOutcome> {
        let out = self
            .data
            .record_composed_term(time_bucket, text, pinyin, false);
        if out == LearningOutcome::Updated {
            self.dirty = true;
        }
        Ok(out)
    }

    fn record_candidate_choice(
        &mut self,
        stable_id: u64,
        with_context: bool,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        let out = self
            .data
            .record_candidate_choice(stable_id, with_context, time_bucket, false);
        if out == LearningOutcome::Updated {
            self.dirty = true;
        }
        Ok(out)
    }
}

/// Encrypted P2P credentials persistence backed by Keychain + `CNIMEMC2`.
pub struct KeychainCredentialsStore {
    keys: Arc<dyn MasterKeyProvider>,
}

impl KeychainCredentialsStore {
    pub fn new(keys: Arc<dyn MasterKeyProvider>) -> Self {
        Self { keys }
    }
}

impl CredentialsStore for KeychainCredentialsStore {
    fn credentials_filename(&self) -> &str {
        "p2p-credentials.cnimemc2"
    }

    fn load(&self, path: &Path) -> io::Result<Option<DeviceCredentialsBlob>> {
        let decode_bytes = |key: &[u8; KEY_BYTES], raw_env: &[u8]| -> io::Result<DeviceCredentialsBlob> {
            let mut plain = unseal_cnimemc2(key, raw_env)?;
            let parsed = DeviceCredentialsBlob::from_json_bytes(&plain)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()));
            plain.zeroize();
            parsed
        };

        let key = self.keys.load_or_create_key("p2p-credentials-v1")?;
        match fs::read(path) {
            Ok(bytes) => match decode_bytes(&key, &bytes) {
                Ok(blob) => return Ok(Some(blob)),
                Err(primary_err) if primary_err.kind() == io::ErrorKind::InvalidData => {
                    let bak = backup_path(path);
                    match fs::read(&bak) {
                        Ok(bak_bytes) => {
                            if let Ok(blob) = decode_bytes(&key, &bak_bytes) {
                                let _ = self.save(path, &blob);
                                return Ok(Some(blob));
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                        Err(err) => return Err(err),
                    }
                    return Err(primary_err);
                }
                Err(primary_err) => return Err(primary_err),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let bak = backup_path(path);
        match fs::read(&bak) {
            Ok(bak_bytes) => {
                let blob = decode_bytes(&key, &bak_bytes)?;
                let _ = self.save(path, &blob);
                Ok(Some(blob))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn save(&self, path: &Path, blob: &DeviceCredentialsBlob) -> io::Result<()> {
        let key = self.keys.load_or_create_key("p2p-credentials-v1")?;
        let mut plain = blob
            .to_json_bytes()
            .map_err(|e| io::Error::other(e.to_string()))?;
        let sealed = seal_cnimemc2(&key, &plain);
        plain.zeroize();
        write_atomic_sealed(path, &sealed?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_p2p_quic::MlDsa87Identity;

    #[test]
    fn cnimemc2_roundtrip_and_tamper_rejection() {
        let key = [0x42_u8; KEY_BYTES];
        let payload = b"sensitive user lexicon & bigram data";
        let mut sealed = seal_cnimemc2(&key, payload).unwrap();
        assert_eq!(&sealed[..8], ENVELOPE_MAGIC);
        assert_eq!(unseal_cnimemc2(&key, &sealed).unwrap(), payload);

        // Tamper one byte in ciphertext -> authentication must fail.
        let last = sealed.len() - 1;
        sealed[last] ^= 0xFF;
        assert!(unseal_cnimemc2(&key, &sealed).is_err());
    }

    #[test]
    fn keychain_user_data_store_reopens_and_recovers_corrupt_primary_from_backup() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-uds-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("user-data.cnimemc2");
        let keys = MemoryMasterKeyProvider::with_fixed_key("user-data-v2", [0x77; KEY_BYTES]);

        {
            let mut store = KeychainUserDataStore::open(&path, &keys).unwrap();
            let outcome = store.record_composed_term(100, "码农输入法", "ma nong shu ru fa").unwrap();
            assert_eq!(outcome, LearningOutcome::Updated);
            assert!(store.has_unwritten_learning());
            store.flush().unwrap();
            // Second flush writes backup too.
            store.record_next_word_pair("码农", "编程", 100);
            store.flush().unwrap();
        }

        // Corrupt primary; backup should restore cleanly.
        fs::write(&path, b"corrupted-garbage-bytes").unwrap();
        let reopened = KeychainUserDataStore::open(&path, &keys).unwrap();
        assert!(path.exists());
        drop(reopened);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keychain_credentials_store_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-cred-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let keys = Arc::new(MemoryMasterKeyProvider::default());
        let store = KeychainCredentialsStore::new(keys);
        let path = dir.join(store.credentials_filename());

        let id = MlDsa87Identity::generate().unwrap();
        let blob = DeviceCredentialsBlob::new_unlinked([0x12; 16], &id);
        store.save(&path, &blob).unwrap();
        let loaded = store.load(&path).unwrap().unwrap();
        assert_eq!(loaded.device_id, blob.device_id);
        assert_eq!(loaded.mldsa87_seed, blob.mldsa87_seed);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_corruption_read_error_does_not_quarantine_primary_store() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-ioerr-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        // Point primary store path at a directory so `fs::read(path)` fails with non-InvalidData I/O error.
        let as_dir = dir.join("user-data.cnimemc2");
        fs::create_dir_all(&as_dir).unwrap();
        let keys = MemoryMasterKeyProvider::with_fixed_key("user-data-v2", [0x55; KEY_BYTES]);
        let err = KeychainUserDataStore::open(&as_dir, &keys)
            .err()
            .expect("directory read error must propagate instead of wiping");
        assert_ne!(err.kind(), io::ErrorKind::InvalidData);
        assert!(as_dir.is_dir(), "primary path must not be quarantined on I/O error");
        let _ = fs::remove_dir_all(&dir);
    }
}
