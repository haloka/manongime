#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fmt::{self, Display, Formatter};
use std::time::Duration;

use sdr_crypto::{
    ED25519_PUBKEY_BYTES, ED25519_SIG_BYTES, Ed25519SubkeyBindingProofV1, MLDSA87_SIG_BYTES,
    SHA384_BYTES, sha384_bytes,
};
use sdr_orchestrator::ClipboardTombstoneGuard;
use serde::{Deserialize, Serialize};

use crate::passport::{decode_strict_b64url, encode_b64url};

/// Single authoritative network protocol version across all MaNongIme P2P, control-plane,
/// signaling, relay, LAN discovery, mDNS, and pairing wire contracts (Clean-Slate `v2`).
pub const CNIME_NET_PROTOCOL_VERSION: u16 = 2;

/// In-band `mini-sdr` capability identifiers exchanged over mutually authenticated `Pinned` links.
pub const CAP_MINISDR_IME_V1: &str = "minisdr_ime_v1";
pub const CAP_HYB768: &str = "hyb768";
pub const CAP_CNUR_V3: &str = "cnur_v3";
pub const CAP_FEC_BURST_V1: &str = "fec_burst_v1";
pub const CAP_AA_DEDUP_V1: &str = "aa_dedup_v1";

pub const LOCAL_SDR_CAPABILITIES: &[&str] = &[
    CAP_MINISDR_IME_V1,
    CAP_HYB768,
    CAP_CNUR_V3,
    CAP_FEC_BURST_V1,
    CAP_AA_DEDUP_V1,
];

/// `SyncEnvelope.kind` constants for `mini-sdr` in-band subkey binding, capability refresh, and
/// `> 1056 B` CNIP bi-stream spillover.
pub const SUBKEY_BIND_REQ_KIND: &str = "sdr.ime.subkey_bind.v1";
pub const SUBKEY_BIND_ACK_KIND: &str = "sdr.ime.subkey_bind_ack.v1";
pub const CAPS_HELLO_KIND: &str = "sdr.ime.caps_hello.v1";
pub const CAPS_HELLO_ACK_KIND: &str = "sdr.ime.caps_hello_ack.v1";
pub const RANK_BISTREAM_REQ_KIND: &str = "sdr.ime.rank_bistream.v1";
pub const RANK_BISTREAM_ACK_KIND: &str = "sdr.ime.rank_bistream_ack.v1";
pub const RANK_BISTREAM_PUSH_KIND: &str = "sdr.ime.rank_bistream_push.v1";

/// Distinct QUIC `APPLICATION_CLOSE` error code emitted by desktop hosts when a `HybridBalanced`
/// client's `Ed25519` subkey is unknown/unbound post-handshake (never confused with `0 / b"idle"`).
pub const APP_ERR_HYBRID_SUBKEY_UNKNOWN: u64 = 0x4859_4252;

/// Maximum serialized `CNIP (2, 0)` `Frame` byte length eligible for `0x0A ImeBurstDatagram`
/// (`2 B len + 12 B inner hdr + 1056 B CNIP = 1070 B <= 1080 B FEC_MAX_SYMBOL_PAYLOAD_BYTES`,
/// yielding `0x06` wire length `<= 1110 B <= 1120 B`). Frames `> 1056 B` spill over to `0x04`.
pub const MAX_SDR_IME_BURST_CNIP_BYTES: usize = 1056;

/// Fixed 12-byte Big-Endian inner header carried inside every `0x0A ImeBurstDatagram` message.
pub const IME_BURST_INNER_HEADER_BYTES: usize = 12;

/// Maximum entries in the extended CRLF-normalized SHA-384 clipboard tombstone ring.
pub const EXTENDED_CLIPBOARD_TOMBSTONE_CAPACITY: usize = 256;

