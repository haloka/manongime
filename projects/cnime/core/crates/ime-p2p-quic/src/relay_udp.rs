#![forbid(unsafe_code)]

//! Domain-agnostic Tier-3.5 bare UDP encrypted relay (`CNUR` v2) client and virtual Quinn
//! `AsyncUdpSocket` slot bridge (`P2pStunMuxHandle` / `RelaySlotGuard`).
//!
//! Zero IME / Passport coupling so the same stateless 3-step anti-amplification UDP relay
//! engine can be reused directly by future low-latency mini-SDR transports.

use std::collections::VecDeque;
use std::fmt::{self, Formatter};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::rand as aws_rand;
pub use sdr_udp_relay::{
    CalleeRelayInviteDedupCache, CnurV3BoundInfo, CnurV3ClientConfig, CnurV3RelayClientHandle,
    CnurV3RelayEvent, CnurV3SessionCredentials, CnurV3UdpRelayClient, OsQuinnUdpIo,
    compute_cnur_v3_initial_rtt,
};
pub use sdr_wire::{
    CNUR_BIND_ACK_BYTES, CNUR_BIND_CHALLENGE_BYTES, CNUR_BIND_CONFIRM_BYTES,
    CNUR_BIND_FLAG_PEER_BOUND, CNUR_BIND_REQ_BYTES, CNUR_BINDING_KEY_BYTES, CNUR_COOKIE_BYTES,
    CNUR_DATA_HEADER_BYTES, CNUR_MAC_BYTES, CNUR_MAGIC, CNUR_MAX_DATA_PAYLOAD_BYTES,
    CNUR_MAX_WIRE_BYTES, CNUR_NONCE_BYTES, CNUR_SESSION_TOKEN_BYTES, CNUR_TYPE_BIND_ACK,
    CNUR_TYPE_BIND_CHALLENGE, CNUR_TYPE_BIND_CONFIRM, CNUR_TYPE_BIND_REQ, CNUR_TYPE_DATA,
    CNUR_VERSION, CnurBindAck, CnurBindChallenge, CnurBindConfirm, CnurBindReq, CnurBindingKey,
    CnurDomainConfig, CnurSessionToken, CnurV3Key, CnurV3ObfKey, CnurV3Token, normalize_udp_addr,
};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use zeroize::Zeroize;

use crate::passport::{decode_strict_b64url, is_cgnat_100_64_ipv4};
use crate::relay_ws::RelayError;
use crate::stun_mux::{LeasedPacketBuf, P2pStunMuxHandle, RelaySlotGuard, is_virtual_relay_addr, is_virtual_relay_ip};

pub const CNUR_COOKIE_DOMAIN: &[u8] = sdr_wire::CNUR_COOKIE_DOMAIN_CNIME_V2;
pub const CNUR_CONFIRM_DOMAIN: &[u8] = sdr_wire::CNUR_CONFIRM_DOMAIN_CNIME_V2;
pub const CNUR_ACK_DOMAIN: &[u8] = sdr_wire::CNUR_ACK_DOMAIN_CNIME_V2;

pub const CNUR_DEFAULT_IDLE_TIMEOUT: Duration = sdr_udp_relay::CNUR_DEFAULT_IDLE_TIMEOUT;
pub const CNUR_DEFAULT_KEEPALIVE_REBIND_INTERVAL: Duration = Duration::from_secs(15);
pub const CNUR_SILENCE_REBIND_THRESHOLD: Duration = Duration::from_secs(3);
pub const CNUR_BIND_RETRY_INTERVAL: Duration = Duration::from_millis(200);
pub const CNUR_DEFAULT_HANDSHAKE_TIMEOUT: Duration = sdr_udp_relay::CNUR_DEFAULT_HANDSHAKE_TIMEOUT;
const CNUR_RECV_BUF_BYTES: usize = 1500;
const CNUR_MAX_EARLY_DATA_FRAMES: usize = 16;

/// `ime_free` tier directional wire rate ceiling (`2 MiB/s`, `190 §6.4(3)`).
pub const IME_FREE_WIRE_RATE_CAP_BPS: u64 = 2 * 1024 * 1024;

/// Spawns a `:3479` `CNUR v3` full-packet-whitened UDP relay client directly on `sdr-udp-relay`
/// using a fresh matching OS UDP socket (`OsQuinnUdpIo`) and a `sdr_udp_relay::RelaySlotGuard`.
pub fn spawn_cnur_v3_relay_client(
    creds: CnurV3SessionCredentials,
    mut cfg: CnurV3ClientConfig,
    slot: sdr_udp_relay::RelaySlotGuard,
    event_tx: Option<mpsc::UnboundedSender<CnurV3RelayEvent>>,
) -> Result<CnurV3RelayClientHandle, RelayError> {
    if is_virtual_relay_ip(creds.relay_addr.ip()) {
        return Err(RelayError::InvalidUrl(
            "CNUR v3 relay_addr cannot be in virtual relay subnet".to_owned(),
        ));
    }
    if cfg.wire_rate_cap_bps.is_none() {
        cfg.wire_rate_cap_bps = Some(IME_FREE_WIRE_RATE_CAP_BPS);
    }
    let bind_addr = match creds.relay_addr {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let io = OsQuinnUdpIo::bind(bind_addr)
        .map_err(|e| RelayError::Io(format!("CNUR v3 UDP bind failed: {}", e.kind())))?;
    CnurV3UdpRelayClient::spawn(Arc::new(io), creds, cfg, slot, event_tx)
        .map_err(|e| RelayError::Protocol(e.to_string()))
}

/// Builds move-only `CnurV3SessionCredentials` from strict base64url strings after caller/callee
/// cross-verification against `VerifiedSdrRelayMapV3::resolve_relay_udp_v3_target`.
pub fn build_cnur_v3_credentials(
    relay_addr: SocketAddr,
    token_b64: &str,
    key_b64: &str,
    obf_key: [u8; 32],
    server_open_unix_sec: u64,
    max_payload_bytes: usize,
    idle_timeout_s: u64,
) -> Result<CnurV3SessionCredentials, RelayError> {
    let mut tok_vec = decode_strict_b64url(token_b64.trim())
        .map_err(|_| RelayError::Protocol("invalid CNUR v3 session token base64url".to_owned()))?;
    let tok_arr: [u8; sdr_wire::CNUR_V3_TOKEN_BYTES] = tok_vec
        .as_slice()
        .try_into()
        .map_err(|_| RelayError::Protocol("CNUR v3 session token must be 8 bytes".to_owned()))?;
    tok_vec.zeroize();

    let mut key_vec = decode_strict_b64url(key_b64.trim())
        .map_err(|_| RelayError::Protocol("invalid CNUR v3 binding key base64url".to_owned()))?;
    let key_arr: [u8; sdr_wire::CNUR_V3_KEY_BYTES] = key_vec
        .as_slice()
        .try_into()
        .map_err(|_| RelayError::Protocol("CNUR v3 binding key must be 32 bytes".to_owned()))?;
    key_vec.zeroize();

    let effective_payload = if max_payload_bytes == 0 {
        sdr_wire::CNUR_V3_MAX_QUIC_PAYLOAD_BYTES
    } else {
        max_payload_bytes
            .min(sdr_wire::CNUR_V3_MAX_QUIC_PAYLOAD_BYTES)
            .max(1)
    };
    let idle_timeout = if idle_timeout_s == 0 {
        CNUR_DEFAULT_IDLE_TIMEOUT
    } else {
        Duration::from_secs(idle_timeout_s.clamp(10, 600))
    };

    Ok(CnurV3SessionCredentials {
        relay_addr: normalize_udp_addr(relay_addr),
        role_token: CnurV3Token::new(tok_arr),
        role_key: CnurV3Key::new(key_arr),
        relay_obf_key: CnurV3ObfKey::new(obf_key),
        server_open_unix_sec,
        max_payload_bytes: effective_payload,
        idle_timeout,
    })
}

/// Session parameters required to establish and maintain a `CNUR` v2 bare UDP relay binding.
#[derive(Clone)]
pub struct CnurSessionCredentials {
    pub relay_addr: SocketAddr,
    pub session_token: CnurSessionToken,
    pub binding_key: CnurBindingKey,
    pub max_payload_bytes: usize,
    pub idle_timeout: Duration,
}

impl fmt::Debug for CnurSessionCredentials {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("CnurSessionCredentials")
            .field("relay_addr", &"<redacted>")
            .field("session_token", &self.session_token)
            .field("binding_key", &self.binding_key)
            .field("max_payload_bytes", &self.max_payload_bytes)
            .field("idle_timeout", &self.idle_timeout)
            .finish()
    }
}

impl CnurSessionCredentials {
    /// Decodes strict unpadded base64url `udp_session_token_b64` (16B) and
    /// `udp_binding_key_b64` (32B) into zeroize-on-drop credentials.
    pub fn from_b64url(
        relay_addr: SocketAddr,
        token_b64: &str,
        key_b64: &str,
        max_payload_bytes: usize,
        idle_timeout_s: u64,
    ) -> Result<Self, RelayError> {
        let mut tok_vec = decode_strict_b64url(token_b64.trim())
            .map_err(|_| RelayError::Protocol("invalid CNUR session token base64url".to_owned()))?;
        let tok_arr: [u8; CNUR_SESSION_TOKEN_BYTES] = tok_vec
            .as_slice()
            .try_into()
            .map_err(|_| RelayError::Protocol("CNUR session token must be 16 bytes".to_owned()))?;
        tok_vec.zeroize();

        let mut key_vec = decode_strict_b64url(key_b64.trim())
            .map_err(|_| RelayError::Protocol("invalid CNUR binding key base64url".to_owned()))?;
        let key_arr: [u8; CNUR_BINDING_KEY_BYTES] = key_vec
            .as_slice()
            .try_into()
            .map_err(|_| RelayError::Protocol("CNUR binding key must be 32 bytes".to_owned()))?;
        key_vec.zeroize();

        let max_data_by_wire = CNUR_MAX_WIRE_BYTES.saturating_sub(CNUR_DATA_HEADER_BYTES);
        let effective_payload_cap = if max_payload_bytes == 0 {
            CNUR_MAX_DATA_PAYLOAD_BYTES
        } else if max_payload_bytes <= max_data_by_wire {
            // Control plane specified the inner QUIC payload ceiling (e.g. 1200 or 1210).
            max_payload_bytes.min(CNUR_MAX_DATA_PAYLOAD_BYTES).max(1)
        } else {
            // Control plane specified the total CNUR UDP wire ceiling (e.g. 1232 or 1500).
            max_payload_bytes
                .saturating_sub(CNUR_DATA_HEADER_BYTES)
                .min(CNUR_MAX_DATA_PAYLOAD_BYTES)
                .max(1)
        };
        let idle_timeout = if idle_timeout_s == 0 {
            CNUR_DEFAULT_IDLE_TIMEOUT
        } else {
            Duration::from_secs(idle_timeout_s.clamp(10, 600))
        };

        Ok(Self {
            relay_addr: normalize_udp_addr(relay_addr),
            session_token: CnurSessionToken::new(tok_arr),
            binding_key: CnurBindingKey::new(key_arr),
            max_payload_bytes: effective_payload_cap,
            idle_timeout,
        })
    }
}

