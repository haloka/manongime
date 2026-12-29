#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Display, Formatter};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use ime_ipc_protocol::{Frame, FrameHeader, HEADER_BYTES};
use quinn::crypto::rustls::{HandshakeData, QuicClientConfig, QuicServerConfig};
use quinn::{
    ClientConfig, Connection, Endpoint, EndpointConfig, IdleTimeout, ServerConfig, TokioRuntime,
    TransportConfig,
};
use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ActiveKeyExchange, CompletedKeyExchange, SharedSecret, SupportedKxGroup};
use rustls::ffdhe_groups::FfdheGroup;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{
    ClientHello, ResolvesServerCert, ServerSessionMemoryCache, StoresServerSessions,
};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, CipherSuite, DigitallySignedStruct, DistinguishedName, Error as TlsError,
    NamedGroup, PeerMisbehaved, ProtocolVersion, SignatureScheme,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex as AsyncMutex, Semaphore, mpsc};
use tokio::task::JoinHandle;
use zeroize::Zeroize;

use crate::crypto::{
    MLDSA87_PUBKEY_BYTES, MlDsa87Identity, SHA384_BYTES, encode_hex,
    extract_mldsa87_pubkey_from_cert, sha384_bytes, verify_mldsa87,
};
use crate::pairing::{
    PAIRING_NONCE_BYTES, read_envelope_frame, sanitize_device_name, write_envelope_frame_with_limit,
};
use crate::stun_mux::{P2pStunMuxHandle, P2pStunMuxSocket, is_virtual_relay_ip};

pub const CNIME_P2P_ALPN: &[u8] = b"cnime-p2p/1";
pub const MAX_DATAGRAM_FRAME_BYTES: usize = 1100;
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_CLIENT_KEEP_ALIVE: Duration = Duration::from_secs(12);
pub const DEFAULT_RETRY_IN_FLIGHT_THRESHOLD: usize = 8;
pub const MAX_QUARANTINED_CONNECTIONS: usize = 2;
/// Maximum lifetime of a TLS 1.3 resumption ticket (12h forward-secrecy rotation per spec 02 §1.3).
pub const MAX_SESSION_TICKET_AGE: Duration = Duration::from_secs(12 * 3600);
/// IANA code point for `SecP384r1MLKEM1024` (`0x11ED`, draft-ietf-tls-ecdhe-mlkem).
pub const SECP384R1_MLKEM1024_GROUP: NamedGroup = NamedGroup::Unknown(0x11ED);
pub const PROBE_PING_KIND: &str = "probe.ping.v1";
pub const PROBE_PONG_KIND: &str = "probe.pong.v1";
pub const MAX_PROBE_ENVELOPE_BYTES: usize = 4 * 1024;
pub const CLIPBOARD_SYNC_KIND: &str = "sync.clipboard.v1";
pub const CLIPBOARD_LATEST_KIND: &str = "sync.clipboard.latest.v1";
pub const CLIPBOARD_ACK_KIND: &str = "sync.clipboard.ack.v1";
pub const CLIPBOARD_DISABLED_KIND: &str = "sync.clipboard.disabled.v1";
pub const CLIPBOARD_EMPTY_KIND: &str = "sync.clipboard.empty.v1";
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_CLIPBOARD_ENVELOPE_BYTES: usize = 128 * 1024;
pub const CLIPBOARD_RECENT_TTL: Duration = Duration::from_secs(5 * 60);
const SECP384R1_PUBKEY_LEN: usize = 97;
const MLKEM1024_CLIENT_SHARE_LEN: usize = 1568;
const MLKEM1024_SERVER_SHARE_LEN: usize = 1568;
const MAX_VERIFIED_PEER_IPS: usize = 64;
const MAX_CONCURRENT_HANDSHAKES: usize = 32;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPTED_QUEUE_CAPACITY: usize = 64;
const MAX_SYNC_JSON_BYTES: usize = 4 * 1024 * 1024;
/// TLS 1.3 CertificateVerify signed content length for SHA-384 transcript hash:
/// 64 * 0x20 padding + 33-byte context string + 1-byte 0x00 separator + 48-byte SHA-384 hash.
const TLS13_SHA384_CERT_VERIFY_MSG_LEN: usize = 64 + 34 + SHA384_BYTES;

/// OID 2.16.840.1.101.3.4.3.19 (id-ml-dsa-87) DER TLV.
const MLDSA87_OID_TLV: &[u8] = &[
    0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13,
];
/// DER BIT STRING header for a 2592-byte ML-DSA-87 public key (unused bits = 0, len = 2593 = 0x0A21).
const MLDSA87_SPKI_BITSTR_HDR: &[u8] = &[0x03, 0x82, 0x0A, 0x21, 0x00];

#[derive(Debug)]
pub enum TransportError {
    Crypto(String),
    Io(String),
    Protocol(String),
    FrameTooLarge { len: usize, max: usize },
    DatagramsUnsupported,
    HandshakeMismatch(String),
}

impl Display for TransportError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Crypto(m) => write!(f, "crypto/tls error: {m}"),
            Self::Io(m) => write!(f, "quic io error: {m}"),
            Self::Protocol(m) => write!(f, "protocol error: {m}"),
            Self::FrameTooLarge { len, max } => {
                write!(f, "datagram frame length {len} exceeds max {max}")
            }
            Self::DatagramsUnsupported => write!(f, "peer does not support QUIC datagrams"),
            Self::HandshakeMismatch(m) => write!(f, "PQC handshake invariant mismatch: {m}"),
        }
    }
}

impl std::error::Error for TransportError {}

/// Hybrid post-quantum key exchange combining NIST P-384 (ECDHE) + ML-KEM-1024 per
/// `draft-ietf-tls-ecdhe-mlkem` (`SecP384r1MLKEM1024`, IANA `0x11ED`).
///
/// KeyShare wire order: `P-384 uncompressed point (97 B) || ML-KEM-1024 EK/CT (1,568 B)`.
/// Shared secret order: `P-384 ECDHE secret (48 B) || ML-KEM-1024 secret (32 B)`.
/// `ActiveKeyExchange::hybrid_component()` intentionally returns `None` so `rustls` never splits
/// out a classical-only P-384 share for silent downgrade.
#[derive(Debug)]
struct SecP384r1MlKem1024;

pub static SECP384R1_MLKEM1024: &dyn SupportedKxGroup = &SecP384r1MlKem1024;

struct ActiveSecP384r1MlKem1024 {
    classical: Box<dyn ActiveKeyExchange>,
    post_quantum: Box<dyn ActiveKeyExchange>,
    combined_pub_key: Vec<u8>,
}

impl SupportedKxGroup for SecP384r1MlKem1024 {
    fn start(&self) -> Result<Box<dyn ActiveKeyExchange>, TlsError> {
        let classical = rustls::crypto::aws_lc_rs::kx_group::SECP384R1.start()?;
        let post_quantum = rustls::crypto::aws_lc_rs::kx_group::MLKEM1024.start()?;
        let mut combined_pub_key =
            Vec::with_capacity(classical.pub_key().len() + post_quantum.pub_key().len());
        combined_pub_key.extend_from_slice(classical.pub_key());
        combined_pub_key.extend_from_slice(post_quantum.pub_key());
        Ok(Box::new(ActiveSecP384r1MlKem1024 {
            classical,
            post_quantum,
            combined_pub_key,
        }))
    }

    fn start_and_complete(&self, client_share: &[u8]) -> Result<CompletedKeyExchange, TlsError> {
        if client_share.len() != SECP384R1_PUBKEY_LEN + MLKEM1024_CLIENT_SHARE_LEN {
            return Err(TlsError::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare));
        }
        let (classical_share, pq_share) = client_share.split_at(SECP384R1_PUBKEY_LEN);
        let cl =
            rustls::crypto::aws_lc_rs::kx_group::SECP384R1.start_and_complete(classical_share)?;
        let pq = rustls::crypto::aws_lc_rs::kx_group::MLKEM1024.start_and_complete(pq_share)?;
        let mut combined_pub_key = Vec::with_capacity(cl.pub_key.len() + pq.pub_key.len());
        combined_pub_key.extend_from_slice(&cl.pub_key);
        combined_pub_key.extend_from_slice(&pq.pub_key);

