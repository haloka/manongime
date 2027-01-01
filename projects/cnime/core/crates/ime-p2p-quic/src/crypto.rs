#![forbid(unsafe_code)]

use std::fmt::{self, Display, Formatter};
use std::net::SocketAddr;
use std::sync::Arc;

use aws_lc_rs::rand as aws_rand;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sdr_crypto::{
    DeviceIdentity, ED25519_PUBKEY_BYTES, Ed25519SubkeyBindingProofV1, PairedPeerRecord,
    UnifiedTrustState,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::passport::{
    LAN_DISCOVERY_KEY_BYTES, SignedEnvelope, is_valid_cached_lan_addr,
};
use crate::protocol::CNIME_NET_PROTOCOL_VERSION;

pub const MLDSA87_SEED_BYTES: usize = sdr_crypto::MLDSA87_SEED_BYTES;
pub const MLDSA87_PUBKEY_BYTES: usize = sdr_crypto::MLDSA87_PUBKEY_BYTES;
pub const MLDSA87_SIG_BYTES: usize = sdr_crypto::MLDSA87_SIG_BYTES;
pub const SHA384_BYTES: usize = sdr_crypto::SHA384_BYTES;
pub const DEVICE_TOKEN_BYTES: usize = 32;
pub const MDNS_SECRET_BYTES: usize = 32;
pub const MAX_REVOKED_ENTRIES: usize = 1024;
pub const MAX_CACHED_LAN_ADDRS_PER_PEER: usize = 3;
pub const MAX_CACHED_LAN_PEERS: usize = 32;
/// `VerifyLinkPoP v2` domain prefix (17 bytes, strictly NO trailing `\0`).
pub const POP_DOMAIN_PREFIX: &[u8] = b"cnime-link-pop-v2";
/// Exact byte length of `VerifyLinkPoP v2` signed message: `17 + 2 + 16 + 48 = 83`.
pub const POP_MESSAGE_V2_BYTES: usize = 83;
/// Clean-Slate `v2` credentials blob version; older `v1` blobs fail closed.
pub const DEVICE_CREDENTIALS_VERSION: u16 = CNIME_NET_PROTOCOL_VERSION;
pub const DEFAULT_HUB_BASE_URL: &str = "https://imehub.socie.link";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CryptoError {
    KeyGeneration,
    InvalidSeedLength(usize),
    InvalidPublicKeyLength(usize),
    InvalidSignatureLength(usize),
    SigningFailed,
    VerificationFailed,
    CertificateEncoding(String),
    UnsupportedCertificateKey,
    ProtocolVersionMismatch { local: u16, remote: u16 },
    Manifest(String),
}

impl Display for CryptoError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyGeneration => write!(f, "ML-DSA-87 key generation failed"),
            Self::InvalidSeedLength(n) => write!(f, "invalid ML-DSA-87 seed length: {n}"),
            Self::InvalidPublicKeyLength(n) => write!(f, "invalid ML-DSA-87 pubkey length: {n}"),
            Self::InvalidSignatureLength(n) => write!(f, "invalid ML-DSA-87 signature length: {n}"),
            Self::SigningFailed => write!(f, "ML-DSA-87 signing failed"),
            Self::VerificationFailed => write!(f, "ML-DSA-87 verification failed"),
            Self::CertificateEncoding(msg) => write!(f, "certificate error: {msg}"),
            Self::UnsupportedCertificateKey => {
                write!(f, "certificate does not carry a valid ML-DSA-87 public key")
            }
            Self::ProtocolVersionMismatch { local, remote } => {
                write!(
                    f,
                    "protocol version mismatch (local v{local}, remote v{remote})"
                )
            }
            Self::Manifest(msg) => write!(f, "manifest verification error: {msg}"),
        }
    }
}

impl std::error::Error for CryptoError {}

impl From<sdr_crypto::CryptoError> for CryptoError {
    fn from(value: sdr_crypto::CryptoError) -> Self {
        match value {
            sdr_crypto::CryptoError::KeyGeneration => Self::KeyGeneration,
            sdr_crypto::CryptoError::InvalidSeedLength(n) => Self::InvalidSeedLength(n),
            sdr_crypto::CryptoError::InvalidPublicKeyLength(n) => Self::InvalidPublicKeyLength(n),
            sdr_crypto::CryptoError::InvalidSignatureLength(n) => Self::InvalidSignatureLength(n),
            sdr_crypto::CryptoError::SigningFailed => Self::SigningFailed,
            sdr_crypto::CryptoError::VerificationFailed => Self::VerificationFailed,
            sdr_crypto::CryptoError::CertificateEncoding(m) => Self::CertificateEncoding(m),
            sdr_crypto::CryptoError::UnsupportedCertificateKey => Self::UnsupportedCertificateKey,
            other => Self::Manifest(other.to_string()),
        }
    }
}

/// Thin wrapper over `sdr_crypto::DeviceIdentity` guaranteeing 100% byte-identical
/// `ML-DSA-87` root public key and `canonical_fp_sha384` while unlocking deterministic
/// `HMAC-SHA384`-derived `Ed25519` subkeys for `HybridBalanced`.
pub struct MlDsa87Identity(DeviceIdentity);

impl MlDsa87Identity {
    pub fn generate() -> Result<Self, CryptoError> {
        DeviceIdentity::generate().map(Self).map_err(Into::into)
    }

    pub fn from_seed(seed: [u8; MLDSA87_SEED_BYTES]) -> Result<Self, CryptoError> {
        DeviceIdentity::from_seed(seed).map(Self).map_err(Into::into)
    }

