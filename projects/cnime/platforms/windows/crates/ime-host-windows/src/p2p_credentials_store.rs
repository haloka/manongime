use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering};

use ime_p2p_quic::{DeviceCredentialsBlob, MlDsa87Identity};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom, CRYPT_INTEGER_BLOB,
    CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::Win32::Storage::FileSystem::{REPLACEFILE_WRITE_THROUGH, ReplaceFileW};
use windows::core::PCWSTR;
use zeroize::Zeroize;

const PQC_CREDS_MAGIC: &[u8; 8] = b"CNIMEPQ1";
const PQC_DPAPI_ENTROPY: &[u8] = b"CNIME|p2p-pqc-creds|v1";
const MAX_CREDS_FILE_BYTES: usize = 4 * 1024 * 1024;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn backup_path(path: &Path) -> PathBuf {
    path.with_extension("dpapi.bak")
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn ensure_no_reparse_point(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink()
                || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing to traverse reparse point: {}", path.display()),
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn ensure_parent_not_reparse(path: &Path) -> io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    if parent.as_os_str().is_empty() {
        return Ok(());
    }
    // Check `parent` directly; if `parent` does not exist yet (before `create_dir_all`),
    // walk up to the nearest existing ancestor so creating nested subdirectories cannot
    // traverse a junction or symlink.
    let mut cur = Some(parent);
    while let Some(dir) = cur {
        if dir.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(dir) {
            Ok(meta) => {
                if meta.file_type().is_symlink()
                    || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!(
                            "refusing to traverse reparse point parent: {}",
                            dir.display()
                        ),
                    ));
                }
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                cur = dir.parent();
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn write_temp_file(tmp_path: &Path, payload: &[u8]) -> io::Result<()> {
    ensure_no_reparse_point(tmp_path)?;
    let write_res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(tmp_path)?;
        file.write_all(payload)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(tmp_path);
        return Err(err);
    }
    Ok(())
}

fn publish_temp_replacing_no_backup(target: &Path, tmp_path: &Path) -> io::Result<()> {
    ensure_no_reparse_point(target)?;
    let target_exists = match fs::symlink_metadata(target) {
        Ok(meta) => {
            if meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing to overwrite directory: {}", target.display()),
                ));
            }
            true
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(err) => return Err(err),
    };

    if target_exists {
        let cur_w = wide_path(target);
        let tmp_w = wide_path(tmp_path);
        // SAFETY: both NUL-terminated UTF-16 path buffers stay live for ReplaceFileW.
        // Passing `PCWSTR::null()` as backup prevents demoting an older (potentially revoked)
        // credential generation into `.dpapi.bak`.
        let replaced = unsafe {
            ReplaceFileW(
                PCWSTR(cur_w.as_ptr()),
                PCWSTR(tmp_w.as_ptr()),
                PCWSTR::null(),
                REPLACEFILE_WRITE_THROUGH,
                None,
                None,
            )
        };
        if let Err(err) = replaced {
            return Err(io::Error::other(err.to_string()));
        }
        Ok(())
    } else {
        fs::rename(tmp_path, target)
    }
}

fn remove_file_if_present_no_reparse(path: &Path) -> io::Result<()> {
    ensure_no_reparse_point(path)?;
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

pub(crate) fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
    // SAFETY: `bytes` is a valid writable byte slice for the duration of BCryptGenRandom.
    unsafe { BCryptGenRandom(None, bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(|e| io::Error::other(e.to_string()))
}

/// Saves `DeviceCredentialsBlob` (including the 32-byte ML-DSA-87 seed, Bearer token, and
/// trusted peer public keys) encrypted with Windows DPAPI (`CryptProtectData`), using atomic
/// write-through temp files and mirroring the SAME newly committed ciphertext into `.dpapi.bak`
/// so single-file corruption recovery can never resurrect a revoked peer or old `device_token`.
pub fn save_credentials(path: &Path, blob: &DeviceCredentialsBlob) -> io::Result<()> {
    ensure_parent_not_reparse(path)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
        ensure_no_reparse_point(parent)?;
    }
    let backup = backup_path(path);
    ensure_no_reparse_point(path)?;
    ensure_no_reparse_point(&backup)?;

    let mut plain = blob
        .to_json_bytes()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let protected_res = protect(&plain);
    plain.zeroize();
    let protected = protected_res?;

    let mut payload = Vec::with_capacity(PQC_CREDS_MAGIC.len() + protected.len());
    payload.extend_from_slice(PQC_CREDS_MAGIC);
    payload.extend_from_slice(&protected);
    if payload.len() > MAX_CREDS_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "encrypted PQC credentials payload exceeds maximum size",
        ));
    }

    let tmp_primary = temporary_path(path);
    write_temp_file(&tmp_primary, &payload)?;

    let tmp_backup = temporary_path(path);
    if let Err(err) = write_temp_file(&tmp_backup, &payload) {
        let _ = fs::remove_file(&tmp_primary);
        return Err(err);
    }

    // Clear any stale `.dpapi.bak` before replacing the primary so an older generation
    // (which may contain revoked phones or old Hub tokens) can never remain on disk after
    // the primary advances to the new generation.
    if let Err(err) = remove_file_if_present_no_reparse(&backup) {
        let _ = fs::remove_file(&tmp_primary);
        let _ = fs::remove_file(&tmp_backup);
        return Err(err);
    }

    if let Err(err) = publish_temp_replacing_no_backup(path, &tmp_primary) {
        let _ = fs::remove_file(&tmp_primary);
        let _ = fs::remove_file(&tmp_backup);
        return Err(err);
    }

    // Mirror the exact same newly committed ciphertext to `.dpapi.bak` for single-file
    // corruption resilience without ever rolling back to a pre-revocation generation.
    if let Err(err) = publish_temp_replacing_no_backup(&backup, &tmp_backup) {
        let _ = fs::remove_file(&tmp_backup);
        if let Err(rm_err) = remove_file_if_present_no_reparse(&backup) {
            return Err(io::Error::new(
                err.kind(),
                format!(
                    "failed to mirror credentials backup ({err}) and failed to clear backup ({rm_err})"
                ),
            ));
        }
    }

    Ok(())
}