        let mut secret =
            Vec::with_capacity(cl.secret.secret_bytes().len() + pq.secret.secret_bytes().len());
        secret.extend_from_slice(cl.secret.secret_bytes());
        secret.extend_from_slice(pq.secret.secret_bytes());
        Ok(CompletedKeyExchange {
            group: SECP384R1_MLKEM1024_GROUP,
            pub_key: combined_pub_key,
            secret: SharedSecret::from(secret),
        })
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn name(&self) -> NamedGroup {
        SECP384R1_MLKEM1024_GROUP
    }

    fn fips(&self) -> bool {
        rustls::crypto::aws_lc_rs::kx_group::SECP384R1.fips()
    }

    fn usable_for_version(&self, version: ProtocolVersion) -> bool {
        version == ProtocolVersion::TLSv1_3
    }
}

impl ActiveKeyExchange for ActiveSecP384r1MlKem1024 {
    fn complete(self: Box<Self>, peer_pub_key: &[u8]) -> Result<SharedSecret, TlsError> {
        if peer_pub_key.len() != SECP384R1_PUBKEY_LEN + MLKEM1024_SERVER_SHARE_LEN {
            return Err(TlsError::PeerMisbehaved(PeerMisbehaved::InvalidKeyShare));
        }
        let (classical_share, pq_share) = peer_pub_key.split_at(SECP384R1_PUBKEY_LEN);
        let cl = self.classical.complete(classical_share)?;
        let pq = self.post_quantum.complete(pq_share)?;
        let mut secret = Vec::with_capacity(cl.secret_bytes().len() + pq.secret_bytes().len());
        secret.extend_from_slice(cl.secret_bytes());
        secret.extend_from_slice(pq.secret_bytes());
        Ok(SharedSecret::from(secret))
    }

    /// Explicitly forbid splitting out the classical P-384 share for silent downgrade.
    fn hybrid_component(&self) -> Option<(NamedGroup, &[u8])> {
        None
    }

    fn pub_key(&self) -> &[u8] {
        &self.combined_pub_key
    }

    fn ffdhe_group(&self) -> Option<FfdheGroup<'static>> {
        None
    }

    fn group(&self) -> NamedGroup {
        SECP384R1_MLKEM1024_GROUP
    }
}

#[must_use]
pub fn pqc_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    // Put AES-256-GCM-SHA384 first for CNSA 2.0 session encryption; retain AES-128-GCM-SHA256
    // because rustls::ServerConfig::check_quic validates its presence for QUIC Initial packets.
    // Server cert resolution, `ignore_client_order = true`, and SHA-384 transcript length check
    // in `verify_mldsa87_tls13_sig` enforce that AES-256-GCM-SHA384 is always negotiated.
    provider.cipher_suites = vec![
        rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_256_GCM_SHA384,
        rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256,
    ];
    provider.kx_groups = vec![
        SECP384R1_MLKEM1024,
        rustls::crypto::aws_lc_rs::kx_group::MLKEM1024,
    ];
    Arc::new(provider)
}

#[must_use]
fn pqc_client_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    // Put AES-256-GCM-SHA384 first for CNSA 2.0 session encryption; retain AES-128-GCM-SHA256
    // because `rustls >= 0.23.47` validates its presence symmetrically in `quic::ClientConnection::new`
    // for RFC 9001 Initial packets, while `verify_mldsa87_tls13_sig` rejects SHA-256 transcripts
    // (AES-128 downgrade) during the TLS 1.3 handshake itself.
    provider.cipher_suites = vec![
        rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_256_GCM_SHA384,
        rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256,
    ];
    provider.kx_groups = vec![
        SECP384R1_MLKEM1024,
        rustls::crypto::aws_lc_rs::kx_group::MLKEM1024,
    ];
    Arc::new(provider)
}

#[derive(Debug)]
struct CnsaAes256CertResolver(Arc<CertifiedKey>);

impl ResolvesServerCert for CnsaAes256CertResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        if !client_hello
            .cipher_suites()
            .contains(&CipherSuite::TLS13_AES_256_GCM_SHA384)
        {
            return None;
        }
        Some(Arc::clone(&self.0))
    }
}

fn quic_initial_suite() -> Result<rustls::quic::Suite, TransportError> {
    rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256
        .tls13()
        .and_then(|suite| suite.quic_suite())
        .ok_or_else(|| TransportError::Crypto("missing QUIC initial cipher suite".to_owned()))
}

#[derive(Clone)]
pub struct PairingWindow {
    pub nonce: [u8; PAIRING_NONCE_BYTES],
    pub expires_at: Instant,
    pub active_quarantined: usize,
}

impl fmt::Debug for PairingWindow {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingWindow")
            .field("nonce", &"<redacted>")
            .field("expires_at", &self.expires_at)
            .field("active_quarantined", &self.active_quarantined)
            .finish()
    }
}

impl Drop for PairingWindow {
    fn drop(&mut self) {
        self.nonce.zeroize();
    }
}

#[derive(Clone, Debug, Default)]
pub struct ServerTrustState {
    pub pinned_pubkeys: Vec<[u8; MLDSA87_PUBKEY_BYTES]>,
    pub active_pairing: Option<PairingWindow>,
}

pub struct QuarantinePermit {
    state: Arc<Mutex<ServerTrustState>>,
    nonce: [u8; PAIRING_NONCE_BYTES],
}

impl Drop for QuarantinePermit {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            if let Some(ref mut win) = guard.active_pairing {
                if win.nonce == self.nonce {
                    win.active_quarantined = win.active_quarantined.saturating_sub(1);
                }
            }
        }
        self.nonce.zeroize();
    }
}

pub enum PeerAuth {
    Pinned,
    Quarantined {
        nonce: [u8; PAIRING_NONCE_BYTES],
        permit: QuarantinePermit,
    },
}

pub struct AcceptedPeer {
    pub conn: Connection,
    pub peer_pubkey: [u8; MLDSA87_PUBKEY_BYTES],
    pub auth: PeerAuth,
}

#[derive(Clone, Debug)]
pub enum TrustPolicy {
    PinnedPubkeys(Vec<[u8; MLDSA87_PUBKEY_BYTES]>),
    PairingFingerprint {
        expected_sha384: [u8; SHA384_BYTES],
        learned_pubkey: Arc<Mutex<Option<[u8; MLDSA87_PUBKEY_BYTES]>>>,
    },
    DynamicServer(Arc<Mutex<ServerTrustState>>),
}

static NEXT_QUARANTINE_TOKEN: AtomicU64 = AtomicU64::new(1);
type QuarantinePendingReservations = Arc<Mutex<Vec<(u64, Instant)>>>;

struct PendingQuarantineGuard {
    pending: QuarantinePendingReservations,
    token: u64,
}

impl Drop for PendingQuarantineGuard {
    fn drop(&mut self) {
        if let Ok(mut pending) = self.pending.lock() {
            if let Some(pos) = pending.iter().position(|(tok, _)| *tok == self.token) {
                pending.swap_remove(pos);
            }
        }
    }
}

