use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::slice;
use std::sync::atomic::{AtomicU64, Ordering};

use ime_p2p_quic::{
    CNIME_NET_PROTOCOL_VERSION, DEVICE_CREDENTIALS_VERSION, DeviceCredentialsBlob, MlDsa87Identity,
};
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

/// Structured status of the Windows DPAPI P2P credentials store for Clean-Slate `v2`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CredentialsStoreStatus {
    /// Neither primary nor backup credentials file exists yet.
    Missing,
    /// Valid `v2` credentials are available (primary or recoverable `.dpapi.bak`).
    ValidV2,
    /// Confirmed legacy (`< v2`) credentials or legacy peer records require explicit reset and re-pairing.
    LegacyNeedsRepairing {
        found_version: Option<u64>,
        message: String,
    },
    /// Credentials belong to a newer (`> v2`) protocol version; must NOT be deleted (upgrade required).
    FutureVersionUnsupported {
        found_version: u64,
        message: String,
    },
    /// File could not be decrypted or parsed as structured JSON (transient DPAPI error or corruption);
    /// must NOT be auto-deleted.
    Unreadable {
        message: String,
    },
}

impl CredentialsStoreStatus {
    #[must_use]
    pub const fn needs_repairing(&self) -> bool {
        matches!(self, Self::LegacyNeedsRepairing { .. })
    }

    #[must_use]
    pub const fn status_slug(&self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::ValidV2 => "valid_v2",
            Self::LegacyNeedsRepairing { .. } => "legacy",
            Self::FutureVersionUnsupported { .. } => "future",
            Self::Unreadable { .. } => "unreadable",
        }
    }

    #[must_use]
    pub fn message(&self) -> &str {
        match self {
            Self::Missing | Self::ValidV2 => "",
            Self::LegacyNeedsRepairing { message, .. }
            | Self::FutureVersionUnsupported { message, .. }
            | Self::Unreadable { message } => message,
        }
    }
}

enum JsonVersionClassification {
    Legacy {
        found_version: Option<u64>,
        message: String,
    },
    Future {
        found_version: u64,
        message: String,
    },
}

enum SingleFileCredentialsStatus {
    Missing,
    ValidV2,
    Legacy {
        found_version: Option<u64>,
        message: String,
    },
    Future {
        found_version: u64,
        message: String,
    },
    Unreadable {
        message: String,
    },
}

/// Classifies incompatible Clean-Slate `v2` credential blobs without ever echoing secrets,
/// tokens, seeds, or device identifiers in the resulting error message.
/// Checks future (`> 2`) versions BEFORE legacy (`< 2`) so mixed/future blobs are never deleted.
fn classify_credentials_json_status(plain: &[u8]) -> Option<JsonVersionClassification> {
    let val: serde_json::Value = serde_json::from_slice(plain).ok()?;
    let obj = val.as_object()?;
    let expected_blob_v = u64::from(DEVICE_CREDENTIALS_VERSION);
    let expected_pv = u64::from(CNIME_NET_PROTOCOL_VERSION);

    if let Some(ver) = obj.get("version").and_then(serde_json::Value::as_u64)
        && ver != expected_blob_v
    {
        if ver > expected_blob_v {
            return Some(JsonVersionClassification::Future {
                found_version: ver,
                message: format!(
                    "检测到更高版本 v{ver} 协同凭据（当前客户端仅支持 v{expected_pv} 协议），请升级本机码农输入法后再使用。"
                ),
            });
        }
        return Some(JsonVersionClassification::Legacy {
            found_version: Some(ver),
            message: format!(
                "检测到旧版 v{ver} 协同凭据（当前仅支持纯血 v{expected_pv} 协议，不执行旧版静默迁移），请清理旧版凭据后重新扫码配对或重新绑定 imehub 账号。"
            ),
        });
    }

    if let Some(peers) = obj.get("trusted_peers").and_then(serde_json::Value::as_array) {
        let mut legacy_found: Option<(Option<u64>, String)> = None;
        for peer in peers {
            let Some(peer_obj) = peer.as_object() else {
                continue;
            };
            match peer_obj
                .get("protocol_version")
                .and_then(serde_json::Value::as_u64)
            {
                Some(pv) if pv > expected_pv => {
                    return Some(JsonVersionClassification::Future {
                        found_version: pv,
                        message: format!(
                            "检测到更高版本 v{pv} 的已配对设备记录（当前客户端仅支持 v{expected_pv} 协议），请升级本机码农输入法后再使用。"
                        ),
                    });
                }
                None if legacy_found.is_none() => {
                    legacy_found = Some((
                        None,
                        format!(
                            "检测到旧版已配对设备记录（缺少协议版本号，当前仅支持纯血 v{expected_pv} 协议，不执行静默迁移），请清理旧版凭据后重新扫码配对或重新绑定 imehub 账号。"
                        ),
                    ));
                }
                Some(pv) if pv < expected_pv && legacy_found.is_none() => {
                    legacy_found = Some((
                        Some(pv),
                        format!(
                            "检测到旧版 v{pv} 已配对设备记录（当前仅支持纯血 v{expected_pv} 协议，不执行静默迁移），请清理旧版凭据后重新扫码配对或重新绑定 imehub 账号。"
                        ),
                    ));
                }
                _ => {}
            }
        }
        if let Some((found_version, message)) = legacy_found {
            return Some(JsonVersionClassification::Legacy {
                found_version,
                message,
            });
        }
    }

    None
}

