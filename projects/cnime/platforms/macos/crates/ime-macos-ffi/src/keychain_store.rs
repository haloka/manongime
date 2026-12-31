use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::rand::fill as random_fill;
use ime_desktop_engine::{PersonalizationState, UserDataBackend};
use ime_p2p_host::{
    CrdtSyncV3Request, CrdtSyncV3Response, CredentialsStore, execute_crdt_sync_v3_on_userdata,
};
use ime_p2p_quic::{
    CNIME_NET_PROTOCOL_VERSION, DEVICE_CREDENTIALS_VERSION, DeviceCredentialsBlob,
};
use ime_user_data::{LearningOutcome, UserData};
use zeroize::Zeroizing;

pub const ENVELOPE_MAGIC: &[u8; 8] = b"CNIMEMC2";
pub const ENVELOPE_VERSION: u32 = 2;
const AAD_LABEL: &[u8] = b"CNIME|macos-keychain-seal|v2";
const KEY_BYTES: usize = 32;
const NONCE_BYTES: usize = 12;
const MAX_ENVELOPE_BYTES: usize = 32 * 1024 * 1024;
const MAX_CREDENTIALS_ENVELOPE_BYTES: usize = 4 * 1024 * 1024;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Supplies the 256-bit wrapping master key for `CNIMEMC2` files.
pub trait MasterKeyProvider: Send + Sync {
    fn load_or_create_key(&self, account: &str) -> io::Result<[u8; KEY_BYTES]>;
}

#[cfg(any(all(target_os = "macos", debug_assertions), test))]
fn should_use_ephemeral_key_env(val: Option<&std::ffi::OsStr>) -> bool {
    val.is_some_and(|v| v == "1")
}

/// Pure in-memory `MasterKeyProvider` for unit tests and non-macOS test hosts.
#[derive(Default)]
pub struct MemoryMasterKeyProvider {
    keys: Mutex<HashMap<String, Zeroizing<[u8; KEY_BYTES]>>>,
}

impl MemoryMasterKeyProvider {
    pub fn with_fixed_key(account: &str, key: [u8; KEY_BYTES]) -> Self {
        let mut keys = HashMap::new();
        keys.insert(account.to_owned(), Zeroizing::new(key));
        Self {
            keys: Mutex::new(keys),
        }
    }
}

impl MasterKeyProvider for MemoryMasterKeyProvider {
    fn load_or_create_key(&self, account: &str) -> io::Result<[u8; KEY_BYTES]> {
        let mut guard = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(existing) = guard.get(account) {
            return Ok(**existing);
        }
        let mut key = Zeroizing::new([0_u8; KEY_BYTES]);
        random_fill(&mut *key).map_err(|_| io::Error::other("RNG failed"))?;
        let out = *key;
        guard.insert(account.to_owned(), key);
        Ok(out)
    }
}

/// In-memory fallback provider used for headless non-macOS hosts and debug/test builds.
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

    use zeroize::Zeroizing;

    #[cfg(any(test, debug_assertions))]
    use super::MemoryMasterKeyProvider;
    use super::{KEY_BYTES, MasterKeyProvider, random_fill};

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

    #[repr(C)]
    struct CfOpaque {
        _p: [u8; 0],
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFAllocatorDefault: CFAllocatorRef;
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: CfOpaque;
        static kCFTypeDictionaryValueCallBacks: CfOpaque;
        fn CFDictionaryCreateMutable(
            allocator: CFAllocatorRef,
            capacity: isize,
            key_callbacks: *const CfOpaque,
            value_callbacks: *const CfOpaque,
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
        #[cfg(any(test, debug_assertions))]
        fallback: MemoryMasterKeyProvider,
    }

    impl KeychainMasterKeyProvider {
        pub fn new() -> Self {
            Self {
                #[cfg(any(test, debug_assertions))]
                fallback: MemoryMasterKeyProvider::default(),
            }
        }

        fn fetch_existing(&self, account: &str) -> io::Result<Option<[u8; KEY_BYTES]>> {
            unsafe {
                let dict = CFDictionaryCreateMutable(
                    kCFAllocatorDefault,
                    5,
                    &raw const kCFTypeDictionaryKeyCallBacks,
                    &raw const kCFTypeDictionaryValueCallBacks,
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
                    let mut key = Zeroizing::new([0_u8; KEY_BYTES]);
                    ptr::copy_nonoverlapping(ptr_bytes, key.as_mut_ptr(), KEY_BYTES);
                    Ok(Some(*key))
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
                    &raw const kCFTypeDictionaryKeyCallBacks,
                    &raw const kCFTypeDictionaryValueCallBacks,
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
            #[cfg(any(test, debug_assertions))]
            if super::should_use_ephemeral_key_env(
                std::env::var_os("CNIME_MACOS_EPHEMERAL_KEY").as_deref(),
            ) {
                return self.fallback.load_or_create_key(account);
            }
            if let Some(key) = self.fetch_existing(account)? {
                return Ok(key);
            }
            let mut key = Zeroizing::new([0_u8; KEY_BYTES]);
            random_fill(&mut *key).map_err(|_| io::Error::other("RNG failed"))?;
            match self.store_new(account, &key) {
                Ok(()) => Ok(*key),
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
    let mut in_out = Zeroizing::new(plaintext.to_vec());
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce_bytes),
        Aad::from(AAD_LABEL),
        &mut *in_out,
    )
    .map_err(|_| io::Error::other("AES-256-GCM seal failed"))?;

    let mut envelope = Vec::with_capacity(8 + 4 + NONCE_BYTES + in_out.len());
    envelope.extend_from_slice(ENVELOPE_MAGIC);
    envelope.extend_from_slice(&ENVELOPE_VERSION.to_le_bytes());
    envelope.extend_from_slice(&nonce_bytes);
    envelope.extend_from_slice(&in_out);
    Ok(envelope)
}

/// Verifies header and decrypts a `CNIMEMC2` envelope in place into a `Zeroizing` buffer.
pub fn unseal_cnimemc2(
    key_bytes: &[u8; KEY_BYTES],
    envelope: &[u8],
) -> io::Result<Zeroizing<Vec<u8>>> {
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
    let mut buf = Zeroizing::new(envelope[24..].to_vec());
    let plain_len = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(AAD_LABEL),
            &mut *buf,
        )
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "CNIMEMC2 authentication failed"))?
        .len();
    buf.truncate(plain_len);
    Ok(buf)
}

fn reject_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to follow symlink for private store path",
        )),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    reject_symlink(dir)?;
    fs::create_dir_all(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "private store directory must be a real directory",
        ));
    }
    set_private_dir_perms(dir);
    Ok(())
}

fn open_private_new(path: &Path) -> io::Result<File> {
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

fn open_private_read(path: &Path) -> io::Result<File> {
    reject_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

fn read_file_bounded(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let file = open_private_read(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "refusing to read non-regular private store file",
        ));
    }
    let mut buf = Vec::new();
    file.take((limit as u64).saturating_add(1))
        .read_to_end(&mut buf)?;
    if buf.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("sealed store exceeds {limit} byte limit"),
        ));
    }
    Ok(buf)
}