fn extract_mldsa87_pubkey_from_session_value(value: &[u8]) -> Option<[u8; MLDSA87_PUBKEY_BYTES]> {
    let mut start = 0_usize;
    let mut found: Option<[u8; MLDSA87_PUBKEY_BYTES]> = None;
    while start + MLDSA87_OID_TLV.len() < value.len() {
        let Some(rel) = value[start..]
            .windows(MLDSA87_OID_TLV.len())
            .position(|w| w == MLDSA87_OID_TLV)
        else {
            break;
        };
        let after_oid = start + rel + MLDSA87_OID_TLV.len();
        let mut rest = &value[after_oid..];
        if rest.starts_with(&[0x05, 0x00]) {
            rest = &rest[2..];
        }
        if rest.starts_with(MLDSA87_SPKI_BITSTR_HDR)
            && rest.len() >= MLDSA87_SPKI_BITSTR_HDR.len() + MLDSA87_PUBKEY_BYTES
        {
            let pk_slice = &rest[MLDSA87_SPKI_BITSTR_HDR.len()
                ..MLDSA87_SPKI_BITSTR_HDR.len() + MLDSA87_PUBKEY_BYTES];
            if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(pk_slice) {
                if let Some(prev) = found {
                    if prev != pk {
                        return None;
                    }
                } else {
                    found = Some(pk);
                }
            }
        }
        start = after_oid;
    }
    found
}

/// Server-side TLS 1.3 session store that enforces:
/// 1. 12-hour maximum ticket lifetime (`MAX_SESSION_TICKET_AGE`) to force fresh PQ key exchange.
/// 2. When backed by `ServerTrustState`, ONLY issues/redeems resumption tickets for peers
///    currently in `pinned_pubkeys` (quarantined/revoked peers immediately lose ticket redemption).
#[derive(Debug)]
struct PinnedOnlySessionStorage {
    inner: Arc<dyn StoresServerSessions>,
    state: Option<Arc<Mutex<ServerTrustState>>>,
    issued_at: Mutex<HashMap<Vec<u8>, Instant>>,
    max_age: Duration,
}

impl PinnedOnlySessionStorage {
    fn new(state: Option<Arc<Mutex<ServerTrustState>>>) -> Arc<Self> {
        Self::with_max_age(state, MAX_SESSION_TICKET_AGE)
    }

    fn with_max_age(state: Option<Arc<Mutex<ServerTrustState>>>, max_age: Duration) -> Arc<Self> {
        Arc::new(Self {
            inner: ServerSessionMemoryCache::new(64),
            state,
            issued_at: Mutex::new(HashMap::new()),
            max_age,
        })
    }

    fn is_session_still_pinned(&self, value: &[u8]) -> bool {
        let Some(state) = self.state.as_ref() else {
            return true;
        };
        let Some(pk) = extract_mldsa87_pubkey_from_session_value(value) else {
            return false;
        };
        state
            .lock()
            .is_ok_and(|g| g.pinned_pubkeys.iter().any(|k| k == &pk))
    }

    fn is_ticket_fresh(&self, key: &[u8], remove_entry: bool) -> bool {
        let Ok(mut map) = self.issued_at.lock() else {
            return false;
        };
        let issued = if remove_entry {
            map.remove(key)
        } else {
            map.get(key).copied()
        };
        let Some(ts) = issued else {
            return false;
        };
        if ts.elapsed() >= self.max_age {
            if !remove_entry {
                map.remove(key);
            }
            return false;
        }
        true
    }
}

impl StoresServerSessions for PinnedOnlySessionStorage {
    fn put(&self, key: Vec<u8>, value: Vec<u8>) -> bool {
        if !self.is_session_still_pinned(&value) {
            return false;
        }
        let now = Instant::now();
        if let Ok(mut map) = self.issued_at.lock() {
            if map.len() >= 128 {
                let max_age = self.max_age;
                map.retain(|_, ts| now.saturating_duration_since(*ts) < max_age);
            }
            while map.len() >= 128 {
                if let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, ts)| **ts)
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&oldest_key);
                } else {
                    break;
                }
            }
            map.insert(key.clone(), now);
        } else {
            return false;
        }
        self.inner.put(key, value)
    }

    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        if !self.is_ticket_fresh(key, false) {
            let _ = self.inner.take(key);
            return None;
        }
        let val = self.inner.get(key)?;
        if !self.is_session_still_pinned(&val) {
            let _ = self.inner.take(key);
            if let Ok(mut map) = self.issued_at.lock() {
                map.remove(key);
            }
            return None;
        }
        Some(val)
    }

    fn take(&self, key: &[u8]) -> Option<Vec<u8>> {
        let fresh = self.is_ticket_fresh(key, true);
        let val = self.inner.take(key)?;
        if !fresh || !self.is_session_still_pinned(&val) {
            return None;
        }
        Some(val)
    }

    fn can_cache(&self) -> bool {
        self.inner.can_cache()
    }
}

impl TrustPolicy {
    fn verify_peer_cert(
        &self,
        cert_der: &[u8],
        quarantine_pending: Option<(&QuarantinePendingReservations, u64)>,
    ) -> Result<(), TlsError> {
        let pk = extract_mldsa87_pubkey_from_cert(cert_der)
            .map_err(|_| TlsError::InvalidCertificate(CertificateError::BadEncoding))?;
        match self {
            Self::PinnedPubkeys(keys) => {
                if keys.iter().any(|k| k == &pk) {
                    Ok(())
                } else {
                    Err(TlsError::InvalidCertificate(
                        CertificateError::UnknownIssuer,
                    ))
                }
            }
            Self::PairingFingerprint {
                expected_sha384, ..
            } => {
                // Only verify fingerprint match here; `learned_pubkey` is committed AFTER
                // `verify_tls13_signature` proves possession of the private key.
                if &sha384_bytes(&pk) != expected_sha384 {
                    return Err(TlsError::InvalidCertificate(
                        CertificateError::UnknownIssuer,
                    ));
                }
                Ok(())
            }
            Self::DynamicServer(state) => {
                let mut guard = state
                    .lock()
                    .map_err(|_| TlsError::InvalidCertificate(CertificateError::UnknownIssuer))?;
                if guard.pinned_pubkeys.iter().any(|k| k == &pk) {
                    return Ok(());
                }
                let now = Instant::now();
                let active_q = match guard.active_pairing.as_ref() {
                    Some(win) if win.expires_at > now => win.active_quarantined,
                    Some(_) => {
                        guard.active_pairing = None;
                        return Err(TlsError::InvalidCertificate(
                            CertificateError::UnknownIssuer,
                        ));
                    }
                    None => {
                        return Err(TlsError::InvalidCertificate(
                            CertificateError::UnknownIssuer,
                        ));
                    }
                };
                if let Some((pending_lock, token)) = quarantine_pending {
                    let mut pending = pending_lock.lock().map_err(|_| {
                        TlsError::InvalidCertificate(CertificateError::UnknownIssuer)
                    })?;
                    pending.retain(|(_, exp)| *exp > now);
                    if !pending.iter().any(|(existing, _)| *existing == token) {
                        if active_q + pending.len() >= MAX_QUARANTINED_CONNECTIONS {
                            return Err(TlsError::InvalidCertificate(
                                CertificateError::UnknownIssuer,
                            ));
                        }
                        pending.push((token, now + HANDSHAKE_TIMEOUT));
                    }
                    Ok(())
                } else if active_q < MAX_QUARANTINED_CONNECTIONS {
                    Ok(())
                } else {
                    Err(TlsError::InvalidCertificate(
                        CertificateError::UnknownIssuer,
                    ))
                }
            }
        }
    }
}

fn verify_mldsa87_tls13_sig(
    message: &[u8],
    cert: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
) -> Result<HandshakeSignatureValid, TlsError> {
    if dss.scheme != SignatureScheme::ML_DSA_87 {
        return Err(TlsError::InvalidCertificate(
            CertificateError::BadSignature,
        ));
    }
    // Enforce CNSA 2.0 AES-256-GCM-SHA384: SHA-384 transcript hash produces a 146-byte
    // CertificateVerify message; AES-128-GCM-SHA256 produces 130 bytes and is rejected here.
    if message.len() != TLS13_SHA384_CERT_VERIFY_MSG_LEN {
        return Err(TlsError::InvalidCertificate(
            CertificateError::BadSignature,
        ));
    }
    let pk = extract_mldsa87_pubkey_from_cert(cert.as_ref())
        .map_err(|_| TlsError::InvalidCertificate(CertificateError::BadEncoding))?;
    verify_mldsa87(&pk, message, dss.signature())
        .map_err(|_| TlsError::InvalidCertificate(CertificateError::BadSignature))?;
    Ok(HandshakeSignatureValid::assertion())
}