fn classify_incompatible_credentials_json(plain: &[u8]) -> Option<String> {
    match classify_credentials_json_status(plain)? {
        JsonVersionClassification::Legacy { message, .. }
        | JsonVersionClassification::Future { message, .. } => Some(message),
    }
}

fn inspect_single_credentials_file(path: &Path) -> io::Result<SingleFileCredentialsStatus> {
    ensure_no_reparse_point(path)?;
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(SingleFileCredentialsStatus::Missing);
        }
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
        return Ok(SingleFileCredentialsStatus::Unreadable {
            message: "PQC credentials file exceeds maximum size".to_owned(),
        });
    }

    let mut bytes = Vec::new();
    let max_read = (MAX_CREDS_FILE_BYTES + 1) as u64;
    file.take(max_read).read_to_end(&mut bytes)?;
    if bytes.len() <= PQC_CREDS_MAGIC.len()
        || bytes.len() > MAX_CREDS_FILE_BYTES
        || &bytes[..PQC_CREDS_MAGIC.len()] != PQC_CREDS_MAGIC
    {
        return Ok(SingleFileCredentialsStatus::Unreadable {
            message: "invalid PQC credentials file header".to_owned(),
        });
    }
    let mut plain = match unprotect(&bytes[PQC_CREDS_MAGIC.len()..]) {
        Ok(plain) => plain,
        Err(err) => {
            return Ok(SingleFileCredentialsStatus::Unreadable {
                message: err.to_string(),
            });
        }
    };
    let status = match DeviceCredentialsBlob::from_json_bytes(&plain) {
        Ok(_) => SingleFileCredentialsStatus::ValidV2,
        Err(err) => match classify_credentials_json_status(&plain) {
            Some(JsonVersionClassification::Legacy {
                found_version,
                message,
            }) => SingleFileCredentialsStatus::Legacy {
                found_version,
                message,
            },
            Some(JsonVersionClassification::Future {
                found_version,
                message,
            }) => SingleFileCredentialsStatus::Future {
                found_version,
                message,
            },
            None => SingleFileCredentialsStatus::Unreadable {
                message: err.to_string(),
            },
        },
    };
    plain.zeroize();
    Ok(status)
}

