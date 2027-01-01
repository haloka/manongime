#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Display, Formatter};
use std::net::{IpAddr, SocketAddr};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::rand as aws_rand;
use aws_lc_rs::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD as BASE64_URL};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::crypto::{
    DeviceCredentialsBlob, MLDSA87_PUBKEY_BYTES, PlatformKind, SHA384_BYTES, TrustedPeer,
    encode_hex, migrate_cached_lan_addrs, sha384_bytes,
};
use crate::hub::{
    RELAY_WS_PATH_PREFIX, extract_authority, format_uuid, is_valid_authority, is_valid_port,
    is_valid_relay_session_id, is_valid_relay_ws_path, parse_uuid_bytes,
};
use crate::pairing::sanitize_device_name;
use crate::protocol::CNIME_NET_PROTOCOL_VERSION;
use crate::stun_mux::is_virtual_relay_ip;

pub const ENVELOPE_VERSION: u32 = 2;
pub const MAX_ENVELOPE_SIGS: usize = 2;
pub const MAX_KEY_SET_SIZE: usize = 4;
pub const MAX_KID_LEN: usize = 32;
pub const RAW_ED25519_KEY_B64_LEN: usize = 43;
pub const ED25519_SIG_B64_LEN: usize = 86;
pub const SHA384_B64_LEN: usize = 64;
pub const ED25519_KEY_BYTES: usize = 32;
pub const ED25519_SIG_BYTES: usize = 64;
pub const LAN_DISCOVERY_KEY_BYTES: usize = 32;
pub const MAX_PASSPORT_BYTES: usize = 1024;
pub const MAX_PEER_DIRECTORY_BYTES: usize = 256 * 1024;
pub const MAX_RELAY_MAP_BYTES: usize = 64 * 1024;
pub const MAX_REVOCATION_PROOF_BYTES: usize = 8 * 1024;

/// Domain separation prefixes strictly matching `buildplay/internal/ime/passport` (Clean-Slate `v2`).
pub const DOMAIN_PASSPORT: &[u8] = b"mnime-passport-v2\0";
pub const DOMAIN_PEER_DIRECTORY: &[u8] = b"mnime-peers-v2\0";
pub const DOMAIN_RELAY_MAP: &[u8] = b"mnime-relaymap-v2\0";
pub const DOMAIN_REVOCATION_PROOF: &[u8] = b"mnime-revoke-v2\0";

/// Embedded ClientKey trust root public key(s) (`<kid>:<43-char-b64url-ed25519-pub>`).
/// Derived from production `ime.client_key` and verified against `projects/cnime-website/site/relay-map.json`.
pub const EMBEDDED_CLIENT_PUBKEYS: &[&str] =
    &["ck-202612:Fo0ZQhgtVGLAEToQGE8AY819c5uawGRqvR4qHzxpquM"];

/// Factory-signed `relay-map.json` directly reused from `projects/cnime-website/site/relay-map.json`.
pub const EMBEDDED_RELAY_MAP_JSON: &str =
    include_str!("../../../../../cnime-website/site/relay-map.json");

/// Offline disaster-recovery mirror hosted on Cloudflare Pages when `imehub` is unreachable.
pub const DEFAULT_FALLBACK_RELAY_MAP_URL: &str = "https://ime.socie.link/relay-map.json";

/// Dual-IP pure-IPv4 stateless STUN-lite endpoints (`relay-jp1` + `bpprobe` `v4.p.socie.link`).
pub const DEFAULT_STUN_PROBE_HOSTS: [&str; 2] = [
    "relay-jp1.socie.link:3478",
    "v4.p.socie.link:3478",
];

/// Edwards25519 field prime `p = 2^255 - 19` in little-endian.
const ED25519_P_LE: [u8; 32] = [
    0xed, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0x7f,
];

/// All 5 compressed y-coordinates (bit 255 cleared) of the 8 Ed25519 small-order torsion points.
const ED25519_SMALL_ORDER_Y: [[u8; 32]; 5] = [
    [0x00; 32],
    [
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00,
    ],
    [
        0xec, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0x7f,
    ],
    [
        0xc7, 0x17, 0x6a, 0x70, 0x3d, 0x4d, 0xd8, 0x4f, 0xba, 0x3c, 0x0b, 0x76, 0x0d, 0x10,
        0x67, 0x0f, 0x2a, 0x20, 0x53, 0xfa, 0x2c, 0x39, 0xcc, 0xc6, 0x4e, 0xc7, 0xfd, 0x77,
        0x92, 0xac, 0x03, 0x7a,
    ],
    [
        0x26, 0xe8, 0x95, 0x8f, 0xc2, 0xb2, 0x27, 0xb0, 0x45, 0xc3, 0xf4, 0x89, 0xf2, 0xef,
        0x98, 0xf0, 0xd5, 0xdf, 0xac, 0x05, 0xd3, 0xc6, 0x33, 0x39, 0xb1, 0x38, 0x02, 0x88,
        0x6d, 0x53, 0xfc, 0x05,
    ],
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvelopeError {
    InvalidKey(String),
    InvalidEnvelope(String),
    BadSignature,
    InvalidPayload(String),
    ProtocolVersionMismatch { local: u16, remote: u16 },
    UidMismatch,
    RollbackRejected,
    UnknownRelayNode(String),
}

impl Display for EnvelopeError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey(m) => write!(f, "invalid Ed25519 key: {m}"),
            Self::InvalidEnvelope(m) => write!(f, "invalid signed envelope: {m}"),
            Self::BadSignature => write!(f, "envelope Ed25519 signature verification failed"),
            Self::InvalidPayload(m) => write!(f, "invalid envelope payload: {m}"),
            Self::ProtocolVersionMismatch { local, remote } => write!(
                f,
                "envelope protocol version mismatch (local v{local}, remote v{remote})"
            ),
            Self::UidMismatch => write!(f, "envelope uid does not match local paired user"),
            Self::RollbackRejected => write!(f, "envelope sequence rollback or equivocation rejected"),
            Self::UnknownRelayNode(id) => write!(f, "relay node {id:?} not present in verified RelayMap"),
        }
    }
}

impl std::error::Error for EnvelopeError {}

/// NAT traversal behavior classified by dual-IP pure-IPv4 STUN-lite probing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NatType {
    Cone,
    Symmetric,
    Blocked,
    #[default]
    Unknown,
}

impl NatType {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cone => "cone",
            Self::Symmetric => "symmetric",
            Self::Blocked => "blocked",
            Self::Unknown => "unknown",
        }
    }

    #[must_use]
    pub fn from_wire_str(raw: &str) -> Self {
        match raw.trim() {
            "cone" => Self::Cone,
            "symmetric" => Self::Symmetric,
            "blocked" => Self::Blocked,
            _ => Self::Unknown,
        }
    }

    /// Returns `true` when Tier-3 IPv4 UDP hole-punching is physically doomed and must be skipped:
    /// both endpoints `symmetric`, or either endpoint `blocked`.
    #[must_use]
    pub const fn should_skip_ipv4_punch(self, peer: Self) -> bool {
        matches!(
            (self, peer),
            (Self::Blocked, _) | (_, Self::Blocked) | (Self::Symmetric, Self::Symmetric)
        )
    }

    /// Returns `true` when one side is `symmetric` and the other is not `blocked`/`symmetric`
    /// (e.g. one-sided `symmetric` + `cone`), enabling authenticated `CNHP` v2 + `prflx` learning
    /// with a tightened 400ms relay headstart window.
    #[must_use]
    pub const fn is_one_sided_symmetric(self, peer: Self) -> bool {
        !self.should_skip_ipv4_punch(peer)
            && (matches!(self, Self::Symmetric) || matches!(peer, Self::Symmetric))
    }
}

/// Validates `^[a-zA-Z0-9_-]{1,32}$`.
pub fn validate_kid(kid: &str) -> Result<(), EnvelopeError> {
    if kid.is_empty() || kid.len() > MAX_KID_LEN {
        return Err(EnvelopeError::InvalidKey(format!(
            "invalid kid length {}",
            kid.len()
        )));
    }
    if !kid
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(EnvelopeError::InvalidKey(format!("invalid kid {kid:?}")));
    }
    Ok(())
}

/// Decodes unpadded base64url strictly, rejecting padding, whitespace, and non-canonical trailing bits.
pub fn decode_strict_b64url(s: &str) -> Result<Vec<u8>, EnvelopeError> {
    if s.is_empty()
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(EnvelopeError::InvalidEnvelope(
            "invalid base64url characters".to_owned(),
        ));
    }
    BASE64_URL
        .decode(s)
        .map_err(|_| EnvelopeError::InvalidEnvelope("invalid strict base64url".to_owned()))
}

#[must_use]
pub fn encode_b64url(bytes: &[u8]) -> String {
    BASE64_URL.encode(bytes)
}

/// Rejects wrong-length, all-zero, small-order torsion points, and non-canonical `y >= p` keys.
pub fn validate_ed25519_pubkey(pub_bytes: &[u8]) -> Result<[u8; ED25519_KEY_BYTES], EnvelopeError> {
    let arr: [u8; ED25519_KEY_BYTES] = pub_bytes
        .try_into()
        .map_err(|_| EnvelopeError::InvalidKey("pubkey must be 32 bytes".to_owned()))?;
    let mut y_le = arr;
    y_le[31] &= 0x7F;
    if ED25519_SMALL_ORDER_Y.iter().any(|bad| bad == &y_le) {
        return Err(EnvelopeError::InvalidKey(
            "small-order or zero Ed25519 public key rejected".to_owned(),
        ));
    }
    // Check y < p = 2^255 - 19 (compare most-significant byte first).
    let mut cmp = std::cmp::Ordering::Equal;
    for i in (0..32).rev() {
        cmp = y_le[i].cmp(&ED25519_P_LE[i]);
        if cmp != std::cmp::Ordering::Equal {
            break;
        }
    }
    if cmp != std::cmp::Ordering::Less {
        return Err(EnvelopeError::InvalidKey(
            "non-canonical Ed25519 public key (y >= p)".to_owned(),
        ));
    }
    Ok(arr)
}