#[derive(Debug)]
struct PinnedMlDsaServerVerifier {
    policy: TrustPolicy,
}

impl ServerCertVerifier for PinnedMlDsaServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        self.policy.verify_peer_cert(end_entity.as_ref(), None)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::InvalidCertificate(
            CertificateError::BadSignature,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        let valid = verify_mldsa87_tls13_sig(message, cert, dss)?;
        if let TrustPolicy::PairingFingerprint {
            expected_sha384,
            learned_pubkey,
        } = &self.policy
        {
            let pk = extract_mldsa87_pubkey_from_cert(cert.as_ref())
                .map_err(|_| TlsError::InvalidCertificate(CertificateError::BadEncoding))?;
            if &sha384_bytes(&pk) != expected_sha384 {
                return Err(TlsError::InvalidCertificate(
                    CertificateError::UnknownIssuer,
                ));
            }
            if let Ok(mut slot) = learned_pubkey.lock() {
                *slot = Some(pk);
            }
        }
        Ok(valid)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ML_DSA_87]
    }
}

#[derive(Debug)]
struct PinnedMlDsaClientVerifier {
    policy: TrustPolicy,
    hints: Vec<DistinguishedName>,
    quarantine_pending: QuarantinePendingReservations,
    reservation_token: u64,
}