/// Loads and decrypts `DeviceCredentialsBlob` from disk. Returns `Ok(None)` when absent.
/// Rejects reparse points / symlinks and bounds reads at `MAX_CREDS_FILE_BYTES + 1` bytes.
pub fn load_credentials(path: &Path) -> io::Result<Option<DeviceCredentialsBlob>> {
    ensure_parent_not_reparse(path)?;
    ensure_no_reparse_point(path)?;

    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let meta = file.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "refusing to read non-regular or reparse credentials file: {}",
                path.display()
            ),
        ));
    }
    if meta.len() > MAX_CREDS_FILE_BYTES as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PQC credentials file exceeds maximum size",
        ));
    }

    let mut bytes = Vec::new();
    let max_read = (MAX_CREDS_FILE_BYTES + 1) as u64;
    file.take(max_read).read_to_end(&mut bytes)?;
    if bytes.len() <= PQC_CREDS_MAGIC.len()
        || bytes.len() > MAX_CREDS_FILE_BYTES
        || &bytes[..PQC_CREDS_MAGIC.len()] != PQC_CREDS_MAGIC
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid PQC credentials file header",
        ));
    }
    let mut plain = unprotect(&bytes[PQC_CREDS_MAGIC.len()..])?;
    let parsed = DeviceCredentialsBlob::from_json_bytes(&plain)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()));
    plain.zeroize();
    Ok(Some(parsed?))
}

/// Loads `DeviceCredentialsBlob` with same-generation `.dpapi.bak` recovery on corruption, or
/// initializes a fresh unlinked ML-DSA-87 identity ONLY when no credentials file exists on disk.
/// Never overwrites an existing credentials file on transient I/O or DPAPI errors.
pub fn load_or_init_credentials(path: &Path) -> io::Result<DeviceCredentialsBlob> {
    ensure_parent_not_reparse(path)?;
    ensure_no_reparse_point(path)?;
    let backup = backup_path(path);
    ensure_no_reparse_point(&backup)?;

    match load_credentials(path) {
        Ok(Some(blob)) => return Ok(blob),
        Ok(None) => {
            if let Ok(Some(recovered)) = load_credentials(&backup) {
                let _ = save_credentials(path, &recovered);
                return Ok(recovered);
            }
        }
        Err(primary_err) => {
            if let Ok(Some(recovered)) = load_credentials(&backup) {
                let _ = save_credentials(path, &recovered);
                return Ok(recovered);
            }
            return Err(primary_err);
        }
    }
    let identity =
        MlDsa87Identity::generate().map_err(|e| io::Error::other(e.to_string()))?;
    let mut device_id = [0_u8; 16];
    fill_random(&mut device_id)?;
    let blob = DeviceCredentialsBlob::new_unlinked(device_id, &identity);
    save_credentials(path, &blob)?;
    Ok(blob)
}

/// Windows DPAPI-backed `CredentialsStore` implementation (`p2p-credentials.dpapi`).
pub struct DpapiCredentialsStore;

impl ime_p2p_host::CredentialsStore for DpapiCredentialsStore {
    fn credentials_filename(&self) -> &str {
        "p2p-credentials.dpapi"
    }