    pub fn from_seed_slice(seed: &[u8]) -> Result<Self, CryptoError> {
        DeviceIdentity::from_seed_slice(seed)
            .map(Self)
            .map_err(Into::into)
    }

    #[must_use]
    pub fn as_sdr_identity(&self) -> &DeviceIdentity {
        &self.0
    }

    #[must_use]
    pub fn seed(&self) -> &[u8; MLDSA87_SEED_BYTES] {
        self.0.seed()
    }

    #[must_use]
    pub fn public_key_bytes(&self) -> &[u8] {
        self.0.public_key_bytes()
    }

    #[must_use]
    pub fn public_key_array(&self) -> [u8; MLDSA87_PUBKEY_BYTES] {
        self.0.public_key_array()
    }

    #[must_use]
    pub fn ed25519_public_key_array(&self) -> [u8; ED25519_PUBKEY_BYTES] {
        self.0.ed25519_public_key_array()
    }

    #[must_use]
    pub fn fingerprint_sha384(&self) -> [u8; SHA384_BYTES] {
        self.0.fingerprint_sha384()
    }

    pub fn build_ed25519_binding_proof(&self) -> Result<Ed25519SubkeyBindingProofV1, CryptoError> {
        self.0.build_ed25519_binding_proof().map_err(Into::into)
    }

    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        self.0.sign(message).map_err(Into::into)
    }

    pub fn sign_link_pop(
        &self,
        link_id: &[u8; 16],
        challenge: &[u8; SHA384_BYTES],
    ) -> Result<Vec<u8>, CryptoError> {
        let msg = build_pop_message(link_id, challenge);
        self.sign(&msg)
    }

    pub fn generate_self_signed_cert(
        &self,
        subject_alt_name: &str,
    ) -> Result<(CertificateDer<'static>, Arc<PrivateKeyDer<'static>>), CryptoError> {
        self.0
            .generate_self_signed_cert(subject_alt_name)
            .map_err(Into::into)
    }
}

#[must_use]
pub fn sha384_bytes(data: &[u8]) -> [u8; SHA384_BYTES] {
    sdr_crypto::sha384_bytes(data)
}

pub fn generate_device_id() -> Result<[u8; 16], CryptoError> {
    let mut id = [0_u8; 16];
    aws_rand::fill(&mut id).map_err(|_| CryptoError::KeyGeneration)?;
    // Stamp UUIDv4 version (4) and RFC 4122 variant (10xx).
    id[6] = (id[6] & 0x0F) | 0x40;
    id[8] = (id[8] & 0x3F) | 0x80;
    Ok(id)
}

pub fn generate_mdns_secret() -> Result<[u8; MDNS_SECRET_BYTES], CryptoError> {
    let mut secret = [0_u8; MDNS_SECRET_BYTES];
    aws_rand::fill(&mut secret).map_err(|_| CryptoError::KeyGeneration)?;
    Ok(secret)
}

/// Builds the exact 83-byte `VerifyLinkPoP v2` ML-DSA-87 signing message:
/// `[0..17] b"cnime-link-pop-v2" | [17..19] 0x0002 (u16 BE) | [19..35] link_id | [35..83] challenge`.
#[must_use]
pub fn build_pop_message(link_id: &[u8; 16], challenge: &[u8; SHA384_BYTES]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(POP_MESSAGE_V2_BYTES);
    msg.extend_from_slice(POP_DOMAIN_PREFIX);
    msg.extend_from_slice(&CNIME_NET_PROTOCOL_VERSION.to_be_bytes());
    msg.extend_from_slice(link_id);
    msg.extend_from_slice(challenge);
    debug_assert_eq!(msg.len(), POP_MESSAGE_V2_BYTES);
    msg
}

pub fn verify_mldsa87(pubkey: &[u8], message: &[u8], signature: &[u8]) -> Result<(), CryptoError> {
    sdr_crypto::verify_mldsa87(pubkey, message, signature).map_err(Into::into)
}

pub fn verify_link_pop(
    pubkey: &[u8],
    link_id: &[u8; 16],
    challenge: &[u8; SHA384_BYTES],
    signature: &[u8],
) -> Result<(), CryptoError> {
    let msg = build_pop_message(link_id, challenge);
    verify_mldsa87(pubkey, &msg, signature)
}