/// Inspects the DPAPI credentials store (primary and `.dpapi.bak`) without mutating disk,
/// rejecting reparse points and cleanly distinguishing `Missing`, `ValidV2`, `LegacyNeedsRepairing`
/// (`< 2`), `FutureVersionUnsupported` (`> 2`), and `Unreadable`.
pub fn inspect_credentials_status(path: &Path) -> io::Result<CredentialsStoreStatus> {
    ensure_parent_not_reparse(path)?;
    ensure_no_reparse_point(path)?;
    let backup = backup_path(path);
    ensure_no_reparse_point(&backup)?;

    let primary = inspect_single_credentials_file(path)?;
    let bak = inspect_single_credentials_file(&backup)?;

    if matches!(primary, SingleFileCredentialsStatus::ValidV2)
        || matches!(bak, SingleFileCredentialsStatus::ValidV2)
    {
        return Ok(CredentialsStoreStatus::ValidV2);
    }
    if let SingleFileCredentialsStatus::Future {
        found_version,
        message,
    } = primary
    {
        return Ok(CredentialsStoreStatus::FutureVersionUnsupported {
            found_version,
            message,
        });
    }
    if let SingleFileCredentialsStatus::Future {
        found_version,
        message,
    } = bak
    {
        return Ok(CredentialsStoreStatus::FutureVersionUnsupported {
            found_version,
            message,
        });
    }
    match (primary, bak) {
        (
            SingleFileCredentialsStatus::Legacy {
                found_version,
                message,
            },
            SingleFileCredentialsStatus::Missing | SingleFileCredentialsStatus::Legacy { .. },
        )
        | (
            SingleFileCredentialsStatus::Missing,
            SingleFileCredentialsStatus::Legacy {
                found_version,
                message,
            },
        ) => Ok(CredentialsStoreStatus::LegacyNeedsRepairing {
            found_version,
            message,
        }),
        (SingleFileCredentialsStatus::Missing, SingleFileCredentialsStatus::Missing) => {
            Ok(CredentialsStoreStatus::Missing)
        }
        (SingleFileCredentialsStatus::Unreadable { message }, _)
        | (_, SingleFileCredentialsStatus::Unreadable { message }) => {
            Ok(CredentialsStoreStatus::Unreadable { message })
        }
        (SingleFileCredentialsStatus::ValidV2, _)
        | (_, SingleFileCredentialsStatus::ValidV2)
        | (SingleFileCredentialsStatus::Future { .. }, _)
        | (_, SingleFileCredentialsStatus::Future { .. }) => unreachable!(),
    }
}

