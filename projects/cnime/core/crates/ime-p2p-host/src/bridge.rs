use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use ime_desktop_engine::{
    HOST_COMPUTE_TELEMETRY, LATTICE_LM, PRIMARY_NEURAL,
    compute_next_word_response, install_host_lua_extension,
};
use ime_ipc_protocol::{
    CANCEL_REASON_SUPERSEDED, CancelPayload, Frame, FrameHeader, MessageKind,
    NextWordRequestPayload, RankRequestPayload, RankResponsePayload, RankScorePayload,
};
use ime_lua::{set_local_utc_offset_minutes, validate_proposal_script as validate_lua_proposal};
use ime_user_data::{
    DEFAULT_SYNC_CHUNK_TARGET_BYTES, MAX_SYNC_CHUNKS_PER_ROUND, SyncDigestV2, UserData,
};
use ime_p2p_quic::{
    AcceptedMultiProfilePeer, AcceptedPeer, ActiveActiveDedupEngine, ActiveActiveOutcome,
    ActiveActivePacket, AdaptiveFecController, ApplyPeerDirOutcome, AuthRejectKind,
    CAPS_HELLO_ACK_KIND, CAPS_HELLO_KIND, CLIPBOARD_ACK_KIND, CLIPBOARD_DISABLED_KIND,
    CLIPBOARD_EMPTY_KIND, CLIPBOARD_LATEST_KIND, CLIPBOARD_SYNC_KIND, CLOCK_SKEW_TOLERANCE_SECS,
    CNIME_NET_PROTOCOL_VERSION,
    CNIME_PROTOCOL_MISMATCH_CODE, CNUR_DEFAULT_IDLE_TIMEOUT, CNUR_MAX_DATA_PAYLOAD_BYTES,
    CalleeRelayInviteDedupCache, ChannelKind, ClientKeySet, ClipboardSyncAckV1,
    ClipboardSyncItemV1, ClipboardSyncLatestReqV1, CnurSessionCredentials, CnurUdpRelayClient,
    CryptoProfileId, DEFAULT_FALLBACK_RELAY_MAP_URL, DEFAULT_HUB_BASE_URL,
    DEFAULT_STUN_PROBE_HOSTS, DEVICE_TOKEN_BYTES, DUAL_STUN_TOTAL_TIMEOUT_MS,
    DeviceCredentialsBlob, EpochAnchorChallengeV1, FecGroupAssembler, HostPeerEpochAllocator,
    HubClient, HubLinkPollResult, HubLinkSession, ImeBurstInnerHeaderV1, ImeCapsHelloWireV1,
    ImeSubkeyBindWireV1, LAN_DISCOVERY_KEY_BYTES, LAN_DISCOVERY_UDP_PORT, LanResponderState,
    LocalNicDescriptor, MAX_CLIPBOARD_ENVELOPE_BYTES, MAX_PAIRING_ENVELOPE_BYTES,
    MAX_PATH_PROMOTE_ENVELOPE_BYTES, MAX_PROBE_ENVELOPE_BYTES, MAX_RETRY_AFTER_SECS,
    MAX_SDR_IME_BURST_CNIP_BYTES, MDNS_ROTATION_SECS, MDNS_SECRET_BYTES, MDNS_SERVICE_TYPE,
    MDNS_TXT_PV_VALUE, MDNS_TXT_VERSION_VALUE, MLDSA87_PUBKEY_BYTES, MlDsa87Identity,
    NODE_PROTO_MISMATCH_COOLDOWN, NatType, PAIR_ACK_KIND, PAIR_REQUEST_KIND, PAIRING_NONCE_BYTES,
    PATH_PROMOTE_ACK_KIND, PATH_PROMOTE_KIND, PROBE_PING_KIND, PROBE_PONG_KIND, P2pConnection,
    P2pConnectionError, P2pMultiProfileServer, P2pServer, P2pStunMuxHandle, PairAckV3,
    PairRequestV3, PairingWindow, PathPromoteAckV2, PathPromoteV2, PeerAuth, PeerPublicKey,
    PlatformKind, ProbePingV1, ProbePongV1, PunchSignal, QrPairingTicket, RANK_BISTREAM_ACK_KIND,
    RANK_BISTREAM_PUSH_KIND, RANK_BISTREAM_REQ_KIND, RELAY_READY_TIMEOUT, RelayError,
    RelayInviteSignal, RelayMapNode, RelayTransportKind, RelayWsConn, SHA384_BYTES,
    SIGNAL_CONNECT_TIMEOUT, SUBKEY_BIND_ACK_KIND, SUBKEY_BIND_REQ_KIND, SdrAppFrameHeaderV1,
    SdrControlBiStreamFrame, SdrPeerConnectionTracker, SdrWireMode, ServerTrustState,
    SignalPresenceFrame, SignalServerEvent, SignalWsConn, SignedEnvelope, SmallBurstFecSender,
    SyncEnvelope, TransportError, TrustPolicy, TrustedPeer, UnifiedTrustState, VerifiedRelayMap,
    VerifiedSdrRelayMapV3, WS_CLOSE_DAILY_QUOTA_EXCEEDED, WS_CLOSE_MONTHLY_FUSE_TRIPPED,
    WS_CLOSE_PASSPORT_EXPIRED, WS_CLOSE_PASSPORT_SUPERSEDED, WS_CLOSE_POLICY_VIOLATION,
    WS_CLOSE_PROTOCOL_MISMATCH, WS_CLOSE_SUPERSEDED, apply_verified_peer_directory,
    apply_verified_relay_map, apply_verified_revocation_proof, apply_verified_sdr_relay_map_v3,
    build_cnur_v3_credentials, compute_mdns_tag16_from_secret, compute_pair_ack_proof,
    decode_ime_burst_wire, decode_proof_b64, decode_strict_b64url, derive_sas_code,
    encode_b64url, encode_ime_burst_message, encode_mdns_secret_b64, encode_proof_b64,
    export_pairing_ekm, fetch_signed_relay_map_url, filter_and_rank_local_interfaces,
    format_sas_grouped, format_uuid, generate_mdns_secret, is_cgnat_100_64_ipv4,
    is_dev_loopback_hub_url, is_tailscale_ipv6, is_tun_vpn_interface_name,
    is_valid_relay_session_id, is_virtual_relay_ip, load_active_relay_map,
    load_cached_sdr_relay_map_v3, local_sdr_capabilities, migrate_cached_lan_addrs,
    parse_uuid_bytes, read_envelope_frame,
    read_sdr_control_frame, read_sdr_stream_preamble, recv_cnip_datagram,
    resolve_stun_addrs_v4_only, resolve_udp_relay_addr, run_lan_discovery_responder, sanitize_caps,
    sanitize_device_name, send_cnip_datagram, sha384_bytes, spawn_cnur_v3_relay_client,
    spawn_relay_bridge, spawn_udp_relay_bridge, validate_kid, verify_pair_request_proof,
    verify_revocation_proof, write_envelope_frame, write_envelope_frame_with_limit,
    write_sdr_control_envelope, write_sdr_epoch_challenge, write_sdr_stream_preamble,
};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::clipboard::{ClipboardPlatformAdapter, ClipboardSyncState, NoopClipboardAdapter};
use crate::credentials::{CredentialsStore, InMemoryCredentialsStore, fill_random};
use crate::port_mapping::{
    PORT_MAPPING_RENEW_INTERVAL_SECS, PortMappingLease, acquire_verified_udp_port_mapping,
    release_udp_port_mapping, renew_verified_udp_port_mapping,
};
use crate::probe::{DefaultSystemProbe, HostSystemProbe};

/// Severity level for redacted P2P diagnostic events (`cat=p2p`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum P2pDiagLevel {
    Info,
    Warn,
    Error,
}

/// Zero-plaintext, redacted P2P lifecycle diagnostic sink.
pub trait P2pDiagLogger: Send + Sync {
    /// Fast lock-free check; when false, callers skip formatting completely (zero allocation).
    fn is_enabled(&self) -> bool;

    /// Emits a single-line structured `cat=p2p` diagnostic event (`key=value` detail).
    fn log_event(&self, level: P2pDiagLevel, event: &'static str, detail: &str);
}

macro_rules! p2p_diag {
    ($logger_opt:expr, $level:expr, $event:expr, $($arg:tt)*) => {
        if let Some(ref __logger) = $logger_opt
            && __logger.is_enabled()
        {
            let __detail = format!($($arg)*);
            __logger.log_event($level, $event, &__detail);
        }
    };
}

fn sanitize_diag_token(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .take(64)
        .collect();
    if cleaned.is_empty() {
        "none".to_owned()
    } else {
        cleaned
    }
}

fn short_hex_prefix_4(bytes: &[u8]) -> String {
    let take = bytes.len().min(4);
    encode_hex(&bytes[..take])
}

fn short_hex_prefix_from_uuid_str(raw: &str) -> String {
    parse_uuid_bytes(raw.trim()).map_or_else(
        |_| "invalid".to_owned(),
        |id| short_hex_prefix_4(&id),
    )
}

fn classify_relay_connect_err(err: &RelayError) -> (&'static str, u16) {
    if err.is_protocol_version_mismatch() {
        return ("protocol_mismatch", err.http_status().unwrap_or(426));
    }
    if err.is_quota_or_fuse_rejected() {
        return ("quota_or_fuse", err.http_status().unwrap_or(0));
    }
    if err.auth_reject_kind().is_some() {
        return ("auth_rejected", err.http_status().unwrap_or(0));
    }
    match err {
        RelayError::Tls(_) => ("tls", 0),
        RelayError::Proxy(_) => ("proxy", 0),
        RelayError::HttpStatus { status, .. } => ("http_status", *status),
        RelayError::Io(_) | RelayError::Closed { .. } => ("io", 0),
        RelayError::ReadyTimeout | RelayError::PongTimeout => ("timeout", 0),
        RelayError::Handshake(msg) if msg.contains("timed out") => ("timeout", 0),
        RelayError::Handshake(_)
        | RelayError::InvalidUrl(_)
        | RelayError::Protocol(_)
        | RelayError::FrameTooLarge { .. } => ("handshake", 0),
    }
}

fn classify_signal_disconnect(err: &RelayError) -> (P2pDiagLevel, u16, &'static str) {
    match err {
        RelayError::Closed {
            code: Some(WS_CLOSE_SUPERSEDED),
            ..
        } => (P2pDiagLevel::Info, WS_CLOSE_SUPERSEDED, "superseded"),
        RelayError::Closed {
            code: Some(WS_CLOSE_PASSPORT_EXPIRED),
            ..
        } => (P2pDiagLevel::Warn, WS_CLOSE_PASSPORT_EXPIRED, "passport_expired"),
        RelayError::Closed {
            code: Some(WS_CLOSE_PASSPORT_SUPERSEDED),
            ..
        } => (P2pDiagLevel::Info, WS_CLOSE_PASSPORT_SUPERSEDED, "passport_superseded"),
        RelayError::Closed {
            code: Some(WS_CLOSE_PROTOCOL_MISMATCH),
            ..
        } => (P2pDiagLevel::Warn, WS_CLOSE_PROTOCOL_MISMATCH, "protocol_version_mismatch"),
        RelayError::Closed {
            code: Some(WS_CLOSE_DAILY_QUOTA_EXCEEDED),
            ..
        } => (P2pDiagLevel::Warn, WS_CLOSE_DAILY_QUOTA_EXCEEDED, "daily_quota_exceeded"),
        RelayError::Closed {
            code: Some(WS_CLOSE_MONTHLY_FUSE_TRIPPED),
            ..
        } => (P2pDiagLevel::Warn, WS_CLOSE_MONTHLY_FUSE_TRIPPED, "monthly_fuse_tripped"),
        RelayError::Closed {
            code: Some(WS_CLOSE_POLICY_VIOLATION),
            reason,
        } => {
            if reason.contains("presence_timeout") {
                (P2pDiagLevel::Warn, WS_CLOSE_POLICY_VIOLATION, "presence_timeout")
            } else {
                (P2pDiagLevel::Warn, WS_CLOSE_POLICY_VIOLATION, "auth_revoked")
            }
        }
        RelayError::Closed { code, .. } => {
            let lvl = if *code == Some(1000) {
                P2pDiagLevel::Info
            } else {
                P2pDiagLevel::Warn
            };
            (lvl, code.unwrap_or(0), "eof")
        }
        _ => (P2pDiagLevel::Warn, 0, "io_error"),
    }
}

/// Pure channel classification for a peer QUIC remote socket address without exposing raw IPs.
#[must_use]
pub fn classify_peer_channel(remote: SocketAddr) -> &'static str {
    let ip = match remote.ip() {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        IpAddr::V4(v4) => IpAddr::V4(v4),
    };
    if is_virtual_relay_ip(ip) {
        return "RELAY";
    }
    match ip {
        IpAddr::V4(v4) => {
            if is_cgnat_100_64_ipv4(v4) {
                "OVERLAY"
            } else if v4.is_private() || v4.is_loopback() || v4.is_link_local() {
                "LAN"
            } else {
                "STUN"
            }
        }
        IpAddr::V6(v6) => {
            let is_ula = (v6.segments()[0] & 0xfe00) == 0xfc00;
            let is_ll = (v6.segments()[0] & 0xffc0) == 0xfe80;
            if is_tailscale_ipv6(v6) {
                "OVERLAY"
            } else if v6.is_loopback() || is_ula || is_ll {
                "LAN"
            } else {
                "IPv6"
            }
        }
    }
}

/// Platform runtime dependencies injected into [`P2pSwitch`] / [`P2pHostBridge`].
#[derive(Clone)]
pub struct P2pPlatformEnv {
    pub probe: Arc<dyn HostSystemProbe>,
    pub credentials: Arc<dyn CredentialsStore>,
    pub clipboard: Arc<dyn ClipboardPlatformAdapter>,
}

impl P2pPlatformEnv {
    pub fn headless(platform: PlatformKind) -> Self {
        Self {
            probe: Arc::new(DefaultSystemProbe::new(platform)),
            credentials: Arc::new(InMemoryCredentialsStore::default()),
            clipboard: Arc::new(NoopClipboardAdapter),
        }
    }
}

const PAIRING_REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
const PAIRING_CONFIRM_TIMEOUT: Duration = Duration::from_secs(45);
pub const MAX_SYNC_ENVELOPE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SYNC_CHUNKS_RECV: usize = MAX_SYNC_CHUNKS_PER_ROUND;
const MAX_LUA_PROPOSAL_BYTES: usize = 64 * 1024;
const BI_STREAM_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONNS_PER_PUBKEY: usize = 4;
const MAX_GLOBAL_INFER_CONCURRENCY: usize = 4;
const MAX_GLOBAL_CRDT_CONCURRENCY: usize = 2;
const MAX_GLOBAL_CLIPBOARD_CONCURRENCY: usize = 8;
const MAX_GLOBAL_BIDI_CONCURRENCY: usize = 16;
const MAX_GLOBAL_LUA_VALIDATE_CONCURRENCY: usize = 2;
const PUNCH_RATE_WINDOW: Duration = Duration::from_secs(10);
const MAX_PUNCH_BURSTS_PER_WINDOW: usize = 10;
const MAX_HOST_RELAY_SESSIONS: usize = 4;
const RELAY_JOIN_RATE_WINDOW: Duration = Duration::from_secs(10);
const MAX_RELAY_JOINS_PER_WINDOW: usize = 6;
const RELAY_SEEN_DEDUP_CAP: usize = 64;
const RELAY_SEEN_DEDUP_TTL: Duration = Duration::from_secs(30);
const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
const RELAY_FORBIDDEN_CLOSE_GRACE: Duration = Duration::from_millis(20);
const PASSPORT_REFRESH_INTERVAL_SECS: i64 = 24 * 60 * 60;
const PASSPORT_MIN_REMAINING_SECS: i64 = 60 * 60;
#[cfg(not(test))]
const PASSPORT_EMERGENCY_MIN_GAP: Duration = Duration::from_secs(15);
#[cfg(test)]
const PASSPORT_EMERGENCY_MIN_GAP: Duration = Duration::from_millis(100);
const SIGNAL_PRESENCE_REFRESH_INTERVAL: Duration = Duration::from_secs(60);
const SIGNAL_RECONNECT_INITIAL_BACKOFF: Duration = Duration::from_millis(500);
const SIGNAL_RECONNECT_MAX_BACKOFF: Duration = Duration::from_secs(15);
static NEXT_PAIRING_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_ACTIVE_RELAY_ID: AtomicU64 = AtomicU64::new(1);
static LUA_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_HUB_POLL_ID: AtomicU64 = AtomicU64::new(1);

pub const SYNC_USERDATA_CHUNK_V3: &str = "sync.userdata.chunk.v3";
pub const SYNC_USERDATA_DONE_V3: &str = "sync.userdata.done.v3";
pub const SYNC_USERDATA_ACK_CHUNK_V3: &str = "sync.userdata.ack_chunk.v3";
pub const SYNC_USERDATA_ACK_DONE_V3: &str = "sync.userdata.ack_done.v3";
pub const SYNC_USERDATA_NEED_FULL_V3: &str = "sync.userdata.need_full.v3";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrdtSyncV3Request {
    pub incoming_chunks_v2: Vec<Vec<u8>>,
    pub peer_since_seq: u64,
    pub expected_store_id_hex: Option<String>,
    pub expected_clear_epoch: Option<u64>,
    pub expected_clear_all_epoch: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CrdtSyncV3Response {
    Ok {
        changed: bool,
        digest: SyncDigestV2,
        outgoing_chunks_v2: Vec<Vec<u8>>,
        batch_max_seq: u64,
        has_more: bool,
    },
    NeedFullSync {
        digest: SyncDigestV2,
    },
}

/// Executes one CRDT v3 sync round on a mutable `UserData` store with strict persistence-before-export
/// and persistence-before-ack guarantees:
/// 1. Applies incoming `CNIMEUDZ` chunks idempotently;
/// 2. Persists via `persist_fn` BEFORE exporting any `mutation_seq` or acknowledging the client;
/// 3. Double-checks `(store_id, clear_epoch, clear_all_epoch)` around export to detect TOCTOU
///    concurrent resets (returning `NeedFullSync` if epochs mutated).
pub fn execute_crdt_sync_v3_on_userdata<F>(
    data: &mut UserData,
    mut persist_fn: F,
    req: &CrdtSyncV3Request,
) -> io::Result<CrdtSyncV3Response>
where
    F: FnMut(&UserData) -> io::Result<()>,
{
    let changed = if req.incoming_chunks_v2.is_empty() {
        false
    } else {
        data.apply_sync_chunks_v2(&req.incoming_chunks_v2)?
    };
    // Always durably persist before exporting or returning ack_done.v3 so exported `mutation_seq`
    // values and freshly upgraded `v4 -> v5` / rotated `store_id` identities are crash-safe.
    if changed || data.needs_snapshot_persist() {
        persist_fn(data)?;
        data.mark_persisted();
    }
    let pre_digest = data.sync_digest_v2();
    let batch = data.export_sync_chunks_v2(
        req.peer_since_seq,
        req.expected_store_id_hex.as_deref(),
        req.expected_clear_epoch,
        req.expected_clear_all_epoch,
        DEFAULT_SYNC_CHUNK_TARGET_BYTES,
    )?;
    let post_digest = data.sync_digest_v2();
    if post_digest.store_id_hex != pre_digest.store_id_hex
        || post_digest.clear_epoch != pre_digest.clear_epoch
        || post_digest.clear_all_epoch != pre_digest.clear_all_epoch
    {
        return Ok(CrdtSyncV3Response::NeedFullSync {
            digest: post_digest,
        });
    }
    Ok(CrdtSyncV3Response::Ok {
        changed,
        digest: batch.digest,
        outgoing_chunks_v2: batch.chunks,
        batch_max_seq: batch.batch_max_seq,
        has_more: batch.has_more,
    })
}

pub type CrdtSyncHandler =
    Arc<dyn Fn(CrdtSyncV3Request) -> io::Result<CrdtSyncV3Response> + Send + Sync>;
pub type LuaApplyHandler = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
pub type NodeIdChangeHandler = Arc<dyn Fn([u8; 8]) + Send + Sync>;

pub const DEFAULT_P2P_PORT: u16 = 41890;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingTicketView {
    pub uri: String,
    pub listen_addr: String,
    pub fingerprint_short: String,
    pub expires_in_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PairingPollView {
    Idle,
    Waiting {
        uri: String,
        listen_addr: String,
        fingerprint_short: String,
        expires_in_secs: u64,
    },
    ConfirmSas {
        request_id: u64,
        device_name: String,
        platform: String,
        fingerprint_short: String,
        sas_code: String,
        expires_in_secs: u64,
    },
    Completed {
        device_name: String,
    },
    Burned {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedPhoneItem {
    pub device_id_hex: String,
    pub device_name: String,
    pub platform: String,
    pub fingerprint_short: String,
}

struct PairingUiRuntime {
    phase: PairingUiPhase,
    confirm_responder: Option<(u64, tokio::sync::oneshot::Sender<bool>)>,
}

impl Default for PairingUiRuntime {
    fn default() -> Self {
        Self {
            phase: PairingUiPhase::Idle,
            confirm_responder: None,
        }
    }
}

enum PairingUiPhase {
    Idle,
    Waiting {
        uri: String,
        listen_addr: String,
        fingerprint_short: String,
        expires_at: Instant,
        ttl_secs: u64,
    },
    ConfirmSas {
        request_id: u64,
        device_name: String,
        platform: String,
        fingerprint_short: String,
        sas_code: String,
        expires_at: Instant,
    },
    Completed {
        device_name: String,
    },
    Burned {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingLuaView {
    pub from_device_name: String,
    pub sha384_hex: String,
    pub script: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubPeerSummaryView {
    pub device_id_hex: String,
    pub device_name: String,
    pub platform: String,
    pub online: bool,
    pub can_serve_compute: bool,
    pub stun_ipv4: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubAccountStatusView {
    pub linked: bool,
    pub device_id_hex: String,
    pub self_device_name: String,
    pub hub_base_url: String,
    pub stun_ipv4: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nat_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_node_id: Option<String>,
    pub online_peers: usize,
    pub peers: Vec<HubPeerSummaryView>,
    pub pending_lua: Option<PendingLuaView>,
    #[serde(default)]
    pub dir_seq: u64,
    #[serde(default)]
    pub last_dir_sync_unix: i64,
    #[serde(default)]
    pub trusted_cloud_peers: usize,
    #[serde(default)]
    pub dir_sync_in_flight: bool,
    #[serde(default)]
    pub dir_sync_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir_sync_last_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir_sync_last_error: Option<String>,
    #[serde(default)]
    pub dir_sync_cooldown_remaining_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum HubDirectoryRefreshResult {
    Triggered { prev_sync_seq: u64 },
    InProgress { prev_sync_seq: u64 },
    Cooldown { retry_after_secs: u64 },
    NotLinked,
    NotRunning,
}

#[derive(Clone, Debug, Default)]
struct HubDirSyncState {
    last_attempt_at: Option<Instant>,
    trigger_pending: bool,
    in_flight: bool,
    sync_seq: u64,
    last_result_ok: Option<bool>,
    last_error: Option<String>,
}

impl HubDirSyncState {
    fn cooldown_remaining_secs(&self) -> u64 {
        let Some(last) = self.last_attempt_at else {
            return 0;
        };
        let elapsed = last.elapsed();
        if elapsed >= PASSPORT_EMERGENCY_MIN_GAP {
            return 0;
        }
        let rem = PASSPORT_EMERGENCY_MIN_GAP.saturating_sub(elapsed);
        rem.as_secs()
            .saturating_add(u64::from(rem.subsec_nanos() > 0))
            .max(1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HubLinkPollView {
    Idle,
    Starting,
    Waiting {
        user_code: String,
        verify_url: String,
        hub_base_url: String,
    },
    Linked,
    Expired,
    Error {
        message: String,
    },
}

#[derive(Clone, Debug, Default)]
struct HubRuntimeSnapshot {
    stun_ipv4: Option<String>,
    nat_type: Option<String>,
    relay_node_id: Option<String>,
    peers: Vec<HubPeerSummaryView>,
}

#[derive(Clone)]
struct SignalAuthState {
    passport: Zeroizing<String>,
    relay_map: VerifiedRelayMap,
    allow_dev: bool,
}

enum HubLinkUiState {
    Idle,
    Starting {
        link_gen: u64,
    },
    Waiting {
        link_gen: u64,
        session: HubLinkSession,
        hub_base_url: String,
    },
    Linked,
    Expired,
    Error(String),
}

struct ActiveHostRelay {
    id: u64,
    from_device_id: [u8; 16],
    peer_fp48: [u8; SHA384_BYTES],
    virtual_addr: Option<SocketAddr>,
    cancel_tx: tokio::sync::watch::Sender<bool>,
}

#[derive(Default)]
struct HostRelayState {
    active: HashMap<String, ActiveHostRelay>,
    seen_sessions: VecDeque<(String, Instant)>,
    recent_joins: VecDeque<Instant>,
}

impl HostRelayState {
    fn prune_locked(&mut self, now: Instant) {
        while self
            .seen_sessions
            .front()
            .is_some_and(|(_, ts)| now.saturating_duration_since(*ts) >= RELAY_SEEN_DEDUP_TTL)
        {
            self.seen_sessions.pop_front();
        }
        while self
            .recent_joins
            .front()
            .is_some_and(|ts| now.saturating_duration_since(*ts) >= RELAY_JOIN_RATE_WINDOW)
        {
            self.recent_joins.pop_front();
        }
    }
}

struct ActiveRelayGuard {
    session_id: String,
    id: u64,
    relay_state: Arc<Mutex<HostRelayState>>,
}

impl Drop for ActiveRelayGuard {
    fn drop(&mut self) {
        let mut st = self
            .relay_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if st
            .active
            .get(&self.session_id)
            .is_some_and(|e| e.id == self.id)
        {
            st.active.remove(&self.session_id);
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct PromotedPeerState {
    last_instance_nonce: [u8; 16],
    last_promote_gen: u64,
    promoted_conn_id: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct RankBiStreamPayloadV1 {
    frame_b64: String,
}

struct PeerSdrRuntime {
    active_sdr_conns: usize,
    active_session_epoch: Option<u32>,
    epoch_anchor_calibrated: bool,
    dedup: ActiveActiveDedupEngine,
    fec_assembler: FecGroupAssembler,
    resp_fec_sender: SmallBurstFecSender,
    resp_adaptive_fec: AdaptiveFecController,
    rank_slot: Arc<Mutex<LatestWinsSlot<RankRequestPayload>>>,
    next_word_slot: Arc<Mutex<LatestWinsSlot<NextWordRequestPayload>>>,
    connected_at: Instant,
}

impl PeerSdrRuntime {
    fn new() -> Self {
        Self {
            active_sdr_conns: 0,
            active_session_epoch: None,
            epoch_anchor_calibrated: false,
            dedup: ActiveActiveDedupEngine::new(None),
            fec_assembler: FecGroupAssembler::new(0),
            resp_fec_sender: SmallBurstFecSender::new(0),
            resp_adaptive_fec: AdaptiveFecController::default(),
            rank_slot: Arc::new(Mutex::new(LatestWinsSlot::default())),
            next_word_slot: Arc::new(Mutex::new(LatestWinsSlot::default())),
            connected_at: Instant::now(),
        }
    }
}

type ActiveConnEntry = (u64, [u8; SHA384_BYTES], SdrWireMode, P2pConnection);
type ActiveConnList = Arc<Mutex<Vec<ActiveConnEntry>>>;
type PeerNameList = Arc<Mutex<Vec<([u8; SHA384_BYTES], String)>>>;
type LinkedPeerSaveOutput = Option<([u8; 16], Vec<[u8; SHA384_BYTES]>)>;

const V3_RELAY_MAP_REFETCH_MIN_GAP: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct HostBridgeContext {
    env: P2pPlatformEnv,
    dir: PathBuf,
    creds_path: PathBuf,
    creds_lock: Arc<Mutex<()>>,
    client_keys: Arc<ClientKeySet>,
    fallback_relay_map_url: Arc<String>,
    host_identity_seed: Arc<Zeroizing<[u8; 32]>>,
    pc_device_id: Arc<Mutex<[u8; 16]>>,
    pc_device_name: String,
    pc_fp48: [u8; SHA384_BYTES],
    mdns_secret: Arc<Mutex<Zeroizing<[u8; MDNS_SECRET_BYTES]>>>,
    mdns_refresh_notify: Arc<tokio::sync::Notify>,
    lan_responder_state: Arc<Mutex<LanResponderState>>,
    unified_trust: Arc<Mutex<UnifiedTrustState>>,
    trust_state: Arc<Mutex<ServerTrustState>>,
    revocation_epoch: Arc<AtomicU64>,
    conn_tracker: Arc<SdrPeerConnectionTracker>,
    epoch_allocator: Arc<Mutex<HostPeerEpochAllocator>>,
    per_peer_sdr: Arc<Mutex<HashMap<[u8; SHA384_BYTES], Arc<Mutex<PeerSdrRuntime>>>>>,
    sdr_relay_map_v3_cache: Arc<Mutex<Option<(Instant, VerifiedSdrRelayMapV3)>>>,
    last_v3_refetch_at: Arc<Mutex<Option<Instant>>>,
    callee_v3_dedup: Arc<Mutex<CalleeRelayInviteDedupCache>>,
    pairing_ui: Arc<Mutex<PairingUiRuntime>>,
    hub_runtime: Arc<Mutex<HubRuntimeSnapshot>>,
    dir_sync: Arc<Mutex<HubDirSyncState>>,
    hub_link_state: Option<Arc<Mutex<HubLinkUiState>>>,
    pending_lua: Arc<Mutex<Option<PendingLuaView>>>,
    crdt_sync: Option<CrdtSyncHandler>,
    lua_apply: Option<LuaApplyHandler>,
    on_node_id: Option<NodeIdChangeHandler>,
    diag_logger: Option<Arc<dyn P2pDiagLogger>>,
    last_stun_nat: Arc<Mutex<Option<NatType>>>,
    port_mapping_enabled: Arc<AtomicBool>,
    active_port_mapping: Arc<Mutex<Option<(Instant, PortMappingLease)>>>,
    wake_hub: Arc<(Mutex<bool>, Condvar)>,
    passport_refresh_requested: Arc<AtomicBool>,
    relay_map_fallback_requested: Arc<AtomicBool>,
    signal_auth_tx: tokio::sync::watch::Sender<Option<SignalAuthState>>,
    hub_workers_alive: Arc<(Mutex<usize>, Condvar)>,
    clipboard_state: Arc<ClipboardSyncState>,
    clipboard_tx: tokio::sync::broadcast::Sender<ClipboardSyncItemV1>,
    active_conns: ActiveConnList,
    active_conn_last_rx: Arc<Mutex<HashMap<u64, u64>>>,
    promoted_peers: Arc<Mutex<HashMap<[u8; SHA384_BYTES], PromotedPeerState>>>,
    peer_names: PeerNameList,
    stun_mux_slot: Arc<Mutex<Option<P2pStunMuxHandle>>>,
    relay_state: Arc<Mutex<HostRelayState>>,
    relay_epoch_tx: tokio::sync::watch::Sender<u64>,
    infer_sem: Arc<tokio::sync::Semaphore>,
    crdt_sem: Arc<tokio::sync::Semaphore>,
    clip_sem: Arc<tokio::sync::Semaphore>,
    bidi_sem: Arc<tokio::sync::Semaphore>,
    lua_validate_sem: Arc<tokio::sync::Semaphore>,
}

impl HostBridgeContext {
    fn request_passport_refresh(&self, also_fallback_relay_map: bool) {
        self.passport_refresh_requested
            .store(true, Ordering::Release);
        if also_fallback_relay_map {
            self.relay_map_fallback_requested
                .store(true, Ordering::Release);
        }
        let (lock, cvar) = &*self.wake_hub;
        let mut w = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *w = true;
        cvar.notify_all();
    }
}

static NEXT_ACTIVE_CONN_ID: AtomicU64 = AtomicU64::new(1);
static CONN_RX_TICK_SEQ: AtomicU64 = AtomicU64::new(1);

struct ActiveConnGuard {
    id: u64,
    peer_fp48: [u8; SHA384_BYTES],
    wire_mode: SdrWireMode,
    conns: ActiveConnList,
    last_rx: Arc<Mutex<HashMap<u64, u64>>>,
    promoted_peers: Arc<Mutex<HashMap<[u8; SHA384_BYTES], PromotedPeerState>>>,
    per_peer_sdr: Arc<Mutex<HashMap<[u8; SHA384_BYTES], Arc<Mutex<PeerSdrRuntime>>>>>,
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        {
            let mut list = self.conns.lock().unwrap_or_else(PoisonError::into_inner);
            list.retain(|(id, _, _, _)| *id != self.id);
        }
        {
            let mut rx = self.last_rx.lock().unwrap_or_else(PoisonError::into_inner);
            rx.remove(&self.id);
        }
        {
            let mut promoted = self
                .promoted_peers
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(st) = promoted.get_mut(&self.peer_fp48) {
                if st.promoted_conn_id == self.id {
                    st.promoted_conn_id = 0;
                }
            }
        }
        if self.wire_mode == SdrWireMode::SdrNativeV1 {
            let mut map = self
                .per_peer_sdr
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let remove_peer = if let Some(rt_arc) = map.get(&self.peer_fp48) {
                let mut rt = rt_arc.lock().unwrap_or_else(PoisonError::into_inner);
                rt.active_sdr_conns = rt.active_sdr_conns.saturating_sub(1);
                if rt.active_sdr_conns == 0 {
                    rt.active_session_epoch = None;
                    rt.epoch_anchor_calibrated = false;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if remove_peer {
                map.remove(&self.peer_fp48);
            }
        }
    }
}

impl HostBridgeContext {
    fn is_peer_fp_pinned(&self, fp48: &[u8; SHA384_BYTES]) -> bool {
        self.unified_trust
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .records
            .iter()
            .any(|r| verify_slices_are_equal(&r.canonical_fp_sha384, fp48).is_ok())
    }

    fn peer_device_name(&self, fp48: &[u8; SHA384_BYTES]) -> Option<String> {
        self.peer_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(k, _)| k == fp48)
            .map(|(_, name)| name.clone())
    }

    fn get_or_create_peer_sdr(&self, fp48: [u8; SHA384_BYTES]) -> Arc<Mutex<PeerSdrRuntime>> {
        let mut map = self
            .per_peer_sdr
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        Arc::clone(
            map.entry(fp48)
                .or_insert_with(|| Arc::new(Mutex::new(PeerSdrRuntime::new()))),
        )
    }

    fn set_active_pairing_window(&self, window: Option<PairingWindow>) {
        let sdr_window = window.as_ref().map(|w| sdr_crypto::PairingWindow {
            nonce: w.nonce,
            expires_at: w.expires_at,
            active_quarantined: w.active_quarantined,
        });
        {
            let mut ut = self
                .unified_trust
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            ut.active_pairing = sdr_window;
        }
        {
            let mut trust = self
                .trust_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            trust.active_pairing = window;
        }
    }

    fn close_relay_slot_for_addr(&self, addr: SocketAddr) {
        if !is_virtual_relay_ip(addr.ip()) {
            return;
        }
        let target = normalize_virtual_addr(addr);
        let cancel_txs: Vec<tokio::sync::watch::Sender<bool>> = {
            let mut relay = self
                .relay_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut txs = Vec::new();
            relay.active.retain(|_, entry| {
                let matches = entry
                    .virtual_addr
                    .is_some_and(|a| normalize_virtual_addr(a) == target);
                if matches {
                    txs.push(entry.cancel_tx.clone());
                    false
                } else {
                    true
                }
            });
            txs
        };
        for tx in cancel_txs {
            let _ = tx.send(true);
        }
        let mux = self
            .stun_mux_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(mux) = mux {
            mux.close_relay_slot_for_addr(addr);
        }
    }

    fn close_conn_and_relay_slot(&self, conn: &P2pConnection, reason: &[u8]) {
        let remote = conn.remote_address();
        conn.close(0u32.into(), reason);
        if is_virtual_relay_ip(remote.ip()) {
            self.close_relay_slot_for_addr(remote);
        }
    }

    fn has_live_conn_on_virtual_addr(&self, addr: SocketAddr) -> bool {
        let target = normalize_virtual_addr(addr);
        self.active_conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|(_, _, _, conn)| {
                conn.close_reason().is_none()
                    && normalize_virtual_addr(conn.remote_address()) == target
            })
    }

    fn release_active_port_mapping_async(&self) {
        let lease = self
            .active_port_mapping
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((_, lease)) = lease {
            let _ = thread::Builder::new()
                .name("cnime-portmap-release".into())
                .spawn(move || release_udp_port_mapping(&lease));
        }
    }

    fn release_active_port_mapping(&self) {
        let lease = self
            .active_port_mapping
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some((_, lease)) = lease {
            release_udp_port_mapping(&lease);
        }
    }

    fn touch_conn_rx(&self, conn_id: u64) {
        let tick = CONN_RX_TICK_SEQ.fetch_add(1, Ordering::Relaxed);
        self.active_conn_last_rx
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(conn_id, tick);
    }

    fn disconnect_peer_fp48(&self, fp48: &[u8; SHA384_BYTES]) {
        self.revocation_epoch.fetch_add(1, Ordering::AcqRel);
        self.conn_tracker.revoke_peer(fp48);
        self.per_peer_sdr
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(fp48);
        self.promoted_peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(fp48);
        let mut relay_addrs = Vec::new();
        {
            let mut conns = self
                .active_conns
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut i = 0;
            while i < conns.len() {
                if &conns[i].1 == fp48 {
                    let (_, _, _, conn) = conns.swap_remove(i);
                    let remote = conn.remote_address();
                    if is_virtual_relay_ip(remote.ip()) {
                        relay_addrs.push(remote);
                    }
                    conn.close(0u32.into(), b"peer_revoked");
                } else {
                    i += 1;
                }
            }
        }
        let mut cancel_txs = Vec::new();
        {
            let mut relay = self
                .relay_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            relay.active.retain(|_, entry| {
                if &entry.peer_fp48 == fp48 {
                    if let Some(addr) = entry.virtual_addr {
                        relay_addrs.push(addr);
                    }
                    cancel_txs.push(entry.cancel_tx.clone());
                    false
                } else {
                    true
                }
            });
        }
        for tx in cancel_txs {
            let _ = tx.send(true);
        }
        if !relay_addrs.is_empty() {
            let mux = self
                .stun_mux_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(mux) = mux {
                for addr in relay_addrs {
                    mux.close_relay_slot_for_addr(addr);
                }
            }
        }
    }

    fn cancel_relays_for_device(&self, device_id: &[u8; 16]) {
        let mut relay_addrs = Vec::new();
        let mut cancel_txs = Vec::new();
        {
            let mut relay = self
                .relay_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            relay.active.retain(|_, entry| {
                if &entry.from_device_id == device_id {
                    if let Some(addr) = entry.virtual_addr {
                        relay_addrs.push(addr);
                    }
                    cancel_txs.push(entry.cancel_tx.clone());
                    false
                } else {
                    true
                }
            });
        }
        for tx in cancel_txs {
            let _ = tx.send(true);
        }
        if !relay_addrs.is_empty() {
            let mux = self
                .stun_mux_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(mux) = mux {
                for addr in relay_addrs {
                    mux.close_relay_slot_for_addr(addr);
                }
            }
        }
    }

    fn cancel_all_relays(&self) {
        self.relay_epoch_tx.send_modify(|g| *g = g.wrapping_add(1));
        let cancel_txs: Vec<tokio::sync::watch::Sender<bool>> = {
            let mut relay = self
                .relay_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            relay
                .active
                .drain()
                .map(|(_, entry)| entry.cancel_tx)
                .collect()
        };
        for tx in cancel_txs {
            let _ = tx.send(true);
        }
        let mux = self
            .stun_mux_slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(mux) = mux {
            mux.close_all_relay_slots();
        }
    }
}

/// Runs the Windows Host PQC QUIC server (`ML-DSA-87 + ML-KEM-1024 + AES-256-GCM`) to answer
/// mobile `RankRequest` frames using the host's neural/hybrid language models.
pub struct P2pHostBridge {
    listen_addr: SocketAddr,
    is_dual_stack: bool,
    fingerprint_short: String,
    pairing_uri: String,
    ctx: Option<HostBridgeContext>,
    clipboard_watcher: Mutex<Option<Box<dyn Send>>>,
    stop_flag: Arc<AtomicBool>,
    stop_tx: Option<tokio::sync::watch::Sender<bool>>,
    join: Option<JoinHandle<()>>,
}

static LOCAL_CLIPBOARD_SEQ: AtomicU64 = AtomicU64::new(1);

impl P2pHostBridge {
    pub fn start_from_dir(dir: &Path, bind_addr: SocketAddr) -> io::Result<Self> {
        let platform = if cfg!(target_os = "macos") {
            PlatformKind::MacOS
        } else {
            PlatformKind::Windows
        };
        Self::start_from_dir_with_env(
            dir,
            bind_addr,
            P2pPlatformEnv::headless(platform),
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
    }

    pub fn start_from_dir_with_env(
        dir: &Path,
        bind_addr: SocketAddr,
        env: P2pPlatformEnv,
        creds_lock: Arc<Mutex<()>>,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
        on_node_id: Option<NodeIdChangeHandler>,
    ) -> io::Result<Self> {
        Self::start_from_dir_with_env_inner(
            dir,
            bind_addr,
            env,
            creds_lock,
            crdt_sync,
            lua_apply,
            on_node_id,
            None,
            Arc::new(ClientKeySet::embedded()),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_from_dir_with_env_inner(
        dir: &Path,
        bind_addr: SocketAddr,
        env: P2pPlatformEnv,
        creds_lock: Arc<Mutex<()>>,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
        on_node_id: Option<NodeIdChangeHandler>,
        hub_link_state: Option<Arc<Mutex<HubLinkUiState>>>,
        client_keys: Arc<ClientKeySet>,
        fallback_relay_map_url: Arc<String>,
    ) -> io::Result<Self> {
        Self::start_from_dir_with_env_and_diag(
            dir,
            bind_addr,
            env,
            creds_lock,
            crdt_sync,
            lua_apply,
            on_node_id,
            hub_link_state,
            client_keys,
            fallback_relay_map_url,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_from_dir_with_env_and_diag(
        dir: &Path,
        bind_addr: SocketAddr,
        env: P2pPlatformEnv,
        creds_lock: Arc<Mutex<()>>,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
        on_node_id: Option<NodeIdChangeHandler>,
        hub_link_state: Option<Arc<Mutex<HubLinkUiState>>>,
        client_keys: Arc<ClientKeySet>,
        fallback_relay_map_url: Arc<String>,
        diag_logger: Option<Arc<dyn P2pDiagLogger>>,
    ) -> io::Result<Self> {
        set_local_utc_offset_minutes(env.probe.local_utc_offset_minutes());
        let creds_path = dir.join(env.credentials.credentials_filename());
        let blob = {
            let _g = creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let mut b = env.credentials.load_or_init(&creds_path)?;
            if b.mdns_secret.is_none() {
                let sec = Zeroizing::new(
                    generate_mdns_secret().map_err(|e| io::Error::other(e.to_string()))?,
                );
                b.mdns_secret = Some(*sec);
                env.credentials.save(&creds_path, &b)?;
            }
            b
        };
        if let Some(ref cb) = on_node_id {
            cb(ime_user_data::derive_node_id(&blob.device_id));
        }
        let seed = Zeroizing::new(blob.mldsa87_seed);
        let identity =
            MlDsa87Identity::from_seed(*seed).map_err(|e| io::Error::other(e.to_string()))?;
        let mdns_secret = Zeroizing::new(
            blob.mdns_secret
                .ok_or_else(|| io::Error::other("missing mDNS secret"))?,
        );
        let mut trusted_keys = Vec::with_capacity(blob.trusted_peers.len());
        let mut initial_peer_names = Vec::with_capacity(blob.trusted_peers.len());
        for peer in &blob.trusted_peers {
            if peer.validate().is_ok()
                && !blob.is_peer_revoked(&peer.device_id, &peer.pubkey_sha384)
                && let Ok(pk) =
                    <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(peer.mldsa87_pubkey.as_slice())
            {
                let fp48 = sha384_bytes(&pk);
                trusted_keys.push(pk);
                initial_peer_names.push((fp48, peer.device_name.clone()));
            }
        }
        let unified_trust = Arc::new(Mutex::new(blob.build_unified_trust_state()));
        let trust_state = Arc::new(Mutex::new(ServerTrustState {
            pinned_pubkeys: trusted_keys,
            active_pairing: None,
        }));
        let allow_dev_init = is_dev_loopback_hub_url(&blob.hub_base_url);
        let initial_v3_map =
            load_cached_sdr_relay_map_v3(&blob, &client_keys, now_unix_secs(), allow_dev_init)
                .map(|m| (Instant::now(), m));
        let pc_device_name = env.probe.host_device_name();
        let initial_signal_auth = build_signal_auth_from_blob(&blob, &client_keys);
        let initial_peers = hub_peer_summaries_from_creds(&blob);
        let lan_responder_state = Arc::new(Mutex::new(LanResponderState {
            lan_discovery_key: blob.lan_discovery_key,
            self_device_id: blob.device_id,
            quic_port: 0,
        }));
        let ctx = HostBridgeContext {
            env,
            dir: dir.to_path_buf(),
            creds_path,
            creds_lock,
            client_keys,
            fallback_relay_map_url,
            host_identity_seed: Arc::new(Zeroizing::new(*seed)),
            pc_device_id: Arc::new(Mutex::new(blob.device_id)),
            pc_device_name,
            pc_fp48: identity.fingerprint_sha384(),
            mdns_secret: Arc::new(Mutex::new(mdns_secret)),
            mdns_refresh_notify: Arc::new(tokio::sync::Notify::new()),
            lan_responder_state,
            unified_trust: Arc::clone(&unified_trust),
            trust_state: Arc::clone(&trust_state),
            revocation_epoch: Arc::new(AtomicU64::new(0)),
            conn_tracker: Arc::new(SdrPeerConnectionTracker::new()),
            epoch_allocator: Arc::new(Mutex::new(HostPeerEpochAllocator::new())),
            per_peer_sdr: Arc::new(Mutex::new(HashMap::new())),
            sdr_relay_map_v3_cache: Arc::new(Mutex::new(initial_v3_map)),
            last_v3_refetch_at: Arc::new(Mutex::new(None)),
            callee_v3_dedup: Arc::new(Mutex::new(CalleeRelayInviteDedupCache::new())),
            pairing_ui: Arc::new(Mutex::new(PairingUiRuntime::default())),
            hub_runtime: Arc::new(Mutex::new(HubRuntimeSnapshot {
                peers: initial_peers,
                ..HubRuntimeSnapshot::default()
            })),
            dir_sync: Arc::new(Mutex::new(HubDirSyncState::default())),
            hub_link_state,
            pending_lua: Arc::new(Mutex::new(None)),
            crdt_sync,
            lua_apply,
            on_node_id,
            diag_logger,
            last_stun_nat: Arc::new(Mutex::new(None)),
            port_mapping_enabled: Arc::new(AtomicBool::new(false)),
            active_port_mapping: Arc::new(Mutex::new(None)),
            wake_hub: Arc::new((Mutex::new(false), Condvar::new())),
            passport_refresh_requested: Arc::new(AtomicBool::new(false)),
            relay_map_fallback_requested: Arc::new(AtomicBool::new(false)),
            signal_auth_tx: tokio::sync::watch::channel(initial_signal_auth).0,
            hub_workers_alive: Arc::new((Mutex::new(0), Condvar::new())),
            clipboard_state: Arc::new(ClipboardSyncState::new(false)),
            clipboard_tx: tokio::sync::broadcast::channel(16).0,
            active_conns: Arc::new(Mutex::new(Vec::new())),
            active_conn_last_rx: Arc::new(Mutex::new(HashMap::new())),
            promoted_peers: Arc::new(Mutex::new(HashMap::new())),
            peer_names: Arc::new(Mutex::new(initial_peer_names)),
            stun_mux_slot: Arc::new(Mutex::new(None)),
            relay_state: Arc::new(Mutex::new(HostRelayState::default())),
            relay_epoch_tx: tokio::sync::watch::channel(0_u64).0,
            infer_sem: Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_INFER_CONCURRENCY)),
            crdt_sem: Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_CRDT_CONCURRENCY)),
            clip_sem: Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_CLIPBOARD_CONCURRENCY)),
            bidi_sem: Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_BIDI_CONCURRENCY)),
            lua_validate_sem: Arc::new(tokio::sync::Semaphore::new(
                MAX_GLOBAL_LUA_VALIDATE_CONCURRENCY,
            )),
        };
        Self::start_internal(
            bind_addr,
            identity,
            ServerBackendPolicy::MultiProfile(unified_trust),
            Some(ctx),
            true,
        )
    }

    pub fn start_with_identity(
        bind_addr: SocketAddr,
        identity: MlDsa87Identity,
        trust_policy: TrustPolicy,
    ) -> io::Result<Self> {
        Self::start_internal(
            bind_addr,
            identity,
            ServerBackendPolicy::Legacy(trust_policy),
            None,
            false,
        )
    }

    fn start_internal(
        bind_addr: SocketAddr,
        identity: MlDsa87Identity,
        backend_policy: ServerBackendPolicy,
        ctx: Option<HostBridgeContext>,
        enable_mdns: bool,
    ) -> io::Result<Self> {
        let fp = identity.fingerprint_sha384();
        let fp_hex = encode_hex(&fp);
        let fp_short: String = fp_hex.chars().take(16).collect();
        let mut nonce = [0_u8; PAIRING_NONCE_BYTES];
        fill_random(&mut nonce)?;

        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_flag_rt = Arc::clone(&stop_flag);
        let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<io::Result<(SocketAddr, bool)>>(1);
        let loop_ctx = ctx.clone();
        let mdns_secret_ref = ctx.as_ref().map(|c| Arc::clone(&c.mdns_secret));
        let mdns_refresh_notify = ctx
            .as_ref()
            .map(|c| Arc::clone(&c.mdns_refresh_notify))
            .unwrap_or_else(|| Arc::new(tokio::sync::Notify::new()));
        if enable_mdns && mdns_secret_ref.is_none() {
            return Err(io::Error::other("mDNS advertiser requires a persisted secret"));
        }

        let join = thread::Builder::new()
            .name("cnime-p2p-host".to_owned())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(io::Error::other(e.to_string())));
                        return;
                    }
                };
                runtime.block_on(async move {
                    enum BoundHostServer {
                        MultiProfile(P2pMultiProfileServer),
                        Legacy(P2pServer),
                    }
                    let server = match backend_policy {
                        ServerBackendPolicy::MultiProfile(ut) => {
                            match bind_multi_profile_server_with_fallback(bind_addr, &identity, ut) {
                                Ok(s) => BoundHostServer::MultiProfile(s),
                                Err(e) => {
                                    let _ = ready_tx.send(Err(e));
                                    return;
                                }
                            }
                        }
                        ServerBackendPolicy::Legacy(tp) => {
                            match bind_p2p_server_with_fallback(bind_addr, &identity, tp) {
                                Ok(s) => BoundHostServer::Legacy(s),
                                Err(e) => {
                                    let _ = ready_tx.send(Err(e));
                                    return;
                                }
                            }
                        }
                    };
                    let addr = match &server {
                        BoundHostServer::MultiProfile(s) => s.local_addr(),
                        BoundHostServer::Legacy(s) => s.local_addr(),
                    };
                    let addr = match addr {
                        Ok(a) => a,
                        Err(e) => {
                            let _ = ready_tx.send(Err(io::Error::other(e.to_string())));
                            return;
                        }
                    };
                    let mux_handle = match &server {
                        BoundHostServer::MultiProfile(s) => s.stun_mux().clone(),
                        BoundHostServer::Legacy(s) => s.stun_mux().clone(),
                    };
                    let is_dual_stack = mux_handle.is_dual_stack();

                    // Hold the shared STUN mux inside an Option cleared immediately on shutdown so
                    // detached Hub worker threads NEVER pin UDP port 41890 after `stop()`.
                    // Populate BEFORE signaling `ready_tx` so callers that immediately inspect
                    // `stun_mux_slot` or call `stop()` after `start()` returns never race.
                    if let Some(ref c) = loop_ctx {
                        *c.stun_mux_slot
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = Some(mux_handle);
                        c.lan_responder_state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .quic_port = addr.port();
                    }
                    let _ = ready_tx.send(Ok((addr, is_dual_stack)));
                    let rt_handle = tokio::runtime::Handle::current();
                    if let Some(hub_ctx) = loop_ctx.clone() {
                        // Best-effort L0 passive LAN UDP responder on port 41891 (zero idle traffic).
                        if enable_mdns {
                            let lan_state = Arc::clone(&hub_ctx.lan_responder_state);
                            let lan_stop_rx = stop_rx.clone();
                            if let Ok(lan_sock) = tokio::net::UdpSocket::bind(SocketAddr::from((
                                Ipv4Addr::UNSPECIFIED,
                                LAN_DISCOVERY_UDP_PORT,
                            )))
                            .await
                            {
                                tokio::spawn(run_lan_discovery_responder(
                                    lan_sock,
                                    lan_state,
                                    lan_stop_rx,
                                ));
                            }
                        }
                        spawn_hub_workers(
                            hub_ctx,
                            addr,
                            is_dual_stack,
                            rt_handle,
                            stop_flag_rt,
                            stop_rx.clone(),
                        );
                    }

                    let mdns_advertiser = if enable_mdns {
                        mdns_secret_ref
                            .as_ref()
                            .and_then(|sec| MdnsAdvertiser::start(addr, is_dual_stack, Arc::clone(sec)))
                    } else {
                        None
                    };
                    let mut mdns_tick = tokio::time::interval(Duration::from_secs(60));
                    mdns_tick.tick().await;
                    let mut last_alpn_mismatch_log: Option<Instant> = None;

                    loop {
                        match &server {
                            BoundHostServer::MultiProfile(mp_srv) => {
                                tokio::select! {
                                    _ = stop_rx.changed() => {
                                        if *stop_rx.borrow() {
                                            break;
                                        }
                                    }
                                    _ = mdns_refresh_notify.notified() => {
                                        if let Some(ref adv) = mdns_advertiser {
                                            adv.force_refresh();
                                        }
                                    }
                                    _ = mdns_tick.tick() => {
                                        if let Some(ref adv) = mdns_advertiser {
                                            adv.refresh_if_slot_changed();
                                        }
                                    }
                                    accepted = mp_srv.accept_multi_profile() => {
                                        match accepted {
                                            Ok(Some(peer)) => {
                                                let conn_ctx = loop_ctx.clone();
                                                tokio::spawn(async move {
                                                    dispatch_accepted_multi_profile_peer(peer, conn_ctx).await;
                                                });
                                            }
                                            Ok(None) => break,
                                            Err(TransportError::ProtocolVersionMismatch { local, .. }) => {
                                                let now = Instant::now();
                                                if last_alpn_mismatch_log
                                                    .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(10))
                                                {
                                                    last_alpn_mismatch_log = Some(now);
                                                    if let Some(ref c) = loop_ctx {
                                                        p2p_diag!(
                                                            c.diag_logger,
                                                            P2pDiagLevel::Warn,
                                                            "alpn_protocol_mismatch",
                                                            "local_pv={}",
                                                            local
                                                        );
                                                    }
                                                }
                                                continue;
                                            }
                                            Err(_) => continue,
                                        }
                                    }
                                }
                            }
                            BoundHostServer::Legacy(leg_srv) => {
                                tokio::select! {
                                    _ = stop_rx.changed() => {
                                        if *stop_rx.borrow() {
                                            break;
                                        }
                                    }
                                    _ = mdns_refresh_notify.notified() => {
                                        if let Some(ref adv) = mdns_advertiser {
                                            adv.force_refresh();
                                        }
                                    }
                                    _ = mdns_tick.tick() => {
                                        if let Some(ref adv) = mdns_advertiser {
                                            adv.refresh_if_slot_changed();
                                        }
                                    }
                                    accepted = leg_srv.accept_classified() => {
                                        match accepted {
                                            Ok(Some(peer)) => {
                                                let conn_ctx = loop_ctx.clone();
                                                tokio::spawn(async move {
                                                    dispatch_accepted_peer(peer, conn_ctx).await;
                                                });
                                            }
                                            Ok(None) => break,
                                            Err(TransportError::ProtocolVersionMismatch { local, .. }) => {
                                                let now = Instant::now();
                                                if last_alpn_mismatch_log
                                                    .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(10))
                                                {
                                                    last_alpn_mismatch_log = Some(now);
                                                    if let Some(ref c) = loop_ctx {
                                                        p2p_diag!(
                                                            c.diag_logger,
                                                            P2pDiagLevel::Warn,
                                                            "alpn_protocol_mismatch",
                                                            "local_pv={}",
                                                            local
                                                        );
                                                    }
                                                }
                                                continue;
                                            }
                                            Err(_) => continue,
                                        }
                                    }
                                }
                            }
                        }
                    }
                    // Cancel active relays and drop every UDP socket handle before closing the server
                    // so the OS frees the port at once and no relay task lingers during shutdown.
                    if let Some(ref c) = loop_ctx {
                        c.cancel_all_relays();
                        let mut slot = c
                            .stun_mux_slot
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        *slot = None;
                    }
                    drop(mdns_advertiser);
                    match server {
                        BoundHostServer::MultiProfile(s) => s.close(),
                        BoundHostServer::Legacy(s) => s.close(),
                    }
                });
                runtime.shutdown_timeout(Duration::from_millis(500));
            })?;

        let (listen_addr, is_dual_stack) = ready_rx
            .recv()
            .map_err(|_| io::Error::other("cnime-p2p-host failed to report bind address"))??;
        if let Some(ref c) = ctx {
            p2p_diag!(
                c.diag_logger,
                P2pDiagLevel::Info,
                "listen_started",
                "port={} dual_stack={}",
                listen_addr.port(),
                is_dual_stack
            );
        }
        let pairing_addr = resolve_pairing_addr_for_socket(listen_addr, is_dual_stack);
        let pairing_uri = QrPairingTicket {
            fingerprint_sha384: fp,
            addr: pairing_addr,
            nonce,
        }
        .to_uri();

        Ok(Self {
            listen_addr,
            is_dual_stack,
            fingerprint_short: fp_short,
            pairing_uri,
            ctx,
            clipboard_watcher: Mutex::new(None),
            stop_flag,
            stop_tx: Some(stop_tx),
            join: Some(join),
        })
    }

    #[must_use]
    pub const fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    #[must_use]
    pub fn pairing_uri(&self) -> &str {
        &self.pairing_uri
    }

    #[must_use]
    pub fn status_line(&self) -> String {
        let clip_note = if self
            .ctx
            .as_ref()
            .is_some_and(|c| c.clipboard_state.is_enabled())
        {
            "，剪贴板同步已开启"
        } else {
            ""
        };
        format!(
            "手机协同：正在监听 {}（ML-DSA-87 指纹 {}），只接受已配对的手机{clip_note}。",
            self.listen_addr, self.fingerprint_short
        )
    }

    pub fn set_port_mapping_enabled(&self, enabled: bool) {
        let Some(ctx) = &self.ctx else {
            return;
        };
        let prev = ctx.port_mapping_enabled.swap(enabled, Ordering::AcqRel);
        if !enabled && prev {
            // Release off-thread so settings UI callbacks never block up to 800ms on router I/O.
            ctx.release_active_port_mapping_async();
        } else if enabled && !prev {
            // Wake Hub / signal-WS supervisor to refresh presence with the newly enabled mapping.
            let (lock, cvar) = &*ctx.wake_hub;
            let mut w = lock.lock().unwrap_or_else(PoisonError::into_inner);
            *w = true;
            cvar.notify_all();
            ctx.signal_auth_tx.send_modify(|_| {});
        }
    }

    pub fn set_clipboard_sync_enabled(&self, enabled: bool) {
        let Some(ctx) = &self.ctx else {
            return;
        };
        ctx.clipboard_state.set_enabled(enabled);
        let mut slot = self
            .clipboard_watcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if enabled {
            if slot.is_none() {
                let device_id_hex = encode_hex(
                    &*ctx
                        .pc_device_id
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner),
                );
                let tx = ctx.clipboard_tx.clone();
                match ctx.env.clipboard.start_watcher(
                    Arc::clone(&ctx.clipboard_state),
                    device_id_hex,
                    ctx.pc_device_name.clone(),
                    Arc::new(move |item| {
                        let _ = tx.send(item);
                    }),
                ) {
                    Ok(Some(handle)) => *slot = Some(handle),
                    Ok(None) => {}
                    Err(err) => {
                        eprintln!("clipboard watcher failed to start: {err}");
                        ctx.clipboard_state.set_enabled(false);
                    }
                }
            }
        } else {
            slot.take();
        }
    }

    pub fn set_sensitive_input_active(&self, active: bool) {
        let Some(ctx) = &self.ctx else {
            return;
        };
        ctx.clipboard_state.set_sensitive_field_active(active);
    }

    pub fn tombstone_local_sensitive_clipboard_text(&self, text: &str) {
        let Some(ctx) = &self.ctx else {
            return;
        };
        ctx.clipboard_state
            .tombstone_sensitive_bytes(text.as_bytes());
    }

    pub fn push_local_clipboard_text(&self, text: &str) {
        let Some(ctx) = &self.ctx else {
            return;
        };
        if !ctx.clipboard_state.is_enabled() {
            return;
        }
        let dev_id = encode_hex(
            &*ctx
                .pc_device_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let seq = LOCAL_CLIPBOARD_SEQ.fetch_add(1, Ordering::Relaxed);
        if let Ok(item) = ClipboardSyncItemV1::new(
            format!("local-pc-{now_ms}-{seq}"),
            dev_id,
            ctx.pc_device_name.clone(),
            now_ms,
            text.to_owned(),
        ) {
            if ctx.clipboard_state.is_remote_echo(0, Some(&item.sha384_hex))
                || ctx.clipboard_state.is_recent_duplicate(&item.sha384_hex)
            {
                return;
            }
            if ctx.clipboard_state.record_local_item(item.clone()) {
                let _ = ctx.clipboard_tx.send(item);
            }
        }
    }

    pub fn simulate_local_clipboard_for_test(&self, text: &str) {
        self.push_local_clipboard_text(text);
    }

    pub fn begin_pairing_window(&self, ttl: Duration) -> io::Result<PairingTicketView> {
        let Some(ctx) = &self.ctx else {
            return Err(io::Error::other("bridge has no dynamic pairing context"));
        };
        let mut nonce = [0_u8; PAIRING_NONCE_BYTES];
        fill_random(&mut nonce)?;
        let now = Instant::now();
        let expires_at = now
            .checked_add(ttl)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "pairing TTL overflow"))?;
        let pairing_addr = resolve_pairing_addr_for_socket(self.listen_addr, self.is_dual_stack);

        {
            let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, tx)) = ui.confirm_responder.take() {
                let _ = tx.send(false);
            }
            let uri = QrPairingTicket {
                fingerprint_sha384: ctx.pc_fp48,
                addr: pairing_addr,
                nonce,
            }
            .to_uri();
            let expires_in_secs = ttl.as_secs().max(1);
            ui.phase = PairingUiPhase::Waiting {
                uri: uri.clone(),
                listen_addr: pairing_addr.to_string(),
                fingerprint_short: self.fingerprint_short.clone(),
                expires_at,
                ttl_secs: expires_in_secs,
            };
            ctx.set_active_pairing_window(Some(PairingWindow {
                nonce,
                expires_at,
                active_quarantined: 0,
            }));
            Ok(PairingTicketView {
                uri,
                listen_addr: pairing_addr.to_string(),
                fingerprint_short: self.fingerprint_short.clone(),
                expires_in_secs,
            })
        }
    }

    #[must_use]
    pub fn poll_pairing_state(&self) -> PairingPollView {
        let Some(ctx) = &self.ctx else {
            return PairingPollView::Idle;
        };
        let now = Instant::now();
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
        match &ui.phase {
            PairingUiPhase::Idle => PairingPollView::Idle,
            PairingUiPhase::Waiting {
                uri,
                listen_addr,
                fingerprint_short,
                expires_at,
                ttl_secs,
            } => {
                if *expires_at <= now {
                    ctx.set_active_pairing_window(None);
                    let reason = format!("配对二维码已过期（{ttl_secs} 秒），请刷新重试。");
                    ui.phase = PairingUiPhase::Burned {
                        reason: reason.clone(),
                    };
                    PairingPollView::Burned { reason }
                } else {
                    PairingPollView::Waiting {
                        uri: uri.clone(),
                        listen_addr: listen_addr.clone(),
                        fingerprint_short: fingerprint_short.clone(),
                        expires_in_secs: expires_at.saturating_duration_since(now).as_secs(),
                    }
                }
            }
            PairingUiPhase::ConfirmSas {
                request_id,
                device_name,
                platform,
                fingerprint_short,
                sas_code,
                expires_at,
            } => PairingPollView::ConfirmSas {
                request_id: *request_id,
                device_name: device_name.clone(),
                platform: platform.clone(),
                fingerprint_short: fingerprint_short.clone(),
                sas_code: format_sas_grouped(sas_code),
                expires_in_secs: expires_at.saturating_duration_since(now).as_secs(),
            },
            PairingUiPhase::Completed { device_name } => PairingPollView::Completed {
                device_name: device_name.clone(),
            },
            PairingUiPhase::Burned { reason } => PairingPollView::Burned {
                reason: reason.clone(),
            },
        }
    }

    pub fn respond_pairing(&self, request_id: u64, accept: bool) -> io::Result<()> {
        let Some(ctx) = &self.ctx else {
            return Err(io::Error::other("bridge has no dynamic pairing context"));
        };
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((pending_id, tx)) = ui.confirm_responder.take() {
            if pending_id == request_id {
                let _ = tx.send(accept);
                return Ok(());
            }
            // Mismatched ID: decline cleanly so nothing hangs.
            let _ = tx.send(false);
        }
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "没有待确认的配对请求或已超时",
        ))
    }

    pub fn cancel_pairing(&self) {
        let Some(ctx) = &self.ctx else {
            return;
        };
        ctx.set_active_pairing_window(None);
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, tx)) = ui.confirm_responder.take() {
            let _ = tx.send(false);
        }
        ui.phase = PairingUiPhase::Idle;
    }

    pub fn remove_pinned_peer_fp48(&self, fp48: &[u8; SHA384_BYTES]) {
        let Some(ctx) = &self.ctx else {
            return;
        };
        {
            let mut ut = ctx
                .unified_trust
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            ut.revoke_peer(fp48);
        }
        {
            let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
            trust
                .pinned_pubkeys
                .retain(|k| &sha384_bytes(k) != fp48);
        }
        ctx.peer_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(k, _)| k != fp48);
        ctx.disconnect_peer_fp48(fp48);
    }

    pub fn remove_pinned_pubkey(&self, pubkey_bytes: &[u8]) {
        if let Ok(fp48) = <[u8; SHA384_BYTES]>::try_from(pubkey_bytes) {
            self.remove_pinned_peer_fp48(&fp48);
        } else if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(pubkey_bytes) {
            let fp48 = sha384_bytes(&pk);
            self.remove_pinned_peer_fp48(&fp48);
        }
    }

    pub fn stop(&mut self) {
        let was_running = self.stop_tx.is_some() || self.join.is_some();
        if let Ok(mut slot) = self.clipboard_watcher.lock() {
            slot.take();
        }
        self.stop_flag.store(true, Ordering::Release);
        if let Some(ctx) = &self.ctx {
            ctx.clipboard_state.set_enabled(false);
            ctx.port_mapping_enabled.store(false, Ordering::Release);
            ctx.release_active_port_mapping();
            ctx.cancel_all_relays();
            {
                let (lock, cvar) = &*ctx.wake_hub;
                let mut w = lock.lock().unwrap_or_else(PoisonError::into_inner);
                *w = true;
                cvar.notify_all();
            }
            let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, tx)) = ui.confirm_responder.take() {
                let _ = tx.send(false);
            }
        }
        if let Some(tx) = self.stop_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
        if let Some(ctx) = &self.ctx {
            let (lock, cvar) = &*ctx.hub_workers_alive;
            let deadline = Instant::now() + Duration::from_millis(200);
            let mut alive = lock.lock().unwrap_or_else(PoisonError::into_inner);
            while *alive > 0 {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (next, _) = cvar
                    .wait_timeout(alive, deadline.saturating_duration_since(now))
                    .unwrap_or_else(PoisonError::into_inner);
                alive = next;
            }
            if was_running {
                p2p_diag!(
                    ctx.diag_logger,
                    P2pDiagLevel::Info,
                    "listen_stopped",
                    "port={}",
                    self.listen_addr.port()
                );
            }
        }
    }

    fn hub_account_status(&self) -> io::Result<HubAccountStatusView> {
        let Some(ctx) = &self.ctx else {
            return Err(io::Error::other("bridge has no dynamic hub context"));
        };
        let maybe_blob = {
            let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            ctx.env.credentials.load(&ctx.creds_path)?
        };
        let rt = ctx
            .hub_runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let connected_fps: HashSet<[u8; SHA384_BYTES]> = {
            let conns = ctx
                .active_conns
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            conns
                .iter()
                .filter(|(_, _, _, conn)| conn.close_reason().is_none())
                .map(|(_, fp, _, _)| *fp)
                .collect()
        };
        let pending_lua = ctx
            .pending_lua
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let dir_sync = ctx
            .dir_sync
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let dir_sync_cooldown_remaining_secs = dir_sync.cooldown_remaining_secs();
        let Some(blob) = maybe_blob else {
            return Ok(HubAccountStatusView {
                linked: false,
                device_id_hex: String::new(),
                self_device_name: ctx.pc_device_name.clone(),
                hub_base_url: DEFAULT_HUB_BASE_URL.to_owned(),
                stun_ipv4: rt.stun_ipv4,
                nat_type: rt.nat_type,
                relay_node_id: rt.relay_node_id,
                online_peers: connected_fps.len(),
                peers: rt.peers,
                pending_lua,
                dir_seq: 0,
                last_dir_sync_unix: 0,
                trusted_cloud_peers: 0,
                dir_sync_in_flight: dir_sync.in_flight || dir_sync.trigger_pending,
                dir_sync_seq: dir_sync.sync_seq,
                dir_sync_last_ok: dir_sync.last_result_ok,
                dir_sync_last_error: dir_sync.last_error,
                dir_sync_cooldown_remaining_secs,
            });
        };
        let linked = blob.device_token.is_some();
        let peers = hub_peer_summaries_from_creds_with_online(&blob, &connected_fps, &rt.peers);
        let online_peers = peers.iter().filter(|p| p.online).count();
        let trusted_cloud_peers = blob.trusted_cloud_peer_count();
        Ok(HubAccountStatusView {
            linked,
            device_id_hex: format_uuid(&blob.device_id),
            self_device_name: ctx.pc_device_name.clone(),
            hub_base_url: blob.hub_base_url.clone(),
            stun_ipv4: rt.stun_ipv4,
            nat_type: rt.nat_type,
            relay_node_id: rt.relay_node_id,
            online_peers,
            peers,
            pending_lua,
            dir_seq: if linked { blob.dir_seq } else { 0 },
            last_dir_sync_unix: if linked {
                blob.passport_refreshed_at_unix
            } else {
                0
            },
            trusted_cloud_peers,
            dir_sync_in_flight: dir_sync.in_flight || dir_sync.trigger_pending,
            dir_sync_seq: dir_sync.sync_seq,
            dir_sync_last_ok: dir_sync.last_result_ok,
            dir_sync_last_error: dir_sync.last_error,
            dir_sync_cooldown_remaining_secs,
        })
    }

    fn request_hub_directory_refresh(&self) -> io::Result<HubDirectoryRefreshResult> {
        let Some(ctx) = &self.ctx else {
            return Ok(HubDirectoryRefreshResult::NotRunning);
        };
        let linked = {
            let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            ctx.env
                .credentials
                .load(&ctx.creds_path)?
                .is_some_and(|b| b.device_token.is_some())
        };
        if !linked {
            return Ok(HubDirectoryRefreshResult::NotLinked);
        }
        let prev_sync_seq = {
            let mut st = ctx.dir_sync.lock().unwrap_or_else(PoisonError::into_inner);
            if st.in_flight || st.trigger_pending {
                return Ok(HubDirectoryRefreshResult::InProgress {
                    prev_sync_seq: st.sync_seq,
                });
            }
            let cooldown = st.cooldown_remaining_secs();
            if cooldown > 0 {
                return Ok(HubDirectoryRefreshResult::Cooldown {
                    retry_after_secs: cooldown,
                });
            }
            st.trigger_pending = true;
            ctx.passport_refresh_requested.store(true, Ordering::Release);
            st.sync_seq
        };
        ctx.request_passport_refresh(false);
        Ok(HubDirectoryRefreshResult::Triggered { prev_sync_seq })
    }

    fn respond_pending_lua(&self, accept: bool, expected_sha384_hex: &str) -> io::Result<bool> {
        let Some(ctx) = &self.ctx else {
            return Err(io::Error::other("bridge has no dynamic context"));
        };
        // Consume the pending proposal atomically under lock before running validation/apply/write
        // to eliminate TOCTOU double-application races.
        let proposal = {
            let mut slot = ctx
                .pending_lua
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let matches = slot.as_ref().is_some_and(|p| {
                p.sha384_hex
                    .eq_ignore_ascii_case(expected_sha384_hex.trim())
            });
            if !matches {
                return Ok(false);
            }
            slot.take()
        };
        let Some(proposal) = proposal else {
            return Ok(false);
        };
        if !accept {
            return Ok(false);
        }
        if proposal.script.len() > MAX_LUA_PROPOSAL_BYTES {
            return Err(io::Error::other("Lua script exceeds max allowed size"));
        }
        validate_lua_proposal(&proposal.script).map_err(|e| io::Error::other(e.to_string()))?;
        // Apply in memory FIRST so `rules.lua` on disk is never updated if runtime installation fails.
        if let Some(ref apply) = ctx.lua_apply {
            apply(&proposal.script).map_err(io::Error::other)?;
        } else {
            install_host_lua_extension(&proposal.script).map_err(io::Error::other)?;
        }
        let rules_path = ctx.dir.join("rules.lua");
        write_text_atomic(&rules_path, proposal.script.as_bytes())?;
        Ok(true)
    }

    fn clear_hub_runtime(&self) {
        if let Some(ctx) = &self.ctx {
            *ctx.hub_runtime
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = HubRuntimeSnapshot::default();
            *ctx.dir_sync
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = HubDirSyncState::default();
            ctx.lan_responder_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .lan_discovery_key = None;
            let _ = ctx.signal_auth_tx.send(None);
        }
    }

    fn wake_hub_sync(&self) {
        if let Some(ctx) = &self.ctx {
            let to_disconnect = {
                let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
                if let Ok(Some(blob)) = ctx.env.credentials.load(&ctx.creds_path) {
                    *ctx.pc_device_id
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = blob.device_id;
                    sync_lan_responder_from_blob(ctx, &blob);
                    let peers = hub_peer_summaries_from_creds(&blob);
                    ctx.hub_runtime
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .peers = peers;
                    let auth = build_signal_auth_from_blob(&blob, &ctx.client_keys);
                    let _ = ctx.signal_auth_tx.send(auth);
                    sync_trust_state_from_creds(ctx, &blob, &[], &[])
                } else {
                    Vec::new()
                }
            };
            for fp in &to_disconnect {
                ctx.disconnect_peer_fp48(fp);
            }
            let (lock, cvar) = &*ctx.wake_hub;
            let mut w = lock.lock().unwrap_or_else(PoisonError::into_inner);
            *w = true;
            cvar.notify_all();
        }
    }
}

impl Drop for P2pHostBridge {
    fn drop(&mut self) {
        self.stop();
    }
}

enum ServerBackendPolicy {
    MultiProfile(Arc<Mutex<UnifiedTrustState>>),
    Legacy(TrustPolicy),
}

fn bind_multi_profile_server_with_fallback(
    bind_addr: SocketAddr,
    identity: &MlDsa87Identity,
    unified_trust: Arc<Mutex<UnifiedTrustState>>,
) -> io::Result<P2pMultiProfileServer> {
    match P2pMultiProfileServer::bind(bind_addr, identity, Arc::clone(&unified_trust)) {
        Ok(s) => Ok(s),
        Err(first_err) => {
            let mut fallbacks: Vec<SocketAddr> = Vec::new();
            if bind_addr.is_ipv6() && bind_addr.ip().is_unspecified() {
                fallbacks.push(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    bind_addr.port(),
                ));
                if bind_addr.port() == DEFAULT_P2P_PORT {
                    fallbacks.push(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0));
                    fallbacks.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0));
                }
            } else if bind_addr.port() == DEFAULT_P2P_PORT && bind_addr.ip().is_unspecified() {
                fallbacks.push(SocketAddr::new(bind_addr.ip(), 0));
            }
            for fb in fallbacks {
                if let Ok(s) = P2pMultiProfileServer::bind(fb, identity, Arc::clone(&unified_trust))
                {
                    return Ok(s);
                }
            }
            Err(io::Error::other(first_err.to_string()))
        }
    }
}

fn bind_p2p_server_with_fallback(
    bind_addr: SocketAddr,
    identity: &MlDsa87Identity,
    trust_policy: TrustPolicy,
) -> io::Result<P2pServer> {
    match P2pServer::bind(bind_addr, identity, trust_policy.clone()) {
        Ok(s) => Ok(s),
        Err(first_err) => {
            let mut fallbacks: Vec<SocketAddr> = Vec::new();
            if bind_addr.is_ipv6() && bind_addr.ip().is_unspecified() {
                fallbacks.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), bind_addr.port()));
                if bind_addr.port() == DEFAULT_P2P_PORT {
                    fallbacks.push(SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0));
                    fallbacks.push(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0));
                }
            } else if bind_addr.port() == DEFAULT_P2P_PORT && bind_addr.ip().is_unspecified() {
                fallbacks.push(SocketAddr::new(bind_addr.ip(), 0));
            }
            for fb in fallbacks {
                if let Ok(s) = P2pServer::bind(fb, identity, trust_policy.clone()) {
                    return Ok(s);
                }
            }
            Err(io::Error::other(first_err.to_string()))
        }
    }
}

fn write_text_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seq = LUA_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("lua-{}-{seq}.tmp", std::process::id()));
    let write_res = (|| -> io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

struct MdnsAdvertiser {
    daemon: mdns_sd::ServiceDaemon,
    listen_addr: SocketAddr,
    is_dual_stack: bool,
    mdns_secret: Arc<Mutex<Zeroizing<[u8; MDNS_SECRET_BYTES]>>>,
    state: Mutex<(u64, Option<String>)>,
}

impl MdnsAdvertiser {
    fn start(
        listen_addr: SocketAddr,
        is_dual_stack: bool,
        mdns_secret: Arc<Mutex<Zeroizing<[u8; MDNS_SECRET_BYTES]>>>,
    ) -> Option<Self> {
        let daemon = mdns_sd::ServiceDaemon::new().ok()?;
        let adv = Self {
            daemon,
            listen_addr,
            is_dual_stack,
            mdns_secret,
            state: Mutex::new((u64::MAX, None)),
        };
        adv.refresh_if_slot_changed();
        Some(adv)
    }

    fn force_refresh(&self) {
        self.refresh_inner(true);
    }

    fn refresh_if_slot_changed(&self) {
        self.refresh_inner(false);
    }

    fn refresh_inner(&self, force: bool) {
        let unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let slot = unix_secs / MDNS_ROTATION_SECS;
        let prev_fullname = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if !force && st.0 == slot {
                return;
            }
            st.0 = slot;
            st.1.take()
        };
        if let Some(old) = prev_fullname {
            let _ = self.daemon.unregister(&old);
        }
        let mut rand_bytes = [0_u8; 4];
        if fill_random(&mut rand_bytes).is_err() {
            return;
        }
        // Rotate BOTH instance name and host name on every 15-minute slot or unpair rotation.
        let instance_name = format!("cnime-{}", encode_hex(&rand_bytes));
        let host_name = format!("{instance_name}.local.");
        let secret_copy = Zeroizing::new(
            **self
                .mdns_secret
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        let tag16 = compute_mdns_tag16_from_secret(&secret_copy, unix_secs);
        let props = [
            ("v", MDNS_TXT_VERSION_VALUE),
            ("pv", MDNS_TXT_PV_VALUE),
            ("tag16", tag16.as_str()),
        ];
        let local_ips = collect_local_ips_for_socket(self.listen_addr, self.is_dual_stack);
        let ip_list: String = local_ips
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let info_res = mdns_sd::ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &instance_name,
            &host_name,
            ip_list.as_str(),
            self.listen_addr.port(),
            &props[..],
        );
        if let Ok(info) = info_res {
            let info = if ip_list.is_empty() {
                info.enable_addr_auto()
            } else {
                info
            };
            if self.daemon.register(info).is_ok() {
                let fullname = format!("{instance_name}.{MDNS_SERVICE_TYPE}");
                let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                st.1 = Some(fullname);
            }
        }
    }
}

impl Drop for MdnsAdvertiser {
    fn drop(&mut self) {
        if let Ok(mut st) = self.state.lock()
            && let Some(fullname) = st.1.take()
        {
            let _ = self.daemon.unregister(&fullname);
        }
        let _ = self.daemon.shutdown();
    }
}

/// The phone-collaboration listener behind the user's switch, `preferences.collaboration.listen`
/// (docs/mobile-p2p M3). Off by default: the host then opens no network port and creates no
/// device credentials. Turning the switch on starts [`P2pHostBridge`] (creating
/// `p2p-credentials.dpapi` the first time); turning it off stops it.
pub struct P2pSwitch {
    directory: PathBuf,
    bind_addr: SocketAddr,
    env: P2pPlatformEnv,
    creds_lock: Arc<Mutex<()>>,
    client_keys: Arc<ClientKeySet>,
    fallback_relay_map_url: Arc<String>,
    crdt_sync: Option<CrdtSyncHandler>,
    lua_apply: Option<LuaApplyHandler>,
    on_node_id: Option<NodeIdChangeHandler>,
    diag_logger: Option<Arc<dyn P2pDiagLogger>>,
    hub_link_state: Arc<Mutex<HubLinkUiState>>,
    hub_link_gen: Arc<AtomicU64>,
    hub_poll_active_id: Arc<AtomicU64>,
    clipboard_sync: Arc<AtomicBool>,
    port_mapping: Arc<AtomicBool>,
    sensitive_input_active: Arc<AtomicBool>,
    state: Arc<Mutex<SwitchState>>,
}

enum SwitchState {
    Off,
    On(Box<P2pHostBridge>),
    /// Switched on, but the listener could not start; the next `apply(true)` tries again.
    Failed(String),
}

impl P2pSwitch {
    #[must_use]
    pub fn new(directory: PathBuf, bind_addr: SocketAddr, env: P2pPlatformEnv) -> Self {
        Self::new_with_all_hooks(directory, bind_addr, env, None, None, None)
    }

    #[must_use]
    pub fn new_with_all_hooks(
        directory: PathBuf,
        bind_addr: SocketAddr,
        env: P2pPlatformEnv,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
        on_node_id: Option<NodeIdChangeHandler>,
    ) -> Self {
        Self {
            directory,
            bind_addr,
            env,
            creds_lock: Arc::new(Mutex::new(())),
            client_keys: Arc::new(ClientKeySet::embedded()),
            fallback_relay_map_url: Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
            crdt_sync,
            lua_apply,
            on_node_id,
            diag_logger: None,
            hub_link_state: Arc::new(Mutex::new(HubLinkUiState::Idle)),
            hub_link_gen: Arc::new(AtomicU64::new(0)),
            hub_poll_active_id: Arc::new(AtomicU64::new(0)),
            clipboard_sync: Arc::new(AtomicBool::new(false)),
            port_mapping: Arc::new(AtomicBool::new(false)),
            sensitive_input_active: Arc::new(AtomicBool::new(false)),
            state: Arc::new(Mutex::new(SwitchState::Off)),
        }
    }

    /// Attaches a redacted P2P diagnostic sink (`cat=p2p`) without altering `P2pPlatformEnv`.
    #[must_use]
    pub fn with_diag_logger(mut self, logger: Arc<dyn P2pDiagLogger>) -> Self {
        self.diag_logger = Some(logger);
        self
    }

    /// Starts or stops the listener to match `enabled`; preserves current `clipboard_sync` and
    /// `port_mapping` flags.
    pub fn apply(&self, enabled: bool) {
        self.apply_collaboration_config(
            enabled,
            self.clipboard_sync.load(Ordering::Acquire),
            self.port_mapping.load(Ordering::Acquire),
        );
    }

    /// Applies `preferences.collaboration.{listen, clipboard_sync, port_mapping}` hot-reloading
    /// clipboard sync and router port mapping without restarting QUIC when already listening.
    pub fn apply_collaboration_config(
        &self,
        listen: bool,
        clipboard_sync: bool,
        port_mapping: bool,
    ) {
        self.clipboard_sync.store(clipboard_sync, Ordering::Release);
        self.port_mapping.store(port_mapping, Ordering::Release);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let listening = matches!(*state, SwitchState::On(_));
        let off = matches!(*state, SwitchState::Off);
        if listen && !listening {
            *state = match P2pHostBridge::start_from_dir_with_env_and_diag(
                &self.directory,
                self.bind_addr,
                self.env.clone(),
                Arc::clone(&self.creds_lock),
                self.crdt_sync.clone(),
                self.lua_apply.clone(),
                self.on_node_id.clone(),
                Some(Arc::clone(&self.hub_link_state)),
                Arc::clone(&self.client_keys),
                Arc::clone(&self.fallback_relay_map_url),
                self.diag_logger.clone(),
            ) {
                Ok(bridge) => {
                    bridge.set_sensitive_input_active(
                        self.sensitive_input_active.load(Ordering::Acquire),
                    );
                    bridge.set_clipboard_sync_enabled(clipboard_sync);
                    bridge.set_port_mapping_enabled(port_mapping);
                    SwitchState::On(Box::new(bridge))
                }
                Err(error) => {
                    eprintln!("phone collaboration listener did not start: {error}");
                    SwitchState::Failed(error.to_string())
                }
            };
        } else if listen {
            if let SwitchState::On(bridge) = &*state {
                bridge.set_clipboard_sync_enabled(clipboard_sync);
                bridge.set_port_mapping_enabled(port_mapping);
            }
        } else if !off {
            // Dropping the bridge stops its clipboard watcher, releases any mapped port, and frees UDP.
            *state = SwitchState::Off;
        }
    }

    /// The address the listener is bound to, while it runs.
    #[must_use]
    pub fn clone_control_handle(&self) -> Self {
        Self {
            directory: self.directory.clone(),
            bind_addr: self.bind_addr,
            env: self.env.clone(),
            creds_lock: Arc::clone(&self.creds_lock),
            client_keys: Arc::clone(&self.client_keys),
            fallback_relay_map_url: Arc::clone(&self.fallback_relay_map_url),
            crdt_sync: self.crdt_sync.clone(),
            lua_apply: self.lua_apply.clone(),
            on_node_id: self.on_node_id.clone(),
            diag_logger: self.diag_logger.clone(),
            hub_link_state: Arc::clone(&self.hub_link_state),
            hub_link_gen: Arc::clone(&self.hub_link_gen),
            hub_poll_active_id: Arc::clone(&self.hub_poll_active_id),
            clipboard_sync: Arc::clone(&self.clipboard_sync),
            port_mapping: Arc::clone(&self.port_mapping),
            sensitive_input_active: Arc::clone(&self.sensitive_input_active),
            state: Arc::clone(&self.state),
        }
    }

    pub fn set_sensitive_input_active(&self, active: bool) {
        self.sensitive_input_active.store(active, Ordering::Release);
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let SwitchState::On(bridge) = &*state {
            bridge.set_sensitive_input_active(active);
        }
    }

    pub fn tombstone_local_sensitive_clipboard_text(&self, text: &str) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let SwitchState::On(bridge) = &*state {
            bridge.tombstone_local_sensitive_clipboard_text(text);
        }
    }

    pub fn push_local_clipboard_text(&self, text: &str) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let SwitchState::On(bridge) = &*state {
            bridge.push_local_clipboard_text(text);
        }
    }

    pub fn listen_addr(&self) -> Option<SocketAddr> {
        match &*self.state.lock().unwrap_or_else(PoisonError::into_inner) {
            SwitchState::On(bridge) => Some(bridge.listen_addr()),
            _ => None,
        }
    }

    pub fn clipboard_sync_enabled(&self) -> bool {
        self.clipboard_sync.load(Ordering::Acquire)
    }

    /// One line for the settings window and the diagnostics summary.
    #[must_use]
    pub fn status_line(&self) -> String {
        match &*self.state.lock().unwrap_or_else(PoisonError::into_inner) {
            SwitchState::Off => "手机协同：已关闭，本机不开任何网络端口。".to_owned(),
            SwitchState::On(bridge) => bridge.status_line(),
            SwitchState::Failed(error) => format!("手机协同：已开启但没有启动成功（{error}）。"),
        }
    }

    pub fn stop(&self) {
        self.apply(false);
    }

    /// Reloads credentials & trusted peer keys while the switch is active; no-op when off.
    pub fn reload_if_running(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(*state, SwitchState::On(_)) {
            return;
        }
        // Drop the current bridge first so the UDP port is released synchronously before rebinding.
        *state = SwitchState::Off;
        *state = match P2pHostBridge::start_from_dir_with_env_and_diag(
            &self.directory,
            self.bind_addr,
            self.env.clone(),
            Arc::clone(&self.creds_lock),
            self.crdt_sync.clone(),
            self.lua_apply.clone(),
            self.on_node_id.clone(),
            Some(Arc::clone(&self.hub_link_state)),
            Arc::clone(&self.client_keys),
            Arc::clone(&self.fallback_relay_map_url),
            self.diag_logger.clone(),
        ) {
            Ok(bridge) => {
                bridge.set_sensitive_input_active(
                    self.sensitive_input_active.load(Ordering::Acquire),
                );
                bridge.set_clipboard_sync_enabled(self.clipboard_sync.load(Ordering::Acquire));
                bridge.set_port_mapping_enabled(self.port_mapping.load(Ordering::Acquire));
                SwitchState::On(Box::new(bridge))
            }
            Err(error) => {
                eprintln!("phone collaboration listener failed to reload: {error}");
                SwitchState::Failed(error.to_string())
            }
        };
    }

    pub fn begin_pairing_window(&self, ttl: Duration) -> io::Result<PairingTicketView> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            SwitchState::On(bridge) => bridge.begin_pairing_window(ttl),
            SwitchState::Off => Err(io::Error::other("请先开启「手机协同」再发起配对")),
            SwitchState::Failed(err) => Err(io::Error::other(format!("手机协同未启动成功：{err}"))),
        }
    }

    #[must_use]
    pub fn poll_pairing_state(&self) -> PairingPollView {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            SwitchState::On(bridge) => bridge.poll_pairing_state(),
            _ => PairingPollView::Idle,
        }
    }

    pub fn respond_pairing(&self, request_id: u64, accept: bool) -> io::Result<()> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            SwitchState::On(bridge) => bridge.respond_pairing(request_id, accept),
            _ => Err(io::Error::other("手机协同未运行")),
        }
    }

    pub fn cancel_pairing(&self) {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let SwitchState::On(bridge) = &*state {
            bridge.cancel_pairing();
        }
    }

    pub fn list_paired_phones(&self) -> io::Result<Vec<PairedPhoneItem>> {
        let path = self.directory.join(self.env.credentials.credentials_filename());
        let maybe_blob = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            self.env.credentials.load(&path)?
        };
        let Some(blob) = maybe_blob else {
            return Ok(Vec::new());
        };
        Ok(blob
            .trusted_peers
            .iter()
            .map(|p| PairedPhoneItem {
                device_id_hex: encode_hex(&p.device_id),
                device_name: p.device_name.clone(),
                platform: platform_label(p.platform).to_owned(),
                fingerprint_short: encode_hex(&p.pubkey_sha384).chars().take(16).collect(),
            })
            .collect())
    }

    pub fn unpair_phone(&self, device_id_hex: &str) -> io::Result<bool> {
        let path = self.directory.join(self.env.credentials.credentials_filename());
        // Lock order: `self.state` -> `creds_lock` -> `trust_state` -> `peer_names` / `active_conns`
        // so Hub sync workers never race against `unpair_phone` updating `trust.pinned_pubkeys`.
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (to_disconnect, removed_device_ids) = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(mut blob) = self.env.credentials.load(&path)? else {
                return Ok(false);
            };
            let normalized_target: String = device_id_hex
                .trim()
                .chars()
                .filter(|c| *c != '-')
                .collect();
            let mut removed_fps = Vec::new();
            let mut removed_entries = Vec::new();
            let mut removed_device_ids = Vec::new();
            let before = blob.trusted_peers.len();
            blob.trusted_peers.retain(|peer| {
                let matches = encode_hex(&peer.device_id).eq_ignore_ascii_case(&normalized_target);
                if matches {
                    let sha = if peer.pubkey_sha384.len() == SHA384_BYTES {
                        peer.pubkey_sha384.clone()
                    } else if peer.mldsa87_pubkey.len() == MLDSA87_PUBKEY_BYTES {
                        sha384_bytes(&peer.mldsa87_pubkey).to_vec()
                    } else {
                        peer.pubkey_sha384.clone()
                    };
                    if let Ok(fp48) = <[u8; SHA384_BYTES]>::try_from(sha.as_slice()) {
                        removed_fps.push(fp48);
                    }
                    removed_device_ids.push(peer.device_id);
                    removed_entries.push((peer.device_id, sha, peer.ed25519_pubkey));
                }
                !matches
            });
            if blob.trusted_peers.len() == before {
                return Ok(false);
            }
            for (id, sha, ed_pk) in removed_entries {
                blob.record_revoked_peer(id, &sha);
                if let (Some(ed), Ok(fp48)) = (ed_pk, <[u8; SHA384_BYTES]>::try_from(sha.as_slice()))
                {
                    blob.record_revoked_ed25519_tombstone(ed, &fp48);
                }
            }
            let new_secret = Zeroizing::new(
                generate_mdns_secret().map_err(|e| io::Error::other(e.to_string()))?,
            );
            blob.mdns_secret = Some(*new_secret);
            self.env.credentials.save(&path, &blob)?;

            let disc = if let SwitchState::On(bridge) = &*state
                && let Some(ref ctx) = bridge.ctx
            {
                {
                    let mut sec_slot = ctx
                        .mdns_secret
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    *sec_slot = Zeroizing::new(*new_secret);
                }
                ctx.mdns_refresh_notify.notify_one();
                {
                    let mut rt = ctx
                        .hub_runtime
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let empty = HashSet::new();
                    rt.peers =
                        hub_peer_summaries_from_creds_with_online(&blob, &empty, &rt.peers);
                }
                sync_trust_state_from_creds(ctx, &blob, &removed_fps, &[])
            } else {
                Vec::new()
            };
            (disc, removed_device_ids)
        };
        if let SwitchState::On(bridge) = &*state
            && let Some(ref ctx) = bridge.ctx
        {
            for id in &removed_device_ids {
                ctx.cancel_relays_for_device(id);
            }
            for fp in &to_disconnect {
                ctx.disconnect_peer_fp48(fp);
            }
        }
        Ok(true)
    }

    pub fn hub_account_status(&self) -> io::Result<HubAccountStatusView> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let SwitchState::On(bridge) = &*state {
            return bridge.hub_account_status();
        }
        drop(state);
        let path = self.directory.join(self.env.credentials.credentials_filename());
        let maybe_blob = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            self.env.credentials.load(&path)?
        };
        let pc_name = self.env.probe.host_device_name();
        let Some(blob) = maybe_blob else {
            return Ok(HubAccountStatusView {
                linked: false,
                device_id_hex: String::new(),
                self_device_name: pc_name,
                hub_base_url: DEFAULT_HUB_BASE_URL.to_owned(),
                stun_ipv4: None,
                nat_type: None,
                relay_node_id: None,
                online_peers: 0,
                peers: Vec::new(),
                pending_lua: None,
                dir_seq: 0,
                last_dir_sync_unix: 0,
                trusted_cloud_peers: 0,
                dir_sync_in_flight: false,
                dir_sync_seq: 0,
                dir_sync_last_ok: None,
                dir_sync_last_error: None,
                dir_sync_cooldown_remaining_secs: 0,
            });
        };
        let linked = blob.device_token.is_some();
        let peers = hub_peer_summaries_from_creds(&blob);
        let trusted_cloud_peers = blob.trusted_cloud_peer_count();
        Ok(HubAccountStatusView {
            linked,
            device_id_hex: format_uuid(&blob.device_id),
            self_device_name: pc_name,
            hub_base_url: blob.hub_base_url.clone(),
            stun_ipv4: None,
            nat_type: None,
            relay_node_id: None,
            online_peers: 0,
            peers,
            pending_lua: None,
            dir_seq: if linked { blob.dir_seq } else { 0 },
            last_dir_sync_unix: if linked {
                blob.passport_refreshed_at_unix
            } else {
                0
            },
            trusted_cloud_peers,
            dir_sync_in_flight: false,
            dir_sync_seq: 0,
            dir_sync_last_ok: None,
            dir_sync_last_error: None,
            dir_sync_cooldown_remaining_secs: 0,
        })
    }

    /// Manually triggers a Passport + PeerDirectory sync against `imehub`, guarded by the shared
    /// 15-second emergency refresh cooldown (`PASSPORT_EMERGENCY_MIN_GAP`).
    pub fn request_hub_directory_refresh(&self) -> io::Result<HubDirectoryRefreshResult> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            SwitchState::On(bridge) => bridge.request_hub_directory_refresh(),
            _ => Ok(HubDirectoryRefreshResult::NotRunning),
        }
    }

    /// Starts Hub account linking asynchronously on a background thread so the Win32 UI thread
    /// never blocks on HTTPS handshakes.
    pub fn start_hub_account_link(&self) -> io::Result<HubLinkPollView> {
        // Reentrancy guard + monotonic generation counter prevent concurrent calls or stale
        // background threads from overwriting a newer link session.
        let link_gen = {
            let mut guard = self
                .hub_link_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if matches!(*guard, HubLinkUiState::Starting { .. }) {
                return Ok(HubLinkPollView::Starting);
            }
            let g = self.hub_link_gen.fetch_add(1, Ordering::AcqRel) + 1;
            *guard = HubLinkUiState::Starting { link_gen: g };
            g
        };

        let path = self.directory.join(self.env.credentials.credentials_filename());
        let load_res = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            self.env.credentials.load_or_init(&path)
        };
        let blob = match load_res {
            Ok(b) => b,
            Err(err) => {
                let mut guard = self
                    .hub_link_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if matches!(*guard, HubLinkUiState::Starting { link_gen: cur } if cur == link_gen) {
                    *guard = HubLinkUiState::Error(err.to_string());
                }
                return Err(err);
            }
        };
        let seed = Zeroizing::new(blob.mldsa87_seed);
        let base_url = blob.hub_base_url.clone();
        let pc_name = self.env.probe.host_device_name();
        let platform_kind = self.env.probe.platform_kind();
        let link_state = Arc::clone(&self.hub_link_state);
        let link_state_err = Arc::clone(&self.hub_link_state);
        if let Err(err) = thread::Builder::new()
            .name("cnime-hub-link-start".to_owned())
            .spawn(move || {
                let res = (|| -> io::Result<HubLinkSession> {
                    let identity = MlDsa87Identity::from_seed(*seed)
                        .map_err(|e| io::Error::other(e.to_string()))?;
                    let client = HubClient::new(&base_url).map_err(io::Error::other)?;
                    client
                        .start_link(&identity, &pc_name, platform_kind, true)
                        .map_err(io::Error::other)
                })();
                let mut guard = link_state.lock().unwrap_or_else(PoisonError::into_inner);
                if !matches!(*guard, HubLinkUiState::Starting { link_gen: cur } if cur == link_gen) {
                    return;
                }
                match res {
                    Ok(session) => {
                        *guard = HubLinkUiState::Waiting {
                            link_gen,
                            session,
                            hub_base_url: base_url,
                        };
                    }
                    Err(err) => {
                        *guard = HubLinkUiState::Error(err.to_string());
                    }
                }
            })
        {
            let mut guard = link_state_err
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if matches!(*guard, HubLinkUiState::Starting { link_gen: cur } if cur == link_gen) {
                *guard = HubLinkUiState::Error(err.to_string());
            }
            return Err(err);
        }
        Ok(HubLinkPollView::Starting)
    }

    /// Returns the latest non-blocking Hub link state and kicks off at most one background poll
    /// request at a time so the Win32 UI thread never stalls.
    pub fn poll_hub_account_link(&self) -> io::Result<HubLinkPollView> {
        let (view, maybe_waiting) = {
            let guard = self
                .hub_link_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match &*guard {
                HubLinkUiState::Idle => (HubLinkPollView::Idle, None),
                HubLinkUiState::Starting { .. } => (HubLinkPollView::Starting, None),
                HubLinkUiState::Linked => (HubLinkPollView::Linked, None),
                HubLinkUiState::Expired => (HubLinkPollView::Expired, None),
                HubLinkUiState::Error(msg) => (
                    HubLinkPollView::Error {
                        message: msg.clone(),
                    },
                    None,
                ),
                HubLinkUiState::Waiting {
                    link_gen,
                    session,
                    hub_base_url,
                } => (
                    HubLinkPollView::Waiting {
                        user_code: session.user_code.clone(),
                        verify_url: session.verify_url.clone(),
                        hub_base_url: hub_base_url.clone(),
                    },
                    Some((*link_gen, session.clone(), hub_base_url.clone())),
                ),
            }
        };

        if let Some((link_gen, session, base_url)) = maybe_waiting {
            let poll_id = NEXT_HUB_POLL_ID.fetch_add(1, Ordering::AcqRel);
            if self
                .hub_poll_active_id
                .compare_exchange(0, poll_id, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                let active_id = Arc::clone(&self.hub_poll_active_id);
                let link_state = Arc::clone(&self.hub_link_state);
                let creds_lock = Arc::clone(&self.creds_lock);
                let env_credentials = Arc::clone(&self.env.credentials);
                let client_keys = Arc::clone(&self.client_keys);
                let creds_path = self.directory.join(self.env.credentials.credentials_filename());
                let switch_state = Arc::clone(&self.state);
                let on_node_id = self.on_node_id.clone();
                let _ = thread::Builder::new()
                    .name("cnime-hub-link-poll".to_owned())
                    .spawn(move || {
                        struct PollIdReset {
                            slot: Arc<AtomicU64>,
                            mine: u64,
                        }
                        impl Drop for PollIdReset {
                            fn drop(&mut self) {
                                let _ = self.slot.compare_exchange(
                                    self.mine,
                                    0,
                                    Ordering::AcqRel,
                                    Ordering::Acquire,
                                );
                            }
                        }
                        let _reset = PollIdReset {
                            slot: active_id,
                            mine: poll_id,
                        };
                        let allow_dev = is_dev_loopback_hub_url(&base_url);
                        let client = match HubClient::new(&base_url) {
                            Ok(c) => c,
                            Err(e) => {
                                let mut g = link_state.lock().unwrap_or_else(PoisonError::into_inner);
                                if matches!(&*g, HubLinkUiState::Waiting { link_gen: cg, session: cs, .. } if *cg == link_gen && cs.link_id == session.link_id) {
                                    *g = HubLinkUiState::Error(e.to_string());
                                }
                                return;
                            }
                        };
                        match client.poll_link(&session, &client_keys, allow_dev) {
                            Ok(HubLinkPollResult::Pending) => {}
                            Ok(HubLinkPollResult::Expired) => {
                                let mut g = link_state.lock().unwrap_or_else(PoisonError::into_inner);
                                if matches!(&*g, HubLinkUiState::Waiting { link_gen: cg, session: cs, .. } if *cg == link_gen && cs.link_id == session.link_id) {
                                    *g = HubLinkUiState::Expired;
                                }
                            }
                            Ok(HubLinkPollResult::Linked {
                                user_id,
                                self_device_id,
                                device_token,
                                passport,
                                passport_expires_at_unix,
                                peer_directory,
                                relay_map,
                                relay_map_envelope,
                            }) => {
                                let token_zero = Zeroizing::new(device_token);
                                let passport_zero = Zeroizing::new(passport);
                                // Lock order: `switch_state` -> `creds_lock` -> `trust_state` / `hub_link_state`.
                                let st = switch_state
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                let save_res = (|| -> io::Result<LinkedPeerSaveOutput> {
                                    let _g = creds_lock
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner);
                                    {
                                        let g = link_state
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner);
                                        let still_same_waiting = matches!(
                                            &*g,
                                            HubLinkUiState::Waiting { link_gen: cg, session: cs, .. }
                                                if *cg == link_gen && cs.link_id == session.link_id
                                        );
                                        if !still_same_waiting {
                                            // Session cancelled/replaced while polling: discard and zeroize secrets.
                                            return Ok(None);
                                        }
                                    }
                                    let Some(mut blob) = env_credentials.load(&creds_path)? else {
                                        return Err(io::Error::new(
                                            io::ErrorKind::NotFound,
                                            "device credentials missing",
                                        ));
                                    };
                                    if peer_directory.uid != user_id {
                                        return Err(io::Error::other(
                                            "link/poll user_id disagrees with signed PeerDirectory uid",
                                        ));
                                    }
                                    if self_device_id != [0_u8; 16] {
                                        blob.device_id = self_device_id;
                                    }
                                    let final_id = blob.device_id;
                                    blob.device_token = Some(*token_zero);
                                    let outcome = apply_verified_peer_directory(
                                        &mut blob,
                                        &peer_directory,
                                        true,
                                    )
                                    .map_err(|e| io::Error::other(e.to_string()))?;
                                    let evicted_pubkeys = match outcome {
                                        ApplyPeerDirOutcome::Applied { evicted_pubkeys, .. } => {
                                            evicted_pubkeys
                                        }
                                        ApplyPeerDirOutcome::SelfRevoked { .. } => {
                                            return Err(io::Error::other(
                                                "initial PeerDirectory excluded local device",
                                            ));
                                        }
                                    };
                                    let _ = apply_verified_relay_map(
                                        &mut blob,
                                        &relay_map,
                                        *relay_map_envelope,
                                    );
                                    let mut initial_v3_map: Option<VerifiedSdrRelayMapV3> = None;
                                    if let Ok(v3_client) =
                                        HubClient::new_with_timeout(&base_url, Duration::from_secs(2))
                                        && let Ok((v3_map, v3_raw)) = v3_client
                                            .fetch_sdr_relay_map_v3(
                                                passport_zero.as_str(),
                                                &client_keys,
                                                allow_dev,
                                            )
                                    {
                                        let hub_url_cur = blob.hub_base_url.clone();
                                        if apply_verified_sdr_relay_map_v3(
                                            &mut blob,
                                            &hub_url_cur,
                                            v3_raw,
                                            &v3_map,
                                        )
                                        .is_ok()
                                        {
                                            initial_v3_map = Some(v3_map);
                                        }
                                    }
                                    blob.passport = Some((*passport_zero).clone());
                                    blob.passport_expires_at_unix = passport_expires_at_unix;
                                    blob.passport_refreshed_at_unix = now_unix_secs();
                                    env_credentials.save(&creds_path, &blob)?;
                                    let to_disconnect = if let SwitchState::On(bridge) = &*st
                                        && let Some(ref ctx) = bridge.ctx
                                    {
                                        *ctx.pc_device_id
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner) = final_id;
                                        if let Some(v3_map) = initial_v3_map {
                                            *ctx.sdr_relay_map_v3_cache
                                                .lock()
                                                .unwrap_or_else(PoisonError::into_inner) =
                                                Some((Instant::now(), v3_map));
                                        }
                                        sync_lan_responder_from_blob(ctx, &blob);
                                        {
                                            let mut ds = ctx
                                                .dir_sync
                                                .lock()
                                                .unwrap_or_else(PoisonError::into_inner);
                                            ds.last_result_ok = Some(true);
                                            ds.last_error = None;
                                            ds.sync_seq = ds.sync_seq.wrapping_add(1);
                                        }
                                        let evicted_fps: Vec<[u8; SHA384_BYTES]> = evicted_pubkeys
                                            .iter()
                                            .map(|pk| sha384_bytes(pk))
                                            .collect();
                                        sync_trust_state_from_creds(
                                            ctx,
                                            &blob,
                                            &evicted_fps,
                                            &[],
                                        )
                                    } else {
                                        Vec::new()
                                    };
                                    {
                                        let mut g = link_state
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner);
                                        if matches!(
                                            &*g,
                                            HubLinkUiState::Waiting { link_gen: cg, session: cs, .. }
                                                if *cg == link_gen && cs.link_id == session.link_id
                                        ) {
                                            *g = HubLinkUiState::Linked;
                                        }
                                    }
                                    Ok(Some((final_id, to_disconnect)))
                                })();
                                match save_res {
                                    Ok(Some((final_id, to_disconnect))) => {
                                        if let SwitchState::On(bridge) = &*st {
                                            if let Some(ref ctx) = bridge.ctx {
                                                for fp in &to_disconnect {
                                                    ctx.disconnect_peer_fp48(fp);
                                                }
                                            }
                                            bridge.wake_hub_sync();
                                        }
                                        drop(st);
                                        if let Some(ref cb) = on_node_id {
                                            cb(ime_user_data::derive_node_id(&final_id));
                                        }
                                    }
                                    Ok(None) => {}
                                    Err(err) => {
                                        drop(st);
                                        let mut g = link_state
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner);
                                        if matches!(
                                            &*g,
                                            HubLinkUiState::Waiting { link_gen: cg, session: cs, .. }
                                                if *cg == link_gen && cs.link_id == session.link_id
                                        ) {
                                            *g = HubLinkUiState::Error(err.to_string());
                                        }
                                    }
                                }
                            }
                            Err(err) => {
                                let mut g = link_state.lock().unwrap_or_else(PoisonError::into_inner);
                                if matches!(&*g, HubLinkUiState::Waiting { link_gen: cg, session: cs, .. } if *cg == link_gen && cs.link_id == session.link_id) {
                                    *g = HubLinkUiState::Error(err.to_string());
                                }
                            }
                        }
                    });
            }
        }
        Ok(view)
    }

    pub fn unlink_hub_account(&self) -> io::Result<bool> {
        let path = self.directory.join(self.env.credentials.credentials_filename());
        // Bump generation immediately so any in-flight link start/poll cannot resurrect linking.
        self.hub_link_gen.fetch_add(1, Ordering::AcqRel);
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (was_linked, to_disconnect) = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(mut blob) = self.env.credentials.load(&path)? else {
                *self
                    .hub_link_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = HubLinkUiState::Idle;
                return Ok(false);
            };
            let linked = blob.device_token.is_some();
            let mut removed = Vec::new();
            for peer in &blob.trusted_peers {
                if peer.hub_only
                    && let Ok(fp48) = <[u8; SHA384_BYTES]>::try_from(peer.pubkey_sha384.as_slice())
                {
                    removed.push(fp48);
                }
            }
            blob.clear_hub_account_state();
            self.env.credentials.save(&path, &blob)?;
            let disc = if let SwitchState::On(bridge) = &*state
                && let Some(ref ctx) = bridge.ctx
            {
                bridge.clear_hub_runtime();
                *ctx.sdr_relay_map_v3_cache
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                sync_trust_state_from_creds(ctx, &blob, &removed, &[])
            } else {
                Vec::new()
            };
            *self
                .hub_link_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = HubLinkUiState::Idle;
            (linked, disc)
        };
        if let SwitchState::On(bridge) = &*state
            && let Some(ref ctx) = bridge.ctx
        {
            ctx.cancel_all_relays();
            for fp in &to_disconnect {
                ctx.disconnect_peer_fp48(fp);
            }
        }
        Ok(was_linked)
    }

    pub fn respond_pending_lua(
        &self,
        accept: bool,
        expected_sha384_hex: &str,
    ) -> io::Result<bool> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            SwitchState::On(bridge) => bridge.respond_pending_lua(accept, expected_sha384_hex),
            _ => Ok(false),
        }
    }
}

fn platform_label(platform: PlatformKind) -> &'static str {
    match platform {
        PlatformKind::Windows => "Windows",
        PlatformKind::MacOS => "macOS",
        PlatformKind::Android => "Android",
    }
}

/// Quarantined QR pairing connections MUST originate from local private LAN, loopback (tests),
/// IPv6 Link-Local/ULA, or Overlay (`100.64.0.0/10` / `fd7a:115c:a1e0::/48`) networks — never public WAN.
fn is_allowed_quarantined_pairing_ip(ip: IpAddr) -> bool {
    let norm = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        IpAddr::V4(v4) => IpAddr::V4(v4),
    };
    if is_virtual_relay_ip(norm) {
        return false;
    }
    match norm {
        IpAddr::V4(v4) => {
            let oct = v4.octets();
            let is_overlay_cgnat = oct[0] == 100 && (oct[1] & 0xC0) == 64;
            v4.is_private() || v4.is_loopback() || v4.is_link_local() || is_overlay_cgnat
        }
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_ll = (seg0 & 0xffc0) == 0xfe80;
            v6.is_loopback() || is_ula || is_ll
        }
    }
}

async fn dispatch_accepted_multi_profile_peer(
    peer: AcceptedMultiProfilePeer,
    ctx: Option<HostBridgeContext>,
) {
    match peer.auth {
        sdr_crypto::PeerAuth::Pinned => {
            handle_peer_connection(
                peer.conn,
                peer.canonical_fp_sha384,
                peer.negotiated_profile,
                peer.wire_mode,
                peer.peer_pubkey,
                ctx,
            )
            .await;
        }
        sdr_crypto::PeerAuth::Quarantined { nonce, permit } => {
            let PeerPublicKey::MlDsa87(peer_mldsa_pk) = peer.peer_pubkey else {
                drop(permit);
                peer.conn.close(1u32.into(), b"quarantined-requires-mldsa87");
                return;
            };
            let remote = peer.conn.remote_address();
            if is_virtual_relay_ip(remote.ip()) {
                drop(permit);
                peer.conn.close(0u32.into(), b"relay-pairing-forbidden");
                if let Some(ref c) = ctx {
                    let fp_short = short_hex_prefix_4(&peer.canonical_fp_sha384);
                    p2p_diag!(
                        c.diag_logger,
                        P2pDiagLevel::Info,
                        "peer_disconnected",
                        "peer_fp_short={} channel=RELAY reason=relay_pairing_forbidden",
                        fp_short
                    );
                    tokio::time::sleep(RELAY_FORBIDDEN_CLOSE_GRACE).await;
                    c.close_relay_slot_for_addr(remote);
                }
                return;
            }
            if !is_allowed_quarantined_pairing_ip(remote.ip()) {
                drop(permit);
                peer.conn.close(0u32.into(), b"wan-pairing-forbidden");
                if let Some(ref c) = ctx {
                    let fp_short = short_hex_prefix_4(&peer.canonical_fp_sha384);
                    p2p_diag!(
                        c.diag_logger,
                        P2pDiagLevel::Warn,
                        "peer_disconnected",
                        "peer_fp_short={} channel=WAN reason=wan_pairing_forbidden",
                        fp_short
                    );
                }
                return;
            }
            let Some(ctx) = ctx else {
                drop(permit);
                peer.conn.close(0u32.into(), b"no-pairing-ctx");
                return;
            };
            if let Some(conn) =
                handle_quarantined_connection(peer.conn, peer_mldsa_pk, nonce, ctx.clone()).await
            {
                drop(permit);
                handle_peer_connection(
                    conn,
                    peer.canonical_fp_sha384,
                    peer.negotiated_profile,
                    peer.wire_mode,
                    PeerPublicKey::MlDsa87(peer_mldsa_pk),
                    Some(ctx),
                )
                .await;
            } else {
                drop(permit);
            }
        }
    }
}

async fn dispatch_accepted_peer(peer: AcceptedPeer, ctx: Option<HostBridgeContext>) {
    let peer_fp48 = sha384_bytes(&peer.peer_pubkey);
    match peer.auth {
        PeerAuth::Pinned => {
            handle_peer_connection(
                peer.conn,
                peer_fp48,
                CryptoProfileId::Cnsa2Strict,
                SdrWireMode::LegacyCnimeV2,
                PeerPublicKey::MlDsa87(peer.peer_pubkey),
                ctx,
            )
            .await
        }
        PeerAuth::Quarantined { nonce, permit } => {
            let remote = peer.conn.remote_address();
            if is_virtual_relay_ip(remote.ip()) {
                drop(permit);
                peer.conn.close(0u32.into(), b"relay-pairing-forbidden");
                if let Some(ref c) = ctx {
                    let fp_short = short_hex_prefix_4(&peer_fp48);
                    p2p_diag!(
                        c.diag_logger,
                        P2pDiagLevel::Info,
                        "peer_disconnected",
                        "peer_fp_short={} channel=RELAY reason=relay_pairing_forbidden",
                        fp_short
                    );
                    // Brief scheduling grace lets Quinn emit the encrypted APPLICATION_CLOSE frame
                    // before tearing down the virtual relay slot so the peer observes the reason.
                    tokio::time::sleep(RELAY_FORBIDDEN_CLOSE_GRACE).await;
                    c.close_relay_slot_for_addr(remote);
                }
                return;
            }
            if !is_allowed_quarantined_pairing_ip(remote.ip()) {
                drop(permit);
                peer.conn.close(0u32.into(), b"wan-pairing-forbidden");
                if let Some(ref c) = ctx {
                    let fp_short = short_hex_prefix_4(&peer_fp48);
                    p2p_diag!(
                        c.diag_logger,
                        P2pDiagLevel::Warn,
                        "peer_disconnected",
                        "peer_fp_short={} channel=WAN reason=wan_pairing_forbidden",
                        fp_short
                    );
                }
                return;
            }
            let Some(ctx) = ctx else {
                drop(permit);
                peer.conn.close(0u32.into(), b"no-pairing-ctx");
                return;
            };
            if let Some(conn) =
                handle_quarantined_connection(peer.conn, peer.peer_pubkey, nonce, ctx.clone()).await
            {
                drop(permit);
                handle_peer_connection(
                    conn,
                    peer_fp48,
                    CryptoProfileId::Cnsa2Strict,
                    SdrWireMode::LegacyCnimeV2,
                    PeerPublicKey::MlDsa87(peer.peer_pubkey),
                    Some(ctx),
                )
                .await;
            } else {
                drop(permit);
            }
        }
    }
}

async fn handle_quarantined_connection(
    conn: P2pConnection,
    peer_pubkey: [u8; MLDSA87_PUBKEY_BYTES],
    nonce: [u8; PAIRING_NONCE_BYTES],
    ctx: HostBridgeContext,
) -> Option<P2pConnection> {
    let q_fp_short = short_hex_prefix_4(&sha384_bytes(&peer_pubkey));
    let q_channel = classify_peer_channel(conn.remote_address());
    p2p_diag!(
        ctx.diag_logger,
        P2pDiagLevel::Info,
        "peer_connected",
        "peer_fp_short={} auth=quarantined channel={}",
        q_fp_short,
        q_channel
    );
    let log_q_disc = |reason: &'static str| {
        p2p_diag!(
            ctx.diag_logger,
            P2pDiagLevel::Info,
            "peer_disconnected",
            "peer_fp_short={} channel={} reason={}",
            q_fp_short,
            q_channel,
            reason
        );
    };
    // Only burn/update if this exact pairing window (`nonce` / `request_id`) is still active;
    // refreshing the QR code must never be sabotaged by an older connection waking up.
    // Lock order: `pairing_ui` -> `unified_trust` -> `trust_state`.
    let burn_and_close = |reason: &str, expected_req_id: Option<u64>| {
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
        let matched_window = {
            let mut ut = ctx
                .unified_trust
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let is_mine_ut = ut
                .active_pairing
                .as_ref()
                .is_some_and(|w| w.nonce == nonce);
            if is_mine_ut {
                ut.active_pairing = None;
            }
            let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
            let is_mine_leg = trust
                .active_pairing
                .as_ref()
                .is_some_and(|w| w.nonce == nonce);
            if is_mine_leg {
                trust.active_pairing = None;
            }
            is_mine_ut || is_mine_leg
        };
        let should_update_ui = match expected_req_id {
            Some(rid) => matches!(ui.phase, PairingUiPhase::ConfirmSas { request_id, .. } if request_id == rid),
            None => matched_window && matches!(ui.phase, PairingUiPhase::Waiting { .. }),
        };
        if should_update_ui {
            if let Some((rid, tx)) = ui.confirm_responder.take() {
                if expected_req_id.is_none_or(|e| e == rid) {
                    let _ = tx.send(false);
                } else {
                    ui.confirm_responder = Some((rid, tx));
                }
            }
            ui.phase = PairingUiPhase::Burned {
                reason: reason.to_owned(),
            };
        }
    };

    let Ok(Ok((mut send, mut recv))) =
        tokio::time::timeout(PAIRING_REQUEST_READ_TIMEOUT, conn.accept_bi()).await
    else {
        burn_and_close("配对请求超时，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"pairing-timeout");
        log_q_disc("timed_out");
        return None;
    };
    let Ok(Ok(env)) = tokio::time::timeout(
        PAIRING_REQUEST_READ_TIMEOUT,
        read_envelope_frame(&mut recv, MAX_PAIRING_ENVELOPE_BYTES),
    )
    .await
    else {
        burn_and_close("配对请求读取失败或超时，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"pairing-read-failed");
        log_q_disc("timed_out");
        return None;
    };
    if env.kind != PAIR_REQUEST_KIND {
        if env.kind.starts_with("pair.request.v") {
            // Protocol version mismatch: reply with explicit PairAckV3 rejection WITHOUT burning
            // the PC's 120s pairing window so compatible devices can still scan and pair!
            send_pair_proto_mismatch_ack(&mut send, &ctx).await;
            tokio::time::sleep(Duration::from_millis(25)).await;
            conn.close(0u32.into(), b"protocol-version-mismatch");
            log_q_disc("protocol_version_mismatch");
            return None;
        }
        burn_and_close("收到无效配对消息类型，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"invalid-pairing-kind");
        log_q_disc("local_close");
        return None;
    }
    let Ok(req) = serde_json::from_str::<PairRequestV3>(&env.body) else {
        burn_and_close("配对请求格式错误，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"invalid-pairing-json");
        log_q_disc("local_close");
        return None;
    };
    if req.protocol_version != CNIME_NET_PROTOCOL_VERSION {
        send_pair_proto_mismatch_ack(&mut send, &ctx).await;
        tokio::time::sleep(Duration::from_millis(25)).await;
        conn.close(0u32.into(), b"protocol-version-mismatch");
        log_q_disc("protocol_version_mismatch");
        return None;
    }
    let Ok(device_name) = sanitize_device_name(&req.device_name) else {
        burn_and_close("对端设备名称非法，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"invalid-device-name");
        log_q_disc("local_close");
        return None;
    };
    let Ok(peer_device_id) = decode_hex_16(&req.device_id_hex) else {
        burn_and_close("对端设备 ID 非法，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"invalid-device-id");
        log_q_disc("local_close");
        return None;
    };
    let Ok(ekm) = export_pairing_ekm(&conn, &nonce) else {
        burn_and_close("配对密钥导出失败，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"ekm-failed");
        log_q_disc("local_close");
        return None;
    };
    let mobile_fp48 = sha384_bytes(&peer_pubkey);
    let Ok(proof) = decode_proof_b64(&req.proof_b64) else {
        burn_and_close("配对口令证明解码失败，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"proof-decode-failed");
        log_q_disc("local_close");
        return None;
    };
    if verify_pair_request_proof(&nonce, &ekm, &mobile_fp48, &ctx.pc_fp48, &proof).is_err() {
        burn_and_close("配对校验失败，二维码已熔断失效，请刷新重试。", None);
        conn.close(0u32.into(), b"proof-mismatch");
        log_q_disc("local_close");
        return None;
    }

    let sas_code = derive_sas_code(&ekm, &ctx.pc_fp48, &mobile_fp48);
    let request_id = NEXT_PAIRING_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let expires_at = Instant::now() + PAIRING_CONFIRM_TIMEOUT;
    let fp_short: String = encode_hex(&mobile_fp48).chars().take(16).collect();
    {
        // Lock order: `pairing_ui` -> `unified_trust` -> `trust_state`. Atomically consume
        // `active_pairing` when the FIRST valid `PairRequestV3` enters `ConfirmSas`.
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ut = ctx
            .unified_trust
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let window_matches = ut
            .active_pairing
            .as_ref()
            .is_some_and(|w| w.nonce == nonce && w.expires_at > now)
            || trust
                .active_pairing
                .as_ref()
                .is_some_and(|w| w.nonce == nonce && w.expires_at > now);
        if !matches!(ui.phase, PairingUiPhase::Waiting { .. }) || !window_matches {
            drop(trust);
            drop(ut);
            drop(ui);
            conn.close(0u32.into(), b"pairing-busy-or-closed");
            log_q_disc("local_close");
            return None;
        }
        ut.active_pairing = None;
        trust.active_pairing = None;
        ui.confirm_responder = Some((request_id, tx));
        ui.phase = PairingUiPhase::ConfirmSas {
            request_id,
            device_name: device_name.clone(),
            platform: platform_label(req.platform).to_owned(),
            fingerprint_short: fp_short,
            sas_code,
            expires_at,
        };
    }

    let accepted = tokio::select! {
        _ = conn.closed() => false,
        decision = tokio::time::timeout(PAIRING_CONFIRM_TIMEOUT, rx) => {
            matches!(decision, Ok(Ok(true)))
        }
    };
    let current_pc_id = *ctx
        .pc_device_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if !accepted {
        burn_and_close(
            "配对已取消、对端断开或等待人工确认超时，请重新扫描。",
            Some(request_id),
        );
        let reject_ack = PairAckV3 {
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            accepted: false,
            pc_device_id_hex: encode_hex(&current_pc_id),
            pc_device_name: ctx.pc_device_name.clone(),
            pc_platform: ctx.env.probe.platform_kind(),
            ack_proof_b64: String::new(),
            reason: Some("rejected-or-timed-out".to_owned()),
            mdns_secret_b64: None,
        };
        if let Ok(body) = serde_json::to_string(&reject_ack) {
            let _ = write_envelope_frame(
                &mut send,
                &SyncEnvelope {
                    kind: PAIR_ACK_KIND.to_owned(),
                    revision: 3,
                    body,
                },
            )
            .await;
            let _ = send.finish();
        }
        conn.close(0u32.into(), b"pairing-rejected");
        log_q_disc("local_close");
        return None;
    }

    // Confirmed by user on Desktop: persist trusted peer off the async worker, promote key, and burn window.
    let new_peer = TrustedPeer {
        device_id: peer_device_id,
        device_name: device_name.clone(),
        platform: req.platform,
        can_serve_compute: false,
        pubkey_sha384: mobile_fp48.to_vec(),
        mldsa87_pubkey: peer_pubkey.to_vec(),
        mdns_secret: None,
        hub_only: false,
        in_cloud_directory: false,
        protocol_version: CNIME_NET_PROTOCOL_VERSION,
        ed25519_pubkey: None,
        peer_caps: Vec::new(),
        force_cnsa2_strict: false,
    };
    let creds_store_io = Arc::clone(&ctx.env.credentials);
    let creds_lock_io = Arc::clone(&ctx.creds_lock);
    let creds_path_io = ctx.creds_path.clone();
    let unified_trust_io = Arc::clone(&ctx.unified_trust);
    let trust_state_io = Arc::clone(&ctx.trust_state);
    let peer_names_io = Arc::clone(&ctx.peer_names);
    let device_name_io = device_name.clone();
    let persist_res = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let _guard = creds_lock_io.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(mut blob) = creds_store_io.load(&creds_path_io)? else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "device credentials missing",
            ));
        };
        let mut final_peer = new_peer;
        let mut migrated_old_id: Option<[u8; 16]> = None;
        if !blob.is_peer_revoked(&peer_device_id, &mobile_fp48)
            && let Some(existing) = blob
                .trusted_peers
                .iter()
                .find(|p| p.pubkey_sha384 == mobile_fp48.as_slice() && p.mldsa87_pubkey == peer_pubkey)
        {
            final_peer.ed25519_pubkey = existing.ed25519_pubkey;
            final_peer.peer_caps = existing.peer_caps.clone();
            final_peer.force_cnsa2_strict = existing.force_cnsa2_strict;
            final_peer.in_cloud_directory = blob.device_token.is_some()
                && blob.dir_seq > 0
                && existing.device_id == peer_device_id
                && (existing.in_cloud_directory || existing.hub_only);
            if existing.device_id != peer_device_id {
                migrated_old_id = Some(existing.device_id);
            }
        }
        blob.unrevoke_peer(&peer_device_id, &mobile_fp48);
        blob.trusted_peers
            .retain(|p| p.device_id != peer_device_id && p.pubkey_sha384 != mobile_fp48.as_slice());
        blob.trusted_peers.push(final_peer);
        if let Some(old_id) = migrated_old_id {
            migrate_cached_lan_addrs(&mut blob.cached_lan_addrs, old_id, peer_device_id);
        }
        creds_store_io.save(&creds_path_io, &blob)?;
        {
            let mut ut = unified_trust_io
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            ut.pair_or_repin_peer(peer_pubkey);
            if ut.active_pairing.as_ref().is_some_and(|w| w.nonce == nonce) {
                ut.active_pairing = None;
            }
        }
        {
            let mut trust = trust_state_io.lock().unwrap_or_else(PoisonError::into_inner);
            if !trust.pinned_pubkeys.iter().any(|k| k == &peer_pubkey) {
                trust.pinned_pubkeys.push(peer_pubkey);
            }
            if trust.active_pairing.as_ref().is_some_and(|w| w.nonce == nonce) {
                trust.active_pairing = None;
            }
        }
        {
            let mut names = peer_names_io.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some((_, slot)) = names.iter_mut().find(|(k, _)| k == &mobile_fp48) {
                *slot = device_name_io;
            } else {
                names.push((mobile_fp48, device_name_io));
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| io::Error::other(e.to_string()))
    .and_then(|r| r);
    if let Err(err) = persist_res {
        burn_and_close(&format!("保存设备信任凭据失败：{err}"), Some(request_id));
        conn.close(0u32.into(), b"persist-failed");
        log_q_disc("local_close");
        return None;
    }

    let current_mdns_secret = Zeroizing::new(
        **ctx
            .mdns_secret
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let ack_proof = compute_pair_ack_proof(&nonce, &ekm, &ctx.pc_fp48, &mobile_fp48);
    let ack = PairAckV3 {
        protocol_version: CNIME_NET_PROTOCOL_VERSION,
        accepted: true,
        pc_device_id_hex: encode_hex(&current_pc_id),
        pc_device_name: ctx.pc_device_name.clone(),
        pc_platform: ctx.env.probe.platform_kind(),
        ack_proof_b64: encode_proof_b64(&ack_proof),
        reason: None,
        mdns_secret_b64: Some(encode_mdns_secret_b64(&current_mdns_secret)),
    };
    if let Ok(body) = serde_json::to_string(&ack) {
        let _ = write_envelope_frame(
            &mut send,
            &SyncEnvelope {
                kind: PAIR_ACK_KIND.to_owned(),
                revision: 3,
                body,
            },
        )
        .await;
        let _ = send.finish();
    }
    {
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(ui.phase, PairingUiPhase::ConfirmSas { request_id: rid, .. } if rid == request_id) {
            ui.phase = PairingUiPhase::Completed { device_name };
        }
    }
    Some(conn)
}

async fn send_pair_proto_mismatch_ack(
    send: &mut ime_p2p_quic::P2pSendStream,
    ctx: &HostBridgeContext,
) {
    let pc_id = *ctx
        .pc_device_id
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let ack = PairAckV3 {
        protocol_version: CNIME_NET_PROTOCOL_VERSION,
        accepted: false,
        pc_device_id_hex: encode_hex(&pc_id),
        pc_device_name: ctx.pc_device_name.clone(),
        pc_platform: ctx.env.probe.platform_kind(),
        ack_proof_b64: String::new(),
        reason: Some(CNIME_PROTOCOL_MISMATCH_CODE.to_owned()),
        mdns_secret_b64: None,
    };
    if let Ok(body) = serde_json::to_string(&ack) {
        let _ = write_envelope_frame(
            send,
            &SyncEnvelope {
                kind: PAIR_ACK_KIND.to_owned(),
                revision: 3,
                body,
            },
        )
        .await;
        let _ = send.finish();
    }
}

fn decode_hex_16(hex: &str) -> io::Result<[u8; 16]> {
    if hex.len() != 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "device_id_hex must be 32 hex chars",
        ));
    }
    let mut out = [0_u8; 16];
    let bytes = hex.as_bytes();
    for i in 0..16 {
        let hi = from_hex_digit(bytes[i * 2])?;
        let lo = from_hex_digit(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn from_hex_digit(b: u8) -> io::Result<u8> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(io::Error::new(io::ErrorKind::InvalidData, "invalid hex digit")),
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataSyncChunkV3 {
    pub chunk_b64: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataSyncDoneV3 {
    pub chunk_count: u32,
    pub since_seq: u64,
    #[serde(default)]
    pub expected_store_id_hex: Option<String>,
    #[serde(default)]
    pub expected_clear_epoch: Option<u64>,
    #[serde(default)]
    pub expected_clear_all_epoch: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataSyncAckChunkV3 {
    pub chunk_b64: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataSyncAckDoneV3 {
    pub changed: bool,
    pub chunk_count: u32,
    pub store_id_hex: String,
    pub clear_epoch: u64,
    pub clear_all_epoch: u64,
    pub batch_max_seq: u64,
    pub has_more: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserDataSyncNeedFullV3 {
    pub store_id_hex: String,
    pub clear_epoch: u64,
    pub clear_all_epoch: u64,
}

type InferOrder = (u64, u64, u64);

struct PendingInfer<T> {
    order: InferOrder,
    header: FrameHeader,
    payload: T,
}

struct LatestWinsSlot<T> {
    highest_order: Option<InferOrder>,
    pending: Option<PendingInfer<T>>,
    drainer_active: bool,
}

impl<T> Default for LatestWinsSlot<T> {
    fn default() -> Self {
        Self {
            highest_order: None,
            pending: None,
            drainer_active: false,
        }
    }
}

fn send_cancel_datagram(conn: &P2pConnection, hdr: FrameHeader) {
    let payload = CancelPayload {
        canceled_request_kind: hdr.kind as u16,
        reason_code: CANCEL_REASON_SUPERSEDED,
    }
    .encode();
    if let Ok(reply) = Frame::new_p2p_v2(
        MessageKind::Cancel,
        payload.to_vec(),
        hdr.session_nonce,
        hdr.request_id,
        hdr.context_id,
        hdr.generation,
    ) {
        let _ = send_cnip_datagram(conn, &reply);
    }
}

#[allow(clippy::too_many_arguments)]
fn send_host_cnip_response(
    conn: &P2pConnection,
    wire_mode: SdrWireMode,
    ctx: &Option<HostBridgeContext>,
    peer_fp48: [u8; SHA384_BYTES],
    peer_sdr: Option<&Arc<Mutex<PeerSdrRuntime>>>,
    reply: &Frame,
) {
    match wire_mode {
        SdrWireMode::LegacyCnimeV2 => {
            let _ = send_cnip_datagram(conn, reply);
        }
        SdrWireMode::SdrNativeV1 => {
            let Ok(encoded) = reply.encode_p2p_v2() else {
                return;
            };
            if encoded.len() <= MAX_SDR_IME_BURST_CNIP_BYTES {
                let dgrams = if let Some(sdr_arc) = peer_sdr {
                    let mut rt = sdr_arc.lock().unwrap_or_else(PoisonError::into_inner);
                    let mono_us = u64::try_from(rt.connected_at.elapsed().as_micros())
                        .unwrap_or(u64::MAX);
                    let inner_hdr = ImeBurstInnerHeaderV1 {
                        boot_epoch_id: rt.active_session_epoch.unwrap_or(0),
                        sender_mono_us: mono_us,
                    };
                    let Ok(msg) = encode_ime_burst_message(inner_hdr, &encoded) else {
                        return;
                    };
                    let tier = rt.resp_adaptive_fec.tier();
                    let max_dgram = conn.max_datagram_size().unwrap_or(1120).min(1120);
                    match rt.resp_fec_sender.encode_burst(
                        ChannelKind::ImeBurstDatagram,
                        tier,
                        max_dgram,
                        &[msg],
                    ) {
                        Ok((pkts, parity_bytes)) => {
                            if parity_bytes > 0 {
                                rt.resp_adaptive_fec.record_parity_bytes_sent(parity_bytes);
                            }
                            pkts
                        }
                        Err(_) => return,
                    }
                } else {
                    let mut sender = SmallBurstFecSender::new(0);
                    let inner_hdr = ImeBurstInnerHeaderV1 {
                        boot_epoch_id: 0,
                        sender_mono_us: 0,
                    };
                    let Ok(msg) = encode_ime_burst_message(inner_hdr, &encoded) else {
                        return;
                    };
                    let max_dgram = conn.max_datagram_size().unwrap_or(1120).min(1120);
                    match sender.encode_burst(
                        ChannelKind::ImeBurstDatagram,
                        ime_p2p_quic::FecTier::Off,
                        max_dgram,
                        &[msg],
                    ) {
                        Ok((pkts, _)) => pkts,
                        Err(_) => return,
                    }
                };
                // Dual-leg `Host -> Mobile` mirroring: encode ONCE and send byte-identical
                // datagrams across all active `SdrNativeV1` legs (up to 2) for `peer_fp48` (`190 §6.3(2)`).
                let target_conns: Vec<P2pConnection> = if let Some(c) = ctx {
                    let conns = c
                        .active_conns
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let mut v: Vec<P2pConnection> = conns
                        .iter()
                        .filter(|(_, fp, mode, c_item)| {
                            fp == &peer_fp48
                                && *mode == SdrWireMode::SdrNativeV1
                                && c_item.close_reason().is_none()
                        })
                        .map(|(_, _, _, c_item)| c_item.clone())
                        .take(2)
                        .collect();
                    if v.is_empty() {
                        v.push(conn.clone());
                    }
                    v
                } else {
                    vec![conn.clone()]
                };
                for target in &target_conns {
                    for pkt in &dgrams {
                        let _ = target.send_datagram(pkt.clone());
                    }
                }
            } else {
                // `> 1056 B` response spillover onto server-initiated `0x04 ControlBiStream` (`190 §6.3(1)`).
                let Ok(body) = serde_json::to_string(&RankBiStreamPayloadV1 {
                    frame_b64: encode_b64url(&encoded),
                }) else {
                    return;
                };
                let push_env = SyncEnvelope {
                    kind: RANK_BISTREAM_PUSH_KIND.to_owned(),
                    revision: 1,
                    body,
                };
                let push_conn = conn.clone();
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(Duration::from_secs(3), async {
                        let (mut send, _recv) = push_conn.open_bi().await.ok()?;
                        write_sdr_stream_preamble(&mut send, ChannelKind::ControlBiStream, 1)
                            .await
                            .ok()?;
                        write_sdr_control_envelope(
                            &mut send,
                            &push_env,
                            MAX_SYNC_ENVELOPE_BYTES,
                        )
                        .await
                        .ok()?;
                        let _ = send.finish();
                        Some(())
                    })
                    .await;
                });
            }
        }
    }
}

fn send_cancel_for_mode(
    conn: &P2pConnection,
    wire_mode: SdrWireMode,
    ctx: &Option<HostBridgeContext>,
    peer_fp48: [u8; SHA384_BYTES],
    peer_sdr: Option<&Arc<Mutex<PeerSdrRuntime>>>,
    hdr: FrameHeader,
) {
    if wire_mode == SdrWireMode::LegacyCnimeV2 {
        send_cancel_datagram(conn, hdr);
        return;
    }
    let payload = CancelPayload {
        canceled_request_kind: hdr.kind as u16,
        reason_code: CANCEL_REASON_SUPERSEDED,
    }
    .encode();
    if let Ok(cancel) = Frame::new_p2p_v2(
        MessageKind::Cancel,
        payload.to_vec(),
        hdr.session_nonce,
        hdr.request_id,
        hdr.context_id,
        hdr.generation,
    ) {
        send_host_cnip_response(conn, wire_mode, ctx, peer_fp48, peer_sdr, &cancel);
    }
}

#[allow(clippy::too_many_arguments)]
fn enqueue_latest_wins<Req, Resp, RunFn, EncFn>(
    slot: &Arc<Mutex<LatestWinsSlot<Req>>>,
    hdr: FrameHeader,
    req: Req,
    resp_kind: MessageKind,
    infer_sem: &Arc<tokio::sync::Semaphore>,
    conn: &P2pConnection,
    wire_mode: SdrWireMode,
    ctx: &Option<HostBridgeContext>,
    peer_fp48: [u8; SHA384_BYTES],
    peer_sdr: Option<Arc<Mutex<PeerSdrRuntime>>>,
    run_fn: RunFn,
    encode_fn: EncFn,
) where
    Req: Send + 'static,
    Resp: Send + 'static,
    RunFn: Fn(Req) -> Resp + Send + Copy + 'static,
    EncFn: Fn(Resp) -> Result<Vec<u8>, ime_ipc_protocol::ProtocolError> + Send + Copy + 'static,
{
    let order: InferOrder = (hdr.context_id, hdr.generation, hdr.request_id);
    let (stale, superseded, should_spawn) = {
        let mut g = slot.lock().unwrap_or_else(PoisonError::into_inner);
        if g.highest_order.is_some_and(|hi| order <= hi) {
            (true, None, false)
        } else {
            g.highest_order = Some(order);
            let old = g.pending.replace(PendingInfer {
                order,
                header: hdr.clone(),
                payload: req,
            });
            let spawn = !g.drainer_active;
            if spawn {
                g.drainer_active = true;
            }
            (false, old, spawn)
        }
    };
    if stale {
        send_cancel_for_mode(conn, wire_mode, ctx, peer_fp48, peer_sdr.as_ref(), hdr);
        return;
    }
    if let Some(old) = superseded {
        send_cancel_for_mode(
            conn,
            wire_mode,
            ctx,
            peer_fp48,
            peer_sdr.as_ref(),
            old.header,
        );
    }
    if !should_spawn {
        return;
    }

    let slot_bg = Arc::clone(slot);
    let sem_bg = Arc::clone(infer_sem);
    let mut reply_conn = conn.clone();
    let reply_ctx = ctx.clone();
    tokio::spawn(async move {
        let pick_surviving_leg = |cur: &P2pConnection| -> Option<P2pConnection> {
            if wire_mode != SdrWireMode::SdrNativeV1 {
                return None;
            }
            let c = reply_ctx.as_ref()?;
            let list = c.active_conns.lock().unwrap_or_else(PoisonError::into_inner);
            list.iter()
                .find(|(_, fp, mode, item)| {
                    fp == &peer_fp48
                        && *mode == SdrWireMode::SdrNativeV1
                        && item.stable_id() != cur.stable_id()
                        && item.close_reason().is_none()
                })
                .map(|(_, _, _, item)| item.clone())
        };
        loop {
            let permit = tokio::select! {
                biased;
                _ = reply_conn.closed() => {
                    if let Some(next_conn) = pick_surviving_leg(&reply_conn) {
                        reply_conn = next_conn;
                        continue;
                    }
                    // `R2-P2-01`: Before clearing `drainer_active`, re-check under `slot_bg`
                    // whether a surviving leg arrived and queued work concurrently.
                    let surviving = pick_surviving_leg(&reply_conn);
                    let mut g = slot_bg.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(next_conn) = surviving {
                        if g.pending.is_some() {
                            drop(g);
                            reply_conn = next_conn;
                            continue;
                        }
                    } else {
                        g.pending = None;
                    }
                    g.drainer_active = false;
                    return;
                }
                res = Arc::clone(&sem_bg).acquire_owned() => match res {
                    Ok(p) => p,
                    Err(_) => {
                        let mut g = slot_bg.lock().unwrap_or_else(PoisonError::into_inner);
                        g.pending = None;
                        g.drainer_active = false;
                        return;
                    }
                },
            };
            let item = {
                let mut g = slot_bg.lock().unwrap_or_else(PoisonError::into_inner);
                match g.pending.take() {
                    Some(it) => it,
                    None => {
                        g.drainer_active = false;
                        return;
                    }
                }
            };
            let still_latest = {
                let g = slot_bg.lock().unwrap_or_else(PoisonError::into_inner);
                g.highest_order == Some(item.order)
            };
            if !still_latest {
                drop(permit);
                send_cancel_for_mode(
                    &reply_conn,
                    wire_mode,
                    &reply_ctx,
                    peer_fp48,
                    peer_sdr.as_ref(),
                    item.header,
                );
                continue;
            }
            let resp_opt = tokio::task::spawn_blocking(move || run_fn(item.payload))
                .await
                .ok();
            drop(permit);
            let still_latest_after = {
                let g = slot_bg.lock().unwrap_or_else(PoisonError::into_inner);
                g.highest_order == Some(item.order)
            };
            if !still_latest_after {
                send_cancel_for_mode(
                    &reply_conn,
                    wire_mode,
                    &reply_ctx,
                    peer_fp48,
                    peer_sdr.as_ref(),
                    item.header,
                );
                continue;
            }
            if let Some(ref c) = reply_ctx
                && !c.is_peer_fp_pinned(&peer_fp48)
            {
                c.close_conn_and_relay_slot(&reply_conn, b"peer_revoked");
                let mut g = slot_bg.lock().unwrap_or_else(PoisonError::into_inner);
                g.pending = None;
                g.drainer_active = false;
                return;
            }
            if let Some(payload) = resp_opt.and_then(|r| encode_fn(r).ok())
                && let Ok(reply) = Frame::new_p2p_v2(
                    resp_kind,
                    payload,
                    item.header.session_nonce,
                    item.header.request_id,
                    item.header.context_id,
                    item.header.generation,
                )
            {
                send_host_cnip_response(
                    &reply_conn,
                    wire_mode,
                    &reply_ctx,
                    peer_fp48,
                    peer_sdr.as_ref(),
                    &reply,
                );
            }
        }
    });
}

#[derive(Serialize, Deserialize)]
pub struct LuaProposeReq {
    pub from_device_name: String,
    pub script: String,
}

fn should_accept_sdr_ime_burst(
    peer_sdr: &Arc<Mutex<PeerSdrRuntime>>,
    hdr: &SdrAppFrameHeaderV1,
    inner: &ImeBurstInnerHeaderV1,
    leg: u8,
) -> bool {
    let mut rt = peer_sdr.lock().unwrap_or_else(PoisonError::into_inner);
    let now_ms = u64::try_from(rt.connected_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    let require_explicit_anchor = rt.epoch_anchor_calibrated || rt.active_sdr_conns > 1;
    if require_explicit_anchor && (inner.boot_epoch_id == 0 || !rt.epoch_anchor_calibrated) {
        return false;
    }
    let effective_epoch = if inner.boot_epoch_id == 0 {
        rt.active_session_epoch.unwrap_or(1)
    } else {
        inner.boot_epoch_id
    };
    let sender_ms = i64::try_from(inner.sender_mono_us / 1_000).ok();
    let outcome = rt.dedup.on_packet(ActiveActivePacket {
        now_ms,
        sender_ms,
        leg,
        channel_kind: hdr.channel_kind as u8,
        stream_id: hdr.stream_id,
        boot_epoch_id: effective_epoch,
        seq: hdr.seq,
        is_heartbeat: false,
        has_explicit_down: false,
        batch_failsafe_gen: None,
        require_explicit_anchor,
    });
    matches!(
        outcome,
        ActiveActiveOutcome::DeliverUnique
            | ActiveActiveOutcome::DeliverUniqueWhileLatchedNoRepress
            | ActiveActiveOutcome::EpochRotatedAndDeliverUnique
    )
}

async fn write_bi_resp_envelope(
    send: &mut ime_p2p_quic::P2pSendStream,
    wire_mode: SdrWireMode,
    preamble_channel: ChannelKind,
    preamble_sent: &mut bool,
    env: &SyncEnvelope,
    max_bytes: usize,
) -> Result<(), String> {
    match wire_mode {
        SdrWireMode::LegacyCnimeV2 => write_envelope_frame_with_limit(send, env, max_bytes)
            .await
            .map_err(|e| e.to_string()),
        SdrWireMode::SdrNativeV1 => {
            if !*preamble_sent {
                write_sdr_stream_preamble(send, preamble_channel, 1)
                    .await
                    .map_err(|e| e.to_string())?;
                *preamble_sent = true;
            }
            write_sdr_control_envelope(send, env, max_bytes)
                .await
                .map_err(|e| e.to_string())
        }
    }
}

async fn handle_peer_connection(
    conn: P2pConnection,
    peer_fp48: [u8; SHA384_BYTES],
    negotiated_profile: CryptoProfileId,
    wire_mode: SdrWireMode,
    peer_pubkey: PeerPublicKey,
    ctx: Option<HostBridgeContext>,
) {
    let peer_fp_short = short_hex_prefix_4(&peer_fp48);
    let peer_channel = classify_peer_channel(conn.remote_address());
    let local_revoked = Arc::new(AtomicBool::new(false));
    let conn_id = NEXT_ACTIVE_CONN_ID.fetch_add(1, Ordering::Relaxed);
    let peer_sdr = if wire_mode == SdrWireMode::SdrNativeV1 {
        Some(match &ctx {
            Some(c) => c.get_or_create_peer_sdr(peer_fp48),
            None => Arc::new(Mutex::new(PeerSdrRuntime::new())),
        })
    } else {
        None
    };

    let _active_guard = if let Some(ref c) = ctx {
        let mut evicted_conn: Option<P2pConnection> = None;
        let mut rejected_revoked = false;
        let mut rejected_too_many = false;
        let mut protected_ids_for_tracker: Vec<u64> = Vec::new();
        {
            // Strict revocation barrier & lock DAG (`CL-P1-08`, `190 §4.2(4)`):
            // Hold `unified_trust` across trust re-verification AND `active_conns`/`conn_tracker`
            // insertion so a concurrent `revoke_peer()` can NEVER miss an in-flight connection!
            let ut = c
                .unified_trust
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let still_trusted = match (&negotiated_profile, &peer_pubkey) {
                (CryptoProfileId::HybridBalanced, PeerPublicKey::Ed25519(ed_pk)) => {
                    !ut.revoked_ed25519_tombstones.contains_key(ed_pk)
                        && ut.find_by_ed25519(ed_pk).is_some_and(|fp| fp == peer_fp48)
                }
                (_, PeerPublicKey::MlDsa87(mldsa_pk)) => {
                    ut.find_by_mldsa87(mldsa_pk).is_some_and(|fp| fp == peer_fp48)
                }
                _ => false,
            };
            if !still_trusted {
                rejected_revoked = true;
            } else {
                let mut list = c
                    .active_conns
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let same_fp = list.iter().filter(|(_, fp, _, _)| fp == &peer_fp48).count();
                let promoted_id = c
                    .promoted_peers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&peer_fp48)
                    .map(|st| st.promoted_conn_id)
                    .filter(|&pid| {
                        pid != 0
                            && list
                                .iter()
                                .any(|(id, fp, _, _)| *id == pid && fp == &peer_fp48)
                    });
                if let Some(pid) = promoted_id {
                    protected_ids_for_tracker.push(pid);
                }
                // Protect up to 2 active `SdrNativeV1` legs (primary + secondary for
                // `ActiveActiveDuplicate`, `190 §6.3(2)`, `R1-P1-04`).
                let mut protected_sdr_legs = 0_usize;
                for (id, fp, mode, item) in list.iter() {
                    if fp == &peer_fp48
                        && *mode == SdrWireMode::SdrNativeV1
                        && item.close_reason().is_none()
                    {
                        if !protected_ids_for_tracker.contains(id) {
                            protected_ids_for_tracker.push(*id);
                        }
                        protected_sdr_legs += 1;
                        if protected_sdr_legs >= 2 {
                            break;
                        }
                    }
                }
                if same_fp >= MAX_CONNS_PER_PUBKEY {
                    let victim_idx = if !protected_ids_for_tracker.is_empty() {
                        let rx_map = c
                            .active_conn_last_rx
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        list.iter()
                            .enumerate()
                            .filter(|(_, (id, fp, _, _))| {
                                fp == &peer_fp48 && !protected_ids_for_tracker.contains(id)
                            })
                            .min_by_key(|(_, (id, _, _, _))| {
                                (rx_map.get(id).copied().unwrap_or(0), *id)
                            })
                            .map(|(idx, _)| idx)
                    } else {
                        None
                    };
                    if let Some(idx) = victim_idx {
                        let (evicted_id, _, _, evicted) = list.swap_remove(idx);
                        c.active_conn_last_rx
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .remove(&evicted_id);
                        evicted_conn = Some(evicted);
                    } else {
                        rejected_too_many = true;
                    }
                }
                if !rejected_too_many {
                    list.push((conn_id, peer_fp48, wire_mode, conn.clone()));
                    c.conn_tracker.register_with_protected(
                        peer_fp48,
                        conn_id,
                        conn.clone(),
                        &protected_ids_for_tracker,
                    );
                    c.touch_conn_rx(conn_id);
                }
            }
            drop(ut);
        }
        if rejected_revoked {
            c.close_conn_and_relay_slot(&conn, b"idle");
            p2p_diag!(
                c.diag_logger,
                P2pDiagLevel::Info,
                "peer_disconnected",
                "peer_fp_short={} channel={} reason=peer_revoked",
                peer_fp_short,
                peer_channel
            );
            return;
        }
        if rejected_too_many {
            c.close_conn_and_relay_slot(&conn, b"too_many_conns");
            p2p_diag!(
                c.diag_logger,
                P2pDiagLevel::Info,
                "peer_disconnected",
                "peer_fp_short={} channel={} reason=too_many_conns",
                peer_fp_short,
                peer_channel
            );
            return;
        }
        if let Some(evicted) = evicted_conn {
            c.close_conn_and_relay_slot(&evicted, b"evicted_unpromoted");
        }
        let guard = ActiveConnGuard {
            id: conn_id,
            peer_fp48,
            wire_mode,
            conns: Arc::clone(&c.active_conns),
            last_rx: Arc::clone(&c.active_conn_last_rx),
            promoted_peers: Arc::clone(&c.promoted_peers),
            per_peer_sdr: Arc::clone(&c.per_peer_sdr),
        };
        p2p_diag!(
            c.diag_logger,
            P2pDiagLevel::Info,
            "peer_connected",
            "peer_fp_short={} auth=pinned channel={} profile={:?}",
            peer_fp_short,
            peer_channel,
            negotiated_profile
        );
        Some(guard)
    } else {
        None
    };

    // For `SdrNativeV1`: track active leg count, allocate/reuse session epoch (`0 -> 1` allocates,
    // `1 -> 2` reuses), and initiate host-side `0x04` `SEAC`/`SEAR` epoch clock anchor calibration.
    let sdr_leg_index: u8 = if let Some(ref sdr_arc) = peer_sdr {
        let (leg_idx, session_epoch, host_send_ms, t_host_send_us) = {
            let mut rt = sdr_arc.lock().unwrap_or_else(PoisonError::into_inner);
            rt.active_sdr_conns = rt.active_sdr_conns.saturating_add(1);
            let leg = if rt.active_sdr_conns <= 1 { 0_u8 } else { 1_u8 };
            let epoch = match rt.active_session_epoch {
                Some(ep) => ep,
                None => {
                    let ep = if let Some(ref c) = ctx {
                        c.epoch_allocator
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .allocate_next_epoch(&peer_fp48)
                    } else {
                        1
                    };
                    rt.active_session_epoch = Some(ep);
                    ep
                }
            };
            let elapsed = rt.connected_at.elapsed();
            (
                leg,
                epoch,
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX),
            )
        };
        let seac_conn = conn.clone();
        let seac_sdr = Arc::clone(sdr_arc);
        let challenge_nonce = conn_id.wrapping_mul(0x9E37_79B9_7F4A_7C15).max(1);
        tokio::spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(3), async {
                let (mut send, mut recv) = seac_conn.open_bi().await.ok()?;
                write_sdr_stream_preamble(&mut send, ChannelKind::ControlBiStream, 1)
                    .await
                    .ok()?;
                let challenge = EpochAnchorChallengeV1 {
                    boot_epoch_id: session_epoch,
                    challenge_nonce,
                    t_host_send_us,
                };
                write_sdr_epoch_challenge(&mut send, &challenge).await.ok()?;
                let _ = send.finish();
                let _ = read_sdr_stream_preamble(&mut recv).await.ok()?;
                if let Ok(SdrControlBiStreamFrame::EpochResponse(resp)) =
                    read_sdr_control_frame(&mut recv, 64).await
                    && resp.boot_epoch_id == session_epoch
                    && resp.challenge_nonce == challenge_nonce
                {
                    let mut rt = seac_sdr.lock().unwrap_or_else(PoisonError::into_inner);
                    let host_recv_ms =
                        u64::try_from(rt.connected_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                    let ctrl_reply_ms =
                        i64::try_from(resp.t_ctrl_reply_us / 1_000).unwrap_or(0);
                    if rt.dedup.calibrate_epoch_anchor(
                        resp.boot_epoch_id,
                        host_send_ms,
                        ctrl_reply_ms,
                        host_recv_ms,
                    ) == ActiveActiveOutcome::EpochAnchorCalibrated
                    {
                        rt.epoch_anchor_calibrated = true;
                    }
                }
                Some(())
            })
            .await;
        });
        leg_idx
    } else {
        0
    };

    let exit_ctx = ctx.clone();
    let infer_sem = ctx
        .as_ref()
        .map(|c| Arc::clone(&c.infer_sem))
        .unwrap_or_else(|| Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_INFER_CONCURRENCY)));
    let datagram_conn = conn.clone();
    let dg_ctx = ctx.clone();
    let dg_revoked = Arc::clone(&local_revoked);
    let dg_sdr = peer_sdr.clone();
    let (rank_slot, next_word_slot) = if let Some(ref sdr_arc) = peer_sdr {
        let rt = sdr_arc.lock().unwrap_or_else(PoisonError::into_inner);
        (Arc::clone(&rt.rank_slot), Arc::clone(&rt.next_word_slot))
    } else {
        (
            Arc::new(Mutex::new(LatestWinsSlot::default())),
            Arc::new(Mutex::new(LatestWinsSlot::default())),
        )
    };
    let datagram_fut = async move {
        let dispatch_cnip = |frame: Frame| match frame.header.kind {
            MessageKind::RankRequest => {
                if let Ok(req) = RankRequestPayload::decode(&frame.payload) {
                    enqueue_latest_wins(
                        &rank_slot,
                        frame.header,
                        req,
                        MessageKind::RankResponse,
                        &infer_sem,
                        &datagram_conn,
                        wire_mode,
                        &dg_ctx,
                        peer_fp48,
                        dg_sdr.clone(),
                        |r| score_rank_request(&r),
                        |resp| resp.encode(),
                    );
                }
            }
            MessageKind::NextWordRequest => {
                if let Ok(req) = NextWordRequestPayload::decode(&frame.payload) {
                    enqueue_latest_wins(
                        &next_word_slot,
                        frame.header,
                        req,
                        MessageKind::NextWordResponse,
                        &infer_sem,
                        &datagram_conn,
                        wire_mode,
                        &dg_ctx,
                        peer_fp48,
                        dg_sdr.clone(),
                        |r| compute_next_word_response(&r, None),
                        |resp| resp.encode(),
                    );
                }
            }
            _ => {}
        };

        match wire_mode {
            SdrWireMode::LegacyCnimeV2 => {
                while let Ok(frame) = recv_cnip_datagram(&datagram_conn).await {
                    if let Some(ref c) = dg_ctx {
                        c.touch_conn_rx(conn_id);
                        if !c.is_peer_fp_pinned(&peer_fp48) {
                            dg_revoked.store(true, Ordering::Release);
                            c.close_conn_and_relay_slot(&datagram_conn, b"peer_revoked");
                            break;
                        }
                    }
                    dispatch_cnip(frame);
                }
            }
            SdrWireMode::SdrNativeV1 => {
                while let Ok(raw) = datagram_conn.read_datagram().await {
                    if let Some(ref c) = dg_ctx {
                        c.touch_conn_rx(conn_id);
                        if !c.is_peer_fp_pinned(&peer_fp48) {
                            dg_revoked.store(true, Ordering::Release);
                            c.close_conn_and_relay_slot(&datagram_conn, b"peer_revoked");
                            break;
                        }
                    }
                    let Ok(hdr) = SdrAppFrameHeaderV1::decode(&raw) else {
                        continue;
                    };
                    match hdr.channel_kind {
                        ChannelKind::ImeBurstDatagram => {
                            if let Some(ref sdr_arc) = dg_sdr {
                                {
                                    let mut rt =
                                        sdr_arc.lock().unwrap_or_else(PoisonError::into_inner);
                                    let now_us = u64::try_from(rt.connected_at.elapsed().as_micros())
                                        .unwrap_or(u64::MAX);
                                    let _ = rt.fec_assembler.on_packet(&raw, now_us, 0);
                                }
                                if let Ok((w_hdr, inner_hdr, frame)) = decode_ime_burst_wire(&raw)
                                    && should_accept_sdr_ime_burst(
                                        sdr_arc,
                                        &w_hdr,
                                        &inner_hdr,
                                        sdr_leg_index,
                                    )
                                {
                                    dispatch_cnip(frame);
                                }
                            } else if let Ok((_, _, frame)) = decode_ime_burst_wire(&raw) {
                                dispatch_cnip(frame);
                            }
                        }
                        ChannelKind::FecParity => {
                            if let Some(ref sdr_arc) = dg_sdr {
                                let recovered = {
                                    let mut rt =
                                        sdr_arc.lock().unwrap_or_else(PoisonError::into_inner);
                                    let now_us =
                                        u64::try_from(rt.connected_at.elapsed().as_micros())
                                            .unwrap_or(u64::MAX);
                                    rt.fec_assembler
                                        .on_packet(&raw, now_us, 0)
                                        .map(|(pkts, _)| pkts)
                                        .unwrap_or_default()
                                };
                                for pkt in recovered {
                                    if let Ok((w_hdr, inner_hdr, frame)) =
                                        decode_ime_burst_wire(&pkt)
                                        && should_accept_sdr_ime_burst(
                                            sdr_arc,
                                            &w_hdr,
                                            &inner_hdr,
                                            sdr_leg_index,
                                        )
                                    {
                                        dispatch_cnip(frame);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    };

    let sync_conn = conn.clone();
    let sync_ctx = ctx.clone();
    let sync_revoked = Arc::clone(&local_revoked);
    let sync_sdr = peer_sdr.clone();
    let sync_fut = async move {
        while let Ok((send, recv)) = sync_conn.accept_bi().await {
            if let Some(ref c) = sync_ctx {
                c.touch_conn_rx(conn_id);
                if !c.is_peer_fp_pinned(&peer_fp48) {
                    sync_revoked.store(true, Ordering::Release);
                    c.close_conn_and_relay_slot(&sync_conn, b"peer_revoked");
                    break;
                }
            }
            let stream_ctx = sync_ctx.clone();
            let stream_sdr = sync_sdr.clone();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(
                    BI_STREAM_TIMEOUT,
                    handle_peer_bi_stream(
                        send,
                        recv,
                        peer_fp48,
                        wire_mode,
                        conn_id,
                        stream_ctx,
                        stream_sdr,
                    ),
                )
                .await;
            });
        }
    };

    let clip_conn = conn.clone();
    let clip_ctx = ctx;
    let clip_revoked = Arc::clone(&local_revoked);
    let clip_fut = async move {
        let Some(c) = clip_ctx else {
            let _ = clip_conn.closed().await;
            return;
        };
        let mut rx = c.clipboard_tx.subscribe();
        loop {
            tokio::select! {
                _ = clip_conn.closed() => break,
                recv = rx.recv() => match recv {
                    Ok(item) => {
                        if !c.is_peer_fp_pinned(&peer_fp48) {
                            clip_revoked.store(true, Ordering::Release);
                            c.close_conn_and_relay_slot(&clip_conn, b"peer_revoked");
                            break;
                        }
                        if !c.clipboard_state.is_enabled()
                            || c.clipboard_state.is_sensitive_field_active()
                        {
                            continue;
                        }
                        let Ok(clip_permit) = Arc::clone(&c.clip_sem).try_acquire_owned() else {
                            continue;
                        };
                        let Ok(body) = serde_json::to_string(&item) else {
                            continue;
                        };
                        drop(item);
                        let env = SyncEnvelope {
                            kind: CLIPBOARD_SYNC_KIND.to_owned(),
                            revision: 1,
                            body,
                        };
                        let push_conn = clip_conn.clone();
                        let push_trust = Arc::clone(&c.unified_trust);
                        let push_clip_state = Arc::clone(&c.clipboard_state);
                        tokio::spawn(async move {
                            let _clip_permit = clip_permit;
                            let mut env = env;
                            let _ = tokio::time::timeout(Duration::from_secs(3), async {
                                let (mut send, mut recv) = push_conn.open_bi().await.ok()?;
                                let still_pinned = push_trust
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .records
                                    .iter()
                                    .any(|r| {
                                        verify_slices_are_equal(&r.canonical_fp_sha384, &peer_fp48)
                                            .is_ok()
                                    });
                                if !still_pinned
                                    || !push_clip_state.is_enabled()
                                    || push_clip_state.is_sensitive_field_active()
                                {
                                    if !still_pinned {
                                        push_conn.close(0u32.into(), b"peer_revoked");
                                    }
                                    env.body.zeroize();
                                    return None;
                                }
                                let mut preamble_sent = false;
                                write_bi_resp_envelope(
                                    &mut send,
                                    wire_mode,
                                    ChannelKind::ClipboardBiStream,
                                    &mut preamble_sent,
                                    &env,
                                    MAX_CLIPBOARD_ENVELOPE_BYTES,
                                )
                                .await
                                .ok()?;
                                env.body.zeroize();
                                let _ = send.finish();
                                match wire_mode {
                                    SdrWireMode::LegacyCnimeV2 => {
                                        let _ = read_envelope_frame(
                                            &mut recv,
                                            MAX_PROBE_ENVELOPE_BYTES,
                                        )
                                        .await;
                                    }
                                    SdrWireMode::SdrNativeV1 => {
                                        if read_sdr_stream_preamble(&mut recv).await.is_ok() {
                                            let _ = read_sdr_control_frame(
                                                &mut recv,
                                                MAX_PROBE_ENVELOPE_BYTES,
                                            )
                                            .await;
                                        }
                                    }
                                }
                                Some(())
                            })
                            .await;
                            env.body.zeroize();
                        });
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    };

    tokio::join!(datagram_fut, sync_fut, clip_fut);
    if let Some(ref c) = exit_ctx {
        let reason = match conn.close_reason() {
            Some(P2pConnectionError::ApplicationClosed(ac)) => {
                if ac.reason.as_ref() == b"peer_revoked" {
                    "peer_revoked"
                } else if ac.reason.as_ref() == b"too_many_conns" {
                    "too_many_conns"
                } else if ac.reason.as_ref() == b"relay-pairing-forbidden" {
                    "relay_pairing_forbidden"
                } else {
                    "application_close"
                }
            }
            Some(P2pConnectionError::TimedOut) => "timed_out",
            Some(P2pConnectionError::LocallyClosed) => {
                if local_revoked.load(Ordering::Acquire) || !c.is_peer_fp_pinned(&peer_fp48) {
                    "peer_revoked"
                } else {
                    "local_close"
                }
            }
            _ => "connection_lost",
        };
        p2p_diag!(
            c.diag_logger,
            P2pDiagLevel::Info,
            "peer_disconnected",
            "peer_fp_short={} channel={} reason={}",
            peer_fp_short,
            peer_channel,
            reason
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_peer_bi_stream(
    mut send: ime_p2p_quic::P2pSendStream,
    mut recv: ime_p2p_quic::P2pRecvStream,
    peer_fp48: [u8; SHA384_BYTES],
    wire_mode: SdrWireMode,
    conn_id: u64,
    ctx: Option<HostBridgeContext>,
    _peer_sdr: Option<Arc<Mutex<PeerSdrRuntime>>>,
) {
    const MAX_INCOMING_SYNC_CHUNK_BYTES: usize = 2 * 1024 * 1024 + 64;
    const MAX_INCOMING_SYNC_CHUNK_B64_LEN: usize = MAX_INCOMING_SYNC_CHUNK_BYTES.div_ceil(3) * 4;
    const MAX_INCOMING_SYNC_TOTAL_BYTES: usize = 32 * 1024 * 1024;
    if let Some(ref c) = ctx
        && !c.is_peer_fp_pinned(&peer_fp48)
    {
        return;
    }
    let _bidi_permit = if let Some(ref c) = ctx {
        match Arc::clone(&c.bidi_sem).try_acquire_owned() {
            Ok(p) => Some(p),
            Err(_) => {
                let _ = send.reset(0u32.into());
                let _ = recv.stop(0u32.into());
                return;
            }
        }
    } else {
        None
    };

    let preamble_channel = match wire_mode {
        SdrWireMode::LegacyCnimeV2 => ChannelKind::ControlBiStream,
        SdrWireMode::SdrNativeV1 => match read_sdr_stream_preamble(&mut recv).await {
            Ok(hdr)
                if matches!(
                    hdr.channel_kind,
                    ChannelKind::ControlBiStream | ChannelKind::ClipboardBiStream
                ) =>
            {
                hdr.channel_kind
            }
            _ => return,
        },
    };
    let mut preamble_sent = false;

    let mut env = match wire_mode {
        SdrWireMode::LegacyCnimeV2 => {
            match read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await {
                Ok(e) => e,
                Err(_) => return,
            }
        }
        SdrWireMode::SdrNativeV1 => {
            match read_sdr_control_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await {
                Ok(SdrControlBiStreamFrame::Envelope(e)) => e,
                // Ignore unsolicited `EpochResponse` on client-opened streams (`R1-P1-02`):
                // epoch anchor calibration is exclusively driven by host-initiated `SEAC -> SEAR`.
                Ok(SdrControlBiStreamFrame::EpochResponse(_)) => return,
                _ => return,
            }
        }
    };
    // Re-check pin status after reading the frame before executing handlers.
    if let Some(ref c) = ctx
        && !c.is_peer_fp_pinned(&peer_fp48)
    {
        env.body.zeroize();
        return;
    }
    match env.kind.as_str() {
        SUBKEY_BIND_REQ_KIND => {
            let Some(c) = ctx.as_ref() else {
                return;
            };
            let Ok(req) = serde_json::from_str::<ImeSubkeyBindWireV1>(&env.body) else {
                return;
            };
            let Ok(proof) = req.to_proof() else {
                return;
            };
            if verify_slices_are_equal(&proof.canonical_fp_sha384, &peer_fp48).is_err() {
                return;
            }
            let supported_caps = sanitize_caps(req.supported_caps);
            let creds_store = Arc::clone(&c.env.credentials);
            let creds_lock = Arc::clone(&c.creds_lock);
            let creds_path = c.creds_path.clone();
            let unified_trust = Arc::clone(&c.unified_trust);
            let host_seed = Arc::clone(&c.host_identity_seed);
            let bind_res =
                tokio::task::spawn_blocking(move || -> Result<ImeSubkeyBindWireV1, String> {
                    let _g = creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
                    let mut blob = creds_store
                        .load(&creds_path)
                        .map_err(|e| e.to_string())?
                        .ok_or_else(|| "missing credentials".to_owned())?;
                    // Pre-check against a clone of UnifiedTrustState BEFORE disk save so we never
                    // persist an invalid/hijacked/tombstoned subkey, and NEVER mutate live
                    // `unified_trust` until `creds_store.save()` returns `Ok(())` (`190 §4.2(2)`).
                    let mut check_ut = unified_trust
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    check_ut
                        .bind_ed25519_subkey(&proof)
                        .map_err(|e| e.to_string())?;
                    let peer_idx = blob
                        .trusted_peers
                        .iter()
                        .position(|p| {
                            p.pubkey_sha384.len() == SHA384_BYTES
                                && verify_slices_are_equal(&p.pubkey_sha384, &peer_fp48).is_ok()
                        })
                        .ok_or_else(|| "peer missing in credentials".to_owned())?;
                    if blob.is_peer_revoked(
                        &blob.trusted_peers[peer_idx].device_id,
                        &blob.trusted_peers[peer_idx].pubkey_sha384,
                    ) {
                        return Err("peer revoked".to_owned());
                    }
                    let peer_entry = &mut blob.trusted_peers[peer_idx];
                    peer_entry.ed25519_pubkey = Some(proof.ed25519_pubkey);
                    if !supported_caps.is_empty() {
                        peer_entry.peer_caps = supported_caps;
                    }
                    // PERSIST BEFORE MUTATING LIVE TRUST & BEFORE SENDING ACK!
                    creds_store
                        .save(&creds_path, &blob)
                        .map_err(|e| e.to_string())?;
                    {
                        let mut live_ut = unified_trust
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        live_ut
                            .bind_ed25519_subkey(&proof)
                            .map_err(|e| e.to_string())?;
                    }
                    let host_id =
                        MlDsa87Identity::from_seed(**host_seed).map_err(|e| e.to_string())?;
                    let host_proof = host_id
                        .as_sdr_identity()
                        .build_ed25519_binding_proof()
                        .map_err(|e| e.to_string())?;
                    Ok(ImeSubkeyBindWireV1::from_proof(
                        &host_proof,
                        local_sdr_capabilities(),
                    ))
                })
                .await
                .map_err(|e| e.to_string())
                .and_then(|r| r);

            let resp_env = match bind_res {
                Ok(ack) => match serde_json::to_string(&ack) {
                    Ok(body) => SyncEnvelope {
                        kind: SUBKEY_BIND_ACK_KIND.to_owned(),
                        revision: 1,
                        body,
                    },
                    Err(_) => return,
                },
                Err(_) => SyncEnvelope {
                    kind: "sync.error.v1".to_owned(),
                    revision: 1,
                    body: r#"{"error":"subkey_bind_failed"}"#.to_owned(),
                },
            };
            if write_bi_resp_envelope(
                &mut send,
                wire_mode,
                preamble_channel,
                &mut preamble_sent,
                &resp_env,
                MAX_PAIRING_ENVELOPE_BYTES,
            )
            .await
            .is_ok()
            {
                let _ = send.finish();
            }
        }
        CAPS_HELLO_KIND => {
            let Ok(req) = serde_json::from_str::<ImeCapsHelloWireV1>(&env.body) else {
                return;
            };
            let caps = sanitize_caps(req.supported_caps);
            if let Some(ref c) = ctx
                && !caps.is_empty()
            {
                let creds_store = Arc::clone(&c.env.credentials);
                let creds_lock = Arc::clone(&c.creds_lock);
                let creds_path = c.creds_path.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    let _g = creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Ok(Some(mut blob)) = creds_store.load(&creds_path)
                        && let Some(peer) = blob.trusted_peers.iter_mut().find(|p| {
                            p.pubkey_sha384.len() == SHA384_BYTES
                                && verify_slices_are_equal(&p.pubkey_sha384, &peer_fp48).is_ok()
                        })
                        && peer.peer_caps != caps
                    {
                        peer.peer_caps = caps;
                        let _ = creds_store.save(&creds_path, &blob);
                    }
                })
                .await;
            }
            if let Ok(body) = serde_json::to_string(&ImeCapsHelloWireV1 {
                supported_caps: local_sdr_capabilities(),
            }) {
                let resp_env = SyncEnvelope {
                    kind: CAPS_HELLO_ACK_KIND.to_owned(),
                    revision: 1,
                    body,
                };
                if write_bi_resp_envelope(
                    &mut send,
                    wire_mode,
                    preamble_channel,
                    &mut preamble_sent,
                    &resp_env,
                    MAX_PROBE_ENVELOPE_BYTES,
                )
                .await
                .is_ok()
                {
                    let _ = send.finish();
                }
            }
        }
        RANK_BISTREAM_REQ_KIND => {
            let Ok(req_wire) = serde_json::from_str::<RankBiStreamPayloadV1>(&env.body) else {
                return;
            };
            let Ok(raw_cnip) = decode_strict_b64url(&req_wire.frame_b64) else {
                return;
            };
            if raw_cnip.len() < ime_ipc_protocol::HEADER_BYTES {
                return;
            }
            let Ok(hdr) =
                FrameHeader::decode_p2p_v2(&raw_cnip[..ime_ipc_protocol::HEADER_BYTES])
            else {
                return;
            };
            let payload_bytes = &raw_cnip[ime_ipc_protocol::HEADER_BYTES..];
            if usize::try_from(hdr.payload_len).ok() != Some(payload_bytes.len()) {
                return;
            }
            let infer_sem = ctx
                .as_ref()
                .map(|c| Arc::clone(&c.infer_sem))
                .unwrap_or_else(|| {
                    Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_INFER_CONCURRENCY))
                });
            let Ok(_permit) = infer_sem.acquire_owned().await else {
                return;
            };
            let reply_opt: Option<Frame> = match hdr.kind {
                MessageKind::RankRequest => {
                    let Ok(req) = RankRequestPayload::decode(payload_bytes) else {
                        return;
                    };
                    tokio::task::spawn_blocking(move || score_rank_request(&req))
                        .await
                        .ok()
                        .and_then(|resp| resp.encode().ok())
                        .and_then(|enc| {
                            Frame::new_p2p_v2(
                                MessageKind::RankResponse,
                                enc,
                                hdr.session_nonce,
                                hdr.request_id,
                                hdr.context_id,
                                hdr.generation,
                            )
                            .ok()
                        })
                }
                MessageKind::NextWordRequest => {
                    let Ok(req) = NextWordRequestPayload::decode(payload_bytes) else {
                        return;
                    };
                    tokio::task::spawn_blocking(move || compute_next_word_response(&req, None))
                        .await
                        .ok()
                        .and_then(|resp| resp.encode().ok())
                        .and_then(|enc| {
                            Frame::new_p2p_v2(
                                MessageKind::NextWordResponse,
                                enc,
                                hdr.session_nonce,
                                hdr.request_id,
                                hdr.context_id,
                                hdr.generation,
                            )
                            .ok()
                        })
                }
                _ => None,
            };
            let Some(reply_frame) = reply_opt else {
                return;
            };
            let Ok(reply_raw) = reply_frame.encode_p2p_v2() else {
                return;
            };
            if let Ok(body) = serde_json::to_string(&RankBiStreamPayloadV1 {
                frame_b64: encode_b64url(&reply_raw),
            }) {
                let resp_env = SyncEnvelope {
                    kind: RANK_BISTREAM_ACK_KIND.to_owned(),
                    revision: 1,
                    body,
                };
                if write_bi_resp_envelope(
                    &mut send,
                    wire_mode,
                    preamble_channel,
                    &mut preamble_sent,
                    &resp_env,
                    MAX_SYNC_ENVELOPE_BYTES,
                )
                .await
                .is_ok()
                {
                    let _ = send.finish();
                }
            }
        }
        PATH_PROMOTE_KIND => {
            let Ok(req) = serde_json::from_str::<PathPromoteV2>(&env.body) else {
                return;
            };
            let Ok((nonce, promote_gen)) = req.parse_and_validate() else {
                return;
            };
            let accepted = if let Some(ref c) = ctx {
                let mut promoted = c
                    .promoted_peers
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let ok = match promoted.get(&peer_fp48) {
                    Some(prev) if prev.last_instance_nonce == nonce => {
                        promote_gen > prev.last_promote_gen
                    }
                    _ => true,
                };
                if ok {
                    promoted.insert(
                        peer_fp48,
                        PromotedPeerState {
                            last_instance_nonce: nonce,
                            last_promote_gen: promote_gen,
                            promoted_conn_id: conn_id,
                        },
                    );
                }
                ok
            } else {
                true
            };
            if let Ok(body) = serde_json::to_string(&PathPromoteAckV2 {
                promote_generation: promote_gen,
                accepted,
            }) {
                let _ = write_bi_resp_envelope(
                    &mut send,
                    wire_mode,
                    preamble_channel,
                    &mut preamble_sent,
                    &SyncEnvelope {
                        kind: PATH_PROMOTE_ACK_KIND.to_owned(),
                        revision: 2,
                        body,
                    },
                    MAX_PATH_PROMOTE_ENVELOPE_BYTES,
                )
                .await;
                let _ = send.finish();
            }
        }
        SYNC_USERDATA_CHUNK_V3 | SYNC_USERDATA_DONE_V3 => {
            if let Some(ref c) = ctx
                && c.clipboard_state.is_sensitive_field_active()
            {
                let _ = write_bi_resp_envelope(
                    &mut send,
                    wire_mode,
                    preamble_channel,
                    &mut preamble_sent,
                    &SyncEnvelope {
                        kind: "sync.error.v1".to_owned(),
                        revision: 1,
                        body: r#"{"error":"busy_retry_later"}"#.to_owned(),
                    },
                    MAX_SYNC_ENVELOPE_BYTES,
                )
                .await;
                let _ = send.finish();
                return;
            }
            let crdt_permit = if let Some(ref c) = ctx {
                match Arc::clone(&c.crdt_sem).try_acquire_owned() {
                    Ok(p) => Some(p),
                    Err(_) => {
                        let _ = write_bi_resp_envelope(
                            &mut send,
                            wire_mode,
                            preamble_channel,
                            &mut preamble_sent,
                            &SyncEnvelope {
                                kind: "sync.error.v1".to_owned(),
                                revision: 1,
                                body: r#"{"error":"busy"}"#.to_owned(),
                            },
                            MAX_SYNC_ENVELOPE_BYTES,
                        )
                        .await;
                        let _ = send.finish();
                        return;
                    }
                }
            } else {
                None
            };
            let mut incoming: Vec<Vec<u8>> = Vec::new();
            let mut total_incoming_bytes: usize = 0;
            let done = if env.kind == SYNC_USERDATA_DONE_V3 {
                let Ok(done) = serde_json::from_str::<UserDataSyncDoneV3>(&env.body) else {
                    return;
                };
                done
            } else {
                let Ok(first) = serde_json::from_str::<UserDataSyncChunkV3>(&env.body) else {
                    return;
                };
                let b64 = first.chunk_b64.trim();
                if b64.len() > MAX_INCOMING_SYNC_CHUNK_B64_LEN {
                    return;
                }
                let Ok(raw) = BASE64_STD.decode(b64) else {
                    return;
                };
                if raw.len() > MAX_INCOMING_SYNC_CHUNK_BYTES {
                    return;
                }
                total_incoming_bytes = total_incoming_bytes.saturating_add(raw.len());
                if total_incoming_bytes > MAX_INCOMING_SYNC_TOTAL_BYTES {
                    return;
                }
                incoming.push(raw);
                loop {
                    let next_env = match wire_mode {
                        SdrWireMode::LegacyCnimeV2 => {
                            match read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await {
                                Ok(e) => e,
                                Err(_) => return,
                            }
                        }
                        SdrWireMode::SdrNativeV1 => {
                            match read_sdr_control_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await {
                                Ok(SdrControlBiStreamFrame::Envelope(e)) => e,
                                _ => return,
                            }
                        }
                    };
                    match next_env.kind.as_str() {
                        SYNC_USERDATA_CHUNK_V3 => {
                            if incoming.len() >= MAX_SYNC_CHUNKS_RECV {
                                return;
                            }
                            let Ok(item) =
                                serde_json::from_str::<UserDataSyncChunkV3>(&next_env.body)
                            else {
                                return;
                            };
                            let b64 = item.chunk_b64.trim();
                            if b64.len() > MAX_INCOMING_SYNC_CHUNK_B64_LEN {
                                return;
                            }
                            let Ok(raw) = BASE64_STD.decode(b64) else {
                                return;
                            };
                            if raw.len() > MAX_INCOMING_SYNC_CHUNK_BYTES {
                                return;
                            }
                            total_incoming_bytes = total_incoming_bytes.saturating_add(raw.len());
                            if total_incoming_bytes > MAX_INCOMING_SYNC_TOTAL_BYTES {
                                return;
                            }
                            incoming.push(raw);
                        }
                        SYNC_USERDATA_DONE_V3 => {
                            let Ok(done) =
                                serde_json::from_str::<UserDataSyncDoneV3>(&next_env.body)
                            else {
                                return;
                            };
                            break done;
                        }
                        _ => return,
                    }
                }
            };
            if let Some(ref c) = ctx
                && !c.is_peer_fp_pinned(&peer_fp48)
            {
                return;
            }
            if let Some(ref c) = ctx
                && c.clipboard_state.is_sensitive_field_active()
            {
                let _ = write_bi_resp_envelope(
                    &mut send,
                    wire_mode,
                    preamble_channel,
                    &mut preamble_sent,
                    &SyncEnvelope {
                        kind: "sync.error.v1".to_owned(),
                        revision: 1,
                        body: r#"{"error":"busy_retry_later"}"#.to_owned(),
                    },
                    MAX_SYNC_ENVELOPE_BYTES,
                )
                .await;
                let _ = send.finish();
                return;
            }
            if incoming.len() != done.chunk_count as usize {
                let _ = write_bi_resp_envelope(
                    &mut send,
                    wire_mode,
                    preamble_channel,
                    &mut preamble_sent,
                    &SyncEnvelope {
                        kind: "sync.error.v1".to_owned(),
                        revision: 1,
                        body: r#"{"error":"chunk_count_mismatch"}"#.to_owned(),
                    },
                    MAX_SYNC_ENVELOPE_BYTES,
                )
                .await;
                let _ = send.finish();
                return;
            }
            let req = CrdtSyncV3Request {
                incoming_chunks_v2: incoming,
                peer_since_seq: done.since_seq,
                expected_store_id_hex: done.expected_store_id_hex,
                expected_clear_epoch: done.expected_clear_epoch,
                expected_clear_all_epoch: done.expected_clear_all_epoch,
            };
            let handler = ctx.as_ref().and_then(|c| c.crdt_sync.clone());
            // Move `crdt_permit` into `spawn_blocking` so outer `BI_STREAM_TIMEOUT` cancellation
            // cannot release the global CRDT slot before the blocking sync actually finishes.
            let sync_res = match handler {
                Some(h) => tokio::task::spawn_blocking(move || {
                    let _permit = crdt_permit;
                    h(req)
                })
                .await
                .ok(),
                None => None,
            };
            match sync_res {
                Some(Ok(CrdtSyncV3Response::Ok {
                    changed,
                    digest,
                    outgoing_chunks_v2,
                    batch_max_seq,
                    has_more,
                })) => {
                    let out_count = u32::try_from(outgoing_chunks_v2.len()).unwrap_or(u32::MAX);
                    for chunk in outgoing_chunks_v2 {
                        let Ok(body) = serde_json::to_string(&UserDataSyncAckChunkV3 {
                            chunk_b64: BASE64_STD.encode(chunk),
                        }) else {
                            return;
                        };
                        if write_bi_resp_envelope(
                            &mut send,
                            wire_mode,
                            preamble_channel,
                            &mut preamble_sent,
                            &SyncEnvelope {
                                kind: SYNC_USERDATA_ACK_CHUNK_V3.to_owned(),
                                revision: 3,
                                body,
                            },
                            MAX_SYNC_ENVELOPE_BYTES,
                        )
                        .await
                        .is_err()
                        {
                            return;
                        }
                    }
                    let Ok(done_body) = serde_json::to_string(&UserDataSyncAckDoneV3 {
                        changed,
                        chunk_count: out_count,
                        store_id_hex: digest.store_id_hex,
                        clear_epoch: digest.clear_epoch,
                        clear_all_epoch: digest.clear_all_epoch,
                        batch_max_seq,
                        has_more,
                    }) else {
                        return;
                    };
                    if write_bi_resp_envelope(
                        &mut send,
                        wire_mode,
                        preamble_channel,
                        &mut preamble_sent,
                        &SyncEnvelope {
                            kind: SYNC_USERDATA_ACK_DONE_V3.to_owned(),
                            revision: 3,
                            body: done_body,
                        },
                        MAX_SYNC_ENVELOPE_BYTES,
                    )
                    .await
                    .is_ok()
                    {
                        let _ = send.finish();
                    }
                }
                Some(Ok(CrdtSyncV3Response::NeedFullSync { digest })) => {
                    let Ok(body) = serde_json::to_string(&UserDataSyncNeedFullV3 {
                        store_id_hex: digest.store_id_hex,
                        clear_epoch: digest.clear_epoch,
                        clear_all_epoch: digest.clear_all_epoch,
                    }) else {
                        return;
                    };
                    if write_bi_resp_envelope(
                        &mut send,
                        wire_mode,
                        preamble_channel,
                        &mut preamble_sent,
                        &SyncEnvelope {
                            kind: SYNC_USERDATA_NEED_FULL_V3.to_owned(),
                            revision: 3,
                            body,
                        },
                        MAX_SYNC_ENVELOPE_BYTES,
                    )
                    .await
                    .is_ok()
                    {
                        let _ = send.finish();
                    }
                }
                _ => {
                    let _ = write_bi_resp_envelope(
                        &mut send,
                        wire_mode,
                        preamble_channel,
                        &mut preamble_sent,
                        &SyncEnvelope {
                            kind: "sync.error.v1".to_owned(),
                            revision: 1,
                            body: r#"{"error":"crdt_sync_unavailable"}"#.to_owned(),
                        },
                        MAX_SYNC_ENVELOPE_BYTES,
                    )
                    .await;
                    let _ = send.finish();
                }
            }
        }
        "sync.lua.propose.v1" => {
            let Ok(req) = serde_json::from_str::<LuaProposeReq>(&env.body) else {
                return;
            };
            let valid = if req.script.trim().is_empty() || req.script.len() > MAX_LUA_PROPOSAL_BYTES
            {
                false
            } else {
                let lua_permit = if let Some(ref c) = ctx {
                    match Arc::clone(&c.lua_validate_sem).try_acquire_owned() {
                        Ok(p) => Some(p),
                        Err(_) => {
                            let busy_env = SyncEnvelope {
                                kind: "sync.error.v1".to_owned(),
                                revision: 1,
                                body: r#"{"error":"busy"}"#.to_owned(),
                            };
                            if write_bi_resp_envelope(
                                &mut send,
                                wire_mode,
                                preamble_channel,
                                &mut preamble_sent,
                                &busy_env,
                                MAX_SYNC_ENVELOPE_BYTES,
                            )
                            .await
                            .is_ok()
                            {
                                let _ = send.finish();
                            }
                            return;
                        }
                    }
                } else {
                    None
                };
                let script_check = req.script.clone();
                tokio::task::spawn_blocking(move || {
                    let _permit = lua_permit;
                    validate_lua_proposal(&script_check).is_ok()
                })
                .await
                .unwrap_or(false)
            };
            if let Some(ref c) = ctx
                && !c.is_peer_fp_pinned(&peer_fp48)
            {
                return;
            }
            let resp_env = if valid {
                let from_name = ctx
                    .as_ref()
                    .and_then(|c| c.peer_device_name(&peer_fp48))
                    .or_else(|| sanitize_device_name(&req.from_device_name).ok())
                    .unwrap_or_else(|| "手机".to_owned());
                let sha384_hex = encode_hex(&sha384_bytes(req.script.as_bytes()));
                if let Some(ref c) = ctx {
                    let mut slot = c
                        .pending_lua
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    *slot = Some(PendingLuaView {
                        from_device_name: from_name,
                        sha384_hex,
                        script: req.script,
                    });
                }
                SyncEnvelope {
                    kind: "sync.lua.queued.v1".to_owned(),
                    revision: 1,
                    body: r#"{"queued":true}"#.to_owned(),
                }
            } else {
                SyncEnvelope {
                    kind: "sync.error.v1".to_owned(),
                    revision: 1,
                    body: r#"{"error":"invalid_lua_script"}"#.to_owned(),
                }
            };
            if write_bi_resp_envelope(
                &mut send,
                wire_mode,
                preamble_channel,
                &mut preamble_sent,
                &resp_env,
                MAX_SYNC_ENVELOPE_BYTES,
            )
            .await
            .is_ok()
            {
                let _ = send.finish();
            }
        }
        PROBE_PING_KIND => {
            let Ok(ping) = serde_json::from_str::<ProbePingV1>(&env.body) else {
                return;
            };
            let device_name = ctx
                .as_ref()
                .map(|c| c.pc_device_name.clone())
                .unwrap_or_else(|| "Desktop".to_owned());
            let pong = ProbePongV1 {
                client_ts_us: ping.client_ts_us,
                device_name,
                infer_benchmark_ms: HOST_COMPUTE_TELEMETRY.infer_benchmark_ms(),
                on_ac_power: ctx.as_ref().is_none_or(|c| c.env.probe.is_on_ac_power()),
                has_neural: HOST_COMPUTE_TELEMETRY.has_neural_active(),
                clipboard_sync_enabled: ctx
                    .as_ref()
                    .is_some_and(|c| c.clipboard_state.is_enabled()),
                max_rank_candidate_chars: Some(
                    u8::try_from(ime_ipc_protocol::MAX_RANK_CANDIDATE_CHARS).unwrap_or(12),
                ),
            };
            let Ok(body) = serde_json::to_string(&pong) else {
                return;
            };
            let resp_env = SyncEnvelope {
                kind: PROBE_PONG_KIND.to_owned(),
                revision: 1,
                body,
            };
            if write_bi_resp_envelope(
                &mut send,
                wire_mode,
                preamble_channel,
                &mut preamble_sent,
                &resp_env,
                MAX_PROBE_ENVELOPE_BYTES,
            )
            .await
            .is_ok()
            {
                let _ = send.finish();
            }
        }
        CLIPBOARD_SYNC_KIND => {
            let Some(c) = ctx.as_ref().filter(|c| c.clipboard_state.is_enabled()) else {
                env.body.zeroize();
                let resp_env = SyncEnvelope {
                    kind: CLIPBOARD_DISABLED_KIND.to_owned(),
                    revision: 1,
                    body: serde_json::to_string(&ClipboardSyncAckV1 { accepted: false })
                        .unwrap_or_else(|_| r#"{"accepted":false}"#.to_owned()),
                };
                if write_bi_resp_envelope(
                    &mut send,
                    wire_mode,
                    preamble_channel,
                    &mut preamble_sent,
                    &resp_env,
                    MAX_PROBE_ENVELOPE_BYTES,
                )
                .await
                .is_ok()
                {
                    let _ = send.finish();
                }
                return;
            };
            if c.clipboard_state.is_sensitive_field_active() {
                env.body.zeroize();
                let resp_env = SyncEnvelope {
                    kind: "sync.error.v1".to_owned(),
                    revision: 1,
                    body: r#"{"error":"busy_retry_later"}"#.to_owned(),
                };
                if write_bi_resp_envelope(
                    &mut send,
                    wire_mode,
                    preamble_channel,
                    &mut preamble_sent,
                    &resp_env,
                    MAX_PROBE_ENVELOPE_BYTES,
                )
                .await
                .is_ok()
                {
                    let _ = send.finish();
                }
                return;
            }
            let parsed = serde_json::from_str::<ClipboardSyncItemV1>(&env.body)
                .ok()
                .filter(|item| item.validate().is_ok());
            env.body.zeroize();
            let resp_env = if let Some(mut item) = parsed {
                let adapter = Arc::clone(&c.env.clipboard);
                let state = Arc::clone(&c.clipboard_state);
                let text = Zeroizing::new(std::mem::take(&mut item.text));
                let sha = Zeroizing::new(std::mem::take(&mut item.sha384_hex));
                let write_res = tokio::task::spawn_blocking(move || {
                    adapter.write_remote_text(&state, &text, &sha)
                })
                .await
                .ok();
                match write_res {
                    Some(Ok(())) => SyncEnvelope {
                        kind: CLIPBOARD_ACK_KIND.to_owned(),
                        revision: 1,
                        body: r#"{"accepted":true}"#.to_owned(),
                    },
                    Some(Err(err)) if err.kind() == io::ErrorKind::WouldBlock => SyncEnvelope {
                        kind: "sync.error.v1".to_owned(),
                        revision: 1,
                        body: r#"{"error":"busy_retry_later"}"#.to_owned(),
                    },
                    _ => SyncEnvelope {
                        kind: "sync.error.v1".to_owned(),
                        revision: 1,
                        body: r#"{"error":"clipboard_write_failed"}"#.to_owned(),
                    },
                }
            } else {
                SyncEnvelope {
                    kind: "sync.error.v1".to_owned(),
                    revision: 1,
                    body: r#"{"error":"invalid_clipboard_item"}"#.to_owned(),
                }
            };
            if write_bi_resp_envelope(
                &mut send,
                wire_mode,
                preamble_channel,
                &mut preamble_sent,
                &resp_env,
                MAX_PROBE_ENVELOPE_BYTES,
            )
            .await
            .is_ok()
            {
                let _ = send.finish();
            }
        }
        CLIPBOARD_LATEST_KIND => {
            let Some(c) = ctx.as_ref().filter(|c| c.clipboard_state.is_enabled()) else {
                env.body.zeroize();
                let resp_env = SyncEnvelope {
                    kind: CLIPBOARD_DISABLED_KIND.to_owned(),
                    revision: 1,
                    body: r#"{"accepted":false}"#.to_owned(),
                };
                if write_bi_resp_envelope(
                    &mut send,
                    wire_mode,
                    preamble_channel,
                    &mut preamble_sent,
                    &resp_env,
                    MAX_PROBE_ENVELOPE_BYTES,
                )
                .await
                .is_ok()
                {
                    let _ = send.finish();
                }
                return;
            };
            let req = serde_json::from_str::<ClipboardSyncLatestReqV1>(&env.body).unwrap_or(
                ClipboardSyncLatestReqV1 {
                    last_seen_sha384_hex: String::new(),
                },
            );
            let mut resp_env = match c
                .clipboard_state
                .latest_within_ttl(&req.last_seen_sha384_hex)
            {
                Some(item) => match serde_json::to_string(&item) {
                    Ok(body) => SyncEnvelope {
                        kind: CLIPBOARD_SYNC_KIND.to_owned(),
                        revision: 1,
                        body,
                    },
                    Err(_) => SyncEnvelope {
                        kind: CLIPBOARD_EMPTY_KIND.to_owned(),
                        revision: 1,
                        body: "{}".to_owned(),
                    },
                },
                None => SyncEnvelope {
                    kind: CLIPBOARD_EMPTY_KIND.to_owned(),
                    revision: 1,
                    body: "{}".to_owned(),
                },
            };
            if write_bi_resp_envelope(
                &mut send,
                wire_mode,
                preamble_channel,
                &mut preamble_sent,
                &resp_env,
                MAX_CLIPBOARD_ENVELOPE_BYTES,
            )
            .await
            .is_ok()
            {
                let _ = send.finish();
            }
            resp_env.body.zeroize();
        }
        _ => {}
    }
}

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

fn sync_lan_responder_from_blob(ctx: &HostBridgeContext, blob: &DeviceCredentialsBlob) {
    let mut state = ctx
        .lan_responder_state
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    state.lan_discovery_key = blob.lan_discovery_key;
    state.self_device_id = blob.device_id;
}

fn hub_peer_summaries_from_creds(blob: &DeviceCredentialsBlob) -> Vec<HubPeerSummaryView> {
    let empty = HashSet::new();
    hub_peer_summaries_from_creds_with_online(blob, &empty, &[])
}

fn hub_peer_summaries_from_creds_with_online(
    blob: &DeviceCredentialsBlob,
    connected_fps: &HashSet<[u8; SHA384_BYTES]>,
    runtime_peers: &[HubPeerSummaryView],
) -> Vec<HubPeerSummaryView> {
    blob.trusted_peers
        .iter()
        .filter(|p| {
            p.device_id != blob.device_id
                && p.validate().is_ok()
                && !blob.is_peer_revoked(&p.device_id, &p.pubkey_sha384)
        })
        .map(|p| {
            let id_hex = format_uuid(&p.device_id);
            let is_connected = <[u8; SHA384_BYTES]>::try_from(p.pubkey_sha384.as_slice())
                .is_ok_and(|fp| connected_fps.contains(&fp));
            let rt_peer = runtime_peers.iter().find(|rp| rp.device_id_hex == id_hex);
            HubPeerSummaryView {
                device_id_hex: id_hex,
                device_name: p.device_name.clone(),
                platform: platform_label(p.platform).to_owned(),
                online: is_connected || rt_peer.is_some_and(|rp| rp.online),
                can_serve_compute: p.can_serve_compute,
                stun_ipv4: rt_peer.and_then(|rp| rp.stun_ipv4.clone()),
            }
        })
        .collect()
}

fn build_signal_auth_from_blob(
    blob: &DeviceCredentialsBlob,
    keys: &ClientKeySet,
) -> Option<SignalAuthState> {
    blob.device_token?;
    let passport = blob.passport.as_ref().filter(|p| !p.trim().is_empty())?;
    let allow_dev = is_dev_loopback_hub_url(&blob.hub_base_url);
    let relay_map = load_active_relay_map(blob, keys, allow_dev).ok()?;
    Some(SignalAuthState {
        passport: Zeroizing::new(passport.clone()),
        relay_map,
        allow_dev,
    })
}

async fn resolve_host_stun_addrs(node: &RelayMapNode, allow_dev: bool) -> Vec<SocketAddr> {
    if let Ok(raw) = std::env::var("CNIME_STUN_PROBE_ADDR") {
        let hosts: Vec<String> = raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .collect();
        if !hosts.is_empty() {
            return resolve_stun_addrs_v4_only(&hosts).await;
        }
    }
    if !node.stun_addrs.is_empty() {
        return resolve_stun_addrs_v4_only(&node.stun_addrs).await;
    }
    if allow_dev {
        return Vec::new();
    }
    let defaults: Vec<String> = DEFAULT_STUN_PROBE_HOSTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    resolve_stun_addrs_v4_only(&defaults).await
}

async fn probe_host_dual_ipv4_nat(
    ctx: &HostBridgeContext,
    node: &RelayMapNode,
    allow_dev: bool,
) -> (Option<String>, NatType) {
    let (public_ipv4, nat_type) = {
        let stun_addrs = resolve_host_stun_addrs(node, allow_dev).await;
        let mux_opt = if stun_addrs.is_empty() {
            None
        } else {
            ctx.stun_mux_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        };
        if let Some(mux) = mux_opt {
            let res = mux
                .probe_dual_ipv4_nat(&stun_addrs, Duration::from_millis(DUAL_STUN_TOTAL_TIMEOUT_MS))
                .await;
            (res.public_ipv4.map(|a| a.to_string()), res.nat_type)
        } else {
            (None, NatType::Unknown)
        }
    };
    let transition = {
        let mut slot = ctx
            .last_stun_nat
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let prev = *slot;
        if prev != Some(nat_type) {
            *slot = Some(nat_type);
            Some(prev)
        } else {
            None
        }
    };
    if let Some(prev_nat) = transition {
        p2p_diag!(
            ctx.diag_logger,
            P2pDiagLevel::Info,
            "stun_nat_changed",
            "node_id={} prev={} next={} has_public_v4={}",
            sanitize_diag_token(&node.id),
            prev_nat.map_or("none", NatType::as_str),
            nat_type.as_str(),
            public_ipv4.is_some()
        );
    }
    (public_ipv4, nat_type)
}

fn collect_local_ips_for_socket(listen_addr: SocketAddr, is_dual_stack: bool) -> Vec<IpAddr> {
    let allow_v4 = listen_addr.is_ipv4() || is_dual_stack;
    let allow_v6 = listen_addr.is_ipv6();
    let mut ips = Vec::new();

    // Multi-NIC enumeration via `if-addrs`: Tier A physical WLAN/Ethernet -> Tier B strictly
    // TUN-confirmed Overlay (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`) -> Global IPv6, excluding
    // Docker/WSL/Hyper-V bridges, loopback, APIPA, link-local, `198.18.0.0/15`, and non-TUN CGNAT.
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        let mut by_name: HashMap<String, Vec<IpAddr>> = HashMap::new();
        for iface in ifaces {
            let ip = iface.ip();
            by_name.entry(iface.name).or_default().push(ip);
        }
        let descs: Vec<LocalNicDescriptor> = by_name
            .into_iter()
            .map(|(name, addrs)| LocalNicDescriptor {
                is_vpn_or_tun: is_tun_vpn_interface_name(&name),
                name,
                addrs,
            })
            .collect();
        let filtered = filter_and_rank_local_interfaces(&descs);
        if allow_v4 {
            for v4 in filtered.lan_v4.into_iter().take(4) {
                ips.push(IpAddr::V4(v4));
            }
            for v4 in filtered.overlay_v4.into_iter().take(2) {
                if !ips.contains(&IpAddr::V4(v4)) {
                    ips.push(IpAddr::V4(v4));
                }
            }
        }
        if allow_v6 {
            for v6 in filtered.overlay_v6.into_iter().take(2) {
                ips.push(IpAddr::V6(v6));
            }
            for v6 in filtered.global_v6.into_iter().take(4) {
                if !ips.contains(&IpAddr::V6(v6)) {
                    ips.push(IpAddr::V6(v6));
                }
            }
        }
    }

    if !ips.is_empty() {
        return ips;
    }

    // Fallback default-route probe if interface enumeration returned empty.
    if allow_v4 {
        let v4 = resolve_pairing_addr(SocketAddr::from((Ipv4Addr::UNSPECIFIED, listen_addr.port())));
        if v4.is_ipv4()
            && !v4.ip().is_loopback()
            && !v4.ip().is_unspecified()
            && !is_virtual_relay_ip(v4.ip())
        {
            ips.push(v4.ip());
        }
    }
    if allow_v6 {
        let v6 = resolve_pairing_addr(SocketAddr::from((Ipv6Addr::UNSPECIFIED, listen_addr.port())));
        if let IpAddr::V6(addr6) = v6.ip() {
            let is_ula = (addr6.segments()[0] & 0xfe00) == 0xfc00;
            let is_ll = (addr6.segments()[0] & 0xffc0) == 0xfe80;
            if !addr6.is_loopback()
                && !addr6.is_unspecified()
                && !is_ula
                && !is_ll
                && !is_virtual_relay_ip(IpAddr::V6(addr6))
            {
                ips.push(IpAddr::V6(addr6));
            }
        }
    }
    ips
}

fn collect_local_addrs_for_socket(
    listen_addr: SocketAddr,
    is_dual_stack: bool,
) -> (Vec<String>, Vec<String>) {
    let port = listen_addr.port();
    let mut lan = Vec::new();
    let mut ipv6 = Vec::new();
    for ip in collect_local_ips_for_socket(listen_addr, is_dual_stack) {
        let sa = SocketAddr::new(ip, port).to_string();
        if ip.is_ipv4() {
            lan.push(sa);
        } else {
            ipv6.push(sa);
        }
    }
    (lan, ipv6)
}

/// Rebuilds `unified_trust`, `trust_state.pinned_pubkeys`, and `peer_names` atomically from `cur`
/// while caller holds `creds_lock`. Returns every `canonical_fp_sha384` removed so the caller can
/// disconnect them after releasing trust locks (`190 §4.2(4)`).
fn sync_trust_state_from_creds(
    ctx: &HostBridgeContext,
    cur: &DeviceCredentialsBlob,
    extra_evicted: &[[u8; SHA384_BYTES]],
    accepted_names: &[([u8; SHA384_BYTES], String)],
) -> Vec<[u8; SHA384_BYTES]> {
    let rebuilt_ut = cur.build_unified_trust_state();
    let new_fps: Vec<[u8; SHA384_BYTES]> = rebuilt_ut
        .records
        .iter()
        .map(|r| r.canonical_fp_sha384)
        .collect();
    let new_pinned_pks: Vec<[u8; MLDSA87_PUBKEY_BYTES]> = rebuilt_ut
        .records
        .iter()
        .map(|r| r.mldsa87_pubkey)
        .collect();
    let mut to_disconnect: Vec<[u8; SHA384_BYTES]> = Vec::new();
    {
        let mut ut = ctx
            .unified_trust
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for old_rec in &ut.records {
            if !new_fps.iter().any(|fp| fp == &old_rec.canonical_fp_sha384)
                && !to_disconnect
                    .iter()
                    .any(|fp| fp == &old_rec.canonical_fp_sha384)
            {
                to_disconnect.push(old_rec.canonical_fp_sha384);
            }
        }
        let active_pairing = ut.active_pairing.clone();
        ut.records = rebuilt_ut.records;
        for (ed_pk, owner_fp) in rebuilt_ut.revoked_ed25519_tombstones {
            ut.revoked_ed25519_tombstones.insert(ed_pk, owner_fp);
        }
        ut.active_pairing = active_pairing;
    }
    {
        let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
        trust.pinned_pubkeys = new_pinned_pks;
    }
    for fp in extra_evicted {
        if !new_fps.iter().any(|f| f == fp) && !to_disconnect.iter().any(|f| f == fp) {
            to_disconnect.push(*fp);
        }
    }
    if !to_disconnect.is_empty() {
        ctx.revocation_epoch.fetch_add(1, Ordering::AcqRel);
    }
    {
        let mut names = ctx.peer_names.lock().unwrap_or_else(PoisonError::into_inner);
        names.retain(|(fp, _)| new_fps.iter().any(|p| p == fp));
        for peer in &cur.trusted_peers {
            if let Ok(fp) = <[u8; SHA384_BYTES]>::try_from(peer.pubkey_sha384.as_slice())
                && new_fps.iter().any(|p| p == &fp)
            {
                if let Some((_, slot)) = names.iter_mut().find(|(k, _)| k == &fp) {
                    if !peer.device_name.is_empty() {
                        *slot = peer.device_name.clone();
                    }
                } else {
                    names.push((fp, peer.device_name.clone()));
                }
            }
        }
        for (fp, name) in accepted_names {
            if new_fps.iter().any(|p| p == fp) {
                if let Some((_, slot)) = names.iter_mut().find(|(k, _)| k == fp) {
                    *slot = name.clone();
                } else {
                    names.push((*fp, name.clone()));
                }
            }
        }
    }
    to_disconnect
}

fn normalize_virtual_addr(addr: SocketAddr) -> SocketAddr {
    match addr.ip() {
        IpAddr::V6(v6) => v6
            .to_ipv4_mapped()
            .map_or(addr, |v4| SocketAddr::new(IpAddr::V4(v4), addr.port())),
        IpAddr::V4(_) => addr,
    }
}

fn hub_token_matches(
    actual: Option<&[u8; DEVICE_TOKEN_BYTES]>,
    expected: &[u8; DEVICE_TOKEN_BYTES],
) -> bool {
    actual.is_some_and(|tok| verify_slices_are_equal(tok, expected).is_ok())
}

fn revoke_hub_token_and_hub_peers(ctx: &HostBridgeContext, failed_token: &[u8; DEVICE_TOKEN_BYTES]) {
    let to_disconnect = {
        let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let Ok(Some(mut cur)) = ctx.env.credentials.load(&ctx.creds_path) else {
            return;
        };
        if !hub_token_matches(cur.device_token.as_ref(), failed_token) {
            return;
        }
        let mut evicted = Vec::new();
        for t in &cur.trusted_peers {
            if t.hub_only
                && let Ok(fp48) = <[u8; SHA384_BYTES]>::try_from(t.pubkey_sha384.as_slice())
            {
                evicted.push(fp48);
            }
        }
        cur.clear_hub_account_state();
        let _ = ctx.env.credentials.save(&ctx.creds_path, &cur);
        *ctx.sdr_relay_map_v3_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        sync_lan_responder_from_blob(ctx, &cur);
        if let Some(ref link_state) = ctx.hub_link_state {
            let mut g = link_state.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(*g, HubLinkUiState::Linked) {
                *g = HubLinkUiState::Idle;
            }
        }
        sync_trust_state_from_creds(ctx, &cur, &evicted, &[])
    };
    let _ = ctx.signal_auth_tx.send(None);
    ctx.cancel_all_relays();
    for fp in &to_disconnect {
        ctx.disconnect_peer_fp48(fp);
    }
    *ctx.hub_runtime
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = HubRuntimeSnapshot::default();
}

/// Verifies a ClientKey-signed `RevocationProof` from `/signal` (`peer_revoked` / `user_revoked`)
/// against `ctx.client_keys` + local paired `user_id`, rejecting forged/cross-UID proofs without
/// touching local state. On valid proof, immediately evicts the peer (or self), cancels relays,
/// and terminates active direct P2P QUIC connections.
fn handle_signed_revocation_proof(ctx: &HostBridgeContext, env: &SignedEnvelope) -> bool {
    let local_uid = {
        let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
        ctx.env
            .credentials
            .load(&ctx.creds_path)
            .ok()
            .flatten()
            .filter(|b| b.device_token.is_some())
            .and_then(|b| b.user_id)
            .filter(|u| *u != [0_u8; 16])
    };
    let Some(local_uid) = local_uid else {
        return false;
    };
    let Ok(proof) = verify_revocation_proof(env, &ctx.client_keys, Some(local_uid)) else {
        return false;
    };
    let (self_revoked, revoked_device_id, to_disconnect) = {
        let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
        let Ok(Some(mut cur)) = ctx.env.credentials.load(&ctx.creds_path) else {
            return false;
        };
        if cur.device_token.is_none() || cur.user_id != Some(local_uid) {
            return false;
        }
        let Ok(outcome) = apply_verified_revocation_proof(&mut cur, &proof) else {
            return false;
        };
        let _ = ctx.env.credentials.save(&ctx.creds_path, &cur);
        sync_lan_responder_from_blob(ctx, &cur);
        let peers_summary = hub_peer_summaries_from_creds(&cur);
        match outcome {
            ApplyPeerDirOutcome::SelfRevoked { evicted_pubkeys, .. } => {
                if let Some(ref link_state) = ctx.hub_link_state {
                    let mut g = link_state.lock().unwrap_or_else(PoisonError::into_inner);
                    if matches!(*g, HubLinkUiState::Linked) {
                        *g = HubLinkUiState::Idle;
                    }
                }
                let evicted_fps: Vec<[u8; SHA384_BYTES]> =
                    evicted_pubkeys.iter().map(|pk| sha384_bytes(pk)).collect();
                let disc = sync_trust_state_from_creds(ctx, &cur, &evicted_fps, &[]);
                (true, None, disc)
            }
            ApplyPeerDirOutcome::Applied { evicted_pubkeys, .. } => {
                ctx.hub_runtime
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .peers = peers_summary;
                let evicted_fps: Vec<[u8; SHA384_BYTES]> =
                    evicted_pubkeys.iter().map(|pk| sha384_bytes(pk)).collect();
                let disc = sync_trust_state_from_creds(ctx, &cur, &evicted_fps, &[]);
                let dev_id = match proof.kind {
                    ime_p2p_quic::RevocationProofKind::DeviceRevoke { device_id } => Some(device_id),
                    ime_p2p_quic::RevocationProofKind::UserRevoke { .. } => None,
                };
                (false, dev_id, disc)
            }
        }
    };
    if self_revoked {
        let _ = ctx.signal_auth_tx.send(None);
        ctx.cancel_all_relays();
        *ctx.hub_runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = HubRuntimeSnapshot::default();
    } else if let Some(dev_id) = revoked_device_id {
        ctx.cancel_relays_for_device(&dev_id);
        // `imehub` rotates `lan_discovery_key` and bumps `dir_seq` on every device revocation;
        // trigger an immediate Passport/PeerDirectory refresh so L0 LAN discovery rotates off
        // the revoked device's key without waiting up to 24h.
        ctx.request_passport_refresh(false);
    }
    for fp in &to_disconnect {
        ctx.disconnect_peer_fp48(fp);
    }
    true
}

fn allowed_punch_device_ids(blob: &DeviceCredentialsBlob) -> HashSet<[u8; 16]> {
    blob.trusted_peers
        .iter()
        .filter(|p| p.validate().is_ok() && !blob.is_peer_revoked(&p.device_id, &p.pubkey_sha384))
        .map(|p| p.device_id)
        .collect()
}

fn allowed_relay_peers(
    blob: &DeviceCredentialsBlob,
) -> HashMap<[u8; 16], [u8; SHA384_BYTES]> {
    blob.trusted_peers
        .iter()
        .filter_map(|p| {
            if p.validate().is_err() || blob.is_peer_revoked(&p.device_id, &p.pubkey_sha384) {
                return None;
            }
            let fp48 = <[u8; SHA384_BYTES]>::try_from(p.pubkey_sha384.as_slice()).ok()?;
            Some((p.device_id, fp48))
        })
        .collect()
}

fn has_matching_linked_passport(ctx: &HostBridgeContext, passport: &str) -> bool {
    let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
    ctx.env
        .credentials
        .load(&ctx.creds_path)
        .ok()
        .flatten()
        .is_some_and(|b| {
            b.device_token.is_some()
                && b.passport
                    .as_deref()
                    .is_some_and(|cur| verify_slices_are_equal(cur.as_bytes(), passport.as_bytes()).is_ok())
        })
}

fn is_allowed_punch_target_with_policy(addr: SocketAddr, allow_test_local: bool) -> bool {
    if addr.port() == 0 {
        return false;
    }
    if !allow_test_local && addr.port() < 1024 {
        return false;
    }
    let ip = addr.ip();
    if ip.is_unspecified() || ip.is_multicast() || is_virtual_relay_ip(ip) {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_broadcast()
                || v4.is_link_local()
                || (!allow_test_local && v4.is_loopback())
            {
                return false;
            }
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_allowed_punch_target_with_policy(
                    SocketAddr::new(IpAddr::V4(v4), addr.port()),
                    allow_test_local,
                );
            }
            if !allow_test_local && v6.is_loopback() {
                return false;
            }
        }
    }
    true
}

fn filter_punch_targets(
    signals: &[PunchSignal],
    allowed_ids: &HashSet<[u8; 16]>,
    allow_test_local: bool,
) -> Vec<SocketAddr> {
    let mut targets = Vec::new();
    for sig in signals {
        let Ok(from_id) = parse_uuid_bytes(sig.from_device_id.trim()) else {
            continue;
        };
        if !allowed_ids.contains(&from_id) {
            continue;
        }
        let stun_iter = (!sig.stun_ipv4.trim().is_empty()).then_some(sig.stun_ipv4.as_str());
        for raw in stun_iter
            .into_iter()
            .chain(sig.lan_addrs.iter().map(String::as_str))
            .chain(sig.ipv6_addrs.iter().map(String::as_str))
        {
            if targets.len() >= 16 {
                break;
            }
            if let Ok(addr) = raw.trim().parse::<SocketAddr>()
                && is_allowed_punch_target_with_policy(addr, allow_test_local)
                && !targets.contains(&addr)
            {
                targets.push(addr);
            }
        }
    }
    targets
}

fn apply_punch_signal_v3(
    sig: &PunchSignal,
    allowed_ids: &HashSet<[u8; 16]>,
    lan_discovery_key: Option<[u8; LAN_DISCOVERY_KEY_BYTES]>,
    self_device_id: [u8; 16],
    stun_mux_slot: &Arc<Mutex<Option<P2pStunMuxHandle>>>,
    rt_handle: &tokio::runtime::Handle,
) -> (bool, usize) {
    if allowed_ids.is_empty() {
        return (false, 0);
    }
    let Ok(from_id) = parse_uuid_bytes(sig.from_device_id.trim()) else {
        return (false, 0);
    };
    if !allowed_ids.contains(&from_id) {
        return (false, 0);
    }
    let Some(key) = lan_discovery_key else {
        return (true, 0);
    };
    let Some(mux) = stun_mux_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
    else {
        return (true, 0);
    };
    let targets: Vec<SocketAddr> =
        filter_punch_targets(std::slice::from_ref(sig), allowed_ids, cfg!(test))
            .into_iter()
            .filter(|addr| mux.supports_target(*addr))
            .collect();
    let sent_targets = targets.len();
    if targets.is_empty() {
        return (true, 0);
    }
    rt_handle.spawn(async move {
        let key_z = Zeroizing::new(key);
        mux.send_punch_burst_v3(&targets, &key_z, &self_device_id, &from_id)
            .await;
    });
    (true, sent_targets)
}

struct HubWorkerAliveGuard(Arc<(Mutex<usize>, Condvar)>);

impl HubWorkerAliveGuard {
    fn enter(state: &Arc<(Mutex<usize>, Condvar)>) -> Self {
        let (lock, _) = &**state;
        let mut count = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *count = count.saturating_add(1);
        Self(Arc::clone(state))
    }
}

impl Drop for HubWorkerAliveGuard {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        let mut count = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *count = count.saturating_sub(1);
        if *count == 0 {
            cvar.notify_all();
        }
    }
}

async fn wait_watch_true(rx: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if *rx.borrow() {
            return;
        }
        if rx.changed().await.is_err() {
            return;
        }
    }
}

async fn wait_epoch_changed(epoch_rx: &mut tokio::sync::watch::Receiver<u64>, start_epoch: u64) {
    loop {
        if *epoch_rx.borrow() != start_epoch {
            return;
        }
        if epoch_rx.changed().await.is_err() {
            return;
        }
    }
}

async fn wait_relay_cancelled(
    session_cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    epoch_rx: &mut tokio::sync::watch::Receiver<u64>,
    start_epoch: u64,
    slot_closed_rx: &mut tokio::sync::watch::Receiver<bool>,
) {
    tokio::select! {
        _ = wait_watch_true(session_cancel_rx) => {}
        _ = wait_epoch_changed(epoch_rx, start_epoch) => {}
        _ = wait_watch_true(slot_closed_rx) => {}
    }
}

fn is_v3_relay_map_fresh(map: &VerifiedSdrRelayMapV3, now_unix: i64) -> bool {
    map.expires_at > now_unix.saturating_sub(CLOCK_SKEW_TOLERANCE_SECS)
}

async fn resolve_callee_v3_target_with_refetch(
    ctx: &HostBridgeContext,
    relay_id: &str,
    udp_addr: &str,
    obf_key_b64: &str,
    passport: &str,
    allow_dev: bool,
) -> Option<(SocketAddr, [u8; 32])> {
    let now_unix = now_unix_secs();
    let cached_map = {
        let mut cache = ctx
            .sdr_relay_map_v3_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match cache.as_ref() {
            Some((_, m)) if is_v3_relay_map_fresh(m, now_unix) => Some(m.clone()),
            Some(_) => {
                // Evict expired `VerifiedSdrRelayMapV3` cache (`R1-P0-02`) to trigger rate-limited re-fetch.
                *cache = None;
                None
            }
            None => None,
        }
    };
    if let Some(ref map) = cached_map
        && let Ok(res) = map
            .resolve_relay_udp_v3_target_async(relay_id, udp_addr, obf_key_b64, allow_dev)
            .await
    {
        return Some(res);
    }
    // Rate-limited single re-fetch (`>= 30s` gap) on missing/stale `SdrRelayMapV3` (`190 §6.4(1)`).
    let may_refetch = {
        let mut last = ctx
            .last_v3_refetch_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let ok = last.is_none_or(|t| t.elapsed() >= V3_RELAY_MAP_REFETCH_MIN_GAP);
        if ok {
            *last = Some(Instant::now());
        }
        ok
    };
    if !may_refetch {
        return None;
    }
    let refetch_ctx = ctx.clone();
    let passport_owned = Zeroizing::new(passport.to_owned());
    let fetched = tokio::task::spawn_blocking(move || -> Option<VerifiedSdrRelayMapV3> {
        let (hub_url, allow_dev_hub) = {
            let _g = refetch_ctx
                .creds_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let blob = refetch_ctx
                .env
                .credentials
                .load(&refetch_ctx.creds_path)
                .ok()
                .flatten()?;
            let dev = is_dev_loopback_hub_url(&blob.hub_base_url);
            (blob.hub_base_url.clone(), dev)
        };
        let client = HubClient::new(&hub_url).ok()?;
        let (v3_map, v3_raw) = client
            .fetch_sdr_relay_map_v3(passport_owned.as_str(), &refetch_ctx.client_keys, allow_dev_hub)
            .ok()?;
        if !is_v3_relay_map_fresh(&v3_map, now_unix_secs()) {
            return None;
        }
        // Anti-rollback & anti-equivocation enforcement (`R1-P0-02`): MUST return `None`
        // without mutating `sdr_relay_map_v3_cache` if `apply_verified_sdr_relay_map_v3` rejects!
        let accepted = {
            let _g = refetch_ctx
                .creds_lock
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Ok(Some(mut cur)) = refetch_ctx.env.credentials.load(&refetch_ctx.creds_path)
            else {
                return None;
            };
            if apply_verified_sdr_relay_map_v3(&mut cur, &hub_url, v3_raw, &v3_map).is_err() {
                false
            } else {
                let _ = refetch_ctx
                    .env
                    .credentials
                    .save(&refetch_ctx.creds_path, &cur);
                true
            }
        };
        if !accepted {
            return None;
        }
        *refetch_ctx
            .sdr_relay_map_v3_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((Instant::now(), v3_map.clone()));
        Some(v3_map)
    })
    .await
    .ok()
    .flatten()?;
    fetched
        .resolve_relay_udp_v3_target_async(relay_id, udp_addr, obf_key_b64, allow_dev)
        .await
        .ok()
}

fn apply_relay_invites(
    ctx: &HostBridgeContext,
    invites: &[RelayInviteSignal],
    relay_map: &VerifiedRelayMap,
    allowed_peers: &HashMap<[u8; 16], [u8; SHA384_BYTES]>,
    passport: &str,
    rt_handle: &tokio::runtime::Handle,
    stop_flag: &Arc<AtomicBool>,
) {
    if invites.is_empty() {
        return;
    }
    let log_invite_decision = |invite: &RelayInviteSignal, accepted: bool, reject_reason: &'static str| {
        let peer_id_short = short_hex_prefix_from_uuid_str(&invite.from_device_id);
        let relay_id_token = if validate_kid(invite.relay_id.trim()).is_ok() {
            sanitize_diag_token(invite.relay_id.trim())
        } else {
            "invalid".to_owned()
        };
        let level = if accepted {
            P2pDiagLevel::Info
        } else {
            P2pDiagLevel::Warn
        };
        p2p_diag!(
            ctx.diag_logger,
            level,
            "relay_invite_received",
            "peer_id_short={} relay_id={} accepted={} reject_reason={}",
            peer_id_short,
            relay_id_token,
            accepted,
            reject_reason
        );
    };
    if stop_flag.load(Ordering::Acquire) {
        for inv in invites {
            log_invite_decision(inv, false, "cancelled");
        }
        return;
    }
    if allowed_peers.is_empty() {
        let mut refresh_triggered = false;
        let passport_ok = !passport.trim().is_empty() && has_matching_linked_passport(ctx, passport);
        for inv in invites {
            log_invite_decision(inv, false, "untrusted");
            if passport_ok
                && !refresh_triggered
                && let Ok(from_id) = parse_uuid_bytes(inv.from_device_id.trim())
                && should_trigger_untrusted_peer_refresh(ctx, from_id)
            {
                ctx.request_passport_refresh(false);
                refresh_triggered = true;
            }
        }
        return;
    }
    if passport.trim().is_empty() {
        for inv in invites {
            log_invite_decision(inv, false, "passport_mismatch");
        }
        return;
    }
    let Some(mux) = ctx
        .stun_mux_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
    else {
        for inv in invites {
            log_invite_decision(inv, false, "slot_exhausted");
        }
        return;
    };
    // Capture relay epoch strictly BEFORE checking linked Passport credentials so a concurrent
    // unlink/revocation advancing the epoch aborts the entire batch.
    let start_epoch = *ctx.relay_epoch_tx.borrow();
    let mut passport_verified = false;

    enum ResolvedInviteTarget {
        Wss {
            base_url: String,
            ws_path: String,
        },
        UdpV2 {
            udp_addr_spec: String,
            token_b64: Zeroizing<String>,
            key_b64: Zeroizing<String>,
            max_payload_bytes: usize,
            idle_timeout_s: u64,
            allow_dev: bool,
        },
        UdpV3 {
            relay_id: String,
            udp_addr_raw: String,
            token_arr: [u8; 8],
            token_b64: Zeroizing<String>,
            key_b64: Zeroizing<String>,
            obf_key_b64: Zeroizing<String>,
            server_open_unix_sec: u64,
            max_payload_bytes: usize,
            idle_timeout_s: u64,
            allow_dev: bool,
        },
    }

    for invite in invites {
        if stop_flag.load(Ordering::Acquire) || *ctx.relay_epoch_tx.borrow() != start_epoch {
            log_invite_decision(invite, false, "cancelled");
            return;
        }
        if invite.protocol_version != CNIME_NET_PROTOCOL_VERSION {
            log_invite_decision(invite, false, "proto_mismatch");
            continue;
        }
        let raw_sid = invite.session_id.trim();
        let resolved_target = match invite.transport {
            RelayTransportKind::Wss => {
                // Strictly resolve WSS base URL & validated ws_path from the ClientKey-verified
                // RelayMap: NEVER trust arbitrary URLs or unknown `relay_id`.
                let Ok((ws_base_url, ws_path)) = relay_map.resolve_relay_ws_target(
                    invite.relay_id.trim(),
                    raw_sid,
                    invite.ws_path.trim(),
                ) else {
                    log_invite_decision(invite, false, "bad_target");
                    continue;
                };
                ResolvedInviteTarget::Wss {
                    base_url: ws_base_url.to_owned(),
                    ws_path,
                }
            }
            RelayTransportKind::Udp => {
                if !is_valid_relay_session_id(raw_sid) {
                    log_invite_decision(invite, false, "bad_target");
                    continue;
                }
                if let Some(v3_leg) = invite.cnur_v3_leg() {
                    let v3_addr = v3_leg
                        .udp_addr
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| invite.udp_addr.trim());
                    let v3_obf_b64 = v3_leg
                        .udp_v3_obf_key_b64
                        .as_ref()
                        .map(sdr_wire::RedactedSecretB64::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| invite.udp_v3_obf_key_b64.trim());
                    let Ok(obf_vec) = decode_strict_b64url(v3_obf_b64) else {
                        log_invite_decision(invite, false, "bad_target");
                        continue;
                    };
                    let Ok(obf_key) = <[u8; 32]>::try_from(obf_vec.as_slice()) else {
                        log_invite_decision(invite, false, "bad_target");
                        continue;
                    };
                    let Ok(token_vec) = decode_strict_b64url(invite.udp_session_token_b64.trim())
                    else {
                        log_invite_decision(invite, false, "bad_target");
                        continue;
                    };
                    let Ok(token_arr) = <[u8; 8]>::try_from(token_vec.as_slice()) else {
                        log_invite_decision(invite, false, "bad_target");
                        continue;
                    };
                    let Some(server_open_unix_sec) = invite.server_open_unix_sec() else {
                        log_invite_decision(invite, false, "bad_target");
                        continue;
                    };
                    let placeholder_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 3479));
                    let max_payload = if invite.udp_max_payload_bytes == 0 {
                        CNUR_MAX_DATA_PAYLOAD_BYTES
                    } else if (1200..=1500).contains(&invite.udp_max_payload_bytes) {
                        invite.udp_max_payload_bytes
                    } else {
                        log_invite_decision(invite, false, "bad_target");
                        continue;
                    };
                    if build_cnur_v3_credentials(
                        placeholder_addr,
                        &invite.udp_session_token_b64,
                        &invite.udp_binding_key_b64,
                        obf_key,
                        server_open_unix_sec,
                        max_payload,
                        invite.udp_idle_timeout_s,
                    )
                    .is_err()
                    {
                        log_invite_decision(invite, false, "bad_target");
                        continue;
                    }
                    let allow_dev = cfg!(test)
                        || relay_map.nodes.iter().any(|n| {
                            n.id == invite.relay_id.trim()
                                && is_dev_loopback_hub_url(&n.signal_base_url)
                        });
                    ResolvedInviteTarget::UdpV3 {
                        relay_id: invite.relay_id.trim().to_owned(),
                        udp_addr_raw: v3_addr.to_owned(),
                        token_arr,
                        token_b64: Zeroizing::new(invite.udp_session_token_b64.clone()),
                        key_b64: Zeroizing::new(invite.udp_binding_key_b64.clone()),
                        obf_key_b64: Zeroizing::new(v3_obf_b64.to_owned()),
                        server_open_unix_sec,
                        max_payload_bytes: max_payload,
                        idle_timeout_s: invite.udp_idle_timeout_s,
                        allow_dev,
                    }
                } else {
                    let Ok(udp_addr_spec) = relay_map
                        .resolve_relay_udp_target(invite.relay_id.trim(), invite.udp_addr.trim())
                    else {
                        log_invite_decision(invite, false, "bad_target");
                        continue;
                    };
                    let max_payload = if invite.udp_max_payload_bytes == 0 {
                        CNUR_MAX_DATA_PAYLOAD_BYTES
                    } else if (1200..=1500).contains(&invite.udp_max_payload_bytes) {
                        invite.udp_max_payload_bytes
                    } else {
                        log_invite_decision(invite, false, "bad_target");
                        continue;
                    };
                    // Validate base64url token (16B) & binding_key (32B) upfront before reserving slot.
                    let placeholder_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, 3478));
                    if CnurSessionCredentials::from_b64url(
                        placeholder_addr,
                        &invite.udp_session_token_b64,
                        &invite.udp_binding_key_b64,
                        max_payload,
                        invite.udp_idle_timeout_s,
                    )
                    .is_err()
                    {
                        log_invite_decision(invite, false, "bad_target");
                        continue;
                    }
                    let allow_dev = cfg!(test)
                        || relay_map.nodes.iter().any(|n| {
                            n.id == invite.relay_id.trim()
                                && is_dev_loopback_hub_url(&n.signal_base_url)
                        });
                    ResolvedInviteTarget::UdpV2 {
                        udp_addr_spec: udp_addr_spec.to_owned(),
                        token_b64: Zeroizing::new(invite.udp_session_token_b64.clone()),
                        key_b64: Zeroizing::new(invite.udp_binding_key_b64.clone()),
                        max_payload_bytes: max_payload,
                        idle_timeout_s: invite.udp_idle_timeout_s,
                        allow_dev,
                    }
                }
            }
        };
        let Ok(from_id) = parse_uuid_bytes(invite.from_device_id.trim()) else {
            log_invite_decision(invite, false, "bad_uuid");
            continue;
        };
        let Some(&peer_fp48) = allowed_peers.get(&from_id) else {
            log_invite_decision(invite, false, "untrusted");
            if (passport_verified || has_matching_linked_passport(ctx, passport))
                && should_trigger_untrusted_peer_refresh(ctx, from_id)
            {
                ctx.request_passport_refresh(false);
            }
            continue;
        };
        if !passport_verified {
            if !has_matching_linked_passport(ctx, passport) {
                log_invite_decision(invite, false, "passport_mismatch");
                return;
            }
            passport_verified = true;
        }
        if *ctx.relay_epoch_tx.borrow() != start_epoch {
            log_invite_decision(invite, false, "cancelled");
            return;
        }
        if stop_flag.load(Ordering::Acquire) {
            log_invite_decision(invite, false, "cancelled");
            continue;
        }
        if !ctx.is_peer_fp_pinned(&peer_fp48) {
            log_invite_decision(invite, false, "untrusted");
            if should_trigger_untrusted_peer_refresh(ctx, from_id) {
                ctx.request_passport_refresh(false);
            }
            continue;
        }
        if let ResolvedInviteTarget::UdpV3 { token_arr, .. } = &resolved_target {
            let dedup_ok = ctx
                .callee_v3_dedup
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .check_and_insert(raw_sid, *token_arr, Instant::now());
            if !dedup_ok {
                log_invite_decision(invite, false, "dedup");
                continue;
            }
        }

        let relay_id = NEXT_ACTIVE_RELAY_ID.fetch_add(1, Ordering::Relaxed);
        let (session_cancel_tx, mut session_cancel_rx) = tokio::sync::watch::channel(false);
        let now = Instant::now();
        let mut reject_reason: Option<&'static str> = None;
        let mut break_batch = false;
        let mut abort_epoch = false;
        let reserved = {
            let mut st = ctx
                .relay_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if *ctx.relay_epoch_tx.borrow() != start_epoch {
                abort_epoch = true;
                reject_reason = Some("cancelled");
                false
            } else {
                st.prune_locked(now);
                if st.active.contains_key(raw_sid)
                    || st.seen_sessions.iter().any(|(s, _)| s == raw_sid)
                {
                    reject_reason = Some("dedup");
                    false
                } else if st.active.len() >= MAX_HOST_RELAY_SESSIONS
                    || st.recent_joins.len() >= MAX_RELAY_JOINS_PER_WINDOW
                {
                    reject_reason = Some("quota");
                    break_batch = true;
                    false
                } else {
                    while st.seen_sessions.len() >= RELAY_SEEN_DEDUP_CAP {
                        st.seen_sessions.pop_front();
                    }
                    st.seen_sessions.push_back((raw_sid.to_owned(), now));
                    st.recent_joins.push_back(now);
                    st.active.insert(
                        raw_sid.to_owned(),
                        ActiveHostRelay {
                            id: relay_id,
                            from_device_id: from_id,
                            peer_fp48,
                            virtual_addr: None,
                            cancel_tx: session_cancel_tx.clone(),
                        },
                    );
                    true
                }
            }
        };
        if abort_epoch {
            log_invite_decision(invite, false, "cancelled");
            return;
        }
        if !reserved {
            log_invite_decision(invite, false, reject_reason.unwrap_or("dedup"));
            if break_batch {
                break;
            }
            continue;
        }

        let remove_provisional = |relay_state: &Arc<Mutex<HostRelayState>>, sid: &str, id: u64| {
            let mut st = relay_state.lock().unwrap_or_else(PoisonError::into_inner);
            if st.active.get(sid).is_some_and(|e| e.id == id) {
                st.active.remove(sid);
            }
        };

        let is_udp_v3 = matches!(resolved_target, ResolvedInviteTarget::UdpV3 { .. });
        let (slot_v2, slot_v3, virtual_addr) = if is_udp_v3 {
            let Ok(sdr_slot) = mux.allocate_sdr_relay_slot() else {
                remove_provisional(&ctx.relay_state, raw_sid, relay_id);
                log_invite_decision(invite, false, "slot_exhausted");
                continue;
            };
            let vaddr = sdr_slot.virtual_addr();
            (None, Some(sdr_slot), vaddr)
        } else {
            let Ok(slot) = mux.allocate_relay_slot() else {
                remove_provisional(&ctx.relay_state, raw_sid, relay_id);
                log_invite_decision(invite, false, "slot_exhausted");
                continue;
            };
            let vaddr = slot.virtual_addr();
            (Some(slot), None, vaddr)
        };
        let still_registered = {
            let mut st = ctx
                .relay_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = st.active.get_mut(raw_sid)
                && entry.id == relay_id
            {
                entry.virtual_addr = Some(virtual_addr);
                true
            } else {
                false
            }
        };
        if !still_registered
            || *ctx.relay_epoch_tx.borrow() != start_epoch
            || stop_flag.load(Ordering::Acquire)
            || !ctx.is_peer_fp_pinned(&peer_fp48)
        {
            remove_provisional(&ctx.relay_state, raw_sid, relay_id);
            let _ = session_cancel_tx.send(true);
            drop(slot_v2);
            drop(slot_v3);
            log_invite_decision(
                invite,
                false,
                if !ctx.is_peer_fp_pinned(&peer_fp48) {
                    "untrusted"
                } else {
                    "cancelled"
                },
            );
            continue;
        }

        log_invite_decision(invite, true, "none");

        // Strip unused callbacks so spawned relay tasks never pin `PersonalizationState` or DPAPI handles.
        // Preserve `diag_logger` (stateless sink).
        let mut relay_ctx = ctx.clone();
        relay_ctx.crdt_sync = None;
        relay_ctx.lua_apply = None;
        relay_ctx.on_node_id = None;
        let mux_task = mux.clone();
        let passport_task = Zeroizing::new(passport.to_owned());
        let sid_owned = raw_sid.to_owned();
        let mut epoch_cancel_rx = ctx.relay_epoch_tx.subscribe();
        let stop_flag_task = Arc::clone(stop_flag);
        let session_cancel_tx_task = session_cancel_tx;
        let peer_id_short_task = short_hex_prefix_4(&from_id);
        let relay_kid_task = sanitize_diag_token(invite.relay_id.trim());

        rt_handle.spawn(async move {
            let _guard = ActiveRelayGuard {
                session_id: sid_owned,
                id: relay_id,
                relay_state: Arc::clone(&relay_ctx.relay_state),
            };
            if let ResolvedInviteTarget::UdpV3 {
                relay_id: v3_relay_id,
                udp_addr_raw,
                token_arr: _,
                token_b64,
                key_b64,
                obf_key_b64,
                server_open_unix_sec,
                max_payload_bytes,
                idle_timeout_s,
                allow_dev,
            } = resolved_target
            {
                let Some(sdr_slot) = slot_v3 else {
                    return;
                };
                let mut slot_closed_rx = sdr_slot.subscribe_closed();
                let (resolved_addr, obf_key) = tokio::select! {
                    biased;
                    _ = wait_relay_cancelled(&mut session_cancel_rx, &mut epoch_cancel_rx, start_epoch, &mut slot_closed_rx) => {
                        drop(sdr_slot);
                        return;
                    }
                    res = tokio::time::timeout(
                        RELAY_CONNECT_TIMEOUT,
                        resolve_callee_v3_target_with_refetch(
                            &relay_ctx,
                            &v3_relay_id,
                            &udp_addr_raw,
                            obf_key_b64.as_str(),
                            passport_task.as_str(),
                            allow_dev,
                        ),
                    ) => match res {
                        Ok(Some(res_pair)) => res_pair,
                        _ => {
                            drop(sdr_slot);
                            p2p_diag!(
                                relay_ctx.diag_logger,
                                P2pDiagLevel::Warn,
                                "relay_bridge_closed",
                                "peer_id_short={} relay_id={} transport=udp_v3 reason=resolve_failed",
                                peer_id_short_task,
                                relay_kid_task
                            );
                            return;
                        }
                    }
                };
                drop(passport_task);
                drop(obf_key_b64);
                if *session_cancel_rx.borrow()
                    || *epoch_cancel_rx.borrow() != start_epoch
                    || *slot_closed_rx.borrow()
                    || stop_flag_task.load(Ordering::Acquire)
                    || !relay_ctx.is_peer_fp_pinned(&peer_fp48)
                {
                    drop(sdr_slot);
                    return;
                }
                let Ok(creds) = build_cnur_v3_credentials(
                    resolved_addr,
                    token_b64.as_str(),
                    key_b64.as_str(),
                    obf_key,
                    server_open_unix_sec,
                    max_payload_bytes,
                    idle_timeout_s,
                ) else {
                    drop(sdr_slot);
                    return;
                };
                drop(token_b64);
                drop(key_b64);
                let (v3_ev_tx, mut v3_events) = tokio::sync::mpsc::unbounded_channel();
                let Ok(v3_handle) = spawn_cnur_v3_relay_client(
                    creds,
                    ime_p2p_quic::CnurV3ClientConfig::default(),
                    sdr_slot,
                    Some(v3_ev_tx),
                ) else {
                    p2p_diag!(
                        relay_ctx.diag_logger,
                        P2pDiagLevel::Warn,
                        "relay_bridge_closed",
                        "peer_id_short={} relay_id={} transport=udp_v3 reason=spawn_failed",
                        peer_id_short_task,
                        relay_kid_task
                    );
                    return;
                };
                p2p_diag!(
                    relay_ctx.diag_logger,
                    P2pDiagLevel::Info,
                    "relay_bridge_connected",
                    "peer_id_short={} relay_id={} transport=udp_v3",
                    peer_id_short_task,
                    relay_kid_task
                );
                let mut orphan_tick = tokio::time::interval_at(
                    tokio::time::Instant::now() + Duration::from_secs(25),
                    Duration::from_secs(15),
                );
                orphan_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                let mut close_reason = "bridge_ended";
                loop {
                    tokio::select! {
                        biased;
                        _ = wait_relay_cancelled(&mut session_cancel_rx, &mut epoch_cancel_rx, start_epoch, &mut slot_closed_rx) => {
                            let _ = session_cancel_tx_task.send(true);
                            v3_handle.abort();
                            mux_task.close_relay_slot_for_addr(virtual_addr);
                            break;
                        }
                        _ = orphan_tick.tick() => {
                            if !relay_ctx.has_live_conn_on_virtual_addr(virtual_addr) {
                                let _ = session_cancel_tx_task.send(true);
                                v3_handle.abort();
                                mux_task.close_relay_slot_for_addr(virtual_addr);
                                close_reason = "orphan_no_quic";
                                break;
                            }
                        }
                        ev = v3_events.recv() => {
                            match ev {
                                None | Some(ime_p2p_quic::CnurV3RelayEvent::SeqExhausted) => {
                                    v3_handle.abort();
                                    break;
                                }
                                Some(_) => {}
                            }
                        }
                    }
                }
                p2p_diag!(
                    relay_ctx.diag_logger,
                    P2pDiagLevel::Info,
                    "relay_bridge_closed",
                    "peer_id_short={} relay_id={} transport=udp_v3 reason={}",
                    peer_id_short_task,
                    relay_kid_task,
                    close_reason
                );
                return;
            }

            let Some(slot) = slot_v2 else {
                return;
            };
            let mut slot_closed_rx = slot.subscribe_closed();
            let mut bridge_task = match resolved_target {
                ResolvedInviteTarget::Wss { base_url, ws_path } => {
                    let ws = tokio::select! {
                        biased;
                        _ = wait_relay_cancelled(&mut session_cancel_rx, &mut epoch_cancel_rx, start_epoch, &mut slot_closed_rx) => {
                            drop(slot);
                            p2p_diag!(
                                relay_ctx.diag_logger,
                                P2pDiagLevel::Warn,
                                "relay_bridge_closed",
                                "peer_id_short={} relay_id={} transport=wss reason=epoch_cancelled",
                                peer_id_short_task,
                                relay_kid_task
                            );
                            return;
                        }
                        res = RelayWsConn::connect_with_timeout(&base_url, &ws_path, &passport_task, RELAY_CONNECT_TIMEOUT) => {
                            match res {
                                Ok(ws) => ws,
                                Err(err) if err.auth_reject_kind().is_some() => {
                                    drop(slot);
                                    p2p_diag!(
                                        relay_ctx.diag_logger,
                                        P2pDiagLevel::Warn,
                                        "relay_bridge_closed",
                                        "peer_id_short={} relay_id={} transport=wss reason=connect_auth_rejected",
                                        peer_id_short_task,
                                        relay_kid_task
                                    );
                                    relay_ctx.request_passport_refresh(false);
                                    return;
                                }
                                Err(err) => {
                                    drop(slot);
                                    let reason = if err.is_protocol_version_mismatch() {
                                        "protocol_mismatch"
                                    } else if err.is_daily_quota_exceeded() {
                                        "daily_quota_exceeded"
                                    } else if err.is_monthly_fuse_or_table_full() {
                                        "monthly_fuse_tripped"
                                    } else {
                                        match &err {
                                            RelayError::ReadyTimeout | RelayError::PongTimeout => {
                                                "connect_timeout"
                                            }
                                            RelayError::Handshake(m) if m.contains("timed out") => {
                                                "connect_timeout"
                                            }
                                            _ => "connect_failed",
                                        }
                                    };
                                    p2p_diag!(
                                        relay_ctx.diag_logger,
                                        P2pDiagLevel::Warn,
                                        "relay_bridge_closed",
                                        "peer_id_short={} relay_id={} transport=wss reason={}",
                                        peer_id_short_task,
                                        relay_kid_task,
                                        reason
                                    );
                                    return;
                                }
                            }
                        }
                    };
                    drop(passport_task);
                    if *session_cancel_rx.borrow()
                        || *epoch_cancel_rx.borrow() != start_epoch
                        || *slot_closed_rx.borrow()
                        || stop_flag_task.load(Ordering::Acquire)
                        || !relay_ctx.is_peer_fp_pinned(&peer_fp48)
                    {
                        drop(slot);
                        p2p_diag!(
                            relay_ctx.diag_logger,
                            P2pDiagLevel::Warn,
                            "relay_bridge_closed",
                            "peer_id_short={} relay_id={} transport=wss reason=epoch_cancelled",
                            peer_id_short_task,
                            relay_kid_task
                        );
                        return;
                    }
                    p2p_diag!(
                        relay_ctx.diag_logger,
                        P2pDiagLevel::Info,
                        "relay_bridge_connected",
                        "peer_id_short={} relay_id={} transport=wss",
                        peer_id_short_task,
                        relay_kid_task
                    );
                    spawn_relay_bridge(mux_task.clone(), slot, ws, session_cancel_rx)
                }
                ResolvedInviteTarget::UdpV2 {
                    udp_addr_spec,
                    token_b64,
                    key_b64,
                    max_payload_bytes,
                    idle_timeout_s,
                    allow_dev,
                } => {
                    drop(passport_task);
                    let resolved_udp_addr = tokio::select! {
                        biased;
                        _ = wait_relay_cancelled(&mut session_cancel_rx, &mut epoch_cancel_rx, start_epoch, &mut slot_closed_rx) => {
                            drop(slot);
                            return;
                        }
                        res = tokio::time::timeout(
                            RELAY_CONNECT_TIMEOUT,
                            resolve_udp_relay_addr(&udp_addr_spec, allow_dev),
                        ) => match res {
                            Ok(Ok(sa)) => sa,
                            Ok(Err(_)) => {
                                drop(slot);
                                p2p_diag!(
                                    relay_ctx.diag_logger,
                                    P2pDiagLevel::Warn,
                                    "relay_bridge_closed",
                                    "peer_id_short={} relay_id={} transport=udp reason=resolve_failed",
                                    peer_id_short_task,
                                    relay_kid_task
                                );
                                return;
                            }
                            Err(_) => {
                                drop(slot);
                                p2p_diag!(
                                    relay_ctx.diag_logger,
                                    P2pDiagLevel::Warn,
                                    "relay_bridge_closed",
                                    "peer_id_short={} relay_id={} transport=udp reason=resolve_timeout",
                                    peer_id_short_task,
                                    relay_kid_task
                                );
                                return;
                            }
                        }
                    };
                    let Ok(creds) = CnurSessionCredentials::from_b64url(
                        resolved_udp_addr,
                        token_b64.as_str(),
                        key_b64.as_str(),
                        max_payload_bytes,
                        if idle_timeout_s == 0 {
                            CNUR_DEFAULT_IDLE_TIMEOUT.as_secs()
                        } else {
                            idle_timeout_s
                        },
                    ) else {
                        drop(slot);
                        return;
                    };
                    drop(token_b64);
                    drop(key_b64);
                    let udp_cancel_rx = session_cancel_rx.clone();
                    let udp_client = tokio::select! {
                        biased;
                        _ = wait_relay_cancelled(&mut session_cancel_rx, &mut epoch_cancel_rx, start_epoch, &mut slot_closed_rx) => {
                            drop(slot);
                            p2p_diag!(
                                relay_ctx.diag_logger,
                                P2pDiagLevel::Warn,
                                "relay_bridge_closed",
                                "peer_id_short={} relay_id={} transport=udp reason=epoch_cancelled",
                                peer_id_short_task,
                                relay_kid_task
                            );
                            return;
                        }
                        res = CnurUdpRelayClient::bind_and_wait_peer(
                            creds,
                            false,
                            RELAY_READY_TIMEOUT,
                            udp_cancel_rx,
                        ) => match res {
                            Ok(c) => c,
                            Err(_) => {
                                drop(slot);
                                p2p_diag!(
                                    relay_ctx.diag_logger,
                                    P2pDiagLevel::Warn,
                                    "relay_bridge_closed",
                                    "peer_id_short={} relay_id={} transport=udp reason=bind_timeout",
                                    peer_id_short_task,
                                    relay_kid_task
                                );
                                return;
                            }
                        }
                    };
                    if *session_cancel_rx.borrow()
                        || *epoch_cancel_rx.borrow() != start_epoch
                        || *slot_closed_rx.borrow()
                        || stop_flag_task.load(Ordering::Acquire)
                        || !relay_ctx.is_peer_fp_pinned(&peer_fp48)
                    {
                        drop(slot);
                        p2p_diag!(
                            relay_ctx.diag_logger,
                            P2pDiagLevel::Warn,
                            "relay_bridge_closed",
                            "peer_id_short={} relay_id={} transport=udp reason=epoch_cancelled",
                            peer_id_short_task,
                            relay_kid_task
                        );
                        return;
                    }
                    p2p_diag!(
                        relay_ctx.diag_logger,
                        P2pDiagLevel::Info,
                        "relay_bridge_connected",
                        "peer_id_short={} relay_id={} transport=udp",
                        peer_id_short_task,
                        relay_kid_task
                    );
                    spawn_udp_relay_bridge(mux_task.clone(), slot, udp_client, session_cancel_rx)
                }
                ResolvedInviteTarget::UdpV3 { .. } => unreachable!(),
            };
            tokio::select! {
                biased;
                _ = &mut bridge_task => {
                    p2p_diag!(
                        relay_ctx.diag_logger,
                        P2pDiagLevel::Info,
                        "relay_bridge_closed",
                        "peer_id_short={} relay_id={} reason=bridge_ended",
                        peer_id_short_task,
                        relay_kid_task
                    );
                }
                _ = wait_epoch_changed(&mut epoch_cancel_rx, start_epoch) => {
                    let _ = session_cancel_tx_task.send(true);
                    mux_task.close_relay_slot_for_addr(virtual_addr);
                    if tokio::time::timeout(Duration::from_millis(250), &mut bridge_task)
                        .await
                        .is_err()
                    {
                        bridge_task.abort();
                    }
                    p2p_diag!(
                        relay_ctx.diag_logger,
                        P2pDiagLevel::Warn,
                        "relay_bridge_closed",
                        "peer_id_short={} relay_id={} reason=epoch_cancelled",
                        peer_id_short_task,
                        relay_kid_task
                    );
                }
            }
        });
    }
}

fn spawn_hub_workers(
    ctx: HostBridgeContext,
    listen_addr: SocketAddr,
    is_dual_stack: bool,
    rt_handle: tokio::runtime::Handle,
    stop_flag: Arc<AtomicBool>,
    stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    // Strip unused CRDT/Lua callbacks so detached Hub threads/tasks NEVER extend the lifetime of
    // `PersonalizationState` or pin `user-data.dpapi` directory handles after `stop()`.
    let mut pass_ctx = ctx.clone();
    pass_ctx.crdt_sync = None;
    pass_ctx.lua_apply = None;
    let pass_stop = Arc::clone(&stop_flag);
    let pass_alive = HubWorkerAliveGuard::enter(&pass_ctx.hub_workers_alive);
    if thread::Builder::new()
        .name("cnime-hub-passport".to_owned())
        .spawn(move || {
            let _alive = pass_alive;
            run_passport_refresh_worker(pass_ctx, pass_stop);
        })
        .is_err()
    {
        eprintln!("failed to spawn cnime-hub-passport thread");
    }

    let mut sig_ctx = ctx;
    sig_ctx.crdt_sync = None;
    sig_ctx.lua_apply = None;
    sig_ctx.on_node_id = None;
    let sig_alive = HubWorkerAliveGuard::enter(&sig_ctx.hub_workers_alive);
    let sig_rt = rt_handle.clone();
    rt_handle.spawn(async move {
        let _alive = sig_alive;
        run_signal_ws_supervisor(sig_ctx, listen_addr, is_dual_stack, sig_rt, stop_flag, stop_rx)
            .await;
    });
}

fn should_trigger_untrusted_peer_refresh(ctx: &HostBridgeContext, from_id: [u8; 16]) -> bool {
    let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
    let Ok(Some(blob)) = ctx.env.credentials.load(&ctx.creds_path) else {
        return false;
    };
    blob.device_token.is_some()
        && from_id != blob.device_id
        && !blob.revoked_peer_ids.contains(&from_id)
}

fn handle_dir_updated_signal(ctx: &HostBridgeContext, remote_dir_seq: u64) -> bool {
    let (linked, local_dir_seq) = {
        let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
        ctx.env
            .credentials
            .load(&ctx.creds_path)
            .ok()
            .flatten()
            .map_or((false, 0), |b| (b.device_token.is_some(), b.dir_seq))
    };
    let should_refresh = linked && remote_dir_seq > local_dir_seq;
    if should_refresh {
        ctx.request_passport_refresh(false);
    }
    p2p_diag!(
        ctx.diag_logger,
        P2pDiagLevel::Info,
        "dir_updated_received",
        "remote_dir_seq={} local_dir_seq={} trigger_refresh={}",
        remote_dir_seq,
        local_dir_seq,
        should_refresh
    );
    should_refresh
}

fn run_passport_refresh_worker(ctx: HostBridgeContext, stop_flag: Arc<AtomicBool>) {
    let mut proto_mismatch_cooldown_until: Option<Instant> = None;
    while !stop_flag.load(Ordering::Acquire) {
        let maybe_creds = {
            let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            ctx.env.credentials.load(&ctx.creds_path).ok().flatten()
        };
        let mut next_wait = Duration::from_secs(60);
        if let Some(blob) = maybe_creds
            && let Some(raw_token) = blob.device_token
        {
            let token = Zeroizing::new(raw_token);
            let allow_dev = is_dev_loopback_hub_url(&blob.hub_base_url);
            let now = now_unix_secs();
            let force_requested = ctx.passport_refresh_requested.load(Ordering::Acquire);
            if force_requested {
                proto_mismatch_cooldown_until = None;
            }
            let missing_passport = blob
                .passport
                .as_deref()
                .is_none_or(|p| p.trim().is_empty());
            let expiring_soon = blob.passport_expires_at_unix > 0
                && blob.passport_expires_at_unix.saturating_sub(now) < PASSPORT_MIN_REMAINING_SECS;
            let stale_24h = blob.passport_refreshed_at_unix == 0
                || now.saturating_sub(blob.passport_refreshed_at_unix)
                    >= PASSPORT_REFRESH_INTERVAL_SECS;
            let due = force_requested || missing_passport || expiring_soon || stale_24h;
            let last_attempt = ctx
                .dir_sync
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .last_attempt_at;
            let gap_ok =
                last_attempt.is_none_or(|t| t.elapsed() >= PASSPORT_EMERGENCY_MIN_GAP);
            let proto_cooldown_active =
                proto_mismatch_cooldown_until.is_some_and(|until| Instant::now() < until);

            if due && gap_ok && !proto_cooldown_active {
                {
                    let mut ds = ctx.dir_sync.lock().unwrap_or_else(PoisonError::into_inner);
                    ctx.passport_refresh_requested
                        .store(false, Ordering::Release);
                    ds.last_attempt_at = Some(Instant::now());
                    ds.trigger_pending = false;
                    ds.in_flight = true;
                }
                let bench_ms = i16::try_from(HOST_COMPUTE_TELEMETRY.infer_benchmark_ms())
                    .unwrap_or(200)
                    .clamp(0, i16::MAX);
                let mut refresh_ok = false;
                let mut sync_outcome: (bool, Option<String>) = (
                    false,
                    Some("无法初始化 imehub 客户端".to_owned()),
                );
                if let Ok(client) = HubClient::new(&blob.hub_base_url) {
                    match client.refresh_passport(
                        &token,
                        blob.user_id,
                        Some(bench_ms),
                        &ctx.client_keys,
                        allow_dev,
                    ) {
                        Ok(resp) => {
                            refresh_ok = true;
                            proto_mismatch_cooldown_until = None;
                            let mut self_revoked = false;
                            let mut to_disconnect = Vec::new();
                            let mut new_auth: Option<SignalAuthState> = None;
                            let mut apply_err_msg: Option<String> = None;
                            if !stop_flag.load(Ordering::Acquire) {
                                let _g = ctx
                                    .creds_lock
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                if let Ok(Some(mut cur)) = ctx.env.credentials.load(&ctx.creds_path)
                                    && hub_token_matches(cur.device_token.as_ref(), &token)
                                    && !stop_flag.load(Ordering::Acquire)
                                {
                                    match apply_verified_peer_directory(
                                        &mut cur,
                                        &resp.peer_directory,
                                        false,
                                    ) {
                                        Ok(ApplyPeerDirOutcome::SelfRevoked {
                                            evicted_pubkeys,
                                            ..
                                        }) => {
                                            self_revoked = true;
                                            let _ = ctx.env.credentials.save(&ctx.creds_path, &cur);
                                            sync_lan_responder_from_blob(&ctx, &cur);
                                            if let Some(ref link_state) = ctx.hub_link_state {
                                                let mut g = link_state
                                                    .lock()
                                                    .unwrap_or_else(PoisonError::into_inner);
                                                if matches!(*g, HubLinkUiState::Linked) {
                                                    *g = HubLinkUiState::Idle;
                                                }
                                            }
                                            let evicted_fps: Vec<[u8; SHA384_BYTES]> =
                                                evicted_pubkeys
                                                    .iter()
                                                    .map(|pk| sha384_bytes(pk))
                                                    .collect();
                                            to_disconnect = sync_trust_state_from_creds(
                                                &ctx,
                                                &cur,
                                                &evicted_fps,
                                                &[],
                                            );
                                        }
                                        Ok(ApplyPeerDirOutcome::Applied {
                                            evicted_pubkeys,
                                            ..
                                        }) => {
                                            let _ = apply_verified_relay_map(
                                                &mut cur,
                                                &resp.relay_map,
                                                resp.relay_map_envelope,
                                            );
                                            if let Ok((v3_map, v3_raw)) = client
                                                .fetch_sdr_relay_map_v3(
                                                    &resp.passport,
                                                    &ctx.client_keys,
                                                    allow_dev,
                                                )
                                            {
                                                let hub_url_cur = cur.hub_base_url.clone();
                                                if apply_verified_sdr_relay_map_v3(
                                                    &mut cur,
                                                    &hub_url_cur,
                                                    v3_raw,
                                                    &v3_map,
                                                )
                                                .is_ok()
                                                {
                                                    *ctx.sdr_relay_map_v3_cache
                                                        .lock()
                                                        .unwrap_or_else(PoisonError::into_inner) =
                                                        Some((Instant::now(), v3_map));
                                                }
                                            }
                                            cur.passport = Some(resp.passport);
                                            cur.passport_expires_at_unix =
                                                resp.passport_expires_at_unix;
                                            cur.passport_refreshed_at_unix = now;
                                            if ctx.env.credentials.save(&ctx.creds_path, &cur).is_ok()
                                            {
                                                sync_lan_responder_from_blob(&ctx, &cur);
                                                let evicted_fps: Vec<[u8; SHA384_BYTES]> =
                                                    evicted_pubkeys
                                                        .iter()
                                                        .map(|pk| sha384_bytes(pk))
                                                        .collect();
                                                to_disconnect = sync_trust_state_from_creds(
                                                    &ctx,
                                                    &cur,
                                                    &evicted_fps,
                                                    &[],
                                                );
                                                let peers = hub_peer_summaries_from_creds(&cur);
                                                ctx.hub_runtime
                                                    .lock()
                                                    .unwrap_or_else(PoisonError::into_inner)
                                                    .peers = peers;
                                                new_auth = build_signal_auth_from_blob(
                                                    &cur,
                                                    &ctx.client_keys,
                                                );
                                            } else {
                                                apply_err_msg = Some("保存本地设备凭据失败".to_owned());
                                            }
                                        }
                                        Err(err) => {
                                            apply_err_msg = Some(err.to_string());
                                        }
                                    }
                                }
                            }
                            if self_revoked {
                                sync_outcome = (
                                    false,
                                    Some("当前设备已在云端移除或凭证已撤销".to_owned()),
                                );
                                let _ = ctx.signal_auth_tx.send(None);
                                ctx.cancel_all_relays();
                                *ctx.hub_runtime
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner) =
                                    HubRuntimeSnapshot::default();
                            } else if let Some(auth) = new_auth {
                                sync_outcome = (true, None);
                                let _ = ctx.signal_auth_tx.send(Some(auth));
                            } else if let Some(msg) = apply_err_msg {
                                sync_outcome = (false, Some(msg));
                            } else {
                                sync_outcome = (true, None);
                            }
                            for fp in &to_disconnect {
                                ctx.disconnect_peer_fp48(fp);
                            }
                        }
                        Err(err) if err.is_unauthorized() => {
                            proto_mismatch_cooldown_until = None;
                            sync_outcome = (
                                false,
                                Some("云账号认证已失效，请重新绑定 imehub".to_owned()),
                            );
                            revoke_hub_token_and_hub_peers(&ctx, &token);
                        }
                        Err(err) if err.is_protocol_version_mismatch() => {
                            proto_mismatch_cooldown_until =
                                Some(Instant::now() + NODE_PROTO_MISMATCH_COOLDOWN);
                            next_wait = NODE_PROTO_MISMATCH_COOLDOWN;
                            sync_outcome = (false, Some(err.to_string()));
                            p2p_diag!(
                                ctx.diag_logger,
                                P2pDiagLevel::Warn,
                                "passport_refresh_proto_mismatch",
                                "cooldown_s={}",
                                NODE_PROTO_MISMATCH_COOLDOWN.as_secs()
                            );
                        }
                        Err(err) => {
                            next_wait = PASSPORT_EMERGENCY_MIN_GAP;
                            sync_outcome = (false, Some(err.to_string()));
                        }
                    }
                }
                {
                    let mut ds = ctx.dir_sync.lock().unwrap_or_else(PoisonError::into_inner);
                    if ds.in_flight {
                        ds.in_flight = false;
                        ds.sync_seq = ds.sync_seq.wrapping_add(1);
                        ds.last_result_ok = Some(sync_outcome.0);
                        ds.last_error = sync_outcome.1;
                    }
                }
                // Offline disaster-recovery fallback: if `imehub` is unreachable and cloud nodes
                // requested a RelayMap refresh, fetch the signed static mirror from Cloudflare Pages.
                if !refresh_ok
                    && ctx
                        .relay_map_fallback_requested
                        .swap(false, Ordering::AcqRel)
                    && let Ok((verified_rm, env)) = fetch_signed_relay_map_url(
                        &ctx.fallback_relay_map_url,
                        &ctx.client_keys,
                        allow_dev,
                        Duration::from_secs(5),
                    )
                {
                    let updated_auth = {
                        let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
                        if let Ok(Some(mut cur)) = ctx.env.credentials.load(&ctx.creds_path)
                            && hub_token_matches(cur.device_token.as_ref(), &token)
                            && matches!(
                                apply_verified_relay_map(&mut cur, &verified_rm, env),
                                Ok(true)
                            )
                            && ctx.env.credentials.save(&ctx.creds_path, &cur).is_ok()
                        {
                            build_signal_auth_from_blob(&cur, &ctx.client_keys)
                        } else {
                            None
                        }
                    };
                    if let Some(auth) = updated_auth {
                        let _ = ctx.signal_auth_tx.send(Some(auth));
                    }
                }
            } else if due {
                let gap_rem = last_attempt
                    .map(|t| PASSPORT_EMERGENCY_MIN_GAP.saturating_sub(t.elapsed()))
                    .unwrap_or(Duration::ZERO);
                let proto_rem = proto_mismatch_cooldown_until
                    .map(|u| u.saturating_duration_since(Instant::now()))
                    .unwrap_or(Duration::ZERO);
                next_wait = gap_rem.max(proto_rem).max(Duration::from_millis(50));
            } else {
                // Defensive clear when no refresh is due and no wake request remains pending,
                // preventing any race from stranding `trigger_pending == true`.
                let mut ds = ctx.dir_sync.lock().unwrap_or_else(PoisonError::into_inner);
                if ds.trigger_pending && !ctx.passport_refresh_requested.load(Ordering::Acquire) {
                    ds.trigger_pending = false;
                }
            }
        } else {
            ctx.dir_sync
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .trigger_pending = false;
        }

        let (lock, cvar) = &*ctx.wake_hub;
        let mut wake = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if !*wake && !stop_flag.load(Ordering::Acquire) {
            let (w, _) = cvar
                .wait_timeout(wake, next_wait)
                .unwrap_or_else(PoisonError::into_inner);
            wake = w;
        }
        *wake = false;
    }
}

struct ActiveSignalSession {
    ws: SignalWsConn,
    node_id: String,
    node: RelayMapNode,
    auth: SignalAuthState,
}

async fn build_host_presence_frame(
    ctx: &HostBridgeContext,
    node: &RelayMapNode,
    allow_dev: bool,
    listen_addr: SocketAddr,
    is_dual_stack: bool,
) -> SignalPresenceFrame {
    let (mut stun_ipv4, mut nat_type) = probe_host_dual_ipv4_nat(ctx, node, allow_dev).await;
    let (lan_addrs, ipv6_addrs) = collect_local_addrs_for_socket(listen_addr, is_dual_stack);

    // Optional router UDP port mapping (`PCP -> NAT-PMP -> UPnP IGD`, default OFF):
    // Cross-checks mapped external IPv4 against STUN public IPv4 to detect double NAT / CGNAT.
    if ctx.port_mapping_enabled.load(Ordering::Acquire) {
        let (existing_fresh, existing_for_renew) = {
            let guard = ctx
                .active_port_mapping
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match guard.as_ref() {
                Some((ts, lease)) if lease.internal_port == listen_addr.port() => {
                    if ts.elapsed() < Duration::from_secs(PORT_MAPPING_RENEW_INTERVAL_SECS) {
                        (Some(lease.clone()), None)
                    } else {
                        (None, Some(lease.clone()))
                    }
                }
                _ => (None, None),
            }
        };
        let lease_opt = if let Some(lease) = existing_fresh {
            Some(lease)
        } else {
            let primary_local_v4 = lan_addrs
                .iter()
                .filter_map(|s| s.parse::<SocketAddr>().ok())
                .find_map(|sa| match sa.ip() {
                    IpAddr::V4(v4) if v4.is_private() => Some(v4),
                    _ => None,
                });
            let stun_public_v4 = stun_ipv4
                .as_deref()
                .and_then(|s| s.parse::<SocketAddr>().ok())
                .and_then(|sa| match sa.ip() {
                    IpAddr::V4(v4) => Some(v4),
                    _ => None,
                });
            if let (Some(local_v4), Some(stun_v4)) = (primary_local_v4, stun_public_v4) {
                let port = listen_addr.port();
                let res = tokio::task::spawn_blocking(move || {
                    if let Some(prev) = existing_for_renew
                        && prev.internal_ip == local_v4
                        && prev.internal_port == port
                    {
                        // RFC 6887 §11.1: renew with the exact same 96-bit PCP nonce first;
                        // fall back to fresh acquisition only if renewal fails.
                        if let Ok(renewed) = renew_verified_udp_port_mapping(&prev, Some(stun_v4)) {
                            return Ok(renewed);
                        }
                    }
                    acquire_verified_udp_port_mapping(local_v4, port, Some(stun_v4))
                })
                .await
                .ok()
                .and_then(Result::ok);
                if let Some(fresh) = res {
                    // Re-check `port_mapping_enabled` after blocking I/O: if user disabled the
                    // toggle mid-flight, release immediately so no orphan lease remains on router.
                    if !ctx.port_mapping_enabled.load(Ordering::Acquire) {
                        let _ = tokio::task::spawn_blocking(move || {
                            release_udp_port_mapping(&fresh);
                        });
                        None
                    } else {
                        *ctx.active_port_mapping
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) =
                            Some((Instant::now(), fresh.clone()));
                        Some(fresh)
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(lease) = lease_opt {
            stun_ipv4 = Some(SocketAddr::from((lease.external_ip, lease.external_port)).to_string());
            nat_type = NatType::Cone;
        }
    } else {
        ctx.release_active_port_mapping();
    }

    {
        let mut rt = ctx
            .hub_runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        rt.stun_ipv4 = stun_ipv4.clone();
        rt.nat_type = Some(nat_type.as_str().to_owned());
    }
    let infer_benchmark_ms = i16::try_from(HOST_COMPUTE_TELEMETRY.infer_benchmark_ms())
        .unwrap_or(200)
        .clamp(0, i16::MAX);
    SignalPresenceFrame {
        kind: "presence",
        lan_addrs,
        ipv6_addrs,
        stun_ipv4: stun_ipv4.unwrap_or_default(),
        nat_type: nat_type.as_str().to_owned(),
        infer_benchmark_ms,
        on_ac_power: ctx.env.probe.is_on_ac_power(),
    }
}

async fn connect_signal_and_send_presence(
    ctx: &HostBridgeContext,
    auth: &SignalAuthState,
    node: &RelayMapNode,
    listen_addr: SocketAddr,
    is_dual_stack: bool,
) -> Result<ActiveSignalSession, RelayError> {
    let presence =
        build_host_presence_frame(ctx, node, auth.allow_dev, listen_addr, is_dual_stack).await;
    let mut ws = SignalWsConn::connect_with_timeout(
        &node.signal_base_url,
        &auth.passport,
        SIGNAL_CONNECT_TIMEOUT,
    )
    .await?;
    ws.send_presence(&presence).await?;
    ctx.hub_runtime
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .relay_node_id = Some(node.id.clone());
    Ok(ActiveSignalSession {
        ws,
        node_id: node.id.clone(),
        node: node.clone(),
        auth: auth.clone(),
    })
}

async fn sleep_or_signal_wakeup(
    dur: Duration,
    stop_rx: &mut tokio::sync::watch::Receiver<bool>,
    auth_rx: &mut tokio::sync::watch::Receiver<Option<SignalAuthState>>,
) {
    tokio::select! {
        _ = tokio::time::sleep(dur) => {}
        _ = wait_watch_true(stop_rx) => {}
        _ = auth_rx.changed() => {}
    }
}

async fn run_signal_ws_supervisor(
    ctx: HostBridgeContext,
    listen_addr: SocketAddr,
    is_dual_stack: bool,
    rt_handle: tokio::runtime::Handle,
    stop_flag: Arc<AtomicBool>,
    mut stop_rx: tokio::sync::watch::Receiver<bool>,
) {
    let mut auth_rx = ctx.signal_auth_tx.subscribe();
    let mut active: Option<ActiveSignalSession> = None;
    let mut pending_rotation_auth: Option<SignalAuthState> = None;
    let mut recent_bursts: VecDeque<Instant> = VecDeque::new();
    let mut node_cooldowns: HashMap<String, Instant> = HashMap::new();
    let mut last_map_seq: u64 = 0;
    let mut node_cursor: usize = 0;
    let mut consecutive_node_failures: usize = 0;
    let mut failed_nodes_in_cycle: usize = 0;
    let mut backoff = SIGNAL_RECONNECT_INITIAL_BACKOFF;
    let mut presence_tick = tokio::time::interval(SIGNAL_PRESENCE_REFRESH_INTERVAL);
    presence_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    presence_tick.tick().await;

    loop {
        if stop_flag.load(Ordering::Acquire) || *stop_rx.borrow() {
            break;
        }

        let Some(ref mut sess) = active else {
            pending_rotation_auth = None;
            let current_auth = auth_rx.borrow_and_update().clone();
            let Some(auth) = current_auth else {
                node_cooldowns.clear();
                last_map_seq = 0;
                tokio::select! {
                    _ = wait_watch_true(&mut stop_rx) => break,
                    res = auth_rx.changed() => {
                        if res.is_err() {
                            break;
                        }
                    }
                }
                continue;
            };
            if auth.relay_map.map_seq != last_map_seq {
                last_map_seq = auth.relay_map.map_seq;
                node_cooldowns.clear();
                backoff = SIGNAL_RECONNECT_INITIAL_BACKOFF;
            }
            let nodes = auth.relay_map.sorted_nodes();
            if nodes.is_empty() {
                ctx.request_passport_refresh(true);
                sleep_or_signal_wakeup(backoff, &mut stop_rx, &mut auth_rx).await;
                backoff = (backoff * 2).min(SIGNAL_RECONNECT_MAX_BACKOFF);
                continue;
            }
            let now = Instant::now();
            node_cooldowns.retain(|_, until| *until > now);
            let mut chosen_opt: Option<RelayMapNode> = None;
            for offset in 0..nodes.len() {
                let idx = (node_cursor + offset) % nodes.len();
                let cand = nodes[idx];
                if !node_cooldowns.contains_key(&cand.id) {
                    node_cursor = idx;
                    chosen_opt = Some(cand.clone());
                    break;
                }
            }
            let Some(chosen) = chosen_opt else {
                let next_ready = nodes
                    .iter()
                    .filter_map(|n| node_cooldowns.get(&n.id).copied())
                    .min()
                    .unwrap_or_else(|| now + NODE_PROTO_MISMATCH_COOLDOWN);
                let wait = next_ready.saturating_duration_since(now).max(Duration::from_secs(1));
                sleep_or_signal_wakeup(wait, &mut stop_rx, &mut auth_rx).await;
                continue;
            };
            let connect_res = tokio::select! {
                biased;
                _ = wait_watch_true(&mut stop_rx) => break,
                res = connect_signal_and_send_presence(&ctx, &auth, &chosen, listen_addr, is_dual_stack) => res,
            };
            match connect_res {
                Ok(new_sess) => {
                    p2p_diag!(
                        ctx.diag_logger,
                        P2pDiagLevel::Info,
                        "signal_connected",
                        "node_id={} migrated=false",
                        sanitize_diag_token(&new_sess.node_id)
                    );
                    consecutive_node_failures = 0;
                    failed_nodes_in_cycle = 0;
                    backoff = SIGNAL_RECONNECT_INITIAL_BACKOFF;
                    presence_tick.reset();
                    active = Some(new_sess);
                }
                Err(err) => {
                    let (err_kind, http_status) = classify_relay_connect_err(&err);
                    p2p_diag!(
                        ctx.diag_logger,
                        P2pDiagLevel::Warn,
                        "signal_connect_failed",
                        "node_id={} err_kind={} http_status={}",
                        sanitize_diag_token(&chosen.id),
                        err_kind,
                        http_status
                    );
                    ctx.hub_runtime
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .relay_node_id = None;
                    if err.is_protocol_version_mismatch() {
                        node_cooldowns
                            .insert(chosen.id.clone(), Instant::now() + NODE_PROTO_MISMATCH_COOLDOWN);
                        consecutive_node_failures = 0;
                        node_cursor = node_cursor.wrapping_add(1);
                    } else if err.is_quota_or_fuse_rejected() {
                        let pause = Duration::from_secs(
                            err.retry_after_secs()
                                .unwrap_or(60)
                                .clamp(1, MAX_RETRY_AFTER_SECS),
                        );
                        node_cooldowns.insert(chosen.id.clone(), Instant::now() + pause);
                        consecutive_node_failures = 0;
                        node_cursor = node_cursor.wrapping_add(1);
                    } else if let Some(reject) = err.auth_reject_kind() {
                        match reject {
                            AuthRejectKind::PassportExpired
                            | AuthRejectKind::PassportSuperseded
                            | AuthRejectKind::AuthRevoked
                            | AuthRejectKind::Unauthorized => {
                                ctx.request_passport_refresh(false);
                            }
                        }
                        sleep_or_signal_wakeup(backoff, &mut stop_rx, &mut auth_rx).await;
                        backoff = (backoff * 2).min(SIGNAL_RECONNECT_MAX_BACKOFF);
                    } else {
                        consecutive_node_failures += 1;
                        if consecutive_node_failures >= 2 {
                            consecutive_node_failures = 0;
                            node_cursor = node_cursor.wrapping_add(1);
                            failed_nodes_in_cycle += 1;
                            if failed_nodes_in_cycle >= nodes.len() {
                                failed_nodes_in_cycle = 0;
                                ctx.request_passport_refresh(true);
                            }
                        }
                        sleep_or_signal_wakeup(backoff, &mut stop_rx, &mut auth_rx).await;
                        backoff = (backoff * 2).min(SIGNAL_RECONNECT_MAX_BACKOFF);
                    }
                }
            }
            continue;
        };

        tokio::select! {
            biased;
            _ = wait_watch_true(&mut stop_rx) => {
                break;
            }
            changed = auth_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let next_auth = auth_rx.borrow_and_update().clone();
                match next_auth {
                    None => {
                        pending_rotation_auth = None;
                        if let Some(mut old_sess) = active.take() {
                            p2p_diag!(
                                ctx.diag_logger,
                                P2pDiagLevel::Info,
                                "signal_disconnected",
                                "node_id={} close_code=1000 reason=auth_revoked",
                                sanitize_diag_token(&old_sess.node_id)
                            );
                            let _ = tokio::time::timeout(
                                Duration::from_millis(200),
                                old_sess.ws.close(1000, b"unlinked"),
                            )
                            .await;
                        }
                        ctx.hub_runtime
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .relay_node_id = None;
                    }
                    Some(new_auth) => {
                        let passport_changed = new_auth.passport.as_str() != sess.auth.passport.as_str();
                        let node_still_exists = new_auth.relay_map.find_node(&sess.node_id).is_some();
                        if passport_changed || !node_still_exists {
                            // Seamless rotation (`docs/ime-relay-design.md` §4.2): open a NEW
                            // `/signal` WS with the fresh Passport FIRST while keeping the old
                            // connection open so the server atomically migrates presence and
                            // closes the old socket with `4001 superseded` (zero offline gap!).
                            let target_node = new_auth
                                .relay_map
                                .find_node(&sess.node_id)
                                .cloned()
                                .or_else(|| new_auth.relay_map.sorted_nodes().first().copied().cloned());
                            if let Some(target_node) = target_node {
                                let rot_res = tokio::select! {
                                    biased;
                                    _ = wait_watch_true(&mut stop_rx) => break,
                                    res = connect_signal_and_send_presence(
                                        &ctx,
                                        &new_auth,
                                        &target_node,
                                        listen_addr,
                                        is_dual_stack,
                                    ) => res,
                                };
                                match rot_res {
                                    Ok(new_sess) => {
                                        pending_rotation_auth = None;
                                        presence_tick.reset();
                                        let migrated = new_sess.node_id != sess.node_id;
                                        p2p_diag!(
                                            ctx.diag_logger,
                                            P2pDiagLevel::Info,
                                            "signal_connected",
                                            "node_id={} migrated={}",
                                            sanitize_diag_token(&new_sess.node_id),
                                            migrated
                                        );
                                        if let Some(mut old_sess) = active.replace(new_sess)
                                            && migrated
                                        {
                                            p2p_diag!(
                                                ctx.diag_logger,
                                                P2pDiagLevel::Info,
                                                "signal_disconnected",
                                                "node_id={} close_code=1000 reason=migrated",
                                                sanitize_diag_token(&old_sess.node_id)
                                            );
                                            let _ = tokio::time::timeout(
                                                Duration::from_millis(200),
                                                old_sess.ws.close(1000, b"migrated"),
                                            )
                                            .await;
                                        }
                                    }
                                    Err(err) => {
                                        let (err_kind, http_status) =
                                            classify_relay_connect_err(&err);
                                        p2p_diag!(
                                            ctx.diag_logger,
                                            P2pDiagLevel::Warn,
                                            "signal_connect_failed",
                                            "node_id={} err_kind={} http_status={}",
                                            sanitize_diag_token(&target_node.id),
                                            err_kind,
                                            http_status
                                        );
                                        if err.auth_reject_kind().is_some() {
                                            ctx.request_passport_refresh(false);
                                        }
                                        if !node_still_exists {
                                            pending_rotation_auth = None;
                                            if let Some(mut old_sess) = active.take() {
                                                p2p_diag!(
                                                    ctx.diag_logger,
                                                    P2pDiagLevel::Warn,
                                                    "signal_disconnected",
                                                    "node_id={} close_code=1000 reason=node_removed",
                                                    sanitize_diag_token(&old_sess.node_id)
                                                );
                                                let _ = tokio::time::timeout(
                                                    Duration::from_millis(200),
                                                    old_sess.ws.close(1000, b"node_removed"),
                                                )
                                                .await;
                                            }
                                            ctx.hub_runtime
                                                .lock()
                                                .unwrap_or_else(PoisonError::into_inner)
                                                .relay_node_id = None;
                                        } else {
                                            // Keep existing healthy connection alive and retry
                                            // seamless Passport rotation on the next presence tick.
                                            sess.auth.relay_map = new_auth.relay_map.clone();
                                            pending_rotation_auth = Some(new_auth);
                                        }
                                    }
                                }
                            } else if !node_still_exists {
                                pending_rotation_auth = None;
                                if let Some(old_sess) = active.take() {
                                    p2p_diag!(
                                        ctx.diag_logger,
                                        P2pDiagLevel::Warn,
                                        "signal_disconnected",
                                        "node_id={} close_code=1000 reason=node_removed",
                                        sanitize_diag_token(&old_sess.node_id)
                                    );
                                }
                                ctx.hub_runtime
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .relay_node_id = None;
                            }
                        } else {
                            sess.auth.relay_map = new_auth.relay_map;
                        }
                    }
                }
            }
            _ = presence_tick.tick() => {
                if let Some(rot_auth) = pending_rotation_auth.clone() {
                    let target_node = rot_auth
                        .relay_map
                        .find_node(&sess.node_id)
                        .cloned()
                        .or_else(|| rot_auth.relay_map.sorted_nodes().first().copied().cloned());
                    if let Some(target_node) = target_node {
                        let rot_res = tokio::select! {
                            biased;
                            _ = wait_watch_true(&mut stop_rx) => break,
                            res = connect_signal_and_send_presence(
                                &ctx,
                                &rot_auth,
                                &target_node,
                                listen_addr,
                                is_dual_stack,
                            ) => res,
                        };
                        if let Ok(new_sess) = rot_res {
                            pending_rotation_auth = None;
                            presence_tick.reset();
                            let migrated = new_sess.node_id != sess.node_id;
                            p2p_diag!(
                                ctx.diag_logger,
                                P2pDiagLevel::Info,
                                "signal_connected",
                                "node_id={} migrated={}",
                                sanitize_diag_token(&new_sess.node_id),
                                migrated
                            );
                            if let Some(mut old_sess) = active.replace(new_sess)
                                && migrated
                            {
                                p2p_diag!(
                                    ctx.diag_logger,
                                    P2pDiagLevel::Info,
                                    "signal_disconnected",
                                    "node_id={} close_code=1000 reason=migrated",
                                    sanitize_diag_token(&old_sess.node_id)
                                );
                                let _ = tokio::time::timeout(
                                    Duration::from_millis(200),
                                    old_sess.ws.close(1000, b"migrated"),
                                )
                                .await;
                            }
                            continue;
                        }
                    }
                }
                let frame = build_host_presence_frame(
                    &ctx,
                    &sess.node,
                    sess.auth.allow_dev,
                    listen_addr,
                    is_dual_stack,
                )
                .await;
                if sess.ws.send_presence(&frame).await.is_err() {
                    let disconnected_node = sess.node_id.clone();
                    active = None;
                    p2p_diag!(
                        ctx.diag_logger,
                        P2pDiagLevel::Warn,
                        "signal_disconnected",
                        "node_id={} close_code=0 reason=presence_send_failed",
                        sanitize_diag_token(&disconnected_node)
                    );
                    ctx.hub_runtime
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .relay_node_id = None;
                }
            }
            ev = sess.ws.next_event() => {
                match ev {
                    Ok(SignalServerEvent::Welcome { node_id, .. }) => {
                        ctx.hub_runtime
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .relay_node_id = Some(node_id);
                    }
                    Ok(SignalServerEvent::Punch(sig)) => {
                        let now = Instant::now();
                        while recent_bursts
                            .front()
                            .is_some_and(|ts| now.saturating_duration_since(*ts) >= PUNCH_RATE_WINDOW)
                        {
                            recent_bursts.pop_front();
                        }
                        let (trusted, rate_limited, sent_targets, trigger_untrusted_refresh) =
                            if recent_bursts.len() < MAX_PUNCH_BURSTS_PER_WINDOW {
                                recent_bursts.push_back(now);
                                let parsed_from_id = parse_uuid_bytes(sig.from_device_id.trim()).ok();
                                let (allowed_ids, lan_key, self_id, is_linked, is_revoked) = {
                                    let _g = ctx
                                        .creds_lock
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner);
                                    ctx.env
                                        .credentials
                                        .load(&ctx.creds_path)
                                        .ok()
                                        .flatten()
                                        .filter(|b| b.device_token.is_some())
                                        .map(|b| {
                                            let rev = parsed_from_id
                                                .is_some_and(|id| b.revoked_peer_ids.contains(&id));
                                            (
                                                allowed_punch_device_ids(&b),
                                                b.lan_discovery_key,
                                                b.device_id,
                                                true,
                                                rev,
                                            )
                                        })
                                        .unwrap_or_default()
                                };
                                let (is_trusted, sent) = apply_punch_signal_v3(
                                    &sig,
                                    &allowed_ids,
                                    lan_key,
                                    self_id,
                                    &ctx.stun_mux_slot,
                                    &rt_handle,
                                );
                                let should_refresh = !is_trusted
                                    && is_linked
                                    && !is_revoked
                                    && parsed_from_id.is_some_and(|id| id != self_id);
                                (is_trusted, false, sent, should_refresh)
                            } else {
                                (false, true, 0, false)
                            };
                        if trigger_untrusted_refresh {
                            ctx.request_passport_refresh(false);
                        }
                        p2p_diag!(
                            ctx.diag_logger,
                            P2pDiagLevel::Info,
                            "punch_received",
                            "peer_id_short={} trusted={} rate_limited={} lan_cnt={} v6_cnt={} has_stun_v4={} peer_nat={} sent_targets={}",
                            short_hex_prefix_from_uuid_str(&sig.from_device_id),
                            trusted,
                            rate_limited,
                            sig.lan_addrs.len(),
                            sig.ipv6_addrs.len(),
                            !sig.stun_ipv4.trim().is_empty(),
                            NatType::from_wire_str(&sig.nat_type).as_str(),
                            sent_targets
                        );
                    }
                    Ok(SignalServerEvent::RelayInvite(invite)) => {
                        let allowed_peers = {
                            let _g = ctx
                                .creds_lock
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner);
                            ctx.env
                                .credentials
                                .load(&ctx.creds_path)
                                .ok()
                                .flatten()
                                .filter(|b| b.device_token.is_some())
                                .map(|b| allowed_relay_peers(&b))
                                .unwrap_or_default()
                        };
                        apply_relay_invites(
                            &ctx,
                            std::slice::from_ref(&invite),
                            &sess.auth.relay_map,
                            &allowed_peers,
                            &sess.auth.passport,
                            &rt_handle,
                            &stop_flag,
                        );
                    }
                    Ok(SignalServerEvent::PeerRevoked { proof: env })
                    | Ok(SignalServerEvent::UserRevoked { proof: env }) => {
                        let rev_ctx = ctx.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            handle_signed_revocation_proof(&rev_ctx, &env);
                        })
                        .await;
                    }
                    Ok(SignalServerEvent::DirUpdated { dir_seq }) => {
                        handle_dir_updated_signal(&ctx, dir_seq);
                    }
                    Ok(SignalServerEvent::Unknown) => {}
                    Err(err) => {
                        let disconnected_node = sess.node_id.clone();
                        let (lvl, close_code, reason) = classify_signal_disconnect(&err);
                        p2p_diag!(
                            ctx.diag_logger,
                            lvl,
                            "signal_disconnected",
                            "node_id={} close_code={} reason={}",
                            sanitize_diag_token(&disconnected_node),
                            close_code,
                            reason
                        );
                        active = None;
                        ctx.hub_runtime
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .relay_node_id = None;
                        match &err {
                            RelayError::Closed {
                                code: Some(WS_CLOSE_SUPERSEDED),
                                ..
                            } => {
                                sleep_or_signal_wakeup(
                                    Duration::from_millis(800),
                                    &mut stop_rx,
                                    &mut auth_rx,
                                )
                                .await;
                            }
                            RelayError::Closed {
                                code: Some(WS_CLOSE_PASSPORT_EXPIRED | WS_CLOSE_PASSPORT_SUPERSEDED),
                                ..
                            } => {
                                ctx.request_passport_refresh(false);
                                sleep_or_signal_wakeup(backoff, &mut stop_rx, &mut auth_rx).await;
                                backoff = (backoff * 2).min(SIGNAL_RECONNECT_MAX_BACKOFF);
                            }
                            RelayError::Closed {
                                code: Some(WS_CLOSE_PROTOCOL_MISMATCH),
                                ..
                            } => {
                                node_cooldowns.insert(
                                    disconnected_node,
                                    Instant::now() + NODE_PROTO_MISMATCH_COOLDOWN,
                                );
                                node_cursor = node_cursor.wrapping_add(1);
                            }
                            err @ RelayError::Closed {
                                code: Some(WS_CLOSE_DAILY_QUOTA_EXCEEDED | WS_CLOSE_MONTHLY_FUSE_TRIPPED),
                                ..
                            } => {
                                let secs = err
                                    .retry_after_secs()
                                    .unwrap_or(60)
                                    .clamp(1, MAX_RETRY_AFTER_SECS);
                                node_cooldowns.insert(
                                    disconnected_node,
                                    Instant::now() + Duration::from_secs(secs),
                                );
                                node_cursor = node_cursor.wrapping_add(1);
                            }
                            RelayError::Closed {
                                code: Some(WS_CLOSE_POLICY_VIOLATION),
                                reason,
                            } => {
                                if !reason.contains("presence_timeout") {
                                    // Zero-trust: verify revocation with authoritative `imehub`.
                                    ctx.request_passport_refresh(false);
                                }
                                sleep_or_signal_wakeup(backoff, &mut stop_rx, &mut auth_rx).await;
                                backoff = (backoff * 2).min(SIGNAL_RECONNECT_MAX_BACKOFF);
                            }
                            _ => {
                                sleep_or_signal_wakeup(backoff, &mut stop_rx, &mut auth_rx).await;
                                backoff = (backoff * 2).min(SIGNAL_RECONNECT_MAX_BACKOFF);
                            }
                        }
                    }
                }
            }
        }
    }
    drop(active);
}

pub const HOST_MODEL_ID_NEURAL_V1: &str = "cnime-host-neural";
pub const HOST_MODEL_VERSION_NEURAL_V1: &str = "1";
pub const HOST_COMPACT_NEURAL_RANK_WEIGHT: f32 = 1.15;

pub const HOST_MODEL_ID_NEURAL_V2: &str = "cnime-host-neural-v2";
pub const HOST_MODEL_VERSION_NEURAL_V2: &str = "2-w1.85";
pub const HOST_LARGE_NEURAL_RANK_WEIGHT: f32 = 1.85;

pub fn score_rank_request(req: &RankRequestPayload) -> RankResponsePayload {
    let started = Instant::now();
    let mut neural_scores_opt = None;
    let mut is_large_neural = false;
    if HOST_COMPUTE_TELEMETRY.has_neural_active()
        && let Some(neural_mtx) = PRIMARY_NEURAL.get()
    {
        let refs: Vec<&str> = req.candidates.iter().map(|c| c.text.as_str()).collect();
        if refs.len() <= ime_model_ort::MAX_NEURAL_CANDIDATES {
            let neural_started = Instant::now();
            if let Ok(mut model) = neural_mtx.lock() {
                is_large_neural = model.is_large_tier();
                if let Ok(neural_scores) = model.score(
                    &req.left_context,
                    &refs,
                    ime_model_ort::MAX_NEURAL_CONTEXT_TOKENS,
                ) && neural_scores.len() == req.candidates.len()
                    && neural_scores.iter().all(|s| s.is_finite())
                {
                    let neural_us =
                        u64::try_from(neural_started.elapsed().as_micros()).unwrap_or(u64::MAX);
                    HOST_COMPUTE_TELEMETRY.record_inference_sample(neural_us);
                    neural_scores_opt = Some(neural_scores);
                }
            }
        }
    }
    let has_lm = LATTICE_LM.get().is_some();
    score_rank_request_with(
        req,
        neural_scores_opt.as_deref(),
        is_large_neural,
        has_lm,
        started,
    )
}

fn score_rank_request_with(
    req: &RankRequestPayload,
    neural_scores: Option<&[f32]>,
    is_large_neural: bool,
    has_lm: bool,
    started: Instant,
) -> RankResponsePayload {
    let max_consumed = req
        .candidates
        .iter()
        .map(|c| c.consumed_input_bytes)
        .max()
        .unwrap_or(0);
    let mut scores: Vec<f32> = req.candidates.iter().map(|c| c.base_score).collect();

    // Only emit `"cnime-host-neural"` / `"cnime-host-neural-v2"` when `model.score(...)` actually
    // returned valid finite scores. Large tier (29.5M) uses weight 1.85 with explicit v2 model
    // identity so legacy clients fail-closed on cliff pruning without weight-inversion distortion.
    // On LM fallback (`"cnime-host-lm"`), do NOT re-add `0.70 * cont_lp` because the mobile client
    // already folded local `0.70 * char_lp` into `base_score`. Plain echo emits `"cnime-host-base"`.
    let (model_id, model_version) = if let Some(nl_scores) = neural_scores
        .filter(|s| s.len() == req.candidates.len() && s.iter().all(|v| v.is_finite()))
    {
        let (id, version, weight) = if is_large_neural {
            (
                HOST_MODEL_ID_NEURAL_V2,
                HOST_MODEL_VERSION_NEURAL_V2,
                HOST_LARGE_NEURAL_RANK_WEIGHT,
            )
        } else {
            (
                HOST_MODEL_ID_NEURAL_V1,
                HOST_MODEL_VERSION_NEURAL_V1,
                HOST_COMPACT_NEURAL_RANK_WEIGHT,
            )
        };
        for ((cand, slot), &nl) in req
            .candidates
            .iter()
            .zip(scores.iter_mut())
            .zip(nl_scores.iter())
        {
            if cand.consumed_input_bytes == max_consumed {
                *slot += weight * nl;
            }
        }
        (id, version)
    } else if has_lm {
        ("cnime-host-lm", "1")
    } else {
        ("cnime-host-base", "1")
    };

    if let Some(min_full_score) = req
        .candidates
        .iter()
        .zip(scores.iter())
        .filter(|(c, _)| c.consumed_input_bytes == max_consumed)
        .map(|(_, s)| *s)
        .reduce(f32::min)
    {
        for (idx, (cand, slot)) in req.candidates.iter().zip(scores.iter_mut()).enumerate() {
            if cand.consumed_input_bytes < max_consumed {
                *slot = min_full_score - 1.0 - (idx as f32) * 1e-3;
            }
        }
    }

    let payload_scores = req
        .candidates
        .iter()
        .zip(scores)
        .map(|(cand, score)| RankScorePayload {
            stable_id: cand.stable_id,
            score,
        })
        .collect();
    let inference_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    RankResponsePayload {
        context_epoch: req.context_epoch,
        pool_revision: req.pool_revision,
        model_id: model_id.to_owned(),
        model_version: model_version.to_owned(),
        inference_us,
        scores: payload_scores,
    }
}

fn resolve_pairing_addr_for_socket(listen_addr: SocketAddr, is_dual_stack: bool) -> SocketAddr {
    if listen_addr.is_ipv6() && listen_addr.ip().is_unspecified() && is_dual_stack {
        let v4 = resolve_pairing_addr(SocketAddr::from((Ipv4Addr::UNSPECIFIED, listen_addr.port())));
        if !v4.ip().is_loopback() && !v4.ip().is_unspecified() {
            return v4;
        }
    }
    resolve_pairing_addr(listen_addr)
}

/// Picks a routable interface IP for QR pairing when listening on a wildcard address (`0.0.0.0` or `::`),
/// using OS routing lookup via `UdpSocket::connect` (zero packets sent over UDP).
fn resolve_pairing_addr(listen_addr: SocketAddr) -> SocketAddr {
    if !listen_addr.ip().is_unspecified() {
        return listen_addr;
    }
    let ip = match listen_addr {
        SocketAddr::V4(_) => UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
            .and_then(|sock| {
                // RFC 5737 TEST-NET-1: `connect` on UDP only selects the default outbound interface IP.
                sock.connect(SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 80)))?;
                sock.local_addr()
            })
            .ok()
            .map(|a| a.ip())
            .filter(|ip| !ip.is_unspecified())
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        SocketAddr::V6(_) => UdpSocket::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)))
            .and_then(|sock| {
                // RFC 3849 documentation IPv6 prefix.
                sock.connect(SocketAddr::from((Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1), 80)))?;
                sock.local_addr()
            })
            .ok()
            .map(|a| a.ip())
            .filter(|ip| !ip.is_unspecified())
            .unwrap_or(IpAddr::V6(Ipv6Addr::LOCALHOST)),
    };
    SocketAddr::new(ip, listen_addr.port())
}

pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ime_p2p_quic::{
        ClientSigningKey, DOMAIN_PEER_DIRECTORY, DOMAIN_RELAY_MAP, DOMAIN_REVOCATION_PROOF,
        EnvelopeError, P2pClient, PeerDirectoryDeviceWire, PeerDirectoryWire, RELAY_WS_PATH_PREFIX,
        RelayMapWire, RevocationProofWire, compute_pair_request_proof, encode_b64url,
        export_pairing_ekm, is_valid_relay_session_id, sign_envelope, verify_peer_directory,
        verify_relay_map,
    };

    fn make_hub_trusted_peer(
        id: [u8; 16],
        name: &str,
        pk_id: &MlDsa87Identity,
    ) -> TrustedPeer {
        let pk = pk_id.public_key_bytes().to_vec();
        let sha = sha384_bytes(&pk).to_vec();
        TrustedPeer {
            device_id: id,
            device_name: name.to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: sha,
            mldsa87_pubkey: pk,
            mdns_secret: None,
            hub_only: true,
            in_cloud_directory: true,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        }
    }

    fn make_dir_device(
        id: [u8; 16],
        name: &str,
        platform: &str,
        can_serve_compute: bool,
        pk_id: &MlDsa87Identity,
    ) -> PeerDirectoryDeviceWire {
        PeerDirectoryDeviceWire {
            device_id: format_uuid(&id),
            device_name: name.to_owned(),
            platform: platform.to_owned(),
            can_serve_compute,
            mldsa87_pubkey_b64: BASE64_STD.encode(pk_id.public_key_bytes()),
            pubkey_sha384_hex: encode_hex(&pk_id.fingerprint_sha384()),
            passport_gen: 1,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
        }
    }

    fn make_test_passport(tag: &str, exp_unix: i64) -> String {
        let payload = format!(
            r#"{{"v":2,"pv":2,"kid":"rk-1","uid":"{}","did":"{}","srv":true,"pk":"{}","gen":1,"ue":1,"iat":{},"exp":{}}}"#,
            format_uuid(&[0x09; 16]),
            format_uuid(&[0x01; 16]),
            encode_b64url(&[0xAA_u8; 48]),
            exp_unix.saturating_sub(86_400),
            exp_unix
        );
        let mut sig = [0x2A_u8; 64];
        for (i, b) in tag.as_bytes().iter().take(16).enumerate() {
            sig[i] ^= *b;
        }
        format!(
            "v2.rk-1.{}.{}",
            encode_b64url(payload.as_bytes()),
            encode_b64url(&sig)
        )
    }

    fn make_signed_test_relay_map(
        sk: &ClientSigningKey,
        node_id: &str,
        http_base_url: &str,
        map_seq: i64,
    ) -> (VerifiedRelayMap, SignedEnvelope) {
        let ws_base = http_base_url.replacen("http://", "ws://", 1);
        let wire = RelayMapWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            map_seq,
            generated_at: now_unix_secs(),
            nodes: vec![RelayMapNode {
                id: node_id.to_owned(),
                region: "test-local".to_owned(),
                signal_base_url: http_base_url.to_owned(),
                relay_ws_base_url: ws_base,
                stun_addrs: Vec::new(),
                udp_relay_addr: String::new(),
                priority: 100,
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
            }],
        };
        let env = sign_envelope(DOMAIN_RELAY_MAP, &wire, &[sk]).unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let verified = verify_relay_map(&env, &ks, true).unwrap();
        (verified, env)
    }

    fn write_mock_ws_upgrade(stream: &mut std::net::TcpStream, ws_key: &str) {
        let accept = mock_ws_accept_header(ws_key);
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\
             \r\n"
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
    }

    fn write_mock_ws_text(stream: &mut std::net::TcpStream, text: &str) {
        let bytes = text.as_bytes();
        let mut frame = Vec::with_capacity(4 + bytes.len());
        frame.push(0x81);
        if bytes.len() < 126 {
            frame.push(bytes.len() as u8);
        } else {
            frame.push(126);
            frame.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(bytes);
        let _ = stream.write_all(&frame);
        let _ = stream.flush();
    }

    fn write_mock_ws_close(stream: &mut std::net::TcpStream, code: u16, reason: &str) {
        let mut payload = Vec::with_capacity(2 + reason.len());
        payload.extend_from_slice(&code.to_be_bytes());
        payload.extend_from_slice(reason.as_bytes());
        let mut frame = Vec::with_capacity(2 + payload.len());
        frame.push(0x88);
        frame.push(payload.len() as u8);
        frame.extend_from_slice(&payload);
        let _ = stream.write_all(&frame);
        let _ = stream.flush();
    }

    fn read_mock_ws_client_text(stream: &mut std::net::TcpStream) -> Option<String> {
        use std::io::Read;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let mut hdr = [0_u8; 2];
        stream.read_exact(&mut hdr).ok()?;
        let masked = (hdr[1] & 0x80) != 0;
        let mut len = usize::from(hdr[1] & 0x7F);
        if len == 126 {
            let mut ext = [0_u8; 2];
            stream.read_exact(&mut ext).ok()?;
            len = usize::from(u16::from_be_bytes(ext));
        }
        let mut mask = [0_u8; 4];
        if masked {
            stream.read_exact(&mut mask).ok()?;
        }
        let mut data = vec![0_u8; len];
        stream.read_exact(&mut data).ok()?;
        if masked {
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= mask[i % 4];
            }
        }
        String::from_utf8(data).ok()
    }

    #[test]
    fn peer_directory_sync_protects_qr_peer_filters_revoked_and_rejects_rollback_and_cross_uid() {
        let sk = ClientSigningKey::generate("ck-test").unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let self_id = MlDsa87Identity::generate().unwrap();
        let qr_id = MlDsa87Identity::generate().unwrap();
        let attacker_id = MlDsa87Identity::generate().unwrap();
        let hub_old_id = MlDsa87Identity::generate().unwrap();
        let hub_new_id = MlDsa87Identity::generate().unwrap();
        let revoked_id = MlDsa87Identity::generate().unwrap();

        let uid = [0x09; 16];
        let other_uid = [0x0A; 16];
        let real_self_uuid = [0x99; 16];
        let qr_uuid = [0x11; 16];
        let hub_uuid = [0x22; 16];
        let rev_uuid = [0x33; 16];

        let mut creds = DeviceCredentialsBlob::new_unlinked(real_self_uuid, &self_id);
        creds.user_id = Some(uid);
        creds.user_epoch = 1;
        creds.dir_seq = 1;

        let qr_secret = [0x77; MDNS_SECRET_BYTES];
        creds.trusted_peers.push(TrustedPeer {
            device_id: qr_uuid,
            device_name: "QR-Phone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: qr_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: qr_id.public_key_bytes().to_vec(),
            mdns_secret: Some(qr_secret),
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        creds
            .trusted_peers
            .push(make_hub_trusted_peer(hub_uuid, "Hub-Old", &hub_old_id));
        creds.record_revoked_peer(rev_uuid, &revoked_id.fingerprint_sha384());

        let dir_wire = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 2,
            lan_discovery_key_b64: encode_b64url(&[0x55; 32]),
            issued_at: now_unix_secs(),
            devices: vec![
                make_dir_device(real_self_uuid, "My-PC", "windows", true, &self_id),
                // Attacker tries to overwrite QR-paired device_id with attacker's pubkey -> REJECTED!
                make_dir_device(qr_uuid, "Evil-Overwrite", "android", false, &attacker_id),
                // Authoritative cloud directory promotes the same ML-DSA-87 QR peer to its cloud device_id
                // while preserving !hub_only LAN trust and mdns_secret (P0-1 unified identity promotion).
                make_dir_device([0x44; 16], "QR-Phone-Cloud", "android", false, &qr_id),
                // Revoked pubkey under brand-new device_id -> REJECTED!
                make_dir_device([0x55; 16], "Revoked-Reborn", "android", false, &revoked_id),
                // Legitimate Hub-only peer rotates its pubkey -> old pubkey evicted, stays hub_only=true!
                make_dir_device(hub_uuid, "Hub-New", "android", false, &hub_new_id),
            ],
        };
        let env = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir_wire, &[&sk]).unwrap();
        let verified = verify_peer_directory(&env, &ks, Some(uid)).unwrap();

        let out = apply_verified_peer_directory(&mut creds, &verified, false).unwrap();
        let ApplyPeerDirOutcome::Applied { evicted_pubkeys, .. } = out else {
            panic!("expected Applied outcome");
        };
        assert!(evicted_pubkeys.contains(&hub_old_id.public_key_array()));
        assert!(!evicted_pubkeys.contains(&qr_id.public_key_array()));
        assert_eq!(creds.trusted_peers.len(), 2);
        assert_eq!(creds.dir_seq, 2);
        assert_eq!(creds.lan_discovery_key, Some([0x55; 32]));

        assert!(
            creds
                .trusted_peers
                .iter()
                .all(|p| p.mldsa87_pubkey != attacker_id.public_key_bytes()),
            "same-device_id / different-pubkey collision must still be rejected"
        );
        let qr_after = creds
            .trusted_peers
            .iter()
            .find(|p| p.device_id == [0x44; 16])
            .expect("unrevoked QR peer with identical ML-DSA-87 pubkey must smoothly upgrade device_id");
        assert!(!qr_after.hub_only);
        assert_eq!(qr_after.device_name, "QR-Phone-Cloud");
        assert_eq!(qr_after.mldsa87_pubkey, qr_id.public_key_bytes());
        assert_eq!(qr_after.mdns_secret, Some(qr_secret));

        let hub_after = creds.trusted_peers.iter().find(|p| p.device_id == hub_uuid).unwrap();
        assert!(hub_after.hub_only);
        assert_eq!(hub_after.mldsa87_pubkey, hub_new_id.public_key_bytes());

        // Rollback (`dir_seq = 1 < 2`) MUST be rejected!
        let mut stale_wire = dir_wire.clone();
        stale_wire.dir_seq = 1;
        let stale_env = sign_envelope(DOMAIN_PEER_DIRECTORY, &stale_wire, &[&sk]).unwrap();
        let stale_dir = verify_peer_directory(&stale_env, &ks, Some(uid)).unwrap();
        assert_eq!(
            apply_verified_peer_directory(&mut creds, &stale_dir, false),
            Err(EnvelopeError::RollbackRejected)
        );

        // Cross-UID MUST be rejected!
        let mut other_wire = dir_wire;
        other_wire.uid = format_uuid(&other_uid);
        other_wire.dir_seq = 3;
        let other_env = sign_envelope(DOMAIN_PEER_DIRECTORY, &other_wire, &[&sk]).unwrap();
        assert_eq!(
            verify_peer_directory(&other_env, &ks, Some(uid)),
            Err(EnvelopeError::UidMismatch)
        );
    }

    #[test]
    fn hub_account_status_is_read_only_and_unpair_records_sha_and_rotates_mdns_secret() {
        let store = Arc::new(InMemoryCredentialsStore::default());
        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let dir = PathBuf::from("mem-ro-test");
        let switch = P2pSwitch::new(dir.clone(), "127.0.0.1:0".parse().unwrap(), env);
        let status = switch.hub_account_status().unwrap();
        assert!(!status.linked);
        assert!(status.device_id_hex.is_empty());
        // Must NOT initialize credentials on disk/store!
        assert!(store.load(&dir.join(store.credentials_filename())).unwrap().is_none());

        // Seed a paired phone, unpair it, and verify both device_id + pubkey_sha384 are revoked
        // and `mdns_secret` rotated.
        let self_id = MlDsa87Identity::generate().unwrap();
        let phone_id = MlDsa87Identity::generate().unwrap();
        let phone_uuid = [0xAB; 16];
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &self_id);
        let orig_secret = blob.mdns_secret.unwrap();
        blob.trusted_peers.push(TrustedPeer {
            device_id: phone_uuid,
            device_name: "Pixel".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: phone_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: phone_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        store.save(&dir.join(store.credentials_filename()), &blob).unwrap();

        assert!(switch.unpair_phone(&encode_hex(&phone_uuid)).unwrap());
        let after = store.load(&dir.join(store.credentials_filename())).unwrap().unwrap();
        assert!(after.trusted_peers.is_empty());
        assert!(after.is_peer_revoked(&phone_uuid, &[0; SHA384_BYTES]));
        assert!(after.is_peer_revoked(&[0; 16], &phone_id.fingerprint_sha384()));
        assert_ne!(after.mdns_secret.unwrap(), orig_secret);
    }

    #[test]
    fn begin_pairing_window_overflow_and_dynamic_expiry_message() {
        let dir = PathBuf::from("mem-ttl-test");
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
        .unwrap();
        assert!(bridge.begin_pairing_window(Duration::MAX).is_err());
        let _ = bridge.begin_pairing_window(Duration::from_millis(50)).unwrap();
        std::thread::sleep(Duration::from_millis(80));
        match bridge.poll_pairing_state() {
            PairingPollView::Burned { reason } => {
                assert!(reason.contains("1 秒"), "unexpected reason: {reason}");
                assert!(!reason.contains("120 秒"));
            }
            other => panic!("expected Burned, got {other:?}"),
        }
        bridge.stop();
    }

    #[tokio::test]
    async fn pairing_single_bad_proof_burns_window_and_blocks_second_attempt() {
        let dir = PathBuf::from("mem-burn-test");
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
        .unwrap();
        let ticket_view = bridge.begin_pairing_window(Duration::from_secs(60)).unwrap();
        let ticket = QrPairingTicket::from_uri(&ticket_view.uri).unwrap();
        let server_addr = bridge.listen_addr();

        let mob_id = MlDsa87Identity::generate().unwrap();
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PairingFingerprint {
                expected_sha384: ticket.fingerprint_sha384,
                learned_pubkey: Arc::new(Mutex::new(None)),
            },
        )
        .unwrap();

        // 1st attempt: wrong proof -> MUST immediately burn window!
        let bad_conn = client.connect(server_addr).await.unwrap();
        let (mut s, _r) = bad_conn.open_bi().await.unwrap();
        let bad_req = PairRequestV3 {
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            device_id_hex: "11".repeat(16),
            device_name: "Attacker".to_owned(),
            platform: PlatformKind::Android,
            proof_b64: encode_proof_b64(&[0xEE; SHA384_BYTES]),
        };
        write_envelope_frame(
            &mut s,
            &SyncEnvelope {
                kind: PAIR_REQUEST_KIND.to_owned(),
                revision: 3,
                body: serde_json::to_string(&bad_req).unwrap(),
            },
        )
        .await
        .unwrap();
        s.finish().unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), bad_conn.closed()).await;

        let mut burned = false;
        for _ in 0..20 {
            if matches!(bridge.poll_pairing_state(), PairingPollView::Burned { .. }) {
                burned = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(burned, "single bad proof must burn pairing window");
        assert!(
            bridge
                .ctx
                .as_ref()
                .unwrap()
                .trust_state
                .lock()
                .unwrap()
                .active_pairing
                .is_none()
        );

        // 2nd attempt with a VALID proof on the same ticket MUST be rejected!
        if let Ok(Ok(c2)) =
            tokio::time::timeout(Duration::from_millis(800), client.connect(server_addr)).await
        {
            let closed = tokio::time::timeout(Duration::from_secs(1), c2.accept_uni()).await;
            assert!(!matches!(closed, Ok(Ok(_))), "burned window must reject 2nd attempt");
        }

        client.close();
        bridge.stop();
    }

    #[tokio::test]
    async fn pairing_concurrent_second_request_does_not_overwrite_confirm_sas() {
        let dir = PathBuf::from("mem-confirm-race");
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
        .unwrap();
        let ticket_view = bridge.begin_pairing_window(Duration::from_secs(60)).unwrap();
        let ticket = QrPairingTicket::from_uri(&ticket_view.uri).unwrap();
        let server_addr = bridge.listen_addr();

        let mob1 = MlDsa87Identity::generate().unwrap();
        let mob2 = MlDsa87Identity::generate().unwrap();
        let c1 = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob1,
            TrustPolicy::PairingFingerprint {
                expected_sha384: ticket.fingerprint_sha384,
                learned_pubkey: Arc::new(Mutex::new(None)),
            },
        )
        .unwrap();
        let c2 = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob2,
            TrustPolicy::PairingFingerprint {
                expected_sha384: ticket.fingerprint_sha384,
                learned_pubkey: Arc::new(Mutex::new(None)),
            },
        )
        .unwrap();

        // Both connect while window is still open and wait until both hold active quarantine slots.
        let conn1 = c1.connect(server_addr).await.unwrap();
        let conn2 = c2.connect(server_addr).await.unwrap();
        let trust_ref = Arc::clone(&bridge.ctx.as_ref().unwrap().unified_trust);
        for _ in 0..40 {
            if trust_ref
                .lock()
                .unwrap()
                .active_pairing
                .as_ref()
                .is_some_and(|w| w.active_quarantined == 2)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(
            trust_ref
                .lock()
                .unwrap()
                .active_pairing
                .as_ref()
                .map(|w| w.active_quarantined),
            Some(2),
            "both quarantined connections must enter handle_quarantined_connection"
        );

        // Send valid PairRequestV3 from client 1 first.
        let send_valid = |conn: &P2pConnection, id: &MlDsa87Identity, hex_id: &str, name: &str| {
            let ekm = export_pairing_ekm(conn, &ticket.nonce).unwrap();
            let proof = compute_pair_request_proof(
                &ticket.nonce,
                &ekm,
                &id.fingerprint_sha384(),
                &ticket.fingerprint_sha384,
            );
            PairRequestV3 {
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
                device_id_hex: hex_id.to_owned(),
                device_name: name.to_owned(),
                platform: PlatformKind::Android,
                proof_b64: encode_proof_b64(&proof),
            }
        };
        let req1 = send_valid(&conn1, &mob1, &"aa".repeat(16), "FirstPhone");
        let (mut s1, mut r1) = conn1.open_bi().await.unwrap();
        write_envelope_frame(
            &mut s1,
            &SyncEnvelope {
                kind: PAIR_REQUEST_KIND.to_owned(),
                revision: 3,
                body: serde_json::to_string(&req1).unwrap(),
            },
        )
        .await
        .unwrap();
        s1.finish().unwrap();

        let (first_req_id, first_name) = {
            let mut found = None;
            for _ in 0..40 {
                if let PairingPollView::ConfirmSas {
                    request_id,
                    device_name,
                    ..
                } = bridge.poll_pairing_state()
                {
                    found = Some((request_id, device_name));
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            found.expect("first request must enter ConfirmSas")
        };
        assert_eq!(first_name, "FirstPhone");

        // Now client 2 sends a valid PairRequestV3: must NOT overwrite ConfirmSas!
        let req2 = send_valid(&conn2, &mob2, &"bb".repeat(16), "SecondPhone");
        let (mut s2, _r2) = conn2.open_bi().await.unwrap();
        let _ = write_envelope_frame(
            &mut s2,
            &SyncEnvelope {
                kind: PAIR_REQUEST_KIND.to_owned(),
                revision: 3,
                body: serde_json::to_string(&req2).unwrap(),
            },
        )
        .await;
        let _ = s2.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), conn2.closed()).await;

        match bridge.poll_pairing_state() {
            PairingPollView::ConfirmSas {
                request_id,
                device_name,
                ..
            } => {
                assert_eq!(request_id, first_req_id);
                assert_eq!(device_name, "FirstPhone");
            }
            other => panic!("ConfirmSas must stay intact for FirstPhone, got {other:?}"),
        }

        // Approving client 1 succeeds cleanly.
        bridge.respond_pairing(first_req_id, true).unwrap();
        let ack_env = tokio::time::timeout(
            Duration::from_secs(2),
            read_envelope_frame(&mut r1, MAX_PAIRING_ENVELOPE_BYTES),
        )
        .await
        .unwrap()
        .unwrap();
        let ack: PairAckV3 = serde_json::from_str(&ack_env.body).unwrap();
        assert_eq!(ack.protocol_version, CNIME_NET_PROTOCOL_VERSION);
        assert!(ack.accepted);

        c1.close();
        c2.close();
        bridge.stop();
    }

    #[test]
    fn punch_target_filter_enforces_trusted_sender_and_ip_port_policy() {
        let trusted_id = [0x12; 16];
        let unknown_id = [0x99; 16];
        let mut allowed = HashSet::new();
        allowed.insert(trusted_id);

        let signals = vec![
            PunchSignal {
                from_device_id: format_uuid(&unknown_id),
                lan_addrs: vec!["203.0.113.10:41890".to_owned()],
                ipv6_addrs: Vec::new(),
                stun_ipv4: String::new(),
                nat_type: "cone".to_owned(),
                sent_at: String::new(),
            },
            PunchSignal {
                from_device_id: format_uuid(&trusted_id),
                lan_addrs: vec![
                    "127.0.0.1:41890".to_owned(),
                    "0.0.0.0:41890".to_owned(),
                    "169.254.1.2:41890".to_owned(),
                    "255.255.255.255:41890".to_owned(),
                    "224.0.0.1:41890".to_owned(),
                    "198.18.0.1:41890".to_owned(),
                    "198.19.255.254:41890".to_owned(),
                    "203.0.113.20:0".to_owned(),
                    "203.0.113.20:53".to_owned(),
                    "203.0.113.20:41890".to_owned(),
                ],
                ipv6_addrs: vec![
                    "[::1]:41890".to_owned(),
                    "[::]:41890".to_owned(),
                    "[ff02::1]:41890".to_owned(),
                    "[::ffff:127.0.0.1]:41890".to_owned(),
                    "[::ffff:0.0.0.0]:41890".to_owned(),
                    "[::ffff:169.254.1.2]:41890".to_owned(),
                    "[::ffff:255.255.255.255]:41890".to_owned(),
                    "[::ffff:224.0.0.1]:41890".to_owned(),
                    "[::ffff:198.18.0.1]:41890".to_owned(),
                    "[::ffff:198.19.255.254]:41890".to_owned(),
                    "[::ffff:203.0.113.20]:41890".to_owned(),
                    "[2001:db8::5]:41890".to_owned(),
                ],
                stun_ipv4: "198.51.100.7:50000".to_owned(),
                nat_type: "cone".to_owned(),
                sent_at: String::new(),
            },
        ];
        let targets = filter_punch_targets(&signals, &allowed, false);
        assert_eq!(
            targets,
            vec![
                "198.51.100.7:50000".parse::<SocketAddr>().unwrap(),
                "203.0.113.20:41890".parse::<SocketAddr>().unwrap(),
                "[::ffff:203.0.113.20]:41890".parse::<SocketAddr>().unwrap(),
                "[2001:db8::5]:41890".parse::<SocketAddr>().unwrap(),
            ]
        );
        for blocked in [
            "198.18.0.1:41890",
            "198.19.255.254:41890",
            "[::ffff:198.18.0.1]:41890",
            "[::ffff:198.19.255.254]:41890",
        ] {
            let addr: SocketAddr = blocked.parse().unwrap();
            assert!(
                !is_allowed_punch_target_with_policy(addr, false),
                "must reject virtual relay address {addr} when allow_test_local=false"
            );
            assert!(
                !is_allowed_punch_target_with_policy(addr, true),
                "must reject virtual relay address {addr} even when allow_test_local=true"
            );
        }
    }

    #[test]
    fn respond_pending_lua_rejects_bidi_and_applies_before_writing_disk() {
        let dir = std::env::temp_dir().join(format!("cnime-lua-sec-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let apply_calls = Arc::new(AtomicU64::new(0));
        let fail_apply = Arc::new(AtomicBool::new(true));
        let calls_cb = Arc::clone(&apply_calls);
        let fail_cb = Arc::clone(&fail_apply);
        let lua_hook: LuaApplyHandler = Arc::new(move |_| {
            calls_cb.fetch_add(1, Ordering::Relaxed);
            if fail_cb.load(Ordering::Acquire) {
                Err("simulated apply failure".to_owned())
            } else {
                Ok(())
            }
        });
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            None,
            Some(lua_hook),
            None,
        )
        .unwrap();
        let ctx = bridge.ctx.as_ref().unwrap();
        let rules_path = dir.join("rules.lua");

        // 1. BiDi script must fail and never touch disk or apply callback.
        let bidi = "function on_candidates(ctx, list) return list end -- \u{202E}evil";
        let bidi_sha = encode_hex(&sha384_bytes(bidi.as_bytes()));
        *ctx.pending_lua.lock().unwrap() = Some(PendingLuaView {
            from_device_name: "Phone".to_owned(),
            sha384_hex: bidi_sha.clone(),
            script: bidi.to_owned(),
        });
        assert!(bridge.respond_pending_lua(true, &bidi_sha).is_err());
        assert!(ctx.pending_lua.lock().unwrap().is_none());
        assert!(!rules_path.exists());
        assert_eq!(apply_calls.load(Ordering::Relaxed), 0);

        // 2. Failing `lua_apply` must NOT write `rules.lua` to disk.
        let good = "function on_candidates(ctx, list) return list end";
        let good_sha = encode_hex(&sha384_bytes(good.as_bytes()));
        *ctx.pending_lua.lock().unwrap() = Some(PendingLuaView {
            from_device_name: "Phone".to_owned(),
            sha384_hex: good_sha.clone(),
            script: good.to_owned(),
        });
        assert!(bridge.respond_pending_lua(true, &good_sha).is_err());
        assert!(!rules_path.exists());
        assert_eq!(apply_calls.load(Ordering::Relaxed), 1);

        // 3. Succeeding `lua_apply` writes `rules.lua` atomically and double-respond returns false.
        fail_apply.store(false, Ordering::Release);
        *ctx.pending_lua.lock().unwrap() = Some(PendingLuaView {
            from_device_name: "Phone".to_owned(),
            sha384_hex: good_sha.clone(),
            script: good.to_owned(),
        });
        assert!(bridge.respond_pending_lua(true, &good_sha).unwrap());
        assert_eq!(fs::read_to_string(&rules_path).unwrap(), good);
        assert!(!bridge.respond_pending_lua(true, &good_sha).unwrap());

        bridge.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    fn read_mock_http_request(stream: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut raw = Vec::with_capacity(4096);
        let mut chunk = [0_u8; 4096];
        let mut expected_total: Option<usize> = None;
        let mut chunked_body_start: Option<usize> = None;
        loop {
            if let Some(target) = expected_total
                && raw.len() >= target
            {
                break;
            }
            if let Some(start) = chunked_body_start
                && raw[start..].windows(5).any(|w| w == b"0\r\n\r\n")
            {
                break;
            }
            if raw.len() >= 128 * 1024 {
                break;
            }
            let Ok(n) = stream.read(&mut chunk) else {
                break;
            };
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
            if expected_total.is_none()
                && chunked_body_start.is_none()
                && let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n")
            {
                let hdr_text = String::from_utf8_lossy(&raw[..hdr_end]);
                let is_chunked = hdr_text.lines().any(|l| {
                    l.split_once(':').is_some_and(|(k, v)| {
                        k.trim().eq_ignore_ascii_case("Transfer-Encoding")
                            && v.to_ascii_lowercase().contains("chunked")
                    })
                });
                if is_chunked {
                    chunked_body_start = Some(hdr_end + 4);
                } else {
                    let content_len = hdr_text
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case("Content-Length")
                                .then(|| v.trim().parse::<usize>().ok())?
                        })
                        .unwrap_or(0);
                    expected_total = Some(hdr_end + 4 + content_len);
                }
            }
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    fn write_mock_http_response(stream: &mut std::net::TcpStream, status: &str, body: &str) {
        use std::io::Read;
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut drain = [0_u8; 64];
        while matches!(stream.read(&mut drain), Ok(n) if n > 0) {}
    }

    #[test]
    fn hub_401_unauthorized_clears_token_and_hub_only_peers() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = read_mock_http_request(&mut stream);
                        let body = r#"{"error":{"code":"unauthorized","message":"revoked"}}"#;
                        write_mock_http_response(&mut stream, "401 Unauthorized", body);
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from("mem-401-test");
        let self_id = MlDsa87Identity::generate().unwrap();
        let hub_peer_id = MlDsa87Identity::generate().unwrap();
        let qr_peer_id = MlDsa87Identity::generate().unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &self_id);
        blob.hub_base_url = base_url;
        blob.device_token = Some([0x7E; DEVICE_TOKEN_BYTES]);
        blob.trusted_peers
            .push(make_hub_trusted_peer([0x22; 16], "HubPeer", &hub_peer_id));
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x33; 16],
            device_name: "QrPeer".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: qr_peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: qr_peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        let creds_path = dir.join(store.credentials_filename());
        store.save(&creds_path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
        .unwrap();

        let mut cleared = false;
        for _ in 0..40 {
            let cur = store.load(&creds_path).unwrap().unwrap();
            if cur.device_token.is_none() {
                assert_eq!(cur.trusted_peers.len(), 1);
                assert_eq!(cur.trusted_peers[0].device_id, [0x33; 16]);
                cleared = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(cleared, "HTTP 401 must clear device_token and hub_only peers while preserving QR peers");
        let pinned = bridge.ctx.as_ref().unwrap().trust_state.lock().unwrap().pinned_pubkeys.clone();
        assert_eq!(pinned, vec![qr_peer_id.public_key_array()]);

        bridge.stop();
        done.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[test]
    fn hub_workers_do_not_retain_crdt_or_lua_handlers_and_exit_promptly_on_stop() {
        let dir = PathBuf::from("mem-hub-drop-test");
        let crdt_marker = Arc::new(AtomicU64::new(0));
        let lua_marker = Arc::new(AtomicU64::new(0));
        let crdt_cb_ref = Arc::clone(&crdt_marker);
        let lua_cb_ref = Arc::clone(&lua_marker);
        let crdt_sync: CrdtSyncHandler = Arc::new(move |_| {
            crdt_cb_ref.fetch_add(1, Ordering::Relaxed);
            Ok(CrdtSyncV3Response::Ok {
                changed: false,
                digest: SyncDigestV2 {
                    store_id_hex: "00".repeat(16),
                    clear_epoch: 0,
                    clear_all_epoch: 0,
                    persisted_mutation_seq: 0,
                    next_mutation_seq: 0,
                },
                outgoing_chunks_v2: Vec::new(),
                batch_max_seq: 0,
                has_more: false,
            })
        });
        let crdt_weak = Arc::downgrade(&crdt_sync);
        let lua_apply: LuaApplyHandler = Arc::new(move |_| {
            lua_cb_ref.fetch_add(1, Ordering::Relaxed);
            Ok(())
        });
        let lua_weak = Arc::downgrade(&lua_apply);

        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            Some(crdt_sync),
            Some(lua_apply),
            None,
        )
        .unwrap();
        let workers_alive = Arc::clone(&bridge.ctx.as_ref().unwrap().hub_workers_alive);
        // Wait briefly so both Hub worker threads enter Condvar wait.
        thread::sleep(Duration::from_millis(20));
        // Only `bridge.ctx` + Tokio `loop_ctx` (2 refs) may hold the handler Arcs; neither Hub
        // worker thread may retain a clone (which would bump strong_count to 3 or 4).
        assert_eq!(crdt_weak.strong_count(), 2);
        assert_eq!(lua_weak.strong_count(), 2);
        assert_eq!(Arc::strong_count(&crdt_marker), 2);
        assert_eq!(Arc::strong_count(&lua_marker), 2);

        let started = Instant::now();
        bridge.stop();
        let elapsed = started.elapsed();
        drop(bridge);

        assert_eq!(*workers_alive.0.lock().unwrap(), 0, "both Hub workers must exit promptly");
        assert!(elapsed < Duration::from_millis(500), "stop() took too long: {elapsed:?}");
        assert_eq!(crdt_weak.strong_count(), 0);
        assert_eq!(lua_weak.strong_count(), 0);
        assert_eq!(Arc::strong_count(&crdt_marker), 1);
        assert_eq!(Arc::strong_count(&lua_marker), 1);
    }

    #[tokio::test]
    async fn signal_ws_revocation_proof_verifies_signature_evicts_peer_and_drops_forged_proof() {
        use std::net::TcpListener;

        let sk = ClientSigningKey::generate("ck-rev-test").unwrap();
        let bad_sk = ClientSigningKey::generate("ck-rev-test").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());

        let uid = [0x09; 16];
        let self_uuid = [0x01; 16];
        let phone_uuid = [0x22; 16];
        let phone_id = MlDsa87Identity::generate().unwrap();
        let self_id = MlDsa87Identity::generate().unwrap();

        let forged_proof = sign_envelope(
            DOMAIN_REVOCATION_PROOF,
            &RevocationProofWire {
                v: 2,
                pv: CNIME_NET_PROTOCOL_VERSION,
                kind: "device_revoke".to_owned(),
                uid: format_uuid(&uid),
                did: format_uuid(&phone_uuid),
                min_epoch: 0,
                revoked_at: now_unix_secs(),
                expires_at: now_unix_secs() + 86_400,
            },
            &[&bad_sk],
        )
        .unwrap();
        let valid_proof = sign_envelope(
            DOMAIN_REVOCATION_PROOF,
            &RevocationProofWire {
                v: 2,
                pv: CNIME_NET_PROTOCOL_VERSION,
                kind: "device_revoke".to_owned(),
                uid: format_uuid(&uid),
                did: format_uuid(&phone_uuid),
                min_epoch: 0,
                revoked_at: now_unix_secs(),
                expires_at: now_unix_secs() + 86_400,
            },
            &[&sk],
        )
        .unwrap();

        let (send_valid_tx, send_valid_rx) = std::sync::mpsc::channel::<()>();
        let send_valid_rx = Arc::new(Mutex::new(Some(send_valid_rx)));
        let forged_sent = Arc::new(AtomicBool::new(false));
        let forged_sent_srv = Arc::clone(&forged_sent);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let forged_json = format!(
            r#"{{"type":"peer_revoked","proof":{}}}"#,
            serde_json::to_string(&forged_proof).unwrap()
        );
        let valid_json = format!(
            r#"{{"type":"peer_revoked","proof":{}}}"#,
            serde_json::to_string(&valid_proof).unwrap()
        );
        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut conns = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        let (req_line, headers) = parse_mock_request_line_and_headers(&raw);
                        if req_line.contains("/api/v1/ime/signal") {
                            let ws_key = headers
                                .iter()
                                .find(|(k, _)| k == "sec-websocket-key")
                                .map(|(_, v)| v.clone())
                                .unwrap_or_default();
                            write_mock_ws_upgrade(&mut stream, &ws_key);
                            let _ = read_mock_ws_client_text(&mut stream);
                            write_mock_ws_text(
                                &mut stream,
                                r#"{"type":"welcome","node_id":"jp-test-1","server_time":"2026-12-28T00:00:00Z","ping_interval_s":25}"#,
                            );
                            // Push forged proof FIRST -> PC MUST drop it!
                            write_mock_ws_text(&mut stream, &forged_json);
                            forged_sent_srv.store(true, Ordering::Release);
                            let rx_opt = send_valid_rx.lock().unwrap().take();
                            let valid_msg = valid_json.clone();
                            let done_c = Arc::clone(&done_srv);
                            conns.push(thread::spawn(move || {
                                if let Some(rx) = rx_opt {
                                    let _ = rx.recv_timeout(Duration::from_secs(5));
                                    write_mock_ws_text(&mut stream, &valid_msg);
                                }
                                while !done_c.load(Ordering::Acquire) {
                                    thread::sleep(Duration::from_millis(20));
                                }
                                let _ = stream.shutdown(std::net::Shutdown::Both);
                            }));
                        } else {
                            write_mock_http_response(
                                &mut stream,
                                "503 Service Unavailable",
                                r#"{"error":{"code":"unavailable","message":"offline"}}"#,
                            );
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            for h in conns {
                let _ = h.join();
            }
        });

        let (_verified_rm, rm_env) = make_signed_test_relay_map(&sk, "jp-test-1", &base_url, 1);
        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-sig-rev-test-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked(self_uuid, &self_id);
        blob.hub_base_url = base_url;
        blob.user_id = Some(uid);
        blob.user_epoch = 1;
        blob.dir_seq = 1;
        blob.device_token = Some([0x5C; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(make_test_passport("p1", now_unix_secs() + 86_400 * 10));
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_unix_secs();
        blob.relay_map_envelope = Some(rm_env);
        blob.relay_map_seq = 1;
        blob.trusted_peers
            .push(make_hub_trusted_peer(phone_uuid, "Phone", &phone_id));
        let creds_path = dir.join(store.credentials_filename());
        store.save(&creds_path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();

        // Establish a live direct P2P QUIC connection from the phone BEFORE revocation arrives.
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &phone_id,
            TrustPolicy::PinnedPubkeys(vec![self_id.public_key_array()]),
        )
        .unwrap();
        let conn = client.connect(bridge.listen_addr()).await.unwrap();

        // Wait until forged proof was delivered and verify the peer & live QUIC connection survived!
        for _ in 0..80 {
            if forged_sent.load(Ordering::Acquire) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(forged_sent.load(Ordering::Acquire));
        tokio::time::sleep(Duration::from_millis(120)).await;
        assert!(
            conn.close_reason().is_none(),
            "forged RevocationProof must NOT disconnect live P2P QUIC connection"
        );
        assert_eq!(store.load(&creds_path).unwrap().unwrap().trusted_peers.len(), 1);

        // Now deliver the ClientKey-signed valid RevocationProof -> peer MUST be evicted AND live
        // QUIC connection MUST close immediately!
        let _ = send_valid_tx.send(());
        let closed = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        assert!(
            closed.is_ok(),
            "valid signed peer_revoked proof must terminate active P2P QUIC connection"
        );
        let cur = store.load(&creds_path).unwrap().unwrap();
        assert!(cur.trusted_peers.is_empty());
        assert!(cur.is_peer_revoked(&phone_uuid, &phone_id.fingerprint_sha384()));

        client.close();
        bridge.stop();
        done.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[test]
    fn signal_ws_passport_refresh_rotates_seamlessly_and_distinguishes_4002_4003_vs_1008() {
        use std::net::TcpListener;

        let sk = ClientSigningKey::generate("ck-rot-test").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let uid = [0x09; 16];
        let self_uuid = [0x01; 16];
        let self_id = MlDsa87Identity::generate().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (_rm, rm_env) = make_signed_test_relay_map(&sk, "jp-rot-1", &base_url, 1);

        let p1 = make_test_passport("p1", now_unix_secs() + 86_400 * 10);
        let p2 = make_test_passport("p2", now_unix_secs() + 86_400 * 11);
        let p3 = make_test_passport("p3", now_unix_secs() + 86_400 * 12);

        let dir_wire = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 2,
            lan_discovery_key_b64: encode_b64url(&[0x33; 32]),
            issued_at: now_unix_secs(),
            devices: vec![make_dir_device(self_uuid, "RotPC", "windows", true, &self_id)],
        };
        let dir_env = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir_wire, &[&sk]).unwrap();

        let signal_auths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let signal_auths_srv = Arc::clone(&signal_auths);
        let refresh_count = Arc::new(AtomicU64::new(0));
        let refresh_count_srv = Arc::clone(&refresh_count);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let p2_srv = p2.clone();
        let p3_srv = p3.clone();
        let dir_env_srv = dir_env.clone();
        let rm_env_srv = rm_env.clone();

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut conns = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(12);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        let (req_line, headers) = parse_mock_request_line_and_headers(&raw);
                        let auth_hdr = headers
                            .iter()
                            .find(|(k, _)| k == "authorization")
                            .map(|(_, v)| v.clone())
                            .unwrap_or_default();
                        if req_line.contains("/api/v1/ime/signal") {
                            let ws_key = headers
                                .iter()
                                .find(|(k, _)| k == "sec-websocket-key")
                                .map(|(_, v)| v.clone())
                                .unwrap_or_default();
                            let idx = {
                                let mut g = signal_auths_srv.lock().unwrap();
                                g.push(auth_hdr.clone());
                                g.len()
                            };
                            write_mock_ws_upgrade(&mut stream, &ws_key);
                            let _ = read_mock_ws_client_text(&mut stream);
                            write_mock_ws_text(
                                &mut stream,
                                r#"{"type":"welcome","node_id":"jp-rot-1","server_time":"2026-12-28T00:00:00Z","ping_interval_s":25}"#,
                            );
                            if idx == 1 {
                                // 1st signal conn closed with `4002 passport_expired` -> must refresh without unlinking!
                                write_mock_ws_close(&mut stream, WS_CLOSE_PASSPORT_EXPIRED, "passport_expired");
                            } else if idx == 2 {
                                // 2nd signal conn closed with `1008 auth_revoked` -> zero-trust verifies against imehub!
                                write_mock_ws_close(&mut stream, WS_CLOSE_POLICY_VIOLATION, "auth_revoked");
                            } else {
                                let done_c = Arc::clone(&done_srv);
                                conns.push(thread::spawn(move || {
                                    while !done_c.load(Ordering::Acquire) {
                                        thread::sleep(Duration::from_millis(15));
                                    }
                                    let _ = stream.shutdown(std::net::Shutdown::Both);
                                }));
                            }
                        } else if req_line.contains("/api/v1/ime/passport/refresh") {
                            let n = refresh_count_srv.fetch_add(1, Ordering::AcqRel);
                            let next_p = if n == 0 { &p2_srv } else { &p3_srv };
                            let body = serde_json::json!({
                                "passport": next_p,
                                "passport_expires_at": "2027-01-10T00:00:00Z",
                                "peer_directory": dir_env_srv,
                                "relay_map": rm_env_srv,
                            })
                            .to_string();
                            write_mock_http_response(&mut stream, "200 OK", &body);
                        } else {
                            write_mock_http_response(&mut stream, "404 Not Found", "{}");
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            for h in conns {
                let _ = h.join();
            }
        });

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-sig-rot-test-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked(self_uuid, &self_id);
        blob.hub_base_url = base_url;
        blob.user_id = Some(uid);
        blob.user_epoch = 1;
        blob.dir_seq = 1;
        blob.device_token = Some([0x7A; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(p1.clone());
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_unix_secs();
        blob.relay_map_envelope = Some(rm_env);
        blob.relay_map_seq = 1;
        let creds_path = dir.join(store.credentials_filename());
        store.save(&creds_path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();

        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(8) {
            if signal_auths.lock().unwrap().len() >= 3 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        let seen = signal_auths.lock().unwrap().clone();
        assert!(
            seen.len() >= 3,
            "expected >=3 signal WS connects (p1 -> 4002 -> p2 -> 1008 verify -> p3), got {seen:?}"
        );
        assert_eq!(seen[0], format!("Bearer {p1}"));
        assert_eq!(seen[1], format!("Bearer {p2}"));
        assert_eq!(seen[2], format!("Bearer {p3}"));
        // Because `imehub` returned 200 on refresh, `1008` from cloud did NOT wipe `device_token`!
        let cur = store.load(&creds_path).unwrap().unwrap();
        assert_eq!(cur.device_token, Some([0x7A; DEVICE_TOKEN_BYTES]));
        assert_eq!(cur.passport.as_deref(), Some(p3.as_str()));

        bridge.stop();
        done.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[tokio::test]
    async fn bidi_crdt_and_lua_validate_semaphores_enforce_limits_and_hold_crdt_permit_across_timeout() {
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel::<()>();
        let entered_slot = Mutex::new(Some(entered_tx));
        let release_slot = Mutex::new(release_rx);
        let finished_slot = Mutex::new(Some(finished_tx));
        let crdt_sync: CrdtSyncHandler = Arc::new(move |_| {
            if let Some(tx) = entered_slot.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = release_slot.lock().unwrap().recv_timeout(Duration::from_secs(5));
            if let Some(tx) = finished_slot.lock().unwrap().take() {
                let _ = tx.send(());
            }
            Ok(CrdtSyncV3Response::Ok {
                changed: false,
                digest: SyncDigestV2 {
                    store_id_hex: "00".repeat(16),
                    clear_epoch: 0,
                    clear_all_epoch: 0,
                    persisted_mutation_seq: 0,
                    next_mutation_seq: 0,
                },
                outgoing_chunks_v2: Vec::new(),
                batch_max_seq: 0,
                has_more: false,
            })
        });

        let dir = PathBuf::from("mem-sem-test");
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            Some(crdt_sync),
            None,
            None,
        )
        .unwrap();
        let ctx = bridge.ctx.as_ref().unwrap().clone();
        let server_addr = bridge.listen_addr();

        let mob_id = MlDsa87Identity::generate().unwrap();
        let mob_pk = mob_id.public_key_array();
        let server_fp = ctx
            .env
            .credentials
            .load(&ctx.creds_path)
            .unwrap()
            .unwrap()
            .mldsa87_seed;
        let server_id = MlDsa87Identity::from_seed(server_fp).unwrap();
        ctx.unified_trust.lock().unwrap().pair_or_repin_peer(mob_pk);
        ctx.trust_state.lock().unwrap().pinned_pubkeys.push(mob_pk);

        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![server_id.public_key_array()]),
        )
        .unwrap();
        let conn = client.connect(server_addr).await.unwrap();

        // 1. Saturated `lua_validate_sem` returns `{"error":"busy"}`.
        let lua_guards: Vec<_> = (0..MAX_GLOBAL_LUA_VALIDATE_CONCURRENCY)
            .map(|_| Arc::clone(&ctx.lua_validate_sem).try_acquire_owned().unwrap())
            .collect();
        let (mut s, mut r) = conn.open_bi().await.unwrap();
        let lua_req = LuaProposeReq {
            from_device_name: "Phone".to_owned(),
            script: "function on_candidates(ctx, list) return list end".to_owned(),
        };
        write_envelope_frame(
            &mut s,
            &SyncEnvelope {
                kind: "sync.lua.propose.v1".to_owned(),
                revision: 1,
                body: serde_json::to_string(&lua_req).unwrap(),
            },
        )
        .await
        .unwrap();
        s.finish().unwrap();
        let resp = tokio::time::timeout(
            Duration::from_secs(2),
            read_envelope_frame(&mut r, MAX_SYNC_ENVELOPE_BYTES),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(resp.kind, "sync.error.v1");
        assert!(resp.body.contains("busy"), "unexpected body: {}", resp.body);
        drop(lua_guards);

        // 2. Saturated `bidi_sem` resets/rejects incoming BiDi stream before reading payload.
        let bidi_guards: Vec<_> = (0..MAX_GLOBAL_BIDI_CONCURRENCY)
            .map(|_| Arc::clone(&ctx.bidi_sem).try_acquire_owned().unwrap())
            .collect();
        let (mut s_bidi, mut r_bidi) = conn.open_bi().await.unwrap();
        let _ = write_envelope_frame(
            &mut s_bidi,
            &SyncEnvelope {
                kind: "sync.lua.propose.v1".to_owned(),
                revision: 1,
                body: serde_json::to_string(&lua_req).unwrap(),
            },
        )
        .await;
        let _ = s_bidi.finish();
        let bidi_res = tokio::time::timeout(
            Duration::from_secs(2),
            read_envelope_frame(&mut r_bidi, MAX_SYNC_ENVELOPE_BYTES),
        )
        .await;
        assert!(
            !matches!(bidi_res, Ok(Ok(_))),
            "saturated bidi_sem must reject incoming BiDi stream"
        );
        drop(bidi_guards);

        // 3. `crdt_permit` stays held inside `spawn_blocking` even after outer future timeout cancels.
        let extra_crdt_guards: Vec<_> = (0..(MAX_GLOBAL_CRDT_CONCURRENCY - 1))
            .map(|_| Arc::clone(&ctx.crdt_sem).try_acquire_owned().unwrap())
            .collect();
        // Use a dedicated loopback server to invoke `handle_peer_bi_stream` directly under `timeout`.
        let srv_id2 = MlDsa87Identity::generate().unwrap();
        let server2 = ime_p2p_quic::P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &srv_id2,
            TrustPolicy::DynamicServer(Arc::clone(&ctx.trust_state)),
        )
        .unwrap();
        let srv2_addr = server2.local_addr().unwrap();
        let client2 = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![srv_id2.public_key_array()]),
        )
        .unwrap();
        let (srv2_conn_res, cli2_conn_res) = tokio::join!(
            async {
                let peer = server2.accept_classified().await.unwrap().unwrap();
                assert!(matches!(peer.auth, ime_p2p_quic::PeerAuth::Pinned));
                (peer.conn, peer.peer_pubkey)
            },
            client2.connect(srv2_addr),
        );
        let cli2_conn = cli2_conn_res.unwrap();
        let (srv2_conn, srv2_pk) = srv2_conn_res;
        let ctx_for_stream = ctx.clone();
        let srv_task = tokio::spawn(async move {
            let (s_in, r_in) = srv2_conn.accept_bi().await.unwrap();
            let _ = tokio::time::timeout(
                Duration::from_millis(120),
                handle_peer_bi_stream(
                    s_in,
                    r_in,
                    sha384_bytes(&srv2_pk),
                    SdrWireMode::LegacyCnimeV2,
                    1,
                    Some(ctx_for_stream),
                    None,
                ),
            )
            .await;
        });
        let (mut cs2, _cr2) = cli2_conn.open_bi().await.unwrap();
        write_envelope_frame(
            &mut cs2,
            &SyncEnvelope {
                kind: SYNC_USERDATA_DONE_V3.to_owned(),
                revision: 3,
                body: serde_json::to_string(&UserDataSyncDoneV3 {
                    chunk_count: 0,
                    since_seq: 0,
                    expected_store_id_hex: None,
                    expected_clear_epoch: None,
                    expected_clear_all_epoch: None,
                })
                .unwrap(),
            },
        )
        .await
        .unwrap();
        cs2.finish().unwrap();

        tokio::time::timeout(Duration::from_secs(2), entered_rx)
            .await
            .unwrap()
            .unwrap();
        // Wait for the outer 120ms timeout to cancel `handle_peer_bi_stream`.
        srv_task.await.unwrap();
        assert_eq!(
            ctx.crdt_sem.available_permits(),
            0,
            "crdt_permit must stay held while spawn_blocking is still running after cancellation"
        );

        let _ = release_tx.send(());
        tokio::time::timeout(Duration::from_secs(2), finished_rx)
            .await
            .unwrap()
            .unwrap();
        let mut released = false;
        for _ in 0..40 {
            if ctx.crdt_sem.available_permits() == 1 {
                released = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(released, "crdt_permit must be released once blocking CRDT sync exits");
        drop(extra_crdt_guards);

        client2.close();
        server2.close();
        client.close();
        bridge.stop();
    }

    fn make_valid_sid(tag: u8) -> String {
        let mut s = format!("s{tag:02x}");
        while s.len() < 43 {
            s.push(if s.len() % 2 == 0 { 'A' } else { '_' });
        }
        s.truncate(43);
        assert!(is_valid_relay_session_id(&s));
        s
    }

    fn parse_mock_request_line_and_headers(raw: &str) -> (String, Vec<(String, String)>) {
        let hdr_end = raw.find("\r\n\r\n").unwrap_or(raw.len());
        let mut lines = raw[..hdr_end].split("\r\n");
        let req_line = lines.next().unwrap_or_default().to_owned();
        let headers = lines
            .filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                Some((k.trim().to_ascii_lowercase(), v.trim().to_owned()))
            })
            .collect();
        (req_line, headers)
    }

    fn mock_ws_accept_header(ws_key: &str) -> String {
        use aws_lc_rs::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY};
        let mut ctx = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
        ctx.update(ws_key.as_bytes());
        ctx.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        BASE64_STD.encode(ctx.finish().as_ref())
    }

    fn write_mock_ws_ready(stream: &mut std::net::TcpStream, ws_key: &str) {
        let accept = mock_ws_accept_header(ws_key);
        let ready = br#"{"event":"ready"}"#;
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\
             \r\n"
        );
        let _ = stream.write_all(resp.as_bytes());
        let mut frame = Vec::with_capacity(2 + ready.len());
        frame.push(0x81);
        frame.push(ready.len() as u8);
        frame.extend_from_slice(ready);
        let _ = stream.write_all(&frame);
        let _ = stream.flush();
    }

    fn start_test_bridge_with_store(
        tag: &str,
        base_url: String,
        token: [u8; DEVICE_TOKEN_BYTES],
        peers: Vec<TrustedPeer>,
    ) -> (
        P2pHostBridge,
        Arc<InMemoryCredentialsStore>,
        PathBuf,
    ) {
        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-{tag}-{}", std::process::id()));
        let self_id = MlDsa87Identity::generate().unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &self_id);
        blob.hub_base_url = base_url;
        blob.device_token = Some(token);
        blob.trusted_peers = peers;
        let creds_path = dir.join(store.credentials_filename());
        store.save(&creds_path, &blob).unwrap();
        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
        .unwrap();
        (bridge, store, creds_path)
    }

    #[tokio::test]
    async fn dispatch_accepted_peer_rejects_quarantined_over_virtual_relay_ip() {
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &PathBuf::from("mem-relay-quarantine-test"),
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
        .unwrap();
        let ctx = bridge.ctx.as_ref().unwrap().clone();
        let server_seed = ctx
            .env
            .credentials
            .load(&ctx.creds_path)
            .unwrap()
            .unwrap()
            .mldsa87_seed;
        let server_id = MlDsa87Identity::from_seed(server_seed).unwrap();
        let _ticket = bridge.begin_pairing_window(Duration::from_secs(30)).unwrap();

        let srv_mux = ctx.stun_mux_slot.lock().unwrap().clone().unwrap();
        let mut srv_slot = srv_mux.allocate_relay_slot().unwrap();
        let srv_closed_rx = srv_slot.subscribe_closed();
        let mut srv_out = srv_slot.take_outbound_rx().unwrap();

        let untrusted_id = MlDsa87Identity::generate().unwrap();
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &untrusted_id,
            TrustPolicy::PinnedPubkeys(vec![server_id.public_key_array()]),
        )
        .unwrap();
        let cli_mux = client.stun_mux().clone();
        let mut cli_slot = cli_mux.allocate_relay_slot().unwrap();
        let cli_virt_addr = cli_slot.virtual_addr();
        let mut cli_out = cli_slot.take_outbound_rx().unwrap();
        let srv_slot_arc = Arc::new(srv_slot);
        let cli_slot_arc = Arc::new(cli_slot);
        let s2c_target = Arc::clone(&cli_slot_arc);
        let c2s_target = Arc::clone(&srv_slot_arc);
        let p1 = tokio::spawn(async move {
            while let Some(pkt) = srv_out.recv().await {
                let _ = s2c_target.inject_inbound(pkt);
            }
        });
        let p2 = tokio::spawn(async move {
            while let Some(pkt) = cli_out.recv().await {
                let _ = c2s_target.inject_inbound(pkt);
            }
        });

        let conn = client.connect(cli_virt_addr).await.unwrap();
        // Verify the client observes the exact encrypted APPLICATION_CLOSE reason
        // `b"relay-pairing-forbidden"` AND the server immediately releases permit & virtual slot.
        let bridge_close = tokio::time::timeout(Duration::from_secs(3), conn.closed())
            .await
            .expect("client must receive relay-pairing-forbidden promptly");
        let bridge_close_dbg = format!("{bridge_close:?}");
        assert!(
            bridge_close_dbg.contains("ApplicationClosed")
                && bridge_close_dbg.contains("b\"relay-pairing-forbidden\""),
            "expected ApplicationClosed with exact reason b\"relay-pairing-forbidden\", got {bridge_close_dbg}"
        );
        let mut slot_closed = false;
        for _ in 0..80 {
            if *srv_closed_rx.borrow() {
                slot_closed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(slot_closed, "server virtual relay slot must be closed immediately");
        assert_eq!(
            ctx.trust_state
                .lock()
                .unwrap()
                .active_pairing
                .as_ref()
                .expect("pairing window must remain open")
                .active_quarantined,
            0,
            "quarantine permit must be released"
        );
        assert!(
            matches!(bridge.poll_pairing_state(), PairingPollView::Waiting { .. }),
            "pairing UI must remain Waiting"
        );
        // Also assert exact client-side `ApplicationClosed(b"relay-pairing-forbidden")` directly via
        // `dispatch_accepted_peer` on a live virtual-slot connection.
        let direct_srv = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &server_id,
            TrustPolicy::DynamicServer(Arc::clone(&ctx.trust_state)),
        )
        .unwrap();
        let d_mux = direct_srv.stun_mux().clone();
        let mut d_srv_slot = d_mux.allocate_relay_slot().unwrap();
        let d_srv_closed = d_srv_slot.subscribe_closed();
        let mut d_srv_out = d_srv_slot.take_outbound_rx().unwrap();
        let mut d_cli_slot = cli_mux.allocate_relay_slot().unwrap();
        let d_cli_virt = d_cli_slot.virtual_addr();
        let mut d_cli_out = d_cli_slot.take_outbound_rx().unwrap();
        let d_srv_arc = Arc::new(d_srv_slot);
        let d_cli_arc = Arc::new(d_cli_slot);
        let ds2c = Arc::clone(&d_cli_arc);
        let dc2s = Arc::clone(&d_srv_arc);
        let p3 = tokio::spawn(async move {
            while let Some(pkt) = d_srv_out.recv().await {
                let _ = ds2c.inject_inbound(pkt);
            }
        });
        let p4 = tokio::spawn(async move {
            while let Some(pkt) = d_cli_out.recv().await {
                let _ = dc2s.inject_inbound(pkt);
            }
        });
        let prev_mux = ctx.stun_mux_slot.lock().unwrap().replace(d_mux.clone());
        let (peer_res, d_cli_conn_res) = tokio::join!(
            direct_srv.accept_classified(),
            client.connect(d_cli_virt),
        );
        let d_cli_conn = d_cli_conn_res.unwrap();
        let accepted = peer_res.unwrap().unwrap();
        assert!(matches!(accepted.auth, PeerAuth::Quarantined { .. }));
        let accepted_conn = accepted.conn.clone();
        dispatch_accepted_peer(accepted, Some(ctx.clone())).await;
        let peer_close = tokio::time::timeout(Duration::from_secs(2), d_cli_conn.closed())
            .await
            .expect("peer must observe ApplicationClosed from dispatch_accepted_peer");
        let peer_close_dbg = format!("{peer_close:?}");
        assert!(
            peer_close_dbg.contains("ApplicationClosed")
                && peer_close_dbg.contains("b\"relay-pairing-forbidden\""),
            "expected ApplicationClosed with exact reason b\"relay-pairing-forbidden\", got {peer_close_dbg}"
        );
        assert!(
            format!("{:?}", accepted_conn.close_reason()).contains("LocallyClosed"),
            "dispatch_accepted_peer must actively close quarantined relay conn, got {:?}",
            accepted_conn.close_reason()
        );
        assert!(*d_srv_closed.borrow(), "dispatch_accepted_peer must close virtual relay slot");
        assert_eq!(
            ctx.trust_state
                .lock()
                .unwrap()
                .active_pairing
                .as_ref()
                .unwrap()
                .active_quarantined,
            0
        );
        *ctx.stun_mux_slot.lock().unwrap() = prev_mux;

        p1.abort();
        p2.abort();
        p3.abort();
        p4.abort();
        drop(srv_slot_arc);
        drop(cli_slot_arc);
        drop(d_srv_arc);
        drop(d_cli_arc);
        direct_srv.close();
        client.close();
        bridge.stop();
    }

    #[tokio::test]
    async fn disconnect_pubkey_closes_virtual_relay_connection_and_slot() {
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &PathBuf::from("mem-relay-disc-pk-test"),
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
        .unwrap();
        let ctx = bridge.ctx.as_ref().unwrap().clone();
        let server_seed = ctx
            .env
            .credentials
            .load(&ctx.creds_path)
            .unwrap()
            .unwrap()
            .mldsa87_seed;
        let server_id = MlDsa87Identity::from_seed(server_seed).unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let mob_pk = mob_id.public_key_array();
        let mob_fp48 = sha384_bytes(&mob_pk);
        ctx.unified_trust.lock().unwrap().pair_or_repin_peer(mob_pk);
        ctx.trust_state.lock().unwrap().pinned_pubkeys.push(mob_pk);

        let srv_mux = ctx.stun_mux_slot.lock().unwrap().clone().unwrap();
        let mut srv_slot = srv_mux.allocate_relay_slot().unwrap();
        let srv_closed_rx = srv_slot.subscribe_closed();
        let mut srv_out = srv_slot.take_outbound_rx().unwrap();

        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![server_id.public_key_array()]),
        )
        .unwrap();
        let cli_mux = client.stun_mux().clone();
        let mut cli_slot = cli_mux.allocate_relay_slot().unwrap();
        let cli_virt_addr = cli_slot.virtual_addr();
        let mut cli_out = cli_slot.take_outbound_rx().unwrap();
        let srv_slot_arc = Arc::new(srv_slot);
        let cli_slot_arc = Arc::new(cli_slot);
        let s2c_target = Arc::clone(&cli_slot_arc);
        let c2s_target = Arc::clone(&srv_slot_arc);
        let p1 = tokio::spawn(async move {
            while let Some(pkt) = srv_out.recv().await {
                let _ = s2c_target.inject_inbound(pkt);
            }
        });
        let p2 = tokio::spawn(async move {
            while let Some(pkt) = cli_out.recv().await {
                let _ = c2s_target.inject_inbound(pkt);
            }
        });

        let conn = client.connect(cli_virt_addr).await.unwrap();
        let mut srv_conn = None;
        for _ in 0..40 {
            if let Some((_, _, _, c)) = ctx
                .active_conns
                .lock()
                .unwrap()
                .iter()
                .find(|(_, fp, _, _)| fp == &mob_fp48)
            {
                srv_conn = Some(c.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let srv_conn = srv_conn.expect("pinned relay connection must register in active_conns");

        ctx.disconnect_peer_fp48(&mob_fp48);
        assert!(
            *srv_closed_rx.borrow(),
            "disconnect_pubkey must synchronously close the virtual relay slot"
        );
        assert_eq!(srv_mux.active_relay_slots(), 0);
        assert!(
            format!("{:?}", srv_conn.close_reason()).contains("LocallyClosed"),
            "server conn must be actively closed by disconnect_pubkey, got {:?}",
            srv_conn.close_reason()
        );
        assert!(ctx.active_conns.lock().unwrap().is_empty());

        conn.close(0u32.into(), b"done");
        p1.abort();
        p2.abort();
        drop(srv_slot_arc);
        drop(cli_slot_arc);
        client.close();
        bridge.stop();
    }

    #[test]
    fn apply_relay_invites_enforces_relay_map_sender_auth_dedup_concurrency_and_rate_limits() {
        use std::net::TcpListener;

        let sk = ClientSigningKey::generate("ck-rl").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (relay_map, rm_env) = make_signed_test_relay_map(&sk, "jp-test-1", &base_url, 1);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        type WsPathRecord = (String, Option<String>, Option<String>);
        let ws_paths: Arc<Mutex<Vec<WsPathRecord>>> = Arc::new(Mutex::new(Vec::new()));
        let ws_paths_srv = Arc::clone(&ws_paths);
        let release_ws = Arc::new(AtomicBool::new(false));
        let release_ws_srv = Arc::clone(&release_ws);

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut conns = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        let (req_line, headers) = parse_mock_request_line_and_headers(&raw);
                        if req_line.contains("/api/v1/ime/relay?session=") {
                            let path = req_line.split_whitespace().nth(1).unwrap_or("").to_owned();
                            let auth = headers
                                .iter()
                                .find(|(k, _)| k == "authorization")
                                .map(|(_, v)| v.clone());
                            let origin = headers
                                .iter()
                                .find(|(k, _)| k == "origin")
                                .map(|(_, v)| v.clone());
                            let ws_key = headers
                                .iter()
                                .find(|(k, _)| k == "sec-websocket-key")
                                .map(|(_, v)| v.clone())
                                .unwrap_or_default();
                            ws_paths_srv.lock().unwrap().push((path, auth, origin));
                            write_mock_ws_ready(&mut stream, &ws_key);
                            let rel = Arc::clone(&release_ws_srv);
                            let done_c = Arc::clone(&done_srv);
                            conns.push(thread::spawn(move || {
                                let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                                while !rel.load(Ordering::Acquire) && !done_c.load(Ordering::Acquire)
                                {
                                    thread::sleep(Duration::from_millis(15));
                                }
                                let _ = stream.shutdown(std::net::Shutdown::Both);
                            }));
                        } else {
                            write_mock_http_response(
                                &mut stream,
                                "503 Service Unavailable",
                                r#"{"error":{"code":"unavailable","message":"test"}}"#,
                            );
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            for h in conns {
                let _ = h.join();
            }
        });

        let token = [0x42; DEVICE_TOKEN_BYTES];
        let passport = make_test_passport("rl-p1", now_unix_secs() + 86_400 * 10);
        let expected_auth = format!("Bearer {passport}");
        let peer_a_id = MlDsa87Identity::generate().unwrap();
        let peer_b_id = MlDsa87Identity::generate().unwrap();
        let revoked_id = MlDsa87Identity::generate().unwrap();
        let peer_a_uuid = [0x11; 16];
        let peer_b_uuid = [0x22; 16];
        let revoked_uuid = [0x33; 16];
        let unknown_uuid = [0x99; 16];
        let peer_a = make_hub_trusted_peer(peer_a_uuid, "PhoneA", &peer_a_id);
        let peer_b = make_hub_trusted_peer(peer_b_uuid, "PhoneB", &peer_b_id);

        let (mut bridge, store, creds_path) =
            start_test_bridge_with_store("relay-limits", base_url, token, vec![peer_a, peer_b]);
        let mut blob = store.load(&creds_path).unwrap().unwrap();
        blob.passport = Some(passport.clone());
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_unix_secs();
        blob.relay_map_envelope = Some(rm_env);
        blob.relay_map_seq = 1;
        blob.record_revoked_peer(revoked_uuid, &revoked_id.fingerprint_sha384());
        store.save(&creds_path, &blob).unwrap();
        let allowed_peers = allowed_relay_peers(&blob);
        let ctx = bridge.ctx.as_ref().unwrap().clone();
        let mux = ctx.stun_mux_slot.lock().unwrap().clone().unwrap();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let stop_flag = Arc::new(AtomicBool::new(false));

        let mk_invite = |from: [u8; 16], relay_id: &str, sid: String| RelayInviteSignal {
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            transport: RelayTransportKind::Wss,
            session_id: sid.clone(),
            from_device_id: format_uuid(&from),
            relay_id: relay_id.to_owned(),
            ws_path: format!("{RELAY_WS_PATH_PREFIX}{sid}"),
            expires_in_s: 10,
            sent_at: String::new(),
            udp_addr: String::new(),
            udp_session_token_b64: String::new(),
            udp_binding_key_b64: String::new(),
            udp_max_payload_bytes: 0,
            udp_idle_timeout_s: 0,
            tier: None,
            server_unix_ms: None,
            hard_expire_unix_ms: None,
            hard_expire_in_ms: None,
            udp_v3_obf_key_b64: String::new(),
            legs: None,
        };

        // 1. Unknown sender, revoked sender, unknown relay_id, and malformed session ID are ignored.
        let bad_invites = vec![
            mk_invite(unknown_uuid, "jp-test-1", make_valid_sid(1)),
            mk_invite(revoked_uuid, "jp-test-1", make_valid_sid(2)),
            mk_invite(peer_a_uuid, "evil-unknown-node", make_valid_sid(3)),
            mk_invite(peer_a_uuid, "jp-test-1", "short-invalid".to_owned()),
        ];
        apply_relay_invites(
            &ctx,
            &bad_invites,
            &relay_map,
            &allowed_peers,
            &passport,
            rt.handle(),
            &stop_flag,
        );
        thread::sleep(Duration::from_millis(80));
        assert_eq!(ws_paths.lock().unwrap().len(), 0);

        // 2. Duplicate sid is deduplicated; 5th concurrent session is rejected by MAX_HOST_RELAY_SESSIONS=4.
        let dup_sid = make_valid_sid(10);
        let batch: Vec<RelayInviteSignal> = [
            (peer_a_uuid, dup_sid.clone()),
            (peer_a_uuid, dup_sid.clone()),
            (peer_a_uuid, make_valid_sid(11)),
            (peer_b_uuid, make_valid_sid(12)),
            (peer_b_uuid, make_valid_sid(13)),
            (peer_b_uuid, make_valid_sid(14)), // 5th distinct -> over concurrency cap 4
        ]
        .into_iter()
        .map(|(from, sid)| mk_invite(from, "jp-test-1", sid))
        .collect();
        apply_relay_invites(
            &ctx,
            &batch,
            &relay_map,
            &allowed_peers,
            &passport,
            rt.handle(),
            &stop_flag,
        );
        for _ in 0..40 {
            if ws_paths.lock().unwrap().len() >= 4 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(80));
        {
            let seen = ws_paths.lock().unwrap();
            assert_eq!(seen.len(), 4, "must connect exactly 4 concurrent relays");
            for (path, auth, origin) in seen.iter() {
                assert!(path.starts_with(RELAY_WS_PATH_PREFIX));
                assert_eq!(
                    auth.as_deref(),
                    Some(expected_auth.as_str()),
                    "relay WS must authenticate with Passport, NEVER device_token"
                );
                assert!(origin.is_none(), "WS upgrade must not send Origin header");
            }
        }
        assert_eq!(ctx.relay_state.lock().unwrap().active.len(), MAX_HOST_RELAY_SESSIONS);
        assert_eq!(mux.active_relay_slots(), MAX_HOST_RELAY_SESSIONS);

        // 3. disconnect_peer_fp48 cancels only peer_a's 2 relays; peer_b's 2 relays remain active.
        ctx.disconnect_peer_fp48(&peer_a_id.fingerprint_sha384());
        assert_eq!(ctx.relay_state.lock().unwrap().active.len(), 2);
        for _ in 0..40 {
            if mux.active_relay_slots() == 2 {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(mux.active_relay_slots(), 2);

        // 4. Rate limit: 4 already joined in window; send 3 more distinct sids -> only 2 more connect (total 6).
        let extra: Vec<RelayInviteSignal> =
            [make_valid_sid(15), make_valid_sid(16), make_valid_sid(17)]
                .into_iter()
                .map(|sid| mk_invite(peer_b_uuid, "jp-test-1", sid))
                .collect();
        apply_relay_invites(
            &ctx,
            &extra,
            &relay_map,
            &allowed_peers,
            &passport,
            rt.handle(),
            &stop_flag,
        );
        for _ in 0..40 {
            if ws_paths.lock().unwrap().len() >= MAX_RELAY_JOINS_PER_WINDOW {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(80));
        assert_eq!(
            ws_paths.lock().unwrap().len(),
            MAX_RELAY_JOINS_PER_WINDOW,
            "rate limit must cap joins at 6 per 10s"
        );

        // 5. Replaying dup_sid after peer_a disconnect must still be deduplicated.
        apply_relay_invites(
            &ctx,
            &[mk_invite(peer_a_uuid, "jp-test-1", dup_sid)],
            &relay_map,
            &allowed_peers,
            &passport,
            rt.handle(),
            &stop_flag,
        );
        thread::sleep(Duration::from_millis(60));
        assert_eq!(ws_paths.lock().unwrap().len(), MAX_RELAY_JOINS_PER_WINDOW);

        // 6. stop() cancels all remaining relay tasks and frees every virtual relay slot.
        release_ws.store(true, Ordering::Release);
        bridge.stop();
        assert_eq!(ctx.relay_state.lock().unwrap().active.len(), 0);
        assert_eq!(mux.active_relay_slots(), 0);

        done.store(true, Ordering::Release);
        let _ = srv.join();
        drop(rt);
    }

    #[test]
    fn signal_ws_delivers_presence_punch_v2_and_relay_invite_even_when_punch_window_saturated() {
        use std::net::TcpListener;

        let sk = ClientSigningKey::generate("ck-sig").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (_rm, rm_env) = make_signed_test_relay_map(&sk, "jp-sig-1", &base_url, 1);

        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let sid1 = make_valid_sid(0x21);
        let sid2 = make_valid_sid(0x22);
        let sid1_srv = sid1.clone();
        let sid2_srv = sid2.clone();
        let peer_uuid = [0x55; 16];
        let peer_uuid_str = format_uuid(&peer_uuid);
        let ws_sids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let ws_sids_srv = Arc::clone(&ws_sids);
        let saw_presence: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let saw_presence_srv = Arc::clone(&saw_presence);

        // Bind a local UDP socket to observe authenticated `CNHP` v2 punch packets from PC!
        let punch_rx_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let punch_rx_addr = punch_rx_sock.local_addr().unwrap();
        let punch_rx_addr_str = punch_rx_addr.to_string();
        let lan_key = [0xAB; LAN_DISCOVERY_KEY_BYTES];
        let self_uuid = [0x01; 16];

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut ws_threads = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(12);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        let (req_line, headers) = parse_mock_request_line_and_headers(&raw);
                        if req_line.contains("/api/v1/ime/relay?session=") {
                            let path = req_line.split_whitespace().nth(1).unwrap_or("");
                            let sid = path
                                .strip_prefix(RELAY_WS_PATH_PREFIX)
                                .unwrap_or("")
                                .to_owned();
                            let ws_key = headers
                                .iter()
                                .find(|(k, _)| k == "sec-websocket-key")
                                .map(|(_, v)| v.clone())
                                .unwrap_or_default();
                            ws_sids_srv.lock().unwrap().push(sid);
                            write_mock_ws_ready(&mut stream, &ws_key);
                            let done_c = Arc::clone(&done_srv);
                            ws_threads.push(thread::spawn(move || {
                                while !done_c.load(Ordering::Acquire) {
                                    thread::sleep(Duration::from_millis(15));
                                }
                                let _ = stream.shutdown(std::net::Shutdown::Both);
                            }));
                        } else if req_line.contains("/api/v1/ime/signal") {
                            let ws_key = headers
                                .iter()
                                .find(|(k, _)| k == "sec-websocket-key")
                                .map(|(_, v)| v.clone())
                                .unwrap_or_default();
                            write_mock_ws_upgrade(&mut stream, &ws_key);
                            if let Some(p_frame) = read_mock_ws_client_text(&mut stream) {
                                *saw_presence_srv.lock().unwrap() = Some(p_frame);
                            }
                            write_mock_ws_text(
                                &mut stream,
                                r#"{"type":"welcome","node_id":"jp-sig-1","server_time":"2026-12-28T00:00:00Z","ping_interval_s":25}"#,
                            );
                            // Saturate `recent_bursts` with pure punch signals first.
                            for _ in 0..MAX_PUNCH_BURSTS_PER_WINDOW {
                                write_mock_ws_text(
                                    &mut stream,
                                    &format!(
                                        r#"{{"type":"punch","from_device_id":"{peer_uuid_str}","lan_addrs":["{punch_rx_addr_str}"],"ipv6_addrs":[],"stun_ipv4":"","nat_type":"cone"}}"#
                                    ),
                                );
                            }
                            // Then send duplicate sid1 + fresh sid2 -> both MUST connect once despite punch saturation!
                            for sid in [&sid1_srv, &sid1_srv, &sid2_srv] {
                                write_mock_ws_text(
                                    &mut stream,
                                    &format!(
                                        r#"{{"type":"relay_invite","protocol_version":2,"transport":"wss","session_id":"{sid}","from_device_id":"{peer_uuid_str}","relay_id":"jp-sig-1","ws_path":"{RELAY_WS_PATH_PREFIX}{sid}","expires_in_s":10}}"#
                                    ),
                                );
                            }
                            let done_c = Arc::clone(&done_srv);
                            ws_threads.push(thread::spawn(move || {
                                while !done_c.load(Ordering::Acquire) {
                                    thread::sleep(Duration::from_millis(15));
                                }
                                let _ = stream.shutdown(std::net::Shutdown::Both);
                            }));
                        } else {
                            write_mock_http_response(
                                &mut stream,
                                "503 Service Unavailable",
                                r#"{"error":{"code":"unavailable","message":"test"}}"#,
                            );
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for h in ws_threads {
                let _ = h.join();
            }
        });

        let self_id = MlDsa87Identity::generate().unwrap();
        let peer_id = MlDsa87Identity::generate().unwrap();
        let peer = TrustedPeer {
            device_id: peer_uuid,
            device_name: "SignalPhone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        };
        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-signal-punch-relay-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked(self_uuid, &self_id);
        blob.hub_base_url = base_url;
        blob.user_id = Some([0x09; 16]);
        blob.user_epoch = 1;
        blob.dir_seq = 1;
        blob.lan_discovery_key = Some(lan_key);
        blob.device_token = Some([0x61; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(make_test_passport("sig-p1", now_unix_secs() + 86_400 * 10));
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_unix_secs();
        blob.relay_map_envelope = Some(rm_env);
        blob.relay_map_seq = 1;
        blob.trusted_peers.push(peer);
        let creds_path = dir.join(store.credentials_filename());
        store.save(&creds_path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store,
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();

        // 1. Verify authenticated `CNHP` v3 punch packet arrived from PC QUIC port!
        punch_rx_sock
            .set_read_timeout(Some(Duration::from_secs(4)))
            .unwrap();
        let mut pkt = [0_u8; 64];
        let (n, _) = punch_rx_sock.recv_from(&mut pkt).unwrap();
        assert_eq!(n, ime_p2p_quic::PUNCH_V3_PACKET_BYTES);
        assert!(ime_p2p_quic::verify_punch_packet_v3(
            &pkt[..n],
            &lan_key,
            &self_uuid,
            &peer_uuid,
            now_unix_secs() as u64,
        ));

        // 2. Verify initial `presence` frame strictly conformed to server schema.
        let p_txt = saw_presence.lock().unwrap().clone().expect("presence sent");
        assert!(p_txt.contains(r#""type":"presence""#));
        assert!(p_txt.contains(r#""nat_type":"#));

        // 3. Verify sid1 connected exactly once (deduped) and sid2 connected despite punch saturation.
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            let sids = ws_sids.lock().unwrap();
            if sids.contains(&sid1) && sids.contains(&sid2) {
                break;
            }
            drop(sids);
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(80));
        let sids = ws_sids.lock().unwrap().clone();
        assert_eq!(sids.iter().filter(|s| s.as_str() == sid1).count(), 1);
        assert_eq!(sids.iter().filter(|s| s.as_str() == sid2).count(), 1);

        bridge.stop();
        done.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[test]
    fn relay_ws_401_triggers_imehub_verification_and_only_imehub_401_revokes_token() {
        use std::net::TcpListener;

        let sk = ClientSigningKey::generate("ck-401").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (relay_map, rm_env) = make_signed_test_relay_map(&sk, "jp-401-1", &base_url, 1);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let next_relay_status = Arc::new(Mutex::new("403 Forbidden".to_owned()));
        let next_relay_status_srv = Arc::clone(&next_relay_status);
        let imehub_refresh_status = Arc::new(Mutex::new("503 Service Unavailable".to_owned()));
        let imehub_refresh_status_srv = Arc::clone(&imehub_refresh_status);
        let relay_hits = Arc::new(AtomicU64::new(0));
        let relay_hits_srv = Arc::clone(&relay_hits);
        let refresh_hits = Arc::new(AtomicU64::new(0));
        let refresh_hits_srv = Arc::clone(&refresh_hits);

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut ws_threads = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(12);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        let (req_line, headers) = parse_mock_request_line_and_headers(&raw);
                        if req_line.contains("/api/v1/ime/relay?session=") {
                            relay_hits_srv.fetch_add(1, Ordering::Relaxed);
                            let status = next_relay_status_srv.lock().unwrap().clone();
                            if status == "101" {
                                let ws_key = headers
                                    .iter()
                                    .find(|(k, _)| k == "sec-websocket-key")
                                    .map(|(_, v)| v.clone())
                                    .unwrap_or_default();
                                write_mock_ws_ready(&mut stream, &ws_key);
                                let done_c = Arc::clone(&done_srv);
                                ws_threads.push(thread::spawn(move || {
                                    while !done_c.load(Ordering::Acquire) {
                                        thread::sleep(Duration::from_millis(15));
                                    }
                                    let _ = stream.shutdown(std::net::Shutdown::Both);
                                }));
                            } else {
                                write_mock_http_response(
                                    &mut stream,
                                    &status,
                                    r#"{"error":{"code":"auth_revoked","message":"rejected"}}"#,
                                );
                            }
                        } else if req_line.contains("/api/v1/ime/passport/refresh") {
                            refresh_hits_srv.fetch_add(1, Ordering::Relaxed);
                            let st = imehub_refresh_status_srv.lock().unwrap().clone();
                            write_mock_http_response(
                                &mut stream,
                                &st,
                                r#"{"error":{"code":"unauthorized","message":"checked"}}"#,
                            );
                        } else {
                            write_mock_http_response(
                                &mut stream,
                                "503 Service Unavailable",
                                r#"{"error":{"code":"unavailable","message":"test"}}"#,
                            );
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            for h in ws_threads {
                let _ = h.join();
            }
        });

        let token1 = [0x71; DEVICE_TOKEN_BYTES];
        let passport1 = make_test_passport("st-p1", now_unix_secs() + 86_400 * 10);
        let hub_peer_id = MlDsa87Identity::generate().unwrap();
        let qr_peer_id = MlDsa87Identity::generate().unwrap();
        let self_id = MlDsa87Identity::generate().unwrap();
        let hub_uuid = [0x44; 16];
        let qr_uuid = [0x45; 16];
        let hub_peer = make_hub_trusted_peer(hub_uuid, "HubPhone", &hub_peer_id);
        let qr_peer = TrustedPeer {
            device_id: qr_uuid,
            device_name: "QrPhone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: qr_peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: qr_peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        };
        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-relay-status-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &self_id);
        blob.hub_base_url = base_url;
        blob.user_id = Some([0x09; 16]);
        blob.user_epoch = 1;
        blob.dir_seq = 1;
        blob.device_token = Some(token1);
        blob.passport = Some(passport1.clone());
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_unix_secs();
        blob.relay_map_envelope = Some(rm_env);
        blob.relay_map_seq = 1;
        blob.trusted_peers = vec![hub_peer, qr_peer];
        let creds_path = dir.join(store.credentials_filename());
        store.save(&creds_path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();
        let ctx = bridge.ctx.as_ref().unwrap().clone();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let allowed_peers = allowed_relay_peers(&store.load(&creds_path).unwrap().unwrap());

        let mk_invite = |from: [u8; 16], sid: String| RelayInviteSignal {
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            transport: RelayTransportKind::Wss,
            session_id: sid.clone(),
            from_device_id: format_uuid(&from),
            relay_id: "jp-401-1".to_owned(),
            ws_path: format!("{RELAY_WS_PATH_PREFIX}{sid}"),
            expires_in_s: 10,
            sent_at: String::new(),
            udp_addr: String::new(),
            udp_session_token_b64: String::new(),
            udp_binding_key_b64: String::new(),
            udp_max_payload_bytes: 0,
            udp_idle_timeout_s: 0,
            tier: None,
            server_unix_ms: None,
            hard_expire_unix_ms: None,
            hard_expire_in_ms: None,
            udp_v3_obf_key_b64: String::new(),
            legs: None,
        };

        // 1. Non-401 statuses must NEVER revoke device_token or evict hub_only peers.
        for (idx, status) in [
            "403 Forbidden",
            "404 Not Found",
            "409 Conflict",
            "429 Too Many Requests",
            "503 Service Unavailable",
        ]
        .into_iter()
        .enumerate()
        {
            *next_relay_status.lock().unwrap() = status.to_owned();
            let before_hits = relay_hits.load(Ordering::Relaxed);
            apply_relay_invites(
                &ctx,
                &[mk_invite(hub_uuid, make_valid_sid(0x40 + idx as u8))],
                &relay_map,
                &allowed_peers,
                &passport1,
                rt.handle(),
                &stop_flag,
            );
            for _ in 0..40 {
                if relay_hits.load(Ordering::Relaxed) > before_hits
                    && ctx.relay_state.lock().unwrap().active.is_empty()
                {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            let cur = store.load(&creds_path).unwrap().unwrap();
            assert_eq!(cur.device_token, Some(token1), "status {status} must not revoke token");
            assert_eq!(cur.trusted_peers.len(), 2, "status {status} must not evict hub_only peer");
        }

        // 2. Relay WS 401 while `imehub` is offline (503) MUST trigger a refresh check but NOT
        //    blindly wipe local credentials offline!
        *next_relay_status.lock().unwrap() = "401 Unauthorized".to_owned();
        let before_refreshes = refresh_hits.load(Ordering::Relaxed);
        apply_relay_invites(
            &ctx,
            &[mk_invite(hub_uuid, make_valid_sid(0x50))],
            &relay_map,
            &allowed_peers,
            &passport1,
            rt.handle(),
            &stop_flag,
        );
        for _ in 0..40 {
            if refresh_hits.load(Ordering::Relaxed) > before_refreshes {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(refresh_hits.load(Ordering::Relaxed) > before_refreshes);
        let cur_offline = store.load(&creds_path).unwrap().unwrap();
        assert_eq!(
            cur_offline.device_token,
            Some(token1),
            "untrusted relay 401 alone while imehub is unreachable must NOT wipe local creds"
        );

        // 3. When authoritative `imehub /passport/refresh` returns 401, local token & hub_only
        //    peers MUST be revoked while QR peer survives!
        ctx.relay_state.lock().unwrap().recent_joins.clear();
        let epoch_before = *ctx.relay_epoch_tx.borrow();
        *imehub_refresh_status.lock().unwrap() = "401 Unauthorized".to_owned();
        apply_relay_invites(
            &ctx,
            &[mk_invite(hub_uuid, make_valid_sid(0x51))],
            &relay_map,
            &allowed_peers,
            &passport1,
            rt.handle(),
            &stop_flag,
        );
        let mut revoked = false;
        for _ in 0..60 {
            let cur = store.load(&creds_path).unwrap().unwrap();
            if cur.device_token.is_none() {
                assert_eq!(cur.trusted_peers.len(), 1);
                assert_eq!(cur.trusted_peers[0].device_id, qr_uuid);
                assert!(cur.passport.is_none());
                assert!(cur.lan_discovery_key.is_none());
                revoked = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(revoked, "authoritative imehub 401 must revoke Hub token and hub_only peers");
        assert_ne!(*ctx.relay_epoch_tx.borrow(), epoch_before);

        // 4. Re-linking with a new token + Passport allows new Tier-4 relays without restarting bridge.
        ctx.relay_state.lock().unwrap().recent_joins.clear();
        let token2 = [0x88; DEVICE_TOKEN_BYTES];
        let passport2 = make_test_passport("st-p2", now_unix_secs() + 86_400 * 10);
        let mut relinked = store.load(&creds_path).unwrap().unwrap();
        relinked.device_token = Some(token2);
        relinked.passport = Some(passport2.clone());
        relinked.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        relinked.passport_refreshed_at_unix = now_unix_secs();
        store.save(&creds_path, &relinked).unwrap();
        let qr_allowed = allowed_relay_peers(&relinked);
        *next_relay_status.lock().unwrap() = "101".to_owned();
        let before_relink_hits = relay_hits.load(Ordering::Relaxed);
        apply_relay_invites(
            &ctx,
            &[mk_invite(qr_uuid, make_valid_sid(0x60))],
            &relay_map,
            &qr_allowed,
            &passport2,
            rt.handle(),
            &stop_flag,
        );
        let mut relink_connected = false;
        for _ in 0..40 {
            if relay_hits.load(Ordering::Relaxed) > before_relink_hits
                && ctx.relay_state.lock().unwrap().active.len() == 1
            {
                relink_connected = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(relink_connected, "re-linked Passport must establish new relays");

        bridge.stop();
        done.store(true, Ordering::Release);
        let _ = srv.join();
        drop(rt);
    }

    struct EpochBumpingCredentialsStore {
        inner: Arc<InMemoryCredentialsStore>,
        target_thread: thread::ThreadId,
        on_load: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    }

    impl CredentialsStore for EpochBumpingCredentialsStore {
        fn credentials_filename(&self) -> &str {
            self.inner.credentials_filename()
        }

        fn load(&self, path: &Path) -> io::Result<Option<DeviceCredentialsBlob>> {
            if thread::current().id() == self.target_thread
                && let Some(cb) = self.on_load.lock().unwrap().take()
            {
                cb();
            }
            self.inner.load(path)
        }

        fn load_or_init(&self, path: &Path) -> io::Result<DeviceCredentialsBlob> {
            self.inner.load_or_init(path)
        }

        fn save(&self, path: &Path, blob: &DeviceCredentialsBlob) -> io::Result<()> {
            self.inner.save(path, blob)
        }
    }

    #[test]
    fn apply_relay_invites_aborts_when_epoch_advances_during_passport_check() {
        use std::net::TcpListener;

        let sk = ClientSigningKey::generate("ck-toctou").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (relay_map, rm_env) = make_signed_test_relay_map(&sk, "jp-toctou-1", &base_url, 1);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let ws_hits = Arc::new(AtomicU64::new(0));
        let ws_hits_srv = Arc::clone(&ws_hits);

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        if raw.contains("/api/v1/ime/relay?session=") {
                            ws_hits_srv.fetch_add(1, Ordering::Relaxed);
                        }
                        write_mock_http_response(
                            &mut stream,
                            "503 Service Unavailable",
                            r#"{"error":{"code":"unavailable","message":"test"}}"#,
                        );
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let inner_store = Arc::new(InMemoryCredentialsStore::default());
        let store = Arc::new(EpochBumpingCredentialsStore {
            inner: Arc::clone(&inner_store),
            target_thread: thread::current().id(),
            on_load: Mutex::new(None),
        });
        let dir = PathBuf::from(format!("mem-relay-epoch-toctou-{}", std::process::id()));
        let token = [0x9A; DEVICE_TOKEN_BYTES];
        let passport = make_test_passport("toctou-p1", now_unix_secs() + 86_400 * 10);
        let self_id = MlDsa87Identity::generate().unwrap();
        let peer_id = MlDsa87Identity::generate().unwrap();
        let peer_uuid = [0x77; 16];
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &self_id);
        blob.hub_base_url = base_url;
        blob.device_token = Some(token);
        blob.passport = Some(passport.clone());
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_unix_secs();
        blob.relay_map_envelope = Some(rm_env);
        blob.relay_map_seq = 1;
        blob.trusted_peers.push(TrustedPeer {
            device_id: peer_uuid,
            device_name: "ToctouPhone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        let creds_path = dir.join(store.credentials_filename());
        inner_store.save(&creds_path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
        .unwrap();
        let ctx = bridge.ctx.as_ref().unwrap().clone();
        let mux = ctx.stun_mux_slot.lock().unwrap().clone().unwrap();
        let allowed_peers = allowed_relay_peers(&blob);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let stop_flag = Arc::new(AtomicBool::new(false));

        let ctx_bump = ctx.clone();
        *store.on_load.lock().unwrap() = Some(Box::new(move || {
            ctx_bump.cancel_all_relays();
        }));
        let epoch_before = *ctx.relay_epoch_tx.borrow();

        let sid = make_valid_sid(0x70);
        apply_relay_invites(
            &ctx,
            &[RelayInviteSignal {
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
                transport: RelayTransportKind::Wss,
                session_id: sid.clone(),
                from_device_id: format_uuid(&peer_uuid),
                relay_id: "jp-toctou-1".to_owned(),
                ws_path: format!("{RELAY_WS_PATH_PREFIX}{sid}"),
                expires_in_s: 10,
                sent_at: String::new(),
                udp_addr: String::new(),
                udp_session_token_b64: String::new(),
                udp_binding_key_b64: String::new(),
                udp_max_payload_bytes: 0,
                udp_idle_timeout_s: 0,
                tier: None,
                server_unix_ms: None,
                hard_expire_unix_ms: None,
                hard_expire_in_ms: None,
                udp_v3_obf_key_b64: String::new(),
                legs: None,
            }],
            &relay_map,
            &allowed_peers,
            &passport,
            rt.handle(),
            &stop_flag,
        );
        thread::sleep(Duration::from_millis(80));

        assert_ne!(*ctx.relay_epoch_tx.borrow(), epoch_before);
        assert_eq!(ws_hits.load(Ordering::Relaxed), 0);
        assert!(ctx.relay_state.lock().unwrap().active.is_empty());
        assert!(ctx.relay_state.lock().unwrap().seen_sessions.is_empty());
        assert!(ctx.relay_state.lock().unwrap().recent_joins.is_empty());
        assert_eq!(mux.active_relay_slots(), 0);

        bridge.stop();
        done.store(true, Ordering::Release);
        let _ = srv.join();
        drop(rt);
    }

    #[tokio::test]
    async fn handle_peer_connection_closes_virtual_relay_slot_on_too_many_conns_and_midstream_revoke()
    {
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &PathBuf::from("mem-relay-conn-limit-test"),
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
        .unwrap();
        let ctx = bridge.ctx.as_ref().unwrap().clone();
        let server_seed = ctx
            .env
            .credentials
            .load(&ctx.creds_path)
            .unwrap()
            .unwrap()
            .mldsa87_seed;
        let server_id = MlDsa87Identity::from_seed(server_seed).unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let mob_pk = mob_id.public_key_array();
        let mob_fp48 = sha384_bytes(&mob_pk);
        ctx.unified_trust.lock().unwrap().pair_or_repin_peer(mob_pk);
        ctx.trust_state.lock().unwrap().pinned_pubkeys.push(mob_pk);

        let direct_srv = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &server_id,
            TrustPolicy::DynamicServer(Arc::clone(&ctx.trust_state)),
        )
        .unwrap();
        let d_mux = direct_srv.stun_mux().clone();
        *ctx.stun_mux_slot.lock().unwrap() = Some(d_mux.clone());

        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![server_id.public_key_array()]),
        )
        .unwrap();
        let cli_mux = client.stun_mux().clone();

        async fn connect_via_virtual_slots(
            srv: &P2pServer,
            srv_mux: &P2pStunMuxHandle,
            cli: &P2pClient,
            cli_mux: &P2pStunMuxHandle,
        ) -> (
            AcceptedPeer,
            P2pConnection,
            Arc<ime_p2p_quic::RelaySlotGuard>,
            Arc<ime_p2p_quic::RelaySlotGuard>,
            tokio::sync::watch::Receiver<bool>,
            tokio::task::JoinHandle<()>,
            tokio::task::JoinHandle<()>,
        ) {
            let mut srv_slot = srv_mux.allocate_relay_slot().unwrap();
            let srv_closed = srv_slot.subscribe_closed();
            let mut srv_out = srv_slot.take_outbound_rx().unwrap();
            let mut cli_slot = cli_mux.allocate_relay_slot().unwrap();
            let cli_virt = cli_slot.virtual_addr();
            let mut cli_out = cli_slot.take_outbound_rx().unwrap();
            let srv_arc = Arc::new(srv_slot);
            let cli_arc = Arc::new(cli_slot);
            let s2c = Arc::clone(&cli_arc);
            let c2s = Arc::clone(&srv_arc);
            let p1 = tokio::spawn(async move {
                while let Some(pkt) = srv_out.recv().await {
                    let _ = s2c.inject_inbound(pkt);
                }
            });
            let p2 = tokio::spawn(async move {
                while let Some(pkt) = cli_out.recv().await {
                    let _ = c2s.inject_inbound(pkt);
                }
            });
            let (accepted_res, cli_conn_res) =
                tokio::join!(srv.accept_classified(), cli.connect(cli_virt));
            (
                accepted_res.unwrap().unwrap(),
                cli_conn_res.unwrap(),
                srv_arc,
                cli_arc,
                srv_closed,
                p1,
                p2,
            )
        }

        // 1. `too_many_conns`: saturate `active_conns` with MAX_CONNS_PER_PUBKEY entries,
        //    then connect one more peer over a virtual relay slot and register its ActiveHostRelay.
        let mut filler_handles = Vec::new();
        for i in 0..MAX_CONNS_PER_PUBKEY {
            let (acc, cli_c, sa, ca, _closed, p1, p2) =
                connect_via_virtual_slots(&direct_srv, &d_mux, &client, &cli_mux).await;
            ctx.active_conns
                .lock()
                .unwrap()
                .push((10_000 + i as u64, mob_fp48, SdrWireMode::LegacyCnimeV2, acc.conn));
            filler_handles.push((cli_c, sa, ca, p1, p2));
        }

        let (overflow_acc, overflow_cli, ov_srv_arc, ov_cli_arc, ov_closed, ov_p1, ov_p2) =
            connect_via_virtual_slots(&direct_srv, &d_mux, &client, &cli_mux).await;
        let ov_remote = overflow_acc.conn.remote_address();
        let (ov_cancel_tx, ov_cancel_rx) = tokio::sync::watch::channel(false);
        ctx.relay_state.lock().unwrap().active.insert(
            make_valid_sid(0x80),
            ActiveHostRelay {
                id: 99_001,
                from_device_id: [0x80; 16],
                peer_fp48: mob_fp48,
                virtual_addr: Some(ov_remote),
                cancel_tx: ov_cancel_tx,
            },
        );
        let ov_srv_conn = overflow_acc.conn.clone();
        handle_peer_connection(
            overflow_acc.conn,
            mob_fp48,
            CryptoProfileId::Cnsa2Strict,
            SdrWireMode::LegacyCnimeV2,
            PeerPublicKey::MlDsa87(mob_pk),
            Some(ctx.clone()),
        )
        .await;

        assert!(format!("{:?}", ov_srv_conn.close_reason()).contains("LocallyClosed"));
        assert!(*ov_closed.borrow(), "too_many_conns must close virtual relay slot");
        assert!(*ov_cancel_rx.borrow(), "too_many_conns must cancel ActiveHostRelay");
        assert!(ctx.relay_state.lock().unwrap().active.is_empty());
        assert_eq!(d_mux.active_relay_slots(), MAX_CONNS_PER_PUBKEY);

        overflow_cli.close(0u32.into(), b"done");
        ov_p1.abort();
        ov_p2.abort();
        drop(ov_srv_arc);
        drop(ov_cli_arc);
        ctx.active_conns.lock().unwrap().clear();
        for (cli_c, sa, ca, p1, p2) in filler_handles {
            cli_c.close(0u32.into(), b"done");
            p1.abort();
            p2.abort();
            let _ = p1.await;
            let _ = p2.await;
            d_mux.close_relay_slot_for_addr(sa.virtual_addr());
            cli_mux.close_relay_slot_for_addr(ca.virtual_addr());
            drop(sa);
            drop(ca);
        }
        assert_eq!(d_mux.active_relay_slots(), 0);

        // 2. Mid-stream revocation in `datagram_fut`: unpin peer without calling `disconnect_pubkey`,
        //    send a datagram, and assert the virtual relay slot & ActiveHostRelay close immediately.
        let (mid_acc, mid_cli, mid_srv_arc, mid_cli_arc, mid_closed, mid_p1, mid_p2) =
            connect_via_virtual_slots(&direct_srv, &d_mux, &client, &cli_mux).await;
        let mid_remote = mid_acc.conn.remote_address();
        let (mid_cancel_tx, mid_cancel_rx) = tokio::sync::watch::channel(false);
        ctx.relay_state.lock().unwrap().active.insert(
            make_valid_sid(0x81),
            ActiveHostRelay {
                id: 99_002,
                from_device_id: [0x81; 16],
                peer_fp48: mob_fp48,
                virtual_addr: Some(mid_remote),
                cancel_tx: mid_cancel_tx,
            },
        );
        let mid_task = tokio::spawn(handle_peer_connection(
            mid_acc.conn,
            mob_fp48,
            CryptoProfileId::Cnsa2Strict,
            SdrWireMode::LegacyCnimeV2,
            PeerPublicKey::MlDsa87(mob_pk),
            Some(ctx.clone()),
        ));
        for _ in 0..40 {
            if !ctx.active_conns.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        ctx.unified_trust.lock().unwrap().records.clear();
        ctx.trust_state.lock().unwrap().pinned_pubkeys.clear();
        let frame = Frame::new_p2p_v2(MessageKind::RankRequest, vec![0_u8; 4], 1, 1, 1, 1).unwrap();
        let _ = send_cnip_datagram(&mid_cli, &frame);
        let mut mid_slot_closed = false;
        for _ in 0..80 {
            if *mid_closed.borrow() {
                mid_slot_closed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(mid_slot_closed, "mid-stream revoke must close virtual relay slot");
        assert!(*mid_cancel_rx.borrow(), "mid-stream revoke must cancel ActiveHostRelay");
        assert!(ctx.relay_state.lock().unwrap().active.is_empty());
        assert_eq!(d_mux.active_relay_slots(), 0);

        let _ = tokio::time::timeout(Duration::from_secs(2), mid_task).await;
        mid_cli.close(0u32.into(), b"done");
        mid_p1.abort();
        mid_p2.abort();
        drop(mid_srv_arc);
        drop(mid_cli_arc);
        direct_srv.close();
        client.close();
        bridge.stop();
    }

    #[test]
    fn score_rank_request_distinguishes_neural_lm_and_base_without_double_counting_lm() {
        use ime_ipc_protocol::RankCandidatePayload;
        let req = RankRequestPayload {
            context_epoch: 5,
            pool_revision: 9,
            deadline_ms: 80,
            syllable_count: 5,
            normalized_pinyin: "shi li hou xuan jia".to_owned(),
            left_context: String::new(),
            candidates: vec![
                RankCandidatePayload {
                    stable_id: 1,
                    text: "示例候选甲".to_owned(),
                    base_score: 0.0,
                    base_rank: 0,
                    consumed_input_bytes: 16,
                },
                RankCandidatePayload {
                    stable_id: 2,
                    text: "示例候选乙".to_owned(),
                    base_score: -1.0,
                    base_rank: 1,
                    consumed_input_bytes: 16,
                },
            ],
        };

        // 1) Compact neural tier -> "cnime-host-neural" / "1" with exact +1.15 * nl.
        let compact_resp =
            score_rank_request_with(&req, Some(&[-12.0, -20.0]), false, true, Instant::now());
        assert_eq!(compact_resp.model_id, HOST_MODEL_ID_NEURAL_V1);
        assert_eq!(compact_resp.model_version, HOST_MODEL_VERSION_NEURAL_V1);
        assert!((compact_resp.scores[0].score - (0.0 + 1.15 * -12.0)).abs() < 1e-4);
        assert!((compact_resp.scores[1].score - (-1.0 + 1.15 * -20.0)).abs() < 1e-4);

        // 1b) Large 29.5M neural tier -> "cnime-host-neural-v2" / "2-w1.85" with exact +1.85 * nl.
        let large_resp =
            score_rank_request_with(&req, Some(&[-12.0, -20.0]), true, true, Instant::now());
        assert_eq!(large_resp.model_id, HOST_MODEL_ID_NEURAL_V2);
        assert_eq!(large_resp.model_version, HOST_MODEL_VERSION_NEURAL_V2);
        assert!((large_resp.scores[0].score - (0.0 + 1.85 * -12.0)).abs() < 1e-4);
        assert!((large_resp.scores[1].score - (-1.0 + 1.85 * -20.0)).abs() < 1e-4);
        // SAFE-001: wire-encoded RankResponsePayload contains only opaque stable_id/score/model labels
        // and never echoes user plaintext from left_context or candidate strings.
        let encoded_large = large_resp.encode().expect("v2 response must encode cleanly");
        let decoded_large = RankResponsePayload::decode(&encoded_large).expect("decode v2");
        assert_eq!(decoded_large.model_id, HOST_MODEL_ID_NEURAL_V2);
        assert_eq!(decoded_large.model_version, HOST_MODEL_VERSION_NEURAL_V2);
        let wire_lossy = String::from_utf8_lossy(&encoded_large);
        assert!(!wire_lossy.contains("示例候选甲"));
        assert!(!wire_lossy.contains("shi li"));

        // 2) Non-finite or mismatched neural output falls back cleanly without claiming neural.
        let bad_nl =
            score_rank_request_with(&req, Some(&[f32::NAN, -10.0]), true, true, Instant::now());
        assert_eq!(bad_nl.model_id, "cnime-host-lm");
        assert_eq!(bad_nl.model_version, "1");
        assert!((bad_nl.scores[0].score - 0.0).abs() < 1e-6);
        assert!((bad_nl.scores[1].score - -1.0).abs() < 1e-6);

        // 3) LM fallback preserves base_score without double-counting 0.70 * cont_lp.
        let lm_resp = score_rank_request_with(&req, None, true, true, Instant::now());
        assert_eq!(lm_resp.model_id, "cnime-host-lm");
        assert_eq!(lm_resp.model_version, "1");
        assert!((lm_resp.scores[0].score - 0.0).abs() < 1e-6);
        assert!((lm_resp.scores[1].score - -1.0).abs() < 1e-6);

        // 4) No neural & no LM -> "cnime-host-base".
        let base_resp = score_rank_request_with(&req, None, false, false, Instant::now());
        assert_eq!(base_resp.model_id, "cnime-host-base");
        assert_eq!(base_resp.model_version, "1");
        assert!((base_resp.scores[0].score - 0.0).abs() < 1e-6);
        assert!((base_resp.scores[1].score - -1.0).abs() < 1e-6);
    }

    #[test]
    fn passport_refresh_same_seq_fresh_timestamps_rotates_signal_ws_seamlessly() {
        use std::net::TcpListener;

        let sk = ClientSigningKey::generate("ck-ts-test").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let uid = [0x19; 16];
        let self_uuid = [0x11; 16];
        let self_id = MlDsa87Identity::generate().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());

        let base_ts = now_unix_secs().saturating_sub(86_400 * 2);
        let p1 = make_test_passport("p-ts-1", now_unix_secs() + 86_400 * 10);
        let p2 = make_test_passport("p-ts-2", now_unix_secs() + 86_400 * 11);

        let make_dir = |issued_at: i64| {
            let wire = PeerDirectoryWire {
                v: 2,
                pv: CNIME_NET_PROTOCOL_VERSION,
                uid: format_uuid(&uid),
                user_epoch: 2,
                dir_seq: 5,
                lan_discovery_key_b64: encode_b64url(&[0x44; 32]),
                issued_at,
                devices: vec![make_dir_device(self_uuid, "TsPC", "windows", true, &self_id)],
            };
            let env = sign_envelope(DOMAIN_PEER_DIRECTORY, &wire, &[&sk]).unwrap();
            let verified = verify_peer_directory(&env, &ks, Some(uid)).unwrap();
            (verified, env)
        };
        let make_rm = |generated_at: i64| {
            let wire = RelayMapWire {
                v: 2,
                pv: CNIME_NET_PROTOCOL_VERSION,
                map_seq: 3,
                generated_at,
                nodes: vec![RelayMapNode {
                    id: "jp-ts-1".to_owned(),
                    region: "jp".to_owned(),
                    signal_base_url: base_url.clone(),
                    relay_ws_base_url: base_url.replacen("http://", "ws://", 1),
                    stun_addrs: Vec::new(),
                    udp_relay_addr: String::new(),
                    priority: 100,
                    protocol_version: CNIME_NET_PROTOCOL_VERSION,
                }],
            };
            let env = sign_envelope(DOMAIN_RELAY_MAP, &wire, &[&sk]).unwrap();
            let verified = verify_relay_map(&env, &ks, true).unwrap();
            (verified, env)
        };

        let (v_dir_t0, _dir_env_t0) = make_dir(base_ts);
        let (v_rm_t0, rm_env_t0) = make_rm(base_ts);
        let (_v_dir_t1, dir_env_t1) = make_dir(base_ts + 86_400);
        let (_v_rm_t1, rm_env_t1) = make_rm(base_ts + 86_400);
        assert_ne!(
            v_dir_t0.raw_sha384,
            verify_peer_directory(&dir_env_t1, &ks, Some(uid)).unwrap().raw_sha384,
            "raw envelope bytes must differ when issued_at advances"
        );
        assert_ne!(
            v_rm_t0.raw_sha384,
            verify_relay_map(&rm_env_t1, &ks, true).unwrap().raw_sha384,
            "raw envelope bytes must differ when generated_at advances"
        );

        let signal_auths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let signal_auths_srv = Arc::clone(&signal_auths);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let p2_srv = p2.clone();

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut conns = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        let (req_line, headers) = parse_mock_request_line_and_headers(&raw);
                        let auth_hdr = headers
                            .iter()
                            .find(|(k, _)| k == "authorization")
                            .map(|(_, v)| v.clone())
                            .unwrap_or_default();
                        if req_line.contains("/api/v1/ime/signal") {
                            let ws_key = headers
                                .iter()
                                .find(|(k, _)| k == "sec-websocket-key")
                                .map(|(_, v)| v.clone())
                                .unwrap_or_default();
                            signal_auths_srv.lock().unwrap().push(auth_hdr);
                            write_mock_ws_upgrade(&mut stream, &ws_key);
                            let _ = read_mock_ws_client_text(&mut stream);
                            write_mock_ws_text(
                                &mut stream,
                                r#"{"type":"welcome","node_id":"jp-ts-1","server_time":"2026-12-28T00:00:00Z","ping_interval_s":25}"#,
                            );
                            let done_c = Arc::clone(&done_srv);
                            conns.push(thread::spawn(move || {
                                while !done_c.load(Ordering::Acquire) {
                                    thread::sleep(Duration::from_millis(15));
                                }
                                let _ = stream.shutdown(std::net::Shutdown::Both);
                            }));
                        } else if req_line.contains("/api/v1/ime/passport/refresh") {
                            // Delay slightly so `/signal` establishes `p1` first, then seamless rotation runs!
                            thread::sleep(Duration::from_millis(80));
                            let body = serde_json::json!({
                                "passport": p2_srv,
                                "passport_expires_at": "2027-01-12T00:00:00Z",
                                "peer_directory": dir_env_t1,
                                "relay_map": rm_env_t1,
                            })
                            .to_string();
                            write_mock_http_response(&mut stream, "200 OK", &body);
                        } else {
                            write_mock_http_response(&mut stream, "404 Not Found", "{}");
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            for h in conns {
                let _ = h.join();
            }
        });

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-ts-refresh-test-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked(self_uuid, &self_id);
        blob.hub_base_url = base_url;
        blob.user_id = Some(uid);
        blob.user_epoch = 2;
        blob.dir_seq = 5;
        blob.peer_directory_sha384 = Some(v_dir_t0.content_sha384.to_vec());
        blob.device_token = Some([0x6D; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(p1.clone());
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        // Force immediate 24h refresh on startup.
        blob.passport_refreshed_at_unix = 0;
        blob.relay_map_envelope = Some(rm_env_t0);
        blob.relay_map_seq = 3;
        blob.relay_map_sha384 = Some(v_rm_t0.content_sha384.to_vec());
        let creds_path = dir.join(store.credentials_filename());
        store.save(&creds_path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();

        let mut rotated = false;
        for _ in 0..80 {
            let cur = store.load(&creds_path).unwrap().unwrap();
            let auths = signal_auths.lock().unwrap().clone();
            if cur.passport.as_deref() == Some(p2.as_str())
                && auths.iter().any(|h| h == &format!("Bearer {p2}"))
            {
                rotated = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        assert!(
            rotated,
            "24h Passport refresh at same dir_seq/map_seq with newer issued_at/generated_at must succeed and seamlessly rotate /signal WS; auths={:?}",
            signal_auths.lock().unwrap()
        );

        bridge.stop();
        done.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[test]
    fn revocation_proof_rejects_unlinked_nil_uid_and_valid_device_revoke_triggers_passport_refresh()
    {
        let sk = ClientSigningKey::generate("ck-niluid-test").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let uid = [0x42; 16];
        let self_uuid = [0x01; 16];
        let peer_uuid = [0x77; 16];
        let self_id = MlDsa87Identity::generate().unwrap();
        let peer_id = MlDsa87Identity::generate().unwrap();

        let proof = sign_envelope(
            DOMAIN_REVOCATION_PROOF,
            &RevocationProofWire {
                v: 2,
                pv: CNIME_NET_PROTOCOL_VERSION,
                kind: "device_revoke".to_owned(),
                uid: format_uuid(&uid),
                did: format_uuid(&peer_uuid),
                min_epoch: 0,
                revoked_at: now_unix_secs(),
                expires_at: now_unix_secs() + 86_400,
            },
            &[&sk],
        )
        .unwrap();

        // Part A: Unlinked device (`user_id == None`, `device_token == None`) with a QR peer.
        // A signed `RevocationProof` from another account MUST be ignored completely!
        let store_a = Arc::new(InMemoryCredentialsStore::default());
        let dir_a = PathBuf::from(format!("mem-niluid-a-{}", std::process::id()));
        let mut blob_a = DeviceCredentialsBlob::new_unlinked(self_uuid, &self_id);
        blob_a.trusted_peers.push(TrustedPeer {
            device_id: peer_uuid,
            device_name: "QrOnly".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        let path_a = dir_a.join(store_a.credentials_filename());
        store_a.save(&path_a, &blob_a).unwrap();

        let env_a = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store_a.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge_a = P2pHostBridge::start_from_dir_with_env_inner(
            &dir_a,
            "127.0.0.1:0".parse().unwrap(),
            env_a,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            Arc::clone(&ks),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();
        let ctx_a = bridge_a.ctx.as_ref().unwrap().clone();
        assert!(!handle_signed_revocation_proof(&ctx_a, &proof));
        let after_a = store_a.load(&path_a).unwrap().unwrap();
        assert_eq!(after_a.trusted_peers.len(), 1);
        assert!(!after_a.is_peer_revoked(&peer_uuid, &peer_id.fingerprint_sha384()));
        bridge_a.stop();

        // Part B: Linked device (`user_id == Some(uid)`, `device_token == Some(...)`) receives a
        // valid non-self `DeviceRevoke` -> evicts peer AND triggers immediate passport refresh
        // (to pull rotated `lan_discovery_key` and bumped `dir_seq`).
        let store_b = Arc::new(InMemoryCredentialsStore::default());
        let dir_b = PathBuf::from(format!("mem-niluid-b-{}", std::process::id()));
        let mut blob_b = DeviceCredentialsBlob::new_unlinked(self_uuid, &self_id);
        blob_b.hub_base_url = "http://127.0.0.1:1".to_owned();
        blob_b.user_id = Some(uid);
        blob_b.user_epoch = 1;
        blob_b.dir_seq = 1;
        blob_b.device_token = Some([0x55; DEVICE_TOKEN_BYTES]);
        blob_b.passport = Some(make_test_passport("p-b", now_unix_secs() + 86_400 * 10));
        blob_b.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob_b.passport_refreshed_at_unix = now_unix_secs();
        blob_b
            .trusted_peers
            .push(make_hub_trusted_peer(peer_uuid, "HubPhone", &peer_id));
        let path_b = dir_b.join(store_b.credentials_filename());
        store_b.save(&path_b, &blob_b).unwrap();

        let env_b = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store_b.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge_b = P2pHostBridge::start_from_dir_with_env_inner(
            &dir_b,
            "127.0.0.1:0".parse().unwrap(),
            env_b,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();
        let ctx_b = bridge_b.ctx.as_ref().unwrap().clone();
        // Reset wake flag after startup settles, then deliver proof.
        thread::sleep(Duration::from_millis(40));
        ctx_b
            .passport_refresh_requested
            .store(false, Ordering::Release);
        assert!(handle_signed_revocation_proof(&ctx_b, &proof));
        let after_b = store_b.load(&path_b).unwrap().unwrap();
        assert!(after_b.trusted_peers.is_empty());
        assert!(after_b.is_peer_revoked(&peer_uuid, &peer_id.fingerprint_sha384()));
        bridge_b.stop();
        // Re-save peer and run with stopped worker so `passport_refresh_requested` stays observable.
        store_b.save(&path_b, &blob_b).unwrap();
        ctx_b
            .passport_refresh_requested
            .store(false, Ordering::Release);
        assert!(handle_signed_revocation_proof(&ctx_b, &proof));
        assert!(
            ctx_b.passport_refresh_requested.load(Ordering::Acquire),
            "valid non-self DeviceRevoke must request immediate Passport/PeerDirectory refresh to rotate lan_discovery_key"
        );
    }

    #[test]
    fn hub_account_status_tracks_live_connected_peers_deduped_and_clears_on_disconnect() {
        let sk = ClientSigningKey::generate("ck-online-peers").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let pc_id = MlDsa87Identity::generate().unwrap();
        let phone_a_id = MlDsa87Identity::generate().unwrap();
        let phone_b_id = MlDsa87Identity::generate().unwrap();
        let uid = [0x61; 16];
        let pc_uuid = [0x62; 16];
        let phone_a_uuid = [0x63; 16];
        let phone_b_uuid = [0x64; 16];

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-online-peers-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked(pc_uuid, &pc_id);
        blob.hub_base_url = "http://127.0.0.1:1".to_owned();
        blob.user_id = Some(uid);
        blob.user_epoch = 1;
        blob.dir_seq = 1;
        blob.device_token = Some([0x77; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(make_test_passport("p-on", now_unix_secs() + 86_400 * 10));
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_unix_secs();
        blob.trusted_peers
            .push(make_hub_trusted_peer(phone_a_uuid, "PhoneA", &phone_a_id));
        blob.trusted_peers
            .push(make_hub_trusted_peer(phone_b_uuid, "PhoneB", &phone_b_id));
        let path = dir.join(store.credentials_filename());
        store.save(&path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store,
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();
        let addr = bridge.listen_addr();
        let phone_a_hex = format_uuid(&phone_a_uuid);
        let phone_b_hex = format_uuid(&phone_b_uuid);

        let st0 = bridge.hub_account_status().unwrap();
        assert!(st0.linked);
        assert_eq!(st0.online_peers, 0);
        assert_eq!(st0.peers.len(), 2);
        assert!(st0.peers.iter().all(|p| !p.online));

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client_a = {
            let _g = rt.enter();
            P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &phone_a_id,
                TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
            )
            .unwrap()
        };
        let client_b = {
            let _g = rt.enter();
            P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &phone_b_id,
                TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
            )
            .unwrap()
        };

        // 1) Phone A connects -> online_peers == 1, only PhoneA online.
        let conn_a1 = rt.block_on(client_a.connect(addr)).unwrap();
        let mut st1 = bridge.hub_account_status().unwrap();
        for _ in 0..40 {
            if st1.online_peers == 1 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
            st1 = bridge.hub_account_status().unwrap();
        }
        assert_eq!(st1.online_peers, 1);
        assert!(st1.peers.iter().any(|p| p.device_id_hex == phone_a_hex && p.online));
        assert!(st1.peers.iter().any(|p| p.device_id_hex == phone_b_hex && !p.online));

        // 2) Second concurrent connection from SAME Phone A -> deduplicated, still online_peers == 1!
        let conn_a2 = rt.block_on(client_a.connect(addr)).unwrap();
        thread::sleep(Duration::from_millis(60));
        let st_dup = bridge.hub_account_status().unwrap();
        assert_eq!(st_dup.online_peers, 1);

        // 3) Phone B connects -> online_peers == 2, both online.
        let conn_b = rt.block_on(client_b.connect(addr)).unwrap();
        let mut st2 = bridge.hub_account_status().unwrap();
        for _ in 0..40 {
            if st2.online_peers == 2 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
            st2 = bridge.hub_account_status().unwrap();
        }
        assert_eq!(st2.online_peers, 2);
        assert!(st2.peers.iter().all(|p| p.online));

        // 4) Close both Phone A connections -> online_peers drops to 1 (Phone B stays online).
        conn_a1.close(0u32.into(), b"bye-a1");
        conn_a2.close(0u32.into(), b"bye-a2");
        client_a.close();
        let mut st3 = bridge.hub_account_status().unwrap();
        for _ in 0..80 {
            if st3.online_peers == 1 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
            st3 = bridge.hub_account_status().unwrap();
        }
        assert_eq!(st3.online_peers, 1);
        assert!(st3.peers.iter().any(|p| p.device_id_hex == phone_a_hex && !p.online));
        assert!(st3.peers.iter().any(|p| p.device_id_hex == phone_b_hex && p.online));

        // 5) Close Phone B -> online_peers drops back to 0.
        conn_b.close(0u32.into(), b"bye-b");
        client_b.close();
        let mut st4 = bridge.hub_account_status().unwrap();
        for _ in 0..80 {
            if st4.online_peers == 0 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
            st4 = bridge.hub_account_status().unwrap();
        }
        assert_eq!(st4.online_peers, 0);
        assert!(st4.peers.iter().all(|p| !p.online));

        // 6) Revoking an actively connected peer immediately removes it from both `peers` and `online_peers`.
        let client_b2 = {
            let _g = rt.enter();
            P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &phone_b_id,
                TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
            )
            .unwrap()
        };
        let _conn_b2 = rt.block_on(client_b2.connect(addr)).unwrap();
        let mut st5 = bridge.hub_account_status().unwrap();
        for _ in 0..40 {
            if st5.online_peers == 1 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
            st5 = bridge.hub_account_status().unwrap();
        }
        assert_eq!(st5.online_peers, 1);
        bridge.remove_pinned_pubkey(phone_b_id.public_key_bytes());
        // Simulate credentials already saved without PhoneB while verifying `online_peers` strictly
        // matches active trusted `peers` (never inflated by non-trusted/removed pubkeys).
        if let Some(ref ctx) = bridge.ctx {
            let _g = ctx.creds_lock.lock().unwrap();
            let mut cur = ctx.env.credentials.load(&ctx.creds_path).unwrap().unwrap();
            cur.trusted_peers.retain(|p| p.device_id != phone_b_uuid);
            cur.record_revoked_peer(phone_b_uuid, &phone_b_id.fingerprint_sha384());
            ctx.env.credentials.save(&ctx.creds_path, &cur).unwrap();
        }
        let st6 = bridge.hub_account_status().unwrap();
        assert_eq!(st6.online_peers, 0);
        assert_eq!(st6.peers.len(), 1);
        assert_eq!(st6.peers.iter().filter(|p| p.online).count(), st6.online_peers);
        client_b2.close();

        bridge.stop();
        drop(rt);
    }

    #[test]
    fn diag_logger_emits_redacted_p2p_events_with_zero_secret_leakage_and_respects_disabled_flag() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        // 1. Verify classify_peer_channel across all channel classes (including IPv4-mapped IPv6).
        assert_eq!(classify_peer_channel("198.18.0.1:41890".parse().unwrap()), "RELAY");
        assert_eq!(
            classify_peer_channel("[::ffff:198.19.1.2]:41890".parse().unwrap()),
            "RELAY"
        );
        assert_eq!(classify_peer_channel("192.168.1.9:41890".parse().unwrap()), "LAN");
        assert_eq!(classify_peer_channel("10.0.0.5:41890".parse().unwrap()), "LAN");
        assert_eq!(classify_peer_channel("127.0.0.1:41890".parse().unwrap()), "LAN");
        assert_eq!(classify_peer_channel("[::1]:41890".parse().unwrap()), "LAN");
        assert_eq!(classify_peer_channel("[fd12::1]:41890".parse().unwrap()), "LAN");
        assert_eq!(classify_peer_channel("[fe80::1]:41890".parse().unwrap()), "LAN");
        assert_eq!(
            classify_peer_channel("[2001:db8::42]:41890".parse().unwrap()),
            "IPv6"
        );
        assert_eq!(classify_peer_channel("203.0.113.77:54321".parse().unwrap()), "STUN");
        assert_eq!(
            classify_peer_channel("[::ffff:203.0.113.77]:54321".parse().unwrap()),
            "STUN"
        );

        #[derive(Default)]
        struct CaptureDiagLogger {
            enabled: AtomicBool,
            events: Mutex<Vec<(P2pDiagLevel, String, String)>>,
        }
        impl P2pDiagLogger for CaptureDiagLogger {
            fn is_enabled(&self) -> bool {
                self.enabled.load(Ordering::Acquire)
            }
            fn log_event(&self, level: P2pDiagLevel, event: &'static str, detail: &str) {
                assert!(
                    !detail.contains('\n') && !detail.contains('\r'),
                    "diag detail must be single-line: {detail:?}"
                );
                self.events
                    .lock()
                    .unwrap()
                    .push((level, event.to_owned(), detail.to_owned()));
            }
        }

        // 2. When disabled, p2p_diag! MUST NOT evaluate or log anything.
        let disabled_logger = Arc::new(CaptureDiagLogger {
            enabled: AtomicBool::new(false),
            events: Mutex::new(Vec::new()),
        });
        let opt_disabled: Option<Arc<dyn P2pDiagLogger>> = Some(disabled_logger.clone());
        let mut evaluated = false;
        p2p_diag!(
            opt_disabled,
            P2pDiagLevel::Info,
            "should_not_emit",
            "val={}",
            {
                evaluated = true;
                123
            }
        );
        assert!(!evaluated, "disabled diag logger must skip format! evaluation");
        assert!(disabled_logger.events.lock().unwrap().is_empty());

        // 3. End-to-end P2pSwitch::with_diag_logger + /signal + punch + relay_invite + peer connect/disconnect
        //    with sentinel secrets injected to guarantee 0 credential/IP/plaintext leakage!
        let logger = Arc::new(CaptureDiagLogger {
            enabled: AtomicBool::new(true),
            events: Mutex::new(Vec::new()),
        });
        let sk = ClientSigningKey::generate("ck-diag").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let pc_id = MlDsa87Identity::generate().unwrap();
        let phone_id = MlDsa87Identity::generate().unwrap();
        let uid = [0x91; 16];
        let pc_uuid = [0x92; 16];
        let phone_uuid = [0x93; 16];
        let phone_uuid_str = format_uuid(&phone_uuid);

        let sentinel_session_id = "SentinelRelaySession_0123456789abcdefghijkl";
        assert_eq!(sentinel_session_id.len(), 43);
        let sentinel_ws_path = format!("/api/v1/ime/relay?session={sentinel_session_id}");
        let sentinel_passport = make_test_passport("SENTINEL_PASSPORT_SECRET", now_unix_secs() + 86_400 * 10);
        let sentinel_device_token = [0xD4_u8; DEVICE_TOKEN_BYTES];
        let sentinel_token_b64 = BASE64_STD.encode(sentinel_device_token);
        let sentinel_lan_key = [0xE5_u8; LAN_DISCOVERY_KEY_BYTES];
        let sentinel_lan_key_hex = encode_hex(&sentinel_lan_key);
        let sentinel_public_ip = "203.0.113.77:54321";
        let sentinel_clipboard = "SECRET_CLIPBOARD_PASSWORD_999";

        // Mock relay node serving:
        // - 1st /signal connect: 503 error (triggers signal_connect_failed)
        // - 2nd /signal connect: 101 -> welcome -> punch (trusted) -> relay_invite (accepted + bad_target) -> 4001 close
        // - /relay WS connect: 101 -> close (triggers relay_bridge_connected + relay_bridge_closed)
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mock_addr = listener.local_addr().unwrap();
        let mock_url = format!("http://{mock_addr}");
        let ws_path_srv = sentinel_ws_path.clone();
        let phone_uuid_srv = phone_uuid_str.clone();
        let srv_handle = thread::spawn(move || {
            let read_req = |s: &mut std::net::TcpStream| -> String {
                let mut buf = Vec::new();
                let mut tmp = [0_u8; 1024];
                loop {
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                String::from_utf8_lossy(&buf).into_owned()
            };
            let ws_accept = |req: &str| -> String {
                let key = req
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("Sec-WebSocket-Key")
                            .then(|| v.trim().to_owned())
                    })
                    .unwrap();
                let mut ctx = aws_lc_rs::digest::Context::new(&aws_lc_rs::digest::SHA1_FOR_LEGACY_USE_ONLY);
                ctx.update(key.as_bytes());
                ctx.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
                BASE64_STD.encode(ctx.finish().as_ref())
            };
            let ws_frame = |opcode: u8, payload: &[u8]| -> Vec<u8> {
                let mut out = vec![0x80 | opcode];
                if payload.len() <= 125 {
                    out.push(payload.len() as u8);
                } else {
                    out.push(126);
                    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
                }
                out.extend_from_slice(payload);
                out
            };

            // 1. First /signal attempt -> HTTP 503
            if let Ok((mut s1, _)) = listener.accept() {
                let _ = read_req(&mut s1);
                let _ = s1.write_all(
                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                );
            }
            // 2. Second /signal attempt -> HTTP 101 + welcome + punch + relay_invite(bad_target) + relay_invite(valid)
            let mut relay_ws_thread = None;
            if let Ok((mut s2, _)) = listener.accept() {
                let req = read_req(&mut s2);
                let accept = ws_accept(&req);
                let mut resp = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                )
                .into_bytes();
                resp.extend_from_slice(&ws_frame(
                    0x01,
                    br#"{"type":"welcome","node_id":"jp-diag-1","server_time":"2026-12-29T00:00:00Z","ping_interval_s":25}"#,
                ));
                let _ = s2.write_all(&resp);
                // Read client presence frame (best effort).
                let mut pres_buf = [0_u8; 512];
                let _ = s2.read(&mut pres_buf);
                let punch_json = format!(
                    r#"{{"type":"punch","from_device_id":"{phone_uuid_srv}","lan_addrs":["192.168.1.44:41890"],"ipv6_addrs":[],"stun_ipv4":"{sentinel_public_ip}","nat_type":"cone","sent_at":"2026-12-29T00:00:01Z"}}"#
                );
                let _ = s2.write_all(&ws_frame(0x01, punch_json.as_bytes()));
                let bad_inv = format!(
                    r#"{{"type":"relay_invite","protocol_version":2,"transport":"wss","session_id":"{sentinel_session_id}","from_device_id":"{phone_uuid_srv}","relay_id":"evil-node","ws_path":"{ws_path_srv}","expires_in_s":10}}"#
                );
                let _ = s2.write_all(&ws_frame(0x01, bad_inv.as_bytes()));
                let ok_inv = format!(
                    r#"{{"type":"relay_invite","protocol_version":2,"transport":"wss","session_id":"{sentinel_session_id}","from_device_id":"{phone_uuid_srv}","relay_id":"jp-diag-1","ws_path":"{ws_path_srv}","expires_in_s":10}}"#
                );
                let _ = s2.write_all(&ws_frame(0x01, ok_inv.as_bytes()));

                // Accept the host's invited /relay WS connection in a helper thread.
                if let Ok((mut s3, _)) = listener.accept() {
                    let req3 = read_req(&mut s3);
                    let acc3 = ws_accept(&req3);
                    let mut r3 = format!(
                        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {acc3}\r\n\r\n"
                    )
                    .into_bytes();
                    r3.extend_from_slice(&ws_frame(0x01, br#"{"event":"ready"}"#));
                    let _ = s3.write_all(&r3);
                    relay_ws_thread = Some(thread::spawn(move || {
                        thread::sleep(Duration::from_millis(60));
                        let _ = s3.write_all(&ws_frame(0x08, &1000_u16.to_be_bytes()));
                    }));
                }

                thread::sleep(Duration::from_millis(80));
                let mut close_body = WS_CLOSE_SUPERSEDED.to_be_bytes().to_vec();
                close_body.extend_from_slice(b"superseded");
                let _ = s2.write_all(&ws_frame(0x08, &close_body));
            }
            if let Some(t) = relay_ws_thread {
                let _ = t.join();
            }
        });

        let rm_env = ime_p2p_quic::sign_envelope(
            ime_p2p_quic::DOMAIN_RELAY_MAP,
            &ime_p2p_quic::RelayMapWire {
                v: 2,
                pv: CNIME_NET_PROTOCOL_VERSION,
                map_seq: 1,
                generated_at: 1_798_400_000,
                nodes: vec![RelayMapNode {
                    id: "jp-diag-1".to_owned(),
                    region: "ap-northeast".to_owned(),
                    signal_base_url: mock_url.clone(),
                    relay_ws_base_url: mock_url.replacen("http://", "ws://", 1),
                    stun_addrs: vec![],
                    udp_relay_addr: String::new(),
                    priority: 10,
                    protocol_version: CNIME_NET_PROTOCOL_VERSION,
                }],
            },
            &[&sk],
        )
        .unwrap();
        let verified_rm = ime_p2p_quic::verify_relay_map(&rm_env, &ks, true).unwrap();

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-diag-logger-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked(pc_uuid, &pc_id);
        blob.hub_base_url = mock_url;
        blob.user_id = Some(uid);
        blob.user_epoch = 1;
        blob.dir_seq = 1;
        blob.device_token = Some(sentinel_device_token);
        blob.lan_discovery_key = Some(sentinel_lan_key);
        blob.passport = Some(sentinel_passport.clone());
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_unix_secs();
        blob.relay_map_envelope = Some(rm_env);
        blob.relay_map_seq = verified_rm.map_seq;
        blob.relay_map_sha384 = Some(verified_rm.content_sha384.to_vec());
        blob.trusted_peers
            .push(make_hub_trusted_peer(phone_uuid, "DiagPhone", &phone_id));
        let path = dir.join(store.credentials_filename());
        store.save(&path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store,
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut switch = P2pSwitch::new(dir, "127.0.0.1:0".parse().unwrap(), env)
            .with_diag_logger(logger.clone());
        switch.client_keys = ks;
        let cloned_switch = switch.clone_control_handle();
        cloned_switch.apply_collaboration_config(true, true, false);
        let listen_addr = cloned_switch.listen_addr().expect("bridge listening");
        cloned_switch.push_local_clipboard_text(sentinel_clipboard);

        // Connect and disconnect a pinned QUIC peer so peer_connected & peer_disconnected fire.
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let client = {
            let _g = rt.enter();
            ime_p2p_quic::P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &phone_id,
                TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
            )
            .unwrap()
        };
        let conn = rt.block_on(client.connect(listen_addr)).unwrap();
        thread::sleep(Duration::from_millis(80));
        conn.close(0u32.into(), b"bye");
        client.close();

        // Wait for mock /signal & /relay sequence to finish.
        let _ = srv_handle.join();
        thread::sleep(Duration::from_millis(120));
        cloned_switch.stop();
        drop(rt);

        let recorded = logger.events.lock().unwrap().clone();
        let event_names: HashSet<&str> = recorded.iter().map(|(_, e, _)| e.as_str()).collect();
        for required in [
            "listen_started",
            "listen_stopped",
            "stun_nat_changed",
            "signal_connect_failed",
            "signal_connected",
            "signal_disconnected",
            "punch_received",
            "relay_invite_received",
            "relay_bridge_connected",
            "relay_bridge_closed",
            "peer_connected",
            "peer_disconnected",
        ] {
            assert!(
                event_names.contains(required),
                "missing expected cat=p2p diag event `{required}`; captured: {recorded:?}"
            );
        }

        // Strict SAFE-001 sentinel zero-leakage audit across EVERY emitted event!
        let forbidden_sentinels = [
            sentinel_passport.as_str(),
            "SENTINEL_PASSPORT_SECRET",
            sentinel_token_b64.as_str(),
            sentinel_session_id,
            sentinel_ws_path.as_str(),
            sentinel_lan_key_hex.as_str(),
            phone_uuid_str.as_str(),
            sentinel_public_ip,
            "203.0.113.77",
            "192.168.1.44",
            sentinel_clipboard,
        ];
        for (lvl, ev, detail) in &recorded {
            for secret in &forbidden_sentinels {
                assert!(
                    !detail.contains(secret) && !ev.contains(secret),
                    "PRIVACY VIOLATION: diag event ({lvl:?}, {ev}, {detail}) leaked sentinel `{secret}`"
                );
            }
        }
    }

    #[tokio::test]
    async fn pair_request_v3_protocol_mismatch_replies_ack_without_burning_pc_window() {
        let dir = PathBuf::from(format!("mem-pair-pv-mismatch-{}", std::process::id()));
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
        )
        .unwrap();
        let ticket_view = bridge.begin_pairing_window(Duration::from_secs(60)).unwrap();
        let ticket = QrPairingTicket::from_uri(&ticket_view.uri).unwrap();
        let server_addr = bridge.listen_addr();

        let mob_id = MlDsa87Identity::generate().unwrap();
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PairingFingerprint {
                expected_sha384: ticket.fingerprint_sha384,
                learned_pubkey: Arc::new(Mutex::new(None)),
            },
        )
        .unwrap();

        let conn = client.connect(server_addr).await.unwrap();
        let (mut send, mut recv) = conn.open_bi().await.unwrap();
        let bad_pv_req = PairRequestV3 {
            protocol_version: 99,
            device_id_hex: "11".repeat(16),
            device_name: "FuturePhone".to_owned(),
            platform: PlatformKind::Android,
            proof_b64: encode_proof_b64(&[0x11; SHA384_BYTES]),
        };
        write_envelope_frame(
            &mut send,
            &SyncEnvelope {
                kind: PAIR_REQUEST_KIND.to_owned(),
                revision: 3,
                body: serde_json::to_string(&bad_pv_req).unwrap(),
            },
        )
        .await
        .unwrap();
        send.finish().unwrap();

        let ack_env = tokio::time::timeout(
            Duration::from_secs(2),
            read_envelope_frame(&mut recv, MAX_PAIRING_ENVELOPE_BYTES),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(ack_env.kind, PAIR_ACK_KIND);
        let ack: PairAckV3 = serde_json::from_str(&ack_env.body).unwrap();
        assert!(!ack.accepted);
        assert_eq!(ack.protocol_version, CNIME_NET_PROTOCOL_VERSION);
        assert_eq!(ack.reason.as_deref(), Some(CNIME_PROTOCOL_MISMATCH_CODE));

        // PC pairing window MUST remain active (`Waiting`, NOT `Burned`)!
        assert!(
            matches!(bridge.poll_pairing_state(), PairingPollView::Waiting { .. }),
            "protocol mismatch must NOT burn PC 120s pairing window"
        );
        assert!(
            bridge
                .ctx
                .as_ref()
                .unwrap()
                .trust_state
                .lock()
                .unwrap()
                .active_pairing
                .is_some()
        );

        client.close();
        bridge.stop();
    }

    #[test]
    fn quarantined_pairing_ip_filter_blocks_public_wan_and_relay_while_allowing_lan_and_overlay() {
        assert!(is_allowed_quarantined_pairing_ip("192.168.1.10".parse().unwrap()));
        assert!(is_allowed_quarantined_pairing_ip("10.0.0.2".parse().unwrap()));
        assert!(is_allowed_quarantined_pairing_ip("100.64.0.5".parse().unwrap()));
        assert!(is_allowed_quarantined_pairing_ip("127.0.0.1".parse().unwrap()));
        assert!(is_allowed_quarantined_pairing_ip("fe80::1".parse().unwrap()));
        assert!(is_allowed_quarantined_pairing_ip("fd7a:115c:a1e0::1".parse().unwrap()));
        assert!(!is_allowed_quarantined_pairing_ip("203.0.113.10".parse().unwrap()));
        assert!(!is_allowed_quarantined_pairing_ip("198.18.0.1".parse().unwrap()));
        assert!(!is_allowed_quarantined_pairing_ip("2001:db8::1".parse().unwrap()));
    }

    #[test]
    fn signal_ws_426_protocol_mismatch_stops_tight_reconnect_loop_for_node() {
        use std::net::TcpListener;

        let sk = ClientSigningKey::generate("ck-426").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (_rm, rm_env) = make_signed_test_relay_map(&sk, "jp-426-1", &base_url, 1);

        let hits = Arc::new(AtomicU64::new(0));
        let hits_srv = Arc::clone(&hits);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(6);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        if raw.contains("/api/v1/ime/signal") {
                            hits_srv.fetch_add(1, Ordering::Relaxed);
                            write_mock_http_response(
                                &mut stream,
                                "426 Upgrade Required",
                                r#"{"error":{"code":"protocol_version_mismatch","message":"require v2"}}"#,
                            );
                        } else {
                            write_mock_http_response(&mut stream, "503 Service Unavailable", "{}");
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let self_id = MlDsa87Identity::generate().unwrap();
        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-426-cool-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &self_id);
        blob.hub_base_url = base_url;
        blob.user_id = Some([0x09; 16]);
        blob.user_epoch = 1;
        blob.dir_seq = 1;
        blob.device_token = Some([0x55; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(make_test_passport("p426", now_unix_secs() + 86_400 * 10));
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_unix_secs();
        blob.relay_map_envelope = Some(rm_env);
        blob.relay_map_seq = 1;
        let path = dir.join(store.credentials_filename());
        store.save(&path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store,
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();

        for _ in 0..40 {
            if hits.load(Ordering::Relaxed) >= 1 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        // Sleep 600ms and confirm node entered 60m cooldown (only 1 hit, NO reconnect storm!).
        thread::sleep(Duration::from_millis(600));
        assert_eq!(
            hits.load(Ordering::Relaxed),
            1,
            "426 protocol_version_mismatch must cool down node immediately without tight reconnect loop"
        );

        bridge.stop();
        done.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[test]
    fn passport_refresh_426_protocol_mismatch_logs_warn_and_honors_60m_cooldown() {
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;

        struct CollectingDiagLogger {
            events: Arc<Mutex<Vec<(P2pDiagLevel, String, String)>>>,
        }
        impl P2pDiagLogger for CollectingDiagLogger {
            fn is_enabled(&self) -> bool {
                true
            }
            fn log_event(&self, level: P2pDiagLevel, event: &'static str, detail: &str) {
                self.events.lock().unwrap().push((
                    level,
                    event.to_owned(),
                    detail.to_owned(),
                ));
            }
        }

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&hits);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut s, _)) => {
                        let _ = s.set_nonblocking(false);
                        let _ = read_mock_http_request(&mut s);
                        hits_srv.fetch_add(1, Ordering::AcqRel);
                        let body = r#"{"error":{"code":"protocol_version_mismatch","message":"upgrade","min_protocol_version":2}}"#;
                        write_mock_http_response(&mut s, "426 Upgrade Required", body);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-pass426").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let self_id = MlDsa87Identity::generate().unwrap();
        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-pass426-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x12; 16], &self_id);
        blob.hub_base_url = base_url;
        blob.user_id = Some([0x19; 16]);
        blob.device_token = Some([0x66; DEVICE_TOKEN_BYTES]);
        // Missing passport => immediately due on startup!
        blob.passport = None;
        let path = dir.join(store.credentials_filename());
        store.save(&path, &blob).unwrap();

        let events = Arc::new(Mutex::new(Vec::new()));
        let diag: Arc<dyn P2pDiagLogger> = Arc::new(CollectingDiagLogger {
            events: Arc::clone(&events),
        });
        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store,
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_and_diag(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
            Some(diag),
        )
        .unwrap();

        // Wait until the worker has processed the 426 response and entered cooldown
        // (evidenced by the Warn diag event), rather than racing ahead of client read.
        for _ in 0..80 {
            let logged_426 = events.lock().unwrap().iter().any(|(lvl, ev, det)| {
                *lvl == P2pDiagLevel::Warn
                    && ev == "passport_refresh_proto_mismatch"
                    && det.contains("cooldown_s=3600")
            });
            if logged_426 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        // Spurious condvar wake WITHOUT force_requested must still honor the 60m cooldown!
        {
            let (lock, cvar) = &*bridge.ctx.as_ref().unwrap().wake_hub;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        thread::sleep(Duration::from_millis(250));
        assert_eq!(
            hits.load(Ordering::Acquire),
            1,
            "passport refresh 426 must honor 60m cooldown even across spurious wakeups"
        );
        {
            let logged = events.lock().unwrap();
            assert!(
                logged.iter().any(|(lvl, ev, det)| {
                    *lvl == P2pDiagLevel::Warn
                        && ev == "passport_refresh_proto_mismatch"
                        && det.contains("cooldown_s=3600")
                }),
                "expected passport_refresh_proto_mismatch Warn diag log, got: {logged:?}"
            );
        }

        bridge.stop();
        done.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[tokio::test]
    async fn wave3_latest_wins_isolates_rank_and_next_word_and_cancels_superseded_requests() {
        use ime_ipc_protocol::{
            NextWordCandidatePayload, RankCandidatePayload,
        };

        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &pc_id,
            TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
        )
        .unwrap();
        let srv_addr = server.local_addr().unwrap();
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .unwrap();

        let (srv_conn_res, cli_conn_res) = tokio::join!(server.accept(), client.connect(srv_addr));
        let srv_conn = srv_conn_res.unwrap().unwrap();
        let cli_conn = cli_conn_res.unwrap();
        let mob_pk = mob_id.public_key_array();
        let mob_fp48 = sha384_bytes(&mob_pk);
        let handler_task = tokio::spawn(async move {
            handle_peer_connection(
                srv_conn,
                mob_fp48,
                CryptoProfileId::Cnsa2Strict,
                SdrWireMode::LegacyCnimeV2,
                PeerPublicKey::MlDsa87(mob_pk),
                None,
            )
            .await;
        });

        let make_rank_frame = |req_id: u64, ctx_id: u64, generation: u64| {
            let payload = RankRequestPayload {
                context_epoch: ctx_id,
                pool_revision: generation,
                deadline_ms: 40,
                syllable_count: 2,
                normalized_pinyin: "ma nong".to_owned(),
                left_context: String::new(),
                candidates: vec![
                    RankCandidatePayload {
                        stable_id: 1,
                        text: "码农".to_owned(),
                        base_score: 10.0,
                        base_rank: 0,
                        consumed_input_bytes: 6,
                    },
                    RankCandidatePayload {
                        stable_id: 2,
                        text: "马农".to_owned(),
                        base_score: 9.0,
                        base_rank: 1,
                        consumed_input_bytes: 6,
                    },
                ],
            }
            .encode()
            .unwrap();
            Frame::new_p2p_v2(
                MessageKind::RankRequest,
                payload,
                1,
                req_id,
                ctx_id,
                generation,
            )
            .unwrap()
        };

        let make_nw_frame = |req_id: u64, ctx_id: u64, generation: u64| {
            let payload = NextWordRequestPayload {
                context_epoch: ctx_id,
                pool_revision: generation,
                deadline_ms: 40,
                max_candidates: 0,
                flags: 0,
                prev2: String::new(),
                prev1: "今天".to_owned(),
                left_context: "今天".to_owned(),
                candidates: vec![
                    NextWordCandidatePayload {
                        stable_id: 1,
                        text: "天气".to_owned(),
                        base_score: 0.0,
                        base_rank: 0,
                    },
                    NextWordCandidatePayload {
                        stable_id: 2,
                        text: "我们".to_owned(),
                        base_score: -1.0,
                        base_rank: 1,
                    },
                ],
            }
            .encode()
            .unwrap();
            Frame::new_p2p_v2(
                MessageKind::NextWordRequest,
                payload,
                1,
                req_id,
                ctx_id,
                generation,
            )
            .unwrap()
        };

        // 1. Send newer Rank (ctx=1, gen=5, req_id=10) then stale Rank (ctx=1, gen=4, req_id=9)
        //    AND concurrent NextWord (ctx=1, gen=1, req_id=11) with lower gen than Rank:
        //    - Stale Rank req_id=9 MUST receive 4B MessageKind::Cancel(RankRequest, Superseded)
        //    - Rank req_id=10 MUST succeed with RankResponse
        //    - NextWord req_id=11 MUST succeed with NextWordResponse (isolated from Rank slot!)
        send_cnip_datagram(&cli_conn, &make_rank_frame(10, 1, 5)).unwrap();
        send_cnip_datagram(&cli_conn, &make_nw_frame(11, 1, 1)).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        send_cnip_datagram(&cli_conn, &make_rank_frame(9, 1, 4)).unwrap();

        let mut got_rank_10 = false;
        let mut got_nw_11 = false;
        let mut got_cancel_9 = false;
        for _ in 0..3 {
            let frame = tokio::time::timeout(Duration::from_secs(3), recv_cnip_datagram(&cli_conn))
                .await
                .unwrap()
                .unwrap();
            match frame.header.kind {
                MessageKind::RankResponse if frame.header.request_id == 10 => got_rank_10 = true,
                MessageKind::NextWordResponse if frame.header.request_id == 11 => got_nw_11 = true,
                MessageKind::Cancel if frame.header.request_id == 9 => {
                    let cp = CancelPayload::decode(&frame.payload).unwrap();
                    assert_eq!(cp.canceled_request_kind, MessageKind::RankRequest as u16);
                    assert_eq!(cp.reason_code, CANCEL_REASON_SUPERSEDED);
                    got_cancel_9 = true;
                }
                other => panic!("unexpected frame: {other:?} req_id={}", frame.header.request_id),
            }
        }
        assert!(got_rank_10 && got_nw_11 && got_cancel_9);

        cli_conn.close(0u32.into(), b"done");
        let _ = tokio::time::timeout(Duration::from_secs(2), handler_task).await;
        client.close();
        server.close();
    }

    #[tokio::test]
    async fn wave3_crdt_v3_stream_sync_persists_before_ack_and_handles_toctou_need_full() {
        use ime_user_data::{TermInput, derive_node_id};

        let pc_ud = Arc::new(Mutex::new(UserData::default()));
        let persisted_calls = Arc::new(AtomicU64::new(0));
        {
            let mut g = pc_ud.lock().unwrap();
            g.set_node_id(derive_node_id(b"pc-v3-stream"));
            g.add_explicit(TermInput::new("桌面新词", "zhuo mian xin ci"))
                .unwrap();
        }
        let force_need_full = Arc::new(AtomicBool::new(false));
        let pc_ud_cb = Arc::clone(&pc_ud);
        let persisted_cb = Arc::clone(&persisted_calls);
        let need_full_cb = Arc::clone(&force_need_full);
        let crdt_sync: CrdtSyncHandler = Arc::new(move |req| {
            let mut g = pc_ud_cb.lock().unwrap();
            if need_full_cb.load(Ordering::Acquire) {
                return Ok(CrdtSyncV3Response::NeedFullSync {
                    digest: g.sync_digest_v2(),
                });
            }
            execute_crdt_sync_v3_on_userdata(
                &mut g,
                |_| {
                    persisted_cb.fetch_add(1, Ordering::AcqRel);
                    Ok(())
                },
                &req,
            )
        });

        let dir = PathBuf::from(format!("mem-crdt-v3-{}", std::process::id()));
        let mut bridge = P2pHostBridge::start_from_dir_with_env(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            Some(crdt_sync),
            None,
            None,
        )
        .unwrap();
        let ctx = bridge.ctx.as_ref().unwrap().clone();
        let srv_addr = bridge.listen_addr();
        let mob_id = MlDsa87Identity::generate().unwrap();
        ctx.unified_trust
            .lock()
            .unwrap()
            .pair_or_repin_peer(mob_id.public_key_array());
        ctx.trust_state
            .lock()
            .unwrap()
            .pinned_pubkeys
            .push(mob_id.public_key_array());
        let srv_seed = ctx
            .env
            .credentials
            .load(&ctx.creds_path)
            .unwrap()
            .unwrap()
            .mldsa87_seed;
        let srv_id = MlDsa87Identity::from_seed(srv_seed).unwrap();

        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![srv_id.public_key_array()]),
        )
        .unwrap();
        let conn = client.connect(srv_addr).await.unwrap();

        // 1. Phone sends 1 CNIMEUDZ chunk via sync.userdata.chunk.v3 + done.v3;
        //    PC must persist BEFORE sending ack_done.v3 and return its persisted term!
        let mut phone_ud = UserData::default();
        phone_ud.set_node_id(derive_node_id(b"phone-v3-stream"));
        phone_ud
            .add_explicit(TermInput::new("手机新词", "shou ji xin ci"))
            .unwrap();
        phone_ud.mark_persisted();
        let out_batch = phone_ud
            .export_sync_chunks_v2(0, None, None, None, 64 * 1024)
            .unwrap();
        assert_eq!(out_batch.chunks.len(), 1);

        let (mut s, mut r) = conn.open_bi().await.unwrap();
        write_envelope_frame(
            &mut s,
            &SyncEnvelope {
                kind: SYNC_USERDATA_CHUNK_V3.to_owned(),
                revision: 3,
                body: serde_json::to_string(&UserDataSyncChunkV3 {
                    chunk_b64: BASE64_STD.encode(&out_batch.chunks[0]),
                })
                .unwrap(),
            },
        )
        .await
        .unwrap();
        write_envelope_frame(
            &mut s,
            &SyncEnvelope {
                kind: SYNC_USERDATA_DONE_V3.to_owned(),
                revision: 3,
                body: serde_json::to_string(&UserDataSyncDoneV3 {
                    chunk_count: 1,
                    since_seq: 0,
                    expected_store_id_hex: None,
                    expected_clear_epoch: None,
                    expected_clear_all_epoch: None,
                })
                .unwrap(),
            },
        )
        .await
        .unwrap();
        s.finish().unwrap();

        let mut received = Vec::new();
        let ack_done: UserDataSyncAckDoneV3 = loop {
            let env = read_envelope_frame(&mut r, MAX_SYNC_ENVELOPE_BYTES)
                .await
                .unwrap();
            match env.kind.as_str() {
                SYNC_USERDATA_ACK_CHUNK_V3 => {
                    let c: UserDataSyncAckChunkV3 = serde_json::from_str(&env.body).unwrap();
                    received.push(BASE64_STD.decode(c.chunk_b64).unwrap());
                }
                SYNC_USERDATA_ACK_DONE_V3 => {
                    break serde_json::from_str(&env.body).unwrap();
                }
                other => panic!("unexpected sync ack envelope: {other}"),
            }
        };
        assert!(ack_done.changed);
        assert_eq!(ack_done.chunk_count as usize, received.len());
        assert!(!ack_done.has_more);
        assert!(ack_done.batch_max_seq > 0);
        assert_eq!(
            persisted_calls.load(Ordering::Acquire),
            1,
            "PC must flush/persist before exporting and before returning ack_done.v3"
        );
        assert!(phone_ud.apply_sync_chunks_v2(&received).unwrap());
        assert_eq!(
            phone_ud.query("zhuo mian xin ci", 4, false).unwrap().len(),
            1
        );
        assert_eq!(
            pc_ud.lock().unwrap().query("shou ji xin ci", 4, false).unwrap().len(),
            1
        );

        // 2. TOCTOU need_full.v3 response works cleanly.
        force_need_full.store(true, Ordering::Release);
        let (mut s2, mut r2) = conn.open_bi().await.unwrap();
        write_envelope_frame(
            &mut s2,
            &SyncEnvelope {
                kind: SYNC_USERDATA_DONE_V3.to_owned(),
                revision: 3,
                body: serde_json::to_string(&UserDataSyncDoneV3 {
                    chunk_count: 0,
                    since_seq: ack_done.batch_max_seq,
                    expected_store_id_hex: Some(ack_done.store_id_hex),
                    expected_clear_epoch: Some(ack_done.clear_epoch),
                    expected_clear_all_epoch: Some(ack_done.clear_all_epoch),
                })
                .unwrap(),
            },
        )
        .await
        .unwrap();
        s2.finish().unwrap();
        let nf = read_envelope_frame(&mut r2, MAX_SYNC_ENVELOPE_BYTES)
            .await
            .unwrap();
        assert_eq!(nf.kind, SYNC_USERDATA_NEED_FULL_V3);

        conn.close(0u32.into(), b"done");
        client.close();
        bridge.stop();
    }

    #[tokio::test]
    async fn wave4_path_promote_v2_protects_promoted_primary_and_handles_restart_nonce() {
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let mob_pk = mob_id.public_key_array();
        let dir = std::env::temp_dir().join(format!(
            "cnime-p2p-promote-test-{}-{}",
            std::process::id(),
            NEXT_ACTIVE_CONN_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let store = Arc::new(InMemoryCredentialsStore::default());
        let mut blob = DeviceCredentialsBlob::new_unlinked([0xD1; 16], &pc_id);
        blob.trusted_peers
            .push(make_hub_trusted_peer([0xD2; 16], "Mob", &mob_id));
        store
            .save(&dir.join(store.credentials_filename()), &blob)
            .unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store,
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_and_diag(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            Arc::new(ClientKeySet::embedded()),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
            None,
        )
        .unwrap();
        let addr = bridge.listen_addr();

        let client = ime_p2p_quic::P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .unwrap();

        // 1. Primary connection connects and promotes with `(nonce_a, gen = 1)`.
        let primary = client.connect(addr).await.unwrap();
        let nonce_a = [0xAA; 16];
        let ack1 = ime_p2p_quic::send_path_promote_v2(
            &primary,
            &PathPromoteV2::from_nonce(&nonce_a, 1),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(ack1.accepted);
        assert_eq!(ack1.promote_generation, 1);

        // Stale generation under same nonce MUST be rejected.
        let stale = ime_p2p_quic::send_path_promote_v2(
            &primary,
            &PathPromoteV2::from_nonce(&nonce_a, 1),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(!stale.accepted);

        // 2. Open 4 more concurrent unpromoted probe connections (exceeding MAX_CONNS_PER_PUBKEY = 4):
        //    older unpromoted probes must be evicted while promoted `primary` stays 100% alive!
        let mut probes = Vec::new();
        for _ in 0..4 {
            let p = client.connect(addr).await.unwrap();
            tokio::time::sleep(Duration::from_millis(25)).await;
            probes.push(p);
        }
        tokio::time::sleep(Duration::from_millis(60)).await;
        assert!(
            primary.close_reason().is_none(),
            "promoted active primary MUST NEVER be evicted when MAX_CONNS_PER_PUBKEY=4 is reached"
        );
        // Verify primary still responds to control frames cleanly.
        let ack2 = ime_p2p_quic::send_path_promote_v2(
            &primary,
            &PathPromoteV2::from_nonce(&nonce_a, 2),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(ack2.accepted);

        // 3. Process restart simulation: fresh `nonce_b` with `gen = 1` on latest probe MUST be accepted!
        let newest = probes.last().unwrap();
        let nonce_b = [0xBB; 16];
        let ack_restart = ime_p2p_quic::send_path_promote_v2(
            newest,
            &PathPromoteV2::from_nonce(&nonce_b, 1),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        assert!(
            ack_restart.accepted,
            "fresh client_instance_nonce after mobile process restart must accept promote_generation=1"
        );

        // 4. Overlay channel classification & public WAN pairing guard verification.
        assert_eq!(
            classify_peer_channel("100.64.10.2:41890".parse().unwrap()),
            "OVERLAY"
        );
        assert_eq!(
            classify_peer_channel("[fd7a:115c:a1e0::1]:41890".parse().unwrap()),
            "OVERLAY"
        );
        assert!(
            !is_allowed_quarantined_pairing_ip("203.0.113.55".parse().unwrap()),
            "public WAN IP must stay forbidden for quarantined pairing even with port_mapping"
        );

        let _ = mob_pk;
        primary.close(0u32.into(), b"done");
        for p in probes {
            p.close(0u32.into(), b"done");
        }
        client.close();
        bridge.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn wave5_apply_relay_invites_handles_udp_cnur_rejects_mismatched_addr_and_bridges_quic() {
        use ime_p2p_quic::{
            CNUR_BIND_ACK_BYTES, CNUR_BIND_CONFIRM_BYTES, CNUR_BIND_FLAG_PEER_BOUND,
            CNUR_DATA_HEADER_BYTES, CNUR_MAGIC, CNUR_MAX_WIRE_BYTES, CNUR_TYPE_BIND_CONFIRM,
            CNUR_TYPE_BIND_REQ, CNUR_TYPE_DATA, CNUR_VERSION, P2pClient, TransportProfile,
            compute_cnur_cookie24, decode_and_verify_bind_confirm, decode_bind_req,
            encode_b64url, encode_bind_ack, encode_bind_challenge,
        };

        // 1. Spawn a strict loopback CNUR v2 relay server.
        let token_pc = [0x41_u8; 16];
        let key_pc = [0x51_u8; 32];
        let token_mob = [0x42_u8; 16];
        let key_mob = [0x52_u8; 32];
        let relay_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay_sock.local_addr().unwrap();
        let (stop_relay_tx, mut stop_relay_rx) = tokio::sync::watch::channel(false);
        let relay_task = tokio::spawn(async move {
            let cookie_key = [0x66_u8; 32];
            let bucket = 1_767_000_000_u64 / 30;
            let mut bound_pc: Option<SocketAddr> = None;
            let mut seq_pc = 0_u64;
            let mut bound_mob: Option<SocketAddr> = None;
            let mut seq_mob = 0_u64;
            let mut buf = [0_u8; 2048];
            loop {
                tokio::select! {
                    biased;
                    _ = stop_relay_rx.changed() => if *stop_relay_rx.borrow() { break; },
                    recv = relay_sock.recv_from(&mut buf) => {
                        let Ok((n, from)) = recv else { continue; };
                        let pkt = &buf[..n];
                        if n < 6 || &pkt[0..4] != CNUR_MAGIC || pkt[4] != CNUR_VERSION {
                            continue;
                        }
                        match pkt[5] {
                            CNUR_TYPE_BIND_REQ => {
                                let Ok(req) = decode_bind_req(pkt) else { continue; };
                                if req.session_token != token_pc && req.session_token != token_mob {
                                    continue;
                                }
                                let cookie = compute_cnur_cookie24(
                                    &cookie_key, from, &req.session_token, &req.client_nonce, req.rebind_seq, bucket,
                                );
                                let ch = encode_bind_challenge(&req.session_token, &req.client_nonce, &cookie);
                                let _ = relay_sock.send_to(&ch, from).await;
                            }
                            CNUR_TYPE_BIND_CONFIRM => {
                                if n != CNUR_BIND_CONFIRM_BYTES { continue; }
                                let tok: [u8; 16] = pkt[6..22].try_into().unwrap();
                                let is_pc = tok == token_pc;
                                let rkey = if is_pc { key_pc } else if tok == token_mob { key_mob } else { continue; };
                                let Ok(conf) = decode_and_verify_bind_confirm(pkt, &rkey) else { continue; };
                                let was_both = bound_pc.is_some() && bound_mob.is_some();
                                if is_pc {
                                    if conf.rebind_seq <= seq_pc { continue; }
                                    seq_pc = conf.rebind_seq;
                                    bound_pc = Some(from);
                                } else {
                                    if conf.rebind_seq <= seq_mob { continue; }
                                    seq_mob = conf.rebind_seq;
                                    bound_mob = Some(from);
                                }
                                let now_both = bound_pc.is_some() && bound_mob.is_some();
                                let flags = if now_both { CNUR_BIND_FLAG_PEER_BOUND } else { 0 };
                                let ack = encode_bind_ack(&tok, &rkey, conf.rebind_seq, flags).unwrap();
                                assert_eq!(ack.len(), CNUR_BIND_ACK_BYTES);
                                let _ = relay_sock.send_to(&ack, from).await;
                                if !was_both && now_both {
                                    if is_pc {
                                        if let Some(m_addr) = bound_mob {
                                            let p_ack = encode_bind_ack(&token_mob, &key_mob, seq_mob, CNUR_BIND_FLAG_PEER_BOUND).unwrap();
                                            let _ = relay_sock.send_to(&p_ack, m_addr).await;
                                        }
                                    } else if let Some(p_addr) = bound_pc {
                                        let p_ack = encode_bind_ack(&token_pc, &key_pc, seq_pc, CNUR_BIND_FLAG_PEER_BOUND).unwrap();
                                        let _ = relay_sock.send_to(&p_ack, p_addr).await;
                                    }
                                }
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
                                    let _ = relay_sock.send_to(&out, dst).await;
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        });

        // 2. Setup HostBridgeContext + P2pServer with pinned mobile peer and RelayMap containing udp_relay_addr.
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let mob_dev_id = [0xD9_u8; 16];
        let mob_pk = mob_id.public_key_array();
        let passport = "v2.testkid.payload.sig";

        let dir = PathBuf::from(format!("mem-wave5-udp-invite-{}", std::process::id()));
        let store = Arc::new(InMemoryCredentialsStore::default());
        let creds_path = dir.join(store.credentials_filename());
        let mut blob = DeviceCredentialsBlob::new_unlinked([0xD8; 16], &pc_id);
        // Isolate this offline loopback test from live Hub passport refresh (`401` on fake
        // `device_token` would otherwise invoke `revoke_hub_token_and_hub_peers -> cancel_all_relays`
        // and tear down the virtual relay slot mid-handshake).
        blob.hub_base_url = "http://127.0.0.1:1".to_owned();
        blob.device_token = Some([0x21; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(passport.to_owned());
        blob.passport_expires_at_unix = now_unix_secs() + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_unix_secs();
        blob.trusted_peers.push(TrustedPeer {
            device_id: mob_dev_id,
            device_name: "Mob-UDP".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            mldsa87_pubkey: mob_pk.to_vec(),
            pubkey_sha384: sha384_bytes(&mob_pk).to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        store.save(&creds_path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store,
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            Arc::new(ClientKeySet::embedded()),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();
        let ctx = bridge.ctx.clone().unwrap();

        let server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &pc_id,
            TrustPolicy::DynamicServer(Arc::clone(&ctx.trust_state)),
        )
        .unwrap();
        let prev_mux = ctx
            .stun_mux_slot
            .lock()
            .unwrap()
            .replace(server.stun_mux().clone());

        let relay_map = VerifiedRelayMap {
            map_seq: 1,
            generated_at: 1_767_000_000,
            nodes: vec![RelayMapNode {
                id: "jp-relay-1".to_owned(),
                region: "jp".to_owned(),
                signal_base_url: "http://127.0.0.1:18443".to_owned(),
                relay_ws_base_url: "ws://127.0.0.1:18443".to_owned(),
                stun_addrs: vec!["127.0.0.1:3478".to_owned()],
                udp_relay_addr: relay_addr.to_string(),
                priority: 10,
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
            }],
            raw_sha384: [0_u8; SHA384_BYTES],
            content_sha384: [0_u8; SHA384_BYTES],
        };
        let mut allowed = HashMap::new();
        allowed.insert(mob_dev_id, sha384_bytes(&mob_pk));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let rt_handle = tokio::runtime::Handle::current();

        // 3. Mismatched udp_addr MUST be rejected without allocating a relay slot!
        let bad_invite = RelayInviteSignal {
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            transport: RelayTransportKind::Udp,
            session_id: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".to_owned(),
            from_device_id: format_uuid(&mob_dev_id),
            relay_id: "jp-relay-1".to_owned(),
            ws_path: String::new(),
            expires_in_s: 30,
            sent_at: String::new(),
            udp_addr: "127.0.0.1:65432".to_owned(),
            udp_session_token_b64: encode_b64url(&token_pc),
            udp_binding_key_b64: encode_b64url(&key_pc),
            udp_max_payload_bytes: 1232,
            udp_idle_timeout_s: 60,
            tier: None,
            server_unix_ms: None,
            hard_expire_unix_ms: None,
            hard_expire_in_ms: None,
            udp_v3_obf_key_b64: String::new(),
            legs: None,
        };
        apply_relay_invites(
            &ctx,
            &[bad_invite],
            &relay_map,
            &allowed,
            passport,
            &rt_handle,
            &stop_flag,
        );
        assert_eq!(server.stun_mux().active_relay_slots(), 0);

        // 4. Valid UDP CNUR invite binds PC callee and completes real CNSA 2.0 QUIC handshake!
        let good_invite = RelayInviteSignal {
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            transport: RelayTransportKind::Udp,
            session_id: "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB".to_owned(),
            from_device_id: format_uuid(&mob_dev_id),
            relay_id: "jp-relay-1".to_owned(),
            ws_path: String::new(),
            expires_in_s: 30,
            sent_at: String::new(),
            udp_addr: relay_addr.to_string(),
            udp_session_token_b64: encode_b64url(&token_pc),
            udp_binding_key_b64: encode_b64url(&key_pc),
            udp_max_payload_bytes: 1232,
            udp_idle_timeout_s: 60,
            tier: None,
            server_unix_ms: None,
            hard_expire_unix_ms: None,
            hard_expire_in_ms: None,
            udp_v3_obf_key_b64: String::new(),
            legs: None,
        };
        apply_relay_invites(
            &ctx,
            &[good_invite],
            &relay_map,
            &allowed,
            passport,
            &rt_handle,
            &stop_flag,
        );

        let mob_client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .unwrap();
        let (_mc_tx, mc_rx) = tokio::sync::watch::channel(false);
        let mob_creds = CnurSessionCredentials::from_b64url(
            relay_addr,
            &encode_b64url(&token_mob),
            &encode_b64url(&key_mob),
            1232,
            60,
        )
        .unwrap();
        let mob_udp = CnurUdpRelayClient::bind_and_wait_peer(
            mob_creds,
            true,
            Duration::from_secs(2),
            mc_rx.clone(),
        )
        .await
        .expect("mobile CNUR caller must pair with PC callee from apply_relay_invites");
        let mob_slot = mob_client.stun_mux().allocate_relay_slot().unwrap();
        let mob_vaddr = mob_slot.virtual_addr();
        let mob_bridge =
            spawn_udp_relay_bridge(mob_client.stun_mux().clone(), mob_slot, mob_udp, mc_rx);

        let pc_fp = pc_id.fingerprint_sha384();
        let (mob_conn_res, srv_accept_res) = tokio::join!(
            mob_client.connect_to_pinned(mob_vaddr, &pc_fp, TransportProfile::UdpRelay),
            server.accept(),
        );
        let mob_conn = mob_conn_res.expect("mobile QUIC handshake via PC CNUR bridge must succeed");
        let srv_conn = srv_accept_res.unwrap().unwrap();
        assert!(is_virtual_relay_ip(srv_conn.remote_address().ip()));

        mob_conn.close(0u32.into(), b"idle");
        srv_conn.close(0u32.into(), b"idle");
        mob_bridge.abort();
        stop_flag.store(true, Ordering::Release);
        let _ = ctx.relay_epoch_tx.send(1);
        let _ = stop_relay_tx.send(true);
        let _ = relay_task.await;
        *ctx.stun_mux_slot.lock().unwrap() = prev_mux;
        mob_client.close();
        server.close();
        bridge.stop();
    }

    #[test]
    fn test_single_port_cnsa2_to_hybrid_balanced_zero_rescan_and_qr_v2_compat() {
        use ime_p2p_quic::{
            AppAlpnNamespace, CAP_MINISDR_IME_V1, CryptoProfileId, ImeSubkeyBindWireV1,
            MAX_PAIRING_ENVELOPE_BYTES, P2pClient, P2pMultiProfileServer, PairedPeerRecord,
            PairAckV3, PairRequestV3, SUBKEY_BIND_ACK_KIND, SUBKEY_BIND_REQ_KIND, SdrWireMode,
            SyncEnvelope, TransportProfile, TrustPolicy, UnifiedTrustState, local_sdr_capabilities,
            read_envelope_frame, write_envelope_frame_with_limit,
        };

        // 1. Verify PairRequestV3 & PairAckV3 strictly reject unknown fields (`deny_unknown_fields`).
        let bad_req = r#"{"mobile_device_id_hex":"0102030405060708090a0b0c0d0e0f10","mobile_device_name":"Phone","nonce_b64":"AAAAAAAAAAAAAAAAAAAAAA","proof_b64":"AAAA","unknown_extra":1}"#;
        assert!(
            serde_json::from_str::<PairRequestV3>(bad_req).is_err(),
            "PairRequestV3 must reject unknown fields"
        );
        let bad_ack = r#"{"accepted":true,"unknown_extra":1}"#;
        assert!(
            serde_json::from_str::<PairAckV3>(bad_ack).is_err(),
            "PairAckV3 must reject unknown fields"
        );

        // 2. Start a REAL single-port `P2pHostBridge` (`P2pMultiProfileServer`) with a pre-paired
        //    legacy v2 mobile peer (ML-DSA-87 only, `ed25519_pubkey == None`).
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_fp = pc_id.fingerprint_sha384();
        let mob_fp = mob_id.fingerprint_sha384();

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!(
            "mem-zero-rescan-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut blob = DeviceCredentialsBlob::new_unlinked([0xA1; 16], &pc_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0xA2; 16],
            device_name: "Legacy-Phone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: mob_fp.to_vec(),
            mldsa87_pubkey: mob_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        let cred_path = dir.join(store.credentials_filename());
        store.save(&cred_path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: Arc::clone(&store) as Arc<dyn CredentialsStore>,
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let sk = ime_p2p_quic::ClientSigningKey::generate("ck-zrescan").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let mut bridge = P2pHostBridge::start_from_dir_with_env_and_diag(
            &dir,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
            None,
        )
        .unwrap();
        let host_addr = bridge.listen_addr();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let mob_client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mob_id,
                TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
            )
            .unwrap();
            let mut pc_rec = PairedPeerRecord {
                canonical_fp_sha384: pc_fp,
                mldsa87_pubkey: pc_id.public_key_array(),
                ed25519_pubkey: None,
            };

            // Connection 1: legacy v2 ALPN `cnime-p2p/2` (`Cnsa2Strict`) -> in-band subkey bind!
            let (conn1, wm1) = mob_client
                .connect_multi_profile(
                    host_addr,
                    &pc_rec,
                    CryptoProfileId::Cnsa2Strict,
                    AppAlpnNamespace::CnimeCompatV2,
                    TransportProfile::Lan,
                )
                .await
                .expect("v2 compat connect must succeed on single port");
            assert_eq!(wm1, SdrWireMode::LegacyCnimeV2);

            let mob_proof = mob_id
                .as_sdr_identity()
                .build_ed25519_binding_proof()
                .unwrap();
            let bind_req = ImeSubkeyBindWireV1::from_proof(&mob_proof, local_sdr_capabilities());
            let (mut send, mut recv) = conn1.open_bi().await.unwrap();
            write_envelope_frame_with_limit(
                &mut send,
                &SyncEnvelope {
                    kind: SUBKEY_BIND_REQ_KIND.to_owned(),
                    revision: 1,
                    body: serde_json::to_string(&bind_req).unwrap(),
                },
                MAX_PAIRING_ENVELOPE_BYTES,
            )
            .await
            .unwrap();
            send.finish().unwrap();
            let ack_env = read_envelope_frame(&mut recv, MAX_PAIRING_ENVELOPE_BYTES)
                .await
                .expect("host must ACK subkey bind on Pinned conn");
            assert_eq!(ack_env.kind, SUBKEY_BIND_ACK_KIND);
            let ack: ImeSubkeyBindWireV1 = serde_json::from_str(&ack_env.body).unwrap();
            let host_proof = ack.to_proof().unwrap();
            assert_eq!(host_proof.canonical_fp_sha384, pc_fp);
            host_proof.verify(&pc_id.public_key_array()).unwrap();
            assert!(ack.supported_caps.iter().any(|c| c == CAP_MINISDR_IME_V1));

            // Persist-before-ACK guarantee: credentials store already contains mobile's Ed25519 subkey!
            let saved = store.load(&cred_path).unwrap().expect("saved blob");
            let saved_mob = saved
                .trusted_peers
                .iter()
                .find(|p| p.pubkey_sha384 == mob_fp.as_slice())
                .expect("mobile peer in store");
            assert_eq!(saved_mob.ed25519_pubkey, Some(mob_proof.ed25519_pubkey));
            conn1.close(0u32.into(), b"idle");

            // Connection 2: ZERO QR RESCAN -> immediate `HybridBalanced` (`minisdr-ime/1-hyb768`) on SAME port!
            pc_rec.ed25519_pubkey = Some(host_proof.ed25519_pubkey);
            let (conn2, wm2) = mob_client
                .connect_multi_profile(
                    host_addr,
                    &pc_rec,
                    CryptoProfileId::HybridBalanced,
                    AppAlpnNamespace::MiniSdrImeSyncV1,
                    TransportProfile::Lan,
                )
                .await
                .expect("HybridBalanced connect on same port with zero QR rescan");
            assert_eq!(wm2, SdrWireMode::SdrNativeV1);
            conn2.close(0u32.into(), b"idle");

            // Connection 3: `force_cnsa2_strict == true` -> `Cnsa2Strict` on `minisdr-ime/1-cnsa2`!
            let (conn3, wm3) = mob_client
                .connect_multi_profile(
                    host_addr,
                    &pc_rec,
                    CryptoProfileId::Cnsa2Strict,
                    AppAlpnNamespace::MiniSdrImeSyncV1,
                    TransportProfile::Lan,
                )
                .await
                .expect("Cnsa2Strict SdrNativeV1 connect on same port");
            assert_eq!(wm3, SdrWireMode::SdrNativeV1);
            conn3.close(0u32.into(), b"idle");
            mob_client.close();
        });

        // 3. Persist-before-ACK failure invariant (`CL-P0-02`): if host `CredentialsStore::save()`
        //    fails, host MUST NOT send `SUBKEY_BIND_ACK_KIND` and MUST NOT leave dirty binding in
        //    `UnifiedTrustState`!
        {
            struct FailSaveStore {
                inner: InMemoryCredentialsStore,
            }
            impl CredentialsStore for FailSaveStore {
                fn credentials_filename(&self) -> &str {
                    self.inner.credentials_filename()
                }
                fn load(&self, path: &Path) -> io::Result<Option<DeviceCredentialsBlob>> {
                    self.inner.load(path)
                }
                fn save(&self, _path: &Path, _blob: &DeviceCredentialsBlob) -> io::Result<()> {
                    Err(io::Error::other("simulated disk full"))
                }
            }
            let pc_id_f = MlDsa87Identity::generate().unwrap();
            let mob_id_f = MlDsa87Identity::generate().unwrap();
            let pc_fp_f = pc_id_f.fingerprint_sha384();
            let mob_fp_f = mob_id_f.fingerprint_sha384();
            let mem = InMemoryCredentialsStore::default();
            let dir_f = PathBuf::from(format!(
                "mem-failsave-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let mut b_f = DeviceCredentialsBlob::new_unlinked([0xAF; 16], &pc_id_f);
            b_f.trusted_peers.push(TrustedPeer {
                device_id: [0xAE; 16],
                device_name: "FailSave-Phone".to_owned(),
                platform: PlatformKind::Android,
                can_serve_compute: false,
                pubkey_sha384: mob_fp_f.to_vec(),
                mldsa87_pubkey: mob_id_f.public_key_bytes().to_vec(),
                mdns_secret: None,
                hub_only: false,
                in_cloud_directory: false,
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
                ed25519_pubkey: None,
                peer_caps: Vec::new(),
                force_cnsa2_strict: false,
            });
            mem.save(&dir_f.join(mem.credentials_filename()), &b_f).unwrap();
            let fail_store: Arc<dyn CredentialsStore> = Arc::new(FailSaveStore { inner: mem });
            let env_f = P2pPlatformEnv {
                probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
                credentials: fail_store,
                clipboard: Arc::new(NoopClipboardAdapter),
            };
            let mut bridge_f = P2pHostBridge::start_from_dir_with_env_inner(
                &dir_f,
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                env_f,
                Arc::new(Mutex::new(())),
                None,
                None,
                None,
                None,
                Arc::new(ClientKeySet::embedded()),
                Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
            )
            .unwrap();
            let addr_f = bridge_f.listen_addr();
            let ctx_f = bridge_f.ctx.clone().unwrap();
            let rt_f = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt_f.block_on(async move {
                let cli_f = P2pClient::new(
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                    &mob_id_f,
                    TrustPolicy::PinnedPubkeys(vec![pc_id_f.public_key_array()]),
                )
                .unwrap();
                let rec_f = PairedPeerRecord {
                    canonical_fp_sha384: pc_fp_f,
                    mldsa87_pubkey: pc_id_f.public_key_array(),
                    ed25519_pubkey: None,
                };
                let (c_f, _) = cli_f
                    .connect_multi_profile(
                        addr_f,
                        &rec_f,
                        CryptoProfileId::Cnsa2Strict,
                        AppAlpnNamespace::CnimeCompatV2,
                        TransportProfile::Lan,
                    )
                    .await
                    .unwrap();
                let proof_f = mob_id_f
                    .as_sdr_identity()
                    .build_ed25519_binding_proof()
                    .unwrap();
                let (mut s, mut r) = c_f.open_bi().await.unwrap();
                write_envelope_frame_with_limit(
                    &mut s,
                    &SyncEnvelope {
                        kind: SUBKEY_BIND_REQ_KIND.to_owned(),
                        revision: 1,
                        body: serde_json::to_string(&ImeSubkeyBindWireV1::from_proof(
                            &proof_f,
                            local_sdr_capabilities(),
                        ))
                        .unwrap(),
                    },
                    MAX_PAIRING_ENVELOPE_BYTES,
                )
                .await
                .unwrap();
                let _ = s.finish();
                let ack = tokio::time::timeout(
                    Duration::from_millis(400),
                    read_envelope_frame(&mut r, MAX_PAIRING_ENVELOPE_BYTES),
                )
                .await;
                assert!(
                    !matches!(ack, Ok(Ok(ref e)) if e.kind == SUBKEY_BIND_ACK_KIND),
                    "host must NEVER send SUBKEY_BIND_ACK_KIND when credentials.save() fails"
                );
                assert!(
                    ctx_f
                        .unified_trust
                        .lock()
                        .unwrap()
                        .find_by_ed25519(&proof_f.ed25519_pubkey)
                        .is_none(),
                    "failed credentials.save() must NOT leave dirty Ed25519 binding in UnifiedTrustState"
                );
                c_f.close(0u32.into(), b"idle");
                cli_f.close();
            });
            bridge_f.stop();
        }

        let _ = (P2pMultiProfileServer::bind, UnifiedTrustState::default);
        bridge.stop();
    }

    #[tokio::test]
    async fn test_ime_burst_0x0a_1056b_fec_and_1057b_0x04_spillover_and_bidirectional_0ms_failover() {
        use ime_p2p_quic::{
            ActiveActiveDedupEngine, ActiveActiveOutcome, AppAlpnNamespace, ChannelKind,
            CryptoProfileId, FecGroupAssembler, FecTier, HostPeerEpochAllocator,
            ImeBurstInnerHeaderV1, MAX_SDR_IME_BURST_CNIP_BYTES, P2pClient, P2pMultiProfileServer,
            PairedPeerRecord, RANK_BISTREAM_ACK_KIND, RANK_BISTREAM_PUSH_KIND,
            RANK_BISTREAM_REQ_KIND, SdrControlBiStreamFrame, SmallBurstFecSender, SyncEnvelope,
            TransportProfile, TrustPolicy, UnifiedTrustState, decode_ime_burst_wire,
            decode_strict_b64url, encode_b64url, encode_ime_burst_message, read_sdr_control_frame,
            read_sdr_stream_preamble, write_sdr_control_envelope, write_sdr_stream_preamble,
        };

        // 1. Exact payload boundary: 1,056 B fits in 0x0A (`0` parity bytes at 0% loss);
        //    1,057 B returns `FrameTooLarge` -> spills over to 0x04 BiStream!
        assert_eq!(MAX_SDR_IME_BURST_CNIP_BYTES, 1056);
        let payload_1056 = vec![0x41_u8; 1056];
        let burst_1056 = encode_ime_burst_message(
            ImeBurstInnerHeaderV1 {
                boot_epoch_id: 1,
                sender_mono_us: 100,
            },
            &payload_1056,
        )
        .expect("1056 B CNIP must fit in 0x0A");
        let mut fec_tx = SmallBurstFecSender::new(0);
        let (pkts_0pct, parity_0pct) = fec_tx
            .encode_burst(
                ChannelKind::ImeBurstDatagram,
                FecTier::Off,
                1120,
                &[burst_1056],
            )
            .unwrap();
        assert_eq!(parity_0pct, 0, "0% loss must produce 0 parity bytes");
        assert_eq!(pkts_0pct.len(), 1);

        let payload_1057 = vec![0x42_u8; 1057];
        assert!(
            matches!(
                encode_ime_burst_message(
                    ImeBurstInnerHeaderV1 {
                        boot_epoch_id: 1,
                        sender_mono_us: 101,
                    },
                    &payload_1057,
                ),
                Err(TransportError::FrameTooLarge { len: 1057, max: 1056 })
            ),
            "1057 B CNIP must trigger spillover to 0x04 BiStream"
        );

        // 2. Shared SmallBurstFecSender + ActiveActiveDedupEngine + dual-leg epoch reuse:
        let mut epoch_alloc = HostPeerEpochAllocator::default();
        let fp48 = [0x77_u8; SHA384_BYTES];
        let ep1 = epoch_alloc.allocate_next_epoch(&fp48);
        assert!(ep1 >= 1);
        let mut dedup = ActiveActiveDedupEngine::new(None);
        let _ = dedup.calibrate_epoch_anchor(ep1, 1_000, 1_005, 1_010);
        let make_aa_pkt = |now_ms: u64, leg: u8| sdr_orchestrator::ActiveActivePacket {
            now_ms,
            sender_ms: Some(1_005),
            leg,
            channel_kind: ChannelKind::ImeBurstDatagram as u8,
            stream_id: 0,
            boot_epoch_id: ep1,
            seq: 42,
            is_heartbeat: false,
            has_explicit_down: false,
            batch_failsafe_gen: None,
            require_explicit_anchor: false,
        };
        let first = dedup.on_packet(make_aa_pkt(1_012, 0));
        let dup_leg2 = dedup.on_packet(make_aa_pkt(1_013, 1));
        assert!(matches!(
            first,
            ActiveActiveOutcome::DeliverUnique
                | ActiveActiveOutcome::DeliverUniqueWhileLatchedNoRepress
                | ActiveActiveOutcome::EpochRotatedAndDeliverUnique
        ));
        assert!(
            !matches!(
                dup_leg2,
                ActiveActiveOutcome::DeliverUnique
                    | ActiveActiveOutcome::DeliverUniqueWhileLatchedNoRepress
                    | ActiveActiveOutcome::EpochRotatedAndDeliverUnique
            ),
            "second leg carrying identical (epoch, seq) must be deduplicated"
        );

        // 3. End-to-end live 0x04 spillover (`> 1056 B` request) + dual-leg `Host -> Mobile`
        //    byte-identical response mirroring with 0ms failover when leg 1 is closed!
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_fp = pc_id.fingerprint_sha384();
        let mob_fp = mob_id.fingerprint_sha384();
        let mob_ed: [u8; 32] = mob_id
            .as_sdr_identity()
            .ed25519_public_key_bytes()
            .try_into()
            .unwrap();
        let pc_ed: [u8; 32] = pc_id
            .as_sdr_identity()
            .ed25519_public_key_bytes()
            .try_into()
            .unwrap();

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!(
            "mem-spill-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x51; 16], &pc_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x52; 16],
            device_name: "Spill-Phone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: mob_fp.to_vec(),
            mldsa87_pubkey: mob_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: Some(mob_ed),
            peer_caps: vec![ime_p2p_quic::CAP_MINISDR_IME_V1.to_owned()],
            force_cnsa2_strict: false,
        });
        store.save(&dir.join(store.credentials_filename()), &blob).unwrap();
        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store,
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            Arc::new(ClientKeySet::embedded()),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();
        let ctx = bridge.ctx.clone().unwrap();
        let srv_addr = bridge.listen_addr();

        let mob_client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .unwrap();
        let pc_rec = PairedPeerRecord {
            canonical_fp_sha384: pc_fp,
            mldsa87_pubkey: pc_id.public_key_array(),
            ed25519_pubkey: Some(pc_ed),
        };

        // Connect 2 concurrent legs from the SAME mobile peer (`ActiveActiveDuplicate`)!
        let (leg1, _) = mob_client
            .connect_multi_profile(
                srv_addr,
                &pc_rec,
                CryptoProfileId::HybridBalanced,
                AppAlpnNamespace::MiniSdrImeSyncV1,
                TransportProfile::Lan,
            )
            .await
            .unwrap();
        let (leg2, _) = mob_client
            .connect_multi_profile(
                srv_addr,
                &pc_rec,
                CryptoProfileId::HybridBalanced,
                AppAlpnNamespace::MiniSdrImeSyncV1,
                TransportProfile::Lan,
            )
            .await
            .unwrap();

        // Wait for both legs to register and share the same `active_session_epoch`.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let legs = ctx
                .per_peer_sdr
                .lock()
                .unwrap()
                .get(&mob_fp)
                .map(|r| r.lock().unwrap().active_sdr_conns)
                .unwrap_or(0);
            if legs >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        {
            let map = ctx.per_peer_sdr.lock().unwrap();
            let rt_arc = map.get(&mob_fp).expect("per_peer_sdr exists");
            let rt = rt_arc.lock().unwrap();
            assert_eq!(rt.active_sdr_conns, 2, "both legs must share one peer runtime");
            assert!(rt.active_session_epoch.is_some());
        }

        // Send > 1,056 B CNIP RankRequest over `0x04` BiStream spillover (`RANK_BISTREAM_REQ_KIND`).
        let big_cands: Vec<ime_ipc_protocol::RankCandidatePayload> = (0..16_u64)
            .map(|i| ime_ipc_protocol::RankCandidatePayload {
                stable_id: i + 1,
                text: format!("测试候选文本示例条目{:02}", i),
                base_score: 10.0 - (i as f32) * 0.1,
                base_rank: i as u8,
                consumed_input_bytes: 20,
            })
            .collect();
        let big_req = RankRequestPayload {
            context_epoch: 1,
            pool_revision: 1,
            deadline_ms: 40,
            syllable_count: 12,
            normalized_pinyin: "ce shi hou xuan wen ben shi li tiao mu yan zheng".to_owned(),
            left_context: "这是一个中性合成的六十字长左上下文示例句子用于验证超过一零五六字节的双向流溢流路径能否在主机与客户端之间稳定传输完整无截断的候选重排".chars().take(64).collect(),
            candidates: big_cands,
        };
        let big_frame = Frame::new_p2p_v2(
            MessageKind::RankRequest,
            big_req.encode().unwrap(),
            1,
            501,
            1,
            1,
        )
        .unwrap();
        let big_raw = big_frame.encode_p2p_v2().unwrap();
        assert!(
            big_raw.len() > MAX_SDR_IME_BURST_CNIP_BYTES,
            "test request must exceed 1056 B, got {}",
            big_raw.len()
        );
        let (mut cs, mut cr) = leg1.open_bi().await.unwrap();
        write_sdr_stream_preamble(&mut cs, ChannelKind::ControlBiStream, 1)
            .await
            .unwrap();
        write_sdr_control_envelope(
            &mut cs,
            &SyncEnvelope {
                kind: RANK_BISTREAM_REQ_KIND.to_owned(),
                revision: 1,
                body: serde_json::to_string(&RankBiStreamPayloadV1 {
                    frame_b64: encode_b64url(&big_raw),
                })
                .unwrap(),
            },
            MAX_SYNC_ENVELOPE_BYTES,
        )
        .await
        .unwrap();
        cs.finish().unwrap();
        let _ = read_sdr_stream_preamble(&mut cr).await.unwrap();
        match read_sdr_control_frame(&mut cr, MAX_SYNC_ENVELOPE_BYTES)
            .await
            .unwrap()
        {
            SdrControlBiStreamFrame::Envelope(ack) => {
                assert_eq!(ack.kind, RANK_BISTREAM_ACK_KIND);
                let p: RankBiStreamPayloadV1 = serde_json::from_str(&ack.body).unwrap();
                let resp_raw = decode_strict_b64url(&p.frame_b64).unwrap();
                let hdr = FrameHeader::decode_p2p_v2(&resp_raw[..ime_ipc_protocol::HEADER_BYTES])
                    .unwrap();
                assert_eq!(hdr.kind, MessageKind::RankResponse);
                assert_eq!(hdr.request_id, 501);
            }
            _ => panic!("expected RANK_BISTREAM_ACK_KIND"),
        }

        // Complete host-initiated `0x04` `SEAC -> SEAR` epoch calibration on leg1 and verify
        // both legs share the exact same `active_session_epoch`!
        let calibrated_epoch = {
            let (mut seac_send, mut seac_recv) =
                tokio::time::timeout(Duration::from_secs(2), leg1.accept_bi())
                    .await
                    .expect("host must initiate SEAC on leg1")
                    .unwrap();
            let _ = read_sdr_stream_preamble(&mut seac_recv).await.unwrap();
            let ch = match read_sdr_control_frame(&mut seac_recv, MAX_PROBE_ENVELOPE_BYTES)
                .await
                .unwrap()
            {
                SdrControlBiStreamFrame::EpochChallenge(ch) => ch,
                _ => panic!("expected SEAC EpochChallenge from host"),
            };
            let resp = ime_p2p_quic::EpochAnchorResponseV1 {
                boot_epoch_id: ch.boot_epoch_id,
                challenge_nonce: ch.challenge_nonce,
                t_ctrl_reply_us: 100_000,
            };
            write_sdr_stream_preamble(&mut seac_send, ChannelKind::ControlBiStream, 1)
                .await
                .unwrap();
            ime_p2p_quic::write_sdr_epoch_response(&mut seac_send, &resp)
                .await
                .unwrap();
            seac_send.finish().unwrap();
            tokio::time::sleep(Duration::from_millis(40)).await;
            ch.boot_epoch_id
        };
        assert!(calibrated_epoch >= 1);

        // Send a <= 1,056 B 0x0A RankRequest over leg2 while ignoring leg1 (simulating leg1 blackhole),
        // verifying Host mirrors the byte-identical 0x0A response to BOTH legs (0ms failover on leg2)!
        let small_req = RankRequestPayload {
            context_epoch: 1,
            pool_revision: 2,
            deadline_ms: 40,
            syllable_count: 2,
            normalized_pinyin: "ni hao".to_owned(),
            left_context: String::new(),
            candidates: vec![
                ime_ipc_protocol::RankCandidatePayload {
                    stable_id: 1,
                    text: "你好".to_owned(),
                    base_score: 10.0,
                    base_rank: 0,
                    consumed_input_bytes: 5,
                },
                ime_ipc_protocol::RankCandidatePayload {
                    stable_id: 2,
                    text: "拟好".to_owned(),
                    base_score: 8.0,
                    base_rank: 1,
                    consumed_input_bytes: 5,
                },
            ],
        };
        let small_frame = Frame::new_p2p_v2(
            MessageKind::RankRequest,
            small_req.encode().unwrap(),
            1,
            502,
            1,
            2,
        )
        .unwrap();
        let small_raw = small_frame.encode_p2p_v2().unwrap();
        assert!(small_raw.len() <= MAX_SDR_IME_BURST_CNIP_BYTES);
        let msg = encode_ime_burst_message(
            ImeBurstInnerHeaderV1 {
                boot_epoch_id: calibrated_epoch,
                sender_mono_us: 100_200,
            },
            &small_raw,
        )
        .unwrap();
        let (burst, _) = fec_tx
            .encode_burst(ChannelKind::ImeBurstDatagram, FecTier::Off, 1120, &[msg])
            .unwrap();
        for p in burst {
            leg2.send_datagram(p).unwrap();
        }
        let (resp_dgram1, resp_dgram2) = tokio::join!(
            tokio::time::timeout(Duration::from_secs(2), leg1.read_datagram()),
            tokio::time::timeout(Duration::from_secs(2), leg2.read_datagram()),
        );
        let resp_dgram1 = resp_dgram1
            .expect("leg1 must receive mirrored response")
            .unwrap();
        let resp_dgram2 = resp_dgram2
            .expect("leg2 must receive mirrored response with 0ms failover")
            .unwrap();
        assert_eq!(
            resp_dgram1, resp_dgram2,
            "Host -> Mobile dual-leg mirroring must send byte-identical 0x0A packets"
        );
        let mut rx_asm = FecGroupAssembler::new(0);
        let _ = rx_asm.on_packet(&resp_dgram2, 250, 0).unwrap();
        let (_, _, resp_frame) = decode_ime_burst_wire(&resp_dgram2).unwrap();
        assert_eq!(resp_frame.header.kind, MessageKind::RankResponse);
        assert_eq!(resp_frame.header.request_id, 502);

        // Also assert constant exists for server-initiated >1056B response spillover push.
        assert_eq!(RANK_BISTREAM_PUSH_KIND, "sdr.ime.rank_bistream_push.v1");

        leg1.close(0u32.into(), b"idle");
        leg2.close(0u32.into(), b"idle");
        mob_client.close();
        let _ = (P2pMultiProfileServer::bind, UnifiedTrustState::default);
        bridge.stop();
    }

    #[tokio::test]
    async fn test_classic_fast_0rtt_quarantined_subkey_bind_and_relay_ssrf_rejected() {
        use ime_p2p_quic::{
            AppAlpnNamespace, ClientKeySet, ClientPublicKey, CryptoProfileId, EnvelopeError,
            ImeSubkeyBindWireV1, MAX_PAIRING_ENVELOPE_BYTES, P2pClient, P2pMultiProfileServer,
            PairedPeerRecord, SUBKEY_BIND_REQ_KIND, SyncEnvelope, TransportProfile, TrustPolicy,
            UnifiedTrustState, VerifiedSdrRelayMapV3, apply_verified_sdr_relay_map_v3,
            encode_b64url, load_cached_sdr_relay_map_v3, local_sdr_capabilities,
            read_envelope_frame, write_envelope_frame_with_limit,
        };
        use sdr_wire::{RedactedSecretB64, SdrRelayMapNodeV3, SdrRelayMapV3};

        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let stranger_id = MlDsa87Identity::generate().unwrap();
        let pc_fp = pc_id.fingerprint_sha384();

        let unified_trust = Arc::new(Mutex::new(UnifiedTrustState::default()));
        {
            let mut ut = unified_trust.lock().unwrap();
            ut.pair_or_repin_peer(mob_id.public_key_array());
            let proof = mob_id
                .as_sdr_identity()
                .build_ed25519_binding_proof()
                .unwrap();
            ut.bind_ed25519_subkey(&proof).unwrap();
            ut.active_pairing = Some(sdr_crypto::PairingWindow {
                nonce: [0x44_u8; PAIRING_NONCE_BYTES],
                expires_at: Instant::now() + Duration::from_secs(60),
                active_quarantined: 0,
            });
        }
        let server = P2pMultiProfileServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &pc_id,
            Arc::clone(&unified_trust),
        )
        .unwrap();
        let srv_addr = server.local_addr().unwrap();

        let mob_client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .unwrap();
        let pc_ed: [u8; 32] = pc_id
            .as_sdr_identity()
            .ed25519_public_key_bytes()
            .try_into()
            .unwrap();
        let pc_rec = PairedPeerRecord {
            canonical_fp_sha384: pc_fp,
            mldsa87_pubkey: pc_id.public_key_array(),
            ed25519_pubkey: Some(pc_ed),
        };

        // 1. `ClassicFast` (`b"minisdr-ime/1-classic"`) MUST be 100% rejected by host!
        let classic_res = mob_client
            .connect_multi_profile(
                srv_addr,
                &pc_rec,
                CryptoProfileId::ClassicFast,
                AppAlpnNamespace::MiniSdrImeSyncV1,
                TransportProfile::Lan,
            )
            .await;
        assert!(
            classic_res.is_err(),
            "ClassicFast MUST be rejected by P2pMultiProfileServer"
        );

        // 2. `0-RTT` (`into_0rtt()`) MUST be disabled / rejected (`enable_early_data == false`).
        let connecting = mob_client
            .start_multi_profile_connecting(
                srv_addr,
                &pc_rec,
                CryptoProfileId::HybridBalanced,
                AppAlpnNamespace::MiniSdrImeSyncV1,
                TransportProfile::Lan,
            )
            .unwrap();
        assert!(
            connecting.into_0rtt().is_err(),
            "0-RTT early data MUST be rejected (into_0rtt().is_err())"
        );

        // 3. `SUBKEY_BIND_REQ_KIND` on a `Quarantined` connection MUST be rejected without binding!
        let mut bridge_q = P2pHostBridge::start_from_dir_with_env_inner(
            &PathBuf::from(format!(
                "mem-quar-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            Arc::new(ClientKeySet::embedded()),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();
        let ctx_q = bridge_q.ctx.clone().unwrap();
        let stranger_client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &stranger_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .unwrap();
        let (q_cli_res, q_srv_res) = tokio::join!(
            stranger_client.connect_to_pinned(srv_addr, &pc_fp, TransportProfile::Lan),
            async {
                loop {
                    match server.accept_multi_profile().await {
                        Ok(Some(peer)) => break Ok::<_, TransportError>(peer),
                        Ok(None) => break Err(TransportError::Io("closed".to_owned())),
                        Err(_) => continue,
                    }
                }
            },
        );
        let q_cli = q_cli_res.expect("stranger connects during pairing window as Quarantined");
        let q_srv = q_srv_res.unwrap();
        assert!(
            matches!(q_srv.auth, sdr_crypto::PeerAuth::Quarantined { .. }),
            "unpaired peer must be classified as Quarantined"
        );
        let q_pk = match q_srv.peer_pubkey {
            ime_p2p_quic::PeerPublicKey::MlDsa87(pk) => pk,
            _ => panic!("expected ML-DSA-87 key on Quarantined conn"),
        };
        let q_handle = tokio::spawn(async move {
            let _ = handle_quarantined_connection(
                q_srv.conn,
                q_pk,
                [0x44_u8; PAIRING_NONCE_BYTES],
                ctx_q,
            )
            .await;
        });
        let stranger_proof = stranger_id
            .as_sdr_identity()
            .build_ed25519_binding_proof()
            .unwrap();
        let (mut qs, mut qr) = q_cli.open_bi().await.unwrap();
        write_envelope_frame_with_limit(
            &mut qs,
            &SyncEnvelope {
                kind: SUBKEY_BIND_REQ_KIND.to_owned(),
                revision: 1,
                body: serde_json::to_string(&ImeSubkeyBindWireV1::from_proof(
                    &stranger_proof,
                    local_sdr_capabilities(),
                ))
                .unwrap(),
            },
            MAX_PAIRING_ENVELOPE_BYTES,
        )
        .await
        .unwrap();
        let _ = qs.finish();
        let q_resp = tokio::time::timeout(
            Duration::from_millis(500),
            read_envelope_frame(&mut qr, MAX_PAIRING_ENVELOPE_BYTES),
        )
        .await;
        assert!(
            !matches!(q_resp, Ok(Ok(ref e)) if e.kind == ime_p2p_quic::SUBKEY_BIND_ACK_KIND),
            "Quarantined connection MUST NEVER receive SUBKEY_BIND_ACK_KIND"
        );
        assert!(
            unified_trust
                .lock()
                .unwrap()
                .find_by_ed25519(&stranger_proof.ed25519_pubkey)
                .is_none(),
            "Quarantined stranger subkey must never enter UnifiedTrustState"
        );
        q_cli.close(0u32.into(), b"idle");
        let _ = tokio::time::timeout(Duration::from_secs(2), q_handle).await;

        // 4. `SdrRelayMapV3` equivocation, expiry, and SSRF / tampered udp_addr / K_obf rejection!
        let ck_seed = [0x91_u8; 32];
        let ck = ime_p2p_quic::ClientSigningKey::from_seed("ck-ssrf", ck_seed).unwrap();
        let ks = ClientKeySet::new(vec![ClientPublicKey {
            kid: ck.public_key().kid,
            pubkey: ck.public_key().pubkey,
        }])
        .unwrap();
        let kp = aws_lc_rs::signature::Ed25519KeyPair::from_seed_unchecked(&ck_seed).unwrap();
        let obf_b64 = encode_b64url(&[0x55_u8; 32]);
        let bad_obf_b64 = encode_b64url(&[0x99_u8; 32]);
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let make_signed_map = |seq: i64, exp: i64, v3_addr: &str| -> SdrRelayMapV3 {
            let mut m = SdrRelayMapV3 {
                version: 3,
                map_seq: seq,
                generated_at: now_unix - 10,
                expires_at: exp,
                nodes: vec![SdrRelayMapNodeV3 {
                    id: "jp-1".to_owned(),
                    region: "jp".to_owned(),
                    signal_base_url: "https://relay-jp1.example.com".to_owned(),
                    relay_ws_base_url: "wss://relay-jp1.example.com".to_owned(),
                    stun_addrs: vec!["203.0.113.10:3478".to_owned()],
                    udp_relay_addr: "203.0.113.10:3478".to_owned(),
                    udp_relay_v3_addr: Some(v3_addr.to_owned()),
                    udp_v3_obf_key_b64: Some(RedactedSecretB64::new(obf_b64.clone())),
                    priority: 10,
                    protocol_version: CNIME_NET_PROTOCOL_VERSION,
                }],
                kid: "ck-ssrf".to_owned(),
                signature_b64: encode_b64url(&[0_u8; 64]),
                extra_sigs: Vec::new(),
            };
            let msg = m.signing_message().unwrap();
            m.signature_b64 = encode_b64url(kp.sign(&msg).as_ref());
            m
        };

        let raw1 = make_signed_map(5, now_unix + 3600, "203.0.113.10:3479");
        let ver1 = VerifiedSdrRelayMapV3::verify_and_check(&raw1, &ks, now_unix, false).unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x62; 16], &pc_id);
        apply_verified_sdr_relay_map_v3(&mut blob, "https://hub.example.com", raw1.clone(), &ver1)
            .unwrap();

        // Equivocation: SAME map_seq == 5 with different route content -> RollbackRejected!
        let raw_eq = make_signed_map(5, now_unix + 3600, "203.0.113.99:3479");
        let ver_eq =
            VerifiedSdrRelayMapV3::verify_and_check(&raw_eq, &ks, now_unix, false).unwrap();
        assert!(
            matches!(
                apply_verified_sdr_relay_map_v3(
                    &mut blob,
                    "https://hub.example.com",
                    raw_eq,
                    &ver_eq
                ),
                Err(EnvelopeError::RollbackRejected)
            ),
            "same map_seq with differing content_sha384 MUST fail with RollbackRejected"
        );

        // Expired cached SdrRelayMapV3 -> rejected by load_cached_sdr_relay_map_v3!
        assert!(
            load_cached_sdr_relay_map_v3(&blob, &ks, now_unix + 7200, false).is_none(),
            "expired cached SdrRelayMapV3 must return None"
        );

        // Tampered udp_addr, tampered K_obf, and private-IP SSRF MUST be rejected!
        assert!(
            ver1.resolve_relay_udp_v3_target_async("jp-1", "203.0.113.99:3479", &obf_b64, false)
                .await
                .is_err(),
            "tampered udp_addr must be rejected"
        );
        assert!(
            ver1.resolve_relay_udp_v3_target_async("jp-1", "203.0.113.10:3479", &bad_obf_b64, false)
                .await
                .is_err(),
            "tampered K_obf must be rejected"
        );
        assert!(
            ver1.resolve_relay_udp_v3_target_async("jp-1", "192.168.1.5:3479", &obf_b64, false)
                .await
                .is_err(),
            "private-IP SSRF target must be rejected"
        );

        mob_client.close();
        stranger_client.close();
        server.close();
        bridge_q.stop();
    }

    #[test]
    fn test_hub_directory_preserves_qr_peers_and_vec_updates_and_revocation_barrier_race() {
        use ime_p2p_quic::{
            AppAlpnNamespace, ClientKeySet, ClientSigningKey, CryptoProfileId, P2pClient,
            P2pMultiProfileServer, PairedPeerRecord, TransportProfile, TrustPolicy,
            UnifiedTrustState, apply_verified_peer_directory, verify_peer_directory,
        };
        use std::sync::Barrier;

        // 1. PeerDirectory omission NEVER revokes `!hub_only` local QR peers & preserves subkey/caps!
        let self_id = MlDsa87Identity::generate().unwrap();
        let qr_id = MlDsa87Identity::generate().unwrap();
        let hub_a = MlDsa87Identity::generate().unwrap();
        let qr_ed: [u8; 32] = qr_id
            .as_sdr_identity()
            .ed25519_public_key_bytes()
            .try_into()
            .unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x71; 16], &self_id);
        blob.user_id = Some([0x70; 16]);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x72; 16],
            device_name: "QR-Local-Phone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: qr_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: qr_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: Some(qr_ed),
            peer_caps: vec!["minisdr_ime_v1".to_owned()],
            force_cnsa2_strict: false,
        });
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x73; 16],
            device_name: "Hub-Phone-A".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: hub_a.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: hub_a.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: true,
            in_cloud_directory: true,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        // Sign a PeerDirectory containing only self (omitting both QR peer and hub_a).
        let ck = ClientSigningKey::generate("ck-dir-race").unwrap();
        let ks = ClientKeySet::new(vec![ck.public_key()]).unwrap();
        let pd_json = serde_json::json!({
            "v": 2,
            "pv": CNIME_NET_PROTOCOL_VERSION,
            "uid": ime_p2p_quic::format_uuid(&[0x70; 16]),
            "user_epoch": 1,
            "dir_seq": 2,
            "lan_discovery_key_b64": encode_b64url(&[0xAA_u8; 32]),
            "issued_at": 1_760_000_000_i64,
            "devices": [{
                "device_id": ime_p2p_quic::format_uuid(&[0x71; 16]),
                "device_name": "Self-PC",
                "platform": "windows",
                "can_serve_compute": true,
                "mldsa87_pubkey_b64": BASE64_STD.encode(self_id.public_key_bytes()),
                "pubkey_sha384_hex": ime_p2p_quic::encode_hex(&self_id.fingerprint_sha384()),
                "passport_gen": 1,
                "protocol_version": CNIME_NET_PROTOCOL_VERSION
            }]
        });
        let env = ime_p2p_quic::sign_envelope(
            ime_p2p_quic::DOMAIN_PEER_DIRECTORY,
            &pd_json,
            &[&ck],
        )
        .unwrap();
        let verified_pd = verify_peer_directory(&env, &ks, Some([0x70; 16])).unwrap();
        let _ = apply_verified_peer_directory(&mut blob, &verified_pd, false).unwrap();
        let qr_kept = blob
            .trusted_peers
            .iter()
            .find(|p| p.device_id == [0x72; 16])
            .expect("!hub_only QR peer MUST survive PeerDirectory omission");
        assert_eq!(qr_kept.ed25519_pubkey, Some(qr_ed));
        assert_eq!(qr_kept.peer_caps, vec!["minisdr_ime_v1".to_owned()]);
        assert!(
            !blob.trusted_peers.iter().any(|p| p.device_id == [0x73; 16]),
            "omitted hub_only peer must be removed"
        );

        // 2. Two-thread `Barrier` mid-handshake revocation race (`CL-P1-08`):
        //    Thread 1 passes mTLS handshake and pauses at `barrier_mid` BEFORE entering the
        //    `unified_trust` + `active_conns` registration critical section; Thread 2 revokes
        //    the peer (bumping `revocation_epoch` and removing from `unified_trust`); Thread 1
        //    resumes -> `handle_peer_connection` MUST close conn with `b"idle"` and leave ZERO
        //    surviving entries in `active_conns` / `conn_tracker`!
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let pc_fp = pc_id.fingerprint_sha384();
        let mob_fp = mob_id.fingerprint_sha384();

        let unified_trust = Arc::new(Mutex::new(UnifiedTrustState::default()));
        {
            let mut ut = unified_trust.lock().unwrap();
            ut.pair_or_repin_peer(mob_id.public_key_array());
        }
        let server = {
            let _g = rt.enter();
            P2pMultiProfileServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                Arc::clone(&unified_trust),
            )
            .unwrap()
        };
        let srv_addr = server.local_addr().unwrap();
        let mob_client = {
            let _g = rt.enter();
            P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mob_id,
                TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
            )
            .unwrap()
        };
        let pc_rec = PairedPeerRecord {
            canonical_fp_sha384: pc_fp,
            mldsa87_pubkey: pc_id.public_key_array(),
            ed25519_pubkey: None,
        };
        let mut bridge_r = P2pHostBridge::start_from_dir_with_env_inner(
            &PathBuf::from(format!(
                "mem-race-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            )),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            P2pPlatformEnv::headless(PlatformKind::Windows),
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            Arc::new(ClientKeySet::embedded()),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();
        let ctx = bridge_r.ctx.clone().unwrap();
        {
            ctx.unified_trust
                .lock()
                .unwrap()
                .pair_or_repin_peer(mob_id.public_key_array());
            ctx.trust_state
                .lock()
                .unwrap()
                .pinned_pubkeys
                .push(mob_id.public_key_array());
        }

        let (mob_conn, acc_peer) = rt.block_on(async {
            let (c_res, s_res) = tokio::join!(
                mob_client.connect_multi_profile(
                    srv_addr,
                    &pc_rec,
                    CryptoProfileId::Cnsa2Strict,
                    AppAlpnNamespace::CnimeCompatV2,
                    TransportProfile::Lan,
                ),
                server.accept_multi_profile(),
            );
            (c_res.unwrap().0, s_res.unwrap().unwrap())
        });

        let barrier_before_reg = Arc::new(Barrier::new(2));
        let barrier_after_revoke = Arc::new(Barrier::new(2));
        let b1 = Arc::clone(&barrier_before_reg);
        let b2 = Arc::clone(&barrier_after_revoke);
        let ctx_t1 = ctx.clone();
        let rt_handle = rt.handle().clone();

        // Thread 1: mTLS already succeeded; pause BEFORE `handle_peer_connection` registers conn!
        let t1 = thread::spawn(move || {
            b1.wait();
            b2.wait();
            rt_handle.block_on(handle_peer_connection(
                acc_peer.conn,
                acc_peer.canonical_fp_sha384,
                acc_peer.negotiated_profile,
                acc_peer.wire_mode,
                acc_peer.peer_pubkey,
                Some(ctx_t1),
            ));
        });

        // Thread 2: inject revocation while Thread 1 is paused between mTLS and registration!
        barrier_before_reg.wait();
        {
            let mut ut = ctx.unified_trust.lock().unwrap();
            let _ = ut.revoke_peer(&mob_fp);
            ctx.revocation_epoch.fetch_add(1, Ordering::AcqRel);
            if let Ok(mut ts) = ctx.trust_state.lock() {
                ts.pinned_pubkeys.retain(|k| sha384_bytes(k) != mob_fp);
            }
        }
        barrier_after_revoke.wait();

        t1.join().unwrap();
        let close_err = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), mob_conn.closed())
                .await
                .expect("revoked mid-handshake peer must be closed immediately")
        });
        assert!(
            close_err.to_string().contains("idle"),
            "revoked peer must be closed with neutral b\"idle\", got {close_err}"
        );
        assert!(
            ctx.active_conns.lock().unwrap().is_empty(),
            "revoked peer must NEVER survive in active_conns"
        );
        assert!(
            ctx.per_peer_sdr.lock().unwrap().is_empty(),
            "revoked peer must NEVER leave residual per_peer_sdr state"
        );

        mob_client.close();
        server.close();
        bridge_r.stop();
    }

    #[tokio::test]
    async fn r1_p0_02_expired_v3_relay_map_evicted_and_rollback_or_equivocation_refetch_rejected() {
        use ime_p2p_quic::{ClientPublicKey, ClientSigningKey};
        use sdr_wire::{RedactedSecretB64, SdrRelayMapNodeV3, SdrRelayMapV3};
        use std::net::TcpListener;

        let ck_seed = [0x92_u8; 32];
        let sk = ClientSigningKey::from_seed("ck-r1-p0-02", ck_seed).unwrap();
        let ks = Arc::new(
            ClientKeySet::new(vec![ClientPublicKey {
                kid: sk.public_key().kid,
                pubkey: sk.public_key().pubkey,
            }])
            .unwrap(),
        );
        let kp = aws_lc_rs::signature::Ed25519KeyPair::from_seed_unchecked(&ck_seed).unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let obf_good = [0xA1_u8; 32];
        let obf_evil = [0xB2_u8; 32];
        let now_i64 = now_unix_secs();

        let sign_v3 = |map_seq: i64, expires_at: i64, obf: [u8; 32], udp_v3: &str| {
            let mut m = SdrRelayMapV3 {
                version: 3,
                map_seq,
                generated_at: now_i64 - 10,
                expires_at,
                nodes: vec![SdrRelayMapNodeV3 {
                    id: "jp-v3-1".to_owned(),
                    region: "jp".to_owned(),
                    signal_base_url: "http://127.0.0.1:18443".to_owned(),
                    relay_ws_base_url: "ws://127.0.0.1:18443".to_owned(),
                    stun_addrs: vec!["127.0.0.1:3478".to_owned()],
                    udp_relay_addr: "127.0.0.1:3478".to_owned(),
                    udp_relay_v3_addr: Some(udp_v3.to_owned()),
                    udp_v3_obf_key_b64: Some(RedactedSecretB64::new(encode_b64url(&obf))),
                    priority: 10,
                    protocol_version: CNIME_NET_PROTOCOL_VERSION,
                }],
                kid: "ck-r1-p0-02".to_owned(),
                signature_b64: encode_b64url(&[0_u8; 64]),
                extra_sigs: Vec::new(),
            };
            let msg = m.signing_message().unwrap();
            m.signature_b64 = encode_b64url(kp.sign(&msg).as_ref());
            let verified = VerifiedSdrRelayMapV3::verify_and_check(&m, &ks, now_i64 - 5, true)
                .unwrap_or_else(|_| VerifiedSdrRelayMapV3 {
                    version: 3,
                    map_seq,
                    generated_at: now_i64 - 10,
                    expires_at,
                    nodes: m.nodes.clone(),
                    content_sha384: [0_u8; SHA384_BYTES],
                },
            );
            (m, verified)
        };

        // Start a mock Hub returning an equivocating `map_seq == 5` map with a different obf_key!
        let (equiv_raw, _) = sign_v3(5, now_i64 + 3600, obf_evil, "127.0.0.1:3479");
        let equiv_body = serde_json::to_string(&equiv_raw).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let hub_addr = listener.local_addr().unwrap();
        let hub_url = format!("http://{hub_addr}");
        let srv_handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = read_mock_http_request(&mut stream);
                write_mock_http_response(&mut stream, "200 OK", &equiv_body);
            }
        });

        // Seed credentials with genuine `map_seq == 5` (`obf_good`), then put an EXPIRED map
        // in `ctx.sdr_relay_map_v3_cache`.
        let (good_raw, good_verified) = sign_v3(5, now_i64 + 3600, obf_good, "127.0.0.1:3479");
        let (_, expired_verified) = sign_v3(
            5,
            now_i64 - CLOCK_SKEW_TOLERANCE_SECS - 60,
            obf_good,
            "127.0.0.1:3479",
        );

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-r1-p0-02-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x71; 16], &pc_id);
        blob.hub_base_url = hub_url.clone();
        blob.device_token = Some([0x72; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(make_test_passport("p-v3", now_unix_secs() + 86_400));
        blob.passport_expires_at_unix = now_unix_secs() + 86_400;
        blob.passport_refreshed_at_unix = now_unix_secs();
        apply_verified_sdr_relay_map_v3(&mut blob, &hub_url, good_raw, &good_verified).unwrap();
        let path = dir.join(store.credentials_filename());
        store.save(&path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            ks,
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();
        let ctx = bridge.ctx.clone().unwrap();
        *ctx.sdr_relay_map_v3_cache.lock().unwrap() = Some((Instant::now(), expired_verified));

        // 1. Expired cache must be evicted (NOT trusted), triggering refetch;
        // 2. Refetched equivocating `map_seq == 5` (`obf_evil`) MUST be rejected (`None`)
        //    and MUST NOT populate `ctx.sdr_relay_map_v3_cache`!
        let res = resolve_callee_v3_target_with_refetch(
            &ctx,
            "jp-v3-1",
            "127.0.0.1:3479",
            &encode_b64url(&obf_evil),
            "v2.k.p.s",
            true,
        )
        .await;
        assert!(
            res.is_none(),
            "expired cache must not be trusted and equivocating refetch must return None"
        );
        assert!(
            ctx.sdr_relay_map_v3_cache.lock().unwrap().is_none(),
            "rejected equivocating map must NEVER be written into sdr_relay_map_v3_cache"
        );

        let _ = srv_handle.join();
        bridge.stop();
    }

    #[tokio::test]
    async fn r1_p1_02_boot_epoch_zero_dedup_dual_leg_anchor_and_latest_wins_survives_leg0_close() {
        // Part A: `boot_epoch_id == 0` on single uncalibrated leg routes through dedup
        // (suppresses duplicate seq, no 250ms hard drop), while dual-leg requires explicit anchor.
        let sdr = Arc::new(Mutex::new(PeerSdrRuntime::new()));
        {
            let mut rt = sdr.lock().unwrap();
            rt.active_sdr_conns = 1;
            rt.active_session_epoch = Some(1);
        }
        let hdr = SdrAppFrameHeaderV1 {
            version: sdr_wire::APP_HEADER_VERSION_V1,
            channel_kind: ChannelKind::ImeBurstDatagram,
            flags: sdr_wire::FLAG_END_OF_FRAME,
            hdr_words: sdr_wire::APP_HEADER_WORDS_V1,
            stream_id: 0,
            frame_id: 1,
            seq: 1,
            fec_group_id: 1,
            fec_k: 1,
            fec_n: 1,
            fec_symbol_idx: 0,
        };
        let inner_ep0 = ImeBurstInnerHeaderV1 {
            boot_epoch_id: 0,
            sender_mono_us: 10_000,
        };
        assert!(
            should_accept_sdr_ime_burst(&sdr, &hdr, &inner_ep0, 0),
            "first single-leg boot_epoch_id==0 burst must be accepted"
        );
        assert!(
            !should_accept_sdr_ime_burst(&sdr, &hdr, &inner_ep0, 0),
            "duplicate single-leg boot_epoch_id==0 burst must be suppressed by dedup"
        );

        // Once 2nd leg joins (`active_sdr_conns == 2`), `require_explicit_anchor` is mandatory:
        // uncalibrated packets & `boot_epoch_id == 0` MUST be rejected until `SEAC`/`SEAR` calibrates.
        {
            let mut rt = sdr.lock().unwrap();
            rt.active_sdr_conns = 2;
        }
        let mut hdr2 = hdr;
        hdr2.seq = 2;
        assert!(
            !should_accept_sdr_ime_burst(&sdr, &hdr2, &inner_ep0, 1),
            "dual-leg mode must reject boot_epoch_id == 0"
        );
        let inner_ep1 = ImeBurstInnerHeaderV1 {
            boot_epoch_id: 1,
            sender_mono_us: 20_000,
        };
        assert!(
            !should_accept_sdr_ime_burst(&sdr, &hdr2, &inner_ep1, 1),
            "dual-leg mode must require explicit SEAC/SEAR anchor before accepting packets"
        );
        {
            let mut rt = sdr.lock().unwrap();
            assert_eq!(
                rt.dedup.calibrate_epoch_anchor(1, 0, 15, 20),
                ActiveActiveOutcome::EpochAnchorCalibrated
            );
            rt.epoch_anchor_calibrated = true;
        }
        assert!(
            should_accept_sdr_ime_burst(&sdr, &hdr2, &inner_ep1, 1),
            "calibrated dual-leg burst with boot_epoch_id >= 1 must be accepted"
        );
        assert!(
            !should_accept_sdr_ime_burst(&sdr, &hdr2, &inner_ep1, 0),
            "duplicate calibrated burst on other leg must be suppressed"
        );

        // Part B: Leg 0 closing while `infer_sem` is busy MUST NOT wipe a `LatestWinsSlot` item
        // queued on Leg 1; the drainer seamlessly switches to surviving Leg 1 and delivers reply!
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mob_id = MlDsa87Identity::generate().unwrap();
        let mob_fp = mob_id.fingerprint_sha384();
        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-r1-p1-02-{}", std::process::id()));
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x81; 16], &pc_id);
        blob.hub_base_url = "http://127.0.0.1:1".to_owned();
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x82; 16],
            device_name: "DualLegMob".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: mob_fp.to_vec(),
            mldsa87_pubkey: mob_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        let path = dir.join(store.credentials_filename());
        store.save(&path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store,
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_inner(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            Arc::new(ClientKeySet::embedded()),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
        )
        .unwrap();
        let ctx = bridge.ctx.clone().unwrap();

        let ut = Arc::new(Mutex::new(UnifiedTrustState::default()));
        ut.lock()
            .unwrap()
            .pair_or_repin_peer(mob_id.public_key_array());
        let srv = P2pMultiProfileServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &pc_id,
            ut,
        )
        .unwrap();
        let srv_addr = srv.local_addr().unwrap();
        let cli = ime_p2p_quic::P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .unwrap();
        let pc_rec = ime_p2p_quic::PairedPeerRecord::from_mldsa87(pc_id.public_key_array());
        let (c0_res, s0) = tokio::join!(
            cli.connect_multi_profile(
                srv_addr,
                &pc_rec,
                CryptoProfileId::Cnsa2Strict,
                ime_p2p_quic::AppAlpnNamespace::MiniSdrImeSyncV1,
                ime_p2p_quic::TransportProfile::Lan,
            ),
            srv.accept_multi_profile(),
        );
        let (c0, _) = c0_res.unwrap();
        let s0 = s0.unwrap().unwrap().conn;
        let (c1_res, s1) = tokio::join!(
            cli.connect_multi_profile(
                srv_addr,
                &pc_rec,
                CryptoProfileId::Cnsa2Strict,
                ime_p2p_quic::AppAlpnNamespace::MiniSdrImeSyncV1,
                ime_p2p_quic::TransportProfile::Lan,
            ),
            srv.accept_multi_profile(),
        );
        let (c1, _) = c1_res.unwrap();
        let s1 = s1.unwrap().unwrap().conn;

        {
            let mut list = ctx.active_conns.lock().unwrap();
            list.push((101, mob_fp, SdrWireMode::SdrNativeV1, s0.clone()));
            list.push((102, mob_fp, SdrWireMode::SdrNativeV1, s1.clone()));
        }

        let sem = Arc::new(tokio::sync::Semaphore::new(1));
        let held = Arc::clone(&sem).acquire_owned().await.unwrap();
        let slot = Arc::new(Mutex::new(LatestWinsSlot::<u32>::default()));
        let peer_sdr = Arc::new(Mutex::new(PeerSdrRuntime::new()));

        let hdr_a = Frame::new_p2p_v2(MessageKind::RankRequest, Vec::new(), 1, 1, 1, 1)
            .unwrap()
            .header;
        let hdr_b = Frame::new_p2p_v2(MessageKind::RankRequest, Vec::new(), 1, 2, 1, 2)
            .unwrap()
            .header;
        // Enqueue request 1 on Leg 0 (spawns drainer bound to s0, waiting on `sem`),
        // then enqueue newer request 2 on Leg 1, then CLOSE Leg 0 before releasing `sem`!
        enqueue_latest_wins(
            &slot,
            hdr_a,
            1_u32,
            MessageKind::RankResponse,
            &sem,
            &s0,
            SdrWireMode::SdrNativeV1,
            &Some(ctx.clone()),
            mob_fp,
            Some(Arc::clone(&peer_sdr)),
            |v| v,
            |v| Ok(v.to_le_bytes().to_vec()),
        );
        enqueue_latest_wins(
            &slot,
            hdr_b,
            42_u32,
            MessageKind::RankResponse,
            &sem,
            &s1,
            SdrWireMode::SdrNativeV1,
            &Some(ctx.clone()),
            mob_fp,
            Some(Arc::clone(&peer_sdr)),
            |v| v,
            |v| Ok(v.to_le_bytes().to_vec()),
        );
        s0.close(0u32.into(), b"leg0-drop");
        c0.close(0u32.into(), b"leg0-drop");
        tokio::time::sleep(Duration::from_millis(30)).await;
        drop(held);

        // Surviving Leg 1 (`c1`) MUST receive the `0x0A` datagram reply for request 2 (payload 42)!
        let mut received_42 = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let Ok(Ok(raw)) =
                tokio::time::timeout(Duration::from_millis(400), c1.read_datagram()).await
            else {
                break;
            };
            if let Ok((_h, _ih, cnip)) = decode_ime_burst_wire(&raw)
                && cnip.header.kind == MessageKind::RankResponse
                && cnip.header.request_id == 2
                && cnip.payload == 42_u32.to_le_bytes()
            {
                received_42 = true;
                break;
            }
        }
        assert!(
            received_42,
            "surviving Leg 1 must receive LatestWinsSlot reply after Leg 0 closed while waiting on infer_sem"
        );

        s1.close(0u32.into(), b"done");
        c1.close(0u32.into(), b"done");
        cli.close();
        srv.close();
        bridge.stop();
    }

    #[test]
    fn untrusted_punch_relay_invite_and_dir_updated_trigger_rate_limited_refresh_and_allow_cnur_v3() {
        use std::io::Write as _;
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;

        let sk = ClientSigningKey::generate("ck-untrusted-wake").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let uid = [0x31; 16];
        let pc_uuid = [0x32; 16];
        let phone_local_uuid = [0x33; 16];
        let phone_cloud_uuid = [0x34; 16];
        let revoked_uuid = [0x35; 16];
        let pc_id = MlDsa87Identity::generate().unwrap();
        let phone_id = MlDsa87Identity::generate().unwrap();
        let revoked_id = MlDsa87Identity::generate().unwrap();
        let obf_key = [0x5A_u8; 32];
        let obf_b64 = encode_b64url(&obf_key);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());

        let now_ts = now_unix_secs();
        let p1 = make_test_passport("p-wake-1", now_ts + 86_400 * 10);
        let p2 = make_test_passport("p-wake-2", now_ts + 86_400 * 11);

        let dir_v1 = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 1,
            lan_discovery_key_b64: encode_b64url(&[0x61; 32]),
            issued_at: now_ts,
            devices: vec![make_dir_device(pc_uuid, "Host-PC", "windows", true, &pc_id)],
        };
        let dir_v1_env = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir_v1, &[&sk]).unwrap();
        let dir_v1_ver = verify_peer_directory(&dir_v1_env, &ks, Some(uid)).unwrap();

        // Upgraded directory dir_seq=2 now includes `phone_cloud_uuid` with the SAME ML-DSA-87 pubkey
        // as the locally QR-paired `phone_local_uuid`!
        let dir_v2 = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 2,
            lan_discovery_key_b64: encode_b64url(&[0x61; 32]),
            issued_at: now_ts + 5,
            devices: vec![
                make_dir_device(pc_uuid, "Host-PC", "windows", true, &pc_id),
                make_dir_device(phone_cloud_uuid, "Cloud-Phone", "android", false, &phone_id),
            ],
        };
        let dir_v2_env = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir_v2, &[&sk]).unwrap();

        let rm_wire = RelayMapWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            map_seq: 1,
            generated_at: now_ts,
            nodes: vec![RelayMapNode {
                id: "jp-test-1".to_owned(),
                region: "jp".to_owned(),
                signal_base_url: base_url.clone(),
                relay_ws_base_url: base_url.replacen("http://", "ws://", 1),
                stun_addrs: Vec::new(),
                udp_relay_addr: "127.0.0.1:3478".to_owned(),
                priority: 100,
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
            }],
        };
        let rm_env = sign_envelope(DOMAIN_RELAY_MAP, &rm_wire, &[&sk]).unwrap();
        let rm_ver = verify_relay_map(&rm_env, &ks, true).unwrap();

        let refresh_hits = Arc::new(AtomicUsize::new(0));
        let refresh_hits_srv = Arc::clone(&refresh_hits);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let p2_srv = p2.clone();
        let dir_v2_env_srv = dir_v2_env.clone();
        let rm_env_srv = rm_env.clone();
        let obf_b64_srv = obf_b64.clone();
        let base_url_srv = base_url.clone();

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut held_signal_streams = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        let (req_line, _) = parse_mock_request_line_and_headers(&raw);
                        if req_line.contains("/api/v1/ime/signal") {
                            // Hold `/signal` handshake open so `run_signal_ws_supervisor` does not
                            // fail with 404 and trigger spurious fallback passport refreshes.
                            held_signal_streams.push(stream);
                            continue;
                        }
                        if req_line.contains("/api/v1/ime/passport/refresh") {
                            refresh_hits_srv.fetch_add(1, Ordering::AcqRel);
                            let body = serde_json::json!({
                                "passport": p2_srv,
                                "passport_expires_at": "2036-01-01T00:00:00Z",
                                "peer_directory": dir_v2_env_srv,
                                "relay_map": rm_env_srv,
                            })
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else if req_line.contains("/api/v1/sdr/relay-map") {
                            let body = serde_json::json!({
                                "version": 3,
                                "map_seq": 1,
                                "generated_at": now_ts,
                                "expires_at": now_ts + 3600,
                                "nodes": [{
                                    "id": "jp-test-1",
                                    "region": "jp",
                                    "signal_base_url": base_url_srv,
                                    "relay_ws_base_url": base_url_srv.replacen("http://", "ws://", 1),
                                    "stun_addrs": [],
                                    "udp_relay_addr": "127.0.0.1:3478",
                                    "udp_relay_v3_addr": "127.0.0.1:3479",
                                    "udp_v3_obf_key_b64": obf_b64_srv,
                                    "priority": 100,
                                    "protocol_version": CNIME_NET_PROTOCOL_VERSION
                                }],
                                "sigs": []
                            })
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else {
                            let _ = stream.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-untrusted-wake-{}", std::process::id()));
        let path = dir.join(store.credentials_filename());
        let mut blob = DeviceCredentialsBlob::new_unlinked(pc_uuid, &pc_id);
        blob.hub_base_url = base_url.clone();
        blob.device_token = Some([0x7E; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(p1.clone());
        blob.passport_expires_at_unix = now_ts + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_ts; // fresh (NOT due for 24h refresh!)
        blob.trusted_peers.push(TrustedPeer {
            device_id: phone_local_uuid,
            device_name: "QR-Phone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: phone_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: phone_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: Some([0x29; 32]),
            peer_caps: vec!["minisdr_ime_v1".to_owned(), "cnur_v3".to_owned()],
            force_cnsa2_strict: false,
        });
        blob.record_revoked_peer(revoked_uuid, &revoked_id.fingerprint_sha384());
        apply_verified_peer_directory(&mut blob, &dir_v1_ver, true).unwrap();
        let _ = apply_verified_relay_map(&mut blob, &rm_ver, rm_env.clone());
        store.save(&path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_and_diag(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            Arc::clone(&ks),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
            None,
        )
        .expect("start bridge");
        let ctx = bridge.ctx.clone().unwrap();

        // 1) Revoked peer ID must NEVER trigger an untrusted refresh.
        assert!(!should_trigger_untrusted_peer_refresh(&ctx, revoked_uuid));
        assert!(should_trigger_untrusted_peer_refresh(&ctx, phone_cloud_uuid));

        // 2) `dir_updated` with stale dir_seq <= local (1) must NOT trigger refresh.
        assert!(!handle_dir_updated_signal(&ctx, 1));
        assert!(!ctx.passport_refresh_requested.load(Ordering::Acquire));

        // 3) Receiving an untrusted CNUR v3 relay_invite from `phone_cloud_uuid` MUST trigger
        //    passport refresh, promote `phone_local_uuid -> phone_cloud_uuid` (preserving `!hub_only`
        //    and `ed25519_pubkey`), and accept the immediate next `:3479 CNUR v3` invite!
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let make_v3_invite = |sid: &str, tok: [u8; 8]| RelayInviteSignal {
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            transport: RelayTransportKind::Udp,
            session_id: sid.to_owned(),
            from_device_id: format_uuid(&phone_cloud_uuid),
            relay_id: "jp-test-1".to_owned(),
            ws_path: String::new(),
            expires_in_s: 15,
            sent_at: "2026-12-31T00:00:00Z".to_owned(),
            udp_addr: "127.0.0.1:3479".to_owned(),
            udp_session_token_b64: encode_b64url(&tok),
            udp_binding_key_b64: encode_b64url(&[0x4B; 32]),
            udp_max_payload_bytes: 1350,
            udp_idle_timeout_s: 60,
            tier: Some("ime_free".to_owned()),
            server_unix_ms: Some(u64::try_from(now_ts.max(1)).unwrap() * 1000),
            hard_expire_unix_ms: Some(u64::try_from(now_ts.max(1) + 1800).unwrap() * 1000),
            hard_expire_in_ms: Some(1_800_000),
            udp_v3_obf_key_b64: obf_b64.clone(),
            legs: Some(vec![sdr_wire::PathLegDescriptor {
                leg_id: 1,
                kind: sdr_wire::PathLegKind::CnurV3,
                relay_id: "jp-test-1".to_owned(),
                udp_addr: Some("127.0.0.1:3479".to_owned()),
                ws_path: None,
                priority: 100,
                max_quic_mtu: 1350,
                directional_rate_bytes_per_sec: Some(1_000_000),
                directional_burst_bytes: Some(1_000_000),
                udp_session_token_b64: None,
                udp_binding_key_b64: None,
                udp_v3_obf_key_b64: Some(sdr_wire::RedactedSecretB64::new(obf_b64.clone())),
                hard_expire_unix_ms: Some(u64::try_from(now_ts.max(1) + 1800).unwrap() * 1000),
                hard_expire_in_ms: Some(1_800_000),
            }]),
        };

        let stop_local = Arc::new(AtomicBool::new(false));
        let empty_allowed = HashMap::new();
        let inv1 = make_v3_invite("AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHHIIIIJJJJKK1", [1; 8]);
        let inv_storm_2 = make_v3_invite("AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHHIIIIJJJJKK2", [2; 8]);
        let inv_storm_3 = make_v3_invite("AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHHIIIIJJJJKK3", [3; 8]);
        apply_relay_invites(
            &ctx,
            &[inv1, inv_storm_2, inv_storm_3],
            &rm_ver,
            &empty_allowed,
            &p1,
            rt.handle(),
            &stop_local,
        );

        // Wait for background passport refresh worker to promote `phone_local_uuid -> phone_cloud_uuid`.
        let wait_deadline = Instant::now() + Duration::from_secs(3);
        let mut promoted_ok = false;
        while Instant::now() < wait_deadline {
            let sync_done = !ctx.dir_sync.lock().unwrap().in_flight;
            if sync_done
                && let Ok(Some(cur)) = store.load(&path)
                && cur.dir_seq == 2
                && cur.trusted_peers.iter().any(|p| {
                    p.device_id == phone_cloud_uuid
                        && !p.hub_only
                        && p.ed25519_pubkey == Some([0x29; 32])
                })
            {
                promoted_ok = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            promoted_ok,
            "untrusted relay_invite must trigger passport refresh and smoothly promote local QR peer to cloud device_id"
        );
        // Refresh storm suppression: 3 rapid untrusted invites must coalesce into 1 HTTP refresh!
        assert_eq!(
            refresh_hits.load(Ordering::Acquire),
            1,
            "rapid untrusted invites must coalesce into a single refresh within cooldown"
        );

        // Verify `hub_account_status` reflects updated `dir_seq=2`, `last_dir_sync_unix > 0`,
        // `trusted_cloud_peers == 1`, and manual refresh immediately hits cooldown!
        let status = bridge.hub_account_status().unwrap();
        assert_eq!(status.dir_seq, 2);
        assert!(status.last_dir_sync_unix > 0);
        assert_eq!(status.trusted_cloud_peers, 1);
        assert_eq!(status.dir_sync_last_ok, Some(true));
        let manual_during_cool = bridge.request_hub_directory_refresh().unwrap();
        assert!(
            matches!(
                manual_during_cool,
                HubDirectoryRefreshResult::Cooldown { retry_after_secs } if retry_after_secs >= 1
            ),
            "manual refresh right after emergency refresh must respect shared cooldown, got {manual_during_cool:?}"
        );

        // After refresh, `allowed_relay_peers` immediately includes `phone_cloud_uuid` and
        // accepts a fresh `:3479 CNUR v3` invite (reserving an active relay session)!
        let cur_blob = store.load(&path).unwrap().unwrap();
        let updated_allowed = allowed_relay_peers(&cur_blob);
        assert!(updated_allowed.contains_key(&phone_cloud_uuid));
        let inv_after = make_v3_invite("AAAABBBBCCCCDDDDEEEEFFFFGGGGHHHHIIIIJJJJKK4", [4; 8]);
        let sid_after = inv_after.session_id.clone();
        apply_relay_invites(
            &ctx,
            std::slice::from_ref(&inv_after),
            &rm_ver,
            &updated_allowed,
            &p2,
            rt.handle(),
            &stop_local,
        );
        let accepted = ctx
            .relay_state
            .lock()
            .unwrap()
            .seen_sessions
            .iter()
            .any(|(s, _)| s == &sid_after);
        assert!(
            accepted,
            "fresh :3479 CNUR v3 invite from promoted cloud_did must be accepted immediately after refresh"
        );

        // Wait past test cooldown (100ms) and verify manual refresh triggers cleanly, while an
        // immediate back-to-back duplicate call coalesces into `InProgress` or `Cooldown` (never double `Triggered`)!
        thread::sleep(PASSPORT_EMERGENCY_MIN_GAP + Duration::from_millis(30));
        let manual_ok = bridge.request_hub_directory_refresh().unwrap();
        assert!(
            matches!(manual_ok, HubDirectoryRefreshResult::Triggered { .. }),
            "manual refresh after cooldown must trigger, got {manual_ok:?}"
        );
        let manual_dup = bridge.request_hub_directory_refresh().unwrap();
        assert!(
            matches!(
                manual_dup,
                HubDirectoryRefreshResult::InProgress { .. }
                    | HubDirectoryRefreshResult::Cooldown { .. }
            ),
            "back-to-back duplicate manual refresh must coalesce, got {manual_dup:?}"
        );
        // Verify promoted peer's display name refreshed in `peer_names`!
        let peer_name_updated = ctx
            .peer_names
            .lock()
            .unwrap()
            .iter()
            .any(|(fp, name)| *fp == phone_id.fingerprint_sha384() && name == "Cloud-Phone");
        assert!(
            peer_name_updated,
            "sync_trust_state_from_creds must refresh peer display name on QR->cloud promotion"
        );
        // Also verify `dir_updated` with higher `dir_seq=3` returns true.
        assert!(handle_dir_updated_signal(&ctx, 3));

        done.store(true, Ordering::Release);
        bridge.stop();
        let _ = srv.join();
    }

    #[test]
    fn signal_ws_untrusted_punch_and_dir_updated_trigger_passport_refresh() {
        use std::io::Write as _;
        use std::net::TcpListener;
        use std::sync::atomic::AtomicUsize;

        let sk = ClientSigningKey::generate("ck-sig-punch-wake").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let uid = [0x41; 16];
        let pc_uuid = [0x42; 16];
        let phone_local_uuid = [0x43; 16];
        let phone_cloud_uuid = [0x44; 16];
        let pc_id = MlDsa87Identity::generate().unwrap();
        let phone_id = MlDsa87Identity::generate().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let now_ts = now_unix_secs();
        let p1 = make_test_passport("p-sigwake-1", now_ts + 86_400 * 10);
        let p2 = make_test_passport("p-sigwake-2", now_ts + 86_400 * 11);

        let dir_v1 = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 1,
            lan_discovery_key_b64: encode_b64url(&[0x71; 32]),
            issued_at: now_ts,
            devices: vec![make_dir_device(pc_uuid, "Host-PC", "windows", true, &pc_id)],
        };
        let dir_v1_env = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir_v1, &[&sk]).unwrap();
        let dir_v1_ver = verify_peer_directory(&dir_v1_env, &ks, Some(uid)).unwrap();

        let dir_v2 = PeerDirectoryWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            uid: format_uuid(&uid),
            user_epoch: 1,
            dir_seq: 2,
            lan_discovery_key_b64: encode_b64url(&[0x71; 32]),
            issued_at: now_ts + 5,
            devices: vec![
                make_dir_device(pc_uuid, "Host-PC", "windows", true, &pc_id),
                make_dir_device(phone_cloud_uuid, "Phone-Cloud", "android", false, &phone_id),
            ],
        };
        let dir_v2_env = sign_envelope(DOMAIN_PEER_DIRECTORY, &dir_v2, &[&sk]).unwrap();

        let rm_wire = RelayMapWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            map_seq: 1,
            generated_at: now_ts,
            nodes: vec![RelayMapNode {
                id: "jp-sig-1".to_owned(),
                region: "jp".to_owned(),
                signal_base_url: base_url.clone(),
                relay_ws_base_url: base_url.replacen("http://", "ws://", 1),
                stun_addrs: Vec::new(),
                udp_relay_addr: String::new(),
                priority: 100,
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
            }],
        };
        let rm_env = sign_envelope(DOMAIN_RELAY_MAP, &rm_wire, &[&sk]).unwrap();
        let rm_ver = verify_relay_map(&rm_env, &ks, true).unwrap();

        let refresh_hits = Arc::new(AtomicUsize::new(0));
        let refresh_hits_srv = Arc::clone(&refresh_hits);
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let p2_srv = p2.clone();
        let dir_v2_env_srv = dir_v2_env.clone();
        let rm_env_srv = rm_env.clone();
        let phone_cloud_str = format_uuid(&phone_cloud_uuid);

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut ws_conns = Vec::new();
            let mut pushed_punch = false;
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        let (req_line, headers) = parse_mock_request_line_and_headers(&raw);
                        if req_line.contains("/api/v1/ime/signal") {
                            let ws_key = headers
                                .iter()
                                .find(|(k, _)| k == "sec-websocket-key")
                                .map(|(_, v)| v.clone())
                                .unwrap_or_default();
                            write_mock_ws_upgrade(&mut stream, &ws_key);
                            write_mock_ws_text(
                                &mut stream,
                                r#"{"type":"welcome","node_id":"jp-sig-1","server_time":"2026-12-31T00:00:00Z","ping_interval_s":25}"#,
                            );
                            let _ = read_mock_ws_client_text(&mut stream);
                            if !pushed_punch {
                                pushed_punch = true;
                                // First push untrusted punch from newly cloud-linked phone!
                                let punch = serde_json::json!({
                                    "type": "punch",
                                    "from_device_id": phone_cloud_str,
                                    "lan_addrs": [],
                                    "ipv6_addrs": [],
                                    "stun_ipv4": "203.0.113.55:41890",
                                    "nat_type": "cone",
                                    "sent_at": "2026-12-31T00:00:01Z"
                                })
                                .to_string();
                                write_mock_ws_text(&mut stream, &punch);
                            }
                            ws_conns.push(stream);
                        } else if req_line.contains("/api/v1/ime/passport/refresh") {
                            refresh_hits_srv.fetch_add(1, Ordering::AcqRel);
                            let body = serde_json::json!({
                                "passport": p2_srv,
                                "passport_expires_at": "2036-01-01T00:00:00Z",
                                "peer_directory": dir_v2_env_srv,
                                "relay_map": rm_env_srv,
                            })
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        } else {
                            let _ = stream.write_all(
                                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            );
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            drop(ws_conns);
        });

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-sig-punch-wake-{}", std::process::id()));
        let path = dir.join(store.credentials_filename());
        let mut blob = DeviceCredentialsBlob::new_unlinked(pc_uuid, &pc_id);
        blob.hub_base_url = base_url;
        blob.device_token = Some([0x7D; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(p1);
        blob.passport_expires_at_unix = now_ts + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_ts;
        blob.trusted_peers.push(TrustedPeer {
            device_id: phone_local_uuid,
            device_name: "QR-Phone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: phone_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: phone_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: Some([0x39; 32]),
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        apply_verified_peer_directory(&mut blob, &dir_v1_ver, true).unwrap();
        let _ = apply_verified_relay_map(&mut blob, &rm_ver, rm_env);
        store.save(&path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_and_diag(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            Arc::clone(&ks),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
            None,
        )
        .expect("start bridge");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut upgraded = false;
        while Instant::now() < deadline {
            if let Ok(Some(cur)) = store.load(&path)
                && cur.dir_seq == 2
                && cur
                    .trusted_peers
                    .iter()
                    .any(|p| p.device_id == phone_cloud_uuid && !p.hub_only)
            {
                upgraded = true;
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(
            upgraded,
            "signal WS punch_received(trusted=false) must wake passport refresh and promote peer"
        );
        assert!(refresh_hits.load(Ordering::Acquire) >= 1);

        done.store(true, Ordering::Release);
        bridge.stop();
        let _ = srv.join();
    }

    #[test]
    fn trusted_cloud_peers_exact_across_off_on_unpair_hyphenated_uuid_unlink_and_trigger_pending_safety() {
        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-exact-cloud-peers-{}", std::process::id()));
        let path = dir.join(store.credentials_filename());

        let pc_id = MlDsa87Identity::generate().unwrap();
        let local_qr_id = MlDsa87Identity::generate().unwrap();
        let promoted_qr_id = MlDsa87Identity::generate().unwrap();
        let hub_only_id = MlDsa87Identity::generate().unwrap();

        let pc_uuid = [0x61; 16];
        let local_qr_uuid = [0x62; 16];
        let promoted_qr_uuid = [0x63; 16];
        let hub_only_uuid = [0x64; 16];
        let now_ts = now_unix_secs();

        let mut blob = DeviceCredentialsBlob::new_unlinked(pc_uuid, &pc_id);
        blob.device_token = Some([0x7E; DEVICE_TOKEN_BYTES]);
        blob.user_id = Some([0x60; 16]);
        blob.dir_seq = 5;
        blob.passport = Some(make_test_passport("p-exact-1", now_ts + 86_400 * 10));
        blob.passport_expires_at_unix = now_ts + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_ts;
        // 1) Pure local-only QR peer (`hub_only=false, in_cloud_directory=false`) -> MUST NOT count!
        blob.trusted_peers.push(TrustedPeer {
            device_id: local_qr_uuid,
            device_name: "Pure-Local-Phone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: local_qr_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: local_qr_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: false,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        // 2) Promoted QR peer (`hub_only=false, in_cloud_directory=true`) -> MUST count!
        blob.trusted_peers.push(TrustedPeer {
            device_id: promoted_qr_uuid,
            device_name: "Promoted-Phone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: promoted_qr_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: promoted_qr_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
            in_cloud_directory: true,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        // 3) Cloud-only sibling (`hub_only=true, in_cloud_directory=true`) -> MUST count!
        blob.trusted_peers.push(TrustedPeer {
            device_id: hub_only_uuid,
            device_name: "Cloud-Laptop".to_owned(),
            platform: PlatformKind::MacOS,
            can_serve_compute: true,
            pubkey_sha384: hub_only_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: hub_only_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: true,
            in_cloud_directory: true,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            ed25519_pubkey: None,
            peer_caps: Vec::new(),
            force_cnsa2_strict: false,
        });
        store.save(&path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let sw = P2pSwitch::new(dir.clone(), "127.0.0.1:0".parse().unwrap(), env);

        // (a) SwitchState::Off must compute exact `trusted_cloud_peers == 2` (NOT `peers.len() == 3`)!
        let st_off = sw.hub_account_status().unwrap();
        assert_eq!(st_off.peers.len(), 3);
        assert_eq!(
            st_off.trusted_cloud_peers, 2,
            "SwitchState::Off must exclude pure local-only QR peers from trusted_cloud_peers"
        );

        // (b) SwitchState::On immediately after startup (before any refresh) must ALSO report 2!
        sw.apply(true);
        let st_on = sw.hub_account_status().unwrap();
        assert_eq!(st_on.peers.len(), 3);
        assert_eq!(
            st_on.trusted_cloud_peers, 2,
            "SwitchState::On at startup must exclude pure local-only QR peers from trusted_cloud_peers"
        );

        // (c) `unpair_phone` with hyphenated UUID normalizes cleanly, updates `hub_runtime.peers`,
        //     and immediately decrements `trusted_cloud_peers` from 2 -> 1!
        let hyphenated_promoted = format_uuid(&promoted_qr_uuid);
        assert!(
            sw.unpair_phone(&hyphenated_promoted).unwrap(),
            "unpair_phone must accept canonical hyphenated UUID"
        );
        let st_after_unpair = sw.hub_account_status().unwrap();
        assert_eq!(st_after_unpair.peers.len(), 2);
        assert!(
            !st_after_unpair
                .peers
                .iter()
                .any(|p| p.device_id_hex == hyphenated_promoted),
            "unpaired peer must disappear from hub_account_status().peers immediately"
        );
        assert_eq!(
            st_after_unpair.trusted_cloud_peers, 1,
            "unpairing a cloud peer must decrement trusted_cloud_peers immediately"
        );
        {
            let guard = sw.state.lock().unwrap();
            if let SwitchState::On(ref bridge) = *guard {
                let ctx = bridge.ctx.as_ref().unwrap();
                let rt_peers = ctx.hub_runtime.lock().unwrap().peers.clone();
                assert!(
                    !rt_peers
                        .iter()
                        .any(|p| p.device_id_hex == hyphenated_promoted),
                    "unpair_phone must refresh ctx.hub_runtime.peers immediately"
                );

                // (d) Verify `run_passport_refresh_worker` clears a stranded `trigger_pending`
                //     when `!due` and `passport_refresh_requested == false` so manual refresh
                //     never gets stuck returning `InProgress`!
                ctx.passport_refresh_requested
                    .store(false, Ordering::Release);
                {
                    let mut ds = ctx.dir_sync.lock().unwrap();
                    ds.trigger_pending = true;
                    ds.in_flight = false;
                }
                {
                    let (lock, cvar) = &*ctx.wake_hub;
                    let mut w = lock.lock().unwrap();
                    *w = true;
                    cvar.notify_all();
                }
                let wait_until = Instant::now() + Duration::from_secs(2);
                let mut cleared = false;
                while Instant::now() < wait_until {
                    if !ctx.dir_sync.lock().unwrap().trigger_pending {
                        cleared = true;
                        break;
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                assert!(
                    cleared,
                    "run_passport_refresh_worker must clear stranded trigger_pending when !due"
                );
            } else {
                panic!("expected SwitchState::On");
            }
        }

        // (e) `unlink_hub_account` drops `hub_only` peers, resets `trusted_cloud_peers == 0`,
        //     and preserves pure local-only QR peer with `in_cloud_directory == false`.
        assert!(sw.unlink_hub_account().unwrap());
        let st_unlinked = sw.hub_account_status().unwrap();
        assert!(!st_unlinked.linked);
        assert_eq!(st_unlinked.trusted_cloud_peers, 0);
        assert_eq!(st_unlinked.peers.len(), 1);
        assert_eq!(
            st_unlinked.peers[0].device_id_hex,
            format_uuid(&local_qr_uuid)
        );

        sw.apply(false);
    }

    #[test]
    fn empty_allowed_peers_untrusted_relay_invite_triggers_refresh_and_v3_dedup_ignores_untrusted() {
        let sk = ClientSigningKey::generate("ck-empty-allowed-wake").unwrap();
        let ks = Arc::new(ClientKeySet::new(vec![sk.public_key()]).unwrap());
        let uid = [0x91; 16];
        let pc_uuid = [0x92; 16];
        let phone_cloud_uuid = [0x93; 16];
        let other_peer_uuid = [0x94; 16];
        let revoked_uuid = [0x95; 16];
        let pc_id = MlDsa87Identity::generate().unwrap();
        let other_id = MlDsa87Identity::generate().unwrap();
        let revoked_id = MlDsa87Identity::generate().unwrap();
        let obf_b64 = encode_b64url(&[0x6C_u8; 32]);
        let now_ts = now_unix_secs();
        let p1 = make_test_passport("p-empty-allowed-1", now_ts + 86_400 * 10);
        let wrong_p = make_test_passport("p-wrong-passport", now_ts + 86_400 * 10);

        let rm_wire = RelayMapWire {
            v: 2,
            pv: CNIME_NET_PROTOCOL_VERSION,
            map_seq: 1,
            generated_at: now_ts,
            nodes: vec![RelayMapNode {
                id: "jp-test-empty".to_owned(),
                region: "jp".to_owned(),
                signal_base_url: "http://127.0.0.1:1".to_owned(),
                relay_ws_base_url: "ws://127.0.0.1:1".to_owned(),
                stun_addrs: Vec::new(),
                udp_relay_addr: "127.0.0.1:3478".to_owned(),
                priority: 100,
                protocol_version: CNIME_NET_PROTOCOL_VERSION,
            }],
        };
        let rm_env = sign_envelope(DOMAIN_RELAY_MAP, &rm_wire, &[&sk]).unwrap();
        let rm_ver = verify_relay_map(&rm_env, &ks, true).unwrap();

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from(format!("mem-empty-allowed-{}", std::process::id()));
        let path = dir.join(store.credentials_filename());
        let mut blob = DeviceCredentialsBlob::new_unlinked(pc_uuid, &pc_id);
        blob.hub_base_url = "http://127.0.0.1:1".to_owned();
        blob.user_id = Some(uid);
        blob.user_epoch = 1;
        blob.dir_seq = 1;
        blob.device_token = Some([0x77; DEVICE_TOKEN_BYTES]);
        blob.passport = Some(p1.clone());
        blob.passport_expires_at_unix = now_ts + 86_400 * 10;
        blob.passport_refreshed_at_unix = now_ts;
        blob.record_revoked_peer(revoked_uuid, &revoked_id.fingerprint_sha384());
        let _ = apply_verified_relay_map(&mut blob, &rm_ver, rm_env.clone());
        store.save(&path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store.clone(),
            clipboard: Arc::new(NoopClipboardAdapter),
        };
        let mut bridge = P2pHostBridge::start_from_dir_with_env_and_diag(
            &dir,
            "127.0.0.1:0".parse().unwrap(),
            env,
            Arc::new(Mutex::new(())),
            None,
            None,
            None,
            None,
            Arc::clone(&ks),
            Arc::new(DEFAULT_FALLBACK_RELAY_MAP_URL.to_owned()),
            None,
        )
        .expect("start bridge");
        let ctx = bridge.ctx.clone().unwrap();

        // Pause background signal/passport churn by draining initial state and setting recent attempt.
        {
            let mut ds = ctx.dir_sync.lock().unwrap();
            ds.last_attempt_at = Some(Instant::now());
            ds.trigger_pending = false;
            ds.in_flight = false;
        }
        ctx.passport_refresh_requested
            .store(false, Ordering::Release);

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let make_v3_inv = |from: [u8; 16], sid: &str, tok: [u8; 8]| RelayInviteSignal {
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
            transport: RelayTransportKind::Udp,
            session_id: sid.to_owned(),
            from_device_id: format_uuid(&from),
            relay_id: "jp-test-empty".to_owned(),
            ws_path: String::new(),
            expires_in_s: 15,
            sent_at: "2026-12-31T00:00:00Z".to_owned(),
            udp_addr: "127.0.0.1:3479".to_owned(),
            udp_session_token_b64: encode_b64url(&tok),
            udp_binding_key_b64: encode_b64url(&[0x4D; 32]),
            udp_max_payload_bytes: 1350,
            udp_idle_timeout_s: 60,
            tier: Some("ime_free".to_owned()),
            server_unix_ms: Some(u64::try_from(now_ts.max(1)).unwrap() * 1000),
            hard_expire_unix_ms: Some(u64::try_from(now_ts.max(1) + 1800).unwrap() * 1000),
            hard_expire_in_ms: Some(1_800_000),
            udp_v3_obf_key_b64: obf_b64.clone(),
            legs: Some(vec![sdr_wire::PathLegDescriptor {
                leg_id: 1,
                kind: sdr_wire::PathLegKind::CnurV3,
                relay_id: "jp-test-empty".to_owned(),
                udp_addr: Some("127.0.0.1:3479".to_owned()),
                ws_path: None,
                priority: 100,
                max_quic_mtu: 1350,
                directional_rate_bytes_per_sec: Some(1_000_000),
                directional_burst_bytes: Some(1_000_000),
                udp_session_token_b64: None,
                udp_binding_key_b64: None,
                udp_v3_obf_key_b64: Some(sdr_wire::RedactedSecretB64::new(obf_b64.clone())),
                hard_expire_unix_ms: Some(u64::try_from(now_ts.max(1) + 1800).unwrap() * 1000),
                hard_expire_in_ms: Some(1_800_000),
            }]),
        };

        let stop_local = Arc::new(AtomicBool::new(false));
        let empty_allowed: HashMap<[u8; 16], [u8; SHA384_BYTES]> = HashMap::new();

        // 1. With empty allowed_peers, revoked sender or mismatched passport MUST NOT trigger refresh.
        apply_relay_invites(
            &ctx,
            &[make_v3_inv(
                revoked_uuid,
                "EEEE111122223333444455556666777788889999001",
                [0xA1; 8],
            )],
            &rm_ver,
            &empty_allowed,
            &p1,
            rt.handle(),
            &stop_local,
        );
        assert!(
            !ctx.passport_refresh_requested.load(Ordering::Acquire),
            "revoked sender must NOT trigger refresh when allowed_peers is empty"
        );
        apply_relay_invites(
            &ctx,
            &[make_v3_inv(
                phone_cloud_uuid,
                "EEEE111122223333444455556666777788889999002",
                [0xA2; 8],
            )],
            &rm_ver,
            &empty_allowed,
            &wrong_p,
            rt.handle(),
            &stop_local,
        );
        assert!(
            !ctx.passport_refresh_requested.load(Ordering::Acquire),
            "mismatched passport must NOT trigger refresh when allowed_peers is empty"
        );

        // 2. With empty allowed_peers, unrevoked sibling with matching passport MUST trigger refresh!
        let sid_shared = "EEEE111122223333444455556666777788889999003";
        let tok_shared = [0xA3; 8];
        apply_relay_invites(
            &ctx,
            &[make_v3_inv(phone_cloud_uuid, sid_shared, tok_shared)],
            &rm_ver,
            &empty_allowed,
            &p1,
            rt.handle(),
            &stop_local,
        );
        assert!(
            ctx.passport_refresh_requested.load(Ordering::Acquire),
            "untrusted relay_invite with empty allowed_peers MUST trigger passport refresh"
        );

        // 3. With non-empty allowed_peers (containing only `other_peer_uuid`), an untrusted CNUR v3
        //    invite from `phone_cloud_uuid` MUST trigger refresh AND MUST NOT pollute `callee_v3_dedup`.
        ctx.passport_refresh_requested
            .store(false, Ordering::Release);
        let mut non_empty_allowed = HashMap::new();
        non_empty_allowed.insert(other_peer_uuid, other_id.fingerprint_sha384());
        apply_relay_invites(
            &ctx,
            &[make_v3_inv(phone_cloud_uuid, sid_shared, tok_shared)],
            &rm_ver,
            &non_empty_allowed,
            &p1,
            rt.handle(),
            &stop_local,
        );
        assert!(
            ctx.passport_refresh_requested.load(Ordering::Acquire),
            "untrusted relay_invite with non-empty allowed_peers must trigger passport refresh"
        );
        assert!(
            ctx.callee_v3_dedup
                .lock()
                .unwrap()
                .check_and_insert(sid_shared, tok_shared, Instant::now()),
            "untrusted CNUR v3 invite must NOT pollute callee_v3_dedup before trust verification"
        );

        // 4. Verify `hub_account_status().dir_sync_in_flight` reflects `trigger_pending == true`
        //    immediately so UI buttons disable without waiting for worker wake-up.
        {
            let mut ds = ctx.dir_sync.lock().unwrap();
            ds.trigger_pending = true;
            ds.in_flight = false;
        }
        let st_pending = bridge.hub_account_status().unwrap();
        assert!(
            st_pending.dir_sync_in_flight,
            "hub_account_status must report dir_sync_in_flight=true while trigger_pending is set"
        );

        bridge.stop();
    }
}