#[cfg(unix)]
fn open_private_rw(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    reject_symlink(path)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(not(unix))]
fn open_private_rw(path: &Path) -> io::Result<File> {
    reject_symlink(path)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn write_atomic_file_no_backup(path: &Path, sealed: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    ensure_private_dir(parent)?;
    reject_symlink(path)?;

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
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    set_private_file_perms(path);
    Ok(())
}

/// Removes any previous `.bak` first to close the power-loss window between replacing primary
/// and updating `.bak`, then atomically replaces `path` with `sealed` and writes the **same**
/// new ciphertext to `.bak` so backup recovery can never resurrect an older generation.
fn write_atomic_sealed(path: &Path, sealed: &[u8]) -> io::Result<()> {
    let bak = backup_path(path);
    if let Err(rm_err) = fs::remove_file(&bak) {
        if rm_err.kind() != io::ErrorKind::NotFound {
            return Err(rm_err);
        }
    }
    write_atomic_file_no_backup(path, sealed)?;
    if write_atomic_file_no_backup(&bak, sealed).is_err() {
        // Never leave a partial or stale backup behind if syncing the new backup fails.
        if let Err(rm_err) = fs::remove_file(&bak) {
            if rm_err.kind() != io::ErrorKind::NotFound {
                return Err(rm_err);
            }
        }
    }
    Ok(())
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".bak");
    PathBuf::from(name)
}

fn quarantine_corrupt(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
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
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if !meta.file_type().is_symlink() && meta.is_dir() {
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
    }
}

#[cfg(not(unix))]
fn set_private_dir_perms(_dir: &Path) {}

#[cfg(unix)]
fn set_private_file_perms(file: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = fs::symlink_metadata(file) {
        if !meta.file_type().is_symlink() && meta.is_file() {
            let _ = fs::set_permissions(file, fs::Permissions::from_mode(0o600));
        }
    }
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
        let file = open_private_rw(lock_path)?;
        Ok(Self { _file: file })
    }
}

struct CrdtSyncV3Slot {
    request: Option<CrdtSyncV3Request>,
    response: Option<io::Result<CrdtSyncV3Response>>,
}

/// Lock-safe handoff bridge routing Wave 3 [`CrdtSyncV3Request`] calls onto
/// [`PersonalizationState`]'s single-threaded writer (`KeychainUserDataStore`), ensuring atomic
/// persistence happens on-disk before exporting chunks or acknowledging `ack_done.v3`.
#[derive(Default)]
pub struct CrdtSyncV3Bridge {
    call_lock: Mutex<()>,
    slot: Mutex<Option<CrdtSyncV3Slot>>,
}

impl CrdtSyncV3Bridge {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn execute(
        &self,
        personalization: &PersonalizationState,
        req: CrdtSyncV3Request,
    ) -> io::Result<CrdtSyncV3Response> {
        let _call_guard = self.call_lock.lock().unwrap_or_else(PoisonError::into_inner);
        struct SlotCleanup<'a>(&'a Mutex<Option<CrdtSyncV3Slot>>);
        impl Drop for SlotCleanup<'_> {
            fn drop(&mut self) {
                *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
            }
        }
        let _cleanup = SlotCleanup(&self.slot);
        *self.slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(CrdtSyncV3Slot {
            request: Some(req),
            response: None,
        });
        personalization.sync_crdt_chunks(&[], 0)?;
        let resp = {
            let mut guard = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
            guard.take().and_then(|s| s.response)
        };
        resp.ok_or_else(|| io::Error::other("CRDT v3 sync bridge did not produce a response"))?
    }

    fn take_request(&self) -> Option<CrdtSyncV3Request> {
        let mut guard = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        guard.as_mut().and_then(|s| s.request.take())
    }

    fn put_response(&self, resp: io::Result<CrdtSyncV3Response>) {
        let mut guard = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(slot) = guard.as_mut() {
            slot.response = Some(resp);
        }
    }
}

/// Encrypted per-user `UserData` snapshot store using Keychain + `CNIMEMC2` AES-256-GCM.
pub struct KeychainUserDataStore {
    path: PathBuf,
    _lock: WriterFileLock,
    master_key: Zeroizing<[u8; KEY_BYTES]>,
    data: UserData,
    dirty: bool,
    crdt_v3_bridge: Option<Arc<CrdtSyncV3Bridge>>,
}

impl KeychainUserDataStore {
    pub fn open(path: impl AsRef<Path>, keys: &dyn MasterKeyProvider) -> io::Result<Self> {
        Self::open_internal(path, keys, None)
    }

    pub fn open_with_crdt_v3_bridge(
        path: impl AsRef<Path>,
        keys: &dyn MasterKeyProvider,
        bridge: Arc<CrdtSyncV3Bridge>,
    ) -> io::Result<Self> {
        Self::open_internal(path, keys, Some(bridge))
    }

    fn open_internal(
        path: impl AsRef<Path>,
        keys: &dyn MasterKeyProvider,
        crdt_v3_bridge: Option<Arc<CrdtSyncV3Bridge>>,
    ) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "store path has no parent"))?;
        ensure_private_dir(parent)?;
        let lock = WriterFileLock::acquire(&path.with_extension("writer.lock"))?;
        let master_key = Zeroizing::new(keys.load_or_create_key("user-data-v2")?);
        let data = Self::load_with_recovery(&path, &master_key)?;
        let dirty = data.needs_snapshot_persist();
        Ok(Self {
            path,
            _lock: lock,
            master_key,
            data,
            dirty,
            crdt_v3_bridge,
        })
    }

    fn load_with_recovery(path: &Path, key: &[u8; KEY_BYTES]) -> io::Result<UserData> {
        match read_file_bounded(path, MAX_ENVELOPE_BYTES) {
            Ok(bytes) => {
                match unseal_cnimemc2(key, &bytes)
                    .and_then(|plain| UserData::decode_snapshot(&plain))
                {
                    Ok(mut data) => {
                        // Persist legacy v1..v4 -> v5 upgrades immediately so the newly assigned
                        // `store_id` stabilizes on disk before any restart or CRDT v3 sync.
                        if data.needs_snapshot_persist()
                            && Self::persist_snapshot_bytes(path, key, &data).is_ok()
                        {
                            data.mark_persisted();
                        }
                        return Ok(data);
                    }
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
        match read_file_bounded(&bak, MAX_ENVELOPE_BYTES) {
            Ok(bytes) => {
                match unseal_cnimemc2(key, &bytes)
                    .and_then(|plain| UserData::decode_snapshot(&plain))
                {
                    Ok(mut data) => {
                        // Rotate store_id on corruption fallback so peers perform a safe full sync.
                        data.rotate_store_id();
                        if Self::persist_snapshot_bytes(path, key, &data).is_ok() {
                            data.mark_persisted();
                        }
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
        let mut fresh = UserData::default();
        Self::persist_snapshot_bytes(path, key, &fresh)?;
        fresh.mark_persisted();
        Ok(fresh)
    }

    fn persist_snapshot_bytes(
        path: &Path,
        key: &[u8; KEY_BYTES],
        data: &UserData,
    ) -> io::Result<()> {
        let plain = Zeroizing::new(data.encode_snapshot()?);
        let sealed = seal_cnimemc2(key, &plain)?;
        write_atomic_sealed(path, &sealed)
    }

    fn persist_current(&mut self) -> io::Result<()> {
        Self::persist_snapshot_bytes(&self.path, &self.master_key, &self.data)?;
        self.data.mark_persisted();
        Ok(())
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
        if !self.dirty && !self.data.needs_snapshot_persist() {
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
        // Rotate store_id on snapshot replacement / backup restore so peer causal watermarks
        // force a safe full sync instead of rolling back or skipping mutations.
        restored.rotate_store_id();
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
        if let Some(req) = self.crdt_v3_bridge.as_ref().and_then(|b| b.take_request()) {
            let path = self.path.clone();
            let key = Zeroizing::new(*self.master_key);
            let mut candidate = self.data.clone();
            let res = execute_crdt_sync_v3_on_userdata(
                &mut candidate,
                |data| Self::persist_snapshot_bytes(&path, &key, data),
                &req,
            );
            let changed = match &res {
                Ok(CrdtSyncV3Response::Ok { changed, .. }) => {
                    self.data = candidate;
                    if !self.data.needs_snapshot_persist() {
                        self.dirty = false;
                    }
                    *changed
                }
                Ok(CrdtSyncV3Response::NeedFullSync { .. }) | Err(_) => false,
            };
            if let Some(ref bridge) = self.crdt_v3_bridge {
                bridge.put_response(res);
            }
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

    fn record_subword_choice(
        &mut self,
        stable_id: u64,
        time_bucket: u32,
    ) -> io::Result<LearningOutcome> {
        let out = self
            .data
            .record_subword_choice(stable_id, time_bucket, false);
        if out == LearningOutcome::Updated {
            self.dirty = true;
        }
        Ok(out)
    }
}

/// Fail-closed `CredentialsStore` used in `DegradedFallback` and `PreviewOnly` modes so P2P/Hub
/// code can never read, create, or overwrite `p2p-credentials.cnimemc2` when Keychain is unavailable.
pub struct DisabledCredentialsStore;

impl CredentialsStore for DisabledCredentialsStore {
    fn credentials_filename(&self) -> &str {
        "p2p-credentials.cnimemc2"
    }

    fn load(&self, _path: &Path) -> io::Result<Option<DeviceCredentialsBlob>> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "钥匙串不可用，安全降级模式下已禁止读取协同凭据",
        ))
    }

    fn save(&self, _path: &Path, _blob: &DeviceCredentialsBlob) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "钥匙串不可用，安全降级模式下已禁止写入协同凭据",
        ))
    }

    fn load_or_init(&self, _path: &Path) -> io::Result<DeviceCredentialsBlob> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "钥匙串不可用，安全降级模式下已禁止初始化协同凭据",
        ))
    }
}