/// Extracts a raw 2592-byte ML-DSA-87 public key from an X.509 DER certificate's SubjectPublicKeyInfo.
pub fn extract_mldsa87_pubkey_from_cert(
    cert_der: &[u8],
) -> Result<[u8; MLDSA87_PUBKEY_BYTES], CryptoError> {
    sdr_crypto::extract_mldsa87_pubkey_from_cert(cert_der).map_err(Into::into)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlatformKind {
    Windows,
    MacOS,
    Android,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Persisted scoped Ed25519 subkey revocation tombstone (`190 §3.4`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevokedEd25519TombstoneWire {
    pub ed25519_pubkey: [u8; ED25519_PUBKEY_BYTES],
    pub owner_pubkey_sha384: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub device_id: [u8; 16],
    pub device_name: String,
    pub platform: PlatformKind,
    pub can_serve_compute: bool,
    pub pubkey_sha384: Vec<u8>,
    pub mldsa87_pubkey: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mdns_secret: Option<[u8; MDNS_SECRET_BYTES]>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hub_only: bool,
    /// `true` when this peer was present in the most recently applied verified `PeerDirectory`
    /// (including promoted `!hub_only` QR peers). Reset to `false` when absent from a refreshed
    /// `PeerDirectory` or on `clear_hub_account_state()`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub in_cloud_directory: bool,
    pub protocol_version: u16,
    /// Dual-signed `Ed25519` handshake subkey unlocking `HybridBalanced` without QR re-scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ed25519_pubkey: Option<[u8; ED25519_PUBKEY_BYTES]>,
    /// Mutually authenticated in-band peer capability set (refreshed each session).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_caps: Vec<String>,
    /// Optional strict-PQC policy flag locking this peer to `Cnsa2Strict`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub force_cnsa2_strict: bool,
}

impl fmt::Debug for TrustedPeer {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustedPeer")
            .field("device_id", &encode_hex(&self.device_id))
            .field("device_name", &self.device_name)
            .field("platform", &self.platform)
            .field("can_serve_compute", &self.can_serve_compute)
            .field("pubkey_sha384_len", &self.pubkey_sha384.len())
            .field("mldsa87_pubkey_len", &self.mldsa87_pubkey.len())
            .field(
                "mdns_secret",
                &self.mdns_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("hub_only", &self.hub_only)
            .field("in_cloud_directory", &self.in_cloud_directory)
            .field("protocol_version", &self.protocol_version)
            .field("has_ed25519_pubkey", &self.ed25519_pubkey.is_some())
            .field("peer_caps", &self.peer_caps)
            .field("force_cnsa2_strict", &self.force_cnsa2_strict)
            .finish()
    }
}

impl Drop for TrustedPeer {
    fn drop(&mut self) {
        if let Some(sec) = &mut self.mdns_secret {
            sec.zeroize();
        }
    }
}

impl TrustedPeer {
    #[must_use]
    pub fn has_cap(&self, cap: &str) -> bool {
        self.peer_caps.iter().any(|c| c == cap)
    }

    pub fn to_paired_peer_record(&self) -> Result<PairedPeerRecord, CryptoError> {
        let mldsa_pk: [u8; MLDSA87_PUBKEY_BYTES] = self
            .mldsa87_pubkey
            .as_slice()
            .try_into()
            .map_err(|_| CryptoError::InvalidPublicKeyLength(self.mldsa87_pubkey.len()))?;
        let mut rec = PairedPeerRecord::from_mldsa87(mldsa_pk);
        rec.ed25519_pubkey = self.ed25519_pubkey;
        Ok(rec)
    }

    pub fn validate(&self) -> Result<(), CryptoError> {
        if self.protocol_version != CNIME_NET_PROTOCOL_VERSION {
            return Err(CryptoError::ProtocolVersionMismatch {
                local: CNIME_NET_PROTOCOL_VERSION,
                remote: self.protocol_version,
            });
        }
        if self.pubkey_sha384.len() != SHA384_BYTES {
            return Err(CryptoError::UnsupportedCertificateKey);
        }
        if self.mldsa87_pubkey.len() != MLDSA87_PUBKEY_BYTES {
            return Err(CryptoError::InvalidPublicKeyLength(
                self.mldsa87_pubkey.len(),
            ));
        }
        if sha384_bytes(&self.mldsa87_pubkey).as_slice() != self.pubkey_sha384.as_slice() {
            return Err(CryptoError::VerificationFailed);
        }
        Ok(())
    }
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

/// Authenticated LAN `ip:port` cache entry populated ONLY after mutual ML-DSA-87 handshake (§4.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedLanPeerAddrs {
    pub device_id: [u8; 16],
    pub addrs: Vec<String>,
}

/// Migrates cached ML-DSA-87-authenticated LAN endpoints when a trusted peer's `device_id`
/// smoothly upgrades from a local QR random UUID to its authoritative cloud `device_id`.
/// Preserves endpoint ordering, deduplicates entries, and enforces `MAX_CACHED_LAN_ADDRS_PER_PEER`.
pub fn migrate_cached_lan_addrs(
    entries: &mut Vec<CachedLanPeerAddrs>,
    old_id: [u8; 16],
    new_id: [u8; 16],
) -> bool {
    if old_id == new_id || new_id == [0_u8; 16] {
        return false;
    }
    let mut migrated_addrs: Vec<String> = Vec::new();
    let mut had_old = false;
    entries.retain(|entry| {
        if entry.device_id == old_id {
            had_old = true;
            for addr in &entry.addrs {
                if !migrated_addrs.contains(addr) {
                    migrated_addrs.push(addr.clone());
                }
            }
            false
        } else {
            true
        }
    });
    if !had_old {
        return false;
    }
    if let Some(target) = entries.iter_mut().find(|e| e.device_id == new_id) {
        for addr in migrated_addrs {
            if !target.addrs.contains(&addr) {
                target.addrs.push(addr);
            }
        }
        target.addrs.truncate(MAX_CACHED_LAN_ADDRS_PER_PEER);
    } else if !migrated_addrs.is_empty() {
        migrated_addrs.truncate(MAX_CACHED_LAN_ADDRS_PER_PEER);
        if entries.len() >= MAX_CACHED_LAN_PEERS {
            entries.remove(0);
        }
        entries.push(CachedLanPeerAddrs {
            device_id: new_id,
            addrs: migrated_addrs,
        });
    }
    true
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCredentialsBlob {
    pub version: u16,
    pub device_id: [u8; 16],
    pub mldsa87_seed: [u8; MLDSA87_SEED_BYTES],
    pub device_token: Option<[u8; DEVICE_TOKEN_BYTES]>,
    pub hub_base_url: String,
    pub trusted_peers: Vec<TrustedPeer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mdns_secret: Option<[u8; MDNS_SECRET_BYTES]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_peer_ids: Vec<[u8; 16]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_pubkey_sha384: Vec<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<[u8; 16]>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub user_epoch: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub dir_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_discovery_key: Option<[u8; LAN_DISCOVERY_KEY_BYTES]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_directory_sha384: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passport: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub passport_expires_at_unix: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub passport_refreshed_at_unix: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_map_envelope: Option<SignedEnvelope>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub relay_map_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_map_sha384: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cached_lan_addrs: Vec<CachedLanPeerAddrs>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_ed25519_tombstones: Vec<RevokedEd25519TombstoneWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdr_relay_map_v3: Option<sdr_wire::SdrRelayMapV3>,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub sdr_relay_map_v3_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdr_relay_map_v3_sha384: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdr_relay_map_v3_hub_url: Option<String>,
}

impl fmt::Debug for DeviceCredentialsBlob {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCredentialsBlob")
            .field("version", &self.version)
            .field("device_id", &encode_hex(&self.device_id))
            .field("mldsa87_seed", &"<redacted>")
            .field(
                "device_token",
                &self.device_token.as_ref().map(|_| "<redacted>"),
            )
            .field("hub_base_url", &self.hub_base_url)
            .field("trusted_peers_len", &self.trusted_peers.len())
            .field(
                "mdns_secret",
                &self.mdns_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("revoked_peer_ids_len", &self.revoked_peer_ids.len())
            .field(
                "revoked_pubkey_sha384_len",
                &self.revoked_pubkey_sha384.len(),
            )
            .field(
                "revoked_ed25519_tombstones_len",
                &self.revoked_ed25519_tombstones.len(),
            )
            .field("user_id", &self.user_id.as_ref().map(|u| encode_hex(u)))
            .field("user_epoch", &self.user_epoch)
            .field("dir_seq", &self.dir_seq)
            .field(
                "lan_discovery_key",
                &self.lan_discovery_key.as_ref().map(|_| "<redacted>"),
            )
            .field("passport", &self.passport.as_ref().map(|_| "<redacted>"))
            .field("passport_expires_at_unix", &self.passport_expires_at_unix)
            .field("relay_map_seq", &self.relay_map_seq)
            .field("sdr_relay_map_v3_seq", &self.sdr_relay_map_v3_seq)
            .field("has_sdr_relay_map_v3", &self.sdr_relay_map_v3.is_some())
            .field("cached_lan_addrs_len", &self.cached_lan_addrs.len())
            .finish()
    }
}

impl Drop for DeviceCredentialsBlob {
    fn drop(&mut self) {
        self.mldsa87_seed.zeroize();
        if let Some(tok) = &mut self.device_token {
            tok.zeroize();
        }
        if let Some(sec) = &mut self.mdns_secret {
            sec.zeroize();
        }
        if let Some(key) = &mut self.lan_discovery_key {
            key.zeroize();
        }
        if let Some(pass) = &mut self.passport {
            pass.zeroize();
        }
    }
}

impl DeviceCredentialsBlob {
    pub fn new_unlinked(device_id: [u8; 16], identity: &MlDsa87Identity) -> Self {
        Self {
            version: DEVICE_CREDENTIALS_VERSION,
            device_id,
            mldsa87_seed: *identity.seed(),
            device_token: None,
            hub_base_url: DEFAULT_HUB_BASE_URL.to_owned(),
            trusted_peers: Vec::new(),
            mdns_secret: generate_mdns_secret().ok(),
            revoked_peer_ids: Vec::new(),
            revoked_pubkey_sha384: Vec::new(),
            user_id: None,
            user_epoch: 0,
            dir_seq: 0,
            lan_discovery_key: None,
            peer_directory_sha384: None,
            passport: None,
            passport_expires_at_unix: 0,
            passport_refreshed_at_unix: 0,
            relay_map_envelope: None,
            relay_map_seq: 0,
            relay_map_sha384: None,
            cached_lan_addrs: Vec::new(),
            revoked_ed25519_tombstones: Vec::new(),
            sdr_relay_map_v3: None,
            sdr_relay_map_v3_seq: 0,
            sdr_relay_map_v3_sha384: None,
            sdr_relay_map_v3_hub_url: None,
        }
    }

    /// Zeroizes and clears all Hub account credentials, offline Passport, `PeerDirectory`
    /// anti-rollback state, `lan_discovery_key`, Passport-protected `sdr_relay_map_v3`, and
    /// `hub_only` trusted peers (WITHOUT writing permanent Ed25519 revocation tombstones so
    /// re-logging into the same Hub account can smoothly re-bind deterministic subkeys!),
    /// while preserving locally QR-paired (`!hub_only`) peers and the public v2 `RelayMap`.
    pub fn clear_hub_account_state(&mut self) {
        if let Some(tok) = &mut self.device_token {
            tok.zeroize();
        }
        self.device_token = None;
        if let Some(pass) = &mut self.passport {
            pass.zeroize();
        }
        self.passport = None;
        self.passport_expires_at_unix = 0;
        self.passport_refreshed_at_unix = 0;
        if let Some(key) = &mut self.lan_discovery_key {
            key.zeroize();
        }
        self.lan_discovery_key = None;
        self.user_id = None;
        self.user_epoch = 0;
        self.dir_seq = 0;
        self.peer_directory_sha384 = None;
        self.sdr_relay_map_v3 = None;
        self.sdr_relay_map_v3_seq = 0;
        self.sdr_relay_map_v3_sha384 = None;
        self.sdr_relay_map_v3_hub_url = None;
        self.trusted_peers.retain(|p| !p.hub_only);
        for peer in &mut self.trusted_peers {
            peer.in_cloud_directory = false;
        }
        let remaining_ids: Vec<[u8; 16]> = self.trusted_peers.iter().map(|p| p.device_id).collect();
        self.cached_lan_addrs
            .retain(|c| remaining_ids.contains(&c.device_id));
    }

    /// Returns the exact count of currently trusted, non-revoked peers that belong to the linked
    /// cloud account's verified `PeerDirectory` (covering both `hub_only` cloud peers and
    /// promoted `!hub_only` QR peers while excluding pure local-only QR peers and self).
    #[must_use]
    pub fn trusted_cloud_peer_count(&self) -> usize {
        if self.device_token.is_none() || self.dir_seq == 0 {
            return 0;
        }
        self.trusted_peers
            .iter()
            .filter(|p| {
                p.device_id != self.device_id
                    && p.protocol_version == CNIME_NET_PROTOCOL_VERSION
                    && (p.in_cloud_directory || p.hub_only)
                    && !self.is_peer_revoked(&p.device_id, &p.pubkey_sha384)
            })
            .count()
    }

    /// Records a scoped Ed25519 revocation tombstone bound to `owner_pubkey_sha384` (48 B).
    pub fn record_revoked_ed25519_tombstone(
        &mut self,
        ed25519_pubkey: [u8; ED25519_PUBKEY_BYTES],
        owner_pubkey_sha384: &[u8],
    ) {
        if owner_pubkey_sha384.len() != SHA384_BYTES {
            return;
        }
        if self.revoked_ed25519_tombstones.iter().any(|t| {
            t.ed25519_pubkey == ed25519_pubkey
                && t.owner_pubkey_sha384.as_slice() == owner_pubkey_sha384
        }) {
            return;
        }
        if self.revoked_ed25519_tombstones.len() >= MAX_REVOKED_ENTRIES {
            self.revoked_ed25519_tombstones.remove(0);
        }
        self.revoked_ed25519_tombstones
            .push(RevokedEd25519TombstoneWire {
                ed25519_pubkey,
                owner_pubkey_sha384: owner_pubkey_sha384.to_vec(),
            });
    }

    /// Builds an in-memory `sdr_crypto::UnifiedTrustState` hydrated from `trusted_peers` and
    /// `revoked_ed25519_tombstones`.
    #[must_use]
    pub fn build_unified_trust_state(&self) -> UnifiedTrustState {
        let mut state = UnifiedTrustState::default();
        for tomb in &self.revoked_ed25519_tombstones {
            if let Ok(owner_fp) = <[u8; SHA384_BYTES]>::try_from(tomb.owner_pubkey_sha384.as_slice())
            {
                state
                    .revoked_ed25519_tombstones
                    .insert(tomb.ed25519_pubkey, owner_fp);
            }
        }
        for peer in &self.trusted_peers {
            if let Ok(rec) = peer.to_paired_peer_record() {
                let _ = state.insert_paired_record(rec);
            }
        }
        state
    }

    /// Records a LAN `ip:port` for `device_id` ONLY after completing mutual ML-DSA-87 authentication.
    /// Keeps at most `MAX_CACHED_LAN_ADDRS_PER_PEER` (3) most-recent addresses per peer.
    pub fn record_authenticated_lan_addr(
        &mut self,
        device_id: [u8; 16],
        addr: SocketAddr,
        allow_test_local: bool,
    ) -> bool {
        let normalized = match addr {
            SocketAddr::V4(_) => addr,
            SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
                Some(v4) => SocketAddr::new(std::net::IpAddr::V4(v4), v6.port()),
                None => addr,
            },
        };
        if device_id == [0_u8; 16] || !is_valid_cached_lan_addr(normalized, allow_test_local) {
            return false;
        }
        let addr_str = normalized.to_string();
        if let Some(entry) = self
            .cached_lan_addrs
            .iter_mut()
            .find(|e| e.device_id == device_id)
        {
            if entry.addrs.first().map(String::as_str) == Some(addr_str.as_str()) {
                return false;
            }
            entry.addrs.retain(|a| a != &addr_str);
            entry.addrs.insert(0, addr_str);
            entry.addrs.truncate(MAX_CACHED_LAN_ADDRS_PER_PEER);
            return true;
        }
        if self.cached_lan_addrs.len() >= MAX_CACHED_LAN_PEERS {
            self.cached_lan_addrs.remove(0);
        }
        self.cached_lan_addrs.push(CachedLanPeerAddrs {
            device_id,
            addrs: vec![addr_str],
        });
        true
    }

    /// Records both `device_id` and `pubkey_sha384` in the bounded revocation lists, and
    /// immediately purges any cached LAN endpoints for `device_id`.
    pub fn record_revoked_peer(&mut self, device_id: [u8; 16], pubkey_sha384: &[u8]) {
        self.cached_lan_addrs.retain(|c| c.device_id != device_id);
        if !self.revoked_peer_ids.contains(&device_id) {
            if self.revoked_peer_ids.len() >= MAX_REVOKED_ENTRIES {
                self.revoked_peer_ids.remove(0);
            }
            self.revoked_peer_ids.push(device_id);
        }
        if pubkey_sha384.len() == SHA384_BYTES
            && !self
                .revoked_pubkey_sha384
                .iter()
                .any(|h| h.as_slice() == pubkey_sha384)
        {
            if self.revoked_pubkey_sha384.len() >= MAX_REVOKED_ENTRIES {
                self.revoked_pubkey_sha384.remove(0);
            }
            self.revoked_pubkey_sha384.push(pubkey_sha384.to_vec());
        }
    }

    /// Returns `true` if either the `device_id` or the `pubkey_sha384` digest is revoked.
    #[must_use]
    pub fn is_peer_revoked(&self, device_id: &[u8; 16], pubkey_sha384: &[u8]) -> bool {
        self.revoked_peer_ids.contains(device_id)
            || self
                .revoked_pubkey_sha384
                .iter()
                .any(|h| h.as_slice() == pubkey_sha384)
    }

    /// Clears revocation entries (including own scoped Ed25519 tombstones) after an explicit
    /// in-person QR + SAS re-pairing.
    pub fn unrevoke_peer(&mut self, device_id: &[u8; 16], pubkey_sha384: &[u8]) {
        self.revoked_peer_ids.retain(|id| id != device_id);
        self.revoked_pubkey_sha384
            .retain(|h| h.as_slice() != pubkey_sha384);
        self.revoked_ed25519_tombstones
            .retain(|t| t.owner_pubkey_sha384.as_slice() != pubkey_sha384);
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    /// Clean-Slate `v2` fail-closed credentials loader: strictly requires `version == 2`
    /// and every `TrustedPeer.protocol_version == 2`. Legacy `v1` and future `v3+` blobs are
    /// detected via lightweight schema-agnostic probes BEFORE strict typed deserialization so
    /// schema changes (such as `v1` peers lacking `protocol_version` or `v3+` renamed fields)
    /// always report structured version errors instead of generic missing-field serde errors.
    pub fn from_json_bytes(raw: &[u8]) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct TopVersionProbe {
            #[serde(default)]
            version: Option<serde_json::Value>,
        }
        #[derive(Deserialize)]
        struct PeerVersionProbe {
            #[serde(default)]
            protocol_version: Option<serde_json::Value>,
        }
        #[derive(Deserialize)]
        struct PeersVersionProbe {
            #[serde(default)]
            trusted_peers: Option<Vec<PeerVersionProbe>>,
        }

        if let Ok(top) = serde_json::from_slice::<TopVersionProbe>(raw) {
            if let Some(ver) = top.version.as_ref().and_then(serde_json::Value::as_u64) {
                if ver != u64::from(DEVICE_CREDENTIALS_VERSION) {
                    return Err(serde::de::Error::custom(format!(
                        "unsupported credentials version {ver} (expected {}; re-pairing required)",
                        DEVICE_CREDENTIALS_VERSION
                    )));
                }
                if let Ok(peers_probe) = serde_json::from_slice::<PeersVersionProbe>(raw) {
                    if let Some(peers) = peers_probe.trusted_peers {
                        let expected_pv = u64::from(CNIME_NET_PROTOCOL_VERSION);
                        let mut max_future: Option<u64> = None;
                        let mut first_legacy: Option<u64> = None;
                        for peer in peers {
                            match peer.protocol_version {
                                None => {
                                    first_legacy.get_or_insert(1);
                                }
                                Some(val) => {
                                    if let Some(pv) = val.as_u64() {
                                        if pv > expected_pv {
                                            max_future =
                                                Some(max_future.map_or(pv, |cur| cur.max(pv)));
                                        } else if pv < expected_pv {
                                            first_legacy.get_or_insert(pv);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(future_pv) = max_future {
                            return Err(serde::de::Error::custom(format!(
                                "unsupported trusted peer protocol_version {future_pv} (expected {}; re-pairing required)",
                                CNIME_NET_PROTOCOL_VERSION
                            )));
                        }
                        if let Some(legacy_pv) = first_legacy {
                            return Err(serde::de::Error::custom(format!(
                                "unsupported trusted peer protocol_version {legacy_pv} (expected {}; re-pairing required)",
                                CNIME_NET_PROTOCOL_VERSION
                            )));
                        }
                    }
                }
            }
        }

        let blob: Self = serde_json::from_slice(raw)?;
        if blob.version != DEVICE_CREDENTIALS_VERSION {
            return Err(serde::de::Error::custom(format!(
                "unsupported credentials version {} (expected {}; re-pairing required)",
                blob.version, DEVICE_CREDENTIALS_VERSION
            )));
        }
        for peer in &blob.trusted_peers {
            if peer.protocol_version != CNIME_NET_PROTOCOL_VERSION {
                return Err(serde::de::Error::custom(format!(
                    "unsupported trusted peer protocol_version {} (expected {}; re-pairing required)",
                    peer.protocol_version, CNIME_NET_PROTOCOL_VERSION
                )));
            }
        }
        Ok(blob)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PqcManifestPayload {
    pub product: String,
    pub version: String,
    pub artifact_name: String,
    pub size: u64,
    pub sha384_hex: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PqcSignedManifest {
    pub payload: PqcManifestPayload,
    pub mldsa87_sig: Vec<u8>,
}

impl PqcSignedManifest {
    pub fn sign(payload: PqcManifestPayload, identity: &MlDsa87Identity) -> Result<Self, CryptoError> {
        let canonical = serde_json::to_vec(&payload)
            .map_err(|e| CryptoError::Manifest(e.to_string()))?;
        let sig = identity.sign(&canonical)?;
        Ok(Self {
            payload,
            mldsa87_sig: sig,
        })
    }

    pub fn verify(&self, release_pubkey: &[u8], artifact_bytes: &[u8]) -> Result<(), CryptoError> {
        if artifact_bytes.len() as u64 != self.payload.size {
            return Err(CryptoError::Manifest("artifact byte size mismatch".to_owned()));
        }
        let actual_hex = encode_hex(&sha384_bytes(artifact_bytes));
        if !actual_hex.eq_ignore_ascii_case(&self.payload.sha384_hex) {
            return Err(CryptoError::Manifest("artifact SHA-384 mismatch".to_owned()));
        }
        let canonical = serde_json::to_vec(&self.payload)
            .map_err(|e| CryptoError::Manifest(e.to_string()))?;
        verify_mldsa87(release_pubkey, &canonical, &self.mldsa87_sig)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_from_json_bytes_reports_version_errors_before_typed_schema_deserialization() {
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_a = MlDsa87Identity::generate().unwrap();
        let pc_b = MlDsa87Identity::generate().unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x11; 16], &mob_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x22; 16],
            device_name: "Legacy-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: pc_a.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: pc_a.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        let base_val: serde_json::Value =
            serde_json::from_slice(&blob.to_json_bytes().unwrap()).unwrap();

        // (a) Real legacy v1 blob with a paired PC missing `protocol_version` completely.
        let mut v1_val = base_val.clone();
        v1_val["version"] = serde_json::json!(1);
        v1_val["trusted_peers"][0]
            .as_object_mut()
            .unwrap()
            .remove("protocol_version");
        let err_v1 = DeviceCredentialsBlob::from_json_bytes(&serde_json::to_vec(&v1_val).unwrap())
            .unwrap_err()
            .to_string();
        assert!(
            err_v1.contains("unsupported credentials version 1 (expected 2; re-pairing required)"),
            "expected v1 version error, got: {err_v1}"
        );

        // (b) Future v3 blob with renamed/incompatible required fields.
        let v3_bytes = br#"{"version":3,"pqc_seed_v3":[1,2,3],"trusted_peers":{"schema":"v3"}}"#;
        let err_v3 = DeviceCredentialsBlob::from_json_bytes(v3_bytes)
            .unwrap_err()
            .to_string();
        assert!(
            err_v3.contains("unsupported credentials version 3 (expected 2; re-pairing required)"),
            "expected v3 version error, got: {err_v3}"
        );

        // (c) v2 blob with a peer missing `protocol_version` -> reports peer protocol_version 1.
        let mut v2_missing_pv = base_val.clone();
        v2_missing_pv["trusted_peers"][0]
            .as_object_mut()
            .unwrap()
            .remove("protocol_version");
        let err_missing =
            DeviceCredentialsBlob::from_json_bytes(&serde_json::to_vec(&v2_missing_pv).unwrap())
                .unwrap_err()
                .to_string();
        assert!(
            err_missing.contains(
                "unsupported trusted peer protocol_version 1 (expected 2; re-pairing required)"
            ),
            "expected missing peer protocol_version -> 1, got: {err_missing}"
        );

        // (d) v2 blob containing BOTH a v1 peer AND a v3 peer -> future v3 takes precedence!
        let mut mixed_blob = blob.clone();
        mixed_blob.trusted_peers.push(TrustedPeer {
            device_id: [0x33; 16],
            device_name: "Future-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: pc_b.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: pc_b.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: 3,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        let mut mixed_val: serde_json::Value =
            serde_json::from_slice(&mixed_blob.to_json_bytes().unwrap()).unwrap();
        mixed_val["trusted_peers"][0]["protocol_version"] = serde_json::json!(1);
        mixed_val["trusted_peers"][1]["protocol_version"] = serde_json::json!(3);
        let err_mixed =
            DeviceCredentialsBlob::from_json_bytes(&serde_json::to_vec(&mixed_val).unwrap())
                .unwrap_err()
                .to_string();
        assert!(
            err_mixed.contains(
                "unsupported trusted peer protocol_version 3 (expected 2; re-pairing required)"
            ),
            "expected future peer protocol_version 3 to take precedence over v1, got: {err_mixed}"
        );
    }

    #[test]
    fn test_device_identity_seed_regression_vector() {
        let mut seed = [0_u8; MLDSA87_SEED_BYTES];
        for (idx, b) in seed.iter_mut().enumerate() {
            *b = idx as u8;
        }
        let id = MlDsa87Identity::from_seed(seed).expect("deterministic identity from 32B seed");
        assert_eq!(id.public_key_bytes().len(), MLDSA87_PUBKEY_BYTES);
        assert_eq!(
            encode_hex(&id.public_key_bytes()[0..16]),
            "9792bcec2f2430686a82fccf3c2f5ff6"
        );
        assert_eq!(
            encode_hex(&id.public_key_bytes()[2576..2592]),
            "8ba90a974073326b31212aece0a34a60"
        );
        assert_eq!(
            encode_hex(&id.fingerprint_sha384()),
            "57a8bdb8699c4db011830200874c10c134673783ba0a2b166bd32f1e780328162b7a84e6dcb43709b1851efbf9fd34ea"
        );
        assert_eq!(
            encode_hex(&id.ed25519_public_key_array()),
            "64c82a0b30ab6f08113a891cb203bc5c520a9cc7ffe90c2bbaffc329500aa76b"
        );
        let proof = id
            .build_ed25519_binding_proof()
            .expect("build dual-signed binding proof");
        proof
            .verify(&id.public_key_array())
            .expect("binding proof must verify against ML-DSA-87 root pubkey");
    }

    #[test]
    fn clear_hub_account_state_preserves_qr_peers_and_does_not_write_permanent_tombstones() {
        let self_id = MlDsa87Identity::generate().unwrap();
        let hub_peer_id = MlDsa87Identity::generate().unwrap();
        let qr_peer_id = MlDsa87Identity::generate().unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &self_id);
        blob.device_token = Some([0xBB; DEVICE_TOKEN_BYTES]);
        blob.dir_seq = 2;
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x02; 16],
            device_name: "Hub-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: hub_peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: hub_peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: true,
            in_cloud_directory: true,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: Some(hub_peer_id.ed25519_public_key_array()),
            peer_caps: vec!["minisdr_ime_v1".to_owned()],
            force_cnsa2_strict: false,
        });
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x03; 16],
            device_name: "QR-PC".to_owned(),
            platform: PlatformKind::MacOS,
            can_serve_compute: true,
            pubkey_sha384: qr_peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: qr_peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: true,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: Some(qr_peer_id.ed25519_public_key_array()),
            peer_caps: vec!["minisdr_ime_v1".to_owned()],
            force_cnsa2_strict: false,
        });
        assert_eq!(blob.trusted_cloud_peer_count(), 2);
        blob.sdr_relay_map_v3_seq = 4;
        blob.sdr_relay_map_v3_sha384 = Some(vec![0xAA; 48]);
        blob.sdr_relay_map_v3_hub_url = Some(DEFAULT_HUB_BASE_URL.to_owned());

        blob.clear_hub_account_state();
        assert_eq!(blob.trusted_peers.len(), 1);
        assert_eq!(blob.trusted_peers[0].device_id, [0x03; 16]);
        assert!(!blob.trusted_peers[0].in_cloud_directory);
        assert_eq!(blob.trusted_cloud_peer_count(), 0);
        assert_eq!(
            blob.trusted_peers[0].ed25519_pubkey,
            Some(qr_peer_id.ed25519_public_key_array())
        );
        assert!(blob.revoked_ed25519_tombstones.is_empty());
        assert!(blob.sdr_relay_map_v3.is_none());
        assert_eq!(blob.sdr_relay_map_v3_seq, 0);
        assert!(blob.sdr_relay_map_v3_sha384.is_none());
        assert!(blob.sdr_relay_map_v3_hub_url.is_none());

        // Manual Debug must never leak relay node URLs.
        let dbg = format!("{blob:?}");
        assert!(dbg.contains("sdr_relay_map_v3_seq"));
        assert!(dbg.contains("has_sdr_relay_map_v3"));
    }

    #[test]
    fn legacy_credentials_json_with_redundant_cnur_v2_fields_deserializes_cleanly() {
        let self_id = MlDsa87Identity::generate().unwrap();
        let blob = DeviceCredentialsBlob::new_unlinked([0x42; 16], &self_id);
        let mut val: serde_json::Value =
            serde_json::from_slice(&blob.to_json_bytes().unwrap()).unwrap();

        // Inject redundant legacy CNUR v2 fields on disk (both top-level unknown keys and
        // `sdr_relay_map_v3.nodes[*]` with/without `udp_relay_addr`) to verify upgrade safety.
        val["legacy_cnur_v2_field"] = serde_json::json!("198.51.100.10:3478");
        val["sdr_relay_map_v3"] = serde_json::json!({
            "version": 3,
            "map_seq": 7,
            "generated_at": 1_767_000_000_i64,
            "expires_at": 1_767_086_400_i64,
            "nodes": [
                {
                    "id": "jp-legacy-1",
                    "region": "jp",
                    "signal_base_url": "https://relay-jp1.example.com",
                    "relay_ws_base_url": "wss://relay-jp1.example.com",
                    "stun_addrs": ["198.51.100.10:3478"],
                    "udp_relay_addr": "198.51.100.10:3478",
                    "udp_relay_v3_addr": "198.51.100.10:3479",
                    "priority": 10,
                    "protocol_version": CNIME_NET_PROTOCOL_VERSION
                },
                {
                    "id": "jp-v3-only-2",
                    "region": "jp",
                    "signal_base_url": "https://relay-jp2.example.com",
                    "relay_ws_base_url": "wss://relay-jp2.example.com",
                    "stun_addrs": ["198.51.100.11:3478"],
                    "udp_relay_v3_addr": "198.51.100.11:3479",
                    "priority": 20,
                    "protocol_version": CNIME_NET_PROTOCOL_VERSION
                }
            ],
            "kid": "ck-1",
            "signature_b64": "AAAA"
        });

        let parsed = DeviceCredentialsBlob::from_json_bytes(&serde_json::to_vec(&val).unwrap())
            .expect("legacy credentials JSON with redundant v2 fields must deserialize cleanly");
        let v3_map = parsed
            .sdr_relay_map_v3
            .as_ref()
            .expect("sdr_relay_map_v3 preserved");
        assert_eq!(v3_map.nodes.len(), 2);
        assert_eq!(v3_map.nodes[0].udp_relay_addr, "198.51.100.10:3478");
        assert_eq!(v3_map.nodes[1].udp_relay_addr, "");
        assert_eq!(
            v3_map.nodes[1].udp_relay_v3_addr.as_deref(),
            Some("198.51.100.11:3479")
        );

        // Also verify `RelayMapWire` tolerates both legacy present and omitted `udp_relay_addr`.
        let rm_json = serde_json::json!({
            "v": 2,
            "pv": CNIME_NET_PROTOCOL_VERSION,
            "map_seq": 2,
            "generated_at": 1_767_000_000_i64,
            "nodes": [
                {
                    "id": "n1",
                    "region": "jp",
                    "signal_base_url": "https://n1.example.com",
                    "relay_ws_base_url": "wss://n1.example.com",
                    "stun_addrs": ["198.51.100.10:3478"],
                    "udp_relay_addr": "198.51.100.10:3478",
                    "priority": 10,
                    "protocol_version": CNIME_NET_PROTOCOL_VERSION
                },
                {
                    "id": "n2",
                    "region": "jp",
                    "signal_base_url": "https://n2.example.com",
                    "relay_ws_base_url": "wss://n2.example.com",
                    "stun_addrs": ["198.51.100.11:3478"],
                    "priority": 20,
                    "protocol_version": CNIME_NET_PROTOCOL_VERSION
                }
            ]
        });
        let rm: crate::passport::RelayMapWire = serde_json::from_value(rm_json)
            .expect("RelayMapWire with/without udp_relay_addr must deserialize cleanly");
        assert_eq!(rm.nodes[0].udp_relay_addr, "198.51.100.10:3478");
        assert_eq!(rm.nodes[1].udp_relay_addr, "");
    }
}

#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    sdr_crypto::encode_hex(bytes)
}