/// Explicitly deletes confirmed legacy (`< v2`) credentials (primary + `.dpapi.bak`) so an
/// upgrading user can cleanly re-pair / re-bind on Clean-Slate `v2`.
///
/// Safety invariants:
/// - Rejects reparse points on parent, primary, and `.dpapi.bak`.
/// - Refuses to delete valid `v2` credentials, future (`> v2`) credentials, or unreadable/corrupt
///   files (preventing accidental data loss on transient DPAPI errors or version downgrades).
pub fn reset_legacy_credentials(path: &Path) -> io::Result<bool> {
    ensure_parent_not_reparse(path)?;
    ensure_no_reparse_point(path)?;
    let backup = backup_path(path);
    ensure_no_reparse_point(&backup)?;

    match inspect_credentials_status(path)? {
        CredentialsStoreStatus::LegacyNeedsRepairing { .. } => {
            remove_file_if_present_no_reparse(path)?;
            remove_file_if_present_no_reparse(&backup)?;
            Ok(true)
        }
        CredentialsStoreStatus::Missing => Ok(false),
        CredentialsStoreStatus::ValidV2 => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "当前协同凭据已是有效 v2 版本，拒绝清理。",
        )),
        CredentialsStoreStatus::FutureVersionUnsupported { found_version, .. } => {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("当前协同凭据为更高版本 v{found_version}，拒绝清理，请升级本机码农输入法。"),
            ))
        }
        CredentialsStoreStatus::Unreadable { message } => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("无法安全确认凭据版本，拒绝自动清理：{message}"),
        )),
    }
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
    let parsed = DeviceCredentialsBlob::from_json_bytes(&plain).map_err(|e| {
        let msg = classify_incompatible_credentials_json(&plain).unwrap_or_else(|| e.to_string());
        io::Error::new(io::ErrorKind::InvalidData, msg)
    });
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
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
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
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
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

    fn write_raw_dpapi_json_for_test(path: &Path, json_bytes: &[u8]) {
        let protected = protect(json_bytes).expect("protect synthetic json");
        let mut payload = Vec::with_capacity(PQC_CREDS_MAGIC.len() + protected.len());
        payload.extend_from_slice(PQC_CREDS_MAGIC);
        payload.extend_from_slice(&protected);
        fs::write(path, payload).expect("write synthetic dpapi file");
    }

    #[test]
    fn legacy_v1_credentials_fail_closed_with_repair_guidance_and_no_overwrite() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-pqc-v1-fail-closed-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p2p-credentials.dpapi");

        let self_id = MlDsa87Identity::generate().unwrap();
        let mut v2_blob = DeviceCredentialsBlob::new_unlinked([0x61; 16], &self_id);
        v2_blob.device_token = Some([0xAB; 32]);
        let mut v1_json: serde_json::Value =
            serde_json::to_value(&v2_blob).expect("serialize v2 template");
        v1_json["version"] = serde_json::json!(1);
        let raw_v1 = serde_json::to_vec(&v1_json).unwrap();
        write_raw_dpapi_json_for_test(&path, &raw_v1);
        let before_bytes = fs::read(&path).unwrap();

        let err_load = load_credentials(&path).unwrap_err();
        assert_eq!(err_load.kind(), io::ErrorKind::InvalidData);
        let msg = err_load.to_string();
        assert!(msg.contains("v1") && msg.contains("v2"), "unexpected msg: {msg}");
        assert!(
            msg.contains("重新扫码配对") && msg.contains("重新绑定"),
            "missing re-pair guidance: {msg}"
        );
        // SAFE-001: never leak secrets into error messages.
        assert!(!msg.contains("abababab"));

        // load_or_init_credentials MUST also fail closed and MUST NOT overwrite or silently migrate.
        let err_init = load_or_init_credentials(&path).unwrap_err();
        assert_eq!(err_init.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&path).unwrap(), before_bytes);

        // Also test a v1 blob whose peer entry lacks `protocol_version`.
        let peer_id = MlDsa87Identity::generate().unwrap();
        let peer_pk = peer_id.public_key_bytes().to_vec();
        v1_json["trusted_peers"] = serde_json::json!([{
            "device_id": vec![0x42_u8; 16],
            "device_name": "Legacy-Phone",
            "platform": "android",
            "can_serve_compute": false,
            "pubkey_sha384": sha384_bytes(&peer_pk).to_vec(),
            "mldsa87_pubkey": peer_pk,
        }]);
        write_raw_dpapi_json_for_test(&path, &serde_json::to_vec(&v1_json).unwrap());
        let err_legacy_peer = load_credentials(&path).unwrap_err();
        assert_eq!(err_legacy_peer.kind(), io::ErrorKind::InvalidData);
        assert!(err_legacy_peer.to_string().contains("重新扫码配对"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_v2_trusted_peer_protocol_version_fails_closed() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-pqc-peer-pv-fail-closed-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p2p-credentials.dpapi");

        let self_id = MlDsa87Identity::generate().unwrap();
        let peer_id = MlDsa87Identity::generate().unwrap();
        let peer_pk = peer_id.public_key_bytes().to_vec();

        // Case 1: version=2 blob with a peer pinned at protocol_version=1 -> must fail closed and ask to re-pair.
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x71; 16], &self_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x81; 16],
            device_name: "Old-Peer".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: sha384_bytes(&peer_pk).to_vec(),
            mldsa87_pubkey: peer_pk.clone(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: 1,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        write_raw_dpapi_json_for_test(&path, &blob.to_json_bytes().unwrap());
        let err_old = load_credentials(&path).unwrap_err();
        assert_eq!(err_old.kind(), io::ErrorKind::InvalidData);
        assert!(
            err_old.to_string().contains("v1") && err_old.to_string().contains("重新扫码配对"),
            "unexpected old peer error: {err_old}"
        );

        // Case 2: version=2 blob with a peer at future protocol_version=3 -> must fail closed and advise upgrading PC.
        blob.trusted_peers[0].protocol_version = 3;
        write_raw_dpapi_json_for_test(&path, &blob.to_json_bytes().unwrap());
        let err_future = load_credentials(&path).unwrap_err();
        assert_eq!(err_future.kind(), io::ErrorKind::InvalidData);
        assert!(
            err_future.to_string().contains("v3") && err_future.to_string().contains("升级本机"),
            "unexpected future peer error: {err_future}"
        );

        // Case 3: version=3 blob -> must fail closed and advise upgrading PC.
        let mut future_blob_json: serde_json::Value = serde_json::to_value(&blob).unwrap();
        future_blob_json["version"] = serde_json::json!(3);
        write_raw_dpapi_json_for_test(&path, &serde_json::to_vec(&future_blob_json).unwrap());
        let err_future_blob = load_credentials(&path).unwrap_err();
        assert_eq!(err_future_blob.kind(), io::ErrorKind::InvalidData);
        assert!(
            err_future_blob.to_string().contains("v3")
                && err_future_blob.to_string().contains("升级本机"),
            "unexpected future blob error: {err_future_blob}"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_legacy_credentials_deletes_v1_primary_and_backup_and_allows_fresh_v2_init() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-pqc-reset-v1-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p2p-credentials.dpapi");
        let backup = backup_path(&path);

        assert_eq!(
            inspect_credentials_status(&path).unwrap(),
            CredentialsStoreStatus::Missing
        );
        assert!(!reset_legacy_credentials(&path).unwrap());

        let self_id = MlDsa87Identity::generate().unwrap();
        let v2_template = DeviceCredentialsBlob::new_unlinked([0x91; 16], &self_id);
        let mut v1_json: serde_json::Value = serde_json::to_value(&v2_template).unwrap();
        v1_json["version"] = serde_json::json!(1);
        let raw_v1 = serde_json::to_vec(&v1_json).unwrap();
        write_raw_dpapi_json_for_test(&path, &raw_v1);
        write_raw_dpapi_json_for_test(&backup, &raw_v1);

        let status = inspect_credentials_status(&path).unwrap();
        assert!(status.needs_repairing());
        assert_eq!(status.status_slug(), "legacy");
        assert!(status.message().contains("v1"));

        // Confirmed legacy reset deletes both primary and `.dpapi.bak`.
        assert!(reset_legacy_credentials(&path).unwrap());
        assert!(!path.exists());
        assert!(!backup.exists());
        assert!(!reset_legacy_credentials(&path).unwrap());

        // Fresh v2 initialization now succeeds cleanly.
        let fresh = load_or_init_credentials(&path).unwrap();
        assert_eq!(fresh.version, DEVICE_CREDENTIALS_VERSION);
        assert_eq!(
            inspect_credentials_status(&path).unwrap(),
            CredentialsStoreStatus::ValidV2
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reset_legacy_credentials_protects_valid_v2_future_v3_unreadable_and_reparse_points() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-pqc-reset-protect-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();

        let self_id = MlDsa87Identity::generate().unwrap();
        let peer_id = MlDsa87Identity::generate().unwrap();
        let peer_pk = peer_id.public_key_bytes().to_vec();

        // 1. Valid v2 credentials MUST NOT be deleted.
        let v2_path = dir.join("valid-v2.dpapi");
        let v2_blob = DeviceCredentialsBlob::new_unlinked([0x21; 16], &self_id);
        save_credentials(&v2_path, &v2_blob).unwrap();
        let err_v2 = reset_legacy_credentials(&v2_path).unwrap_err();
        assert_eq!(err_v2.kind(), io::ErrorKind::PermissionDenied);
        assert!(v2_path.exists());
        assert_eq!(load_credentials(&v2_path).unwrap().unwrap(), v2_blob);

        // 2. Primary v1 + valid v2 `.dpapi.bak` MUST resolve as ValidV2 and refuse deletion.
        let mixed_path = dir.join("mixed-v1-v2bak.dpapi");
        save_credentials(&mixed_path, &v2_blob).unwrap();
        let mut v1_json: serde_json::Value = serde_json::to_value(&v2_blob).unwrap();
        v1_json["version"] = serde_json::json!(1);
        write_raw_dpapi_json_for_test(&mixed_path, &serde_json::to_vec(&v1_json).unwrap());
        assert_eq!(
            inspect_credentials_status(&mixed_path).unwrap(),
            CredentialsStoreStatus::ValidV2
        );
        assert_eq!(
            reset_legacy_credentials(&mixed_path).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(backup_path(&mixed_path).exists());

        // 3. Future version=3 blob MUST NOT be deleted.
        let v3_path = dir.join("future-v3.dpapi");
        let mut v3_json: serde_json::Value = serde_json::to_value(&v2_blob).unwrap();
        v3_json["version"] = serde_json::json!(3);
        write_raw_dpapi_json_for_test(&v3_path, &serde_json::to_vec(&v3_json).unwrap());
        let v3_status = inspect_credentials_status(&v3_path).unwrap();
        assert!(!v3_status.needs_repairing());
        assert_eq!(v3_status.status_slug(), "future");
        assert_eq!(
            reset_legacy_credentials(&v3_path).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(v3_path.exists());

        // 4. version=2 blob with a peer at protocol_version=3 MUST NOT be deleted.
        let future_peer_path = dir.join("future-peer.dpapi");
        let mut future_peer_blob = v2_blob.clone();
        future_peer_blob.trusted_peers.push(TrustedPeer {
            device_id: [0x99; 16],
            device_name: "Future-Peer".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: sha384_bytes(&peer_pk).to_vec(),
            mldsa87_pubkey: peer_pk,
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: 3,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        write_raw_dpapi_json_for_test(&future_peer_path, &future_peer_blob.to_json_bytes().unwrap());
        assert_eq!(
            inspect_credentials_status(&future_peer_path)
                .unwrap()
                .status_slug(),
            "future"
        );
        assert_eq!(
            reset_legacy_credentials(&future_peer_path)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert!(future_peer_path.exists());

        // 5. Unreadable/corrupted file MUST NOT be deleted.
        let corrupt_path = dir.join("corrupt.dpapi");
        fs::write(&corrupt_path, b"CNIMEPQ1not-valid-dpapi-ciphertext").unwrap();
        assert_eq!(
            inspect_credentials_status(&corrupt_path)
                .unwrap()
                .status_slug(),
            "unreadable"
        );
        assert_eq!(
            reset_legacy_credentials(&corrupt_path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(corrupt_path.exists());

        // 6. Reparse-point parent directory MUST be rejected.
        let outside = dir.join("outside");
        let junction = dir.join("junction");
        fs::create_dir_all(&outside).unwrap();
        write_raw_dpapi_json_for_test(
            &outside.join("p2p-credentials.dpapi"),
            &serde_json::to_vec(&v1_json).unwrap(),
        );
        let status = std::process::Command::new("cmd")
            .args([
                "/c",
                "mklink",
                "/J",
                &junction.to_string_lossy(),
                &outside.to_string_lossy(),
            ])
            .status()
            .expect("invoke cmd mklink /J");
        assert!(status.success(), "mklink /J failed");
        assert_eq!(
            inspect_credentials_status(&junction.join("p2p-credentials.dpapi"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            reset_legacy_credentials(&junction.join("p2p-credentials.dpapi"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert!(outside.join("p2p-credentials.dpapi").exists());

        let _ = fs::remove_dir(&junction);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dpapi_v2_extended_mini_sdr_fields_roundtrip_and_old_v2_deserializes_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-pqc-dpapi-v2-ext-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p2p-credentials.dpapi");

        let self_id = MlDsa87Identity::generate().unwrap();
        let peer_id = MlDsa87Identity::generate().unwrap();
        let peer_pk = peer_id.public_key_bytes().to_vec();
        let peer_fp = sha384_bytes(&peer_pk).to_vec();

        // 1. Old v2 JSON blob lacking all extended mini-sdr fields MUST deserialize cleanly via DPAPI.
        let mut base_blob = DeviceCredentialsBlob::new_unlinked([0xA4; 16], &self_id);
        base_blob.trusted_peers.push(TrustedPeer {
            device_id: [0xB4; 16],
            device_name: "Legacy-V2-Phone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: peer_fp.clone(),
            mldsa87_pubkey: peer_pk.clone(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        let mut old_v2_json = serde_json::to_value(&base_blob).expect("serialize base v2 blob");
        let root_obj = old_v2_json.as_object_mut().expect("root object");
        for key in [
            "revoked_ed25519_tombstones",
            "sdr_relay_map_v3",
            "sdr_relay_map_v3_seq",
            "sdr_relay_map_v3_sha384",
            "sdr_relay_map_v3_hub_url",
        ] {
            root_obj.remove(key);
        }
        if let Some(peer_obj) = root_obj
            .get_mut("trusted_peers")
            .and_then(serde_json::Value::as_array_mut)
            .and_then(|arr| arr.first_mut())
            .and_then(serde_json::Value::as_object_mut)
        {
            for key in ["ed25519_pubkey", "peer_caps", "force_cnsa2_strict"] {
                peer_obj.remove(key);
            }
        }
        write_raw_dpapi_json_for_test(&path, &serde_json::to_vec(&old_v2_json).unwrap());
        assert_eq!(
            inspect_credentials_status(&path).unwrap(),
            CredentialsStoreStatus::ValidV2
        );
        let loaded_old = load_credentials(&path).unwrap().unwrap();
        assert_eq!(loaded_old.version, DEVICE_CREDENTIALS_VERSION);
        assert_eq!(loaded_old.trusted_peers.len(), 1);
        assert!(loaded_old.trusted_peers[0].ed25519_pubkey.is_none());
        assert!(loaded_old.trusted_peers[0].peer_caps.is_empty());
        assert!(!loaded_old.trusted_peers[0].force_cnsa2_strict);
        assert!(loaded_old.revoked_ed25519_tombstones.is_empty());
        assert!(loaded_old.sdr_relay_map_v3.is_none());
        assert_eq!(loaded_old.sdr_relay_map_v3_seq, 0);

        // 2. Extended v2 blob with all mini-sdr fields MUST round-trip losslessly through DPAPI
        //    and keep sdr_relay_map_v3 node URLs redacted from `Debug`.
        let mut ext_json = serde_json::to_value(&base_blob).expect("serialize ext template");
        let ext_peer = ext_json["trusted_peers"][0]
            .as_object_mut()
            .expect("peer obj");
        let ed_pk_bytes = vec![0x42_u8; 32];
        ext_peer.insert("ed25519_pubkey".to_owned(), serde_json::json!(ed_pk_bytes));
        ext_peer.insert(
            "peer_caps".to_owned(),
            serde_json::json!(["minisdr_ime_v1", "hyb768", "cnur_v3"]),
        );
        ext_peer.insert("force_cnsa2_strict".to_owned(), serde_json::json!(true));

        let tombstone_ed = vec![0x99_u8; 32];
        let tombstone_owner = vec![0x88_u8; 48];
        let map_sha384 = vec![0x55_u8; 48];
        let ext_root = ext_json.as_object_mut().expect("ext root");
        ext_root.insert(
            "revoked_ed25519_tombstones".to_owned(),
            serde_json::json!([{
                "ed25519_pubkey": tombstone_ed,
                "owner_pubkey_sha384": tombstone_owner,
            }]),
        );
        ext_root.insert(
            "sdr_relay_map_v3".to_owned(),
            serde_json::json!({
                "version": 3,
                "map_seq": 4,
                "generated_at": 1_770_000_000_i64,
                "expires_at": 1_770_086_400_i64,
                "nodes": [{
                    "id": "node-test-1",
                    "region": "jp",
                    "signal_base_url": "https://relay-secret-node.example.invalid",
                    "relay_ws_base_url": "wss://relay-secret-node.example.invalid",
                    "stun_addrs": ["198.51.100.10:3478"],
                    "udp_relay_addr": "198.51.100.10:3478",
                    "udp_relay_v3_addr": "198.51.100.10:3479",
                    "udp_v3_obf_key_b64": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                    "priority": 10,
                    "protocol_version": 2
                }],
                "kid": "k1",
                "signature_b64": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                "extra_sigs": []
            }),
        );
        ext_root.insert("sdr_relay_map_v3_seq".to_owned(), serde_json::json!(4));
        ext_root.insert(
            "sdr_relay_map_v3_sha384".to_owned(),
            serde_json::json!(map_sha384),
        );
        ext_root.insert(
            "sdr_relay_map_v3_hub_url".to_owned(),
            serde_json::json!("https://hub.example.invalid"),
        );

        let ext_blob = DeviceCredentialsBlob::from_json_bytes(&serde_json::to_vec(&ext_json).unwrap())
            .expect("parse extended v2 blob");
        save_credentials(&path, &ext_blob).expect("save extended v2 blob via DPAPI");
        assert_eq!(
            inspect_credentials_status(&path).unwrap(),
            CredentialsStoreStatus::ValidV2
        );
        let loaded_ext = load_credentials(&path).unwrap().unwrap();
        assert_eq!(loaded_ext, ext_blob);
        assert_eq!(loaded_ext.trusted_peers[0].ed25519_pubkey, Some([0x42; 32]));
        assert_eq!(
            loaded_ext.trusted_peers[0].peer_caps,
            vec![
                "minisdr_ime_v1".to_owned(),
                "hyb768".to_owned(),
                "cnur_v3".to_owned()
            ]
        );
        assert!(loaded_ext.trusted_peers[0].force_cnsa2_strict);
        assert_eq!(loaded_ext.revoked_ed25519_tombstones.len(), 1);
        assert_eq!(loaded_ext.revoked_ed25519_tombstones[0].ed25519_pubkey, [0x99; 32]);
        assert!(loaded_ext.sdr_relay_map_v3.is_some());
        assert_eq!(loaded_ext.sdr_relay_map_v3_seq, 4);
        assert_eq!(loaded_ext.sdr_relay_map_v3_sha384.as_deref(), Some([0x55; 48].as_slice()));
        assert_eq!(
            loaded_ext.sdr_relay_map_v3_hub_url.as_deref(),
            Some("https://hub.example.invalid")
        );

        let dbg_str = format!("{loaded_ext:?}");
        assert!(
            !dbg_str.contains("relay-secret-node.example.invalid"),
            "DeviceCredentialsBlob Debug must redact sdr_relay_map_v3 node URLs: {dbg_str}"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