/// Structured protocol-version and integrity status of the macOS encrypted P2P credentials store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialsStoreStatus {
    NotInitialized,
    CompatibleV2,
    LegacyNeedsRepairing {
        found_version: Option<u16>,
        expected_version: u16,
        reason: String,
    },
    IncompatibleFuture {
        found_version: Option<u16>,
        expected_version: u16,
        reason: String,
    },
    Corrupted {
        reason: String,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IncompatibleCredentialsKind {
    Legacy,
    Future,
}

const LEGACY_CREDENTIALS_MARKER: &str = "re-pairing required";
const FUTURE_CREDENTIALS_MARKER: &str = "local upgrade required";

/// Returns `true` when `err` represents a Clean-Slate `v2` fail-closed rejection of legacy
/// `< v2` credentials or trusted peers.
#[must_use]
pub fn is_legacy_credentials_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::InvalidData
        && !is_future_credentials_error(err)
        && (err.to_string().contains(LEGACY_CREDENTIALS_MARKER)
            || err.to_string().contains("旧版网络协议凭据"))
}

/// Returns `true` when `err` represents a fail-closed rejection of future `> v2` credentials
/// or trusted peers that must NOT be deleted (user should upgrade this Mac app instead).
#[must_use]
pub fn is_future_credentials_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::InvalidData
        && (err.to_string().contains(FUTURE_CREDENTIALS_MARKER)
            || err.to_string().contains("更新版本的网络协议凭据")
            || err.to_string().contains("更新版本的已配对设备凭据"))
}

fn probe_incompatible_credentials_json(
    plain: &[u8],
) -> Option<(IncompatibleCredentialsKind, Option<u16>, String)> {
    let val: serde_json::Value = serde_json::from_slice(plain).ok()?;
    let obj = val.as_object()?;
    if let Some(ver) = obj.get("version").and_then(serde_json::Value::as_u64) {
        let expected = u64::from(DEVICE_CREDENTIALS_VERSION);
        if ver > expected {
            let found = u16::try_from(ver).ok();
            return Some((
                IncompatibleCredentialsKind::Future,
                found,
                format!(
                    "检测到更新版本的网络协议凭据（v{ver}），当前本机仅支持 v{} 协议。为避免数据丢失已阻止读取与清理，请升级本机 macOS 码农输入法。",
                    CNIME_NET_PROTOCOL_VERSION
                ),
            ));
        }
        if ver < expected {
            let found = u16::try_from(ver).ok();
            return Some((
                IncompatibleCredentialsKind::Legacy,
                found,
                format!(
                    "检测到旧版网络协议凭据（v{ver}），当前版本仅支持纯血 v{} 协议，请清理旧凭据后重新配对。",
                    CNIME_NET_PROTOCOL_VERSION
                ),
            ));
        }
    }
    if let Some(peers) = obj.get("trusted_peers").and_then(serde_json::Value::as_array) {
        let expected_pv = u64::from(CNIME_NET_PROTOCOL_VERSION);
        let mut legacy_hit: Option<(Option<u16>, String)> = None;
        for peer in peers {
            let Some(peer_obj) = peer.as_object() else {
                continue;
            };
            match peer_obj
                .get("protocol_version")
                .and_then(serde_json::Value::as_u64)
            {
                Some(pv) if pv == expected_pv => {}
                Some(pv) if pv > expected_pv => {
                    return Some((
                        IncompatibleCredentialsKind::Future,
                        u16::try_from(pv).ok(),
                        format!(
                            "检测到更新版本的已配对设备凭据（v{pv}），当前本机仅支持 v{} 协议。为避免数据丢失已阻止读取与清理，请升级本机 macOS 码农输入法。",
                            CNIME_NET_PROTOCOL_VERSION
                        ),
                    ));
                }
                Some(pv) => {
                    if legacy_hit.is_none() {
                        legacy_hit = Some((
                            u16::try_from(pv).ok(),
                            format!(
                                "检测到旧版已配对设备凭据（v{pv}），当前版本仅支持纯血 v{} 协议，请清理旧凭据后重新配对。",
                                CNIME_NET_PROTOCOL_VERSION
                            ),
                        ));
                    }
                }
                None => {
                    if legacy_hit.is_none() {
                        legacy_hit = Some((
                            Some(1),
                            format!(
                                "检测到旧版网络协议凭据（v1），当前版本仅支持纯血 v{} 协议，请清理旧凭据后重新配对。",
                                CNIME_NET_PROTOCOL_VERSION
                            ),
                        ));
                    }
                }
            }
        }
        if let Some((found, reason)) = legacy_hit {
            return Some((IncompatibleCredentialsKind::Legacy, found, reason));
        }
    }
    None
}

fn incompatible_credentials_io_error(
    kind: IncompatibleCredentialsKind,
    found_version: Option<u16>,
    reason: &str,
) -> io::Error {
    let ver_label = found_version.map_or_else(|| "unknown".to_owned(), |v| format!("v{v}"));
    let marker = match kind {
        IncompatibleCredentialsKind::Legacy => LEGACY_CREDENTIALS_MARKER,
        IncompatibleCredentialsKind::Future => FUTURE_CREDENTIALS_MARKER,
    };
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "{reason} (found {ver_label}, expected v{}; {marker})",
            CNIME_NET_PROTOCOL_VERSION
        ),
    )
}

/// Encrypted P2P credentials persistence backed by Keychain + `CNIMEMC2`.
pub struct KeychainCredentialsStore {
    keys: Arc<dyn MasterKeyProvider>,
}

impl KeychainCredentialsStore {
    pub fn new(keys: Arc<dyn MasterKeyProvider>) -> Self {
        Self { keys }
    }

    fn decode_sealed_blob(
        key: &[u8; KEY_BYTES],
        raw_env: &[u8],
    ) -> Result<
        DeviceCredentialsBlob,
        (
            io::Error,
            Option<(IncompatibleCredentialsKind, Option<u16>, String)>,
        ),
    > {
        let plain = unseal_cnimemc2(key, raw_env).map_err(|e| (e, None))?;
        match DeviceCredentialsBlob::from_json_bytes(&plain) {
            Ok(blob) => Ok(blob),
            Err(err) => {
                if let Some((kind, found_ver, reason)) =
                    probe_incompatible_credentials_json(&plain)
                {
                    let io_err = incompatible_credentials_io_error(kind, found_ver, &reason);
                    Err((io_err, Some((kind, found_ver, reason))))
                } else {
                    Err((
                        io::Error::new(io::ErrorKind::InvalidData, err.to_string()),
                        None,
                    ))
                }
            }
        }
    }

