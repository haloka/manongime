use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use aws_lc_rs::rand::fill as secure_fill_random;
use ime_p2p_quic::{DeviceCredentialsBlob, MlDsa87Identity};

/// Fills `bytes` using `aws-lc-rs` CSPRNG (works uniformly across Windows, macOS, and Unix).
pub fn fill_random(bytes: &mut [u8]) -> io::Result<()> {
    secure_fill_random(bytes).map_err(|_| io::Error::other("aws-lc-rs RNG fill failed"))
}

/// Platform credential persistence contract (`DPAPI` on Windows, `Keychain+CNIMEMC2` on macOS).
pub trait CredentialsStore: Send + Sync {
    /// File basename inside `<data_dir>` (e.g. `p2p-credentials.dpapi` or `p2p-credentials.cnimemc2`).
    fn credentials_filename(&self) -> &str;
    fn load(&self, path: &Path) -> io::Result<Option<DeviceCredentialsBlob>>;
    fn save(&self, path: &Path, blob: &DeviceCredentialsBlob) -> io::Result<()>;
    fn load_or_init(&self, path: &Path) -> io::Result<DeviceCredentialsBlob> {
        if let Some(blob) = self.load(path)? {
            return Ok(blob);
        }
        let identity =
            MlDsa87Identity::generate().map_err(|e| io::Error::other(e.to_string()))?;
        let mut device_id = [0_u8; 16];
        fill_random(&mut device_id)?;
        let blob = DeviceCredentialsBlob::new_unlinked(device_id, &identity);
        self.save(path, &blob)?;
        Ok(blob)
    }
}

/// Pure in-memory `CredentialsStore` for unit tests and ephemeral P2P switches.
#[derive(Default)]
pub struct InMemoryCredentialsStore {
    blobs: Mutex<HashMap<PathBuf, DeviceCredentialsBlob>>,
}

impl CredentialsStore for InMemoryCredentialsStore {
    fn credentials_filename(&self) -> &str {
        "p2p-credentials.mem"
    }

    fn load(&self, path: &Path) -> io::Result<Option<DeviceCredentialsBlob>> {
        Ok(self
            .blobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .cloned())
    }

    fn save(&self, path: &Path, blob: &DeviceCredentialsBlob) -> io::Result<()> {
        self.blobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_path_buf(), blob.clone());
        Ok(())
    }
}