impl ClientCertVerifier for PinnedMlDsaClientVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &self.hints
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, TlsError> {
        self.policy.verify_peer_cert(
            end_entity.as_ref(),
            Some((&self.quarantine_pending, self.reservation_token)),
        )?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        Err(TlsError::InvalidCertificate(
            CertificateError::BadSignature,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_mldsa87_tls13_sig(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ML_DSA_87]
    }
}

fn build_transport_config(keep_alive: Option<Duration>) -> TransportConfig {
    let mut cfg = TransportConfig::default();
    if let Ok(timeout) = IdleTimeout::try_from(DEFAULT_IDLE_TIMEOUT) {
        cfg.max_idle_timeout(Some(timeout));
    }
    cfg.keep_alive_interval(keep_alive);
    cfg.max_concurrent_bidi_streams(16_u32.into());
    cfg.max_concurrent_uni_streams(8_u32.into());
    cfg.stream_receive_window((256 * 1024_u32).into());
    cfg.receive_window((4 * 1024 * 1024_u32).into());
    cfg.datagram_receive_buffer_size(Some(64 * 1024));
    cfg.datagram_send_buffer_size(64 * 1024);
    cfg
}

fn should_send_initial_retry(
    peer_ip: IpAddr,
    ip_verified: bool,
    active: usize,
    threshold: usize,
    may_retry: bool,
) -> bool {
    !is_virtual_relay_ip(peer_ip) && !ip_verified && active >= threshold && may_retry
}

fn should_record_verified_ip(auth: &PeerAuth, peer_ip: IpAddr) -> bool {
    matches!(auth, PeerAuth::Pinned) && !is_virtual_relay_ip(peer_ip)
}

struct OwnedInFlightGuard(Arc<AtomicUsize>);

impl Drop for OwnedInFlightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct P2pServer {
    endpoint: Endpoint,
    stun_mux: P2pStunMuxHandle,
    retry_in_flight_threshold: Arc<AtomicUsize>,
    accepted_rx: AsyncMutex<mpsc::Receiver<Result<AcceptedPeer, TransportError>>>,
    acceptor_task: JoinHandle<()>,
}

impl Drop for P2pServer {
    fn drop(&mut self) {
        self.acceptor_task.abort();
    }
}

impl P2pServer {
    pub fn bind(
        bind_addr: SocketAddr,
        identity: &MlDsa87Identity,
        trust_policy: TrustPolicy,
    ) -> Result<Self, TransportError> {
        let (cert, key) = identity
            .generate_self_signed_cert("cnime-pc")
            .map_err(|e| TransportError::Crypto(e.to_string()))?;
        let policy_for_server = trust_policy.clone();
        let is_dynamic_server = matches!(trust_policy, TrustPolicy::DynamicServer(_));
        let quarantine_pending: QuarantinePendingReservations = Arc::new(Mutex::new(Vec::new()));
        let provider = pqc_crypto_provider();
        let signing_key = provider
            .key_provider
            .load_private_key((*key).clone_key())
            .map_err(|e| TransportError::Crypto(e.to_string()))?;
        let resolver: Arc<dyn ResolvesServerCert> = Arc::new(CnsaAes256CertResolver(Arc::new(
            CertifiedKey::new(vec![cert], signing_key),
        )));
        let session_storage: Arc<dyn StoresServerSessions> = match &trust_policy {
            TrustPolicy::DynamicServer(state) => {
                PinnedOnlySessionStorage::new(Some(Arc::clone(state)))
            }
            _ => PinnedOnlySessionStorage::new(None),
        };
        let initial_suite = quic_initial_suite()?;
        let shared_transport_cfg = Arc::new(build_transport_config(None));

        let build_per_conn_server_cfg = {
            let provider = Arc::clone(&provider);
            let resolver = Arc::clone(&resolver);
            let session_storage = Arc::clone(&session_storage);
            let transport_cfg = Arc::clone(&shared_transport_cfg);
            let policy = trust_policy.clone();
            let pending = Arc::clone(&quarantine_pending);
            move |token: u64| -> Result<ServerConfig, TransportError> {
                let verifier = Arc::new(PinnedMlDsaClientVerifier {
                    policy: policy.clone(),
                    hints: Vec::new(),
                    quarantine_pending: Arc::clone(&pending),
                    reservation_token: token,
                });
                let mut tls_cfg = rustls::ServerConfig::builder_with_provider(Arc::clone(&provider))
                    .with_protocol_versions(&[&rustls::version::TLS13])
                    .map_err(|e| TransportError::Crypto(e.to_string()))?
                    .with_client_cert_verifier(verifier)
                    .with_cert_resolver(Arc::clone(&resolver));
                tls_cfg.ignore_client_order = true;
                tls_cfg.alpn_protocols = vec![CNIME_P2P_ALPN.to_vec()];
                tls_cfg.session_storage = Arc::clone(&session_storage);
                let quic_tls = QuicServerConfig::with_initial(Arc::new(tls_cfg), initial_suite)
                    .map_err(|e| TransportError::Crypto(e.to_string()))?;
                let mut cfg = ServerConfig::with_crypto(Arc::new(quic_tls));
                cfg.transport_config(Arc::clone(&transport_cfg));
                Ok(cfg)
            }
        };

        let mut server_cfg = build_per_conn_server_cfg(0)?;
        server_cfg.max_incoming(64);
        server_cfg.incoming_buffer_size(256 * 1024);
        server_cfg.incoming_buffer_size_total(4 * 1024 * 1024);

        let (mux_sock, stun_mux) =
            P2pStunMuxSocket::bind(bind_addr).map_err(|e| TransportError::Io(e.to_string()))?;
        let endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            Some(server_cfg),
            mux_sock,
            Arc::new(TokioRuntime),
        )
        .map_err(|e| TransportError::Io(e.to_string()))?;

        let retry_in_flight_threshold = Arc::new(AtomicUsize::new(DEFAULT_RETRY_IN_FLIGHT_THRESHOLD));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let verified_ips: Arc<Mutex<HashSet<IpAddr>>> = Arc::new(Mutex::new(HashSet::new()));
        let handshake_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_HANDSHAKES));
        let (accepted_tx, accepted_rx) = mpsc::channel(ACCEPTED_QUEUE_CAPACITY);

        let ep_bg = endpoint.clone();
        let retry_bg = Arc::clone(&retry_in_flight_threshold);
        let acceptor_task = tokio::spawn(async move {
            while let Some(incoming) = ep_bg.accept().await {
                let peer_ip = incoming.remote_address().ip();
                let is_relay = is_virtual_relay_ip(peer_ip);
                let ip_verified = !is_relay
                    && verified_ips
                        .lock()
                        .map(|set| set.contains(&peer_ip))
                        .unwrap_or(false);
                let active = in_flight.load(Ordering::Acquire);
                let threshold = retry_bg.load(Ordering::Acquire);
                if should_send_initial_retry(
                    peer_ip,
                    ip_verified,
                    active,
                    threshold,
                    incoming.may_retry(),
                ) {
                    let _ = incoming.retry();
                    continue;
                }
                let Ok(sem_permit) = Arc::clone(&handshake_sem).try_acquire_owned() else {
                    if !is_relay && incoming.may_retry() {
                        let _ = incoming.retry();
                    } else {
                        incoming.refuse();
                    }
                    continue;
                };
                in_flight.fetch_add(1, Ordering::AcqRel);
                let guard = OwnedInFlightGuard(Arc::clone(&in_flight));
                let policy = policy_for_server.clone();
                let verified_ref = Arc::clone(&verified_ips);
                let pending_ref = Arc::clone(&quarantine_pending);
                let tx = accepted_tx.clone();

                let per_conn_cfg = if is_dynamic_server {
                    let token = NEXT_QUARANTINE_TOKEN.fetch_add(1, Ordering::Relaxed);
                    match build_per_conn_server_cfg(token) {
                        Ok(cfg) => Some((token, Arc::new(cfg))),
                        Err(e) => {
                            let _ = accepted_tx.try_send(Err(e));
                            incoming.refuse();
                            continue;
                        }
                    }
                } else {
                    None
                };

                tokio::spawn(async move {
                    let _sem = sem_permit;
                    let _in_flight = guard;
                    let (reservation_token, pending_guard, connecting) = match per_conn_cfg {
                        Some((token, cfg)) => {
                            // RAII guard guarantees the pending quarantine reservation is released
                            // on handshake error, timeout, task abort, or early return.
                            let pending_guard = PendingQuarantineGuard {
                                pending: Arc::clone(&pending_ref),
                                token,
                            };
                            match incoming.accept_with(cfg) {
                                Ok(connecting) => (Some(token), Some(pending_guard), connecting),
                                Err(e) => {
                                    let _ = tx.try_send(Err(TransportError::Io(e.to_string())));
                                    return;
                                }
                            }
                        }
                        None => match incoming.accept() {
                            Ok(connecting) => (None, None, connecting),
                            Err(e) => {
                                let _ = tx.try_send(Err(TransportError::Io(e.to_string())));
                                return;
                            }
                        },
                    };
                    let conn = match tokio::time::timeout(HANDSHAKE_TIMEOUT, connecting).await {
                        Ok(Ok(conn)) => conn,
                        Ok(Err(e)) => {
                            let _ = tx.try_send(Err(TransportError::Io(e.to_string())));
                            return;
                        }
                        Err(_) => {
                            let _ = tx.try_send(Err(TransportError::Io(
                                "QUIC handshake timed out".to_owned(),
                            )));
                            return;
                        }
                    };
                    if let Err(e) = verify_connection_pqc_invariants(&conn) {
                        conn.close(0u32.into(), b"pqc-invariant-failed");
                        let _ = tx.try_send(Err(e));
                        return;
                    }
                    let peer_pubkey = match extract_peer_mldsa87_pubkey(&conn) {
                        Ok(pk) => pk,
                        Err(e) => {
                            conn.close(0u32.into(), b"bad-peer-cert");
                            let _ = tx.try_send(Err(e));
                            return;
                        }
                    };

                    let auth = match &policy {
                        TrustPolicy::DynamicServer(state) => {
                            let mut guard = match state.lock() {
                                Ok(g) => g,
                                Err(_) => {
                                    conn.close(0u32.into(), b"trust-state-poisoned");
                                    return;
                                }
                            };
                            // Release our pending reservation atomically under `state` -> `pending`
                            // lock order before evaluating/incrementing `active_quarantined`.
                            if let Some(tok) = reservation_token {
                                if let Ok(mut pending) = pending_ref.lock() {
                                    if let Some(pos) = pending.iter().position(|(t, _)| *t == tok) {
                                        pending.swap_remove(pos);
                                    }
                                }
                            }
                            if guard.pinned_pubkeys.iter().any(|k| k == &peer_pubkey) {
                                drop(guard);
                                drop(pending_guard);
                                PeerAuth::Pinned
                            } else {
                                let now = Instant::now();
                                let permit_nonce = match guard.active_pairing.as_mut() {
                                    Some(win) if win.expires_at > now => {
                                        if win.active_quarantined >= MAX_QUARANTINED_CONNECTIONS {
                                            None
                                        } else {
                                            win.active_quarantined += 1;
                                            Some(win.nonce)
                                        }
                                    }
                                    Some(_) => {
                                        guard.active_pairing = None;
                                        None
                                    }
                                    None => None,
                                };
                                drop(guard);
                                drop(pending_guard);
                                if let Some(nonce) = permit_nonce {
                                    PeerAuth::Quarantined {
                                        nonce,
                                        permit: QuarantinePermit {
                                            state: Arc::clone(state),
                                            nonce,
                                        },
                                    }
                                } else {
                                    conn.close(0u32.into(), b"pairing-closed");
                                    return;
                                }
                            }
                        }
                        _ => PeerAuth::Pinned,
                    };

                    if should_record_verified_ip(&auth, peer_ip)
                        && let Ok(mut set) = verified_ref.lock()
                    {
                        if set.len() >= MAX_VERIFIED_PEER_IPS {
                            set.clear();
                        }
                        set.insert(peer_ip);
                    }
                    let _ = tx
                        .send(Ok(AcceptedPeer {
                            conn,
                            peer_pubkey,
                            auth,
                        }))
                        .await;
                });
            }
        });

        Ok(Self {
            endpoint,
            stun_mux,
            retry_in_flight_threshold,
            accepted_rx: AsyncMutex::new(accepted_rx),
            acceptor_task,
        })
    }

    #[must_use]
    pub fn stun_mux(&self) -> &P2pStunMuxHandle {
        &self.stun_mux
    }

    pub fn set_retry_threshold(&mut self, threshold: usize) {
        self.retry_in_flight_threshold
            .store(threshold, Ordering::Release);
    }

    pub fn local_addr(&self) -> Result<SocketAddr, TransportError> {
        self.endpoint
            .local_addr()
            .map_err(|e| TransportError::Io(e.to_string()))
    }

    pub async fn accept(&self) -> Result<Option<Connection>, TransportError> {
        loop {
            let Some(peer) = self.accept_classified().await? else {
                return Ok(None);
            };
            match peer.auth {
                PeerAuth::Pinned => return Ok(Some(peer.conn)),
                PeerAuth::Quarantined { permit, .. } => {
                    drop(permit);
                    peer.conn.close(0u32.into(), b"pairing-not-accepted-here");
                }
            }
        }
    }

    /// Cancel-safe non-blocking receive of the next authenticated QUIC connection completed by
    /// the concurrent background handshake dispatcher.
    pub async fn accept_classified(&self) -> Result<Option<AcceptedPeer>, TransportError> {
        let mut rx = self.accepted_rx.lock().await;
        match rx.recv().await {
            Some(Ok(peer)) => Ok(Some(peer)),
            Some(Err(err)) => Err(err),
            None => Ok(None),
        }
    }

    pub fn close(&self) {
        self.endpoint.close(0u32.into(), b"shutdown");
    }
}

pub struct P2pClient {
    endpoint: Endpoint,
    stun_mux: P2pStunMuxHandle,
    pinned_sni: Option<String>,
}

