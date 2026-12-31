#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Display, Formatter};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use bytes::Bytes;
use ime_ipc_protocol::{Frame, FrameHeader, HEADER_BYTES};
use quinn::crypto::rustls::{HandshakeData, QuicClientConfig, QuicServerConfig};
use quinn::{
    AckFrequencyConfig, ClientConfig, Connection, Endpoint, EndpointConfig, IdleTimeout,
    ServerConfig, TokioRuntime, TransportConfig,
};
use rustls::client::{ClientSessionMemoryCache, ClientSessionStore, Resumption};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{
    ClientHello, ResolvesServerCert, ServerSessionMemoryCache, StoresServerSessions,
};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, CipherSuite, DigitallySignedStruct, DistinguishedName, Error as TlsError,
    NamedGroup, SignatureScheme,
};
pub use sdr_crypto::{
    AppAlpnNamespace, ClassicFastPolicy, CryptoProfileId, MultiProfileServerOptions,
    PairedPeerRecord, PeerPublicKey, UnifiedTrustState,
};
pub use sdr_fec::{AdaptiveFecController, FecGroupAssembler, FecTier, SmallBurstFecSender};
pub use sdr_quic::{SdrEndpointRole, SdrPeerConnectionTracker, SdrTransportProfile};
pub use sdr_wire::{
    APP_HEADER_BYTES, APP_HEADER_VERSION_V1, APP_HEADER_WORDS_V1, ChannelKind,
    EPOCH_ANCHOR_CHALLENGE_MAGIC, EPOCH_ANCHOR_HANDSHAKE_BYTES, EPOCH_ANCHOR_RESPONSE_MAGIC,
    EpochAnchorChallengeV1, EpochAnchorResponseV1, FLAG_END_OF_FRAME, FLAG_FEC_ENABLED,
    SdrAppFrameHeaderV1,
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
use crate::protocol::{
    APP_ERR_HYBRID_SUBKEY_UNKNOWN, CNIME_NET_PROTOCOL_VERSION, ImeBurstInnerHeaderV1,
    MAX_SDR_IME_BURST_CNIP_BYTES, SdrWireMode,
};
use crate::stun_mux::{P2pStunMuxHandle, P2pStunMuxSocket, is_virtual_relay_ip};

pub const CNIME_P2P_ALPN: &[u8] = b"cnime-p2p/2";
/// Fixed neutral SNI sent in TLS 1.3 ClientHello to eliminate device-fingerprint tracking on wire.
pub const CNIME_P2P_NEUTRAL_SNI: &str = "p2p.cnime.invalid";
/// IPv6-safe QUIC UDP payload / MTU cap (`1200 B` so Tier-3.5 `CNUR` 22B header stays <= 1232 B).
pub const CNIME_QUIC_MTU_BYTES: u16 = 1200;
/// QUIC CRYPTO_ERROR for TLS 1.3 alert `no_application_protocol` (`0x0100 + 120 = 0x0178`).
pub const QUIC_ALPN_MISMATCH_ERROR_CODE: u64 = 0x0178;
pub const MAX_DATAGRAM_FRAME_BYTES: usize = 1100;
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_CLIENT_KEEP_ALIVE: Duration = Duration::from_secs(12);
pub const DEFAULT_RETRY_IN_FLIGHT_THRESHOLD: usize = 8;
pub const MAX_QUARANTINED_CONNECTIONS: usize = 2;
/// Maximum lifetime of a TLS 1.3 resumption ticket (12h forward-secrecy rotation per spec 02 §1.3).
pub const MAX_SESSION_TICKET_AGE: Duration = sdr_crypto::MAX_SESSION_TICKET_AGE;
/// IANA code point for `SecP384r1MLKEM1024` (`0x11ED`, delegated to `sdr-crypto`).
pub const SECP384R1_MLKEM1024_GROUP: NamedGroup = sdr_crypto::SECP384R1_MLKEM1024_GROUP;
pub use sdr_crypto::SECP384R1_MLKEM1024;
pub const PROBE_PING_KIND: &str = "probe.ping.v1";
pub const PROBE_PONG_KIND: &str = "probe.pong.v1";
pub const MAX_PROBE_ENVELOPE_BYTES: usize = 4 * 1024;
pub const PATH_PROMOTE_KIND: &str = "path.promote.v2";
pub const PATH_PROMOTE_ACK_KIND: &str = "path.promote_ack.v2";
pub const MAX_PATH_PROMOTE_ENVELOPE_BYTES: usize = 1024;
pub const CLIPBOARD_SYNC_KIND: &str = "sync.clipboard.v1";
pub const CLIPBOARD_LATEST_KIND: &str = "sync.clipboard.latest.v1";
pub const CLIPBOARD_ACK_KIND: &str = "sync.clipboard.ack.v1";
pub const CLIPBOARD_DISABLED_KIND: &str = "sync.clipboard.disabled.v1";
pub const CLIPBOARD_EMPTY_KIND: &str = "sync.clipboard.empty.v1";
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_CLIPBOARD_ENVELOPE_BYTES: usize = 128 * 1024;
pub const CLIPBOARD_RECENT_TTL: Duration = Duration::from_secs(5 * 60);
#[cfg(test)]
const SECP384R1_PUBKEY_LEN: usize = 97;
#[cfg(test)]
const MLKEM1024_CLIENT_SHARE_LEN: usize = 1568;
#[cfg(test)]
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
    ProtocolVersionMismatch { local: u16, remote: Option<u16> },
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
            Self::ProtocolVersionMismatch { local, remote } => match remote {
                Some(r) => write!(
                    f,
                    "protocol version mismatch (local v{local}, remote v{r})"
                ),
                None => write!(
                    f,
                    "protocol version mismatch (local v{local}, peer requires matching v{local})"
                ),
            },
            Self::FrameTooLarge { len, max } => {
                write!(f, "datagram frame length {len} exceeds max {max}")
            }
            Self::DatagramsUnsupported => write!(f, "peer does not support QUIC datagrams"),
            Self::HandshakeMismatch(m) => write!(f, "PQC handshake invariant mismatch: {m}"),
        }
    }
}

/// Returns `true` when a `quinn::ConnectionError` represents a TLS 1.3 ALPN mismatch
/// (`no_application_protocol`, QUIC `CRYPTO_ERROR` `0x0178`) on either the rejecting local
/// endpoint (`TransportError`) or the remote peer receiving `CONNECTION_CLOSE` (`ConnectionClosed`).
#[must_use]
pub fn is_quic_alpn_mismatch(err: &quinn::ConnectionError) -> bool {
    match err {
        quinn::ConnectionError::TransportError(e) => {
            u64::from(e.code) == QUIC_ALPN_MISMATCH_ERROR_CODE
        }
        quinn::ConnectionError::ConnectionClosed(f) => {
            u64::from(f.error_code) == QUIC_ALPN_MISMATCH_ERROR_CODE
        }
        _ => false,
    }
}

/// Returns `true` when `err` indicates a `HybridBalanced` subkey or ALPN rejection (`190 §4.2(1)`,
/// `RT190-R3-01`), covering ALL three `quinn 0.11` rejection variants:
/// 1. Peer-sent TLS Alert `ConnectionClosed` (`0x0100..=0x01FF`, e.g. `0x0130 unknown_ca`, `0x0178`);
/// 2. Locally detected TLS Alert `TransportError` (`0x0100..=0x01FF`);
/// 3. Server post-handshake unknown-subkey `ApplicationClosed(APP_ERR_HYBRID_SUBKEY_UNKNOWN)`.
#[must_use]
pub fn is_hybrid_subkey_rejection_error(err: &quinn::ConnectionError) -> bool {
    match err {
        quinn::ConnectionError::ConnectionClosed(f) => {
            (u64::from(f.error_code) & 0xFF00) == 0x0100
        }
        quinn::ConnectionError::TransportError(e) => (u64::from(e.code) & 0xFF00) == 0x0100,
        quinn::ConnectionError::ApplicationClosed(ac) => {
            u64::from(ac.error_code) == APP_ERR_HYBRID_SUBKEY_UNKNOWN
        }
        _ => false,
    }
}