/// Wire framing mode determined strictly by negotiated ALPN after mutual TLS 1.3 handshake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SdrWireMode {
    /// Negotiated `minisdr-ime/1-hyb768` or `minisdr-ime/1-cnsa2`:
    /// 24B `SdrAppFrameHeaderV1` stream preambles (`0x04`/`0x05`) and `0x0A`/`0x06` FEC datagrams.
    SdrNativeV1,
    /// Negotiated `cnime-p2p/2`: legacy length-prefixed `SyncEnvelope` + raw `CNIP (2, 0)` datagrams.
    LegacyCnimeV2,
}

impl SdrWireMode {
    #[must_use]
    pub fn from_alpn(alpn: &[u8]) -> Self {
        match alpn {
            b"minisdr-ime/1-hyb768" | b"minisdr-ime/1-cnsa2" => Self::SdrNativeV1,
            _ => Self::LegacyCnimeV2,
        }
    }
}

/// JSON payload for `sdr.ime.subkey_bind.v1` and `sdr.ime.subkey_bind_ack.v1` exchanged ONLY on
/// `Pinned` connections to bind `Ed25519` subkeys and advertise capabilities without re-scanning QR.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImeSubkeyBindWireV1 {
    pub canonical_fp_sha384_b64: String,
    pub ed25519_pubkey_b64: String,
    pub sig_ed25519_pop_b64: String,
    pub sig_mldsa87_bind_b64: String,
    #[serde(default)]
    pub supported_caps: Vec<String>,
}

impl ImeSubkeyBindWireV1 {
    #[must_use]
    pub fn from_proof(proof: &Ed25519SubkeyBindingProofV1, caps: Vec<String>) -> Self {
        Self {
            canonical_fp_sha384_b64: encode_b64url(&proof.canonical_fp_sha384),
            ed25519_pubkey_b64: encode_b64url(&proof.ed25519_pubkey),
            sig_ed25519_pop_b64: encode_b64url(&proof.sig_ed25519_pop),
            sig_mldsa87_bind_b64: encode_b64url(&proof.sig_mldsa87_bind),
            supported_caps: sanitize_caps(caps),
        }
    }

    pub fn to_proof(&self) -> Result<Ed25519SubkeyBindingProofV1, String> {
        let fp_vec = decode_strict_b64url(&self.canonical_fp_sha384_b64)
            .map_err(|_| "invalid canonical_fp_sha384_b64".to_owned())?;
        let ed_vec = decode_strict_b64url(&self.ed25519_pubkey_b64)
            .map_err(|_| "invalid ed25519_pubkey_b64".to_owned())?;
        let pop_vec = decode_strict_b64url(&self.sig_ed25519_pop_b64)
            .map_err(|_| "invalid sig_ed25519_pop_b64".to_owned())?;
        let bind_vec = decode_strict_b64url(&self.sig_mldsa87_bind_b64)
            .map_err(|_| "invalid sig_mldsa87_bind_b64".to_owned())?;
        let canonical_fp_sha384: [u8; SHA384_BYTES] = fp_vec
            .try_into()
            .map_err(|_| "canonical_fp_sha384 must be 48 bytes".to_owned())?;
        let ed25519_pubkey: [u8; ED25519_PUBKEY_BYTES] = ed_vec
            .try_into()
            .map_err(|_| "ed25519_pubkey must be 32 bytes".to_owned())?;
        let sig_ed25519_pop: [u8; ED25519_SIG_BYTES] = pop_vec
            .try_into()
            .map_err(|_| "sig_ed25519_pop must be 64 bytes".to_owned())?;
        let sig_mldsa87_bind: [u8; MLDSA87_SIG_BYTES] = bind_vec
            .try_into()
            .map_err(|_| "sig_mldsa87_bind must be 4627 bytes".to_owned())?;
        Ok(Ed25519SubkeyBindingProofV1 {
            canonical_fp_sha384,
            ed25519_pubkey,
            sig_ed25519_pop,
            sig_mldsa87_bind,
        })
    }
}

/// Lightweight per-session capability refresh payload (`sdr.ime.caps_hello.v1` / `_ack.v1`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImeCapsHelloWireV1 {
    #[serde(default)]
    pub supported_caps: Vec<String>,
}