/// Parses a canonical 36-char lowercase non-nil RFC 4122 UUID.
pub fn parse_canonical_uuid(s: &str) -> Result<[u8; 16], EnvelopeError> {
    if s.len() != 36
        || s.bytes()
            .any(|b| !(b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-'))
    {
        return Err(EnvelopeError::InvalidPayload(format!(
            "uuid must be 36-char lowercase canonical form: {s:?}"
        )));
    }
    let bytes = parse_uuid_bytes(s)
        .map_err(|_| EnvelopeError::InvalidPayload(format!("invalid uuid: {s:?}")))?;
    if bytes == [0_u8; 16] || format_uuid(&bytes) != s {
        return Err(EnvelopeError::InvalidPayload(
            "uuid must be canonical lowercase non-nil".to_owned(),
        ));
    }
    Ok(bytes)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientPublicKey {
    pub kid: String,
    pub pubkey: [u8; ED25519_KEY_BYTES],
}

impl ClientPublicKey {
    pub fn parse(raw: &str) -> Result<Self, EnvelopeError> {
        let trimmed = raw.trim();
        let Some((kid, b64)) = trimmed.split_once(':') else {
            return Err(EnvelopeError::InvalidKey(
                "public key must have format <kid>:<b64url_32B_pub>".to_owned(),
            ));
        };
        if b64.contains(':') {
            return Err(EnvelopeError::InvalidKey(
                "public key contains extra ':'".to_owned(),
            ));
        }
        validate_kid(kid)?;
        if b64.len() != RAW_ED25519_KEY_B64_LEN {
            return Err(EnvelopeError::InvalidKey(format!(
                "public key b64 must be {RAW_ED25519_KEY_B64_LEN} chars"
            )));
        }
        let decoded = decode_strict_b64url(b64)?;
        let pubkey = validate_ed25519_pubkey(&decoded)?;
        Ok(Self {
            kid: kid.to_owned(),
            pubkey,
        })
    }

    #[must_use]
    pub fn format_wire(&self) -> String {
        format!("{}:{}", self.kid, encode_b64url(&self.pubkey))
    }
}

/// Verified key set of 1..=4 distinct Ed25519 ClientKey public keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientKeySet {
    keys: HashMap<String, [u8; ED25519_KEY_BYTES]>,
}

impl ClientKeySet {
    pub fn new(pubkeys: Vec<ClientPublicKey>) -> Result<Self, EnvelopeError> {
        if pubkeys.is_empty() || pubkeys.len() > MAX_KEY_SET_SIZE {
            return Err(EnvelopeError::InvalidKey(format!(
                "key set must contain 1..={MAX_KEY_SET_SIZE} keys"
            )));
        }
        let mut keys = HashMap::with_capacity(pubkeys.len());
        for pk in pubkeys {
            validate_kid(&pk.kid)?;
            validate_ed25519_pubkey(&pk.pubkey)?;
            if keys.insert(pk.kid.clone(), pk.pubkey).is_some() {
                return Err(EnvelopeError::InvalidKey(format!(
                    "duplicate kid {:?}",
                    pk.kid
                )));
            }
        }
        Ok(Self { keys })
    }

    pub fn parse_entries(entries: &[&str]) -> Result<Self, EnvelopeError> {
        let mut out = Vec::with_capacity(entries.len());
        for &raw in entries {
            out.push(ClientPublicKey::parse(raw)?);
        }
        Self::new(out)
    }

    /// Loads the embedded production ClientKey trust root(s).
    /// Respects optional compile-time `MNIME_CLIENT_PUBKEY` (comma-separated `<kid>:<b64url_32B_pub>`),
    /// falling back to `EMBEDDED_CLIENT_PUBKEYS`.
    #[must_use]
    pub fn embedded() -> Self {
        if let Some(raw) = option_env!("MNIME_CLIENT_PUBKEY") {
            let entries: Vec<&str> = raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            if !entries.is_empty() {
                return Self::parse_entries(&entries)
                    .expect("MNIME_CLIENT_PUBKEY must be valid");
            }
        }
        Self::parse_entries(EMBEDDED_CLIENT_PUBKEYS)
            .expect("EMBEDDED_CLIENT_PUBKEYS must be valid")
    }

    #[must_use]
    pub fn lookup(&self, kid: &str) -> Option<&[u8; ED25519_KEY_BYTES]> {
        self.keys.get(kid)
    }
}

/// Ed25519 signing key helper (used by cross-crate integration & adversarial security tests).
pub struct ClientSigningKey {
    kid: String,
    seed: [u8; ED25519_KEY_BYTES],
    key_pair: Ed25519KeyPair,
}

impl Drop for ClientSigningKey {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}

impl ClientSigningKey {
    pub fn generate(kid: &str) -> Result<Self, EnvelopeError> {
        validate_kid(kid)?;
        let mut seed = [0_u8; ED25519_KEY_BYTES];
        aws_rand::fill(&mut seed)
            .map_err(|_| EnvelopeError::InvalidKey("rng failure".to_owned()))?;
        let res = Self::from_seed(kid, seed);
        seed.zeroize();
        res
    }

    pub fn from_seed(kid: &str, seed: [u8; ED25519_KEY_BYTES]) -> Result<Self, EnvelopeError> {
        validate_kid(kid)?;
        let key_pair = Ed25519KeyPair::from_seed_unchecked(&seed)
            .map_err(|_| EnvelopeError::InvalidKey("ed25519 seed init failed".to_owned()))?;
        validate_ed25519_pubkey(key_pair.public_key().as_ref())?;
        Ok(Self {
            kid: kid.to_owned(),
            seed,
            key_pair,
        })
    }

    #[must_use]
    pub fn public_key(&self) -> ClientPublicKey {
        let pubkey: [u8; ED25519_KEY_BYTES] = self
            .key_pair
            .public_key()
            .as_ref()
            .try_into()
            .expect("32-byte Ed25519 pubkey");
        ClientPublicKey {
            kid: self.kid.clone(),
            pubkey,
        }
    }

    pub fn sign_domain(&self, domain: &[u8], raw_payload: &[u8]) -> [u8; ED25519_SIG_BYTES] {
        let mut msg = Vec::with_capacity(domain.len() + raw_payload.len());
        msg.extend_from_slice(domain);
        msg.extend_from_slice(raw_payload);
        let sig = self.key_pair.sign(&msg);
        sig.as_ref()
            .try_into()
            .expect("64-byte Ed25519 signature")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvelopeSignature {
    pub kid: String,
    pub sig_b64: String,
}

/// Single-representation signed envelope (`v`, `payload_b64`, `sigs` — strictly NO shadow `payload`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedEnvelope {
    pub v: u32,
    pub payload_b64: String,
    pub sigs: Vec<EnvelopeSignature>,
}

/// Signs `payload` under `domain` with 1..=2 signing keys.
pub fn sign_envelope<T: Serialize>(
    domain: &[u8],
    payload: &T,
    keys: &[&ClientSigningKey],
) -> Result<SignedEnvelope, EnvelopeError> {
    if keys.is_empty() || keys.len() > MAX_ENVELOPE_SIGS {
        return Err(EnvelopeError::InvalidEnvelope(
            "envelope requires 1..=2 signing keys".to_owned(),
        ));
    }
    let mut seen = HashSet::with_capacity(keys.len());
    for k in keys {
        if !seen.insert(k.kid.as_str()) {
            return Err(EnvelopeError::InvalidKey(format!(
                "duplicate signing kid {:?}",
                k.kid
            )));
        }
    }
    let raw = serde_json::to_vec(payload)
        .map_err(|e| EnvelopeError::InvalidPayload(e.to_string()))?;
    let sigs = keys
        .iter()
        .map(|k| EnvelopeSignature {
            kid: k.kid.clone(),
            sig_b64: encode_b64url(&k.sign_domain(domain, &raw)),
        })
        .collect();
    Ok(SignedEnvelope {
        v: ENVELOPE_VERSION,
        payload_b64: encode_b64url(&raw),
        sigs,
    })
}

/// Verifies `env` under `domain` against `keys` FIRST, and ONLY THEN deserializes `T` from the
/// verified raw bytes. Returns `(parsed, raw_bytes, sha384(raw_bytes))`.
pub fn verify_envelope<T: for<'de> Deserialize<'de>>(
    env: &SignedEnvelope,
    domain: &[u8],
    keys: &ClientKeySet,
    max_payload_bytes: usize,
) -> Result<(T, Vec<u8>, [u8; SHA384_BYTES]), EnvelopeError> {
    if env.v != ENVELOPE_VERSION {
        return Err(EnvelopeError::InvalidEnvelope(format!(
            "unsupported envelope version {}",
            env.v
        )));
    }
    if env.sigs.is_empty() || env.sigs.len() > MAX_ENVELOPE_SIGS {
        return Err(EnvelopeError::InvalidEnvelope(format!(
            "invalid envelope signature count {}",
            env.sigs.len()
        )));
    }
    // Check base64url length upper bound before allocating decode buffer.
    let max_b64 = (max_payload_bytes.saturating_mul(4) / 3).saturating_add(4);
    if env.payload_b64.len() > max_b64 {
        return Err(EnvelopeError::InvalidEnvelope(
            "payload_b64 exceeds size limit".to_owned(),
        ));
    }
    let raw = decode_strict_b64url(&env.payload_b64)?;
    if raw.len() > max_payload_bytes {
        return Err(EnvelopeError::InvalidEnvelope(
            "decoded payload exceeds size limit".to_owned(),
        ));
    }

    let mut msg = Vec::with_capacity(domain.len() + raw.len());
    msg.extend_from_slice(domain);
    msg.extend_from_slice(&raw);

    let mut seen_kids = HashSet::with_capacity(env.sigs.len());
    let mut verified = false;
    for s in &env.sigs {
        validate_kid(&s.kid)?;
        if !seen_kids.insert(s.kid.as_str()) {
            return Err(EnvelopeError::InvalidEnvelope(format!(
                "duplicate sig kid {:?}",
                s.kid
            )));
        }
        if s.sig_b64.len() != ED25519_SIG_B64_LEN {
            return Err(EnvelopeError::InvalidEnvelope(
                "invalid sig_b64 length".to_owned(),
            ));
        }
        let sig_bytes = decode_strict_b64url(&s.sig_b64)?;
        if sig_bytes.len() != ED25519_SIG_BYTES {
            return Err(EnvelopeError::InvalidEnvelope(
                "invalid sig_b64 byte length".to_owned(),
            ));
        }
        if let Some(pub_bytes) = keys.lookup(&s.kid) {
            let verifier = UnparsedPublicKey::new(&ED25519, pub_bytes);
            if verifier.verify(&msg, &sig_bytes).is_ok() {
                verified = true;
            }
        }
    }
    if !verified {
        return Err(EnvelopeError::BadSignature);
    }
    let parsed: T = serde_json::from_slice(&raw)
        .map_err(|e| EnvelopeError::InvalidPayload(format!("json decode: {e}")))?;
    let raw_sha384 = sha384_bytes(&raw);
    Ok((parsed, raw, raw_sha384))
}

// ---------------------------------------------------------------------------
// PeerDirectory (`mnime-peers-v2\0`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerDirectoryDeviceWire {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub can_serve_compute: bool,
    pub mldsa87_pubkey_b64: String,
    pub pubkey_sha384_hex: String,
    pub passport_gen: i64,
    pub protocol_version: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerDirectoryWire {
    pub v: u32,
    pub pv: u16,
    pub uid: String,
    pub user_epoch: i64,
    pub dir_seq: i64,
    pub lan_discovery_key_b64: String,
    pub issued_at: i64,
    pub devices: Vec<PeerDirectoryDeviceWire>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct VerifiedPeerDirectoryDevice {
    pub device_id: [u8; 16],
    pub device_name: String,
    pub platform: PlatformKind,
    pub can_serve_compute: bool,
    pub passport_gen: u64,
    pub protocol_version: u16,
    pub trusted_peer: TrustedPeer,
}

impl fmt::Debug for VerifiedPeerDirectoryDevice {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedPeerDirectoryDevice")
            .field("device_id", &format_uuid(&self.device_id))
            .field("device_name", &self.device_name)
            .field("platform", &self.platform)
            .field("can_serve_compute", &self.can_serve_compute)
            .field("passport_gen", &self.passport_gen)
            .field("protocol_version", &self.protocol_version)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct VerifiedPeerDirectory {
    pub uid: [u8; 16],
    pub user_epoch: u64,
    pub dir_seq: u64,
    pub lan_discovery_key: [u8; LAN_DISCOVERY_KEY_BYTES],
    pub issued_at: i64,
    pub devices: Vec<VerifiedPeerDirectoryDevice>,
    pub raw_sha384: [u8; SHA384_BYTES],
    /// Canonical SHA-384 over all semantic trust fields excluding the per-response `issued_at`
    /// timestamp (so repeated `/passport/refresh` responses at the same `dir_seq` match while
    /// any equivocation in `uid`/`user_epoch`/`lan_discovery_key`/`devices` is rejected).
    pub content_sha384: [u8; SHA384_BYTES],
}

impl fmt::Debug for VerifiedPeerDirectory {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedPeerDirectory")
            .field("uid", &format_uuid(&self.uid))
            .field("user_epoch", &self.user_epoch)
            .field("dir_seq", &self.dir_seq)
            .field("lan_discovery_key", &"<redacted>")
            .field("issued_at", &self.issued_at)
            .field("devices_len", &self.devices.len())
            .finish()
    }
}

impl Drop for VerifiedPeerDirectory {
    fn drop(&mut self) {
        self.lan_discovery_key.zeroize();
    }
}

impl VerifiedPeerDirectory {
    /// Checks monotonic `dir_seq` anti-rollback: accepts `new.dir_seq > local_dir_seq`, or
    /// `new.dir_seq == local_dir_seq` ONLY when the canonical semantic content hash matches
    /// identically (tolerating refreshed `issued_at` timestamps at unchanged `dir_seq` while
    /// strictly rejecting any equivocation in trust fields or device list).
    pub fn check_anti_rollback(
        &self,
        local_dir_seq: u64,
        local_sha384: Option<&[u8]>,
    ) -> Result<(), EnvelopeError> {
        if local_dir_seq == 0 {
            return Ok(());
        }
        if self.dir_seq > local_dir_seq {
            return Ok(());
        }
        if self.dir_seq == local_dir_seq
            && local_sha384.is_some_and(|h| {
                h == self.content_sha384.as_slice() || h == self.raw_sha384.as_slice()
            })
        {
            return Ok(());
        }
        Err(EnvelopeError::RollbackRejected)
    }

    /// Returns `true` if `self_device_id` is absent from `devices` or `user_epoch` advanced beyond
    /// our paired `local_user_epoch` (when `local_user_epoch >= 1`).
    #[must_use]
    pub fn is_self_revoked(&self, self_device_id: &[u8; 16], local_user_epoch: u64) -> bool {
        if local_user_epoch >= 1 && self.user_epoch > local_user_epoch {
            return true;
        }
        !self.devices.iter().any(|d| &d.device_id == self_device_id)
    }
}

pub fn verify_peer_directory(
    env: &SignedEnvelope,
    keys: &ClientKeySet,
    expected_uid: Option<[u8; 16]>,
) -> Result<VerifiedPeerDirectory, EnvelopeError> {
    let (wire, _raw, raw_sha384): (PeerDirectoryWire, _, _) =
        verify_envelope(env, DOMAIN_PEER_DIRECTORY, keys, MAX_PEER_DIRECTORY_BYTES)?;
    if wire.v != ENVELOPE_VERSION {
        return Err(EnvelopeError::InvalidPayload(
            "peer_directory version must be 2".to_owned(),
        ));
    }
    if wire.pv != CNIME_NET_PROTOCOL_VERSION {
        return Err(EnvelopeError::ProtocolVersionMismatch {
            local: CNIME_NET_PROTOCOL_VERSION,
            remote: wire.pv,
        });
    }
    let uid = parse_canonical_uuid(&wire.uid)?;
    if let Some(exp) = expected_uid
        && exp != [0_u8; 16]
        && uid != exp
    {
        return Err(EnvelopeError::UidMismatch);
    }
    if wire.user_epoch < 1 || wire.dir_seq < 1 {
        return Err(EnvelopeError::InvalidPayload(
            "user_epoch and dir_seq must be >= 1".to_owned(),
        ));
    }
    if wire.lan_discovery_key_b64.len() != RAW_ED25519_KEY_B64_LEN {
        return Err(EnvelopeError::InvalidPayload(
            "lan_discovery_key_b64 must be 43 chars".to_owned(),
        ));
    }
    let lan_key_vec = decode_strict_b64url(&wire.lan_discovery_key_b64)?;
    let lan_discovery_key: [u8; LAN_DISCOVERY_KEY_BYTES] = lan_key_vec.try_into().map_err(|_| {
        EnvelopeError::InvalidPayload("lan_discovery_key must decode to 32 bytes".to_owned())
    })?;

    let mut seen_ids = HashSet::with_capacity(wire.devices.len());
    let mut seen_pks = HashSet::with_capacity(wire.devices.len());
    let mut devices = Vec::with_capacity(wire.devices.len());
    for d in wire.devices {
        let device_id = parse_canonical_uuid(&d.device_id)?;
        if !seen_ids.insert(device_id) {
            return Err(EnvelopeError::InvalidPayload(format!(
                "duplicate device_id {}",
                d.device_id
            )));
        }
        if d.passport_gen < 1 {
            return Err(EnvelopeError::InvalidPayload(
                "device passport_gen must be >= 1".to_owned(),
            ));
        }
        if d.protocol_version == 0 {
            return Err(EnvelopeError::InvalidPayload(
                "device protocol_version must be >= 1".to_owned(),
            ));
        }
        if d.pubkey_sha384_hex.len() != 96
            || !d
                .pubkey_sha384_hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(EnvelopeError::InvalidPayload(
                "pubkey_sha384_hex must be 96 lowercase hex chars".to_owned(),
            ));
        }
        if !seen_pks.insert(d.pubkey_sha384_hex.clone()) {
            return Err(EnvelopeError::InvalidPayload(
                "duplicate pubkey_sha384_hex in peer_directory".to_owned(),
            ));
        }
        if d.mldsa87_pubkey_b64.len() != 3456
            || d.mldsa87_pubkey_b64.contains('\r')
            || d.mldsa87_pubkey_b64.contains('\n')
        {
            return Err(EnvelopeError::InvalidPayload(
                "invalid mldsa87_pubkey_b64 length or format".to_owned(),
            ));
        }
        let pk_bytes = BASE64_STD.decode(&d.mldsa87_pubkey_b64).map_err(|_| {
            EnvelopeError::InvalidPayload("invalid mldsa87_pubkey_b64 base64".to_owned())
        })?;
        if pk_bytes.len() != MLDSA87_PUBKEY_BYTES {
            return Err(EnvelopeError::InvalidPayload(
                "mldsa87_pubkey_b64 must decode to 2592 bytes".to_owned(),
            ));
        }
        let actual_sha = sha384_bytes(&pk_bytes);
        if encode_hex(&actual_sha) != d.pubkey_sha384_hex {
            return Err(EnvelopeError::InvalidPayload(
                "peer_directory pubkey_sha384_hex mismatch".to_owned(),
            ));
        }
        let platform = match d.platform.as_str() {
            "windows" => PlatformKind::Windows,
            "macos" => PlatformKind::MacOS,
            "android" => PlatformKind::Android,
            other => {
                return Err(EnvelopeError::InvalidPayload(format!(
                    "unknown device platform {other:?}"
                )));
            }
        };
        let clean_name = sanitize_device_name(&d.device_name)
            .unwrap_or_else(|_| "Peer".to_owned());
        let trusted_peer = TrustedPeer {
            device_id,
            device_name: clean_name.clone(),
            platform,
            can_serve_compute: d.can_serve_compute,
            pubkey_sha384: actual_sha.to_vec(),
            mldsa87_pubkey: pk_bytes,
            mdns_secret: None,
            hub_only: true,
            in_cloud_directory: true,
            protocol_version: d.protocol_version,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        };
        if d.protocol_version == CNIME_NET_PROTOCOL_VERSION {
            trusted_peer
                .validate()
                .map_err(|e| EnvelopeError::InvalidPayload(e.to_string()))?;
        }
        devices.push(VerifiedPeerDirectoryDevice {
            device_id,
            device_name: clean_name,
            platform,
            can_serve_compute: d.can_serve_compute,
            passport_gen: u64::try_from(d.passport_gen).unwrap_or(1),
            protocol_version: d.protocol_version,
            trusted_peer,
        });
    }

    let user_epoch = u64::try_from(wire.user_epoch).unwrap_or(1);
    let dir_seq = u64::try_from(wire.dir_seq).unwrap_or(1);
    let content_sha384 = compute_peer_directory_content_sha384(
        wire.v,
        &uid,
        user_epoch,
        dir_seq,
        &lan_discovery_key,
        &devices,
    );

    Ok(VerifiedPeerDirectory {
        uid,
        user_epoch,
        dir_seq,
        lan_discovery_key,
        issued_at: wire.issued_at,
        devices,
        raw_sha384,
        content_sha384,
    })
}

fn compute_peer_directory_content_sha384(
    v: u32,
    uid: &[u8; 16],
    user_epoch: u64,
    dir_seq: u64,
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    devices: &[VerifiedPeerDirectoryDevice],
) -> [u8; SHA384_BYTES] {
    let mut sorted: Vec<&VerifiedPeerDirectoryDevice> = devices.iter().collect();
    sorted.sort_by_key(|d| d.device_id);
    let mut buf = Vec::with_capacity(128 + sorted.len() * 136);
    buf.extend_from_slice(b"mnime-peerdir-content-v2\0");
    buf.extend_from_slice(&v.to_le_bytes());
    buf.extend_from_slice(uid);
    buf.extend_from_slice(&user_epoch.to_le_bytes());
    buf.extend_from_slice(&dir_seq.to_le_bytes());
    buf.extend_from_slice(lan_discovery_key);
    buf.extend_from_slice(&(sorted.len() as u64).to_le_bytes());
    for d in sorted {
        buf.extend_from_slice(&d.device_id);
        let name_bytes = d.device_name.as_bytes();
        buf.extend_from_slice(&(name_bytes.len() as u64).to_le_bytes());
        buf.extend_from_slice(name_bytes);
        let plat_b: u8 = match d.platform {
            PlatformKind::Windows => 1,
            PlatformKind::MacOS => 2,
            PlatformKind::Android => 3,
        };
        buf.push(plat_b);
        buf.push(u8::from(d.can_serve_compute));
        buf.extend_from_slice(&d.passport_gen.to_le_bytes());
        buf.extend_from_slice(&d.trusted_peer.pubkey_sha384);
        buf.extend_from_slice(&d.protocol_version.to_le_bytes());
    }
    let out = sha384_bytes(&buf);
    buf.zeroize();
    out
}

// ---------------------------------------------------------------------------
// RelayMap (`mnime-relaymap-v2\0`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayMapNode {
    pub id: String,
    pub region: String,
    pub signal_base_url: String,
    pub relay_ws_base_url: String,
    #[serde(default)]
    pub stun_addrs: Vec<String>,
    #[serde(default)]
    pub udp_relay_addr: String,
    pub priority: i32,
    pub protocol_version: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayMapWire {
    pub v: u32,
    pub pv: u16,
    pub map_seq: i64,
    pub generated_at: i64,
    pub nodes: Vec<RelayMapNode>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedRelayMap {
    pub map_seq: u64,
    pub generated_at: i64,
    pub nodes: Vec<RelayMapNode>,
    pub raw_sha384: [u8; SHA384_BYTES],
    /// Canonical SHA-384 over all routing fields (`v`, `map_seq`, sorted `nodes`) excluding
    /// per-response `generated_at` so `imehub/api/v1/ime/relay-map` and static
    /// `ime.socie.link/relay-map.json` at identical `map_seq` interoperate cleanly while
    /// rejecting any equivocation in node definitions.
    pub content_sha384: [u8; SHA384_BYTES],
}

impl VerifiedRelayMap {
    /// Checks monotonic `map_seq` anti-rollback (tolerating different `generated_at` timestamps
    /// when `map_seq` and all routing fields match identically, rejecting any equivocation).
    pub fn check_anti_rollback(
        &self,
        local_map_seq: u64,
        local_sha384: Option<&[u8]>,
    ) -> Result<(), EnvelopeError> {
        if local_map_seq == 0 {
            return Ok(());
        }
        if self.map_seq > local_map_seq {
            return Ok(());
        }
        if self.map_seq == local_map_seq
            && local_sha384.is_some_and(|h| {
                h == self.content_sha384.as_slice() || h == self.raw_sha384.as_slice()
            })
        {
            return Ok(());
        }
        Err(EnvelopeError::RollbackRejected)
    }

    /// Returns nodes ordered by `priority` descending (higher numeric priority first).
    #[must_use]
    pub fn sorted_nodes(&self) -> Vec<&RelayMapNode> {
        let mut out: Vec<&RelayMapNode> = self.nodes.iter().collect();
        out.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.id.cmp(&b.id)));
        out
    }

    #[must_use]
    pub fn find_node(&self, relay_id: &str) -> Option<&RelayMapNode> {
        self.nodes.iter().find(|n| n.id == relay_id)
    }

    /// Resolves `(relay_ws_base_url, validated_ws_path)` strictly from this verified `RelayMap`
    /// for `relay_id`, validating `session_id` (`^[A-Za-z0-9_-]{43}$`) and exact `ws_path` match.
    pub fn resolve_relay_ws_target(
        &self,
        relay_id: &str,
        session_id: &str,
        ws_path: &str,
    ) -> Result<(&str, String), EnvelopeError> {
        if !is_valid_relay_session_id(session_id)
            || !is_valid_relay_ws_path(ws_path)
            || ws_path.strip_prefix(RELAY_WS_PATH_PREFIX) != Some(session_id)
        {
            return Err(EnvelopeError::InvalidPayload(
                "invalid relay session_id or ws_path".to_owned(),
            ));
        }
        let node = self
            .find_node(relay_id)
            .ok_or_else(|| EnvelopeError::UnknownRelayNode(relay_id.to_owned()))?;
        Ok((node.relay_ws_base_url.as_str(), ws_path.to_owned()))
    }

    /// Returns STUN probe host list from the preferred node (or default dual-IP STUN hosts).
    #[must_use]
    pub fn preferred_stun_hosts(&self) -> Vec<String> {
        for node in self.sorted_nodes() {
            if !node.stun_addrs.is_empty() {
                return node.stun_addrs.clone();
            }
        }
        DEFAULT_STUN_PROBE_HOSTS
            .iter()
            .map(|s| (*s).to_owned())
            .collect()
    }
}

pub fn verify_relay_map(
    env: &SignedEnvelope,
    keys: &ClientKeySet,
    allow_dev: bool,
) -> Result<VerifiedRelayMap, EnvelopeError> {
    let (wire, _raw, raw_sha384): (RelayMapWire, _, _) =
        verify_envelope(env, DOMAIN_RELAY_MAP, keys, MAX_RELAY_MAP_BYTES)?;
    validate_relay_map_wire(&wire, allow_dev)?;
    let map_seq = u64::try_from(wire.map_seq).unwrap_or(1);
    let content_sha384 = compute_relay_map_content_sha384(wire.v, map_seq, &wire.nodes);
    Ok(VerifiedRelayMap {
        map_seq,
        generated_at: wire.generated_at,
        nodes: wire.nodes,
        raw_sha384,
        content_sha384,
    })
}

fn compute_relay_map_content_sha384(
    v: u32,
    map_seq: u64,
    nodes: &[RelayMapNode],
) -> [u8; SHA384_BYTES] {
    let mut sorted: Vec<&RelayMapNode> = nodes.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));
    let mut buf = Vec::with_capacity(128 + sorted.len() * 224);
    buf.extend_from_slice(b"mnime-relaymap-content-v2\0");
    buf.extend_from_slice(&v.to_le_bytes());
    buf.extend_from_slice(&map_seq.to_le_bytes());
    buf.extend_from_slice(&(sorted.len() as u64).to_le_bytes());
    for n in sorted {
        for field in [
            n.id.as_str(),
            n.region.as_str(),
            n.signal_base_url.as_str(),
            n.relay_ws_base_url.as_str(),
        ] {
            let bytes = field.as_bytes();
            buf.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            buf.extend_from_slice(bytes);
        }
        buf.extend_from_slice(&(n.stun_addrs.len() as u64).to_le_bytes());
        for sa in &n.stun_addrs {
            let bytes = sa.as_bytes();
            buf.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            buf.extend_from_slice(bytes);
        }
        let udp_bytes = n.udp_relay_addr.as_bytes();
        buf.extend_from_slice(&(udp_bytes.len() as u64).to_le_bytes());
        buf.extend_from_slice(udp_bytes);
        buf.extend_from_slice(&n.priority.to_le_bytes());
        buf.extend_from_slice(&n.protocol_version.to_le_bytes());
    }
    sha384_bytes(&buf)
}