impl std::error::Error for TransportError {}

#[must_use]
pub fn pqc_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    sdr_crypto::cnsa2_crypto_provider()
}

#[must_use]
fn pqc_client_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    sdr_crypto::cnsa2_client_crypto_provider()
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
    sdr_crypto::quic_initial_suite().map_err(|e| TransportError::Crypto(e.to_string()))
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

/// Path-tiered QUIC transport tuning profile.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TransportProfile {
    #[default]
    Lan,
    OverlayOrDirectWan,
    UdpRelay,
    WssRelay,
}

impl TransportProfile {
    #[must_use]
    pub const fn initial_rtt(self) -> Duration {
        match self {
            Self::Lan => Duration::from_millis(30),
            Self::OverlayOrDirectWan => Duration::from_millis(80),
            Self::UdpRelay => Duration::from_millis(100),
            Self::WssRelay => Duration::from_millis(120),
        }
    }

    #[must_use]
    pub const fn to_sdr_transport_profile(self) -> SdrTransportProfile {
        match self {
            Self::Lan => SdrTransportProfile::DirectLan,
            Self::OverlayOrDirectWan => SdrTransportProfile::DirectWanOrOverlay,
            Self::UdpRelay | Self::WssRelay => SdrTransportProfile::RelayCapped {
                leg_rate_cap_bps: 2 * 1024 * 1024,
                leg_burst_bytes: 512 * 1024,
            },
        }
    }
}

/// Builds a `mini-sdr` BBR (`SdrBbrController`) `TransportConfig` for the given role & profile
/// via `sdr_quic::build_transport_config_with_options`, preserving `CNUR_QUIC_MTU_BYTES (1200 B)`
/// initial/minimum MTU (`190 §3.1`, `§7 SDR-ADAPT-01/02`).
#[must_use]
pub fn build_sdr_transport_config(
    profile: TransportProfile,
    keep_alive: Option<Duration>,
    role: SdrEndpointRole,
    initial_rtt_override: Option<Duration>,
) -> (Arc<TransportConfig>, Option<Arc<sdr_quic::SdrBbrSharedState>>) {
    sdr_quic::build_transport_config_with_options(
        profile.to_sdr_transport_profile(),
        keep_alive,
        role,
        initial_rtt_override,
    )
}

fn build_endpoint_config() -> EndpointConfig {
    let mut cfg = EndpointConfig::default();
    let _ = cfg.max_udp_payload_size(CNIME_QUIC_MTU_BYTES);
    cfg
}

fn build_transport_config(keep_alive: Option<Duration>) -> TransportConfig {
    build_transport_config_for_profile(keep_alive, TransportProfile::Lan)
}

fn build_transport_config_for_profile(
    keep_alive: Option<Duration>,
    profile: TransportProfile,
) -> TransportConfig {
    let mut cfg = TransportConfig::default();
    if let Ok(timeout) = IdleTimeout::try_from(DEFAULT_IDLE_TIMEOUT) {
        cfg.max_idle_timeout(Some(timeout));
    }
    cfg.keep_alive_interval(keep_alive);
    cfg.initial_rtt(profile.initial_rtt());
    cfg.initial_mtu(CNIME_QUIC_MTU_BYTES);
    cfg.min_mtu(CNIME_QUIC_MTU_BYTES);
    cfg.mtu_discovery_config(None);
    let mut ack_cfg = AckFrequencyConfig::default();
    ack_cfg.ack_eliciting_threshold(0_u32.into());
    ack_cfg.max_ack_delay(Some(Duration::from_millis(5)));
    cfg.ack_frequency_config(Some(ack_cfg));
    cfg.max_concurrent_bidi_streams(16_u32.into());
    cfg.max_concurrent_uni_streams(8_u32.into());
    cfg.stream_receive_window((256 * 1024_u32).into());
    cfg.receive_window((4 * 1024 * 1024_u32).into());
    cfg.datagram_receive_buffer_size(Some(64 * 1024));
    cfg.datagram_send_buffer_size(64 * 1024);
    cfg
}

#[derive(Debug)]
struct IsolatedPeerSessionStore {
    inner: ClientSessionMemoryCache,
    tickets_stored: Arc<AtomicU64>,
    tickets_taken: Arc<AtomicU64>,
}

impl ClientSessionStore for IsolatedPeerSessionStore {
    fn set_kx_hint(&self, server_name: ServerName<'static>, group: NamedGroup) {
        self.inner.set_kx_hint(server_name, group);
    }

    fn kx_hint(&self, server_name: &ServerName<'_>) -> Option<NamedGroup> {
        self.inner.kx_hint(server_name)
    }

    fn set_tls12_session(&self, _server_name: ServerName<'static>, _value: rustls::client::Tls12ClientSessionValue) {
        // Strictly TLS 1.3 only; ignore any TLS 1.2 session store call.
    }

    fn tls12_session(&self, _server_name: &ServerName<'_>) -> Option<rustls::client::Tls12ClientSessionValue> {
        None
    }

    fn remove_tls12_session(&self, _server_name: &ServerName<'_>) {}

    fn insert_tls13_ticket(
        &self,
        server_name: ServerName<'static>,
        value: rustls::client::Tls13ClientSessionValue,
    ) {
        self.tickets_stored.fetch_add(1, Ordering::Relaxed);
        self.inner.insert_tls13_ticket(server_name, value);
    }

    fn take_tls13_ticket(
        &self,
        server_name: &ServerName<'static>,
    ) -> Option<rustls::client::Tls13ClientSessionValue> {
        let out = self.inner.take_tls13_ticket(server_name);
        if out.is_some() {
            self.tickets_taken.fetch_add(1, Ordering::Relaxed);
        }
        out
    }
}

const MAX_PEER_SESSION_STORES: usize = 64;

/// Process-local in-memory pool of per-peer isolated TLS 1.3 session caches keyed by full 48B
/// ML-DSA-87 SHA-384 fingerprint. Shared across socket rebinds (`rebind_sockets()`), never
/// persisted to disk, and immediately evictable per peer on unpair/revocation.
#[derive(Clone, Default)]
pub struct PeerSessionStorePool {
    stores: Arc<Mutex<HashMap<[u8; SHA384_BYTES], Arc<dyn ClientSessionStore>>>>,
    tickets_stored: Arc<AtomicU64>,
    tickets_taken: Arc<AtomicU64>,
}

impl PeerSessionStorePool {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn get_or_create(&self, target_pubkey_sha384: &[u8; SHA384_BYTES]) -> Arc<dyn ClientSessionStore> {
        let mut guard = self.stores.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.get(target_pubkey_sha384) {
            return Arc::clone(existing);
        }
        if guard.len() >= MAX_PEER_SESSION_STORES {
            guard.clear();
        }
        let store: Arc<dyn ClientSessionStore> = Arc::new(IsolatedPeerSessionStore {
            inner: ClientSessionMemoryCache::new(4),
            tickets_stored: Arc::clone(&self.tickets_stored),
            tickets_taken: Arc::clone(&self.tickets_taken),
        });
        guard.insert(*target_pubkey_sha384, Arc::clone(&store));
        store
    }