/// Delegates `CNUR v2` stateless cookie derivation to `sdr_wire::cnur` (`cnime_v2_compat`).
#[must_use]
pub fn compute_cnur_cookie24(
    cookie_key: &[u8; 32],
    src_addr: SocketAddr,
    session_token: &[u8; CNUR_SESSION_TOKEN_BYTES],
    client_nonce: &[u8; CNUR_NONCE_BYTES],
    rebind_seq: u64,
    time_bucket: u64,
) -> [u8; CNUR_COOKIE_BYTES] {
    sdr_wire::compute_cnur_cookie24(
        &CnurDomainConfig::cnime_v2_compat(),
        cookie_key,
        src_addr,
        session_token,
        client_nonce,
        rebind_seq,
        time_bucket,
    )
}

/// Delegates `CNUR v2` `BIND_CONFIRM` MAC computation to `sdr_wire::cnur` (`cnime_v2_compat`).
#[must_use]
pub fn compute_cnur_confirm_mac(
    binding_key: &[u8; CNUR_BINDING_KEY_BYTES],
    client_nonce: &[u8; CNUR_NONCE_BYTES],
    cookie: &[u8; CNUR_COOKIE_BYTES],
    rebind_seq: u64,
    session_token: &[u8; CNUR_SESSION_TOKEN_BYTES],
) -> [u8; CNUR_MAC_BYTES] {
    sdr_wire::compute_cnur_confirm_mac(
        &CnurDomainConfig::cnime_v2_compat(),
        binding_key,
        client_nonce,
        cookie,
        rebind_seq,
        session_token,
    )
}

/// Delegates `CNUR v2` `BIND_ACK` MAC computation to `sdr_wire::cnur` (`cnime_v2_compat`).
#[must_use]
pub fn compute_cnur_ack_mac(
    binding_key: &[u8; CNUR_BINDING_KEY_BYTES],
    target_rebind_seq: u64,
    flags: u8,
    target_token: &[u8; CNUR_SESSION_TOKEN_BYTES],
) -> [u8; CNUR_MAC_BYTES] {
    sdr_wire::compute_cnur_ack_mac(
        &CnurDomainConfig::cnime_v2_compat(),
        binding_key,
        target_rebind_seq,
        flags,
        target_token,
    )
}

pub fn encode_bind_req(
    session_token: &[u8; CNUR_SESSION_TOKEN_BYTES],
    client_nonce: &[u8; CNUR_NONCE_BYTES],
    rebind_seq: u64,
) -> Result<[u8; CNUR_BIND_REQ_BYTES], RelayError> {
    sdr_wire::encode_bind_req(session_token, client_nonce, rebind_seq)
        .map_err(|e| RelayError::Protocol(e.to_string()))
}

pub fn decode_bind_req(pkt: &[u8]) -> Result<CnurBindReq, RelayError> {
    sdr_wire::decode_bind_req(pkt).map_err(|e| RelayError::Protocol(e.to_string()))
}

#[must_use]
pub fn encode_bind_challenge(
    session_token: &[u8; CNUR_SESSION_TOKEN_BYTES],
    client_nonce: &[u8; CNUR_NONCE_BYTES],
    cookie: &[u8; CNUR_COOKIE_BYTES],
) -> [u8; CNUR_BIND_CHALLENGE_BYTES] {
    sdr_wire::encode_bind_challenge(session_token, client_nonce, cookie)
}

pub fn decode_bind_challenge(pkt: &[u8]) -> Result<CnurBindChallenge, RelayError> {
    sdr_wire::decode_bind_challenge(pkt).map_err(|e| RelayError::Protocol(e.to_string()))
}

pub fn encode_bind_confirm(
    session_token: &[u8; CNUR_SESSION_TOKEN_BYTES],
    binding_key: &[u8; CNUR_BINDING_KEY_BYTES],
    client_nonce: &[u8; CNUR_NONCE_BYTES],
    cookie: &[u8; CNUR_COOKIE_BYTES],
    rebind_seq: u64,
) -> Result<[u8; CNUR_BIND_CONFIRM_BYTES], RelayError> {
    sdr_wire::encode_bind_confirm(
        &CnurDomainConfig::cnime_v2_compat(),
        session_token,
        binding_key,
        client_nonce,
        cookie,
        rebind_seq,
    )
    .map_err(|e| RelayError::Protocol(e.to_string()))
}

pub fn decode_and_verify_bind_confirm(
    pkt: &[u8],
    binding_key: &[u8; CNUR_BINDING_KEY_BYTES],
) -> Result<CnurBindConfirm, RelayError> {
    sdr_wire::decode_and_verify_bind_confirm(
        &CnurDomainConfig::cnime_v2_compat(),
        pkt,
        binding_key,
    )
    .map_err(|e| RelayError::Protocol(e.to_string()))
}

pub fn encode_bind_ack(
    target_token: &[u8; CNUR_SESSION_TOKEN_BYTES],
    target_key: &[u8; CNUR_BINDING_KEY_BYTES],
    target_rebind_seq: u64,
    flags: u8,
) -> Result<[u8; CNUR_BIND_ACK_BYTES], RelayError> {
    sdr_wire::encode_bind_ack(
        &CnurDomainConfig::cnime_v2_compat(),
        target_token,
        target_key,
        target_rebind_seq,
        flags,
    )
    .map_err(|e| RelayError::Protocol(e.to_string()))
}

pub fn decode_and_verify_bind_ack(
    pkt: &[u8],
    expected_token: &[u8; CNUR_SESSION_TOKEN_BYTES],
    binding_key: &[u8; CNUR_BINDING_KEY_BYTES],
) -> Result<CnurBindAck, RelayError> {
    sdr_wire::decode_and_verify_bind_ack(
        &CnurDomainConfig::cnime_v2_compat(),
        pkt,
        expected_token,
        binding_key,
    )
    .map_err(|e| RelayError::Protocol(e.to_string()))
}

pub fn encode_data_frame(
    session_token: &[u8; CNUR_SESSION_TOKEN_BYTES],
    payload: &[u8],
    max_payload_bytes: usize,
) -> Result<Vec<u8>, RelayError> {
    let payload_cap = max_payload_bytes.min(CNUR_MAX_DATA_PAYLOAD_BYTES);
    sdr_wire::encode_data_frame(session_token, payload, payload_cap).map_err(|_| {
        RelayError::FrameTooLarge {
            len: payload.len(),
            max: payload_cap,
        }
    })
}

pub fn decode_data_frame<'a>(
    pkt: &'a [u8],
    expected_token: &[u8; CNUR_SESSION_TOKEN_BYTES],
) -> Result<&'a [u8], RelayError> {
    sdr_wire::decode_data_frame(pkt, expected_token)
        .map_err(|e| RelayError::Protocol(e.to_string()))
}

/// Resolves a `RelayMap`-validated `udp_relay_addr` (`ip:port` or `host:port`) into a concrete
/// UDP `SocketAddr`, rejecting virtual `198.18.0.0/15`, port 0, unspecified, multicast, and in
/// production (`!allow_dev`) all non-public/special addresses (`0.0.0.0/8`, loopback, RFC 1918
/// private, link-local, `240.0.0.0/4` reserved/broadcast, CGNAT `100.64.0.0/10`, IPv6 ULA
/// `fc00::/7`, IPv6 link-local `fe80::/10`, deprecated site-local `fec0::/10`, NAT64
/// `64:ff9b::/96` & `64:ff9b:1::/48`, 6to4 `2002::/16`, and IPv4-mapped IPv6 equivalents) to
/// block DNS-rebinding SSRF.
pub async fn resolve_udp_relay_addr(
    addr_spec: &str,
    allow_dev: bool,
) -> Result<SocketAddr, RelayError> {
    let trimmed = addr_spec.trim();
    if trimmed.is_empty() {
        return Err(RelayError::InvalidUrl("empty udp_relay_addr".to_owned()));
    }
    let is_allowed = |sa: SocketAddr| -> bool {
        let norm = normalize_udp_addr(sa);
        if norm.port() == 0
            || is_virtual_relay_addr(norm)
            || norm.ip().is_unspecified()
            || norm.ip().is_multicast()
        {
            return false;
        }
        match norm.ip() {
            IpAddr::V4(v4) => {
                let oct0 = v4.octets()[0];
                if oct0 == 0 || oct0 >= 240 || v4.is_broadcast() || v4.is_link_local() {
                    return false;
                }
                if !allow_dev
                    && (v4.is_loopback() || v4.is_private() || is_cgnat_100_64_ipv4(v4))
                {
                    return false;
                }
            }
            IpAddr::V6(v6) => {
                let segs = v6.segments();
                let seg0 = segs[0];
                let is_ula = (seg0 & 0xfe00) == 0xfc00;
                let is_link_local = (seg0 & 0xffc0) == 0xfe80;
                let is_site_local = (seg0 & 0xffc0) == 0xfec0;
                let is_nat64_well_known = seg0 == 0x0064
                    && segs[1] == 0xff9b
                    && segs[2] == 0
                    && segs[3] == 0
                    && segs[4] == 0
                    && segs[5] == 0;
                let is_nat64_local = seg0 == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001;
                let is_6to4 = seg0 == 0x2002;
                if is_link_local {
                    return false;
                }
                if !allow_dev
                    && (v6.is_loopback()
                        || is_ula
                        || is_site_local
                        || is_nat64_well_known
                        || is_nat64_local
                        || is_6to4)
                {
                    return false;
                }
            }
        }
        true
    };
    if let Ok(literal) = trimmed.parse::<SocketAddr>() {
        let norm = normalize_udp_addr(literal);
        if is_allowed(norm) {
            return Ok(norm);
        }
        return Err(RelayError::InvalidUrl(
            "disallowed literal udp_relay_addr".to_owned(),
        ));
    }
    let resolved = tokio::net::lookup_host(trimmed)
        .await
        .map_err(|_| RelayError::Io("failed to resolve udp_relay_addr".to_owned()))?;
    let mut fallback_v6: Option<SocketAddr> = None;
    for candidate in resolved {
        let norm = normalize_udp_addr(candidate);
        if !is_allowed(norm) {
            continue;
        }
        if norm.is_ipv4() {
            return Ok(norm);
        }
        if fallback_v6.is_none() {
            fallback_v6 = Some(norm);
        }
    }
    fallback_v6.ok_or_else(|| RelayError::InvalidUrl("no valid resolved udp_relay_addr".to_owned()))
}