/// Maximum wall-clock skew tolerated when validating `SdrRelayMapV3.expires_at`.
pub const CLOCK_SKEW_TOLERANCE_SECS: i64 = 120;

/// Verified `SdrRelayMapV3` directory returned by center `bp-ime` `GET /api/v1/sdr/relay-map`.
/// Manual `Debug` redacts node URLs and `K_obf` secrets per `SAFE-001` (`190 §3.4`, `§6.4(1)`).
#[derive(Clone, PartialEq, Eq)]
pub struct VerifiedSdrRelayMapV3 {
    pub version: u16,
    pub map_seq: i64,
    pub generated_at: i64,
    pub expires_at: i64,
    pub nodes: Vec<sdr_wire::SdrRelayMapNodeV3>,
    pub content_sha384: [u8; SHA384_BYTES],
}

impl fmt::Debug for VerifiedSdrRelayMapV3 {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedSdrRelayMapV3")
            .field("version", &self.version)
            .field("map_seq", &self.map_seq)
            .field("generated_at", &self.generated_at)
            .field("expires_at", &self.expires_at)
            .field("nodes_len", &self.nodes.len())
            .finish()
    }
}

impl VerifiedSdrRelayMapV3 {
    /// Five-step verification chain (`190 §6.4(1)`):
    /// 1. Ed25519 signature verification under `minisdr-relaymap-v3\0` via `client_keys.lookup(kid).copied()`;
    /// 2. `expires_at` expiry check (with `CLOCK_SKEW_TOLERANCE_SECS`);
    /// 3. All node URL + `udp_relay_v3_addr` SSRF checks;
    /// 4. Canonical `content_sha384` computation for same-`map_seq` anti-equivocation.
    pub fn verify_and_check(
        map: &sdr_wire::SdrRelayMapV3,
        client_keys: &ClientKeySet,
        now_unix: i64,
        allow_test_local: bool,
    ) -> Result<Self, EnvelopeError> {
        map.verify_ed25519(|kid| client_keys.lookup(kid).copied())
            .map_err(|e| {
                let msg = e.to_string();
                if msg.contains("signature verification failed") {
                    EnvelopeError::BadSignature
                } else {
                    EnvelopeError::InvalidPayload(msg)
                }
            })?;
        if map.expires_at <= now_unix.saturating_sub(CLOCK_SKEW_TOLERANCE_SECS) {
            return Err(EnvelopeError::InvalidPayload(
                "SdrRelayMapV3 has expired".to_owned(),
            ));
        }
        for node in &map.nodes {
            validate_kid(&node.id)?;
            let compat = RelayMapNode {
                id: node.id.clone(),
                region: node.region.clone(),
                signal_base_url: node.signal_base_url.clone(),
                relay_ws_base_url: node.relay_ws_base_url.clone(),
                stun_addrs: node.stun_addrs.clone(),
                udp_relay_addr: node.udp_relay_addr.clone(),
                priority: node.priority,
                protocol_version: node.protocol_version,
            };
            validate_relay_node_urls(&compat, allow_test_local)?;
            if let Some(ref v3_addr) = node.udp_relay_v3_addr
                && !v3_addr.trim().is_empty()
            {
                validate_stun_addr_spec(v3_addr.trim(), allow_test_local)?;
            }
        }
        let content_sha384 =
            compute_sdr_relay_map_v3_content_sha384(map.version, map.map_seq, &map.nodes);
        Ok(Self {
            version: map.version,
            map_seq: map.map_seq,
            generated_at: map.generated_at,
            expires_at: map.expires_at,
            nodes: map.nodes.clone(),
            content_sha384,
        })
    }

    /// Scoped anti-rollback and same-`map_seq` anti-equivocation check (`NR-P2-03`, `CL-P2-03`).
    pub fn check_anti_rollback(
        &self,
        current_hub_url: &str,
        blob_hub_url: Option<&str>,
        local_map_seq: i64,
        local_sha384: Option<&[u8]>,
    ) -> Result<(), EnvelopeError> {
        let cur_norm = current_hub_url.trim().trim_end_matches('/');
        let same_hub = blob_hub_url
            .map(|u| u.trim().trim_end_matches('/'))
            .is_some_and(|u| u.eq_ignore_ascii_case(cur_norm));
        if !same_hub || local_map_seq <= 0 {
            return Ok(());
        }
        if self.map_seq < local_map_seq {
            return Err(EnvelopeError::RollbackRejected);
        }
        if self.map_seq == local_map_seq
            && local_sha384 != Some(self.content_sha384.as_slice())
        {
            return Err(EnvelopeError::RollbackRejected);
        }
        Ok(())
    }

    #[must_use]
    pub fn find_node(&self, relay_id: &str) -> Option<&sdr_wire::SdrRelayMapNodeV3> {
        self.nodes.iter().find(|n| n.id == relay_id)
    }

    #[must_use]
    pub fn node_supports_cnur_v3(&self, relay_id: &str) -> bool {
        self.find_node(relay_id).is_some_and(|n| {
            n.udp_relay_v3_addr
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
                && n.udp_v3_obf_key_b64
                    .as_ref()
                    .is_some_and(|k| !k.is_empty())
        })
    }

    /// Synchronous caller/callee cross-verification of offered `udp_addr` and `K_obf` against the
    /// ClientKey-verified `SdrRelayMapV3` directory (`190 §6.4(1)` `RT190-06`).
    pub fn resolve_relay_udp_v3_target(
        &self,
        relay_id: &str,
        offered_udp_addr: &str,
        offered_obf_key_b64: &str,
        allow_test_local: bool,
    ) -> Result<(SocketAddr, [u8; 32]), EnvelopeError> {
        let (canonical_addr, obf_key) =
            self.verify_relay_udp_v3_spec(relay_id, offered_udp_addr, offered_obf_key_b64)?;
        let literal = canonical_addr.parse::<SocketAddr>().map_err(|_| {
            EnvelopeError::InvalidPayload(
                "udp_relay_v3_addr must be a literal SocketAddr for sync resolution".to_owned(),
            )
        })?;
        let norm = normalize_udp_sockaddr(literal);
        validate_resolved_udp_relay_sockaddr(norm, allow_test_local)?;
        Ok((norm, obf_key))
    }

    /// Async caller/callee cross-verification supporting both literal `ip:port` and DNS `host:port`
    /// while enforcing exact `node.udp_relay_v3_addr` match, constant-time `K_obf` equality, and
    /// post-DNS IP SSRF checks.
    pub async fn resolve_relay_udp_v3_target_async(
        &self,
        relay_id: &str,
        offered_udp_addr: &str,
        offered_obf_key_b64: &str,
        allow_test_local: bool,
    ) -> Result<(SocketAddr, [u8; 32]), EnvelopeError> {
        let (canonical_addr, obf_key) =
            self.verify_relay_udp_v3_spec(relay_id, offered_udp_addr, offered_obf_key_b64)?;
        if let Ok(literal) = canonical_addr.parse::<SocketAddr>() {
            let norm = normalize_udp_sockaddr(literal);
            validate_resolved_udp_relay_sockaddr(norm, allow_test_local)?;
            return Ok((norm, obf_key));
        }
        let resolved = tokio::net::lookup_host(canonical_addr)
            .await
            .map_err(|_| {
                EnvelopeError::InvalidPayload("failed to resolve udp_relay_v3_addr".to_owned())
            })?;
        let mut fallback_v6: Option<SocketAddr> = None;
        for candidate in resolved {
            let norm = normalize_udp_sockaddr(candidate);
            if validate_resolved_udp_relay_sockaddr(norm, allow_test_local).is_err() {
                continue;
            }
            if norm.is_ipv4() {
                return Ok((norm, obf_key));
            }
            if fallback_v6.is_none() {
                fallback_v6 = Some(norm);
            }
        }
        let addr = fallback_v6.ok_or_else(|| {
            EnvelopeError::InvalidPayload("no valid resolved udp_relay_v3_addr".to_owned())
        })?;
        Ok((addr, obf_key))
    }

    fn verify_relay_udp_v3_spec<'a>(
        &'a self,
        relay_id: &str,
        offered_udp_addr: &str,
        offered_obf_key_b64: &str,
    ) -> Result<(&'a str, [u8; 32]), EnvelopeError> {
        let node = self
            .find_node(relay_id)
            .ok_or_else(|| EnvelopeError::UnknownRelayNode(relay_id.to_owned()))?;
        let expected_addr = node
            .udp_relay_v3_addr
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EnvelopeError::InvalidPayload(
                    "verified SdrRelayMapV3 node lacks udp_relay_v3_addr".to_owned(),
                )
            })?;
        if offered_udp_addr.trim() != expected_addr {
            return Err(EnvelopeError::InvalidPayload(
                "offered CNUR v3 udp_addr does not match verified SdrRelayMapV3".to_owned(),
            ));
        }
        let expected_obf_b64 = node
            .udp_v3_obf_key_b64
            .as_ref()
            .map(|s| s.as_str().trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                EnvelopeError::InvalidPayload(
                    "verified SdrRelayMapV3 node lacks udp_v3_obf_key_b64".to_owned(),
                )
            })?;
        let expected_obf_vec = decode_strict_b64url(expected_obf_b64)?;
        let offered_obf_vec = decode_strict_b64url(offered_obf_key_b64.trim())?;
        let expected_obf: [u8; 32] = expected_obf_vec.try_into().map_err(|_| {
            EnvelopeError::InvalidPayload("directory udp_v3_obf_key_b64 must be 32 bytes".to_owned())
        })?;
        let offered_obf: [u8; 32] = offered_obf_vec.try_into().map_err(|_| {
            EnvelopeError::InvalidPayload("offered udp_v3_obf_key_b64 must be 32 bytes".to_owned())
        })?;
        if verify_slices_are_equal(&expected_obf, &offered_obf).is_err() {
            return Err(EnvelopeError::InvalidPayload(
                "offered CNUR v3 udp_v3_obf_key_b64 mismatch".to_owned(),
            ));
        }
        Ok((expected_addr, expected_obf))
    }
}

fn normalize_udp_sockaddr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V4(_) => addr,
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => addr,
        },
    }
}