    pub fn evict_peer(&self, target_pubkey_sha384: &[u8; SHA384_BYTES]) {
        if let Ok(mut guard) = self.stores.lock() {
            guard.remove(target_pubkey_sha384);
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.stores.lock() {
            guard.clear();
        }
    }

    #[must_use]
    pub fn tickets_stored(&self) -> u64 {
        self.tickets_stored.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn tickets_taken(&self) -> u64 {
        self.tickets_taken.load(Ordering::Relaxed)
    }
}

fn should_send_initial_retry_for_relay(
    is_relay: bool,
    ip_verified: bool,
    active: usize,
    threshold: usize,
    may_retry: bool,
) -> bool {
    !is_relay && !ip_verified && active >= threshold && may_retry
}

fn should_send_initial_retry(
    peer_ip: IpAddr,
    ip_verified: bool,
    active: usize,
    threshold: usize,
    may_retry: bool,
) -> bool {
    should_send_initial_retry_for_relay(
        is_virtual_relay_ip(peer_ip),
        ip_verified,
        active,
        threshold,
        may_retry,
    )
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
                tls_cfg.max_early_data_size = 0;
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
            build_endpoint_config(),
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
                            let mapped = if is_quic_alpn_mismatch(&e) {
                                TransportError::ProtocolVersionMismatch {
                                    local: CNIME_NET_PROTOCOL_VERSION,
                                    remote: None,
                                }
                            } else {
                                TransportError::Io(e.to_string())
                            };
                            let _ = tx.try_send(Err(mapped));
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

/// Accepted peer returned by [`P2pMultiProfileServer`] on a single UDP port (`190 §4.1`).
pub struct AcceptedMultiProfilePeer {
    pub conn: Connection,
    pub negotiated_profile: CryptoProfileId,
    pub wire_mode: SdrWireMode,
    pub canonical_fp_sha384: [u8; SHA384_BYTES],
    pub peer_pubkey: PeerPublicKey,
    pub auth: sdr_crypto::PeerAuth,
}

/// Single-port multi-profile QUIC server powered by `sdr_crypto::AlpnRoutingQuicServerConfig`
/// isolating `Cnsa2Strict` (`cnime-p2p/2`, `minisdr-ime/1-cnsa2`) and `HybridBalanced`
/// (`minisdr-ime/1-hyb768`) while permanently locking `ClassicFast` to `DisabledByDefault`
/// and forbidding 0-RTT / `into_0rtt()` (`190 §4.1`, `§4.2`).
pub struct P2pMultiProfileServer {
    endpoint: Endpoint,
    stun_mux: P2pStunMuxHandle,
    retry_in_flight_threshold: Arc<AtomicUsize>,
    accepted_rx: AsyncMutex<mpsc::Receiver<Result<AcceptedMultiProfilePeer, TransportError>>>,
    acceptor_task: JoinHandle<()>,
}

impl Drop for P2pMultiProfileServer {
    fn drop(&mut self) {
        self.acceptor_task.abort();
    }
}

impl P2pMultiProfileServer {
    pub fn bind(
        bind_addr: SocketAddr,
        identity: &MlDsa87Identity,
        unified_trust: Arc<Mutex<UnifiedTrustState>>,
    ) -> Result<Self, TransportError> {
        let server_opts = MultiProfileServerOptions {
            namespaces: vec![
                AppAlpnNamespace::MiniSdrImeSyncV1,
                AppAlpnNamespace::CnimeCompatV2,
            ],
            enable_hybrid_balanced: true,
            // HARD SECURITY LOCK (`190 §4.1`): NEVER enable ClassicFast on IME hosts!
            classic_fast_policy: ClassicFastPolicy::DisabledByDefault,
        };
        let routing_crypto: Arc<dyn quinn::crypto::ServerConfig> =
            sdr_crypto::build_multi_profile_server_crypto(
                identity.as_sdr_identity(),
                Arc::clone(&unified_trust),
                &server_opts,
            )
            .map_err(|e| TransportError::Crypto(e.to_string()))?;
        let (shared_transport_cfg, _) = sdr_quic::build_transport_config_with_options(
            SdrTransportProfile::ControlLowPower,
            None,
            SdrEndpointRole::HostServer,
            None,
        );
        let mut server_cfg = ServerConfig::with_crypto(Arc::clone(&routing_crypto));
        server_cfg.transport_config(Arc::clone(&shared_transport_cfg));
        server_cfg.max_incoming(64);
        server_cfg.incoming_buffer_size(256 * 1024);
        server_cfg.incoming_buffer_size_total(4 * 1024 * 1024);

        let (mux_sock, stun_mux) =
            P2pStunMuxSocket::bind(bind_addr).map_err(|e| TransportError::Io(e.to_string()))?;
        let endpoint = Endpoint::new_with_abstract_socket(
            sdr_quic::build_endpoint_config(),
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
        let allowed_namespaces = vec![
            AppAlpnNamespace::MiniSdrImeSyncV1,
            AppAlpnNamespace::CnimeCompatV2,
        ];
        let registry = stun_mux.registry();

        let ep_bg = endpoint.clone();
        let retry_bg = Arc::clone(&retry_in_flight_threshold);
        let routing_crypto_bg = Arc::clone(&routing_crypto);
        let acceptor_task = tokio::spawn(async move {
            while let Some(incoming) = ep_bg.accept().await {
                let remote = incoming.remote_address();
                let peer_ip = remote.ip();
                // Exact `(ip, port)` registry match ONLY (`R1-P2-01`) so Clash/Sing-box
                // `198.18.0.0/15` TUN peers are never misclassified as virtual relay slots.
                let is_relay = registry.is_registered_relay_slot(remote);
                let ip_verified = !is_relay
                    && verified_ips
                        .lock()
                        .map(|set| set.contains(&peer_ip))
                        .unwrap_or(false);
                let active = in_flight.load(Ordering::Acquire);
                let threshold = retry_bg.load(Ordering::Acquire);
                if should_send_initial_retry_for_relay(
                    is_relay,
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
                let trust_bg = Arc::clone(&unified_trust);
                let verified_ref = Arc::clone(&verified_ips);
                let tx = accepted_tx.clone();
                let ns_allowed = allowed_namespaces.clone();
                let peer_profile = sdr_quic::classify_peer_profile(
                    remote,
                    &registry,
                    2 * 1024 * 1024,
                    512 * 1024,
                );
                let rtt_override = if is_relay {
                    registry
                        .slot_rtt_hint(remote)
                        .map(|rtt| crate::relay_udp::compute_cnur_v3_initial_rtt(Some(rtt), 40))
                } else {
                    None
                };
                let (per_conn_transport_cfg, _) = sdr_quic::build_transport_config_with_options(
                    peer_profile,
                    None,
                    SdrEndpointRole::HostServer,
                    rtt_override,
                );
                let mut per_conn_srv_cfg =
                    ServerConfig::with_crypto(Arc::clone(&routing_crypto_bg));
                per_conn_srv_cfg.transport_config(per_conn_transport_cfg);
                let per_conn_srv_cfg = Arc::new(per_conn_srv_cfg);

                tokio::spawn(async move {
                    let _sem = sem_permit;
                    let _in_flight = guard;
                    // STRICT ZERO 0.5-RTT LOCK: NEVER call `Connecting::into_0rtt()` on server!
                    let connecting = match incoming.accept_with(per_conn_srv_cfg) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = tx.try_send(Err(TransportError::Io(e.to_string())));
                            return;
                        }
                    };
                    let conn = match tokio::time::timeout(HANDSHAKE_TIMEOUT, connecting).await {
                        Ok(Ok(conn)) => conn,
                        Ok(Err(e)) => {
                            let mapped = if is_quic_alpn_mismatch(&e) {
                                TransportError::ProtocolVersionMismatch {
                                    local: CNIME_NET_PROTOCOL_VERSION,
                                    remote: None,
                                }
                            } else {
                                TransportError::Io(e.to_string())
                            };
                            let _ = tx.try_send(Err(mapped));
                            return;
                        }
                        Err(_) => {
                            let _ = tx.try_send(Err(TransportError::Io(
                                "QUIC handshake timed out".to_owned(),
                            )));
                            return;
                        }
                    };

                    let negotiated_alpn = conn
                        .handshake_data()
                        .and_then(|d| d.downcast::<HandshakeData>().ok())
                        .and_then(|hs| hs.protocol)
                        .unwrap_or_default();
                    let wire_mode = SdrWireMode::from_alpn(&negotiated_alpn);

                    let (negotiated_profile, canonical_fp_sha384, peer_pubkey, auth) =
                        match sdr_crypto::verify_multi_profile_server_post_handshake(
                            &conn,
                            &ns_allowed,
                            ClassicFastPolicy::DisabledByDefault,
                            &trust_bg,
                        ) {
                            Ok(res) => res,
                            Err(err) => {
                                // `190 §4.2(1)` (`R2-P0-01`): HybridBalanced unknown-subkey rejection
                                // MUST emit distinct `APP_ERR_HYBRID_SUBKEY_UNKNOWN (0x4859_4252)`
                                // (never `0 / b"idle"`).
                                let is_hybrid = matches!(
                                    CryptoProfileId::from_wire_alpn(&negotiated_alpn),
                                    Some((CryptoProfileId::HybridBalanced, _))
                                );
                                if is_hybrid && matches!(err, sdr_crypto::CryptoError::PeerNotTrusted) {
                                    if let Ok(code) =
                                        quinn::VarInt::try_from(APP_ERR_HYBRID_SUBKEY_UNKNOWN)
                                    {
                                        conn.close(code, b"subkey_rebind");
                                    } else {
                                        conn.close(1u32.into(), b"subkey_rebind");
                                    }
                                } else {
                                    conn.close(1u32.into(), b"post-handshake-reject");
                                }
                                let _ = tx.try_send(Err(TransportError::HandshakeMismatch(
                                    err.to_string(),
                                )));
                                return;
                            }
                        };

                    if matches!(auth, sdr_crypto::PeerAuth::Pinned)
                        && !is_relay
                        && let Ok(mut set) = verified_ref.lock()
                    {
                        if set.len() >= MAX_VERIFIED_PEER_IPS {
                            set.clear();
                        }
                        set.insert(peer_ip);
                    }
                    let _ = tx
                        .send(Ok(AcceptedMultiProfilePeer {
                            conn,
                            negotiated_profile,
                            wire_mode,
                            canonical_fp_sha384,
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

    pub async fn accept_multi_profile(
        &self,
    ) -> Result<Option<AcceptedMultiProfilePeer>, TransportError> {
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
    identity: Arc<sdr_crypto::DeviceIdentity>,
    client_cert: CertificateDer<'static>,
    client_key: PrivateKeyDer<'static>,
    trust_policy: TrustPolicy,
    session_pool: PeerSessionStorePool,
}

impl P2pClient {
    pub fn new(
        bind_addr: SocketAddr,
        identity: &MlDsa87Identity,
        trust_policy: TrustPolicy,
    ) -> Result<Self, TransportError> {
        Self::new_with_session_pool(bind_addr, identity, trust_policy, None)
    }

    pub fn new_with_session_pool(
        bind_addr: SocketAddr,
        identity: &MlDsa87Identity,
        trust_policy: TrustPolicy,
        session_pool: Option<PeerSessionStorePool>,
    ) -> Result<Self, TransportError> {
        let sdr_id = sdr_crypto::DeviceIdentity::from_seed(*identity.seed())
            .map_err(|e| TransportError::Crypto(e.to_string()))?;
        let (cert, key) = identity
            .generate_self_signed_cert("cnime-client")
            .map_err(|e| TransportError::Crypto(e.to_string()))?;
        let pool = session_pool.unwrap_or_default();
        let default_resumption = match &trust_policy {
            TrustPolicy::PinnedPubkeys(keys) if keys.len() == 1 => {
                Resumption::store(pool.get_or_create(&sha384_bytes(&keys[0])))
            }
            TrustPolicy::PairingFingerprint { .. }
            | TrustPolicy::DynamicServer(_)
            | TrustPolicy::PinnedPubkeys(_) => Resumption::disabled(),
        };
        let default_client_cfg = build_quic_client_config(
            &cert,
            &key,
            trust_policy.clone(),
            default_resumption,
            TransportProfile::Lan,
        )?;

        let (mux_sock, stun_mux) =
            P2pStunMuxSocket::bind(bind_addr).map_err(|e| TransportError::Io(e.to_string()))?;
        let mut endpoint = Endpoint::new_with_abstract_socket(
            build_endpoint_config(),
            None,
            mux_sock,
            Arc::new(TokioRuntime),
        )
        .map_err(|e| TransportError::Io(e.to_string()))?;
        endpoint.set_default_client_config(default_client_cfg);
        Ok(Self {
            endpoint,
            stun_mux,
            identity: Arc::new(sdr_id),
            client_cert: cert,
            client_key: (*key).clone_key(),
            trust_policy,
            session_pool: pool,
        })
    }

    /// Connects to a pinned peer using a `mini-sdr` crypto profile (`HybridBalanced` or `Cnsa2Strict`)
    /// and closed-set ALPN namespace (`MiniSdrImeSyncV1` or `CnimeCompatV2`) on this long-lived
    /// `Endpoint` (`190 §4.1-§4.2`). Strictly forbids `ClassicFast` and enforces zero 0-RTT.
    pub async fn connect_multi_profile(
        &self,
        server_addr: SocketAddr,
        target_record: &PairedPeerRecord,
        profile_id: CryptoProfileId,
        ns: AppAlpnNamespace,
        transport_profile: TransportProfile,
    ) -> Result<(Connection, SdrWireMode), MultiProfileConnectError> {
        self.connect_multi_profile_with_rtt_hint(
            server_addr,
            target_record,
            profile_id,
            ns,
            transport_profile,
            None,
        )
        .await
    }

    /// Same as [`Self::connect_multi_profile`], optionally overriding Quinn's initial RTT estimate
    /// (e.g. Karn-sampled CNUR v3 RTT hint from `compute_cnur_v3_initial_rtt`, `190 §6.4`).
    pub async fn connect_multi_profile_with_rtt_hint(
        &self,
        server_addr: SocketAddr,
        target_record: &PairedPeerRecord,
        profile_id: CryptoProfileId,
        ns: AppAlpnNamespace,
        transport_profile: TransportProfile,
        initial_rtt_override: Option<Duration>,
    ) -> Result<(Connection, SdrWireMode), MultiProfileConnectError> {
        if profile_id == CryptoProfileId::ClassicFast {
            return Err(MultiProfileConnectError::Transport(TransportError::Crypto(
                "ClassicFast profile is permanently forbidden in IME".to_owned(),
            )));
        }
        let store = self
            .session_pool
            .get_or_create(&target_record.canonical_fp_sha384);
        let crypto_cfg = sdr_crypto::build_profile_client_quic_crypto(
            profile_id,
            &self.identity,
            target_record,
            Resumption::store(store),
            ns,
        )
        .map_err(|e| MultiProfileConnectError::Transport(TransportError::Crypto(e.to_string())))?;
        let mut client_cfg = ClientConfig::new(crypto_cfg);
        let (sdr_transport_cfg, _) = build_sdr_transport_config(
            transport_profile,
            Some(DEFAULT_CLIENT_KEEP_ALIVE),
            SdrEndpointRole::ControllerClient,
            initial_rtt_override,
        );
        client_cfg.transport_config(sdr_transport_cfg);
        let connecting = self
            .endpoint
            .connect_with(client_cfg, server_addr, CNIME_P2P_NEUTRAL_SNI)
            .map_err(|e| MultiProfileConnectError::Transport(TransportError::Io(e.to_string())))?;
        // Hard zero-0-RTT verification (`190 §4.1`): `into_0rtt()` MUST return `Err(connecting)`.
        let connecting = match connecting.into_0rtt() {
            Ok((zero_rtt_conn, _)) => {
                zero_rtt_conn.close(1u32.into(), b"zero-rtt-forbidden");
                return Err(MultiProfileConnectError::Transport(
                    TransportError::HandshakeMismatch(
                        "0-RTT unexpectedly enabled on client".to_owned(),
                    ),
                ));
            }
            Err(still_connecting) => still_connecting,
        };
        let conn = connecting.await.map_err(MultiProfileConnectError::Quic)?;
        if let Err(err) = sdr_crypto::verify_multi_profile_client_post_handshake(
            &conn,
            profile_id,
            ns,
            target_record,
        ) {
            conn.close(1u32.into(), b"post-handshake-reject");
            return Err(MultiProfileConnectError::Transport(
                TransportError::HandshakeMismatch(err.to_string()),
            ));
        }
        let alpn = profile_id
            .wire_alpn(ns)
            .unwrap_or(CNIME_P2P_ALPN);
        Ok((conn, SdrWireMode::from_alpn(alpn)))
    }

    #[must_use]
    pub fn stun_mux(&self) -> &P2pStunMuxHandle {
        &self.stun_mux
    }

    /// Starts a multi-profile QUIC connection attempt and returns the raw `quinn::Connecting`
    /// handle (primarily for testing that `into_0rtt()` is always rejected).
    pub fn start_multi_profile_connecting(
        &self,
        server_addr: SocketAddr,
        target_record: &PairedPeerRecord,
        profile_id: CryptoProfileId,
        ns: AppAlpnNamespace,
        transport_profile: TransportProfile,
    ) -> Result<quinn::Connecting, TransportError> {
        let store = self
            .session_pool
            .get_or_create(&target_record.canonical_fp_sha384);
        let crypto_cfg = sdr_crypto::build_profile_client_quic_crypto(
            profile_id,
            &self.identity,
            target_record,
            Resumption::store(store),
            ns,
        )
        .map_err(|e| TransportError::Crypto(e.to_string()))?;
        let mut client_cfg = ClientConfig::new(crypto_cfg);
        let (sdr_transport_cfg, _) = build_sdr_transport_config(
            transport_profile,
            Some(DEFAULT_CLIENT_KEEP_ALIVE),
            SdrEndpointRole::ControllerClient,
            None,
        );
        client_cfg.transport_config(sdr_transport_cfg);
        self.endpoint
            .connect_with(client_cfg, server_addr, CNIME_P2P_NEUTRAL_SNI)
            .map_err(|e| TransportError::Io(e.to_string()))
    }

    #[must_use]
    pub fn session_pool(&self) -> &PeerSessionStorePool {
        &self.session_pool
    }

    fn resolve_pinned_key_for_target(
        &self,
        target_pubkey_sha384: &[u8; SHA384_BYTES],
    ) -> Result<[u8; MLDSA87_PUBKEY_BYTES], TransportError> {
        match &self.trust_policy {
            TrustPolicy::PinnedPubkeys(keys) => keys
                .iter()
                .find(|k| verify_slices_are_equal(&sha384_bytes(*k), target_pubkey_sha384).is_ok())
                .copied()
                .ok_or_else(|| {
                    TransportError::HandshakeMismatch("target peer pubkey not pinned".to_owned())
                }),
            TrustPolicy::DynamicServer(state) => {
                let guard = state.lock().map_err(|_| {
                    TransportError::HandshakeMismatch("trust state poisoned".to_owned())
                })?;
                guard
                    .pinned_pubkeys
                    .iter()
                    .find(|k| {
                        verify_slices_are_equal(&sha384_bytes(*k), target_pubkey_sha384).is_ok()
                    })
                    .copied()
                    .ok_or_else(|| {
                        TransportError::HandshakeMismatch(
                            "target peer pubkey not in dynamic pin list".to_owned(),
                        )
                    })
            }
            TrustPolicy::PairingFingerprint { .. } => Err(
                TransportError::HandshakeMismatch(
                    "connect_to_pinned forbidden for pairing policy".to_owned(),
                ),
            ),
        }
    }

    pub async fn connect(&self, server_addr: SocketAddr) -> Result<Connection, TransportError> {
        self.connect_with_profile(server_addr, TransportProfile::Lan)
            .await
    }

    pub async fn connect_with_profile(
        &self,
        server_addr: SocketAddr,
        profile: TransportProfile,
    ) -> Result<Connection, TransportError> {
        let resumption = match &self.trust_policy {
            TrustPolicy::PinnedPubkeys(keys) if keys.len() == 1 => {
                Resumption::store(self.session_pool.get_or_create(&sha384_bytes(&keys[0])))
            }
            _ => Resumption::disabled(),
        };
        let cfg = build_quic_client_config(
            &self.client_cert,
            &self.client_key,
            self.trust_policy.clone(),
            resumption,
            profile,
        )?;
        let connecting = self
            .endpoint
            .connect_with(cfg, server_addr, CNIME_P2P_NEUTRAL_SNI)
            .map_err(|e| TransportError::Io(e.to_string()))?;
        let conn = connecting.await.map_err(|e| {
            if is_quic_alpn_mismatch(&e) {
                TransportError::ProtocolVersionMismatch {
                    local: CNIME_NET_PROTOCOL_VERSION,
                    remote: None,
                }
            } else {
                TransportError::Io(e.to_string())
            }
        })?;
        verify_connection_pqc_invariants(&conn)?;
        Ok(conn)
    }

    /// Connects to a specific pinned peer using fixed neutral SNI (`"p2p.cnime.invalid"`),
    /// per-peer isolated 1-RTT CNSA 2.0 TLS 1.3 session resumption (zero 0-RTT), path-tiered
    /// `TransportProfile`, and strict post-handshake 48B target pubkey SHA-384 verification.
    pub async fn connect_to_pinned(
        &self,
        server_addr: SocketAddr,
        target_pubkey_sha384: &[u8; SHA384_BYTES],
        profile: TransportProfile,
    ) -> Result<Connection, TransportError> {
        let exact_pk = self.resolve_pinned_key_for_target(target_pubkey_sha384)?;
        let store = self.session_pool.get_or_create(target_pubkey_sha384);
        let cfg = build_quic_client_config(
            &self.client_cert,
            &self.client_key,
            TrustPolicy::PinnedPubkeys(vec![exact_pk]),
            Resumption::store(store),
            profile,
        )?;
        let connecting = self
            .endpoint
            .connect_with(cfg, server_addr, CNIME_P2P_NEUTRAL_SNI)
            .map_err(|e| TransportError::Io(e.to_string()))?;
        let conn = connecting.await.map_err(|e| {
            if is_quic_alpn_mismatch(&e) {
                TransportError::ProtocolVersionMismatch {
                    local: CNIME_NET_PROTOCOL_VERSION,
                    remote: None,
                }
            } else {
                TransportError::Io(e.to_string())
            }
        })?;
        if let Err(err) = verify_connection_pqc_invariants_for_target(&conn, target_pubkey_sha384) {
            conn.close(0u32.into(), b"target-pubkey-mismatch");
            return Err(err);
        }
        Ok(conn)
    }

    pub fn close(&self) {
        self.endpoint.close(0u32.into(), b"close");
    }
}

fn build_quic_client_config(
    cert: &CertificateDer<'static>,
    key: &PrivateKeyDer<'static>,
    trust_policy: TrustPolicy,
    resumption: Resumption,
    profile: TransportProfile,
) -> Result<ClientConfig, TransportError> {
    let verifier = Arc::new(PinnedMlDsaServerVerifier {
        policy: trust_policy,
    });
    let mut tls_cfg = rustls::ClientConfig::builder_with_provider(pqc_client_crypto_provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| TransportError::Crypto(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![cert.clone()], key.clone_key())
        .map_err(|e| TransportError::Crypto(e.to_string()))?;
    tls_cfg.alpn_protocols = vec![CNIME_P2P_ALPN.to_vec()];
    // Explicitly forbid QUIC 0-RTT to preserve full CNSA 2.0 forward secrecy & zero replay surface.
    tls_cfg.enable_early_data = false;
    tls_cfg.resumption = resumption;

    let quic_tls = QuicClientConfig::with_initial(Arc::new(tls_cfg), quic_initial_suite()?)
        .map_err(|e| TransportError::Crypto(e.to_string()))?;
    let mut client_cfg = ClientConfig::new(Arc::new(quic_tls));
    client_cfg.transport_config(Arc::new(build_transport_config_for_profile(
        Some(DEFAULT_CLIENT_KEEP_ALIVE),
        profile,
    )));
    Ok(client_cfg)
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

/// Verifies ALPN `cnime-p2p/2` AND constant-time equality between `SHA-384(peer ML-DSA-87 pubkey)`
/// and `expected_target_pubkey_sha384` (enforced on every `connect_to_pinned` full or resumed handshake).
pub fn verify_connection_pqc_invariants_for_target(
    conn: &Connection,
    expected_target_pubkey_sha384: &[u8; SHA384_BYTES],
) -> Result<(), TransportError> {
    verify_connection_pqc_invariants(conn)?;
    let peer_pk = extract_peer_mldsa87_pubkey(conn)?;
    let actual_fp = sha384_bytes(&peer_pk);
    verify_slices_are_equal(&actual_fp, expected_target_pubkey_sha384).map_err(|_| {
        TransportError::HandshakeMismatch("resumed/connected peer pubkey mismatch".to_owned())
    })
}

pub fn send_cnip_datagram(conn: &Connection, frame: &Frame) -> Result<(), TransportError> {
    let encoded = frame
        .encode_p2p_v2()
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
    let header = FrameHeader::decode_p2p_v2(&raw[..HEADER_BYTES])
        .map_err(|e| TransportError::Protocol(e.to_string()))?;
    let payload = raw[HEADER_BYTES..].to_vec();
    if usize::try_from(header.payload_len).ok() != Some(payload.len()) {
        return Err(TransportError::Protocol(
            "CNIP datagram payload length mismatch".to_owned(),
        ));
    }
    Ok(Frame { header, payload })
}

/// Structured connection error preserving raw `quinn::ConnectionError` for `HybridBalanced`
/// TLS Alert / unknown-subkey upward fallback (`190 §4.2(1)`, `RT190-R3-01`).
#[derive(Debug)]
pub enum MultiProfileConnectError {
    Quic(quinn::ConnectionError),
    Transport(TransportError),
}

impl MultiProfileConnectError {
    #[must_use]
    pub fn is_hybrid_subkey_rejection(&self) -> bool {
        match self {
            Self::Quic(e) => is_hybrid_subkey_rejection_error(e),
            Self::Transport(TransportError::ProtocolVersionMismatch { .. }) => true,
            Self::Transport(_) => false,
        }
    }

    #[must_use]
    pub fn is_alpn_mismatch(&self) -> bool {
        match self {
            Self::Quic(e) => is_quic_alpn_mismatch(e),
            Self::Transport(TransportError::ProtocolVersionMismatch { .. }) => true,
            Self::Transport(_) => false,
        }
    }

    #[must_use]
    pub fn into_transport_error(self) -> TransportError {
        match self {
            Self::Quic(e) => {
                if is_quic_alpn_mismatch(&e) {
                    TransportError::ProtocolVersionMismatch {
                        local: CNIME_NET_PROTOCOL_VERSION,
                        remote: None,
                    }
                } else {
                    TransportError::Io(e.to_string())
                }
            }
            Self::Transport(e) => e,
        }
    }
}

/// Demultiplexed frame received on a `0x04 ControlBiStream` after its single 24-byte preamble (`190 §6.2`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SdrControlBiStreamFrame {
    EpochChallenge(EpochAnchorChallengeV1),
    EpochResponse(EpochAnchorResponseV1),
    Envelope(SyncEnvelope),
}

/// Writes the single 24-byte `SdrAppFrameHeaderV1` stream preamble (`0x04 ControlBiStream` priority 100,
/// `0x05 ClipboardBiStream` priority 20) at the start of a stream direction (`190 §6.1-§6.2`).
pub async fn write_sdr_stream_preamble(
    send: &mut quinn::SendStream,
    channel_kind: ChannelKind,
    seq: u32,
) -> Result<(), TransportError> {
    let prio = match channel_kind {
        ChannelKind::ControlBiStream => 100,
        ChannelKind::ClipboardBiStream => 20,
        _ => 50,
    };
    let _ = send.set_priority(prio);
    let hdr = SdrAppFrameHeaderV1 {
        version: APP_HEADER_VERSION_V1,
        channel_kind,
        flags: FLAG_END_OF_FRAME,
        hdr_words: APP_HEADER_WORDS_V1,
        stream_id: 0,
        frame_id: 0,
        seq,
        fec_group_id: 0,
        fec_k: 0,
        fec_n: 0,
        fec_symbol_idx: 0,
    };
    let raw = hdr
        .encode()
        .map_err(|e| TransportError::Protocol(e.to_string()))?;
    send.write_all(&raw)
        .await
        .map_err(|e| TransportError::Io(e.to_string()))
}

/// Reads and validates the single 24-byte `SdrAppFrameHeaderV1` stream preamble (`190 §6.1-§6.2`).
pub async fn read_sdr_stream_preamble(
    recv: &mut quinn::RecvStream,
) -> Result<SdrAppFrameHeaderV1, TransportError> {
    let mut raw = [0_u8; APP_HEADER_BYTES];
    recv.read_exact(&mut raw)
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    SdrAppFrameHeaderV1::decode(&raw).map_err(|e| TransportError::Protocol(e.to_string()))
}

/// Writes a length-prefixed (`u32_be(len) || payload`) frame onto a `0x04 ControlBiStream` after preamble.
pub async fn write_sdr_control_raw(
    send: &mut quinn::SendStream,
    payload: &[u8],
    max_bytes: usize,
) -> Result<(), TransportError> {
    if payload.is_empty() || payload.len() > max_bytes {
        return Err(TransportError::Protocol(
            "SDR control frame size out of bounds".to_owned(),
        ));
    }
    let len_be = (payload.len() as u32).to_be_bytes();
    send.write_all(&len_be)
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    send.write_all(payload)
        .await
        .map_err(|e| TransportError::Io(e.to_string()))
}

pub async fn write_sdr_epoch_challenge(
    send: &mut quinn::SendStream,
    challenge: &EpochAnchorChallengeV1,
) -> Result<(), TransportError> {
    let raw = sdr_wire::SessionEpochAnchorHandshakeV1::Challenge(*challenge)
        .encode()
        .map_err(|e| TransportError::Protocol(e.to_string()))?;
    write_sdr_control_raw(send, &raw, EPOCH_ANCHOR_HANDSHAKE_BYTES).await
}

pub async fn write_sdr_epoch_response(
    send: &mut quinn::SendStream,
    response: &EpochAnchorResponseV1,
) -> Result<(), TransportError> {
    let raw = sdr_wire::SessionEpochAnchorHandshakeV1::Response(*response)
        .encode()
        .map_err(|e| TransportError::Protocol(e.to_string()))?;
    write_sdr_control_raw(send, &raw, EPOCH_ANCHOR_HANDSHAKE_BYTES).await
}

pub async fn write_sdr_control_envelope(
    send: &mut quinn::SendStream,
    env: &SyncEnvelope,
    max_bytes: usize,
) -> Result<(), TransportError> {
    let bytes = serde_json::to_vec(env).map_err(|e| TransportError::Protocol(e.to_string()))?;
    write_sdr_control_raw(send, &bytes, max_bytes).await
}

/// Reads and unambiguously demuxes one frame from a `0x04 ControlBiStream` (`190 §6.2(1)`):
/// 1. `28 B` starting with `b"SEAC"` -> `EpochChallenge`;
/// 2. `28 B` starting with `b"SEAR"` -> `EpochResponse`;
/// 3. Starts with `b'{'` -> JSON `SyncEnvelope`.
pub async fn read_sdr_control_frame(
    recv: &mut quinn::RecvStream,
    max_bytes: usize,
) -> Result<SdrControlBiStreamFrame, TransportError> {
    let mut len_buf = [0_u8; 4];
    recv.read_exact(&mut len_buf)
        .await
        .map_err(|e| TransportError::Io(e.to_string()))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > max_bytes {
        return Err(TransportError::Protocol(format!(
            "SDR control frame length {len} out of bounds (max {max_bytes})"
        )));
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
    if len == EPOCH_ANCHOR_HANDSHAKE_BYTES && body[0..4] == EPOCH_ANCHOR_CHALLENGE_MAGIC {
        let parsed = sdr_wire::SessionEpochAnchorHandshakeV1::decode(&body)
            .map_err(|e| TransportError::Protocol(e.to_string()))?;
        if let sdr_wire::SessionEpochAnchorHandshakeV1::Challenge(ch) = parsed {
            return Ok(SdrControlBiStreamFrame::EpochChallenge(ch));
        }
    }
    if len == EPOCH_ANCHOR_HANDSHAKE_BYTES && body[0..4] == EPOCH_ANCHOR_RESPONSE_MAGIC {
        let parsed = sdr_wire::SessionEpochAnchorHandshakeV1::decode(&body)
            .map_err(|e| TransportError::Protocol(e.to_string()))?;
        if let sdr_wire::SessionEpochAnchorHandshakeV1::Response(resp) = parsed {
            return Ok(SdrControlBiStreamFrame::EpochResponse(resp));
        }
    }
    if body.first().copied() == Some(b'{') {
        let env: SyncEnvelope = serde_json::from_slice(&body)
            .map_err(|e| TransportError::Protocol(e.to_string()))?;
        return Ok(SdrControlBiStreamFrame::Envelope(env));
    }
    Err(TransportError::Protocol(
        "unrecognized 0x04 ControlBiStream payload prefix".to_owned(),
    ))
}

/// Encodes `12 B ImeBurstInnerHeaderV1 || cnip_v2_frame` for `SmallBurstFecSender::encode_burst`
/// (`190 §6.3(1)`). Rejects frames `> MAX_SDR_IME_BURST_CNIP_BYTES (1056)` so callers spill over
/// to `0x04 ControlBiStream` instead of ever truncating CNIP frames.
pub fn encode_ime_burst_message(
    inner_hdr: ImeBurstInnerHeaderV1,
    cnip_bytes: &[u8],
) -> Result<Bytes, TransportError> {
    if cnip_bytes.len() > MAX_SDR_IME_BURST_CNIP_BYTES {
        return Err(TransportError::FrameTooLarge {
            len: cnip_bytes.len(),
            max: MAX_SDR_IME_BURST_CNIP_BYTES,
        });
    }
    let mut out = Vec::with_capacity(crate::protocol::IME_BURST_INNER_HEADER_BYTES + cnip_bytes.len());
    out.extend_from_slice(&inner_hdr.encode());
    out.extend_from_slice(cnip_bytes);
    Ok(Bytes::from(out))
}

/// Decodes a complete `0x0A ImeBurstDatagram` wire packet (`24 B SdrAppFrameHeaderV1 || u16_be(msg_len) ||
/// 12 B ImeBurstInnerHeaderV1 || CNIP (2, 0) Frame || zero_pad`) ignoring trailing pigeonhole padding.
pub fn decode_ime_burst_wire(
    wire: &[u8],
) -> Result<(SdrAppFrameHeaderV1, ImeBurstInnerHeaderV1, Frame), TransportError> {
    let hdr = SdrAppFrameHeaderV1::decode(wire)
        .map_err(|e| TransportError::Protocol(e.to_string()))?;
    if hdr.channel_kind != ChannelKind::ImeBurstDatagram {
        return Err(TransportError::Protocol(format!(
            "expected 0x0A ImeBurstDatagram, got {:?}",
            hdr.channel_kind
        )));
    }
    let payload = &wire[APP_HEADER_BYTES..];
    if payload.len() < 2 {
        return Err(TransportError::Protocol(
            "truncated 0x0A length prefix".to_owned(),
        ));
    }
    let msg_len = u16::from_be_bytes([payload[0], payload[1]]) as usize;
    if msg_len < crate::protocol::IME_BURST_INNER_HEADER_BYTES + HEADER_BYTES
        || 2 + msg_len > payload.len()
    {
        return Err(TransportError::Protocol(format!(
            "invalid 0x0A inner msg_len {msg_len} (payload len {})",
            payload.len()
        )));
    }
    let msg = &payload[2..2 + msg_len];
    let (inner_hdr, cnip_raw) = ImeBurstInnerHeaderV1::decode(msg).ok_or_else(|| {
        TransportError::Protocol("truncated 12B ImeBurstInnerHeaderV1".to_owned())
    })?;
    if cnip_raw.len() < HEADER_BYTES {
        return Err(TransportError::Protocol(
            "truncated CNIP frame inside 0x0A".to_owned(),
        ));
    }
    let header = FrameHeader::decode_p2p_v2(&cnip_raw[..HEADER_BYTES])
        .map_err(|e| TransportError::Protocol(e.to_string()))?;
    let frame_payload = cnip_raw[HEADER_BYTES..].to_vec();
    if usize::try_from(header.payload_len).ok() != Some(frame_payload.len()) {
        return Err(TransportError::Protocol(
            "CNIP payload length mismatch inside 0x0A".to_owned(),
        ));
    }
    Ok((
        hdr,
        inner_hdr,
        Frame {
            header,
            payload: frame_payload,
        },
    ))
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
#[serde(deny_unknown_fields)]
pub struct PathPromoteV2 {
    pub client_instance_nonce_hex: String,
    pub promote_generation: u64,
}

impl PathPromoteV2 {
    #[must_use]
    pub fn from_nonce(instance_nonce: &[u8; 16], promote_generation: u64) -> Self {
        Self {
            client_instance_nonce_hex: encode_hex(instance_nonce),
            promote_generation,
        }
    }

    pub fn parse_and_validate(&self) -> Result<([u8; 16], u64), TransportError> {
        if self.promote_generation == 0 {
            return Err(TransportError::Protocol(
                "promote_generation must be >= 1".to_owned(),
            ));
        }
        let hex = self.client_instance_nonce_hex.trim();
        if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(TransportError::Protocol(
                "invalid client_instance_nonce_hex".to_owned(),
            ));
        }
        let mut out = [0_u8; 16];
        let bytes = hex.as_bytes();
        for i in 0..16 {
            let hi = hex_nibble(bytes[i * 2])?;
            let lo = hex_nibble(bytes[i * 2 + 1])?;
            out[i] = (hi << 4) | lo;
        }
        Ok((out, self.promote_generation))
    }
}

fn hex_nibble(b: u8) -> Result<u8, TransportError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(TransportError::Protocol("invalid hex digit".to_owned())),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathPromoteAckV2 {
    pub promote_generation: u64,
    pub accepted: bool,
}

/// Sends a Make-Before-Break `path.promote.v2` control frame over a BiDi stream and awaits
/// `path.promote_ack.v2`.
pub async fn send_path_promote_v2(
    conn: &Connection,
    req: &PathPromoteV2,
    timeout: Duration,
) -> Result<PathPromoteAckV2, TransportError> {
    req.parse_and_validate()?;
    let body =
        serde_json::to_string(req).map_err(|e| TransportError::Protocol(e.to_string()))?;
    let env = SyncEnvelope {
        kind: PATH_PROMOTE_KIND.to_owned(),
        revision: 2,
        body,
    };
    tokio::time::timeout(timeout, async {
        let (mut send, mut recv) = conn
            .open_bi()
            .await
            .map_err(|e| TransportError::Io(e.to_string()))?;
        write_envelope_frame_with_limit(&mut send, &env, MAX_PATH_PROMOTE_ENVELOPE_BYTES)
            .await
            .map_err(|e| TransportError::Io(e.to_string()))?;
        send.finish()
            .map_err(|e| TransportError::Io(e.to_string()))?;
        let resp_env = read_envelope_frame(&mut recv, MAX_PATH_PROMOTE_ENVELOPE_BYTES)
            .await
            .map_err(|e| TransportError::Io(e.to_string()))?;
        if resp_env.kind != PATH_PROMOTE_ACK_KIND {
            return Err(TransportError::Protocol(format!(
                "unexpected path promote response kind: {}",
                resp_env.kind
            )));
        }
        let ack: PathPromoteAckV2 = serde_json::from_str(&resp_env.body)
            .map_err(|e| TransportError::Protocol(e.to_string()))?;
        if ack.promote_generation != req.promote_generation {
            return Err(TransportError::Protocol(
                "path promote ack generation mismatch".to_owned(),
            ));
        }
        Ok(ack)
    })
    .await
    .map_err(|_| TransportError::Io("path promote timed out".to_owned()))?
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
        assert!(SECP384R1_MLKEM1024.usable_for_version(rustls::ProtocolVersion::TLSv1_3));
        assert!(!SECP384R1_MLKEM1024.usable_for_version(rustls::ProtocolVersion::TLSv1_2));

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

    #[tokio::test]
    async fn wave3_1rtt_pqc_resumption_neutral_sni_zero_0rtt_and_revocation_invalidation() {
        use std::net::Ipv4Addr;
        assert_eq!(TransportProfile::Lan.initial_rtt(), Duration::from_millis(30));
        assert_eq!(
            TransportProfile::OverlayOrDirectWan.initial_rtt(),
            Duration::from_millis(80)
        );
        assert_eq!(
            TransportProfile::UdpRelay.initial_rtt(),
            Duration::from_millis(100)
        );
        assert_eq!(
            TransportProfile::WssRelay.initial_rtt(),
            Duration::from_millis(120)
        );

        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_fp = pc_id.fingerprint_sha384();

        let trust = Arc::new(Mutex::new(ServerTrustState {
            pinned_pubkeys: vec![mob_id.public_key_array()],
            active_pairing: None,
        }));
        let server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &pc_id,
            TrustPolicy::DynamicServer(Arc::clone(&trust)),
        )
        .unwrap();
        let srv_addr = server.local_addr().unwrap();

        let shared_pool = PeerSessionStorePool::new();
        let client1 = P2pClient::new_with_session_pool(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
            Some(shared_pool.clone()),
        )
        .unwrap();

        // 1. Initial handshake stores TLS 1.3 resumption ticket under neutral SNI "p2p.cnime.invalid".
        let (c1_res, s1_res) = tokio::join!(
            client1.connect_to_pinned(srv_addr, &pc_fp, TransportProfile::Lan),
            server.accept_classified()
        );
        let c1 = c1_res.expect("first connect");
        let s1 = s1_res.expect("first accept").expect("peer");
        let s1_hs = s1
            .conn
            .handshake_data()
            .and_then(|d| d.downcast::<HandshakeData>().ok())
            .expect("server handshake data");
        assert_eq!(s1_hs.server_name.as_deref(), Some(CNIME_P2P_NEUTRAL_SNI));
        assert_eq!(s1_hs.protocol.as_deref(), Some(CNIME_P2P_ALPN));

        // Allow NewSessionTicket post-handshake message to arrive and be stored in `shared_pool`.
        for _ in 0..40 {
            if shared_pool.tickets_stored() > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            shared_pool.tickets_stored() > 0,
            "server must issue TLS 1.3 resumption ticket for pinned peer"
        );
        c1.close(0u32.into(), b"idle");
        client1.close();

        // 2. Simulate `rebind_sockets()` with a brand-new P2pClient sharing `shared_pool`:
        //    proves 1-RTT ticket redemption AND verifies 0-RTT is strictly impossible (`into_0rtt` fails).
        let client2 = P2pClient::new_with_session_pool(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
            Some(shared_pool.clone()),
        )
        .unwrap();
        let exact_cfg = build_quic_client_config(
            &client2.client_cert,
            &client2.client_key,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
            Resumption::store(shared_pool.get_or_create(&pc_fp)),
            TransportProfile::UdpRelay,
        )
        .unwrap();
        let connecting2 = client2
            .endpoint
            .connect_with(exact_cfg, srv_addr, CNIME_P2P_NEUTRAL_SNI)
            .unwrap();
        // Hard zero 0-RTT assertion: even with a valid TLS 1.3 ticket, `into_0rtt()` MUST fail!
        let connecting2 = match connecting2.into_0rtt() {
            Ok(_) => panic!("0-RTT MUST be disabled on both client and server"),
            Err(still_connecting) => still_connecting,
        };
        let (c2_res, s2_res) = tokio::join!(connecting2, server.accept_classified());
        let c2 = c2_res.expect("resumed 1-RTT connect");
        let _s2 = s2_res.expect("resumed 1-RTT accept").expect("peer");
        verify_connection_pqc_invariants_for_target(&c2, &pc_fp).expect("target pubkey matches");
        assert!(
            shared_pool.tickets_taken() > 0,
            "second connect across socket rebind must redeem cached TLS 1.3 ticket (1-RTT resumption)"
        );
        c2.close(0u32.into(), b"idle");

        // 3. Revoke mobile pubkey on server WITHOUT clearing client ticket cache:
        //    `PinnedOnlySessionStorage` MUST immediately invalidate the ticket & server MUST reject!
        trust.lock().unwrap().pinned_pubkeys.clear();
        let (c3_res, s3_res) = tokio::join!(
            tokio::time::timeout(
                Duration::from_millis(800),
                client2.connect_to_pinned(srv_addr, &pc_fp, TransportProfile::Lan)
            ),
            tokio::time::timeout(Duration::from_millis(800), server.accept_classified())
        );
        assert!(
            !matches!(s3_res, Ok(Ok(Some(_)))),
            "server MUST NOT accept revoked peer via old TLS 1.3 ticket"
        );
        if let Ok(Ok(c3)) = c3_res {
            assert!(
                tokio::time::timeout(Duration::from_millis(500), c3.closed())
                    .await
                    .is_ok(),
                "server must immediately terminate client connection on revoked cert"
            );
        }

        // 4. Client-side eviction removes per-peer store O(1).
        shared_pool.evict_peer(&pc_fp);
        assert!(shared_pool.stores.lock().unwrap().is_empty());

        client2.close();
        server.close();
    }

    #[test]
    fn sdr_bbr_transport_config_wired_for_both_roles_and_exact_relay_retry_classification() {
        assert_eq!(sdr_quic::CNUR_QUIC_MTU_BYTES, CNIME_QUIC_MTU_BYTES);
        let profiles = [
            TransportProfile::Lan,
            TransportProfile::OverlayOrDirectWan,
            TransportProfile::UdpRelay,
            TransportProfile::WssRelay,
        ];
        for role in [SdrEndpointRole::HostServer, SdrEndpointRole::ControllerClient] {
            for profile in profiles {
                let (_cfg, shared) = build_sdr_transport_config(
                    profile,
                    Some(DEFAULT_CLIENT_KEEP_ALIVE),
                    role,
                    None,
                );
                assert!(
                    shared.is_some(),
                    "SdrBbrController shared state must be installed for role={role:?} profile={profile:?}"
                );
            }
        }

        // R1-P2-01: Clash/Sing-box `198.18.0.0/15` TUN address NOT in `RelayMuxSlotRegistry`
        // must be eligible for Retry (is_relay = false), while registered virtual relay slots skip Retry.
        let reg = sdr_udp_relay::RelayMuxSlotRegistry::new();
        let tun_peer: SocketAddr = "198.18.0.55:51234".parse().unwrap();
        let relay_slot: SocketAddr = "198.18.0.1:41890".parse().unwrap();
        reg.register(relay_slot);
        assert!(
            should_send_initial_retry_for_relay(
                reg.is_registered_relay_slot(tun_peer),
                false,
                DEFAULT_RETRY_IN_FLIGHT_THRESHOLD,
                DEFAULT_RETRY_IN_FLIGHT_THRESHOLD,
                true,
            ),
            "unregistered 198.18.x.x TUN peer must not be misclassified as virtual relay slot"
        );
        assert!(
            !should_send_initial_retry_for_relay(
                reg.is_registered_relay_slot(relay_slot),
                false,
                DEFAULT_RETRY_IN_FLIGHT_THRESHOLD,
                DEFAULT_RETRY_IN_FLIGHT_THRESHOLD,
                true,
            ),
            "registered virtual relay slot must skip QUIC Retry"
        );
    }
}