async fn bind_matching_udp_socket(relay_addr: SocketAddr) -> Result<UdpSocket, RelayError> {
    let bind_addr = match relay_addr {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    UdpSocket::bind(bind_addr)
        .await
        .map_err(|e| RelayError::Io(format!("CNUR UDP bind failed: {}", e.kind())))
}

fn random_nonce16() -> Result<[u8; CNUR_NONCE_BYTES], RelayError> {
    let mut nonce = [0_u8; CNUR_NONCE_BYTES];
    aws_rand::fill(&mut nonce).map_err(|_| RelayError::Io("CNUR CSPRNG failure".to_owned()))?;
    Ok(nonce)
}

const CNUR_REBIND_EXHAUST_BACKOFF_INITIAL: Duration = Duration::from_secs(2);
const CNUR_REBIND_EXHAUST_BACKOFF_MAX: Duration = Duration::from_secs(15);

#[derive(Clone, Copy)]
struct PendingRebindState {
    rebind_seq: u64,
    client_nonce: [u8; CNUR_NONCE_BYTES],
    confirm_pkt: Option<[u8; CNUR_BIND_CONFIRM_BYTES]>,
    last_tx: Instant,
    retries: u8,
}

/// Active `CNUR` v2 bare UDP relay client maintaining a dedicated OS UDP socket, stateless
/// 3-step binding (`rebind_seq >= 1`), periodic 15s / 3s-silence NAT keep-alive rebinding,
/// and optional local-port roaming rebind.
pub struct CnurUdpRelayClient {
    sock: UdpSocket,
    creds: CnurSessionCredentials,
    /// Highest server-acknowledged `rebind_seq`.
    rebind_seq: u64,
    /// Strictly monotonic next outbound `rebind_seq` (starts at `1` and advances before every
    /// new round regardless of whether the prior round's `BIND_ACK` arrived, preventing stale-seq
    /// livelock when a single `BIND_ACK` is lost on a lossy 5G path).
    next_rebind_seq: u64,
    peer_bound: bool,
    last_rx: Instant,
    last_data_rx: Instant,
    last_rebind: Instant,
    early_rx: VecDeque<Vec<u8>>,
    keepalive_rebind_interval: Duration,
    silence_rebind_threshold: Duration,
    rebind_backoff_initial: Duration,
}

impl CnurUdpRelayClient {
    fn alloc_rebind_seq(&mut self) -> u64 {
        let seq = self
            .next_rebind_seq
            .max(self.rebind_seq.saturating_add(1))
            .max(1);
        self.next_rebind_seq = seq.saturating_add(1);
        seq
    }

    /// Performs the 3-step `CNUR` v2 stateless cookie bind (`BIND_REQ -> BIND_CHALLENGE ->
    /// BIND_CONFIRM -> BIND_ACK`) on a fresh local UDP socket within `timeout`.
    ///
    /// When `wait_for_peer_bound == true`, keeps awaiting the server's asynchronous peer-ready
    /// `BIND_ACK (flags & 0x01 != 0)` (or first valid `DATA` packet, buffered cleanly for QUIC)
    /// within the same `timeout` budget.
    pub async fn bind_and_wait_peer(
        creds: CnurSessionCredentials,
        wait_for_peer_bound: bool,
        timeout: Duration,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<Self, RelayError> {
        if is_virtual_relay_ip(creds.relay_addr.ip()) {
            return Err(RelayError::InvalidUrl(
                "CNUR relay_addr cannot be in virtual relay subnet".to_owned(),
            ));
        }
        let sock = bind_matching_udp_socket(creds.relay_addr).await?;
        let now = Instant::now();
        let mut client = Self {
            sock,
            creds,
            rebind_seq: 0,
            next_rebind_seq: 1,
            peer_bound: false,
            last_rx: now,
            last_data_rx: now,
            last_rebind: now,
            early_rx: VecDeque::new(),
            keepalive_rebind_interval: CNUR_DEFAULT_KEEPALIVE_REBIND_INTERVAL,
            silence_rebind_threshold: CNUR_SILENCE_REBIND_THRESHOLD,
            rebind_backoff_initial: CNUR_REBIND_EXHAUST_BACKOFF_INITIAL,
        };
        let initial_seq = client.alloc_rebind_seq();
        client
            .perform_bind_round(initial_seq, wait_for_peer_bound, timeout, &mut cancel_rx)
            .await?;
        client.last_data_rx = Instant::now();
        Ok(client)
    }

    #[must_use]
    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.sock.local_addr().ok()
    }

    #[must_use]
    pub const fn rebind_seq(&self) -> u64 {
        self.rebind_seq
    }

    #[must_use]
    pub const fn peer_bound(&self) -> bool {
        self.peer_bound
    }

    #[cfg(test)]
    pub(crate) fn set_test_rebind_timings(
        &mut self,
        keepalive_interval: Duration,
        silence_threshold: Duration,
        backoff_initial: Duration,
    ) {
        self.keepalive_rebind_interval = keepalive_interval;
        self.silence_rebind_threshold = silence_threshold;
        self.rebind_backoff_initial = backoff_initial;
    }

    /// Rebinds onto a brand-new local ephemeral UDP port (simulating/recovering from 5G CGNAT
    /// port rotation or network roam) using a strictly incremented `rebind_seq`.
    pub async fn roam_to_fresh_local_port(
        &mut self,
        timeout: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<u64, RelayError> {
        let new_sock = bind_matching_udp_socket(self.creds.relay_addr).await?;
        self.sock = new_sock;
        let next_seq = self.alloc_rebind_seq();
        self.perform_bind_round(next_seq, false, timeout, cancel_rx)
            .await?;
        Ok(self.rebind_seq)
    }

    async fn perform_bind_round(
        &mut self,
        target_seq: u64,
        wait_for_peer_bound: bool,
        timeout: Duration,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Result<(), RelayError> {
        let deadline = Instant::now() + timeout;
        let nonce = random_nonce16()?;
        let req_pkt = encode_bind_req(self.creds.session_token.as_bytes(), &nonce, target_seq)?;
        let mut confirm_pkt: Option<[u8; CNUR_BIND_CONFIRM_BYTES]> = None;
        let mut self_acked = false;

        let _ = self.sock.send_to(&req_pkt, self.creds.relay_addr).await;
        let mut next_retry = Instant::now() + CNUR_BIND_RETRY_INTERVAL;
        let mut rx_buf = [0_u8; CNUR_RECV_BUF_BYTES];

        loop {
            if *cancel_rx.borrow() {
                return Err(RelayError::Closed {
                    code: None,
                    reason: "cancelled".to_owned(),
                });
            }
            if self_acked && (!wait_for_peer_bound || self.peer_bound) {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(RelayError::ReadyTimeout);
            }
            let wake_at = if self_acked {
                deadline
            } else {
                next_retry.min(deadline)
            };
            let wait_dur = wake_at.saturating_duration_since(now);

            tokio::select! {
                biased;
                changed = cancel_rx.changed() => {
                    if changed.is_err() || *cancel_rx.borrow() {
                        return Err(RelayError::Closed {
                            code: None,
                            reason: "cancelled".to_owned(),
                        });
                    }
                }
                recv = self.sock.recv_from(&mut rx_buf) => {
                    let Ok((n, from)) = recv else {
                        continue;
                    };
                    if normalize_udp_addr(from) != self.creds.relay_addr || n < 6 {
                        continue;
                    }
                    let pkt = &rx_buf[..n];
                    if &pkt[0..4] != CNUR_MAGIC || pkt[4] != CNUR_VERSION {
                        continue;
                    }
                    match pkt[5] {
                        CNUR_TYPE_BIND_CHALLENGE if !self_acked => {
                            if let Ok(ch) = decode_bind_challenge(pkt)
                                && verify_slices_are_equal(
                                    &ch.session_token,
                                    self.creds.session_token.as_bytes(),
                                ).is_ok()
                                && verify_slices_are_equal(&ch.client_nonce, &nonce).is_ok()
                            {
                                let conf = encode_bind_confirm(
                                    self.creds.session_token.as_bytes(),
                                    self.creds.binding_key.as_bytes(),
                                    &nonce,
                                    &ch.cookie,
                                    target_seq,
                                )?;
                                let _ = self.sock.send_to(&conf, self.creds.relay_addr).await;
                                confirm_pkt = Some(conf);
                                next_retry = Instant::now() + CNUR_BIND_RETRY_INTERVAL;
                            }
                        }
                        CNUR_TYPE_BIND_ACK => {
                            if let Ok(ack) = decode_and_verify_bind_ack(
                                pkt,
                                self.creds.session_token.as_bytes(),
                                self.creds.binding_key.as_bytes(),
                            ) && ack.target_rebind_seq >= target_seq
                            {
                                self.rebind_seq = ack.target_rebind_seq;
                                self.last_rx = Instant::now();
                                self.last_rebind = self.last_rx;
                                self_acked = true;
                                if ack.peer_bound() {
                                    self.peer_bound = true;
                                }
                            }
                        }
                        CNUR_TYPE_DATA if self_acked => {
                            if let Ok(payload) =
                                decode_data_frame(pkt, self.creds.session_token.as_bytes())
                            {
                                let rx_now = Instant::now();
                                self.last_rx = rx_now;
                                self.last_data_rx = rx_now;
                                self.peer_bound = true;
                                if self.early_rx.len() < CNUR_MAX_EARLY_DATA_FRAMES {
                                    self.early_rx.push_back(payload.to_vec());
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ = tokio::time::sleep(wait_dur) => {
                    if !self_acked && Instant::now() < deadline {
                        if let Some(ref conf) = confirm_pkt {
                            let _ = self.sock.send_to(conf, self.creds.relay_addr).await;
                        } else {
                            let _ = self.sock.send_to(&req_pkt, self.creds.relay_addr).await;
                        }
                        next_retry = Instant::now() + CNUR_BIND_RETRY_INTERVAL;
                    }
                }
            }
        }
    }

    pub(crate) async fn pump(
        mut self,
        slot: RelaySlotGuard,
        mut out_rx: mpsc::Receiver<LeasedPacketBuf>,
        mut closed_rx: watch::Receiver<bool>,
        mut cancel_rx: watch::Receiver<bool>,
        mut roam_rx: Option<mpsc::Receiver<()>>,
    ) -> Result<(), RelayError> {
        while let Some(early) = self.early_rx.pop_front() {
            let _ = slot.inject_inbound(early);
        }

        let mut rx_buf = [0_u8; CNUR_RECV_BUF_BYTES];
        let mut last_tx_data: Option<Instant> = None;
        let mut pending_rebind: Option<PendingRebindState> = None;
        let mut rebind_backoff_until: Option<Instant> = None;
        let mut rebind_backoff_dur = self.rebind_backoff_initial;
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            if *closed_rx.borrow() || *cancel_rx.borrow() || slot.is_closed() {
                return Ok(());
            }
            tokio::select! {
                biased;
                changed = cancel_rx.changed() => {
                    if changed.is_err() || *cancel_rx.borrow() {
                        return Ok(());
                    }
                }
                changed = closed_rx.changed() => {
                    if changed.is_err() || *closed_rx.borrow() {
                        return Ok(());
                    }
                }
                roam_evt = async {
                    match roam_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    if roam_evt.is_some() {
                        if let Ok(new_sock) = bind_matching_udp_socket(self.creds.relay_addr).await {
                            self.sock = new_sock;
                            rebind_backoff_until = None;
                            rebind_backoff_dur = self.rebind_backoff_initial;
                            if let Ok(nonce) = random_nonce16() {
                                let next_seq = self.alloc_rebind_seq();
                                if let Ok(req) = encode_bind_req(
                                    self.creds.session_token.as_bytes(),
                                    &nonce,
                                    next_seq,
                                ) {
                                    let _ = self.sock.send_to(&req, self.creds.relay_addr).await;
                                    pending_rebind = Some(PendingRebindState {
                                        rebind_seq: next_seq,
                                        client_nonce: nonce,
                                        confirm_pkt: None,
                                        last_tx: Instant::now(),
                                        retries: 0,
                                    });
                                }
                            }
                        }
                    } else {
                        roam_rx = None;
                    }
                }
                maybe_out = out_rx.recv() => {
                    let Some(payload) = maybe_out else {
                        return Ok(());
                    };
                    if let Ok(frame) = encode_data_frame(
                        self.creds.session_token.as_bytes(),
                        payload.as_slice(),
                        self.creds.max_payload_bytes,
                    ) {
                        let _ = self.sock.send_to(&frame, self.creds.relay_addr).await;
                        last_tx_data = Some(Instant::now());
                    }
                }
                recv = self.sock.recv_from(&mut rx_buf) => {
                    let Ok((n, from)) = recv else {
                        continue;
                    };
                    if normalize_udp_addr(from) != self.creds.relay_addr || n < 6 {
                        continue;
                    }
                    let pkt = &rx_buf[..n];
                    if &pkt[0..4] != CNUR_MAGIC || pkt[4] != CNUR_VERSION {
                        continue;
                    }
                    match pkt[5] {
                        CNUR_TYPE_DATA => {
                            if let Ok(payload) =
                                decode_data_frame(pkt, self.creds.session_token.as_bytes())
                            {
                                let rx_now = Instant::now();
                                self.last_rx = rx_now;
                                self.last_data_rx = rx_now;
                                self.peer_bound = true;
                                let _ = slot.inject_inbound_slice(payload);
                            }
                        }
                        CNUR_TYPE_BIND_CHALLENGE => {
                            if let Some(ref mut pending) = pending_rebind
                                && let Ok(ch) = decode_bind_challenge(pkt)
                                && verify_slices_are_equal(
                                    &ch.session_token,
                                    self.creds.session_token.as_bytes(),
                                ).is_ok()
                                && verify_slices_are_equal(&ch.client_nonce, &pending.client_nonce).is_ok()
                            {
                                if let Ok(conf) = encode_bind_confirm(
                                    self.creds.session_token.as_bytes(),
                                    self.creds.binding_key.as_bytes(),
                                    &pending.client_nonce,
                                    &ch.cookie,
                                    pending.rebind_seq,
                                ) {
                                    let _ = self.sock.send_to(&conf, self.creds.relay_addr).await;
                                    pending.confirm_pkt = Some(conf);
                                    pending.last_tx = Instant::now();
                                }
                            }
                        }
                        CNUR_TYPE_BIND_ACK => {
                            if let Ok(ack) = decode_and_verify_bind_ack(
                                pkt,
                                self.creds.session_token.as_bytes(),
                                self.creds.binding_key.as_bytes(),
                            ) {
                                self.last_rx = Instant::now();
                                if ack.peer_bound() {
                                    self.peer_bound = true;
                                }
                                if ack.target_rebind_seq >= self.rebind_seq {
                                    self.rebind_seq = ack.target_rebind_seq;
                                    self.next_rebind_seq = self
                                        .next_rebind_seq
                                        .max(ack.target_rebind_seq.saturating_add(1));
                                    self.last_rebind = self.last_rx;
                                    rebind_backoff_until = None;
                                    rebind_backoff_dur = self.rebind_backoff_initial;
                                    if pending_rebind
                                        .is_some_and(|p| p.rebind_seq <= ack.target_rebind_seq)
                                    {
                                        pending_rebind = None;
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
                _ = tick.tick() => {
                    let now = Instant::now();
                    // Enforce idle_timeout on real peer DATA (not server BIND_ACK keepalives)
                    // so an orphaned PC bridge never loops 30 minutes after the peer disconnects.
                    if now.saturating_duration_since(self.last_data_rx) >= self.creds.idle_timeout {
                        return Err(RelayError::PongTimeout);
                    }
                    if let Some(ref mut pending) = pending_rebind {
                        if now.saturating_duration_since(pending.last_tx) >= CNUR_BIND_RETRY_INTERVAL
                        {
                            if pending.retries >= 4 {
                                // Back off exponentially instead of spinning at 250ms and exhausting
                                // server handshake rate/quota buckets when a BIND_ACK is lost!
                                pending_rebind = None;
                                self.last_rebind = now;
                                rebind_backoff_until = Some(now + rebind_backoff_dur);
                                rebind_backoff_dur = rebind_backoff_dur
                                    .saturating_mul(2)
                                    .min(CNUR_REBIND_EXHAUST_BACKOFF_MAX);
                            } else {
                                // If we already received BIND_CHALLENGE, retransmit BIND_CONFIRM so
                                // the server's idempotent (seq == lastRebindSeq && src == boundAddr)
                                // fast-path immediately resends BIND_ACK without an extra RTT.
                                if let Some(ref conf) = pending.confirm_pkt {
                                    let _ = self.sock.send_to(conf, self.creds.relay_addr).await;
                                } else if let Ok(req) = encode_bind_req(
                                    self.creds.session_token.as_bytes(),
                                    &pending.client_nonce,
                                    pending.rebind_seq,
                                ) {
                                    let _ = self.sock.send_to(&req, self.creds.relay_addr).await;
                                }
                                pending.last_tx = now;
                                pending.retries = pending.retries.saturating_add(1);
                            }
                        }
                    } else if rebind_backoff_until.is_none_or(|until| now >= until) {
                        let periodic_due = now.saturating_duration_since(self.last_rebind)
                            >= self.keepalive_rebind_interval;
                        let silence_after_tx = last_tx_data.is_some_and(|tx_at| {
                            now.saturating_duration_since(tx_at) <= Duration::from_secs(5)
                                && now.saturating_duration_since(self.last_rx)
                                    >= self.silence_rebind_threshold
                                && now.saturating_duration_since(self.last_rebind)
                                    >= self.silence_rebind_threshold
                        });
                        if periodic_due || silence_after_tx {
                            if let Ok(nonce) = random_nonce16() {
                                let next_seq = self.alloc_rebind_seq();
                                if let Ok(req) = encode_bind_req(
                                    self.creds.session_token.as_bytes(),
                                    &nonce,
                                    next_seq,
                                ) {
                                    let _ = self.sock.send_to(&req, self.creds.relay_addr).await;
                                    pending_rebind = Some(PendingRebindState {
                                        rebind_seq: next_seq,
                                        client_nonce: nonce,
                                        confirm_pkt: None,
                                        last_tx: now,
                                        retries: 0,
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Spawns a full-duplex Tier-3.5 `CNUR` UDP relay bridge pumping QUIC ciphertext datagrams
/// between a bound [`CnurUdpRelayClient`] and the virtual relay slot owned by `slot`.
/// Dropping or cancelling the slot immediately tears down the bridge, reclaims the virtual
/// address, and drops+zeroizes `CnurBindingKey` / `CnurSessionToken`.
pub fn spawn_udp_relay_bridge(
    mux: P2pStunMuxHandle,
    slot: RelaySlotGuard,
    client: CnurUdpRelayClient,
    cancel_rx: watch::Receiver<bool>,
) -> JoinHandle<Result<(), RelayError>> {
    spawn_udp_relay_bridge_with_roam(mux, slot, client, cancel_rx, None)
}

pub fn spawn_udp_relay_bridge_with_roam(
    _mux: P2pStunMuxHandle,
    mut slot: RelaySlotGuard,
    client: CnurUdpRelayClient,
    cancel_rx: watch::Receiver<bool>,
    roam_rx: Option<mpsc::Receiver<()>>,
) -> JoinHandle<Result<(), RelayError>> {
    let closed_rx = slot.subscribe_closed();
    let out_rx = slot.take_leased_outbound_rx();
    tokio::spawn(async move {
        let Some(out_rx) = out_rx else {
            return Err(RelayError::Protocol(
                "UDP relay slot outbound channel already taken".to_owned(),
            ));
        };
        client
            .pump(slot, out_rx, closed_rx, cancel_rx, roam_rx)
            .await
    })
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use std::sync::Mutex;

    pub struct MockCnurPair {
        pub token_a: [u8; 16],
        pub key_a: [u8; 32],
        pub token_b: [u8; 16],
        pub key_b: [u8; 32],
        pub bound_a: Option<SocketAddr>,
        pub seq_a: u64,
        pub bound_b: Option<SocketAddr>,
        pub seq_b: u64,
        pub max_seen_data_wire: usize,
        pub dropped_unverified_data: u64,
    }

    /// Spawns a strict in-memory `CNUR` v2 UDP relay server on `127.0.0.1:0` enforcing exact
    /// byte layouts, stateless 24B cookie verification, monotonic `rebind_seq`, `src == bound_addr`
    /// anti-hijacking, token rewriting, and `<= 1232 B` MTU ceiling.
    pub async fn spawn_mock_cnur_relay_server(
        token_a: [u8; 16],
        key_a: [u8; 32],
        token_b: [u8; 16],
        key_b: [u8; 32],
    ) -> (
        SocketAddr,
        Arc<Mutex<MockCnurPair>>,
        watch::Sender<bool>,
        JoinHandle<()>,
    ) {
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let state = Arc::new(Mutex::new(MockCnurPair {
            token_a,
            key_a,
            token_b,
            key_b,
            bound_a: None,
            seq_a: 0,
            bound_b: None,
            seq_b: 0,
            max_seen_data_wire: 0,
            dropped_unverified_data: 0,
        }));
        let state_bg = Arc::clone(&state);
        let (stop_tx, mut stop_rx) = watch::channel(false);
        let cookie_key = [0x5A_u8; 32];
        let bucket = 1_767_000_000_u64 / 30;
        let handle = tokio::spawn(async move {
            let mut buf = [0_u8; 2048];
            loop {
                tokio::select! {
                    biased;
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    recv = sock.recv_from(&mut buf) => {
                        let Ok((n, from)) = recv else {
                            continue;
                        };
                        let pkt = &buf[..n];
                        if n < 6 || &pkt[0..4] != CNUR_MAGIC || pkt[4] != CNUR_VERSION {
                            continue;
                        }
                        match pkt[5] {
                            CNUR_TYPE_BIND_REQ => {
                                let Ok(req) = decode_bind_req(pkt) else {
                                    continue;
                                };
                                let known = {
                                    let st = state_bg.lock().unwrap();
                                    req.session_token == st.token_a
                                        || req.session_token == st.token_b
                                };
                                if !known {
                                    continue;
                                }
                                let cookie = compute_cnur_cookie24(
                                    &cookie_key,
                                    from,
                                    &req.session_token,
                                    &req.client_nonce,
                                    req.rebind_seq,
                                    bucket,
                                );
                                let ch = encode_bind_challenge(
                                    &req.session_token,
                                    &req.client_nonce,
                                    &cookie,
                                );
                                let _ = sock.send_to(&ch, from).await;
                            }
                            CNUR_TYPE_BIND_CONFIRM => {
                                if n != CNUR_BIND_CONFIRM_BYTES {
                                    continue;
                                }
                                let tok: [u8; 16] = pkt[6..22].try_into().unwrap();
                                let (role_is_a, role_key) = {
                                    let st = state_bg.lock().unwrap();
                                    if tok == st.token_a {
                                        (true, st.key_a)
                                    } else if tok == st.token_b {
                                        (false, st.key_b)
                                    } else {
                                        continue;
                                    }
                                };
                                let Ok(conf) = decode_and_verify_bind_confirm(pkt, &role_key) else {
                                    continue;
                                };
                                let expected_cookie = compute_cnur_cookie24(
                                    &cookie_key,
                                    from,
                                    &conf.session_token,
                                    &conf.client_nonce,
                                    conf.rebind_seq,
                                    bucket,
                                );
                                if verify_slices_are_equal(&expected_cookie, &conf.cookie).is_err() {
                                    continue;
                                }
                                let (ack_self, maybe_wake_partner) = {
                                    let mut st = state_bg.lock().unwrap();
                                    let was_both = st.bound_a.is_some() && st.bound_b.is_some();
                                    if role_is_a {
                                        if conf.rebind_seq <= st.seq_a {
                                            continue;
                                        }
                                        st.seq_a = conf.rebind_seq;
                                        st.bound_a = Some(from);
                                    } else {
                                        if conf.rebind_seq <= st.seq_b {
                                            continue;
                                        }
                                        st.seq_b = conf.rebind_seq;
                                        st.bound_b = Some(from);
                                    }
                                    let now_both = st.bound_a.is_some() && st.bound_b.is_some();
                                    let flags = if now_both { CNUR_BIND_FLAG_PEER_BOUND } else { 0 };
                                    let ack_self = encode_bind_ack(
                                        &conf.session_token,
                                        &role_key,
                                        conf.rebind_seq,
                                        flags,
                                    )
                                    .unwrap();
                                    let wake = if !was_both && now_both {
                                        if role_is_a {
                                            st.bound_b.map(|p_addr| {
                                                let p_ack = encode_bind_ack(
                                                    &st.token_b,
                                                    &st.key_b,
                                                    st.seq_b,
                                                    CNUR_BIND_FLAG_PEER_BOUND,
                                                )
                                                .unwrap();
                                                (p_addr, p_ack)
                                            })
                                        } else {
                                            st.bound_a.map(|p_addr| {
                                                let p_ack = encode_bind_ack(
                                                    &st.token_a,
                                                    &st.key_a,
                                                    st.seq_a,
                                                    CNUR_BIND_FLAG_PEER_BOUND,
                                                )
                                                .unwrap();
                                                (p_addr, p_ack)
                                            })
                                        }
                                    } else {
                                        None
                                    };
                                    (ack_self, wake)
                                };
                                let _ = sock.send_to(&ack_self, from).await;
                                if let Some((p_addr, p_ack)) = maybe_wake_partner {
                                    let _ = sock.send_to(&p_ack, p_addr).await;
                                }
                            }
                            CNUR_TYPE_DATA => {
                                if n <= CNUR_DATA_HEADER_BYTES || n > CNUR_MAX_WIRE_BYTES {
                                    continue;
                                }
                                let tok: [u8; 16] = pkt[6..22].try_into().unwrap();
                                let forward = {
                                    let mut st = state_bg.lock().unwrap();
                                    if tok == st.token_a {
                                        if st.bound_a == Some(from) {
                                            st.max_seen_data_wire = st.max_seen_data_wire.max(n);
                                            st.bound_b.map(|dst| (dst, st.token_b))
                                        } else {
                                            st.dropped_unverified_data += 1;
                                            None
                                        }
                                    } else if tok == st.token_b {
                                        if st.bound_b == Some(from) {
                                            st.max_seen_data_wire = st.max_seen_data_wire.max(n);
                                            st.bound_a.map(|dst| (dst, st.token_a))
                                        } else {
                                            st.dropped_unverified_data += 1;
                                            None
                                        }
                                    } else {
                                        st.dropped_unverified_data += 1;
                                        None
                                    }
                                };
                                if let Some((dst, partner_tok)) = forward {
                                    let mut out = pkt.to_vec();
                                    out[6..22].copy_from_slice(&partner_tok);
                                    let _ = sock.send_to(&out, dst).await;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        });
        (addr, state, stop_tx, handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::{MlDsa87Identity, encode_hex};
    use crate::transport::{
        P2pClient, P2pServer, TransportProfile, TrustPolicy, send_cnip_datagram, recv_cnip_datagram,
    };
    use ime_ipc_protocol::{CancelPayload, Frame, MessageKind};

    #[test]
    fn golden_cnur_v2_packet_layouts_zero_amplification_and_hmac_vectors() {
        let token = [0x11_u8; 16];
        let nonce = [0x22_u8; 16];
        let key = [0x33_u8; 32];
        let cookie_key = [0x44_u8; 32];
        let src: SocketAddr = "203.0.113.9:51234".parse().unwrap();

        // rebind_seq == 0 MUST be rejected!
        assert!(encode_bind_req(&token, &nonce, 0).is_err());

        // 0x01 BIND_REQ: exact 64 B.
        let req = encode_bind_req(&token, &nonce, 1).unwrap();
        assert_eq!(req.len(), 64);
        assert_eq!(&req[0..4], b"CNUR");
        assert_eq!(req[4], 2);
        assert_eq!(req[5], 0x01);
        assert_eq!(&req[6..22], &token);
        assert_eq!(&req[22..38], &nonce);
        assert_eq!(&req[38..46], &1_u64.to_be_bytes());
        assert_eq!(&req[46..64], &[0_u8; 18]);
        let decoded_req = decode_bind_req(&req).unwrap();
        assert_eq!(decoded_req.rebind_seq, 1);

        // 0x02 BIND_CHALLENGE: exact 62 B (62 <= 64 zero-amplification).
        let cookie = compute_cnur_cookie24(&cookie_key, src, &token, &nonce, 1, 58_900_000);
        let ch = encode_bind_challenge(&token, &nonce, &cookie);
        assert_eq!(ch.len(), 62);
        assert!(ch.len() <= req.len());
        let decoded_ch = decode_bind_challenge(&ch).unwrap();
        assert_eq!(decoded_ch.cookie, cookie);

        // 0x03 BIND_CONFIRM: exact 86 B with explicit client_nonce + confirm_mac.
        let conf = encode_bind_confirm(&token, &key, &nonce, &cookie, 1).unwrap();
        assert_eq!(conf.len(), 86);
        assert_eq!(&conf[22..38], &nonce);
        assert_eq!(&conf[38..62], &cookie);
        assert_eq!(&conf[62..70], &1_u64.to_be_bytes());
        let decoded_conf = decode_and_verify_bind_confirm(&conf, &key).unwrap();
        assert_eq!(decoded_conf.rebind_seq, 1);
        // Bit flip must fail constant-time MAC check.
        let mut tampered_conf = conf;
        tampered_conf[85] ^= 0x01;
        assert!(decode_and_verify_bind_confirm(&tampered_conf, &key).is_err());

        // 0x05 BIND_ACK: exact 47 B (47 <= 86 zero-amplification).
        let ack = encode_bind_ack(&token, &key, 1, CNUR_BIND_FLAG_PEER_BOUND).unwrap();
        assert_eq!(ack.len(), 47);
        assert!(ack.len() <= conf.len());
        let decoded_ack = decode_and_verify_bind_ack(&ack, &token, &key).unwrap();
        assert_eq!(decoded_ack.target_rebind_seq, 1);
        assert!(decoded_ack.peer_bound());
        // Wrong token or wrong key must fail.
        assert!(decode_and_verify_bind_ack(&ack, &[0x99; 16], &key).is_err());
        assert!(decode_and_verify_bind_ack(&ack, &token, &[0x88; 32]).is_err());

        // 0x04 DATA: 22 B header + <= 1200 B payload (total <= 1222 <= 1232 B).
        let max_payload = vec![0xAB; 1200];
        let data = encode_data_frame(&token, &max_payload, 1232).unwrap();
        assert_eq!(data.len(), 1222);
        assert!(data.len() <= CNUR_MAX_WIRE_BYTES);
        assert_eq!(decode_data_frame(&data, &token).unwrap(), max_payload.as_slice());
        // 1201 B QUIC payload MUST be rejected!
        assert!(encode_data_frame(&token, &vec![0xAB; 1201], 1232).is_err());
        // Redacted Debug guarantees binding_key & session_token never appear in logs.
        let creds = CnurSessionCredentials {
            relay_addr: src,
            session_token: CnurSessionToken::new(token),
            binding_key: CnurBindingKey::new(key),
            max_payload_bytes: 1200,
            idle_timeout: CNUR_DEFAULT_IDLE_TIMEOUT,
        };
        let dbg = format!("{creds:?}");
        assert!(!dbg.contains(&encode_hex(&key)));
        assert!(!dbg.contains(&encode_hex(&token)));
        assert!(!dbg.contains("203.0.113.9"));

        // Pin exact cross-repo Go <-> Rust Golden HMAC-SHA384 hex digests (seq = 7).
        let mut g_tok = [0_u8; 16];
        let mut g_key = [0_u8; 32];
        let mut g_nonce = [0_u8; 16];
        let mut g_cookie = [0_u8; 24];
        for (i, b) in g_tok.iter_mut().enumerate() {
            *b = 0x10 + i as u8;
        }
        for (i, b) in g_key.iter_mut().enumerate() {
            *b = 0x20 + i as u8;
        }
        for (i, b) in g_nonce.iter_mut().enumerate() {
            *b = 0x30 + i as u8;
        }
        for (i, b) in g_cookie.iter_mut().enumerate() {
            *b = 0x40 + i as u8;
        }
        let g_confirm = compute_cnur_confirm_mac(&g_key, &g_nonce, &g_cookie, 7, &g_tok);
        let g_ack = compute_cnur_ack_mac(&g_key, 7, CNUR_BIND_FLAG_PEER_BOUND, &g_tok);
        assert_eq!(encode_hex(&g_confirm), "50e80309f33b9f642912de91420fccca");
        assert_eq!(encode_hex(&g_ack), "947a7c2236290b9928e4153996704eed");
    }

    #[tokio::test]
    async fn e2e_cnur_udp_relay_cnsa2_1rtt_quic_1200b_mtu_and_5g_port_roam_rebind() {
        let token_pc = [0xA1_u8; 16];
        let key_pc = [0xB1_u8; 32];
        let token_mob = [0xA2_u8; 16];
        let key_mob = [0xB2_u8; 32];

        let (relay_addr, relay_state, stop_srv, srv_handle) =
            test_support::spawn_mock_cnur_relay_server(token_pc, key_pc, token_mob, key_mob).await;

        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();

        let server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &pc_id,
            TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
        )
        .unwrap();
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .unwrap();

        let (_pc_cancel_tx, pc_cancel_rx) = watch::channel(false);
        let (_mob_cancel_tx, mob_cancel_rx) = watch::channel(false);

        let pc_creds = CnurSessionCredentials {
            relay_addr,
            session_token: CnurSessionToken::new(token_pc),
            binding_key: CnurBindingKey::new(key_pc),
            max_payload_bytes: CNUR_MAX_DATA_PAYLOAD_BYTES,
            idle_timeout: CNUR_DEFAULT_IDLE_TIMEOUT,
        };
        let mob_creds = CnurSessionCredentials {
            relay_addr,
            session_token: CnurSessionToken::new(token_mob),
            binding_key: CnurBindingKey::new(key_mob),
            max_payload_bytes: CNUR_MAX_DATA_PAYLOAD_BYTES,
            idle_timeout: CNUR_DEFAULT_IDLE_TIMEOUT,
        };

        let pc_udp =
            CnurUdpRelayClient::bind_and_wait_peer(pc_creds, false, Duration::from_secs(2), pc_cancel_rx.clone())
                .await
                .unwrap();
        let mob_udp =
            CnurUdpRelayClient::bind_and_wait_peer(mob_creds, true, Duration::from_secs(2), mob_cancel_rx.clone())
                .await
                .unwrap();
        assert_eq!(pc_udp.rebind_seq(), 1);
        assert_eq!(mob_udp.rebind_seq(), 1);
        assert!(mob_udp.peer_bound());

        let pc_slot = server.stun_mux().allocate_relay_slot().unwrap();
        let mob_slot = client.stun_mux().allocate_relay_slot().unwrap();
        let mob_virtual_addr = mob_slot.virtual_addr();

        let (roam_tx, roam_rx) = mpsc::channel(2);
        let pc_bridge = spawn_udp_relay_bridge(server.stun_mux().clone(), pc_slot, pc_udp, pc_cancel_rx);
        let mob_bridge = spawn_udp_relay_bridge_with_roam(
            client.stun_mux().clone(),
            mob_slot,
            mob_udp,
            mob_cancel_rx,
            Some(roam_rx),
        );

        let pc_fp = pc_id.fingerprint_sha384();
        let (mob_conn_res, srv_accept_res) = tokio::join!(
            client.connect_to_pinned(mob_virtual_addr, &pc_fp, TransportProfile::UdpRelay),
            server.accept(),
        );
        let mob_conn = mob_conn_res.expect("QUIC handshake over Tier-3.5 CNUR must succeed");
        let srv_conn = srv_accept_res.unwrap().unwrap();

        // 1. Exchange CNIP v2 datagram before roam.
        let frame1 = Frame::new_p2p_v2(
            MessageKind::Cancel,
            CancelPayload {
                canceled_request_kind: MessageKind::RankRequest as u16,
                reason_code: 1,
            }
            .encode()
            .to_vec(),
            1,
            42,
            1,
            1,
        )
        .unwrap();
        send_cnip_datagram(&mob_conn, &frame1).unwrap();
        let got1 = tokio::time::timeout(Duration::from_secs(2), recv_cnip_datagram(&srv_conn))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got1.header.request_id, 42);

        // 2. Verify every wire packet stayed <= 1222 <= 1232 B (1200B QUIC MTU lock).
        let (before_port, before_seq, max_wire) = {
            let st = relay_state.lock().unwrap();
            (st.bound_b, st.seq_b, st.max_seen_data_wire)
        };
        assert!(max_wire > 0 && max_wire <= CNUR_MAX_WIRE_BYTES);

        // 3. Simulate 5G CGNAT port roam -> fresh local UDP port + rebind_seq = 2 -> traffic keeps flowing!
        roam_tx.send(()).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if relay_state.lock().unwrap().seq_b >= before_seq + 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        {
            let st = relay_state.lock().unwrap();
            assert!(st.seq_b >= 2, "roam must increment rebind_seq >= 2");
            assert_ne!(st.bound_b, before_port, "roam must bind a new local UDP port");
        }

        let frame2 = Frame::new_p2p_v2(
            MessageKind::Cancel,
            CancelPayload {
                canceled_request_kind: MessageKind::RankRequest as u16,
                reason_code: 2,
            }
            .encode()
            .to_vec(),
            1,
            43,
            1,
            2,
        )
        .unwrap();
        send_cnip_datagram(&mob_conn, &frame2).unwrap();
        let got2 = tokio::time::timeout(Duration::from_secs(2), recv_cnip_datagram(&srv_conn))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got2.header.request_id, 43);

        mob_conn.close(0u32.into(), b"idle");
        srv_conn.close(0u32.into(), b"idle");
        let _ = stop_srv.send(true);
        pc_bridge.abort();
        mob_bridge.abort();
        let _ = srv_handle.await;
    }

    #[tokio::test]
    async fn resolve_udp_relay_addr_blocks_non_public_ssrf_and_from_b64url_preserves_1200_mtu() {
        use crate::passport::encode_b64url;

        // P1-1: Production (`allow_dev = false`) MUST reject loopback, RFC1918, CGNAT 100.64/10,
        // RFC2544 198.18/15, IPv6 ULA/link-local, and IPv4-mapped IPv6 private/CGNAT addresses.
        for bad in [
            "0.0.0.1:3478",
            "127.0.0.1:3478",
            "192.168.1.1:3478",
            "10.0.0.1:3478",
            "172.16.0.5:3478",
            "100.64.0.1:3478",
            "100.127.255.254:3478",
            "169.254.169.254:3478",
            "198.18.0.1:3478",
            "240.0.0.1:3478",
            "[::1]:3478",
            "[fd00::1]:3478",
            "[fc00::1]:3478",
            "[fe80::1]:3478",
            "[fec0::1]:3478",
            "[64:ff9b::192.168.1.1]:3478",
            "[64:ff9b::10.0.0.1]:3478",
            "[64:ff9b:1::1]:3478",
            "[2002:c0a8:0101::1]:3478",
            "[::ffff:192.168.1.1]:3478",
            "[::ffff:100.64.0.1]:3478",
        ] {
            assert!(
                resolve_udp_relay_addr(bad, false).await.is_err(),
                "allow_dev=false must reject non-public SSRF target {bad}"
            );
        }
        // Public IPv4 & IPv6 literals MUST be accepted in production; loopback accepted with allow_dev=true.
        assert_eq!(
            resolve_udp_relay_addr("203.0.113.10:3478", false)
                .await
                .unwrap(),
            "203.0.113.10:3478".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            resolve_udp_relay_addr("[2001:db8::10]:3478", false)
                .await
                .unwrap(),
            "[2001:db8::10]:3478".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            resolve_udp_relay_addr("127.0.0.1:3478", true)
                .await
                .unwrap(),
            "127.0.0.1:3478".parse::<SocketAddr>().unwrap()
        );
        // Virtual relay subnet 198.18/15 MUST remain forbidden even when allow_dev=true.
        assert!(resolve_udp_relay_addr("198.18.0.1:3478", true).await.is_err());

        // P1-2: `from_b64url` must preserve 1200 B QUIC payload cap for both payload-cap (1200/1210)
        // and wire-cap (1222/1232/1500) server declarations so 1200 B QUIC Initial never drops!
        let tok_b64 = encode_b64url(&[0x11_u8; 16]);
        let key_b64 = encode_b64url(&[0x22_u8; 32]);
        let pub_addr: SocketAddr = "203.0.113.10:3478".parse().unwrap();
        for declared in [0_usize, 1200, 1210, 1222, 1232, 1500] {
            let creds = CnurSessionCredentials::from_b64url(
                pub_addr, &tok_b64, &key_b64, declared, 60,
            )
            .unwrap();
            assert_eq!(
                creds.max_payload_bytes, 1200,
                "declared udp_max_payload_bytes={declared} must yield 1200B QUIC payload cap"
            );
            let encoded = encode_data_frame(
                creds.session_token.as_bytes(),
                &vec![0xAB; 1200],
                creds.max_payload_bytes,
            )
            .expect("1200B QUIC Initial must encode cleanly");
            assert_eq!(encoded.len(), 1222);
        }
    }

    #[tokio::test]
    async fn cnur_survives_dropped_first_bind_ack_during_initial_bind_and_keepalive_rebind() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let token_pc = [0xC1_u8; 16];
        let key_pc = [0xD1_u8; 32];
        let token_mob = [0xC2_u8; 16];
        let key_mob = [0xD2_u8; 32];

        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = sock.local_addr().unwrap();
        let (stop_tx, mut stop_rx) = watch::channel(false);

        let drop_mob_seq1_first_ack = Arc::new(AtomicBool::new(true));
        let drop_mob_seq2_all_acks = Arc::new(AtomicBool::new(true));
        let mob_seq_seen = Arc::new(std::sync::Mutex::new(Vec::<u64>::new()));
        let mob_confirm_count = Arc::new(AtomicUsize::new(0));
        let mob_seq_seen_srv = Arc::clone(&mob_seq_seen);
        let mob_confirm_count_srv = Arc::clone(&mob_confirm_count);
        let drop_s1 = Arc::clone(&drop_mob_seq1_first_ack);
        let drop_s2 = Arc::clone(&drop_mob_seq2_all_acks);

        let srv_handle = tokio::spawn(async move {
            let cookie_key = [0x77_u8; 32];
            let bucket = 1_767_000_000_u64 / 30;
            let mut bound_pc: Option<SocketAddr> = None;
            let mut seq_pc = 0_u64;
            let mut bound_mob: Option<SocketAddr> = None;
            let mut seq_mob = 0_u64;
            let mut buf = [0_u8; 2048];
            loop {
                tokio::select! {
                    biased;
                    _ = stop_rx.changed() => if *stop_rx.borrow() { break; },
                    recv = sock.recv_from(&mut buf) => {
                        let Ok((n, from)) = recv else { continue; };
                        let pkt = &buf[..n];
                        if n < 6 || &pkt[0..4] != CNUR_MAGIC || pkt[4] != CNUR_VERSION { continue; }
                        match pkt[5] {
                            CNUR_TYPE_BIND_REQ => {
                                let Ok(req) = decode_bind_req(pkt) else { continue; };
                                let cookie = compute_cnur_cookie24(
                                    &cookie_key, from, &req.session_token, &req.client_nonce, req.rebind_seq, bucket,
                                );
                                let ch = encode_bind_challenge(&req.session_token, &req.client_nonce, &cookie);
                                let _ = sock.send_to(&ch, from).await;
                            }
                            CNUR_TYPE_BIND_CONFIRM => {
                                if n != CNUR_BIND_CONFIRM_BYTES { continue; }
                                let tok: [u8; 16] = pkt[6..22].try_into().unwrap();
                                let is_pc = tok == token_pc;
                                let rkey = if is_pc { key_pc } else if tok == token_mob { key_mob } else { continue; };
                                let Ok(conf) = decode_and_verify_bind_confirm(pkt, &rkey) else { continue; };
                                if !is_pc {
                                    mob_confirm_count_srv.fetch_add(1, Ordering::Relaxed);
                                    let mut v = mob_seq_seen_srv.lock().unwrap();
                                    if v.last().copied() != Some(conf.rebind_seq) {
                                        v.push(conf.rebind_seq);
                                    }
                                }
                                let (cur_seq, cur_bound) = if is_pc {
                                    (&mut seq_pc, &mut bound_pc)
                                } else {
                                    (&mut seq_mob, &mut bound_mob)
                                };
                                // Mirror Go server: advance on strictly higher seq, OR idempotently
                                // retransmit BIND_ACK on same (seq, src)!
                                if conf.rebind_seq > *cur_seq {
                                    *cur_seq = conf.rebind_seq;
                                    *cur_bound = Some(from);
                                } else if conf.rebind_seq == *cur_seq && *cur_bound == Some(from) {
                                    // Idempotent retransmit path
                                } else {
                                    continue;
                                }
                                // Simulate network dropping:
                                // 1) the very first BIND_ACK for mobile seq == 1 (initial bind),
                                // 2) ALL BIND_ACKs for mobile seq == 2 (exhausting round 2 retries ->
                                //    client MUST advance monotonically to seq == 3 after backoff!).
                                if !is_pc && conf.rebind_seq == 1 && drop_s1.swap(false, Ordering::AcqRel) {
                                    continue;
                                }
                                if !is_pc && conf.rebind_seq == 2 && drop_s2.load(Ordering::Acquire) {
                                    continue;
                                }
                                let both = bound_pc.is_some() && bound_mob.is_some();
                                let flags = if both { CNUR_BIND_FLAG_PEER_BOUND } else { 0 };
                                let ack = encode_bind_ack(&tok, &rkey, conf.rebind_seq, flags).unwrap();
                                let _ = sock.send_to(&ack, from).await;
                            }
                            CNUR_TYPE_DATA => {
                                if n <= CNUR_DATA_HEADER_BYTES || n > CNUR_MAX_WIRE_BYTES { continue; }
                                let tok: [u8; 16] = pkt[6..22].try_into().unwrap();
                                let fwd = if tok == token_pc && bound_pc == Some(from) {
                                    bound_mob.map(|d| (d, token_mob))
                                } else if tok == token_mob && bound_mob == Some(from) {
                                    bound_pc.map(|d| (d, token_pc))
                                } else {
                                    None
                                };
                                if let Some((dst, ptok)) = fwd {
                                    let mut out = pkt.to_vec();
                                    out[6..22].copy_from_slice(&ptok);
                                    let _ = sock.send_to(&out, dst).await;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        });

        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &pc_id,
            TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
        )
        .unwrap();
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .unwrap();

        let (_pc_c_tx, pc_c_rx) = watch::channel(false);
        let (_mob_c_tx, mob_c_rx) = watch::channel(false);
        let pc_udp = CnurUdpRelayClient::bind_and_wait_peer(
            CnurSessionCredentials {
                relay_addr,
                session_token: CnurSessionToken::new(token_pc),
                binding_key: CnurBindingKey::new(key_pc),
                max_payload_bytes: CNUR_MAX_DATA_PAYLOAD_BYTES,
                idle_timeout: CNUR_DEFAULT_IDLE_TIMEOUT,
            },
            false,
            Duration::from_secs(2),
            pc_c_rx.clone(),
        )
        .await
        .unwrap();

        // Initial bind survives dropped 1st BIND_ACK via idempotent BIND_CONFIRM retransmit!
        let mut mob_udp = CnurUdpRelayClient::bind_and_wait_peer(
            CnurSessionCredentials {
                relay_addr,
                session_token: CnurSessionToken::new(token_mob),
                binding_key: CnurBindingKey::new(key_mob),
                max_payload_bytes: CNUR_MAX_DATA_PAYLOAD_BYTES,
                idle_timeout: CNUR_DEFAULT_IDLE_TIMEOUT,
            },
            true,
            Duration::from_secs(2),
            mob_c_rx.clone(),
        )
        .await
        .expect("initial bind must survive dropped 1st BIND_ACK");
        assert_eq!(mob_udp.rebind_seq(), 1);
        assert!(!drop_mob_seq1_first_ack.load(Ordering::Acquire));

        // Accelerate keepalive & backoff timers so we observe seq 2 (all ACKs dropped) -> backoff ->
        // monotonic advance to seq 3 (ACK delivered) cleanly in ~2s without flooding!
        mob_udp.set_test_rebind_timings(
            Duration::from_millis(300),
            Duration::from_secs(60),
            Duration::from_millis(350),
        );

        let pc_slot = server.stun_mux().allocate_relay_slot().unwrap();
        let mob_slot = client.stun_mux().allocate_relay_slot().unwrap();
        let mob_vaddr = mob_slot.virtual_addr();
        let pc_bridge = spawn_udp_relay_bridge(server.stun_mux().clone(), pc_slot, pc_udp, pc_c_rx);
        let mob_bridge = spawn_udp_relay_bridge(client.stun_mux().clone(), mob_slot, mob_udp, mob_c_rx);

        let pc_fp = pc_id.fingerprint_sha384();
        let (mob_conn_res, srv_accept_res) = tokio::join!(
            client.connect_to_pinned(mob_vaddr, &pc_fp, TransportProfile::UdpRelay),
            server.accept(),
        );
        let mob_conn = mob_conn_res.unwrap();
        let srv_conn = srv_accept_res.unwrap().unwrap();

        // Wait until mobile advances past blackholed seq == 2 and completes seq == 3!
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if mob_seq_seen.lock().unwrap().contains(&3) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        let seen = mob_seq_seen.lock().unwrap().clone();
        assert!(
            seen.contains(&1) && seen.contains(&2) && seen.contains(&3),
            "client must advance monotonically 1 -> 2 -> 3 after lost BIND_ACKs, saw {seen:?}"
        );
        assert!(
            mob_confirm_count.load(Ordering::Relaxed) < 25,
            "backoff must prevent handshake flood after lost BIND_ACK"
        );

        // QUIC datagram continues flowing smoothly after recovery!
        let frame = Frame::new_p2p_v2(
            MessageKind::Cancel,
            CancelPayload {
                canceled_request_kind: MessageKind::RankRequest as u16,
                reason_code: 1,
            }
            .encode()
            .to_vec(),
            1,
            77,
            1,
            1,
        )
        .unwrap();
        send_cnip_datagram(&mob_conn, &frame).unwrap();
        let got = tokio::time::timeout(Duration::from_secs(2), recv_cnip_datagram(&srv_conn))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got.header.request_id, 77);

        mob_conn.close(0u32.into(), b"idle");
        srv_conn.close(0u32.into(), b"idle");
        let _ = stop_tx.send(true);
        pc_bridge.abort();
        mob_bridge.abort();
        let _ = srv_handle.await;
    }

    /// In-process loopback CNUR v3 (`:3479`) dual-timer test (`190 §9.2(4)` Layer 1, CI-always):
    /// 1. UDP blackhole -> `wait_bound(800ms)` times out -> WSS fallback (never wastes time on v2).
    /// 2. `BIND_ACK(peer_bound=false)` only -> `wait_bound(800ms)` succeeds, then
    ///    `wait_peer_bound(1200ms)` times out -> 10m TTL negative cache without removing `cnur_v3`
    ///    capability -> falls back to CNUR v2 (`:3478`).
    #[tokio::test]
    async fn test_inproc_cnur_v3_800ms_bind_timeout_to_wss_and_1200ms_peer_timeout_to_cnur_v2() {
        use crate::passport::encode_b64url;
        use crate::stun_mux::P2pStunMuxSocket;

        // Create a standalone SdrRelayMux slot backed by a local UDP socket.
        let (_mux_sock, mux_handle) =
            P2pStunMuxSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();

        let obf_key = [0x5A_u8; 32];
        let token_b64 = encode_b64url(&[0x11_u8; 8]);
        let key_b64 = encode_b64url(&[0x22_u8; 32]);
        let now_sec = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        // Case A: Blackhole UDP socket -> `wait_bound(800ms)` MUST fail within ~800ms -> route to WSS.
        let blackhole = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let blackhole_addr = blackhole.local_addr().unwrap();
        let slot_a = mux_handle.allocate_sdr_relay_slot().unwrap();
        let vaddr_a = slot_a.virtual_addr();
        let creds_a = build_cnur_v3_credentials(
            blackhole_addr,
            &token_b64,
            &key_b64,
            obf_key,
            now_sec,
            1220,
            60,
        )
        .unwrap();
        let mut handle_a =
            spawn_cnur_v3_relay_client(creds_a, CnurV3ClientConfig::default(), slot_a, None)
                .unwrap();
        let t0 = Instant::now();
        let bound_res = handle_a.wait_bound(Duration::from_millis(800)).await;
        let elapsed_a = t0.elapsed();
        assert!(
            bound_res.is_err(),
            "blackholed UDP must time out Stage 1A wait_bound(800ms) -> WSS fallback"
        );
        assert!(
            elapsed_a >= Duration::from_millis(700) && elapsed_a < Duration::from_millis(1_800),
            "Stage 1A timeout expected ~800ms, got {elapsed_a:?}"
        );
        handle_a.abort();
        mux_handle.close_relay_slot_for_addr(vaddr_a);
        drop(blackhole);

        // Case B: In-process CNUR v3 stub responds with authenticated `BIND_ACK(peer_bound=false)`
        // and never delivers `peer_bound=true` -> `wait_bound(800ms)` succeeds, then
        // `wait_peer_bound(1200ms)` times out -> 10m TTL backoff -> CNUR v2 fallback!
        let v3_stub = Arc::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap());
        let v3_stub_addr = v3_stub.local_addr().unwrap();
        let (stub_stop_tx, mut stub_stop_rx) = watch::channel(false);
        let stub_sock = Arc::clone(&v3_stub);
        let stub_key = [0x22_u8; 32];
        let stub_tok = [0x11_u8; 8];
        let stub_task = tokio::spawn(async move {
            use sdr_wire::{
                CnurV3C2rControlPacket, CnurV3RoleSubkeys, decode_v3_c2r_control,
                encode_v3_bind_ack, encode_v3_bind_challenge,
            };
            let subkeys = CnurV3RoleSubkeys::derive(&stub_key, &stub_tok);
            let mut buf = [0_u8; 2048];
            let cookie24 = [0xCC_u8; 24];
            let mut srv_ctr = 1_u32;
            loop {
                tokio::select! {
                    _ = stub_stop_rx.changed() => break,
                    res = stub_sock.recv_from(&mut buf) => {
                        let Ok((n, src)) = res else { break };
                        let Some(ctrl) = decode_v3_c2r_control(&subkeys, &buf[..n]) else {
                            continue;
                        };
                        let mut srv_nonce12 = [0_u8; 12];
                        srv_nonce12[..4].copy_from_slice(&srv_ctr.to_be_bytes());
                        srv_ctr = srv_ctr.wrapping_add(1);
                        match ctrl {
                            CnurV3C2rControlPacket::BindReq(req) => {
                                if let Ok(wire) = encode_v3_bind_challenge(
                                    &subkeys,
                                    &stub_tok,
                                    &srv_nonce12,
                                    &req.nonce16,
                                    &cookie24,
                                    0,
                                    &[],
                                ) {
                                    let _ = stub_sock.send_to(&wire, src).await;
                                }
                            }
                            CnurV3C2rControlPacket::BindConfirm(conf) => {
                                // Explicitly set `peer_bound = false` (flags = 0)!
                                if let Ok(wire) = encode_v3_bind_ack(
                                    &subkeys,
                                    &stub_tok,
                                    &srv_nonce12,
                                    0,
                                    conf.rebind_seq,
                                    &[0_u8; 8],
                                    &[],
                                ) {
                                    let _ = stub_sock.send_to(&wire, src).await;
                                }
                            }
                        }
                    }
                }
            }
        });

        let slot_b = mux_handle.allocate_sdr_relay_slot().unwrap();
        let vaddr_b = slot_b.virtual_addr();
        let creds_b = build_cnur_v3_credentials(
            v3_stub_addr,
            &token_b64,
            &key_b64,
            obf_key,
            now_sec,
            1220,
            60,
        )
        .unwrap();
        let mut handle_b =
            spawn_cnur_v3_relay_client(creds_b, CnurV3ClientConfig::default(), slot_b, None)
                .unwrap();
        let bound_b = handle_b
            .wait_bound(Duration::from_millis(800))
            .await
            .expect("Stage 1A wait_bound must succeed when BIND_ACK arrives");
        assert!(!bound_b.peer_bound, "peer_bound must be false initially");

        let t1 = Instant::now();
        let peer_res = handle_b.wait_peer_bound(Duration::from_millis(1_200)).await;
        let elapsed_b = t1.elapsed();
        assert!(
            peer_res.is_err(),
            "missing peer_bound must time out Stage 1B (1200ms) -> 10m TTL backoff -> CNUR v2"
        );
        assert!(
            elapsed_b >= Duration::from_millis(1_100) && elapsed_b < Duration::from_millis(2_500),
            "Stage 1B timeout expected ~1200ms, got {elapsed_b:?}"
        );
        handle_b.abort();
        mux_handle.close_relay_slot_for_addr(vaddr_b);
        let _ = stub_stop_tx.send(true);
        let _ = stub_task.await;
    }

    #[tokio::test]
    async fn cnur_v2_keepalive_bind_ack_does_not_prevent_data_idle_timeout() {
        use crate::stun_mux::P2pStunMuxSocket;

        let token_a = [0x91_u8; 16];
        let key_a = [0xA1_u8; 32];
        let token_b = [0x92_u8; 16];
        let key_b = [0xA2_u8; 32];
        let (relay_addr, _state, stop_tx, srv_handle) =
            test_support::spawn_mock_cnur_relay_server(token_a, key_a, token_b, key_b).await;

        let (_mux_sock, mux_handle) =
            P2pStunMuxSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let slot = mux_handle.allocate_relay_slot().unwrap();
        let (_cancel_tx, cancel_rx) = watch::channel(false);

        let mut client = CnurUdpRelayClient::bind_and_wait_peer(
            CnurSessionCredentials {
                relay_addr,
                session_token: CnurSessionToken::new(token_a),
                binding_key: CnurBindingKey::new(key_a),
                max_payload_bytes: CNUR_MAX_DATA_PAYLOAD_BYTES,
                idle_timeout: Duration::from_millis(750),
            },
            false,
            Duration::from_secs(2),
            cancel_rx.clone(),
        )
        .await
        .expect("initial bind");
        // Keepalive rebind runs every 200ms (receiving valid BIND_ACKs from server),
        // yet zero DATA arrives -> pump MUST still exit with PongTimeout near 750ms!
        client.set_test_rebind_timings(
            Duration::from_millis(200),
            Duration::from_secs(60),
            Duration::from_millis(200),
        );

        let started = Instant::now();
        let bridge = spawn_udp_relay_bridge(mux_handle.clone(), slot, client, cancel_rx);
        let res = tokio::time::timeout(Duration::from_secs(3), bridge)
            .await
            .expect("pump must exit on data idle timeout instead of looping on BIND_ACKs")
            .expect("bridge join");
        assert!(
            matches!(res, Err(RelayError::PongTimeout)),
            "expected PongTimeout on zero DATA despite BIND_ACK keepalives, got {res:?}"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(650),
            "exited too early: {:?}",
            started.elapsed()
        );

        let _ = stop_tx.send(true);
        let _ = srv_handle.await;
    }
}