/// Sanitizes an advertised capability list (ASCII slug, max 16 entries, max 32 chars each).
#[must_use]
pub fn sanitize_caps(caps: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(caps.len().min(16));
    for cap in caps {
        let trimmed = cap.trim();
        if trimmed.is_empty()
            || trimmed.len() > 32
            || !trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            continue;
        }
        if !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
            if out.len() >= 16 {
                break;
            }
        }
    }
    out
}

#[must_use]
pub fn local_sdr_capabilities() -> Vec<String> {
    LOCAL_SDR_CAPABILITIES
        .iter()
        .map(|s| (*s).to_owned())
        .collect()
}

/// Inner 12-byte Big-Endian header prepended to every `CNIP (2, 0)` frame inside `0x0A ImeBurstDatagram`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImeBurstInnerHeaderV1 {
    pub boot_epoch_id: u32,
    pub sender_mono_us: u64,
}

impl ImeBurstInnerHeaderV1 {
    #[must_use]
    pub fn encode(self) -> [u8; IME_BURST_INNER_HEADER_BYTES] {
        let mut out = [0_u8; IME_BURST_INNER_HEADER_BYTES];
        out[0..4].copy_from_slice(&self.boot_epoch_id.to_be_bytes());
        out[4..12].copy_from_slice(&self.sender_mono_us.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<(Self, &[u8])> {
        if bytes.len() < IME_BURST_INNER_HEADER_BYTES {
            return None;
        }
        let boot_epoch_id = u32::from_be_bytes(bytes[0..4].try_into().ok()?);
        let sender_mono_us = u64::from_be_bytes(bytes[4..12].try_into().ok()?);
        Some((
            Self {
                boot_epoch_id,
                sender_mono_us,
            },
            &bytes[IME_BURST_INNER_HEADER_BYTES..],
        ))
    }
}

/// Normalizes CRLF (`\r\n`) and lone CR (`\r`) to LF (`\n`) before computing clipboard tombstone
/// digests so cross-platform Windows/macOS/Android newline differences never bypass a tombstone.
#[must_use]
pub fn normalize_clipboard_for_tombstone(text: &str) -> Cow<'_, [u8]> {
    if !text.as_bytes().contains(&b'\r') {
        return Cow::Borrowed(text.as_bytes());
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            out.push(b'\n');
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Cow::Owned(out)
}

fn normalize_clipboard_bytes_for_tombstone(raw: &[u8]) -> Cow<'_, [u8]> {
    if !raw.contains(&b'\r') {
        return Cow::Borrowed(raw);
    }
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\r' {
            out.push(b'\n');
            if i + 1 < raw.len() && raw[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
        } else {
            out.push(raw[i]);
            i += 1;
        }
    }
    Cow::Owned(out)
}

/// SAFE-001 clipboard tombstone guard combining `sdr_orchestrator::ClipboardTombstoneGuard`
/// with a 256-slot CRLF-normalized SHA-384 LRU ring, strictly separating non-mutating queries
/// (`is_tombstoned`) from unconditional sensitive tombstoning (`tombstone_sensitive_bytes`).
#[derive(Clone, Debug, Default)]
pub struct ImeClipboardTombstoneGuard {
    inner: ClipboardTombstoneGuard,
    extended_ring: VecDeque<[u8; SHA384_BYTES]>,
}

impl ImeClipboardTombstoneGuard {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn is_sensitive_active(&self) -> bool {
        self.inner.is_sensitive_active()
    }

    pub fn set_sensitive_active(&mut self, active: bool) {
        self.inner.set_sensitive_active(active);
    }

    fn insert_ring_hash(&mut self, hash: [u8; SHA384_BYTES]) {
        if let Some(pos) = self.extended_ring.iter().position(|h| h == &hash) {
            self.extended_ring.remove(pos);
        } else if self.extended_ring.len() >= EXTENDED_CLIPBOARD_TOMBSTONE_CAPACITY {
            self.extended_ring.pop_front();
        }
        self.extended_ring.push_back(hash);
    }