fn validate_resolved_udp_relay_sockaddr(
    norm: SocketAddr,
    allow_test_local: bool,
) -> Result<(), EnvelopeError> {
    if norm.port() == 0
        || is_virtual_relay_ip(norm.ip())
        || norm.ip().is_unspecified()
        || norm.ip().is_multicast()
    {
        return Err(EnvelopeError::InvalidPayload(
            "disallowed CNUR v3 relay SocketAddr".to_owned(),
        ));
    }
    match norm.ip() {
        IpAddr::V4(v4) => {
            let oct0 = v4.octets()[0];
            if oct0 == 0 || oct0 >= 240 || v4.is_broadcast() || v4.is_link_local() {
                return Err(EnvelopeError::InvalidPayload(
                    "disallowed CNUR v3 relay IPv4".to_owned(),
                ));
            }
            if !allow_test_local
                && (v4.is_loopback() || v4.is_private() || is_cgnat_100_64_ipv4(v4))
            {
                return Err(EnvelopeError::InvalidPayload(
                    "non-public CNUR v3 relay IPv4 rejected in production".to_owned(),
                ));
            }
        }
        IpAddr::V6(v6) => {
            let segs = v6.segments();
            let seg0 = segs[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_ll = (seg0 & 0xffc0) == 0xfe80;
            let is_sl = (seg0 & 0xffc0) == 0xfec0;
            let is_nat64_wk = seg0 == 0x0064
                && segs[1] == 0xff9b
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0
                && segs[5] == 0;
            let is_nat64_loc = seg0 == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001;
            let is_6to4 = seg0 == 0x2002;
            if is_ll {
                return Err(EnvelopeError::InvalidPayload(
                    "link-local CNUR v3 relay IPv6 rejected".to_owned(),
                ));
            }
            if !allow_test_local
                && (v6.is_loopback()
                    || is_ula
                    || is_sl
                    || is_nat64_wk
                    || is_nat64_loc
                    || is_6to4)
            {
                return Err(EnvelopeError::InvalidPayload(
                    "non-public CNUR v3 relay IPv6 rejected in production".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn compute_sdr_relay_map_v3_content_sha384(
    version: u16,
    map_seq: i64,
    nodes: &[sdr_wire::SdrRelayMapNodeV3],
) -> [u8; SHA384_BYTES] {
    let mut sorted: Vec<&sdr_wire::SdrRelayMapNodeV3> = nodes.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));
    let mut buf = Vec::with_capacity(128 + sorted.len() * 288);
    buf.extend_from_slice(b"minisdr-relaymap-content-v3\0");
    buf.extend_from_slice(&version.to_le_bytes());
    buf.extend_from_slice(&map_seq.to_le_bytes());
    buf.extend_from_slice(&(sorted.len() as u64).to_le_bytes());
    for n in sorted {
        for field in [
            n.id.as_str(),
            n.region.as_str(),
            n.signal_base_url.as_str(),
            n.relay_ws_base_url.as_str(),
        ] {
            let bytes = field.as_bytes();
            buf.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            buf.extend_from_slice(bytes);
        }
        buf.extend_from_slice(&(n.stun_addrs.len() as u64).to_le_bytes());
        for sa in &n.stun_addrs {
            let bytes = sa.as_bytes();
            buf.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            buf.extend_from_slice(bytes);
        }
        for opt_field in [
            n.udp_relay_addr.as_str(),
            n.udp_relay_v3_addr.as_deref().unwrap_or(""),
            n.udp_v3_obf_key_b64
                .as_ref()
                .map_or("", sdr_wire::RedactedSecretB64::as_str),
        ] {
            let bytes = opt_field.as_bytes();
            buf.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
            buf.extend_from_slice(bytes);
        }
        buf.extend_from_slice(&n.priority.to_le_bytes());
        buf.extend_from_slice(&n.protocol_version.to_le_bytes());
    }
    sha384_bytes(&buf)
}

/// Re-verifies signature AND `expires_at` on a cached `SdrRelayMapV3` stored in `blob` (`CL-P2-03`).
/// Returns `None` if absent, tampered, or expired so callers safely fall back to v2 `RelayMap`.
#[must_use]
pub fn load_cached_sdr_relay_map_v3(
    blob: &DeviceCredentialsBlob,
    client_keys: &ClientKeySet,
    now_unix: i64,
    allow_test_local: bool,
) -> Option<VerifiedSdrRelayMapV3> {
    let raw = blob.sdr_relay_map_v3.as_ref()?;
    VerifiedSdrRelayMapV3::verify_and_check(raw, client_keys, now_unix, allow_test_local).ok()
}

/// Applies a verified `SdrRelayMapV3` to `blob` enforcing hub-scoped anti-rollback & anti-equivocation.
pub fn apply_verified_sdr_relay_map_v3(
    blob: &mut DeviceCredentialsBlob,
    current_hub_url: &str,
    raw_map: sdr_wire::SdrRelayMapV3,
    verified: &VerifiedSdrRelayMapV3,
) -> Result<bool, EnvelopeError> {
    verified.check_anti_rollback(
        current_hub_url,
        blob.sdr_relay_map_v3_hub_url.as_deref(),
        blob.sdr_relay_map_v3_seq,
        blob.sdr_relay_map_v3_sha384.as_deref(),
    )?;
    let cur_norm = current_hub_url.trim().trim_end_matches('/').to_owned();
    let changed = blob.sdr_relay_map_v3_seq != verified.map_seq
        || blob.sdr_relay_map_v3_hub_url.as_deref() != Some(cur_norm.as_str())
        || blob.sdr_relay_map_v3.is_none()
        || blob.sdr_relay_map_v3_sha384.as_deref() != Some(verified.content_sha384.as_slice());
    blob.sdr_relay_map_v3 = Some(raw_map);
    blob.sdr_relay_map_v3_seq = verified.map_seq;
    blob.sdr_relay_map_v3_sha384 = Some(verified.content_sha384.to_vec());
    blob.sdr_relay_map_v3_hub_url = Some(cur_norm);
    Ok(changed)
}

/// Parses and cryptographically verifies the embedded factory-signed `relay-map.json`.
pub fn embedded_relay_map() -> Result<(VerifiedRelayMap, SignedEnvelope), EnvelopeError> {
    let env: SignedEnvelope = serde_json::from_str(EMBEDDED_RELAY_MAP_JSON)
        .map_err(|e| EnvelopeError::InvalidEnvelope(format!("embedded relay-map json: {e}")))?;
    let keys = ClientKeySet::embedded();
    let verified = verify_relay_map(&env, &keys, false)?;
    Ok((verified, env))
}

fn validate_relay_map_wire(wire: &RelayMapWire, allow_dev: bool) -> Result<(), EnvelopeError> {
    if wire.v != ENVELOPE_VERSION {
        return Err(EnvelopeError::InvalidPayload(
            "relay_map version must be 2".to_owned(),
        ));
    }
    if wire.pv != CNIME_NET_PROTOCOL_VERSION {
        return Err(EnvelopeError::ProtocolVersionMismatch {
            local: CNIME_NET_PROTOCOL_VERSION,
            remote: wire.pv,
        });
    }
    if wire.map_seq < 1 {
        return Err(EnvelopeError::InvalidPayload(
            "relay_map map_seq must be >= 1".to_owned(),
        ));
    }
    if wire.nodes.is_empty() {
        return Err(EnvelopeError::InvalidPayload(
            "relay_map must contain at least one node".to_owned(),
        ));
    }
    let mut seen = HashSet::with_capacity(wire.nodes.len());
    for node in &wire.nodes {
        validate_kid(&node.id)?;
        if !seen.insert(node.id.as_str()) {
            return Err(EnvelopeError::InvalidPayload(format!(
                "duplicate relay node id {:?}",
                node.id
            )));
        }
        if node.region.trim().is_empty() {
            return Err(EnvelopeError::InvalidPayload(format!(
                "relay node {:?} has empty region",
                node.id
            )));
        }
        validate_relay_node_urls(node, allow_dev)?;
    }
    Ok(())
}

pub fn validate_relay_node_urls(node: &RelayMapNode, allow_dev: bool) -> Result<(), EnvelopeError> {
    if node.protocol_version != CNIME_NET_PROTOCOL_VERSION {
        return Err(EnvelopeError::ProtocolVersionMismatch {
            local: CNIME_NET_PROTOCOL_VERSION,
            remote: node.protocol_version,
        });
    }
    let (sig_scheme, sig_auth) =
        validate_single_relay_base_url(&node.signal_base_url, "https", "http", allow_dev)?;
    let (ws_scheme, ws_auth) =
        validate_single_relay_base_url(&node.relay_ws_base_url, "wss", "ws", allow_dev)?;
    if !sig_auth.eq_ignore_ascii_case(ws_auth) {
        return Err(EnvelopeError::InvalidPayload(format!(
            "signal_base_url host {sig_auth:?} != relay_ws_base_url host {ws_auth:?}"
        )));
    }
    if (sig_scheme == "https") != (ws_scheme == "wss") {
        return Err(EnvelopeError::InvalidPayload(
            "signal_base_url and relay_ws_base_url must both use TLS or both use dev loopback"
                .to_owned(),
        ));
    }
    for sa in &node.stun_addrs {
        validate_stun_addr_spec(sa, allow_dev)?;
    }
    if !node.udp_relay_addr.is_empty() {
        validate_stun_addr_spec(&node.udp_relay_addr, allow_dev)?;
    }
    Ok(())
}

fn validate_single_relay_base_url<'a>(
    raw: &'a str,
    prod_scheme: &str,
    dev_scheme: &str,
    allow_dev: bool,
) -> Result<(&'a str, &'a str), EnvelopeError> {
    if raw.is_empty()
        || raw.contains('\\')
        || raw.contains('?')
        || raw.contains('#')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(EnvelopeError::InvalidPayload(
            "relay URL contains disallowed characters".to_owned(),
        ));
    }
    let Some((scheme, authority)) = extract_authority(raw) else {
        return Err(EnvelopeError::InvalidPayload(
            "relay URL missing scheme or authority".to_owned(),
        ));
    };
    if !is_valid_authority(authority) {
        return Err(EnvelopeError::InvalidPayload(
            "relay URL has invalid authority".to_owned(),
        ));
    }
    let after_origin = &raw[scheme.len() + 3 + authority.len()..];
    if !after_origin.is_empty() {
        return Err(EnvelopeError::InvalidPayload(
            "relay base URL must not contain path, query, or fragment".to_owned(),
        ));
    }
    let host = extract_host_from_authority(authority);
    if scheme == prod_scheme {
        if !allow_dev {
            reject_non_public_literal_host(host)?;
        }
        Ok((scheme, authority))
    } else if scheme == dev_scheme {
        if !allow_dev {
            return Err(EnvelopeError::InvalidPayload(format!(
                "scheme {scheme:?} is forbidden outside dev mode"
            )));
        }
        let Some((h, port)) = authority.split_once(':') else {
            return Err(EnvelopeError::InvalidPayload(
                "dev loopback relay URL must include explicit port".to_owned(),
            ));
        };
        if h != "127.0.0.1" || !is_valid_port(port) {
            return Err(EnvelopeError::InvalidPayload(
                "dev relay URL must target 127.0.0.1:<port>".to_owned(),
            ));
        }
        Ok((scheme, authority))
    } else {
        Err(EnvelopeError::InvalidPayload(format!(
            "unsupported relay URL scheme {scheme:?}"
        )))
    }
}

fn extract_host_from_authority(authority: &str) -> &str {
    if let Some(rest) = authority.strip_prefix('[') {
        rest.split_once(']').map_or(authority, |(h, _)| h)
    } else {
        authority.split_once(':').map_or(authority, |(h, _)| h)
    }
}

fn validate_stun_addr_spec(sa: &str, allow_dev: bool) -> Result<(), EnvelopeError> {
    if sa.is_empty() || sa.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(EnvelopeError::InvalidPayload(
            "invalid stun_addr".to_owned(),
        ));
    }
    let (host, port_str) = if let Some(rest) = sa.strip_prefix('[') {
        let Some((h, after)) = rest.split_once("]:") else {
            return Err(EnvelopeError::InvalidPayload(
                "malformed IPv6 stun_addr".to_owned(),
            ));
        };
        (h, after)
    } else {
        let Some((h, p)) = sa.rsplit_once(':') else {
            return Err(EnvelopeError::InvalidPayload(
                "stun_addr must be host:port".to_owned(),
            ));
        };
        (h, p)
    };
    if host.is_empty() || !is_valid_port(port_str) {
        return Err(EnvelopeError::InvalidPayload(format!(
            "stun_addr {sa:?} has invalid host or port"
        )));
    }
    if !allow_dev {
        reject_non_public_literal_host(host)?;
    }
    Ok(())
}

fn reject_non_public_literal_host(host: &str) -> Result<(), EnvelopeError> {
    let lower = host.trim_end_matches('.').to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return Err(EnvelopeError::InvalidPayload(
            "loopback hostname forbidden in production".to_owned(),
        ));
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        let normalized = match ip {
            IpAddr::V4(v4) => IpAddr::V4(v4),
            IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        };
        let forbidden = match normalized {
            IpAddr::V4(v4) => {
                let oct = v4.octets();
                let is_cgnat = oct[0] == 100 && (oct[1] & 0xC0) == 64;
                v4.is_loopback()
                    || v4.is_private()
                    || v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_multicast()
                    || v4.is_broadcast()
                    || is_cgnat
                    || is_virtual_relay_ip(IpAddr::V4(v4))
            }
            IpAddr::V6(v6) => {
                let seg0 = v6.segments()[0];
                let is_ula = (seg0 & 0xfe00) == 0xfc00;
                let is_ll = (seg0 & 0xffc0) == 0xfe80;
                v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || is_ula
                    || is_ll
                    || is_virtual_relay_ip(IpAddr::V6(v6))
            }
        };
        if forbidden {
            return Err(EnvelopeError::InvalidPayload(format!(
                "non-public IP literal {host:?} forbidden in production"
            )));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// RevocationProof (`mnime-revoke-v2\0`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevocationProofWire {
    pub v: u32,
    pub pv: u16,
    pub kind: String,
    pub uid: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub did: String,
    #[serde(default)]
    pub min_epoch: i64,
    pub revoked_at: i64,
    pub expires_at: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RevocationProofKind {
    DeviceRevoke { device_id: [u8; 16] },
    UserRevoke { min_epoch: u64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedRevocationProof {
    pub uid: [u8; 16],
    pub kind: RevocationProofKind,
    pub revoked_at: i64,
    pub expires_at: i64,
}

pub fn verify_revocation_proof(
    env: &SignedEnvelope,
    keys: &ClientKeySet,
    expected_uid: Option<[u8; 16]>,
) -> Result<VerifiedRevocationProof, EnvelopeError> {
    let (wire, _raw, _sha): (RevocationProofWire, _, _) =
        verify_envelope(env, DOMAIN_REVOCATION_PROOF, keys, MAX_REVOCATION_PROOF_BYTES)?;
    if wire.v != ENVELOPE_VERSION {
        return Err(EnvelopeError::InvalidPayload(
            "revocation proof version must be 2".to_owned(),
        ));
    }
    if wire.pv != CNIME_NET_PROTOCOL_VERSION {
        return Err(EnvelopeError::ProtocolVersionMismatch {
            local: CNIME_NET_PROTOCOL_VERSION,
            remote: wire.pv,
        });
    }
    let uid = parse_canonical_uuid(&wire.uid)?;
    if let Some(exp) = expected_uid
        && exp != [0_u8; 16]
        && uid != exp
    {
        return Err(EnvelopeError::UidMismatch);
    }
    if wire.expires_at <= wire.revoked_at {
        return Err(EnvelopeError::InvalidPayload(
            "revocation proof expires_at must be after revoked_at".to_owned(),
        ));
    }
    let kind = match wire.kind.as_str() {
        "device_revoke" => {
            let device_id = parse_canonical_uuid(&wire.did)?;
            if wire.min_epoch != 0 {
                return Err(EnvelopeError::InvalidPayload(
                    "device_revoke must have min_epoch == 0".to_owned(),
                ));
            }
            RevocationProofKind::DeviceRevoke { device_id }
        }
        "user_revoke" => {
            if !wire.did.is_empty() {
                return Err(EnvelopeError::InvalidPayload(
                    "user_revoke must omit did".to_owned(),
                ));
            }
            if wire.min_epoch < 1 {
                return Err(EnvelopeError::InvalidPayload(
                    "user_revoke must have min_epoch >= 1".to_owned(),
                ));
            }
            RevocationProofKind::UserRevoke {
                min_epoch: u64::try_from(wire.min_epoch).unwrap_or(1),
            }
        }
        other => {
            return Err(EnvelopeError::InvalidPayload(format!(
                "unsupported revocation proof kind {other:?}"
            )));
        }
    };
    Ok(VerifiedRevocationProof {
        uid,
        kind,
        revoked_at: wire.revoked_at,
        expires_at: wire.expires_at,
    })
}

// ---------------------------------------------------------------------------
// Passport format & RFC3339 timestamp utilities
// ---------------------------------------------------------------------------

/// Validates basic client-side structural sanity of a Passport v2 (`v2.<kid>.<payload>.<sig>`)
/// and extracts its `exp` Unix timestamp (note: signature is verified by cloud nodes holding RelayKey).
pub fn inspect_passport_expiry_unix(token: &str) -> Result<i64, EnvelopeError> {
    if token.is_empty()
        || token.len() > MAX_PASSPORT_BYTES
        || token.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(EnvelopeError::InvalidEnvelope(
            "invalid passport length or characters".to_owned(),
        ));
    }
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 4 {
        return Err(EnvelopeError::InvalidEnvelope(
            "passport must have 4 dot-separated v2 parts".to_owned(),
        ));
    }
    if let Some(ver_str) = parts[0].strip_prefix('v')
        && !ver_str.is_empty()
        && !ver_str.starts_with('0')
        && ver_str.bytes().all(|b| b.is_ascii_digit())
        && let Ok(ver) = ver_str.parse::<u16>()
    {
        if ver != CNIME_NET_PROTOCOL_VERSION {
            return Err(EnvelopeError::ProtocolVersionMismatch {
                local: CNIME_NET_PROTOCOL_VERSION,
                remote: ver,
            });
        }
    } else {
        return Err(EnvelopeError::InvalidEnvelope(
            "passport must start with v2 prefix".to_owned(),
        ));
    }
    validate_kid(parts[1])?;
    if parts[3].len() != ED25519_SIG_B64_LEN {
        return Err(EnvelopeError::InvalidEnvelope(
            "invalid passport signature length".to_owned(),
        ));
    }
    let _ = decode_strict_b64url(parts[3])?;
    let raw = decode_strict_b64url(parts[2])?;
    #[derive(Deserialize)]
    struct PassportClaimsCheck {
        v: u32,
        pv: u16,
        kid: String,
        pk: String,
        ue: i64,
        exp: i64,
    }
    let parsed: PassportClaimsCheck = serde_json::from_slice(&raw)
        .map_err(|_| EnvelopeError::InvalidPayload("invalid passport payload json".to_owned()))?;
    if parsed.v != ENVELOPE_VERSION || parsed.pv != CNIME_NET_PROTOCOL_VERSION {
        return Err(EnvelopeError::ProtocolVersionMismatch {
            local: CNIME_NET_PROTOCOL_VERSION,
            remote: parsed.pv,
        });
    }
    if parsed.kid != parts[1]
        || parsed.pk.len() != SHA384_B64_LEN
        || decode_strict_b64url(&parsed.pk).map_or(true, |b| b.len() != SHA384_BYTES)
        || parsed.ue < 1
        || parsed.exp <= 0
    {
        return Err(EnvelopeError::InvalidPayload(
            "invalid passport payload claims".to_owned(),
        ));
    }
    Ok(parsed.exp)
}

/// Parses an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.frac](Z|+HH:MM|-HH:MM)`) to Unix seconds.
pub fn parse_rfc3339_unix_secs(raw: &str) -> Option<i64> {
    let s = raw.trim();
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let min: i64 = s[14..16].parse().ok()?;
    let sec: i64 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits = after_dot
            .bytes()
            .take_while(u8::is_ascii_digit)
            .count();
        if digits == 0 {
            return None;
        }
        rest = &after_dot[digits..];
    }
    let tz_offset_secs: i64 = if rest == "Z" || rest == "z" {
        0
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) && rest.as_bytes()[3] == b':' {
        let sign = if rest.starts_with('+') { 1_i64 } else { -1_i64 };
        let th: i64 = rest[1..3].parse().ok()?;
        let tm: i64 = rest[4..6].parse().ok()?;
        if th > 23 || tm > 59 {
            return None;
        }
        sign * (th * 3600 + tm * 60)
    } else {
        return None;
    };
    let days = days_from_civil(year, month, day)?;
    Some(days * 86_400 + hour * 3_600 + min * 60 + sec - tz_offset_secs)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> Option<i64> {
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => return None,
    };
    if day == 0 || day > max_day {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// Returns `true` if `v4` falls inside RFC 6598 Shared Address Space (`100.64.0.0/10`, used by
/// both Tailscale/CGNAT). Must ONLY be treated as Overlay when the owning OS interface is
/// explicitly confirmed to be a TUN/VPN tunnel (`TUN AND`), never for bare cellular interfaces.
#[must_use]
pub const fn is_cgnat_100_64_ipv4(v4: std::net::Ipv4Addr) -> bool {
    let oct = v4.octets();
    oct[0] == 100 && (oct[1] & 0xC0) == 64
}

/// Returns `true` if `v6` falls inside Tailscale's ULA overlay prefix (`fd7a:115c:a1e0::/48`).
#[must_use]
pub const fn is_tailscale_ipv6(v6: std::net::Ipv6Addr) -> bool {
    let s = v6.segments();
    s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
}

/// Returns `true` if `ip` is a candidate Overlay address (`100.64.0.0/10` or `fd7a:115c:a1e0::/48`).
#[must_use]
pub fn is_overlay_candidate_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_cgnat_100_64_ipv4(v4),
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or_else(|| is_tailscale_ipv6(v6), is_cgnat_100_64_ipv4),
    }
}

/// Returns `true` for container / hypervisor virtual bridge interface names that must be excluded
/// from Tier A physical LAN candidates (Docker, WSL, Hyper-V, VMware, VirtualBox, K8s CNI).
#[must_use]
pub fn is_virtual_bridge_interface_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with("docker")
        || lower.starts_with("br-")
        || lower.starts_with("veth")
        || lower.starts_with("virbr")
        || lower.starts_with("vmnet")
        || lower.starts_with("vboxnet")
        || lower.starts_with("vethernet (wsl")
        || lower.starts_with("vethernet (default switch")
        || lower.contains("hyper-v")
        || lower.starts_with("cni")
        || lower.starts_with("flannel")
        || lower.starts_with("kube-")
        || lower.starts_with("podman")
        || lower.starts_with("lo")
        || lower == "loopback"
}

/// Heuristic desktop TUN / VPN interface name detector (used alongside explicit OS flags such as
/// Android `NetworkCapabilities.TRANSPORT_VPN` to enforce strict `TUN AND` Overlay classification).
#[must_use]
pub fn is_tun_vpn_interface_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.starts_with("tailscale")
        || lower.contains("tailscale")
        || lower.starts_with("utun")
        || lower.starts_with("tun")
        || lower.starts_with("wg")
        || lower.contains("wireguard")
        || lower.starts_with("zt")
        || lower.contains("zerotier")
        || lower.contains("wintun")
        || lower.starts_with("tap")
        || lower.starts_with("ppp")
        || lower.contains("vpn")
}

/// Normalized network interface descriptor for multi-NIC / Overlay candidate ranking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalNicDescriptor {
    pub name: String,
    pub is_vpn_or_tun: bool,
    pub addrs: Vec<IpAddr>,
}

/// Tiered, deduplicated local addresses ready for presence / punch advertising.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilteredLocalIps {
    /// Tier A physical RFC1918 LAN IPv4 addresses.
    pub lan_v4: Vec<std::net::Ipv4Addr>,
    /// Tier B strictly TUN-verified Overlay addresses (`100.64.0.0/10` or `fd7a:115c:a1e0::/48`,
    /// plus RFC1918 private addresses assigned to TUN/WireGuard/ZeroTier interfaces).
    pub overlay_v4: Vec<std::net::Ipv4Addr>,
    pub overlay_v6: Vec<std::net::Ipv6Addr>,
    /// Global routable IPv6 addresses (non-ULA, non-link-local, non-loopback).
    pub global_v6: Vec<std::net::Ipv6Addr>,
}

