use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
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
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn backup_path(path: &Path) -> PathBuf {
    path.with_extension("dpapi.bak")
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

pub(crate) fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
    // SAFETY: `bytes` is a valid writable byte slice for the duration of BCryptGenRandom.
    unsafe { BCryptGenRandom(None, bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok()
        .map_err(|e| io::Error::other(e.to_string()))
}

/// Saves `DeviceCredentialsBlob` (including the 32-byte ML-DSA-87 seed, Bearer token, and
/// trusted peer public keys) encrypted with Windows DPAPI (`CryptProtectData`), using an
/// atomic write-through temp file and `ReplaceFileW` backup swap.
pub fn save_credentials(path: &Path, blob: &DeviceCredentialsBlob) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut plain = blob
        .to_json_bytes()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e.to_string()))?;
    let protected_res = protect(&plain);
    plain.zeroize();
    let protected = protected_res?;

    let mut payload = Vec::with_capacity(PQC_CREDS_MAGIC.len() + protected.len());
    payload.extend_from_slice(PQC_CREDS_MAGIC);
    payload.extend_from_slice(&protected);

    let tmp_path = temporary_path(path);
    let write_res = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        file.write_all(&payload)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if path.exists() {
        let backup = backup_path(path);
        let cur_w = wide_path(path);
        let tmp_w = wide_path(&tmp_path);
        let bak_w = wide_path(&backup);
        // SAFETY: the three NUL-terminated UTF-16 path buffers stay live for ReplaceFileW.
        // ReplaceFileW atomically replaces any existing backup without an unprotected deletion window.
        let replaced = unsafe {
            ReplaceFileW(
                PCWSTR(cur_w.as_ptr()),
                PCWSTR(tmp_w.as_ptr()),
                PCWSTR(bak_w.as_ptr()),
                REPLACEFILE_WRITE_THROUGH,
                None,
                None,
            )
        };
        if let Err(err) = replaced {
            let _ = fs::remove_file(&tmp_path);
            return Err(io::Error::other(err.to_string()));
        }
        Ok(())
    } else if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        Err(err)
    } else {
        Ok(())
    }
}

/// Loads and decrypts `DeviceCredentialsBlob` from disk. Returns `Ok(None)` when absent.
pub fn load_credentials(path: &Path) -> io::Result<Option<DeviceCredentialsBlob>> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(path)?;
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

/// Loads `DeviceCredentialsBlob` with `.dpapi.bak` recovery on corruption, or initializes a
/// fresh unlinked ML-DSA-87 identity ONLY when no credentials file exists on disk.
/// Never overwrites an existing credentials file on transient I/O or DPAPI errors.
pub fn load_or_init_credentials(path: &Path) -> io::Result<DeviceCredentialsBlob> {
    let backup = backup_path(path);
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

        // Overwrite atomically and verify `.dpapi.bak` enables recovery after corruption.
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
        assert_eq!(recovered, blob);

        fs::remove_dir_all(&dir).unwrap();
    }
}