    fn status_from_incompatible(
        kind: IncompatibleCredentialsKind,
        found_version: Option<u16>,
        reason: String,
    ) -> CredentialsStoreStatus {
        match kind {
            IncompatibleCredentialsKind::Legacy => CredentialsStoreStatus::LegacyNeedsRepairing {
                found_version,
                expected_version: CNIME_NET_PROTOCOL_VERSION,
                reason,
            },
            IncompatibleCredentialsKind::Future => CredentialsStoreStatus::IncompatibleFuture {
                found_version,
                expected_version: CNIME_NET_PROTOCOL_VERSION,
                reason,
            },
        }
    }

    fn inspect_single_file(
        key: &[u8; KEY_BYTES],
        file_path: &Path,
    ) -> Option<CredentialsStoreStatus> {
        match read_file_bounded(file_path, MAX_CREDENTIALS_ENVELOPE_BYTES) {
            Ok(bytes) => Some(match Self::decode_sealed_blob(key, &bytes) {
                Ok(_) => CredentialsStoreStatus::CompatibleV2,
                Err((_err, Some((kind, found_version, reason)))) => {
                    Self::status_from_incompatible(kind, found_version, reason)
                }
                Err((err, None)) => CredentialsStoreStatus::Corrupted {
                    reason: err.to_string(),
                },
            }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => Some(CredentialsStoreStatus::Unavailable {
                reason: err.to_string(),
            }),
        }
    }

    /// Read-only inspection of BOTH primary and `.bak` credentials envelopes (never mutates or
    /// wipes files). Prioritizes `IncompatibleFuture` and `CompatibleV2` over `LegacyNeedsRepairing`
    /// so `reset_legacy_credentials` can never delete a newer valid `v2` or future `> v2` backup.
    #[must_use]
    pub fn inspect_credentials_status(&self, path: &Path) -> CredentialsStoreStatus {
        let key = match self.keys.load_or_create_key("p2p-credentials-v1") {
            Ok(k) => Zeroizing::new(k),
            Err(err) => {
                return CredentialsStoreStatus::Unavailable {
                    reason: err.to_string(),
                };
            }
        };

        let bak = backup_path(path);
        let statuses: Vec<CredentialsStoreStatus> = [path, bak.as_path()]
            .into_iter()
            .filter_map(|p| Self::inspect_single_file(&key, p))
            .collect();

        if statuses.is_empty() {
            return CredentialsStoreStatus::NotInitialized;
        }
        if let Some(future) = statuses
            .iter()
            .find(|s| matches!(s, CredentialsStoreStatus::IncompatibleFuture { .. }))
        {
            return future.clone();
        }
        if statuses
            .iter()
            .any(|s| matches!(s, CredentialsStoreStatus::CompatibleV2))
        {
            return CredentialsStoreStatus::CompatibleV2;
        }
        if let Some(unavail) = statuses
            .iter()
            .find(|s| matches!(s, CredentialsStoreStatus::Unavailable { .. }))
        {
            return unavail.clone();
        }
        if let Some(corrupt) = statuses
            .iter()
            .find(|s| matches!(s, CredentialsStoreStatus::Corrupted { .. }))
        {
            return corrupt.clone();
        }
        statuses
            .into_iter()
            .next()
            .unwrap_or(CredentialsStoreStatus::NotInitialized)
    }

    /// Explicitly removes legacy `< v2` credentials files (`primary` + `.bak`) so the user can
    /// start fresh with Clean-Slate `v2` pairing. Refuses to delete valid `v2` or future `> v2`
    /// credentials.
    pub fn reset_legacy_credentials(&self, path: &Path) -> io::Result<bool> {
        let bak = backup_path(path);
        reject_symlink(path)?;
        reject_symlink(&bak)?;
        match self.inspect_credentials_status(path) {
            CredentialsStoreStatus::LegacyNeedsRepairing { .. } => {
                for target in [path, bak.as_path()] {
                    if let Err(err) = fs::remove_file(target) {
                        if err.kind() != io::ErrorKind::NotFound {
                            return Err(err);
                        }
                    }
                }
                Ok(true)
            }
            CredentialsStoreStatus::CompatibleV2 | CredentialsStoreStatus::NotInitialized => {
                Ok(false)
            }
            CredentialsStoreStatus::IncompatibleFuture { reason, .. } => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                reason,
            )),
            CredentialsStoreStatus::Corrupted { reason }
            | CredentialsStoreStatus::Unavailable { reason } => {
                Err(io::Error::new(io::ErrorKind::InvalidData, reason))
            }
        }
    }
}

impl CredentialsStore for KeychainCredentialsStore {
    fn credentials_filename(&self) -> &str {
        "p2p-credentials.cnimemc2"
    }