/// Filters and ranks local NIC addresses into Tier A (physical WLAN/Ethernet) and Tier B (strict
/// `TUN AND` Overlay), excluding virtual bridges, loopback, APIPA, link-local, `198.18.0.0/15`,
/// and non-TUN `100.64.0.0/10` cellular CGNAT interfaces.
#[must_use]
pub fn filter_and_rank_local_interfaces(interfaces: &[LocalNicDescriptor]) -> FilteredLocalIps {
    let mut out = FilteredLocalIps::default();
    for iface in interfaces {
        if is_virtual_bridge_interface_name(&iface.name) {
            continue;
        }
        let is_tun = iface.is_vpn_or_tun;
        for &raw_ip in &iface.addrs {
            let ip = match raw_ip {
                IpAddr::V4(v4) => IpAddr::V4(v4),
                IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
            };
            if ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || is_virtual_relay_ip(ip)
            {
                continue;
            }
            match ip {
                IpAddr::V4(v4) => {
                    if v4.is_link_local() || v4.is_broadcast() {
                        continue;
                    }
                    if is_cgnat_100_64_ipv4(v4) {
                        // Strict `TUN AND`: NEVER promote bare cellular CGNAT `100.64.0.0/10`!
                        if is_tun && !out.overlay_v4.contains(&v4) {
                            out.overlay_v4.push(v4);
                        }
                    } else if v4.is_private() {
                        if is_tun {
                            if !out.overlay_v4.contains(&v4) {
                                out.overlay_v4.push(v4);
                            }
                        } else if !out.lan_v4.contains(&v4) {
                            out.lan_v4.push(v4);
                        }
                    }
                }
                IpAddr::V6(v6) => {
                    let seg0 = v6.segments()[0];
                    let is_ll = (seg0 & 0xffc0) == 0xfe80;
                    let is_ula = (seg0 & 0xfe00) == 0xfc00;
                    if is_ll {
                        continue;
                    }
                    if is_tailscale_ipv6(v6) {
                        if is_tun && !out.overlay_v6.contains(&v6) {
                            out.overlay_v6.push(v6);
                        }
                    } else if !is_ula && !is_tun && !out.global_v6.contains(&v6) {
                        out.global_v6.push(v6);
                    }
                }
            }
        }
    }
    out
}

/// Validates whether an IP address is a clean non-virtual socket address usable for LAN cache.
#[must_use]
pub fn is_valid_cached_lan_addr(addr: SocketAddr, allow_test_local: bool) -> bool {
    if addr.port() < 1024 {
        return false;
    }
    let ip = match addr.ip() {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
    };
    if is_virtual_relay_ip(ip) || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => {
            if allow_test_local && v4.is_loopback() {
                return true;
            }
            let oct = v4.octets();
            let is_cgnat = oct[0] == 100 && (oct[1] & 0xC0) == 64;
            (v4.is_private() || is_cgnat) && !v4.is_broadcast() && !v4.is_link_local()
        }
        IpAddr::V6(v6) => {
            if allow_test_local && v6.is_loopback() {
                return true;
            }
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_ll = (seg0 & 0xffc0) == 0xfe80;
            is_ula || is_ll
        }
    }
}

/// Returns `true` when `base_url` points to a local HTTP loopback test hub (`http://127.0.0.1:...`
/// or `http://localhost:...`), allowing dev loopback `RelayMap` URLs exclusively in test/dev setups.
#[must_use]
pub fn is_dev_loopback_hub_url(base_url: &str) -> bool {
    let trimmed = base_url.trim();
    trimmed.starts_with("http://127.0.0.1:")
        || trimmed.starts_with("http://[::1]:")
        || trimmed.starts_with("http://localhost:")
}

/// Outcome of applying a verified `PeerDirectory` or `RevocationProof` to local credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyPeerDirOutcome {
    /// Directory/proof applied cleanly; evicted pubkeys must be disconnected immediately and
    /// purged from QUIC session caches.
    Applied {
        evicted_pubkeys: Vec<[u8; MLDSA87_PUBKEY_BYTES]>,
        evicted_pubkey_sha384: Vec<Vec<u8>>,
    },
    /// The local device itself (or its account epoch) was revoked; all Hub credentials and
    /// `hub_only` peers have already been zeroized and cleared from `blob`.
    SelfRevoked {
        evicted_pubkeys: Vec<[u8; MLDSA87_PUBKEY_BYTES]>,
        evicted_pubkey_sha384: Vec<Vec<u8>>,
    },
}

fn collect_hub_only_evictions(
    blob: &DeviceCredentialsBlob,
) -> (Vec<[u8; MLDSA87_PUBKEY_BYTES]>, Vec<Vec<u8>>) {
    let mut pks = Vec::new();
    let mut shas = Vec::new();
    for p in &blob.trusted_peers {
        if p.hub_only {
            if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(p.mldsa87_pubkey.as_slice()) {
                pks.push(pk);
            }
            shas.push(p.pubkey_sha384.clone());
        }
    }
    (pks, shas)
}

/// Applies a ClientKey-verified `VerifiedPeerDirectory` to `blob`, enforcing `uid` binding,
/// `dir_seq` anti-rollback, self-revocation detection, and strict QR (`!hub_only`) peer protection.
pub fn apply_verified_peer_directory(
    blob: &mut DeviceCredentialsBlob,
    dir: &VerifiedPeerDirectory,
    is_initial_link: bool,
) -> Result<ApplyPeerDirOutcome, EnvelopeError> {
    if is_initial_link {
        if !dir.devices.iter().any(|d| d.device_id == blob.device_id) {
            return Err(EnvelopeError::InvalidPayload(
                "initial peer_directory missing self device_id".to_owned(),
            ));
        }
    } else {
        if let Some(local_uid) = blob.user_id
            && local_uid != [0_u8; 16]
            && dir.uid != local_uid
        {
            return Err(EnvelopeError::UidMismatch);
        }
        dir.check_anti_rollback(blob.dir_seq, blob.peer_directory_sha384.as_deref())?;
        if dir.is_self_revoked(&blob.device_id, blob.user_epoch) {
            let (evicted_pubkeys, evicted_pubkey_sha384) = collect_hub_only_evictions(blob);
            blob.clear_hub_account_state();
            return Ok(ApplyPeerDirOutcome::SelfRevoked {
                evicted_pubkeys,
                evicted_pubkey_sha384,
            });
        }
    }

    blob.user_id = Some(dir.uid);
    blob.user_epoch = dir.user_epoch;
    blob.dir_seq = dir.dir_seq;
    blob.peer_directory_sha384 = Some(dir.content_sha384.to_vec());
    blob.lan_discovery_key = Some(dir.lan_discovery_key);

    let self_device_id = blob.device_id;
    let initial_qr_identities: Vec<([u8; 16], Vec<u8>)> = blob
        .trusted_peers
        .iter()
        .filter(|t| !t.hub_only)
        .map(|t| (t.device_id, t.pubkey_sha384.clone()))
        .collect();
    let dir_by_id: HashMap<[u8; 16], &VerifiedPeerDirectoryDevice> = dir
        .devices
        .iter()
        .filter(|d| {
            d.device_id != self_device_id && d.protocol_version == CNIME_NET_PROTOCOL_VERSION
        })
        .map(|d| (d.device_id, d))
        .collect();
    let active_dir_pubkeys: std::collections::HashSet<Vec<u8>> = dir
        .devices
        .iter()
        .filter(|d| {
            d.device_id != self_device_id
                && d.protocol_version == CNIME_NET_PROTOCOL_VERSION
                && !blob.is_peer_revoked(&d.device_id, &d.trusted_peer.pubkey_sha384)
                && !initial_qr_identities.iter().any(|(orig_id, orig_sha)| {
                    *orig_id == d.device_id && orig_sha != &d.trusted_peer.pubkey_sha384
                })
        })
        .map(|d| d.trusted_peer.pubkey_sha384.clone())
        .collect();

    let mut evicted_pubkeys = Vec::new();
    let mut evicted_pubkey_sha384 = Vec::new();
    let mut evicted_ids = Vec::new();
    let mut evicted_ed25519_tombstones: Vec<([u8; sdr_crypto::ED25519_PUBKEY_BYTES], Vec<u8>)> =
        Vec::new();
    let mut preserved_relink_state: HashMap<
        Vec<u8>,
        (Option<[u8; sdr_crypto::ED25519_PUBKEY_BYTES]>, Vec<String>, bool),
    > = HashMap::new();
    let revoked_peer_ids = &blob.revoked_peer_ids;
    let revoked_pubkey_sha384 = &blob.revoked_pubkey_sha384;
    blob.trusted_peers.retain(|existing| {
        if !existing.hub_only {
            return true;
        }
        let is_revoked = revoked_peer_ids.contains(&existing.device_id)
            || revoked_pubkey_sha384
                .iter()
                .any(|h| h.as_slice() == existing.pubkey_sha384.as_slice());
        let still_active = dir_by_id
            .get(&existing.device_id)
            .is_some_and(|d| d.trusted_peer.pubkey_sha384 == existing.pubkey_sha384)
            && !is_revoked;
        if !still_active {
            let same_pubkey_relinked =
                !is_revoked && active_dir_pubkeys.contains(&existing.pubkey_sha384);
            if same_pubkey_relinked {
                let entry = preserved_relink_state
                    .entry(existing.pubkey_sha384.clone())
                    .or_insert_with(|| (None, Vec::new(), false));
                if entry.0.is_none() {
                    entry.0 = existing.ed25519_pubkey;
                }
                if entry.1.is_empty() && !existing.peer_caps.is_empty() {
                    entry.1 = existing.peer_caps.clone();
                }
                entry.2 |= existing.force_cnsa2_strict;
            } else {
                if let Ok(pk) =
                    <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(existing.mldsa87_pubkey.as_slice())
                {
                    evicted_pubkeys.push(pk);
                }
                evicted_pubkey_sha384.push(existing.pubkey_sha384.clone());
                if let Some(ed_pk) = existing.ed25519_pubkey {
                    evicted_ed25519_tombstones.push((ed_pk, existing.pubkey_sha384.clone()));
                }
            }
            evicted_ids.push(existing.device_id);
        }
        still_active
    });
    for (ed_pk, owner_sha) in evicted_ed25519_tombstones {
        blob.record_revoked_ed25519_tombstone(ed_pk, &owner_sha);
    }
    if !evicted_ids.is_empty() {
        blob.cached_lan_addrs
            .retain(|c| !evicted_ids.contains(&c.device_id));
    }

    // Reset cloud-directory membership on `!hub_only` peers before applying `dir.devices`,
    // so only peers present and accepted in this verified directory are marked `in_cloud_directory`.
    for peer in &mut blob.trusted_peers {
        if !peer.hub_only {
            peer.in_cloud_directory = false;
        }
    }

    let mut seen_dir_pubkeys: std::collections::HashSet<Vec<u8>> = std::collections::HashSet::new();
    for d in dir.devices.iter().filter(|d| {
        d.device_id != self_device_id && d.protocol_version == CNIME_NET_PROTOCOL_VERSION
    }) {
        if blob.is_peer_revoked(&d.device_id, &d.trusted_peer.pubkey_sha384) {
            continue;
        }
        // Security redline: strictly reject any Hub entry colliding with a locally QR-paired
        // (`!hub_only`) peer (current or pre-promotion) that has the SAME `device_id` but a
        // DIFFERENT ML-DSA-87 public key.
        let id_pubkey_conflict = blob.trusted_peers.iter().any(|t| {
            !t.hub_only
                && t.device_id == d.device_id
                && (t.pubkey_sha384 != d.trusted_peer.pubkey_sha384
                    || t.mldsa87_pubkey != d.trusted_peer.mldsa87_pubkey)
        }) || initial_qr_identities.iter().any(|(orig_id, orig_sha)| {
            *orig_id == d.device_id && orig_sha != &d.trusted_peer.pubkey_sha384
        });
        if id_pubkey_conflict {
            continue;
        }
        if !seen_dir_pubkeys.insert(d.trusted_peer.pubkey_sha384.clone()) {
            continue;
        }
        // Smooth cloud promotion: if a local unrevoked `!hub_only` peer matches the authoritative
        // cloud entry's ML-DSA-87 public key (`pubkey_sha384` + raw key bytes), upgrade its
        // `device_id` from local random UUID to the cloud `device_id` in place while preserving
        // `!hub_only` LAN trust, `mdns_secret`, bound `ed25519_pubkey`, `peer_caps`, and
        // migrating `cached_lan_addrs`.
        if let Some(local_idx) = blob.trusted_peers.iter().position(|t| {
            !t.hub_only
                && t.pubkey_sha384 == d.trusted_peer.pubkey_sha384
                && t.mldsa87_pubkey == d.trusted_peer.mldsa87_pubkey
        }) {
            let old_id = blob.trusted_peers[local_idx].device_id;
            if blob.is_peer_revoked(&old_id, &blob.trusted_peers[local_idx].pubkey_sha384) {
                continue;
            }
            let mut merged_ed = blob.trusted_peers[local_idx].ed25519_pubkey;
            let mut merged_caps = blob.trusted_peers[local_idx].peer_caps.clone();
            let mut merged_strict = blob.trusted_peers[local_idx].force_cnsa2_strict;
            for (idx, p) in blob.trusted_peers.iter().enumerate() {
                if idx != local_idx
                    && p.hub_only
                    && p.pubkey_sha384 == d.trusted_peer.pubkey_sha384
                {
                    if merged_ed.is_none() {
                        merged_ed = p.ed25519_pubkey;
                    }
                    if merged_caps.is_empty() {
                        merged_caps = p.peer_caps.clone();
                    }
                    merged_strict |= p.force_cnsa2_strict;
                }
            }
            if let Some((prev_ed, prev_caps, prev_strict)) =
                preserved_relink_state.get(&d.trusted_peer.pubkey_sha384)
            {
                if merged_ed.is_none() {
                    merged_ed = *prev_ed;
                }
                if merged_caps.is_empty() && !prev_caps.is_empty() {
                    merged_caps = prev_caps.clone();
                }
                merged_strict |= *prev_strict;
            }
            {
                let local_qr = &mut blob.trusted_peers[local_idx];
                local_qr.device_id = d.device_id;
                local_qr.device_name = d.device_name.clone();
                local_qr.platform = d.platform;
                local_qr.can_serve_compute = d.can_serve_compute;
                local_qr.in_cloud_directory = true;
                local_qr.protocol_version = d.protocol_version;
                local_qr.ed25519_pubkey = merged_ed;
                local_qr.peer_caps = merged_caps;
                local_qr.force_cnsa2_strict = merged_strict;
            }
            blob.trusted_peers.retain(|p| {
                !p.hub_only
                    || (p.device_id != d.device_id
                        && p.pubkey_sha384 != d.trusted_peer.pubkey_sha384)
            });
            if old_id != d.device_id {
                migrate_cached_lan_addrs(&mut blob.cached_lan_addrs, old_id, d.device_id);
            }
            continue;
        }
        let mut rotated_old_tombstone: Option<([u8; sdr_crypto::ED25519_PUBKEY_BYTES], Vec<u8>)> =
            None;
        if let Some(existing) = blob.trusted_peers.iter_mut().find(|p| {
            p.hub_only
                && (p.device_id == d.device_id || p.pubkey_sha384 == d.trusted_peer.pubkey_sha384)
        }) {
            let same_identity = existing.device_id == d.device_id
                && existing.pubkey_sha384 == d.trusted_peer.pubkey_sha384;
            let preserved_ed = if same_identity {
                existing.ed25519_pubkey
            } else {
                None
            };
            let preserved_caps = if same_identity {
                existing.peer_caps.clone()
            } else {
                Vec::new()
            };
            let preserved_strict = if same_identity {
                existing.force_cnsa2_strict
            } else {
                false
            };
            if existing.mldsa87_pubkey != d.trusted_peer.mldsa87_pubkey {
                if let Ok(old_pk) =
                    <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(existing.mldsa87_pubkey.as_slice())
                {
                    evicted_pubkeys.push(old_pk);
                    evicted_pubkey_sha384.push(existing.pubkey_sha384.clone());
                }
                if let Some(old_ed) = existing.ed25519_pubkey {
                    rotated_old_tombstone = Some((old_ed, existing.pubkey_sha384.clone()));
                }
            }
            let mut updated = d.trusted_peer.clone();
            updated.ed25519_pubkey = preserved_ed;
            updated.peer_caps = preserved_caps;
            updated.force_cnsa2_strict = preserved_strict;
            *existing = updated;
        } else {
            let mut inserted = d.trusted_peer.clone();
            if let Some((prev_ed, prev_caps, prev_strict)) =
                preserved_relink_state.get(&d.trusted_peer.pubkey_sha384)
            {
                if inserted.ed25519_pubkey.is_none() {
                    inserted.ed25519_pubkey = *prev_ed;
                }
                if inserted.peer_caps.is_empty() && !prev_caps.is_empty() {
                    inserted.peer_caps = prev_caps.clone();
                }
                inserted.force_cnsa2_strict |= *prev_strict;
            }
            blob.trusted_peers.push(inserted);
        }
        if let Some((old_ed, old_sha)) = rotated_old_tombstone {
            blob.record_revoked_ed25519_tombstone(old_ed, &old_sha);
        }
    }

    evicted_pubkeys.retain(|ev| {
        !blob
            .trusted_peers
            .iter()
            .any(|t| t.mldsa87_pubkey.as_slice() == ev.as_slice())
    });
    evicted_pubkey_sha384.retain(|ev| {
        !blob
            .trusted_peers
            .iter()
            .any(|t| t.pubkey_sha384.as_slice() == ev.as_slice())
    });

    Ok(ApplyPeerDirOutcome::Applied {
        evicted_pubkeys,
        evicted_pubkey_sha384,
    })
}