    fn load(&self, path: &Path) -> io::Result<Option<DeviceCredentialsBlob>> {
        load_credentials(path)
    }

    fn save(&self, path: &Path, blob: &DeviceCredentialsBlob) -> io::Result<()> {
        save_credentials(path, blob)
    }

    fn load_or_init(&self, path: &Path) -> io::Result<DeviceCredentialsBlob> {
        load_or_init_credentials(path)
    }
}

fn protect(plain: &[u8]) -> io::Result<Vec<u8>> {
    let input = make_blob(plain)?;
    let entropy = make_blob(PQC_DPAPI_ENTROPY)?;
    let description: Vec<u16> = "CNIME PQC P2P credentials"
        .encode_utf16()
        .chain([0])
        .collect();
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input, entropy, and description buffers stay valid throughout CryptProtectData;
    // the returned LocalAlloc buffer is copied and freed immediately below.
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
        .map_err(|e| io::Error::other(e.to_string()))?;
        copy_and_free(output, false)
    }
}

fn unprotect(protected: &[u8]) -> io::Result<Vec<u8>> {
    let input = make_blob(protected)?;
    let entropy = make_blob(PQC_DPAPI_ENTROPY)?;
    let mut output = CRYPT_INTEGER_BLOB::default();
    // SAFETY: input and entropy buffers stay valid throughout CryptUnprotectData;
    // the returned LocalAlloc buffer is copied, zeroized, and freed immediately below.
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
        .map_err(|e| io::Error::other(e.to_string()))?;
        copy_and_free(output, true)
    }
}

fn make_blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "DPAPI payload exceeds u32"))?,
        pbData: bytes.as_ptr().cast_mut(),
    })
}

unsafe fn copy_and_free(output: CRYPT_INTEGER_BLOB, zeroize_heap: bool) -> io::Result<Vec<u8>> {
    if output.pbData.is_null() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "DPAPI returned a null buffer",
        ));
    }
    if output.cbData == 0 {
        // SAFETY: non-null LocalAlloc buffer must still be freed even when length is 0.
        let _ = unsafe { LocalFree(Some(HLOCAL(output.pbData.cast()))) };
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "DPAPI returned an empty buffer",
        ));
    }
    // SAFETY: DPAPI returned `cbData` readable/writable bytes at `pbData`.
    let slice_mut = unsafe { slice::from_raw_parts_mut(output.pbData, output.cbData as usize) };
    let bytes = slice_mut.to_vec();
    if zeroize_heap {
        slice_mut.zeroize();
    }
    // SAFETY: DPAPI allocates `pbData` via LocalAlloc and requires LocalFree.
    let remaining = unsafe { LocalFree(Some(HLOCAL(output.pbData.cast()))) };
    if !remaining.is_invalid() {
        return Err(io::Error::other("LocalFree failed for DPAPI buffer"));
    }
    Ok(bytes)
}