    fn load(&self, path: &Path) -> io::Result<Option<DeviceCredentialsBlob>> {
        let key = Zeroizing::new(self.keys.load_or_create_key("p2p-credentials-v1")?);
        match read_file_bounded(path, MAX_CREDENTIALS_ENVELOPE_BYTES) {
            Ok(bytes) => match Self::decode_sealed_blob(&key, &bytes) {
                Ok(blob) => return Ok(Some(blob)),
                Err((legacy_err, Some(_))) => {
                    // Clean-Slate v2 Fail-Closed: never silently upgrade or resurrect legacy v1.
                    return Err(legacy_err);
                }
                Err((primary_err, None)) if primary_err.kind() == io::ErrorKind::InvalidData => {
                    let bak = backup_path(path);
                    match read_file_bounded(&bak, MAX_CREDENTIALS_ENVELOPE_BYTES) {
                        Ok(bak_bytes) => match Self::decode_sealed_blob(&key, &bak_bytes) {
                            Ok(blob) => {
                                let _ = self.save(path, &blob);
                                return Ok(Some(blob));
                            }
                            Err((legacy_err, Some(_))) => return Err(legacy_err),
                            Err((_, None)) => {}
                        },
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                        Err(err) => return Err(err),
                    }
                    return Err(primary_err);
                }
                Err((primary_err, None)) => return Err(primary_err),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
        let bak = backup_path(path);
        match read_file_bounded(&bak, MAX_CREDENTIALS_ENVELOPE_BYTES) {
            Ok(bak_bytes) => {
                let blob = Self::decode_sealed_blob(&key, &bak_bytes).map_err(|(e, _)| e)?;
                let _ = self.save(path, &blob);
                Ok(Some(blob))
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    fn save(&self, path: &Path, blob: &DeviceCredentialsBlob) -> io::Result<()> {
        let key = Zeroizing::new(self.keys.load_or_create_key("p2p-credentials-v1")?);
        let plain = Zeroizing::new(
            blob.to_json_bytes()
                .map_err(|e| io::Error::other(e.to_string()))?,
        );
        let sealed = seal_cnimemc2(&key, &plain)?;
        write_atomic_sealed(path, &sealed)
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;
    use ime_p2p_quic::{MlDsa87Identity, PlatformKind, TrustedPeer};

    #[test]
    fn cnimemc2_roundtrip_and_tamper_rejection() {
        let key = [0x42_u8; KEY_BYTES];
        let payload = b"sensitive user lexicon & bigram data";
        let mut sealed = seal_cnimemc2(&key, payload).unwrap();
        assert_eq!(&sealed[..8], ENVELOPE_MAGIC);
        assert_eq!(unseal_cnimemc2(&key, &sealed).unwrap().as_slice(), payload);

        // Tamper one byte in ciphertext -> authentication must fail.
        let last = sealed.len() - 1;
        sealed[last] ^= 0xFF;
        assert!(unseal_cnimemc2(&key, &sealed).is_err());
    }

    #[test]
    fn ephemeral_key_env_requires_exact_one_and_debug_or_test() {
        assert!(should_use_ephemeral_key_env(Some(OsStr::new("1"))));
        assert!(!should_use_ephemeral_key_env(Some(OsStr::new("0"))));
        assert!(!should_use_ephemeral_key_env(Some(OsStr::new(""))));
        assert!(!should_use_ephemeral_key_env(Some(OsStr::new("true"))));
        assert!(!should_use_ephemeral_key_env(Some(OsStr::new(" 1 "))));
        assert!(!should_use_ephemeral_key_env(None));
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
            let outcome = store
                .record_composed_term(100, "码农输入法", "ma nong shu ru fa")
                .unwrap();
            assert_eq!(outcome, LearningOutcome::Updated);
            assert!(store.has_unwritten_learning());
            store.flush().unwrap();
            // Second flush updates primary and backup to latest ciphertext.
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
    fn keychain_credentials_store_backup_never_resurrects_revoked_peer_or_old_token() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-cred-norevive-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let keys = Arc::new(MemoryMasterKeyProvider::default());
        let store = KeychainCredentialsStore::new(keys);
        let path = dir.join(store.credentials_filename());

        let pc_id = MlDsa87Identity::generate().unwrap();
        let phone_id = MlDsa87Identity::generate().unwrap();
        let phone_device_id = [0x34_u8; 16];
        let trusted_phone = TrustedPeer {
            device_id: phone_device_id,
            device_name: "MyPhone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: phone_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: phone_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        };
        trusted_phone.validate().unwrap();

        // Generation 1: paired phone + linked Hub device_token.
        let mut gen1 = DeviceCredentialsBlob::new_unlinked([0x11; 16], &pc_id);
        gen1.device_token = Some([0xAA; 32]);
        gen1.trusted_peers.push(trusted_phone);
        store.save(&path, &gen1).unwrap();

        // Generation 2: phone revoked + Hub unlinked.
        let mut gen2 = gen1.clone();
        gen2.device_token = None;
        gen2.trusted_peers.clear();
        gen2.revoked_peer_ids.push(phone_device_id);
        store.save(&path, &gen2).unwrap();

        // Corrupt primary: fallback to `.bak` must yield Generation 2 (never resurrect Gen 1).
        fs::write(&path, b"corrupted-primary-bytes").unwrap();
        let recovered = store.load(&path).unwrap().unwrap();
        assert!(recovered.trusted_peers.is_empty());
        assert!(recovered.device_token.is_none());
        assert!(recovered.revoked_peer_ids.contains(&phone_device_id));

        // Delete primary completely: fallback to `.bak` must still yield Generation 2.
        fs::remove_file(&path).unwrap();
        let recovered2 = store.load(&path).unwrap().unwrap();
        assert!(recovered2.trusted_peers.is_empty());
        assert!(recovered2.device_token.is_none());
        assert!(recovered2.revoked_peer_ids.contains(&phone_device_id));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_file_bounded_rejects_oversized_file() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-bounded-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let p = dir.join("big.bin");
        fs::write(&p, vec![0xAB_u8; 128]).unwrap();
        assert_eq!(read_file_bounded(&p, 128).unwrap().len(), 128);
        let err = read_file_bounded(&p, 64).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn private_store_rejects_symlink_paths() {
        use std::os::unix::fs::symlink;

        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-symlink-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.bin");
        fs::write(&real, b"hello").unwrap();
        let link = dir.join("link.bin");
        symlink(&real, &link).unwrap();

        assert_eq!(
            read_file_bounded(&link, 1024).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            open_private_rw(&link).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            write_atomic_file_no_backup(&link, b"new").unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(fs::read(&real).unwrap(), b"hello");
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
        // Point primary store path at a directory so bounded read fails with non-InvalidData I/O error.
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

    #[test]
    fn keychain_credentials_store_rejects_legacy_v1_fail_closed_and_supports_explicit_reset() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-cred-v1-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let key = [0x33_u8; KEY_BYTES];
        let keys = Arc::new(MemoryMasterKeyProvider::with_fixed_key(
            "p2p-credentials-v1",
            key,
        ));
        let store = KeychainCredentialsStore::new(keys);
        let path = dir.join(store.credentials_filename());

        assert_eq!(
            store.inspect_credentials_status(&path),
            CredentialsStoreStatus::NotInitialized
        );

        // 1. Seal a legacy v1 blob (version == 1, plus legacy peer missing protocol_version).
        let id = MlDsa87Identity::generate().unwrap();
        let peer_id = MlDsa87Identity::generate().unwrap();
        let mut blob_val = serde_json::to_value(DeviceCredentialsBlob::new_unlinked([0x21; 16], &id)).unwrap();
        blob_val["version"] = serde_json::json!(1);
        blob_val["trusted_peers"] = serde_json::json!([{
            "device_id": vec![0x44_u8; 16],
            "device_name": "LegacyPhone",
            "platform": "android",
            "can_serve_compute": false,
            "pubkey_sha384": peer_id.fingerprint_sha384().to_vec(),
            "mldsa87_pubkey": peer_id.public_key_bytes().to_vec(),
        }]);
        let sealed_v1 = seal_cnimemc2(&key, &serde_json::to_vec(&blob_val).unwrap()).unwrap();
        write_atomic_sealed(&path, &sealed_v1).unwrap();

        // Fail-closed on both load() and load_or_init() (never auto-upgrades or clobbers).
        let load_err = store.load(&path).unwrap_err();
        assert!(is_legacy_credentials_error(&load_err), "unexpected error: {load_err}");
        let init_err = store.load_or_init(&path).unwrap_err();
        assert!(is_legacy_credentials_error(&init_err), "load_or_init must stay fail-closed: {init_err}");
        assert!(path.exists(), "fail-closed load must not delete credentials automatically");

        match store.inspect_credentials_status(&path) {
            CredentialsStoreStatus::LegacyNeedsRepairing {
                found_version,
                expected_version,
                ..
            } => {
                assert_eq!(found_version, Some(1));
                assert_eq!(expected_version, CNIME_NET_PROTOCOL_VERSION);
            }
            other => panic!("expected LegacyNeedsRepairing, got {other:?}"),
        }

        // 2. Explicit reset removes legacy primary + .bak so clean v2 credentials can initialize.
        assert!(store.reset_legacy_credentials(&path).unwrap());
        assert!(!path.exists());
        assert!(!backup_path(&path).exists());
        assert_eq!(
            store.inspect_credentials_status(&path),
            CredentialsStoreStatus::NotInitialized
        );

        let fresh_v2 = store.load_or_init(&path).unwrap();
        assert_eq!(fresh_v2.version, DEVICE_CREDENTIALS_VERSION);
        assert_eq!(
            store.inspect_credentials_status(&path),
            CredentialsStoreStatus::CompatibleV2
        );

        // 3. reset_legacy_credentials must refuse to delete valid v2 credentials.
        assert!(!store.reset_legacy_credentials(&path).unwrap());
        assert!(path.exists());

        // 4. Version 2 envelope carrying a non-v2 peer is also fail-closed.
        let mut mixed_val = serde_json::to_value(&fresh_v2).unwrap();
        mixed_val["trusted_peers"] = serde_json::json!([{
            "device_id": vec![0x55_u8; 16],
            "device_name": "OldPeer",
            "platform": "android",
            "can_serve_compute": false,
            "pubkey_sha384": peer_id.fingerprint_sha384().to_vec(),
            "mldsa87_pubkey": peer_id.public_key_bytes().to_vec(),
            "protocol_version": 1
        }]);
        let sealed_mixed = seal_cnimemc2(&key, &serde_json::to_vec(&mixed_val).unwrap()).unwrap();
        write_atomic_sealed(&path, &sealed_mixed).unwrap();
        let mixed_err = store.load(&path).unwrap_err();
        assert!(is_legacy_credentials_error(&mixed_err), "mixed v1 peer must fail closed: {mixed_err}");
        assert!(matches!(
            store.inspect_credentials_status(&path),
            CredentialsStoreStatus::LegacyNeedsRepairing {
                found_version: Some(1),
                expected_version: 2,
                ..
            }
        ));

        // 5. Future v3 envelope must fail closed as IncompatibleFuture and NEVER be deleted by reset.
        let mut future_val = serde_json::to_value(&fresh_v2).unwrap();
        future_val["version"] = serde_json::json!(3);
        let sealed_v3 = seal_cnimemc2(&key, &serde_json::to_vec(&future_val).unwrap()).unwrap();
        write_atomic_sealed(&path, &sealed_v3).unwrap();

        let future_err = store.load(&path).unwrap_err();
        assert!(is_future_credentials_error(&future_err), "future v3 must fail closed as future: {future_err}");
        assert!(!is_legacy_credentials_error(&future_err), "future v3 must never be classified as legacy");
        assert!(matches!(
            store.inspect_credentials_status(&path),
            CredentialsStoreStatus::IncompatibleFuture {
                found_version: Some(3),
                expected_version: 2,
                ..
            }
        ));
        let reset_future_err = store.reset_legacy_credentials(&path).unwrap_err();
        assert_eq!(reset_future_err.kind(), io::ErrorKind::PermissionDenied);
        assert!(path.exists(), "future v3 primary credentials must remain intact");
        assert!(backup_path(&path).exists(), "future v3 backup credentials must remain intact");
        assert_eq!(fs::read(&path).unwrap(), sealed_v3);

        // 6. Version 2 envelope carrying a future v3 peer is also protected as IncompatibleFuture.
        let mut future_peer_val = serde_json::to_value(&fresh_v2).unwrap();
        future_peer_val["trusted_peers"] = serde_json::json!([{
            "device_id": vec![0x66_u8; 16],
            "device_name": "FuturePhone",
            "platform": "android",
            "can_serve_compute": false,
            "pubkey_sha384": peer_id.fingerprint_sha384().to_vec(),
            "mldsa87_pubkey": peer_id.public_key_bytes().to_vec(),
            "protocol_version": 3
        }]);
        let sealed_future_peer =
            seal_cnimemc2(&key, &serde_json::to_vec(&future_peer_val).unwrap()).unwrap();
        write_atomic_sealed(&path, &sealed_future_peer).unwrap();
        assert!(matches!(
            store.inspect_credentials_status(&path),
            CredentialsStoreStatus::IncompatibleFuture {
                found_version: Some(3),
                expected_version: 2,
                ..
            }
        ));
        assert!(store.reset_legacy_credentials(&path).is_err());
        assert_eq!(fs::read(&path).unwrap(), sealed_future_peer);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn inspect_and_reset_protect_v2_or_future_v3_backup_when_primary_is_legacy_v1() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-cred-bak-protect-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let key = [0x41_u8; KEY_BYTES];
        let keys = Arc::new(MemoryMasterKeyProvider::with_fixed_key(
            "p2p-credentials-v1",
            key,
        ));
        let store = KeychainCredentialsStore::new(keys);
        let path = dir.join(store.credentials_filename());
        let bak = backup_path(&path);

        let id = MlDsa87Identity::generate().unwrap();
        let base_v2 = DeviceCredentialsBlob::new_unlinked([0x71; 16], &id);

        let mut v1_val = serde_json::to_value(&base_v2).unwrap();
        v1_val["version"] = serde_json::json!(1);
        let sealed_v1 = seal_cnimemc2(&key, &serde_json::to_vec(&v1_val).unwrap()).unwrap();

        let sealed_v2 = seal_cnimemc2(&key, &base_v2.to_json_bytes().unwrap()).unwrap();

        let mut v3_val = serde_json::to_value(&base_v2).unwrap();
        v3_val["version"] = serde_json::json!(3);
        let sealed_v3 = seal_cnimemc2(&key, &serde_json::to_vec(&v3_val).unwrap()).unwrap();

        // Case A: primary is stale v1 while `.bak` holds valid v2 -> prioritize CompatibleV2 and refuse delete.
        fs::write(&path, &sealed_v1).unwrap();
        fs::write(&bak, &sealed_v2).unwrap();
        assert_eq!(
            store.inspect_credentials_status(&path),
            CredentialsStoreStatus::CompatibleV2
        );
        assert!(!store.reset_legacy_credentials(&path).unwrap());
        assert_eq!(fs::read(&path).unwrap(), sealed_v1);
        assert_eq!(fs::read(&bak).unwrap(), sealed_v2);

        // Case B: primary is stale v1 while `.bak` holds future v3 -> prioritize IncompatibleFuture and refuse delete.
        fs::write(&path, &sealed_v1).unwrap();
        fs::write(&bak, &sealed_v3).unwrap();
        assert!(matches!(
            store.inspect_credentials_status(&path),
            CredentialsStoreStatus::IncompatibleFuture {
                found_version: Some(3),
                expected_version: 2,
                ..
            }
        ));
        let err = store.reset_legacy_credentials(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&path).unwrap(), sealed_v1);
        assert_eq!(fs::read(&bak).unwrap(), sealed_v3);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keychain_user_data_store_replace_snapshot_rotates_store_id_and_crdt_v3_persists_before_export() {
        use ime_user_data::{TermInput, derive_node_id};

        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-crdt-v3-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("user-data.cnimemc2");
        let keys = Arc::new(MemoryMasterKeyProvider::with_fixed_key(
            "user-data-v2",
            [0x88; KEY_BYTES],
        ));
        let bridge = Arc::new(CrdtSyncV3Bridge::new());

        let open_path = path.clone();
        let open_keys = Arc::clone(&keys);
        let open_bridge = Arc::clone(&bridge);
        let personalization = PersonalizationState::open_with_backend(
            move || {
                let store = KeychainUserDataStore::open_with_crdt_v3_bridge(
                    &open_path,
                    open_keys.as_ref(),
                    Arc::clone(&open_bridge),
                )?;
                Ok(Box::new(store))
            },
            true,
            None,
        )
        .unwrap();

        // 1. Record an unflushed local learning pair on macOS, then execute CRDT v3 sync:
        //    must persist to disk BEFORE exporting chunks.
        personalization.record_next_word_pair("编码", "测试");

        let mut mobile = UserData::default();
        mobile.set_node_id(derive_node_id(b"mobile-crdt-v3"));
        mobile
            .add_explicit(TermInput::new("手机端词条", "shou ji duan ci tiao"))
            .unwrap();
        mobile.mark_persisted();
        let mobile_batch = mobile
            .export_sync_chunks_v2(0, None, None, None, 1024 * 1024)
            .unwrap();
        assert!(!mobile_batch.chunks.is_empty());

        let req = CrdtSyncV3Request {
            peer_since_seq: 0,
            expected_store_id_hex: None,
            expected_clear_epoch: None,
            expected_clear_all_epoch: None,
            incoming_chunks_v2: mobile_batch.chunks.clone(),
        };
        let resp = bridge.execute(&personalization, req).unwrap();
        let (store_id_after_sync, max_seq) = match resp {
            CrdtSyncV3Response::Ok {
                changed,
                digest,
                outgoing_chunks_v2,
                batch_max_seq,
                has_more,
            } => {
                assert!(changed, "incoming mobile term should mutate macOS store");
                assert!(!has_more);
                assert!(digest.persisted_mutation_seq >= batch_max_seq);
                assert!(!outgoing_chunks_v2.is_empty());
                assert!(mobile.apply_sync_chunks_v2(&outgoing_chunks_v2).unwrap());
                (digest.store_id_hex, batch_max_seq)
            }
            other => panic!("expected CrdtSyncV3Response::Ok, got {other:?}"),
        };

        // 2. Replaying identical incoming chunks at watermark must be idempotent (no ping-pong).
        let replay_req = CrdtSyncV3Request {
            peer_since_seq: max_seq,
            expected_store_id_hex: Some(store_id_after_sync.clone()),
            expected_clear_epoch: Some(personalization.full_snapshot().clear_epoch()),
            expected_clear_all_epoch: Some(personalization.full_snapshot().clear_all_epoch()),
            incoming_chunks_v2: mobile_batch.chunks,
        };
        match bridge.execute(&personalization, replay_req).unwrap() {
            CrdtSyncV3Response::Ok {
                changed,
                digest,
                outgoing_chunks_v2,
                ..
            } => {
                assert!(!changed, "idempotent replay must not bump mutation seq");
                assert!(outgoing_chunks_v2.is_empty());
                assert_eq!(digest.next_mutation_seq, max_seq);
            }
            other => panic!("expected idempotent Ok, got {other:?}"),
        }

        // 3. Verify replace_snapshot rotates store_id so old watermark triggers a fresh full export.
        let mut backup = UserData::default();
        backup
            .add_explicit(TermInput::new("备份词条", "bei fen ci tiao"))
            .unwrap();
        let backup_orig_store_id = backup.store_id_hex();
        personalization.replace_snapshot(backup).unwrap();

        let post_restore_store_id = personalization.full_snapshot().store_id_hex();
        assert_ne!(
            post_restore_store_id, store_id_after_sync,
            "replace_snapshot must rotate store_id away from previous live store_id"
        );
        assert_ne!(
            post_restore_store_id, backup_orig_store_id,
            "replace_snapshot must rotate store_id away from imported backup's store_id"
        );

        let after_restore_req = CrdtSyncV3Request {
            peer_since_seq: max_seq,
            expected_store_id_hex: Some(store_id_after_sync),
            expected_clear_epoch: None,
            expected_clear_all_epoch: None,
            incoming_chunks_v2: Vec::new(),
        };
        match bridge.execute(&personalization, after_restore_req).unwrap() {
            CrdtSyncV3Response::Ok {
                digest,
                outgoing_chunks_v2,
                ..
            } => {
                assert_eq!(digest.store_id_hex, post_restore_store_id);
                assert!(
                    !outgoing_chunks_v2.is_empty(),
                    "mismatched old store_id after backup restore must force full export"
                );
            }
            other => panic!("expected full export Ok after store_id rotation, got {other:?}"),
        }

        drop(personalization);
        // Reopening directly from disk verifies the merged mobile term + backup term were durably saved.
        let reopened = KeychainUserDataStore::open(&path, keys.as_ref()).unwrap();
        assert_eq!(reopened.data().store_id_hex(), post_restore_store_id);
        drop(reopened);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keychain_user_data_store_upgrades_v4_snapshot_to_v5_and_stabilizes_store_id_across_restarts() {
        fn crc32_ieee(bytes: &[u8]) -> u32 {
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

        fn build_v4_snapshot(ud: &UserData) -> Vec<u8> {
            let v5 = ud.encode_snapshot().unwrap();
            let mut val: serde_json::Value = serde_json::from_slice(&v5[16..]).unwrap();
            let obj = val.as_object_mut().unwrap();
            obj.insert("schema_version".to_owned(), serde_json::json!(4));
            obj.remove("store_id");
            obj.remove("next_mutation_seq");
            obj.remove("tombstone_seqs");
            obj.remove("source_revocation_seqs");
            obj.remove("term_seqs");
            obj.remove("learned_candidate_seqs");
            obj.remove("contextual_entry_seqs");
            obj.remove("new_term_evidence_seqs");
            obj.remove("next_word_pair_seqs");
            let payload = serde_json::to_vec(&val).unwrap();
            let mut raw = Vec::with_capacity(16 + payload.len());
            raw.extend_from_slice(&v5[..8]);
            raw.extend_from_slice(&4_u32.to_le_bytes());
            raw.extend_from_slice(&crc32_ieee(&payload).to_le_bytes());
            raw.extend_from_slice(&payload);
            raw
        }

        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-v4-upgrade-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let key = [0x61_u8; KEY_BYTES];
        let keys = MemoryMasterKeyProvider::with_fixed_key("user-data-v2", key);

        // Verify both non-empty and empty v4 snapshots persist v5 on open and keep store_id stable.
        for (idx, populate) in [true, false].into_iter().enumerate() {
            let path = dir.join(format!("user-data-{idx}.cnimemc2"));
            let mut seed = UserData::default();
            seed.set_node_id([0x22; 8]);
            if populate {
                seed.record_composed_term(100, "升级词条", "sheng ji ci tiao", false);
            }
            let v4_bytes = build_v4_snapshot(&seed);
            let decoded_v4 = UserData::decode_snapshot(&v4_bytes).unwrap();
            assert!(
                decoded_v4.needs_snapshot_persist(),
                "raw decoded v4 snapshot must require v5 persist"
            );

            let sealed_v4 = seal_cnimemc2(&key, &v4_bytes).unwrap();
            write_atomic_sealed(&path, &sealed_v4).unwrap();

            // First open upgrades v4 -> v5 on disk immediately and clears needs_snapshot_persist().
            let store1 = KeychainUserDataStore::open(&path, &keys).unwrap();
            assert!(!store1.data().needs_snapshot_persist());
            assert!(!store1.has_unwritten_learning());
            assert_eq!(
                store1.data().persisted_mutation_seq(),
                store1.data().next_mutation_seq()
            );
            let stable_store_id = store1.data().store_id_hex();
            assert!(!stable_store_id.is_empty());
            drop(store1);

            // Inspect on-disk snapshot version directly: must now be schema version 5.
            let disk_sealed = fs::read(&path).unwrap();
            let disk_plain = unseal_cnimemc2(&key, &disk_sealed).unwrap();
            let on_disk_version = u32::from_le_bytes(disk_plain[8..12].try_into().unwrap());
            assert_eq!(on_disk_version, 5, "upgraded snapshot on disk must be v5");

            // Second open (simulated restart) must preserve the exact same store_id without drift.
            let store2 = KeychainUserDataStore::open(&path, &keys).unwrap();
            assert!(!store2.data().needs_snapshot_persist());
            assert_eq!(
                store2.data().store_id_hex(),
                stable_store_id,
                "store_id must remain stable across restarts after v4->v5 upgrade (populate={populate})"
            );
            drop(store2);
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keychain_credentials_store_deserializes_legacy_v2_blob_without_mini_sdr_fields() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-cred-v2-compat-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let key = [0x51_u8; KEY_BYTES];
        let keys = Arc::new(MemoryMasterKeyProvider::with_fixed_key(
            "p2p-credentials-v1",
            key,
        ));
        let store = KeychainCredentialsStore::new(keys);
        let path = dir.join(store.credentials_filename());

        let pc_id = MlDsa87Identity::generate().unwrap();
        let phone_id = MlDsa87Identity::generate().unwrap();
        let old_v2_json = serde_json::json!({
            "version": DEVICE_CREDENTIALS_VERSION,
            "device_id": vec![0x1A_u8; 16],
            "mldsa87_seed": pc_id.seed().to_vec(),
            "device_token": serde_json::Value::Null,
            "hub_base_url": "https://imehub.example.invalid",
            "trusted_peers": [{
                "device_id": vec![0x2B_u8; 16],
                "device_name": "LegacyV2Phone",
                "platform": "android",
                "can_serve_compute": false,
                "pubkey_sha384": phone_id.fingerprint_sha384().to_vec(),
                "mldsa87_pubkey": phone_id.public_key_bytes().to_vec(),
                "hub_only": false,
                "protocol_version": CNIME_NET_PROTOCOL_VERSION
            }]
        });
        let sealed = seal_cnimemc2(&key, &serde_json::to_vec(&old_v2_json).unwrap()).unwrap();
        write_atomic_sealed(&path, &sealed).unwrap();

        assert_eq!(
            store.inspect_credentials_status(&path),
            CredentialsStoreStatus::CompatibleV2
        );
        let loaded = store.load(&path).unwrap().expect("old v2 blob must load");
        assert_eq!(loaded.version, DEVICE_CREDENTIALS_VERSION);
        assert_eq!(loaded.trusted_peers.len(), 1);
        let peer = &loaded.trusted_peers[0];
        assert_eq!(peer.device_name, "LegacyV2Phone");
        assert!(peer.ed25519_pubkey.is_none());
        assert!(peer.peer_caps.is_empty());
        assert!(!peer.force_cnsa2_strict);
        assert!(loaded.revoked_ed25519_tombstones.is_empty());
        assert!(loaded.sdr_relay_map_v3.is_none());
        assert_eq!(loaded.sdr_relay_map_v3_seq, 0);
        assert!(loaded.sdr_relay_map_v3_sha384.is_none());
        assert!(loaded.sdr_relay_map_v3_hub_url.is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn keychain_credentials_store_roundtrips_extended_mini_sdr_fields() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-mc-cred-minisdr-rt-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).unwrap();
        let key = [0x52_u8; KEY_BYTES];
        let keys = Arc::new(MemoryMasterKeyProvider::with_fixed_key(
            "p2p-credentials-v1",
            key,
        ));
        let store = KeychainCredentialsStore::new(keys);
        let path = dir.join(store.credentials_filename());

        let pc_id = MlDsa87Identity::generate().unwrap();
        let phone_id = MlDsa87Identity::generate().unwrap();
        let ed_pk = [0x6A_u8; 32];
        let revoked_ed_pk = [0x7B_u8; 32];
        let revoked_owner_fp = vec![0x8C_u8; 48];
        let relay_map_sha384 = vec![0x9D_u8; 48];
        let obf_key_b64 = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"; // 32 zero bytes b64url
        let sig_b64 = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"; // 64 zero bytes b64url

        let extended_json = serde_json::json!({
            "version": DEVICE_CREDENTIALS_VERSION,
            "device_id": vec![0x3C_u8; 16],
            "mldsa87_seed": pc_id.seed().to_vec(),
            "device_token": serde_json::Value::Null,
            "hub_base_url": "https://imehub.example.invalid",
            "trusted_peers": [{
                "device_id": vec![0x4D_u8; 16],
                "device_name": "MiniSdrPhone",
                "platform": "android",
                "can_serve_compute": false,
                "pubkey_sha384": phone_id.fingerprint_sha384().to_vec(),
                "mldsa87_pubkey": phone_id.public_key_bytes().to_vec(),
                "hub_only": false,
                "protocol_version": CNIME_NET_PROTOCOL_VERSION,
                "ed25519_pubkey": ed_pk.to_vec(),
                "peer_caps": ["minisdr_ime_v1", "hyb768", "cnur_v3", "fec_burst_v1", "aa_dedup_v1"],
                "force_cnsa2_strict": true
            }],
            "revoked_ed25519_tombstones": [{
                "ed25519_pubkey": revoked_ed_pk.to_vec(),
                "owner_pubkey_sha384": revoked_owner_fp.clone()
            }],
            "sdr_relay_map_v3": {
                "version": 3,
                "map_seq": 4,
                "generated_at": 1700000000_i64,
                "expires_at": 1700003600_i64,
                "nodes": [{
                    "id": "synth-relay-1",
                    "region": "test-region",
                    "signal_base_url": "https://relay.example.invalid",
                    "relay_ws_base_url": "wss://relay.example.invalid",
                    "stun_addrs": ["198.51.100.10:3478"],
                    "udp_relay_addr": "198.51.100.10:3478",
                    "udp_relay_v3_addr": "198.51.100.10:3479",
                    "udp_v3_obf_key_b64": obf_key_b64,
                    "priority": 10,
                    "protocol_version": 2
                }],
                "kid": "k1",
                "signature_b64": sig_b64
            },
            "sdr_relay_map_v3_seq": 4,
            "sdr_relay_map_v3_sha384": relay_map_sha384.clone(),
            "sdr_relay_map_v3_hub_url": "https://imehub.example.invalid"
        });
        let blob = DeviceCredentialsBlob::from_json_bytes(
            &serde_json::to_vec(&extended_json).unwrap(),
        )
        .expect("extended v2 blob with mini-sdr fields must deserialize");
        store.save(&path, &blob).unwrap();

        assert_eq!(
            store.inspect_credentials_status(&path),
            CredentialsStoreStatus::CompatibleV2
        );
        let assert_extended = |loaded: &DeviceCredentialsBlob| {
            assert_eq!(loaded.version, DEVICE_CREDENTIALS_VERSION);
            assert_eq!(loaded.trusted_peers.len(), 1);
            let peer = &loaded.trusted_peers[0];
            assert_eq!(peer.ed25519_pubkey, Some(ed_pk));
            assert_eq!(
                peer.peer_caps,
                vec![
                    "minisdr_ime_v1".to_owned(),
                    "hyb768".to_owned(),
                    "cnur_v3".to_owned(),
                    "fec_burst_v1".to_owned(),
                    "aa_dedup_v1".to_owned(),
                ]
            );
            assert!(peer.force_cnsa2_strict);
            assert_eq!(loaded.revoked_ed25519_tombstones.len(), 1);
            assert_eq!(loaded.revoked_ed25519_tombstones[0].ed25519_pubkey, revoked_ed_pk);
            assert_eq!(
                loaded.revoked_ed25519_tombstones[0].owner_pubkey_sha384,
                revoked_owner_fp
            );
            let rm = loaded
                .sdr_relay_map_v3
                .as_ref()
                .expect("sdr_relay_map_v3 must round-trip");
            assert_eq!(rm.version, 3);
            assert_eq!(rm.map_seq, 4);
            assert_eq!(rm.nodes.len(), 1);
            assert_eq!(
                rm.nodes[0].udp_relay_v3_addr.as_deref(),
                Some("198.51.100.10:3479")
            );
            assert_eq!(loaded.sdr_relay_map_v3_seq, 4);
            assert_eq!(loaded.sdr_relay_map_v3_sha384.as_deref(), Some(relay_map_sha384.as_slice()));
            assert_eq!(
                loaded.sdr_relay_map_v3_hub_url.as_deref(),
                Some("https://imehub.example.invalid")
            );

            // Redacted Debug must not expose relay node URLs or IPs (SAFE-001).
            let debug_repr = format!("{loaded:?}");
            assert!(!debug_repr.contains("198.51.100.10"));
            assert!(!debug_repr.contains("relay.example.invalid"));
        };

        let loaded_primary = store.load(&path).unwrap().unwrap();
        assert_extended(&loaded_primary);

        // Corrupt primary and verify `.bak` also preserves all extended mini-sdr fields.
        fs::write(&path, b"corrupted-primary-mini-sdr").unwrap();
        let loaded_backup = store.load(&path).unwrap().unwrap();
        assert_extended(&loaded_backup);

        let _ = fs::remove_dir_all(&dir);
    }
}