/// Applies a ClientKey-verified `VerifiedRelayMap` to `blob` with monotonic `map_seq` anti-rollback.
/// Returns `Ok(true)` if the stored envelope was updated, `Ok(false)` if unchanged.
pub fn apply_verified_relay_map(
    blob: &mut DeviceCredentialsBlob,
    verified: &VerifiedRelayMap,
    env: SignedEnvelope,
) -> Result<bool, EnvelopeError> {
    verified.check_anti_rollback(blob.relay_map_seq, blob.relay_map_sha384.as_deref())?;
    if verified.map_seq > blob.relay_map_seq || blob.relay_map_envelope.is_none() {
        blob.relay_map_envelope = Some(env);
        blob.relay_map_seq = verified.map_seq;
        blob.relay_map_sha384 = Some(verified.content_sha384.to_vec());
        return Ok(true);
    }
    // Upgrade legacy raw_sha384 -> content_sha384 when same seq passes check_anti_rollback.
    if blob.relay_map_sha384.as_deref() != Some(verified.content_sha384.as_slice()) {
        blob.relay_map_sha384 = Some(verified.content_sha384.to_vec());
    }
    Ok(false)
}

/// Applies a ClientKey-verified `VerifiedRevocationProof` to `blob`, revoking either the local
/// account session (`SelfRevoked`) or a specific peer's P2P trust (`Applied` + evicted pubkeys).
/// Strictly requires `blob.user_id` to be present (non-nil) and equal to `proof.uid` to prevent
/// cross-account revocation or post-unlink mutation.
pub fn apply_verified_revocation_proof(
    blob: &mut DeviceCredentialsBlob,
    proof: &VerifiedRevocationProof,
) -> Result<ApplyPeerDirOutcome, EnvelopeError> {
    let Some(local_uid) = blob.user_id.filter(|u| *u != [0_u8; 16]) else {
        return Err(EnvelopeError::UidMismatch);
    };
    if proof.uid != local_uid {
        return Err(EnvelopeError::UidMismatch);
    }
    match proof.kind {
        RevocationProofKind::UserRevoke { min_epoch } => {
            if blob.user_epoch == 0 || min_epoch > blob.user_epoch {
                let (evicted_pubkeys, evicted_pubkey_sha384) = collect_hub_only_evictions(blob);
                blob.clear_hub_account_state();
                Ok(ApplyPeerDirOutcome::SelfRevoked {
                    evicted_pubkeys,
                    evicted_pubkey_sha384,
                })
            } else {
                Ok(ApplyPeerDirOutcome::Applied {
                    evicted_pubkeys: Vec::new(),
                    evicted_pubkey_sha384: Vec::new(),
                })
            }
        }
        RevocationProofKind::DeviceRevoke { device_id } => {
            if device_id == blob.device_id {
                let (evicted_pubkeys, evicted_pubkey_sha384) = collect_hub_only_evictions(blob);
                blob.clear_hub_account_state();
                return Ok(ApplyPeerDirOutcome::SelfRevoked {
                    evicted_pubkeys,
                    evicted_pubkey_sha384,
                });
            }
            let mut evicted_pubkeys = Vec::new();
            let mut evicted_pubkey_sha384 = Vec::new();
            let mut evicted_tombstones: Vec<([u8; sdr_crypto::ED25519_PUBKEY_BYTES], Vec<u8>)> =
                Vec::new();
            for p in &blob.trusted_peers {
                if p.device_id == device_id {
                    if let Ok(pk) =
                        <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(p.mldsa87_pubkey.as_slice())
                    {
                        evicted_pubkeys.push(pk);
                    }
                    evicted_pubkey_sha384.push(p.pubkey_sha384.clone());
                    if let Some(ed_pk) = p.ed25519_pubkey {
                        evicted_tombstones.push((ed_pk, p.pubkey_sha384.clone()));
                    }
                }
            }
            for (ed_pk, owner_sha) in evicted_tombstones {
                blob.record_revoked_ed25519_tombstone(ed_pk, &owner_sha);
            }
            if evicted_pubkey_sha384.is_empty() {
                blob.record_revoked_peer(device_id, &[]);
            } else {
                for sha in &evicted_pubkey_sha384 {
                    blob.record_revoked_peer(device_id, sha);
                }
            }
            blob.trusted_peers.retain(|p| p.device_id != device_id);
            blob.cached_lan_addrs.retain(|c| c.device_id != device_id);
            Ok(ApplyPeerDirOutcome::Applied {
                evicted_pubkeys,
                evicted_pubkey_sha384,
            })
        }
    }
}