fn temporary_path(path: &Path) -> PathBuf {
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    path.with_extension(format!("pqc-{}-{seq}.tmp", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_p2p_quic::{MlDsa87Identity, PlatformKind, TrustedPeer, sha384_bytes};

    #[test]
    fn dpapi_pqc_credentials_roundtrip_and_tamper_rejection() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-pqc-dpapi-test-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p2p-credentials.dpapi");

        assert!(load_credentials(&path).unwrap().is_none());

        let self_id = MlDsa87Identity::generate().unwrap();
        let peer_id = MlDsa87Identity::generate().unwrap();
        let peer_pk = peer_id.public_key_bytes().to_vec();

        let mut blob = DeviceCredentialsBlob::new_unlinked([0x11; 16], &self_id);
        blob.device_token = Some([0x22; 32]);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x33; 16],
            device_name: "Pixel-Test".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: sha384_bytes(&peer_pk).to_vec(),
            mldsa87_pubkey: peer_pk,
            mdns_secret: None,
            hub_only: false,
        });

        save_credentials(&path, &blob).unwrap();
        let raw = fs::read(&path).unwrap();
        assert_eq!(&raw[..8], PQC_CREDS_MAGIC);
        assert!(!raw.windows(10).any(|w| w == b"Pixel-Test"));

        let loaded = load_credentials(&path).unwrap().unwrap();
        assert_eq!(loaded, blob);

        // Overwrite atomically and verify `.dpapi.bak` recovers the SAME latest generation
        // after primary corruption (never rolling back to an older generation).
        let mut updated = blob.clone();
        updated.trusted_peers[0].device_name = "Pixel-Updated".to_owned();
        save_credentials(&path, &updated).unwrap();
        assert!(backup_path(&path).exists());

        let mut tampered = fs::read(&path).unwrap();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        fs::write(&path, &tampered).unwrap();
        assert!(load_credentials(&path).is_err());

        let recovered = load_or_init_credentials(&path).unwrap();
        assert_eq!(recovered, updated);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn revoked_peer_and_cleared_token_never_resurrect_from_backup() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-pqc-revoke-test-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p2p-credentials.dpapi");

        let self_id = MlDsa87Identity::generate().unwrap();
        let phone_a_id = MlDsa87Identity::generate().unwrap();
        let phone_a_pk = phone_a_id.public_key_bytes().to_vec();

        // Generation 1: contains Phone A and a Hub device_token.
        let mut with_phone_a = DeviceCredentialsBlob::new_unlinked([0x51; 16], &self_id);
        with_phone_a.device_token = Some([0x77; 32]);
        with_phone_a.trusted_peers.push(TrustedPeer {
            device_id: [0xA1; 16],
            device_name: "Phone-A".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: sha384_bytes(&phone_a_pk).to_vec(),
            mldsa87_pubkey: phone_a_pk,
            mdns_secret: None,
            hub_only: false,
        });
        save_credentials(&path, &with_phone_a).unwrap();

        // Generation 2: Phone A revoked and Hub unlinked (`device_token = None`).
        let mut revoked = with_phone_a.clone();
        revoked.trusted_peers.clear();
        revoked.device_token = None;
        save_credentials(&path, &revoked).unwrap();

        // Case 1: primary file corrupted -> recovery MUST return revoked generation, never Phone A.
        let mut tampered = fs::read(&path).unwrap();
        let last = tampered.len() - 1;
        tampered[last] ^= 0xFF;
        fs::write(&path, &tampered).unwrap();
        assert!(load_credentials(&path).is_err());

        let recovered_corrupt = load_or_init_credentials(&path).unwrap();
        assert_eq!(recovered_corrupt, revoked);
        assert!(recovered_corrupt.trusted_peers.is_empty());
        assert!(recovered_corrupt.device_token.is_none());

        // Case 2: primary file deleted -> recovery MUST return revoked generation, never Phone A.
        fs::remove_file(&path).unwrap();
        let recovered_deleted = load_or_init_credentials(&path).unwrap();
        assert_eq!(recovered_deleted, revoked);
        assert!(recovered_deleted.trusted_peers.is_empty());
        assert!(recovered_deleted.device_token.is_none());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn load_credentials_rejects_oversized_file_without_full_read() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-pqc-oversize-test-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p2p-credentials.dpapi");

        {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .unwrap();
            file.write_all(PQC_CREDS_MAGIC).unwrap();
            file.set_len((MAX_CREDS_FILE_BYTES + 64) as u64).unwrap();
        }

        let err = load_credentials(&path).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn credentials_store_rejects_reparse_point_parent_and_leaf() {
        let root = std::env::temp_dir().join(format!(
            "cnime-pqc-reparse-test-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        let outside = root.join("outside");
        let host_dir = root.join("host");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&host_dir).unwrap();

        let self_id = MlDsa87Identity::generate().unwrap();
        let blob = DeviceCredentialsBlob::new_unlinked([0x44; 16], &self_id);
        save_credentials(&outside.join("p2p-credentials.dpapi"), &blob).unwrap();

        // 1. Reparse-point parent directory (NTFS directory junction).
        let junction_parent = host_dir.join("linked-dir");
        let status = std::process::Command::new("cmd")
            .args([
                "/c",
                "mklink",
                "/J",
                &junction_parent.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .status()
            .expect("invoke cmd mklink /J");
        assert!(status.success(), "mklink /J for parent failed");

        let via_parent = junction_parent.join("p2p-credentials.dpapi");
        assert_eq!(
            load_credentials(&via_parent).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            save_credentials(&via_parent, &blob).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            load_or_init_credentials(&via_parent).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        let nested_via_parent = junction_parent.join("nested").join("p2p-credentials.dpapi");
        assert_eq!(
            save_credentials(&nested_via_parent, &blob)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(!outside.join("nested").exists());

        // 2. Reparse-point target leaf itself.
        let leaf_target = host_dir.join("leaf-creds.dpapi");
        let status_leaf = std::process::Command::new("cmd")
            .args([
                "/c",
                "mklink",
                "/J",
                &leaf_target.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .status()
            .expect("invoke cmd mklink /J for leaf");
        assert!(status_leaf.success(), "mklink /J for leaf failed");
        assert_eq!(
            load_credentials(&leaf_target).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            save_credentials(&leaf_target, &blob).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            load_or_init_credentials(&leaf_target).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );

        let _ = fs::remove_dir(&junction_parent);
        let _ = fs::remove_dir(&leaf_target);
        let _ = fs::remove_dir_all(&root);
    }
}