    /// Unconditionally tombstones both raw and CRLF-normalized SHA-384 digests of `utf8_bytes`,
    /// regardless of whether `sensitive_active` flipped `false` milliseconds earlier.
    pub fn tombstone_sensitive_bytes(&mut self, utf8_bytes: &[u8]) {
        if utf8_bytes.is_empty() {
            return;
        }
        let prev = self.inner.is_sensitive_active();
        self.inner.set_sensitive_active(true);
        let _ = self.inner.should_sync_clipboard_bytes(utf8_bytes);
        let norm = normalize_clipboard_bytes_for_tombstone(utf8_bytes);
        if norm.as_ref() != utf8_bytes {
            let _ = self.inner.should_sync_clipboard_bytes(norm.as_ref());
        }
        self.inner.set_sensitive_active(prev);

        let raw_hash = sha384_bytes(utf8_bytes);
        self.insert_ring_hash(raw_hash);
        if norm.as_ref() != utf8_bytes {
            let norm_hash = sha384_bytes(norm.as_ref());
            self.insert_ring_hash(norm_hash);
        }
    }

    /// Read-only check: returns `true` iff `utf8_bytes` (raw or CRLF-normalized) matches any
    /// recorded sensitive-period tombstone. NEVER mutates the tombstone set.
    #[must_use]
    pub fn is_tombstoned(&self, utf8_bytes: &[u8]) -> bool {
        if utf8_bytes.is_empty() {
            return false;
        }
        let raw_hash = sha384_bytes(utf8_bytes);
        if self.extended_ring.contains(&raw_hash) {
            return true;
        }
        let norm = normalize_clipboard_bytes_for_tombstone(utf8_bytes);
        if norm.as_ref() != utf8_bytes {
            let norm_hash = sha384_bytes(norm.as_ref());
            if self.extended_ring.contains(&norm_hash) {
                return true;
            }
        }
        false
    }

    /// Evaluates a local clipboard item: when sensitive mode is active, tombstones it (raw + CRLF
    /// normalized) and returns `false`; otherwise returns `true` iff not previously tombstoned.
    pub fn should_sync_clipboard_bytes(&mut self, utf8_bytes: &[u8]) -> bool {
        if self.is_sensitive_active() {
            self.tombstone_sensitive_bytes(utf8_bytes);
            return false;
        }
        if self.is_tombstoned(utf8_bytes) {
            return false;
        }
        let norm = normalize_clipboard_bytes_for_tombstone(utf8_bytes);
        self.inner.should_sync_clipboard_bytes(utf8_bytes)
            && self.inner.should_sync_clipboard_bytes(norm.as_ref())
    }

    #[must_use]
    pub fn tombstone_count(&self) -> usize {
        self.extended_ring.len()
    }
}

/// HTTP header name enforced on all cloud control-plane and relay APIs (except `GET /ping`).
pub const CNIME_PROTO_HTTP_HEADER: &str = "X-CNIME-Proto";

/// Canonical ASCII header value for [`CNIME_PROTO_HTTP_HEADER`].
pub const CNIME_PROTO_HTTP_HEADER_VALUE: &str = "2";

/// QR pairing URI format version (`cnime://pair?v=3&pv=2&...`).
pub const CNIME_QR_PAIR_URI_VERSION: u16 = 3;

/// Canonical JSON error code returned on HTTP `426 Upgrade Required` and `PairAckV3.reason`
/// when a peer or cloud node rejects a mismatched protocol version.
pub const CNIME_PROTOCOL_MISMATCH_CODE: &str = "protocol_version_mismatch";

/// Node-level cooldown duration applied after an authoritative `426 protocol_version_mismatch`
/// or WS close `4004` so rolling cloud upgrades never permanently lock out a resident process.
pub const NODE_PROTO_MISMATCH_COOLDOWN: Duration = Duration::from_secs(60 * 60);

/// Maximum `Retry-After` pause respected by clients on HTTP `429` / `503`.
pub const MAX_RETRY_AFTER_SECS: u64 = 3600;

/// Returns the local binary's authoritative network protocol version (`2`).
#[must_use]
pub const fn local_net_protocol_version() -> u16 {
    CNIME_NET_PROTOCOL_VERSION
}