/// Loads and verifies the active `VerifiedRelayMap` from `blob.relay_map_envelope`, falling back
/// to the embedded factory-signed `relay-map.json` when absent or unverifiable.
pub fn load_active_relay_map(
    blob: &DeviceCredentialsBlob,
    keys: &ClientKeySet,
    allow_dev: bool,
) -> Result<VerifiedRelayMap, EnvelopeError> {
    if let Some(env) = &blob.relay_map_envelope
        && let Ok(verified) = verify_relay_map(env, keys, allow_dev)
    {
        return Ok(verified);
    }
    let env: SignedEnvelope = serde_json::from_str(EMBEDDED_RELAY_MAP_JSON)
        .map_err(|e| EnvelopeError::InvalidEnvelope(format!("embedded relay-map json: {e}")))?;
    verify_relay_map(&env, keys, allow_dev)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::MlDsa87Identity;

    #[test]
    fn embedded_client_pubkey_verifies_factory_relay_map_json() {
        let (rm, env) = embedded_relay_map().expect("embedded relay-map.json must verify as v2");
        assert_eq!(env.v, 2);
        assert!(rm.map_seq >= 1);
        assert_eq!(rm.nodes.len(), 1);
        assert_eq!(rm.nodes[0].id, "jp-osaka-1");
        assert_eq!(rm.nodes[0].protocol_version, CNIME_NET_PROTOCOL_VERSION);
        assert_eq!(rm.nodes[0].signal_base_url, "https://relay-jp1.socie.link");
        assert_eq!(rm.nodes[0].relay_ws_base_url, "wss://relay-jp1.socie.link");
        assert_eq!(
            rm.nodes[0].stun_addrs,
            vec![
                "relay-jp1.socie.link:3478".to_owned(),
                "v4.p.socie.link:3478".to_owned()
            ]
        );
    }

    #[test]
    fn rejects_small_order_and_non_canonical_ed25519_pubkeys() {
        for bad in &ED25519_SMALL_ORDER_Y {
            assert!(validate_ed25519_pubkey(bad).is_err());
            let mut flipped_sign = *bad;
            flipped_sign[31] |= 0x80;
            assert!(validate_ed25519_pubkey(&flipped_sign).is_err());
        }
        assert!(validate_ed25519_pubkey(&ED25519_P_LE).is_err());
        let mut over_p = ED25519_P_LE;
        over_p[0] = 0xee;
        assert!(validate_ed25519_pubkey(&over_p).is_err());
        assert!(ClientPublicKey::parse(&format!("k1:{}", encode_b64url(&[0_u8; 32]))).is_err());
    }

    #[test]
    fn signed_envelopes_reject_tampering_domain_swap_cross_uid_shadow_payload_and_rollback() {
        let sk1 = ClientSigningKey::generate("ck-1").unwrap();
        let sk2 = ClientSigningKey::generate("ck-2").unwrap();
        let ks = ClientKeySet::new(vec![sk1.public_key(), sk2.public_key()]).unwrap();

        let id_pc = MlDsa87Identity::generate().unwrap();
        let uid_a = [0x11_u8; 16];
        let uid_b = [0x22_u8; 16];
        let did_pc = [0x33_u8; 16];
        let lan_key = [0x77_u8; 32];

        let dir_wire = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid_a),
            user_epoch: 1,
            dir_seq: 5,
            lan_discovery_key_b64: encode_b64url(&lan_key),
            issued_at: 1_798_400_000,
            devices: vec![PeerDirectoryDeviceWire {
                device_id: format_uuid(&did_pc),
                device_name: "Office-PC".to_owned(),
                platform: "windows".to_owned(),
                can_serve_compute: true,
                mldsa87_pubkey_b64: BASE64_STD.encode(id_pc.public_key_bytes()),
                pubkey_sha384_hex: encode_hex(&id_pc.fingerprint_sha384()),
                passport_gen: 1,
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
            }],
        };

        // Dual-signed with rotation keys verifies cleanly.
        let env = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir_wire, &[&sk1, &sk2]).unwrap();
        let verified = verify_peer_directory(&env, &ks, Some(uid_a)).unwrap();
        assert_eq!(verified.uid, uid_a);
        assert_eq!(verified.dir_seq, 5);
        assert_eq!(verified.lan_discovery_key, lan_key);
        assert!(!verified.is_self_revoked(&did_pc, 1));
        assert!(verified.is_self_revoked(&[0x99_u8; 16], 1));

        // Cross-UID rejected!
        assert_eq!(
            verify_peer_directory(&env, &ks, Some(uid_b)),
            Err(EnvelopeError::UidMismatch)
        );

        // Tampered payload rejected!
        let mut tampered = env.clone();
        let mut bytes = decode_strict_b64url(&tampered.payload_b64).unwrap();
        bytes[10] ^= 0x01;
        tampered.payload_b64 = encode_b64url(&bytes);
        assert_eq!(
            verify_peer_directory(&tampered, &ks, Some(uid_a)),
            Err(EnvelopeError::BadSignature)
        );

        // Domain swap rejected (signed under RelayMap domain cannot verify as PeerDirectory)!
        let wrong_domain = sign_envelope(DOMAIN_RELAY_MAP, &dir_wire, &[&sk1]).unwrap();
        assert_eq!(
            verify_peer_directory(&wrong_domain, &ks, Some(uid_a)),
            Err(EnvelopeError::BadSignature)
        );

        // Shadow outer `payload` field rejected by deny_unknown_fields!
        let shadow_json = format!(
            r#"{{"v":2,"payload":{{"uid":"{}"}},"payload_b64":"{}","sigs":{}}}"#,
            format_uuid(&uid_b),
            env.payload_b64,
            serde_json::to_string(&env.sigs).unwrap()
        );
        assert!(serde_json::from_str::<SignedEnvelope>(&shadow_json).is_err());

        // Anti-rollback: equal seq with same hash ok, different hash or lower seq rejected!
        assert!(verified.check_anti_rollback(5, Some(&verified.raw_sha384)).is_ok());
        assert_eq!(
            verified.check_anti_rollback(5, Some(&[0xFF_u8; 48])),
            Err(EnvelopeError::RollbackRejected)
        );
        assert_eq!(
            verified.check_anti_rollback(6, Some(&verified.raw_sha384)),
            Err(EnvelopeError::RollbackRejected)
        );

        // RevocationProof verification + cross-UID rejection.
        let rev = RevocationProofWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            kind: "device_revoke".to_owned(),
            uid: format_uuid(&uid_a),
            did: format_uuid(&did_pc),
            min_epoch: 0,
            revoked_at: 1_798_400_100,
            expires_at: 1_801_510_500,
        };
        let rev_env = sign_envelope(DOMAIN_REVOCATION_PROOF, &rev, &[&sk1]).unwrap();
        let vrev = verify_revocation_proof(&rev_env, &ks, Some(uid_a)).unwrap();
        assert_eq!(vrev.kind, RevocationProofKind::DeviceRevoke { device_id: did_pc });
        assert_eq!(
            verify_revocation_proof(&rev_env, &ks, Some(uid_b)),
            Err(EnvelopeError::UidMismatch)
        );
    }

    #[test]
    fn nat_type_decision_matrix_matches_track_a2_policy() {
        assert!(NatType::Symmetric.should_skip_ipv4_punch(NatType::Symmetric));
        assert!(NatType::Blocked.should_skip_ipv4_punch(NatType::Cone));
        assert!(NatType::Cone.should_skip_ipv4_punch(NatType::Blocked));
        assert!(!NatType::Symmetric.should_skip_ipv4_punch(NatType::Cone));
        assert!(!NatType::Cone.should_skip_ipv4_punch(NatType::Symmetric));
        assert!(NatType::Symmetric.is_one_sided_symmetric(NatType::Cone));
        assert!(NatType::Cone.is_one_sided_symmetric(NatType::Symmetric));
        assert!(!NatType::Symmetric.is_one_sided_symmetric(NatType::Symmetric));
        assert!(!NatType::Cone.is_one_sided_symmetric(NatType::Cone));
    }

    #[test]
    fn rfc3339_timestamp_parser_matches_known_epochs() {
        assert_eq!(parse_rfc3339_unix_secs("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_unix_secs("2026-12-28T04:00:00Z"), Some(1_798_430_400));
        assert_eq!(
            parse_rfc3339_unix_secs("2026-12-28T13:00:00+09:00"),
            Some(1_798_430_400)
        );
        assert_eq!(parse_rfc3339_unix_secs("not-a-timestamp"), None);
    }

    #[test]
    fn anti_rollback_allows_refreshed_timestamps_at_same_seq_but_rejects_equivocation_and_nil_uid_revoke() {
        let sk = ClientSigningKey::generate("ck-ts").unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let id_pc = MlDsa87Identity::generate().unwrap();
        let uid_a = [0x41_u8; 16];
        let did_pc = [0x42_u8; 16];
        let lan_key = [0x43_u8; 32];

        let mut dir1 = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid_a),
            user_epoch: 1,
            dir_seq: 3,
            lan_discovery_key_b64: encode_b64url(&lan_key),
            issued_at: 1_798_419_674,
            devices: vec![PeerDirectoryDeviceWire {
                device_id: format_uuid(&did_pc),
                device_name: "Office-PC".to_owned(),
                platform: "windows".to_owned(),
                can_serve_compute: true,
                mldsa87_pubkey_b64: BASE64_STD.encode(id_pc.public_key_bytes()),
                pubkey_sha384_hex: encode_hex(&id_pc.fingerprint_sha384()),
                passport_gen: 1,
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
            }],
        };
        let env1 = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir1, &[&sk]).unwrap();
        let v1 = verify_peer_directory(&env1, &ks, Some(uid_a)).unwrap();

        let mut blob = DeviceCredentialsBlob::new_unlinked(did_pc, &id_pc);
        apply_verified_peer_directory(&mut blob, &v1, true).unwrap();
        assert_eq!(blob.dir_seq, 3);

        // 24h later: same dir_seq=3, identical devices & lan_discovery_key, newer issued_at -> MUST succeed!
        dir1.issued_at += 86_400;
        let env_24h = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir1, &[&sk]).unwrap();
        let v_24h = verify_peer_directory(&env_24h, &ks, Some(uid_a)).unwrap();
        assert_ne!(v1.raw_sha384, v_24h.raw_sha384);
        assert_eq!(v1.content_sha384, v_24h.content_sha384);
        apply_verified_peer_directory(&mut blob, &v_24h, false)
            .expect("same dir_seq with refreshed issued_at must pass anti-rollback");

        // Same dir_seq=3 with altered lan_discovery_key (equivocation) -> MUST fail!
        let mut equiv = dir1.clone();
        equiv.lan_discovery_key_b64 = encode_b64url(&[0x99_u8; 32]);
        let env_equiv = sign_envelope(DOMAIN_PEER_DIRECTORY, &equiv, &[&sk]).unwrap();
        let v_equiv = verify_peer_directory(&env_equiv, &ks, Some(uid_a)).unwrap();
        assert_eq!(
            apply_verified_peer_directory(&mut blob, &v_equiv, false),
            Err(EnvelopeError::RollbackRejected)
        );

        // RelayMap: same map_seq=1 across static CDN vs imehub with different generated_at -> MUST succeed!
        let make_rm = |gen_at: i64, prio: i32, udp_addr: &str| RelayMapWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            map_seq: 1,
            generated_at: gen_at,
            nodes: vec![RelayMapNode {
                id: "jp-osaka-1".to_owned(),
                region: "ap-osaka".to_owned(),
                signal_base_url: "https://relay-jp1.socie.link".to_owned(),
                relay_ws_base_url: "wss://relay-jp1.socie.link".to_owned(),
                stun_addrs: vec![
                    "relay-jp1.socie.link:3478".to_owned(),
                    "v4.p.socie.link:3478".to_owned(),
                ],
                udp_relay_addr: udp_addr.to_owned(),
                priority: prio,
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
            }],
        };
        let rm_cdn_env =
            sign_envelope(DOMAIN_RELAY_MAP, &make_rm(1_798_419_674, 100, "relay-jp1.socie.link:3478"), &[&sk]).unwrap();
        let rm_cdn = verify_relay_map(&rm_cdn_env, &ks, false).unwrap();
        assert_eq!(apply_verified_relay_map(&mut blob, &rm_cdn, rm_cdn_env), Ok(true));

        let rm_hub_env =
            sign_envelope(DOMAIN_RELAY_MAP, &make_rm(1_798_436_136, 100, "relay-jp1.socie.link:3478"), &[&sk]).unwrap();
        let rm_hub = verify_relay_map(&rm_hub_env, &ks, false).unwrap();
        assert_ne!(rm_cdn.raw_sha384, rm_hub.raw_sha384);
        assert_eq!(rm_cdn.content_sha384, rm_hub.content_sha384);
        assert_eq!(apply_verified_relay_map(&mut blob, &rm_hub, rm_hub_env), Ok(false));

        // Same map_seq=1 with altered priority OR altered udp_relay_addr (equivocation) -> MUST fail!
        let rm_equiv_env =
            sign_envelope(DOMAIN_RELAY_MAP, &make_rm(1_798_436_200, 99, "relay-jp1.socie.link:3478"), &[&sk]).unwrap();
        let rm_equiv = verify_relay_map(&rm_equiv_env, &ks, false).unwrap();
        assert_eq!(
            apply_verified_relay_map(&mut blob, &rm_equiv, rm_equiv_env),
            Err(EnvelopeError::RollbackRejected)
        );
        let rm_udp_tamper_env =
            sign_envelope(DOMAIN_RELAY_MAP, &make_rm(1_798_436_200, 100, "relay-jp2.socie.link:3478"), &[&sk]).unwrap();
        let rm_udp_tamper = verify_relay_map(&rm_udp_tamper_env, &ks, false).unwrap();
        assert_eq!(
            apply_verified_relay_map(&mut blob, &rm_udp_tamper, rm_udp_tamper_env),
            Err(EnvelopeError::RollbackRejected)
        );

        // Non-public udp_relay_addr including CGNAT 100.64.0.0/10 MUST be rejected in production!
        for bad_udp in ["100.64.0.1:3478", "100.127.255.254:3478", "192.168.1.1:3478", "198.18.0.1:3478", "127.0.0.1:3478"] {
            let bad_env = sign_envelope(DOMAIN_RELAY_MAP, &make_rm(1_798_436_300, 100, bad_udp), &[&sk]).unwrap();
            assert!(
                verify_relay_map(&bad_env, &ks, false).is_err(),
                "expected non-public udp_relay_addr {bad_udp} to be rejected"
            );
        }

        // RevocationProof against unlinked blob (user_id == None) MUST be rejected with UidMismatch!
        let mut unlinked = DeviceCredentialsBlob::new_unlinked(did_pc, &id_pc);
        let rev_env = sign_envelope(
            DOMAIN_REVOCATION_PROOF,
            &RevocationProofWire {
                v: 2,
                pv: CNIME_NET_PROTOCOL_VERSION,
                kind: "user_revoke".to_owned(),
                uid: format_uuid(&uid_a),
                did: String::new(),
                min_epoch: 2,
                revoked_at: 1_798_436_000,
                expires_at: 1_801_500_000,
            },
            &[&sk],
        )
        .unwrap();
        let vrev = verify_revocation_proof(&rev_env, &ks, None).unwrap();
        assert_eq!(
            apply_verified_revocation_proof(&mut unlinked, &vrev),
            Err(EnvelopeError::UidMismatch)
        );

        // inspect_passport_expiry_unix maps any v<N> prefix != 2 (both v1 and future v3+) to
        // ProtocolVersionMismatch while keeping non-version prefixes as InvalidEnvelope.
        let fake_sig = encode_b64url(&[0x11_u8; 64]);
        let fake_payload = encode_b64url(b"{}");
        assert_eq!(
            inspect_passport_expiry_unix(&format!("v1.rk-1.{fake_payload}.{fake_sig}")),
            Err(EnvelopeError::ProtocolVersionMismatch {
                local: 2,
                remote: 1,
            })
        );
        assert_eq!(
            inspect_passport_expiry_unix(&format!("v3.rk-1.{fake_payload}.{fake_sig}")),
            Err(EnvelopeError::ProtocolVersionMismatch {
                local: 2,
                remote: 3,
            })
        );
        assert!(matches!(
            inspect_passport_expiry_unix(&format!("v02.rk-1.{fake_payload}.{fake_sig}")),
            Err(EnvelopeError::InvalidEnvelope(_))
        ));
    }

    #[test]
    fn wave4_strict_tun_and_overlay_filter_and_cgnat_rejection() {
        let interfaces = vec![
            LocalNicDescriptor {
                name: "wlan0".to_owned(),
                is_vpn_or_tun: false,
                addrs: vec![
                    "192.168.1.42".parse().unwrap(),
                    "169.254.1.9".parse().unwrap(),
                    "fe80::1".parse().unwrap(),
                    "2409:8a00::42".parse().unwrap(),
                ],
            },
            // Cellular CGNAT interface (`is_vpn_or_tun == false`) MUST NOT be promoted to Overlay!
            LocalNicDescriptor {
                name: "rmnet_data0".to_owned(),
                is_vpn_or_tun: false,
                addrs: vec!["100.64.12.34".parse().unwrap()],
            },
            // Confirmed Tailscale TUN interface (`is_vpn_or_tun == true`) IS admitted as Overlay.
            LocalNicDescriptor {
                name: "tailscale0".to_owned(),
                is_vpn_or_tun: true,
                addrs: vec![
                    "100.100.10.5".parse().unwrap(),
                    "fd7a:115c:a1e0::5".parse().unwrap(),
                ],
            },
            // Virtual bridges & WSL switches MUST be excluded.
            LocalNicDescriptor {
                name: "docker0".to_owned(),
                is_vpn_or_tun: false,
                addrs: vec!["172.17.0.1".parse().unwrap()],
            },
            LocalNicDescriptor {
                name: "vEthernet (WSL (Hyper-V firewall))".to_owned(),
                is_vpn_or_tun: false,
                addrs: vec!["172.25.16.1".parse().unwrap()],
            },
            // Virtual relay subnet 198.18.0.0/15 MUST be excluded.
            LocalNicDescriptor {
                name: "eth0".to_owned(),
                is_vpn_or_tun: false,
                addrs: vec!["198.18.0.1".parse().unwrap(), "127.0.0.1".parse().unwrap()],
            },
        ];

        let filtered = filter_and_rank_local_interfaces(&interfaces);
        assert_eq!(filtered.lan_v4, vec!["192.168.1.42".parse::<std::net::Ipv4Addr>().unwrap()]);
        assert_eq!(filtered.overlay_v4, vec!["100.100.10.5".parse::<std::net::Ipv4Addr>().unwrap()]);
        assert_eq!(filtered.overlay_v6, vec!["fd7a:115c:a1e0::5".parse::<std::net::Ipv6Addr>().unwrap()]);
        assert_eq!(filtered.global_v6, vec!["2409:8a00::42".parse::<std::net::Ipv6Addr>().unwrap()]);

        // Non-public literal host rejection blocks 100.64.0.0/10 and IPv4-mapped IPv6 form.
        assert!(reject_non_public_literal_host("100.64.0.1").is_err());
        assert!(reject_non_public_literal_host("::ffff:100.64.0.1").is_err());
        assert!(reject_non_public_literal_host("198.18.0.5").is_err());
        assert!(reject_non_public_literal_host("relay-jp1.socie.link").is_ok());
    }

    #[test]
    fn peer_directory_smooth_cloud_promotion_and_security_boundaries() {
        let sk = ClientSigningKey::generate("ck-promote").unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let self_id = MlDsa87Identity::generate().unwrap();
        let peer_a = MlDsa87Identity::generate().unwrap();
        let peer_imposter = MlDsa87Identity::generate().unwrap();
        let peer_revoked = MlDsa87Identity::generate().unwrap();
        let peer_hub_only = MlDsa87Identity::generate().unwrap();

        let uid = [0x10_u8; 16];
        let self_did = [0x11_u8; 16];
        let peer_a_local_did = [0x21_u8; 16];
        let peer_a_cloud_did = [0x22_u8; 16];
        let peer_imposter_collision_did = [0x31_u8; 16];
        let peer_revoked_local_did = [0x41_u8; 16];
        let peer_revoked_cloud_did = [0x42_u8; 16];
        let peer_hub_only_did = [0x51_u8; 16];
        let lan_key = [0x7A_u8; 32];
        let ed_subkey = [0x8B_u8; 32];
        let mdns_sec = [0x9C_u8; 32];
        let initial_caps = vec!["minisdr_ime_v1".to_owned(), "cnur_v3".to_owned()];

        // 1) Flow ①: Local QR-paired peer A (`!hub_only`) with local random `device_id`,
        //    bound `ed25519_pubkey`, `peer_caps`, `mdns_secret`, and `cached_lan_addrs`.
        let mut blob = DeviceCredentialsBlob::new_unlinked(self_did, &self_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: peer_a_local_did,
            device_name: "Local-QR-Name".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: peer_a.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: peer_a.public_key_bytes().to_vec(),
            mdns_secret: Some(mdns_sec),
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: Some(ed_subkey),
            peer_caps: initial_caps.clone(),
            force_cnsa2_strict: true,
        });
        assert!(blob.record_authenticated_lan_addr(
            peer_a_local_did,
            "192.168.50.10:41890".parse().unwrap(),
            false,
        ));
        // Also seed a second local `!hub_only` peer whose `device_id` will collide with imposter!
        let local_victim = MlDsa87Identity::generate().unwrap();
        blob.trusted_peers.push(TrustedPeer {
            device_id: peer_imposter_collision_did,
            device_name: "Local-Pinned-Peer".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: local_victim.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: local_victim.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        // Seed a locally revoked peer (revoked by local `device_id` + `pubkey_sha384`).
        blob.record_revoked_peer(peer_revoked_local_did, &peer_revoked.fingerprint_sha384());

        let make_dev_wire =
            |did: [u8; 16], name: &str, plat: &str, compute: bool, id: &MlDsa87Identity| {
                PeerDirectoryDeviceWire {
                    device_id: format_uuid(&did),
                    device_name: name.to_owned(),
                    platform: plat.to_owned(),
                    can_serve_compute: compute,
                    mldsa87_pubkey_b64: BASE64_STD.encode(id.public_key_bytes()),
                    pubkey_sha384_hex: encode_hex(&id.fingerprint_sha384()),
                    passport_gen: 1,
                    protocol_version: CNIME_NET_PROTOCOL_VERSION,
                }
            };

        let dir_wire = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 1,
            lan_discovery_key_b64: encode_b64url(&lan_key),
            issued_at: 1_798_500_000,
            devices: vec![
                make_dev_wire(self_did, "Self-Host", "windows", true, &self_id),
                // Peer A upgraded to cloud `device_id` with SAME ML-DSA-87 pubkey -> MUST promote!
                make_dev_wire(peer_a_cloud_did, "Cloud-Name-A", "windows", true, &peer_a),
                // Same `device_id` as `local_victim` but DIFFERENT pubkey -> MUST reject!
                make_dev_wire(
                    peer_imposter_collision_did,
                    "Imposter-Host",
                    "windows",
                    true,
                    &peer_imposter,
                ),
                // Revoked pubkey presenting a brand-new cloud `device_id` -> MUST NOT revive!
                make_dev_wire(
                    peer_revoked_cloud_did,
                    "Revoked-Attempt",
                    "android",
                    false,
                    &peer_revoked,
                ),
                // Normal cloud-only sibling device -> inserted as `hub_only = true`.
                make_dev_wire(
                    peer_hub_only_did,
                    "Hub-Sibling",
                    "macos",
                    true,
                    &peer_hub_only,
                ),
            ],
        };
        let env = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir_wire, &[&sk]).unwrap();
        let verified = verify_peer_directory(&env, &ks, Some(uid)).unwrap();
        apply_verified_peer_directory(&mut blob, &verified, true).unwrap();

        // Peer A must have smoothly upgraded to `peer_a_cloud_did` with NO duplicate entries,
        // preserving `!hub_only`, `mdns_secret`, `ed25519_pubkey`, `peer_caps`, and `force_cnsa2_strict`.
        let matching_a: Vec<&TrustedPeer> = blob
            .trusted_peers
            .iter()
            .filter(|p| p.pubkey_sha384 == peer_a.fingerprint_sha384())
            .collect();
        assert_eq!(matching_a.len(), 1, "must not duplicate promoted QR peer");
        let promoted = matching_a[0];
        assert_eq!(promoted.device_id, peer_a_cloud_did);
        assert_eq!(promoted.device_name, "Cloud-Name-A");
        assert_eq!(promoted.platform, PlatformKind::Windows);
        assert!(promoted.can_serve_compute);
        assert!(!promoted.hub_only, "promoted QR peer must retain !hub_only LAN trust");
        assert_eq!(promoted.mdns_secret, Some(mdns_sec));
        assert_eq!(promoted.ed25519_pubkey, Some(ed_subkey));
        assert_eq!(promoted.peer_caps, initial_caps);
        assert!(promoted.force_cnsa2_strict);

        // `cached_lan_addrs` must have migrated from `peer_a_local_did` -> `peer_a_cloud_did`!
        assert!(
            !blob
                .cached_lan_addrs
                .iter()
                .any(|c| c.device_id == peer_a_local_did)
        );
        let migrated_lan = blob
            .cached_lan_addrs
            .iter()
            .find(|c| c.device_id == peer_a_cloud_did)
            .expect("cached_lan_addrs must migrate to promoted cloud device_id");
        assert_eq!(migrated_lan.addrs, vec!["192.168.50.10:41890".to_owned()]);

        // Same `device_id` with different pubkey MUST still be strictly rejected!
        let victim = blob
            .trusted_peers
            .iter()
            .find(|p| p.device_id == peer_imposter_collision_did)
            .expect("local pinned peer must remain intact");
        assert_eq!(victim.pubkey_sha384, local_victim.fingerprint_sha384());
        assert!(
            !blob
                .trusted_peers
                .iter()
                .any(|p| p.pubkey_sha384 == peer_imposter.fingerprint_sha384())
        );

        // Revoked device MUST NOT revive even with a new cloud `device_id`!
        assert!(
            !blob
                .trusted_peers
                .iter()
                .any(|p| p.pubkey_sha384 == peer_revoked.fingerprint_sha384()
                    || p.device_id == peer_revoked_cloud_did)
        );

        // Cloud-only sibling exists with `hub_only = true`.
        let hub_peer = blob
            .trusted_peers
            .iter()
            .find(|p| p.device_id == peer_hub_only_did)
            .expect("hub_only peer should be added");
        assert!(hub_peer.hub_only);

        // 2) Flow ③: Unlink cloud account (`clear_hub_account_state`) preserves promoted `!hub_only`
        //    peer, its `ed25519_pubkey`, `mdns_secret`, and migrated `cached_lan_addrs`, while
        //    stripping `hub_only` peers!
        blob.clear_hub_account_state();
        assert!(
            !blob
                .trusted_peers
                .iter()
                .any(|p| p.device_id == peer_hub_only_did),
            "unlink must remove hub_only peers"
        );
        let retained_a = blob
            .trusted_peers
            .iter()
            .find(|p| p.device_id == peer_a_cloud_did)
            .expect("unlink must keep promoted !hub_only peer for LAN direct");
        assert!(!retained_a.hub_only);
        assert_eq!(retained_a.ed25519_pubkey, Some(ed_subkey));
        assert_eq!(retained_a.mdns_secret, Some(mdns_sec));
        assert!(
            blob.cached_lan_addrs
                .iter()
                .any(|c| c.device_id == peer_a_cloud_did),
            "unlink must preserve cached LAN addrs of retained !hub_only peer"
        );

        // 3) Flow ④: Explicit revocation of promoted peer prevents re-addition on subsequent
        //    directory refresh (even with bumped `dir_seq`).
        blob.record_revoked_peer(peer_a_cloud_did, &peer_a.fingerprint_sha384());
        blob.trusted_peers.retain(|p| p.device_id != peer_a_cloud_did);
        let mut dir_wire2 = dir_wire;
        dir_wire2.dir_seq = 2;
        dir_wire2.issued_at += 60;
        let env2 = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir_wire2, &[&sk]).unwrap();
        let verified2 = verify_peer_directory(&env2, &ks, Some(uid)).unwrap();
        apply_verified_peer_directory(&mut blob, &verified2, true).unwrap();
        assert!(
            !blob
                .trusted_peers
                .iter()
                .any(|p| p.pubkey_sha384 == peer_a.fingerprint_sha384()
                    || p.device_id == peer_a_cloud_did),
            "revoked peer must never revive on PeerDirectory refresh"
        );
    }

    #[test]
    fn peer_directory_rejects_post_promotion_old_id_collision_duplicate_pubkey_and_preserves_relinked_subkey() {
        let sk = ClientSigningKey::generate("ck-adv-promote").unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let uid = [0x91_u8; 16];
        let self_did = [0x92_u8; 16];
        let qr_old_did = [0xA1_u8; 16];
        let qr_cloud_did = [0xA2_u8; 16];
        let qr_dup_did = [0xA3_u8; 16];
        let hub_old_did = [0xB1_u8; 16];
        let hub_new_did = [0xB2_u8; 16];

        let self_id = MlDsa87Identity::generate().unwrap();
        let peer_a = MlDsa87Identity::generate().unwrap();
        let imposter = MlDsa87Identity::generate().unwrap();
        let peer_relinked = MlDsa87Identity::generate().unwrap();
        let relinked_ed = [0xE5_u8; 32];

        let mut blob = DeviceCredentialsBlob::new_unlinked(self_did, &self_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: qr_old_did,
            device_name: "QR-Local".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: peer_a.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: peer_a.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        blob.trusted_peers.push(TrustedPeer {
            device_id: hub_old_did,
            device_name: "Relinked-Old".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: peer_relinked.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: peer_relinked.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: true,
            in_cloud_directory: true,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: Some(relinked_ed),
            peer_caps: vec!["cnur_v3".to_owned()],
            force_cnsa2_strict: true,
        });

        let make_dev = |id: [u8; 16], name: &str, kp: &MlDsa87Identity| PeerDirectoryDeviceWire {
            device_id: format_uuid(&id),
            device_name: name.to_owned(),
            platform: "windows".to_owned(),
            can_serve_compute: true,
            mldsa87_pubkey_b64: BASE64_STD.encode(kp.public_key_bytes()),
            pubkey_sha384_hex: encode_hex(&kp.fingerprint_sha384()),
            passport_gen: 1,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
        };
        // 1) Duplicate pubkey in one PeerDirectory must be rejected outright by `verify_peer_directory`.
        let dup_dir_wire = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 1,
            lan_discovery_key_b64: encode_b64url(&[0x33_u8; 32]),
            issued_at: 1_800_000_000,
            devices: vec![
                make_dev(self_did, "Self", &self_id),
                make_dev(qr_cloud_did, "Cloud-A", &peer_a),
                make_dev(qr_dup_did, "Cloud-A-Dup", &peer_a),
            ],
        };
        let dup_env = sign_envelope(DOMAIN_PEER_DIRECTORY, &dup_dir_wire, &[&sk]).unwrap();
        assert!(
            matches!(
                verify_peer_directory(&dup_env, &ks, Some(uid)),
                Err(EnvelopeError::InvalidPayload(_))
            ),
            "verify_peer_directory must reject duplicate pubkey_sha384_hex"
        );

        // 2) Valid PeerDirectory with post-promotion old-ID collision and relinked active hub_only peer.
        let dir_wire = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 1,
            lan_discovery_key_b64: encode_b64url(&[0x33_u8; 32]),
            issued_at: 1_800_000_000,
            devices: vec![
                make_dev(self_did, "Self", &self_id),
                // First promotes peer_a from qr_old_did -> qr_cloud_did.
                make_dev(qr_cloud_did, "Cloud-A", &peer_a),
                // Post-promotion collision reusing qr_old_did with imposter pubkey must be REJECTED!
                make_dev(qr_old_did, "Imposter-OldId", &imposter),
                // Same unrevoked hub_only pubkey relinked under hub_new_did must preserve ed25519 & NOT tombstone it!
                make_dev(hub_new_did, "Relinked-New", &peer_relinked),
            ],
        };
        let env = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir_wire, &[&sk]).unwrap();
        let verified = verify_peer_directory(&env, &ks, Some(uid)).unwrap();
        apply_verified_peer_directory(&mut blob, &verified, true).unwrap();

        let a_after = blob
            .trusted_peers
            .iter()
            .find(|p| p.pubkey_sha384 == peer_a.fingerprint_sha384())
            .expect("peer_a must be present");
        assert_eq!(a_after.device_id, qr_cloud_did);
        assert!(
            !blob
                .trusted_peers
                .iter()
                .any(|p| p.pubkey_sha384 == imposter.fingerprint_sha384()),
            "imposter reusing pre-promotion QR device_id must be rejected"
        );
        let relinked_after = blob
            .trusted_peers
            .iter()
            .find(|p| p.device_id == hub_new_did)
            .expect("relinked peer must be present under new device_id");
        assert_eq!(relinked_after.ed25519_pubkey, Some(relinked_ed));
        assert_eq!(relinked_after.peer_caps, vec!["cnur_v3".to_owned()]);
        assert!(relinked_after.force_cnsa2_strict);
        assert!(
            !blob
                .revoked_ed25519_tombstones
                .iter()
                .any(|t| t.ed25519_pubkey == relinked_ed),
            "relinked active pubkey must NOT tombstone its own Ed25519 subkey"
        );
    }

    #[test]
    fn peer_directory_colliding_relink_evicts_old_hub_only_and_tracks_in_cloud_directory_across_four_flows() {
        let sk = ClientSigningKey::generate("ck-4flows-collision").unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let uid = [0xC1_u8; 16];
        let self_did = [0xC2_u8; 16];
        let qr_local_only_did = [0xC3_u8; 16];
        let hub_removed_old_did = [0xC4_u8; 16];
        let flow2_cloud_did = [0xC5_u8; 16];

        let self_id = MlDsa87Identity::generate().unwrap();
        let qr_local_id = MlDsa87Identity::generate().unwrap();
        let hub_removed_id = MlDsa87Identity::generate().unwrap();
        let flow2_peer_id = MlDsa87Identity::generate().unwrap();
        let hub_removed_ed = [0x5E_u8; 32];
        let flow2_ed = [0x6F_u8; 32];

        let make_dev = |id: [u8; 16], name: &str, kp: &MlDsa87Identity| PeerDirectoryDeviceWire {
            device_id: format_uuid(&id),
            device_name: name.to_owned(),
            platform: "windows".to_owned(),
            can_serve_compute: true,
            mldsa87_pubkey_b64: BASE64_STD.encode(kp.public_key_bytes()),
            pubkey_sha384_hex: encode_hex(&kp.fingerprint_sha384()),
            passport_gen: 1,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
        };

        // 1) Regression for `active_dir_pubkeys` collision edge case:
        //    - Local `!hub_only` peer pinned at `qr_local_only_did` with `qr_local_id`.
        //    - Existing `hub_only` peer pinned at `hub_removed_old_did` with `hub_removed_id` + `hub_removed_ed`.
        //    - New directory removes `hub_removed_old_did`, and a colliding entry tries to bind
        //      `hub_removed_id` under `qr_local_only_did` (same device_id as local QR peer, diff pubkey).
        //    The colliding entry MUST be excluded from `active_dir_pubkeys`, so `hub_removed_old_did`
        //    IS evicted AND `hub_removed_ed` IS tombstoned!
        let mut blob = DeviceCredentialsBlob::new_unlinked(self_did, &self_id);
        blob.device_token = Some([0xDD_u8; crate::crypto::DEVICE_TOKEN_BYTES]);
        blob.trusted_peers.push(TrustedPeer {
            device_id: qr_local_only_did,
            device_name: "Pure-Local-QR".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: qr_local_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: qr_local_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        blob.trusted_peers.push(TrustedPeer {
            device_id: hub_removed_old_did,
            device_name: "Removed-Hub-Peer".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: hub_removed_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: hub_removed_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: true,
            in_cloud_directory: true,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: Some(hub_removed_ed),
            peer_caps: vec!["cnur_v3".to_owned()],
            force_cnsa2_strict: false,
        });

        let dir1_wire = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 1,
            lan_discovery_key_b64: encode_b64url(&[0x44_u8; 32]),
            issued_at: 1_800_100_000,
            devices: vec![
                make_dev(self_did, "Self", &self_id),
                // Collides with local QR peer's `device_id` using `hub_removed_id`'s pubkey!
                make_dev(qr_local_only_did, "Colliding-Relink", &hub_removed_id),
                // Flow ② peer added via cloud login first.
                make_dev(flow2_cloud_did, "Flow2-Cloud-PC", &flow2_peer_id),
            ],
        };
        let env1 = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir1_wire, &[&sk]).unwrap();
        let ver1 = verify_peer_directory(&env1, &ks, Some(uid)).unwrap();
        let out1 = apply_verified_peer_directory(&mut blob, &ver1, true).unwrap();
        match out1 {
            ApplyPeerDirOutcome::Applied {
                evicted_pubkey_sha384,
                ..
            } => {
                assert!(
                    evicted_pubkey_sha384
                        .iter()
                        .any(|h| h.as_slice() == hub_removed_id.fingerprint_sha384().as_slice()),
                    "removed hub_only peer whose pubkey collided with a local QR device_id must be evicted"
                );
            }
            ApplyPeerDirOutcome::SelfRevoked { .. } => panic!("must not self-revoke"),
        }
        assert!(
            !blob
                .trusted_peers
                .iter()
                .any(|p| p.pubkey_sha384 == hub_removed_id.fingerprint_sha384()),
            "colliding entry must be rejected and old hub_only peer removed"
        );
        assert!(
            blob.revoked_ed25519_tombstones.iter().any(|t| {
                t.ed25519_pubkey == hub_removed_ed
                    && t.owner_pubkey_sha384 == hub_removed_id.fingerprint_sha384()
            }),
            "removed hub_only peer must still tombstone its Ed25519 subkey when relink target collides"
        );
        // Pure local-only QR peer MUST NOT be counted as a trusted cloud peer!
        let local_qr = blob
            .trusted_peers
            .iter()
            .find(|p| p.device_id == qr_local_only_did)
            .expect("local QR peer must stay intact");
        assert!(!local_qr.in_cloud_directory);
        assert_eq!(
            blob.trusted_cloud_peer_count(),
            1,
            "only Flow2-Cloud-PC is in cloud directory; local-only QR peer must not be counted"
        );

        // 2) Flow ② (Cloud login first -> QR scan second):
        //    Simulate in-band subkey + caps binding on `Flow2-Cloud-PC`, then local QR scan
        //    upgrades `hub_only: true -> false` while preserving `ed25519_pubkey`, `peer_caps`,
        //    `force_cnsa2_strict`, and `in_cloud_directory: true`.
        {
            let f2 = blob
                .trusted_peers
                .iter_mut()
                .find(|p| p.device_id == flow2_cloud_did)
                .expect("flow2 cloud peer");
            assert!(f2.hub_only && f2.in_cloud_directory);
            f2.ed25519_pubkey = Some(flow2_ed);
            f2.peer_caps = vec!["minisdr_ime_v1".to_owned(), "cnur_v3".to_owned()];
            f2.force_cnsa2_strict = true;
            // QR scan upgrades `hub_only` -> `false` while preserving subkey/caps/cloud membership.
            f2.hub_only = false;
            f2.mdns_secret = Some([0xAB_u8; 32]);
        }
        // Subsequent directory refresh (dir_seq=2) keeps `!hub_only`, `ed25519_pubkey`, `peer_caps`,
        // and `in_cloud_directory == true`.
        let dir2_wire = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 2,
            lan_discovery_key_b64: encode_b64url(&[0x44_u8; 32]),
            issued_at: 1_800_100_060,
            devices: vec![
                make_dev(self_did, "Self", &self_id),
                make_dev(flow2_cloud_did, "Flow2-Cloud-PC-Renamed", &flow2_peer_id),
            ],
        };
        let env2 = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir2_wire, &[&sk]).unwrap();
        let ver2 = verify_peer_directory(&env2, &ks, Some(uid)).unwrap();
        apply_verified_peer_directory(&mut blob, &ver2, false).unwrap();
        let f2_after = blob
            .trusted_peers
            .iter()
            .find(|p| p.device_id == flow2_cloud_did)
            .expect("flow2 peer after refresh");
        assert!(!f2_after.hub_only);
        assert!(f2_after.in_cloud_directory);
        assert_eq!(f2_after.device_name, "Flow2-Cloud-PC-Renamed");
        assert_eq!(f2_after.ed25519_pubkey, Some(flow2_ed));
        assert_eq!(
            f2_after.peer_caps,
            vec!["minisdr_ime_v1".to_owned(), "cnur_v3".to_owned()]
        );
        assert!(f2_after.force_cnsa2_strict);
        assert_eq!(blob.trusted_cloud_peer_count(), 1);

        // If Flow2 peer is later removed from cloud directory (dir_seq=3), its `!hub_only` LAN trust
        // survives, while `in_cloud_directory` resets to `false` and cloud peer count drops to 0.
        let dir3_wire = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 3,
            lan_discovery_key_b64: encode_b64url(&[0x44_u8; 32]),
            issued_at: 1_800_100_120,
            devices: vec![make_dev(self_did, "Self", &self_id)],
        };
        let env3 = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir3_wire, &[&sk]).unwrap();
        let ver3 = verify_peer_directory(&env3, &ks, Some(uid)).unwrap();
        apply_verified_peer_directory(&mut blob, &ver3, false).unwrap();
        let f2_local = blob
            .trusted_peers
            .iter()
            .find(|p| p.device_id == flow2_cloud_did)
            .expect("flow2 !hub_only peer survives cloud removal for LAN direct");
        assert!(!f2_local.hub_only);
        assert!(!f2_local.in_cloud_directory);
        assert_eq!(blob.trusted_cloud_peer_count(), 0);
    }
}