impl P2pClient {
    pub fn new(
        bind_addr: SocketAddr,
        identity: &MlDsa87Identity,
        trust_policy: TrustPolicy,
    ) -> Result<Self, TransportError> {
        let (cert, key) = identity
            .generate_self_signed_cert("cnime-client")
            .map_err(|e| TransportError::Crypto(e.to_string()))?;
        let (pinned_sni, allow_resumption) = match &trust_policy {
            TrustPolicy::PinnedPubkeys(keys) if keys.len() == 1 => (
                Some(format!(
                    "pc-{}.cnime.invalid",
                    encode_hex(&sha384_bytes(&keys[0])[..8])
                )),
                true,
            ),
            TrustPolicy::PairingFingerprint {
                expected_sha384, ..
            } => (
                Some(format!(
                    "pair-{}.cnime.invalid",
                    encode_hex(&expected_sha384[..8])
                )),
                false,
            ),
            TrustPolicy::DynamicServer(_) => (None, false),
            _ => (None, true),
        };
        let verifier = Arc::new(PinnedMlDsaServerVerifier {
            policy: trust_policy,
        });
        let mut tls_cfg = rustls::ClientConfig::builder_with_provider(pqc_client_crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|e| TransportError::Crypto(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_client_auth_cert(vec![cert], (*key).clone_key())
            .map_err(|e| TransportError::Crypto(e.to_string()))?;
        tls_cfg.alpn_protocols = vec![CNIME_P2P_ALPN.to_vec()];
        tls_cfg.resumption = if allow_resumption {
            Resumption::in_memory_sessions(32)
        } else {
            Resumption::disabled()
        };

        let quic_tls = QuicClientConfig::with_initial(Arc::new(tls_cfg), quic_initial_suite()?)
            .map_err(|e| TransportError::Crypto(e.to_string()))?;
        let mut client_cfg = ClientConfig::new(Arc::new(quic_tls));
        client_cfg.transport_config(Arc::new(build_transport_config(Some(
            DEFAULT_CLIENT_KEEP_ALIVE,
        ))));

        let (mux_sock, stun_mux) =
            P2pStunMuxSocket::bind(bind_addr).map_err(|e| TransportError::Io(e.to_string()))?;
        let mut endpoint = Endpoint::new_with_abstract_socket(
            EndpointConfig::default(),
            None,
            mux_sock,
            Arc::new(TokioRuntime),
        )
        .map_err(|e| TransportError::Io(e.to_string()))?;
        endpoint.set_default_client_config(client_cfg);
        Ok(Self {
            endpoint,
            stun_mux,
            pinned_sni,
        })
    }

    #[must_use]
    pub fn stun_mux(&self) -> &P2pStunMuxHandle {
        &self.stun_mux
    }

    pub async fn connect(&self, server_addr: SocketAddr) -> Result<Connection, TransportError> {
        let sni = self.pinned_sni.clone().unwrap_or_else(|| {
            format!(
                "peer-{}.cnime.invalid",
                encode_hex(&sha384_bytes(server_addr.to_string().as_bytes())[..8])
            )
        });
        let connecting = self
            .endpoint
            .connect(server_addr, &sni)
            .map_err(|e| TransportError::Io(e.to_string()))?;
        let conn = connecting
            .await
            .map_err(|e| TransportError::Io(e.to_string()))?;
        verify_connection_pqc_invariants(&conn)?;
        Ok(conn)
    }

    pub fn close(&self) {
        self.endpoint.close(0u32.into(), b"close");
    }
}

pub fn extract_peer_mldsa87_pubkey(
    conn: &Connection,
) -> Result<[u8; MLDSA87_PUBKEY_BYTES], TransportError> {
    let certs = conn
        .peer_identity()
        .and_then(|id| id.downcast::<Vec<CertificateDer<'static>>>().ok())
        .ok_or_else(|| TransportError::HandshakeMismatch("missing peer certificate".to_owned()))?;
    let leaf = certs
        .first()
        .ok_or_else(|| TransportError::HandshakeMismatch("empty peer cert chain".to_owned()))?;
    extract_mldsa87_pubkey_from_cert(leaf.as_ref())
        .map_err(|_| TransportError::HandshakeMismatch("peer cert is not ML-DSA-87".to_owned()))
}

pub fn verify_connection_pqc_invariants(conn: &Connection) -> Result<(), TransportError> {
    let data = conn
        .handshake_data()
        .and_then(|d| d.downcast::<HandshakeData>().ok())
        .ok_or_else(|| TransportError::HandshakeMismatch("missing handshake data".to_owned()))?;
    if data.protocol.as_deref() != Some(CNIME_P2P_ALPN) {
        return Err(TransportError::HandshakeMismatch(
            "unexpected ALPN".to_owned(),
        ));
    }
    let _ = extract_peer_mldsa87_pubkey(conn)?;
    Ok(())
}

pub fn send_cnip_datagram(conn: &Connection, frame: &Frame) -> Result<(), TransportError> {
    let encoded = frame
        .encode()
        .map_err(|e| TransportError::Protocol(e.to_string()))?;
    if encoded.len() > MAX_DATAGRAM_FRAME_BYTES {
        return Err(TransportError::FrameTooLarge {
            len: encoded.len(),
            max: MAX_DATAGRAM_FRAME_BYTES,
        });
    }
    if conn.max_datagram_size().is_none() {
        return Err(TransportError::DatagramsUnsupported);
    }
    conn.send_datagram(Bytes::from(encoded))
        .map_err(|e| TransportError::Io(e.to_string()))
}

pub async fn recv_cnip_datagram(conn: &Connection) -> Result<Frame, TransportError> {
    let raw = conn
        .read_datagram()
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    if raw.len() < HEADER_BYTES {
        return Err(TransportError::Protocol(
            "truncated CNIP datagram frame".to_owned(),
        ));
    }
    let header = FrameHeader::decode(&raw[..HEADER_BYTES])
        .map_err(|e| TransportError::Protocol(e.to_string()))?;
    let payload = raw[HEADER_BYTES..].to_vec();
    if usize::try_from(header.payload_len).ok() != Some(payload.len()) {
        return Err(TransportError::Protocol(
            "CNIP datagram payload length mismatch".to_owned(),
        ));
    }
    Ok(Frame { header, payload })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncEnvelope {
    pub kind: String,
    pub revision: u64,
    pub body: String,
}

pub async fn send_sync_json(conn: &Connection, env: &SyncEnvelope) -> Result<(), TransportError> {
    let bytes = serde_json::to_vec(env).map_err(|e| TransportError::Protocol(e.to_string()))?;
    if bytes.is_empty() || bytes.len() > MAX_SYNC_JSON_BYTES {
        return Err(TransportError::Protocol(
            "sync message size out of bounds".to_owned(),
        ));
    }
    let (mut send, _recv) = conn
        .open_bi()
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    let len_bytes = (bytes.len() as u32).to_be_bytes();
    send.write_all(&len_bytes)
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    send.write_all(&bytes)
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    send.finish()
        .map_err(|e| TransportError::Io(e.to_string()))?;
    Ok(())
}

pub async fn recv_sync_json(conn: &Connection) -> Result<SyncEnvelope, TransportError> {
    let (_send, mut recv) = conn
        .accept_bi()
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    let mut len_buf = [0_u8; 4];
    recv.read_exact(&mut len_buf)
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_SYNC_JSON_BYTES {
        return Err(TransportError::Protocol("sync message too large".to_owned()));
    }
    let mut body = Vec::with_capacity(len.min(64 * 1024));
    let mut remaining = len;
    let mut chunk = [0_u8; 8192];
    while remaining > 0 {
        let want = remaining.min(chunk.len());
        recv.read_exact(&mut chunk[..want])
            .await
            .map_err(|e| TransportError::Io(e.to_string()))?;
        body.extend_from_slice(&chunk[..want]);
        remaining -= want;
    }
    serde_json::from_slice(&body).map_err(|e| TransportError::Protocol(e.to_string()))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbePingV1 {
    pub client_ts_us: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbePongV1 {
    pub client_ts_us: u64,
    pub device_name: String,
    pub infer_benchmark_ms: u32,
    pub on_ac_power: bool,
    #[serde(default = "default_true")]
    pub has_neural: bool,
    #[serde(default)]
    pub clipboard_sync_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_rank_candidate_chars: Option<u8>,
}

const fn default_true() -> bool {
    true
}

/// Sends a lightweight `probe.ping.v1` envelope over a BiDi stream and measures real end-to-end
/// QUIC RTT (in ms) together with the peer's live compute telemetry (`ProbePongV1`).
pub async fn probe_peer_rtt(
    conn: &Connection,
    timeout: Duration,
) -> Result<(u32, ProbePongV1), TransportError> {
    let client_ts_us = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX));
    let ping_body = serde_json::to_string(&ProbePingV1 { client_ts_us })
        .map_err(|e| TransportError::Protocol(e.to_string()))?;
    let env = SyncEnvelope {
        kind: PROBE_PING_KIND.to_owned(),
        revision: 1,
        body: ping_body,
    };
    let started = Instant::now();
    let res = tokio::time::timeout(timeout, async move {
        let (mut send, mut recv) = conn
            .open_bi()
            .await
            .map_err(|e| TransportError::Io(e.to_string()))?;
        write_envelope_frame_with_limit(&mut send, &env, MAX_PROBE_ENVELOPE_BYTES)
            .await
            .map_err(|e| TransportError::Protocol(e.to_string()))?;
        let _ = send.finish();
        let reply = read_envelope_frame(&mut recv, MAX_PROBE_ENVELOPE_BYTES)
            .await
            .map_err(|e| TransportError::Protocol(e.to_string()))?;
        if reply.kind != PROBE_PONG_KIND {
            return Err(TransportError::Protocol(format!(
                "unexpected probe reply kind: {}",
                reply.kind
            )));
        }
        let pong: ProbePongV1 = serde_json::from_str(&reply.body)
            .map_err(|e| TransportError::Protocol(e.to_string()))?;
        Ok(pong)
    })
    .await
    .map_err(|_| TransportError::Io("probe.ping.v1 timed out".to_owned()))??;
    let rtt_ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(u32::MAX);
    Ok((rtt_ms, res))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardSyncItemV1 {
    pub item_id: String,
    pub origin_device_id_hex: String,
    pub origin_device_name: String,
    pub created_unix_ms: u64,
    pub sha384_hex: String,
    pub text: String,
}

impl ClipboardSyncItemV1 {
    pub fn new(
        item_id: String,
        origin_device_id_hex: String,
        origin_device_name: String,
        created_unix_ms: u64,
        text: String,
    ) -> Result<Self, TransportError> {
        if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return Err(TransportError::Protocol(
                "clipboard text must be 1..=65536 UTF-8 bytes".to_owned(),
            ));
        }
        let clean_name = sanitize_device_name(&origin_device_name)
            .unwrap_or_else(|_| "Peer".to_owned());
        let sha384_hex = encode_hex(&sha384_bytes(text.as_bytes()));
        let item = Self {
            item_id,
            origin_device_id_hex,
            origin_device_name: clean_name,
            created_unix_ms,
            sha384_hex,
            text,
        };
        item.validate()?;
        Ok(item)
    }

    pub fn validate(&self) -> Result<(), TransportError> {
        if self.item_id.is_empty() || self.item_id.len() > 64 {
            return Err(TransportError::Protocol("invalid clipboard item_id".to_owned()));
        }
        if self.origin_device_id_hex.len() > 64 {
            return Err(TransportError::Protocol("invalid clipboard origin_device_id_hex".to_owned()));
        }
        let name_len = self.origin_device_name.chars().count();
        if !(1..=64).contains(&name_len) {
            return Err(TransportError::Protocol(
                "invalid clipboard origin_device_name length".to_owned(),
            ));
        }
        match sanitize_device_name(&self.origin_device_name) {
            Ok(cleaned) if cleaned == self.origin_device_name => {}
            _ => {
                return Err(TransportError::Protocol(
                    "invalid clipboard origin_device_name characters".to_owned(),
                ));
            }
        }
        if self.text.is_empty() || self.text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return Err(TransportError::Protocol(
                "clipboard text exceeds 64 KiB or is empty".to_owned(),
            ));
        }
        let expected = encode_hex(&sha384_bytes(self.text.as_bytes()));
        if !self.sha384_hex.eq_ignore_ascii_case(&expected) {
            return Err(TransportError::Protocol("clipboard sha384 mismatch".to_owned()));
        }
        Ok(())
    }

    pub fn zeroize_text(&mut self) {
        self.text.zeroize();
        self.sha384_hex.zeroize();
    }
}

impl Drop for ClipboardSyncItemV1 {
    fn drop(&mut self) {
        self.zeroize_text();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardSyncLatestReqV1 {
    #[serde(default)]
    pub last_seen_sha384_hex: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardSyncAckV1 {
    pub accepted: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_value_pubkey_extractor_matches_real_rcgen_mldsa87_cert() {
        let id = MlDsa87Identity::generate().unwrap();
        let (cert, _) = id.generate_self_signed_cert("cnime-client").unwrap();
        // Simulate rustls ServerSessionValue embedding the raw leaf DER cert bytes.
        let mut fake_ssv = vec![0x00, 0x03, 0x04, 0x13, 0x02];
        fake_ssv.extend_from_slice(cert.as_ref());
        fake_ssv.extend_from_slice(&[0x00, 0x01, 0x02]);
        assert_eq!(
            extract_mldsa87_pubkey_from_session_value(&fake_ssv),
            Some(id.public_key_array())
        );
    }

    #[test]
    fn secp384r1_mlkem1024_kx_matches_draft_and_forbids_classical_downgrade() {
        assert_eq!(SECP384R1_MLKEM1024.name(), SECP384R1_MLKEM1024_GROUP);
        assert!(SECP384R1_MLKEM1024.usable_for_version(ProtocolVersion::TLSv1_3));
        assert!(!SECP384R1_MLKEM1024.usable_for_version(ProtocolVersion::TLSv1_2));

        let client = SECP384R1_MLKEM1024.start().expect("client start");
        assert_eq!(
            client.pub_key().len(),
            SECP384R1_PUBKEY_LEN + MLKEM1024_CLIENT_SHARE_LEN
        );
        assert!(
            client.hybrid_component().is_none(),
            "classical downgrade component must be disabled"
        );
        let server = SECP384R1_MLKEM1024
            .start_and_complete(client.pub_key())
            .expect("server complete");
        assert_eq!(
            server.pub_key.len(),
            SECP384R1_PUBKEY_LEN + MLKEM1024_SERVER_SHARE_LEN
        );
        assert_eq!(server.secret.secret_bytes().len(), 48 + 32);
        let client_secret = client
            .complete(&server.pub_key)
            .expect("client complete");
        assert_eq!(client_secret.secret_bytes(), server.secret.secret_bytes());

        // Truncated or classical-only share must be rejected.
        assert!(SECP384R1_MLKEM1024.start_and_complete(&[0x04; 97]).is_err());
    }

    #[test]
    fn session_storage_evicts_expired_tickets_after_max_age() {
        let store = PinnedOnlySessionStorage::with_max_age(None, Duration::from_millis(30));
        assert!(store.put(b"k1".to_vec(), b"v1".to_vec()));
        assert_eq!(store.get(b"k1"), Some(b"v1".to_vec()));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(store.get(b"k1"), None);
        assert_eq!(store.take(b"k1"), None);
    }

    #[test]
    fn clipboard_sync_item_validates_bounds_and_sha384() {
        let mut item = ClipboardSyncItemV1::new(
            "id-1".to_owned(),
            "0123456789abcdef0123456789abcdef".to_owned(),
            "Sam-Win11".to_owned(),
            1_765_091_234_567,
            "hello 剪贴板".to_owned(),
        )
        .expect("valid clipboard item");
        assert!(item.validate().is_ok());

        let mut tampered = item.clone();
        tampered.text.push('!');
        assert!(tampered.validate().is_err());

        let oversized = "a".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1);
        assert!(ClipboardSyncItemV1::new(
            "id-2".to_owned(),
            "01".to_owned(),
            "PC".to_owned(),
            1,
            oversized,
        )
        .is_err());

        item.zeroize_text();
        assert!(item.text.is_empty());
    }

    #[test]
    fn session_value_pubkey_extractor_rejects_decoy_dual_oid_patterns() {
        let mut blob = Vec::new();
        blob.extend_from_slice(MLDSA87_OID_TLV);
        blob.extend_from_slice(MLDSA87_SPKI_BITSTR_HDR);
        blob.extend_from_slice(&[0x11_u8; MLDSA87_PUBKEY_BYTES]);
        assert_eq!(
            extract_mldsa87_pubkey_from_session_value(&blob),
            Some([0x11_u8; MLDSA87_PUBKEY_BYTES])
        );

        // Appending a second distinct OID+BitString key (e.g. decoy in Subject + real SPKI)
        // must fail closed with None.
        blob.extend_from_slice(MLDSA87_OID_TLV);
        blob.extend_from_slice(MLDSA87_SPKI_BITSTR_HDR);
        blob.extend_from_slice(&[0x22_u8; MLDSA87_PUBKEY_BYTES]);
        assert_eq!(extract_mldsa87_pubkey_from_session_value(&blob), None);
    }

    #[test]
    fn session_storage_evicts_oldest_instead_of_clearing_all() {
        let store = PinnedOnlySessionStorage::with_max_age(None, Duration::from_secs(60));
        assert!(store.put(b"oldest".to_vec(), b"v-oldest".to_vec()));
        std::thread::sleep(Duration::from_millis(5));
        for i in 1..128_u32 {
            let k = format!("k-{i}").into_bytes();
            let v = format!("v-{i}").into_bytes();
            assert!(store.put(k, v));
        }
        assert_eq!(store.issued_at.lock().unwrap().len(), 128);
        // Adding entry #129 must evict only `oldest`, preserving newer entries like `k-127`.
        assert!(store.put(b"k-129".to_vec(), b"v-129".to_vec()));
        let map = store.issued_at.lock().unwrap();
        assert_eq!(map.len(), 128);
        assert!(!map.contains_key(b"oldest".as_slice()));
        assert!(map.contains_key(b"k-127".as_slice()));
        assert!(map.contains_key(b"k-129".as_slice()));
    }

    #[test]
    fn clipboard_validate_rejects_bidi_control_and_overlong_origin_device_name() {
        let mut item = ClipboardSyncItemV1::new(
            "id-name".to_owned(),
            "01".to_owned(),
            "ValidPC".to_owned(),
            1,
            "ok".to_owned(),
        )
        .unwrap();
        item.origin_device_name = "PC\u{202E}evil".to_owned();
        assert!(item.validate().is_err());
        item.origin_device_name = "PC\x07bell".to_owned();
        assert!(item.validate().is_err());
        item.origin_device_name = "a".repeat(65);
        assert!(item.validate().is_err());
        item.origin_device_name = String::new();
        assert!(item.validate().is_err());
        item.origin_device_name = " PC ".to_owned();
        assert!(item.validate().is_err());
    }

    #[test]
    fn pending_quarantine_guard_blocks_duplicate_tokens_and_releases_on_drop() {
        let state = Arc::new(Mutex::new(ServerTrustState {
            pinned_pubkeys: Vec::new(),
            active_pairing: Some(PairingWindow {
                nonce: [0x33; PAIRING_NONCE_BYTES],
                expires_at: Instant::now() + Duration::from_secs(30),
                active_quarantined: 0,
            }),
        }));
        let id = MlDsa87Identity::generate().unwrap();
        let (cert, _) = id.generate_self_signed_cert("cnime-client").unwrap();
        let policy = TrustPolicy::DynamicServer(state);
        let pending: QuarantinePendingReservations = Arc::new(Mutex::new(Vec::new()));

        // Two distinct connection tokens with the SAME cert fill MAX_QUARANTINED_CONNECTIONS (2).
        let g1 = PendingQuarantineGuard {
            pending: Arc::clone(&pending),
            token: 1,
        };
        assert!(policy.verify_peer_cert(cert.as_ref(), Some((&pending, 1))).is_ok());
        let g2 = PendingQuarantineGuard {
            pending: Arc::clone(&pending),
            token: 2,
        };
        assert!(policy.verify_peer_cert(cert.as_ref(), Some((&pending, 2))).is_ok());
        // 3rd connection presenting the exact same certificate MUST be rejected!
        assert!(policy.verify_peer_cert(cert.as_ref(), Some((&pending, 3))).is_err());
        // Dropping one guard releases its slot so a new token can proceed.
        drop(g1);
        let g3 = PendingQuarantineGuard {
            pending: Arc::clone(&pending),
            token: 3,
        };
        assert!(policy.verify_peer_cert(cert.as_ref(), Some((&pending, 3))).is_ok());
        drop(g2);
        drop(g3);
        assert!(pending.lock().unwrap().is_empty());
    }

    #[test]
    fn transport_keep_alive_and_virtual_relay_skip_verified_and_retry() {
        use std::net::Ipv4Addr;

        let client_cfg = build_transport_config(Some(DEFAULT_CLIENT_KEEP_ALIVE));
        let server_cfg = build_transport_config(None);
        assert_eq!(DEFAULT_CLIENT_KEEP_ALIVE, Duration::from_secs(12));
        let client_dbg = format!("{client_cfg:?}");
        let server_dbg = format!("{server_cfg:?}");
        assert!(
            client_dbg.contains("keep_alive_interval: Some(12s)"),
            "unexpected client transport debug: {client_dbg}"
        );
        assert!(
            server_dbg.contains("keep_alive_interval: None"),
            "unexpected server transport debug: {server_dbg}"
        );

        let relay_v4 = IpAddr::V4(Ipv4Addr::new(198, 18, 0, 1));
        let relay_v6_mapped = IpAddr::V6(Ipv4Addr::new(198, 19, 2, 3).to_ipv6_mapped());
        let lan_v4 = IpAddr::V4(Ipv4Addr::new(192, 168, 50, 213));

        assert!(!should_send_initial_retry(relay_v4, false, 100, 0, true));
        assert!(!should_send_initial_retry(relay_v6_mapped, false, 100, 0, true));
        assert!(should_send_initial_retry(lan_v4, false, 1, 0, true));
        assert!(!should_send_initial_retry(lan_v4, true, 1, 0, true));

        assert!(!should_record_verified_ip(&PeerAuth::Pinned, relay_v4));
        assert!(!should_record_verified_ip(&PeerAuth::Pinned, relay_v6_mapped));
        assert!(should_record_verified_ip(&PeerAuth::Pinned, lan_v4));
    }

    #[test]
    fn probe_pong_v1_max_rank_candidate_chars_backward_compatible_json() {
        let legacy_json = r#"{"client_ts_us":42,"device_name":"OldPC","infer_benchmark_ms":6,"on_ac_power":true,"has_neural":true,"clipboard_sync_enabled":false}"#;
        let legacy: ProbePongV1 = serde_json::from_str(legacy_json).expect("legacy json");
        assert_eq!(legacy.max_rank_candidate_chars, None);

        let serialized_none = serde_json::to_string(&legacy).expect("serialize none");
        assert!(
            !serialized_none.contains("max_rank_candidate_chars"),
            "None must be omitted for legacy wire compatibility: {serialized_none}"
        );

        let modern = ProbePongV1 {
            max_rank_candidate_chars: Some(12),
            ..legacy
        };
        let serialized_modern = serde_json::to_string(&modern).expect("serialize modern");
        assert!(serialized_modern.contains(r#""max_rank_candidate_chars":12"#));
        let roundtrip: ProbePongV1 = serde_json::from_str(&serialized_modern).expect("roundtrip");
        assert_eq!(roundtrip.max_rank_candidate_chars, Some(12));
    }
}