/// Explicit single-transport modality requested in `POST /api/v1/ime/relay/open`
/// and echoed in `RelayOpenResponse` / `SignalRelayInvite`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RelayTransportKind {
    Udp,
    #[default]
    Wss,
}

impl RelayTransportKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Udp => "udp",
            Self::Wss => "wss",
        }
    }

    #[must_use]
    pub fn from_wire_str(raw: &str) -> Option<Self> {
        match raw.trim() {
            "udp" => Some(Self::Udp),
            "wss" => Some(Self::Wss),
            _ => None,
        }
    }
}

impl Display for RelayTransportKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Typed `direct_fail_reason` slug shared across mobile link-state diagnostics and cloud topology.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectFailReason {
    LanTimeout,
    Ipv6Unavailable,
    StunBlocked,
    SymmetricNat,
    RelayPairTimeout,
    RelayUnreachable,
    PeerOffline,
    NetworkLost,
    Cooldown,
    DialFailed,
    ProtocolVersionMismatch,
}

impl DirectFailReason {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LanTimeout => "lan_timeout",
            Self::Ipv6Unavailable => "ipv6_unavailable",
            Self::StunBlocked => "stun_blocked",
            Self::SymmetricNat => "symmetric_nat",
            Self::RelayPairTimeout => "relay_pair_timeout",
            Self::RelayUnreachable => "relay_unreachable",
            Self::PeerOffline => "peer_offline",
            Self::NetworkLost => "network_lost",
            Self::Cooldown => "cooldown",
            Self::DialFailed => "dial_failed",
            Self::ProtocolVersionMismatch => CNIME_PROTOCOL_MISMATCH_CODE,
        }
    }

    #[must_use]
    pub fn from_wire_str(raw: &str) -> Option<Self> {
        match raw.trim() {
            "lan_timeout" => Some(Self::LanTimeout),
            "ipv6_unavailable" => Some(Self::Ipv6Unavailable),
            "stun_blocked" => Some(Self::StunBlocked),
            "symmetric_nat" => Some(Self::SymmetricNat),
            "relay_pair_timeout" => Some(Self::RelayPairTimeout),
            "relay_unreachable" => Some(Self::RelayUnreachable),
            "peer_offline" => Some(Self::PeerOffline),
            "network_lost" => Some(Self::NetworkLost),
            "cooldown" => Some(Self::Cooldown),
            "dial_failed" => Some(Self::DialFailed),
            "protocol_version_mismatch" => Some(Self::ProtocolVersionMismatch),
            _ => None,
        }
    }
}

impl Display for DirectFailReason {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parses an HTTP `Retry-After` delta-seconds header value, clamped to [`MAX_RETRY_AFTER_SECS`].
#[must_use]
pub fn parse_retry_after_secs(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parsed = trimmed.parse::<u64>().ok()?;
    Some(parsed.min(MAX_RETRY_AFTER_SECS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_constants_and_enums_match_v2_contract() {
        assert_eq!(local_net_protocol_version(), 2);
        assert_eq!(CNIME_NET_PROTOCOL_VERSION, 2);
        assert_eq!(CNIME_PROTO_HTTP_HEADER, "X-CNIME-Proto");
        assert_eq!(CNIME_PROTO_HTTP_HEADER_VALUE, "2");
        assert_eq!(CNIME_QR_PAIR_URI_VERSION, 3);
        assert_eq!(
            DirectFailReason::ProtocolVersionMismatch.as_str(),
            "protocol_version_mismatch"
        );
        assert_eq!(
            DirectFailReason::from_wire_str("protocol_version_mismatch"),
            Some(DirectFailReason::ProtocolVersionMismatch)
        );
        assert_eq!(RelayTransportKind::Udp.as_str(), "udp");
        assert_eq!(RelayTransportKind::Wss.as_str(), "wss");
        assert_eq!(parse_retry_after_secs("120"), Some(120));
        assert_eq!(parse_retry_after_secs("99999"), Some(MAX_RETRY_AFTER_SECS));
        assert_eq!(parse_retry_after_secs("not-a-number"), None);
    }
}
