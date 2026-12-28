use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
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
    Frame, MessageKind, NextWordRequestPayload, RankRequestPayload, RankResponsePayload,
    RankScorePayload,
};
use ime_lua::{set_local_utc_offset_minutes, validate_proposal_script as validate_lua_proposal};
use ime_p2p_quic::{
    AcceptedPeer, CLIPBOARD_ACK_KIND, CLIPBOARD_DISABLED_KIND, CLIPBOARD_EMPTY_KIND,
    CLIPBOARD_LATEST_KIND, CLIPBOARD_SYNC_KIND, ClipboardSyncAckV1, ClipboardSyncItemV1,
    ClipboardSyncLatestReqV1, DEFAULT_HUB_BASE_URL, DEFAULT_STUN_PROBE_HOST, DEVICE_TOKEN_BYTES,
    DeviceCredentialsBlob, HubClient, HubLinkPollResult, HubLinkSession, HubPeerEntry,
    MAX_CLIPBOARD_ENVELOPE_BYTES, MAX_PAIRING_ENVELOPE_BYTES, MAX_PROBE_ENVELOPE_BYTES,
    MDNS_ROTATION_SECS, MDNS_SECRET_BYTES, MDNS_SERVICE_TYPE, MLDSA87_PUBKEY_BYTES,
    MlDsa87Identity, PAIRING_NONCE_BYTES, PROBE_PING_KIND, PROBE_PONG_KIND,
    P2pConnection, P2pServer, P2pStunMuxHandle, PairAckV2, PairRequestV2, PairingWindow, PeerAuth,
    PlatformKind, ProbePingV1, ProbePongV1, PunchSignal, QrPairingTicket, RELAY_WS_PATH_PREFIX,
    RelayError, RelayWsConn, SHA384_BYTES, ServerTrustState, SyncEnvelope, TrustPolicy,
    TrustedPeer, compute_mdns_tag16_from_secret, compute_pair_ack_proof, decode_proof_b64,
    derive_sas_code, encode_mdns_secret_b64, encode_proof_b64, export_pairing_ekm,
    format_sas_grouped, format_uuid, generate_mdns_secret, is_valid_relay_session_id,
    is_virtual_relay_ip, parse_uuid_bytes, read_envelope_frame, recv_cnip_datagram,
    sanitize_device_name, send_cnip_datagram, sha384_bytes, spawn_relay_bridge,
    verify_pair_request_proof, write_envelope_frame, write_envelope_frame_with_limit,
};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

use crate::clipboard::{ClipboardPlatformAdapter, ClipboardSyncState, NoopClipboardAdapter};
use crate::credentials::{CredentialsStore, InMemoryCredentialsStore, fill_random};
use crate::probe::{DefaultSystemProbe, HostSystemProbe};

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
const MAX_SYNC_CHUNKS_RECV: usize = 2_048;
const MAX_LUA_PROPOSAL_BYTES: usize = 64 * 1024;
const BI_STREAM_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONNS_PER_PUBKEY: usize = 4;
const MAX_GLOBAL_INFER_CONCURRENCY: usize = 4;
const MAX_GLOBAL_CRDT_CONCURRENCY: usize = 2;
const MAX_GLOBAL_CLIPBOARD_CONCURRENCY: usize = 8;
const MAX_GLOBAL_BIDI_CONCURRENCY: usize = 16;
const MAX_GLOBAL_LUA_VALIDATE_CONCURRENCY: usize = 2;
const PUNCH_WAIT_COOLDOWN: Duration = Duration::from_millis(500);
const PUNCH_RATE_WINDOW: Duration = Duration::from_secs(10);
const MAX_PUNCH_BURSTS_PER_WINDOW: usize = 10;
const STUN_PROBE_TIMEOUT_MS: u64 = 1_000;
const MAX_HOST_RELAY_SESSIONS: usize = 4;
const RELAY_JOIN_RATE_WINDOW: Duration = Duration::from_secs(10);
const MAX_RELAY_JOINS_PER_WINDOW: usize = 6;
const RELAY_SEEN_DEDUP_CAP: usize = 64;
const RELAY_SEEN_DEDUP_TTL: Duration = Duration::from_secs(30);
const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
const RELAY_FORBIDDEN_CLOSE_GRACE: Duration = Duration::from_millis(20);
static NEXT_PAIRING_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_ACTIVE_RELAY_ID: AtomicU64 = AtomicU64::new(1);
static LUA_TMP_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_HUB_POLL_ID: AtomicU64 = AtomicU64::new(1);

pub type CrdtSyncHandler =
    Arc<dyn Fn(&[Vec<u8>], u32) -> io::Result<(bool, Vec<Vec<u8>>)> + Send + Sync>;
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
    pub online_peers: usize,
    pub peers: Vec<HubPeerSummaryView>,
    pub pending_lua: Option<PendingLuaView>,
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

#[derive(Clone, Debug)]
struct HubRuntimeSnapshot {
    stun_ipv4: Option<String>,
    online_peers: usize,
    peers: Vec<HubPeerSummaryView>,
}

impl Default for HubRuntimeSnapshot {
    fn default() -> Self {
        Self {
            stun_ipv4: None,
            online_peers: 0,
            peers: Vec::new(),
        }
    }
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
    peer_pubkey: [u8; MLDSA87_PUBKEY_BYTES],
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

#[derive(Clone)]
struct HostBridgeContext {
    env: P2pPlatformEnv,
    dir: PathBuf,
    creds_path: PathBuf,
    creds_lock: Arc<Mutex<()>>,
    pc_device_id: Arc<Mutex<[u8; 16]>>,
    pc_device_name: String,
    pc_fp48: [u8; SHA384_BYTES],
    mdns_secret: Arc<Mutex<Zeroizing<[u8; MDNS_SECRET_BYTES]>>>,
    mdns_refresh_notify: Arc<tokio::sync::Notify>,
    trust_state: Arc<Mutex<ServerTrustState>>,
    pairing_ui: Arc<Mutex<PairingUiRuntime>>,
    hub_runtime: Arc<Mutex<HubRuntimeSnapshot>>,
    hub_link_state: Option<Arc<Mutex<HubLinkUiState>>>,
    pending_lua: Arc<Mutex<Option<PendingLuaView>>>,
    crdt_sync: Option<CrdtSyncHandler>,
    lua_apply: Option<LuaApplyHandler>,
    on_node_id: Option<NodeIdChangeHandler>,
    wake_hub: Arc<(Mutex<bool>, Condvar)>,
    hub_workers_alive: Arc<(Mutex<usize>, Condvar)>,
    clipboard_state: Arc<ClipboardSyncState>,
    clipboard_tx: tokio::sync::broadcast::Sender<ClipboardSyncItemV1>,
    active_conns: Arc<Mutex<Vec<(u64, [u8; MLDSA87_PUBKEY_BYTES], P2pConnection)>>>,
    peer_names: Arc<Mutex<Vec<([u8; MLDSA87_PUBKEY_BYTES], String)>>>,
    stun_mux_slot: Arc<Mutex<Option<P2pStunMuxHandle>>>,
    relay_state: Arc<Mutex<HostRelayState>>,
    relay_epoch_tx: tokio::sync::watch::Sender<u64>,
    infer_sem: Arc<tokio::sync::Semaphore>,
    crdt_sem: Arc<tokio::sync::Semaphore>,
    clip_sem: Arc<tokio::sync::Semaphore>,
    bidi_sem: Arc<tokio::sync::Semaphore>,
    lua_validate_sem: Arc<tokio::sync::Semaphore>,
}

static NEXT_ACTIVE_CONN_ID: AtomicU64 = AtomicU64::new(1);

struct ActiveConnGuard {
    id: u64,
    conns: Arc<Mutex<Vec<(u64, [u8; MLDSA87_PUBKEY_BYTES], P2pConnection)>>>,
}

impl Drop for ActiveConnGuard {
    fn drop(&mut self) {
        let mut list = self.conns.lock().unwrap_or_else(PoisonError::into_inner);
        list.retain(|(id, _, _)| *id != self.id);
    }
}

impl HostBridgeContext {
    fn is_pubkey_pinned(&self, pk: &[u8; MLDSA87_PUBKEY_BYTES]) -> bool {
        self.trust_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pinned_pubkeys
            .iter()
            .any(|k| k == pk)
    }

    fn peer_device_name(&self, pk: &[u8; MLDSA87_PUBKEY_BYTES]) -> Option<String> {
        self.peer_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|(k, _)| k == pk)
            .map(|(_, name)| name.clone())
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

    fn disconnect_pubkey(&self, pk: &[u8; MLDSA87_PUBKEY_BYTES]) {
        let mut relay_addrs = Vec::new();
        {
            let mut conns = self
                .active_conns
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut i = 0;
            while i < conns.len() {
                if &conns[i].1 == pk {
                    let (_, _, conn) = conns.swap_remove(i);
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
                if &entry.peer_pubkey == pk {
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
            {
                if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(peer.mldsa87_pubkey.as_slice()) {
                    trusted_keys.push(pk);
                    initial_peer_names.push((pk, peer.device_name.clone()));
                }
            }
        }
        let trust_state = Arc::new(Mutex::new(ServerTrustState {
            pinned_pubkeys: trusted_keys,
            active_pairing: None,
        }));
        let pc_device_name = env.probe.host_device_name();
        let ctx = HostBridgeContext {
            env,
            dir: dir.to_path_buf(),
            creds_path,
            creds_lock,
            pc_device_id: Arc::new(Mutex::new(blob.device_id)),
            pc_device_name,
            pc_fp48: identity.fingerprint_sha384(),
            mdns_secret: Arc::new(Mutex::new(mdns_secret)),
            mdns_refresh_notify: Arc::new(tokio::sync::Notify::new()),
            trust_state: Arc::clone(&trust_state),
            pairing_ui: Arc::new(Mutex::new(PairingUiRuntime::default())),
            hub_runtime: Arc::new(Mutex::new(HubRuntimeSnapshot::default())),
            hub_link_state,
            pending_lua: Arc::new(Mutex::new(None)),
            crdt_sync,
            lua_apply,
            on_node_id,
            wake_hub: Arc::new((Mutex::new(false), Condvar::new())),
            hub_workers_alive: Arc::new((Mutex::new(0), Condvar::new())),
            clipboard_state: Arc::new(ClipboardSyncState::new(false)),
            clipboard_tx: tokio::sync::broadcast::channel(16).0,
            active_conns: Arc::new(Mutex::new(Vec::new())),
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
            TrustPolicy::DynamicServer(trust_state),
            Some(ctx),
            true,
        )
    }

    pub fn start_with_identity(
        bind_addr: SocketAddr,
        identity: MlDsa87Identity,
        trust_policy: TrustPolicy,
    ) -> io::Result<Self> {
        Self::start_internal(bind_addr, identity, trust_policy, None, false)
    }

    fn start_internal(
        bind_addr: SocketAddr,
        identity: MlDsa87Identity,
        trust_policy: TrustPolicy,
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
                    let server = match bind_p2p_server_with_fallback(bind_addr, &identity, trust_policy) {
                        Ok(s) => s,
                        Err(e) => {
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                    let addr = match server.local_addr() {
                        Ok(a) => a,
                        Err(e) => {
                            let _ = ready_tx.send(Err(io::Error::other(e.to_string())));
                            return;
                        }
                    };
                    let is_dual_stack = server.stun_mux().is_dual_stack();

                    // Hold the shared STUN mux inside an Option cleared immediately on shutdown so
                    // detached Hub worker threads NEVER pin UDP port 41890 after `stop()`.
                    // Populate BEFORE signaling `ready_tx` so callers that immediately inspect
                    // `stun_mux_slot` or call `stop()` after `start()` returns never race.
                    let mux_handle = server.stun_mux().clone();
                    if let Some(ref c) = loop_ctx {
                        *c.stun_mux_slot
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner) = Some(mux_handle);
                    }
                    let _ = ready_tx.send(Ok((addr, is_dual_stack)));
                    let rt_handle = tokio::runtime::Handle::current();
                    if let Some(hub_ctx) = loop_ctx.clone() {
                        spawn_hub_workers(
                            hub_ctx,
                            addr,
                            is_dual_stack,
                            rt_handle,
                            stop_flag_rt,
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

                    loop {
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
                            accepted = server.accept_classified() => {
                                match accepted {
                                    Ok(Some(peer)) => {
                                        let conn_ctx = loop_ctx.clone();
                                        tokio::spawn(async move {
                                            dispatch_accepted_peer(peer, conn_ctx).await;
                                        });
                                    }
                                    Ok(None) => break,
                                    Err(_) => continue,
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
                    server.close();
                });
                runtime.shutdown_timeout(Duration::from_millis(500));
            })?;

        let (listen_addr, is_dual_stack) = ready_rx
            .recv()
            .map_err(|_| io::Error::other("cnime-p2p-host failed to report bind address"))??;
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
            ctx.clipboard_state.record_local_item(item.clone());
            let _ = ctx.clipboard_tx.send(item);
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
            let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
            trust.active_pairing = Some(PairingWindow {
                nonce,
                expires_at,
                active_quarantined: 0,
            });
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
                    let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
                    trust.active_pairing = None;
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
        {
            let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
            trust.active_pairing = None;
        }
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, tx)) = ui.confirm_responder.take() {
            let _ = tx.send(false);
        }
        ui.phase = PairingUiPhase::Idle;
    }

    pub fn remove_pinned_pubkey(&self, pubkey_bytes: &[u8]) {
        let Some(ctx) = &self.ctx else {
            return;
        };
        if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(pubkey_bytes) {
            {
                let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
                trust.pinned_pubkeys.retain(|k| k != &pk);
            }
            ctx.peer_names
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|(k, _)| k != &pk);
            ctx.disconnect_pubkey(&pk);
        }
    }

    pub fn stop(&mut self) {
        if let Ok(mut slot) = self.clipboard_watcher.lock() {
            slot.take();
        }
        self.stop_flag.store(true, Ordering::Release);
        if let Some(ctx) = &self.ctx {
            ctx.clipboard_state.set_enabled(false);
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
        let pending_lua = ctx
            .pending_lua
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let Some(blob) = maybe_blob else {
            return Ok(HubAccountStatusView {
                linked: false,
                device_id_hex: String::new(),
                self_device_name: ctx.pc_device_name.clone(),
                hub_base_url: DEFAULT_HUB_BASE_URL.to_owned(),
                stun_ipv4: rt.stun_ipv4,
                online_peers: rt.online_peers,
                peers: rt.peers,
                pending_lua,
            });
        };
        Ok(HubAccountStatusView {
            linked: blob.device_token.is_some(),
            device_id_hex: format_uuid(&blob.device_id),
            self_device_name: ctx.pc_device_name.clone(),
            hub_base_url: blob.hub_base_url.clone(),
            stun_ipv4: rt.stun_ipv4,
            online_peers: rt.online_peers,
            peers: rt.peers,
            pending_lua,
        })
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
                    sync_trust_state_from_creds(ctx, &blob, &[], &[])
                } else {
                    Vec::new()
                }
            };
            for pk in &to_disconnect {
                ctx.disconnect_pubkey(pk);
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

fn bind_p2p_server_with_fallback(
    bind_addr: SocketAddr,
    identity: &MlDsa87Identity,
    trust_policy: TrustPolicy,
) -> io::Result<P2pServer> {
    match P2pServer::bind(bind_addr, identity, trust_policy.clone()) {
        Ok(s) => return Ok(s),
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
        let props = [("v", "3"), ("tag16", tag16.as_str())];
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
        if let Ok(mut st) = self.state.lock() {
            if let Some(fullname) = st.1.take() {
                let _ = self.daemon.unregister(&fullname);
            }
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
    crdt_sync: Option<CrdtSyncHandler>,
    lua_apply: Option<LuaApplyHandler>,
    on_node_id: Option<NodeIdChangeHandler>,
    hub_link_state: Arc<Mutex<HubLinkUiState>>,
    hub_link_gen: Arc<AtomicU64>,
    hub_poll_active_id: Arc<AtomicU64>,
    clipboard_sync: Arc<AtomicBool>,
    state: Arc<Mutex<SwitchState>>,
}

enum SwitchState {
    Off,
    On(P2pHostBridge),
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
            crdt_sync,
            lua_apply,
            on_node_id,
            hub_link_state: Arc::new(Mutex::new(HubLinkUiState::Idle)),
            hub_link_gen: Arc::new(AtomicU64::new(0)),
            hub_poll_active_id: Arc::new(AtomicU64::new(0)),
            clipboard_sync: Arc::new(AtomicBool::new(false)),
            state: Arc::new(Mutex::new(SwitchState::Off)),
        }
    }

    /// Starts or stops the listener to match `enabled`; preserves current `clipboard_sync` flag.
    pub fn apply(&self, enabled: bool) {
        self.apply_collaboration_config(enabled, self.clipboard_sync.load(Ordering::Acquire));
    }

    /// Applies both `preferences.collaboration.listen` and `preferences.collaboration.clipboard_sync`
    /// hot-reloading the Win32 clipboard watcher without restarting QUIC when already listening.
    pub fn apply_collaboration_config(&self, listen: bool, clipboard_sync: bool) {
        self.clipboard_sync.store(clipboard_sync, Ordering::Release);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let listening = matches!(*state, SwitchState::On(_));
        let off = matches!(*state, SwitchState::Off);
        if listen && !listening {
            *state = match P2pHostBridge::start_from_dir_with_env_inner(
                &self.directory,
                self.bind_addr,
                self.env.clone(),
                Arc::clone(&self.creds_lock),
                self.crdt_sync.clone(),
                self.lua_apply.clone(),
                self.on_node_id.clone(),
                Some(Arc::clone(&self.hub_link_state)),
            ) {
                Ok(bridge) => {
                    bridge.set_clipboard_sync_enabled(clipboard_sync);
                    SwitchState::On(bridge)
                }
                Err(error) => {
                    eprintln!("phone collaboration listener did not start: {error}");
                    SwitchState::Failed(error.to_string())
                }
            };
        } else if listen {
            if let SwitchState::On(bridge) = &*state {
                bridge.set_clipboard_sync_enabled(clipboard_sync);
            }
        } else if !off {
            // Dropping the bridge stops its clipboard watcher & listener thread and frees the UDP port.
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
            crdt_sync: self.crdt_sync.clone(),
            lua_apply: self.lua_apply.clone(),
            on_node_id: self.on_node_id.clone(),
            hub_link_state: Arc::clone(&self.hub_link_state),
            hub_link_gen: Arc::clone(&self.hub_link_gen),
            hub_poll_active_id: Arc::clone(&self.hub_poll_active_id),
            clipboard_sync: Arc::clone(&self.clipboard_sync),
            state: Arc::clone(&self.state),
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
        *state = match P2pHostBridge::start_from_dir_with_env_inner(
            &self.directory,
            self.bind_addr,
            self.env.clone(),
            Arc::clone(&self.creds_lock),
            self.crdt_sync.clone(),
            self.lua_apply.clone(),
            self.on_node_id.clone(),
            Some(Arc::clone(&self.hub_link_state)),
        ) {
            Ok(bridge) => {
                bridge.set_clipboard_sync_enabled(self.clipboard_sync.load(Ordering::Acquire));
                SwitchState::On(bridge)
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
            let mut removed_pubkeys = Vec::new();
            let mut removed_entries = Vec::new();
            let mut removed_device_ids = Vec::new();
            let before = blob.trusted_peers.len();
            blob.trusted_peers.retain(|peer| {
                let matches = encode_hex(&peer.device_id).eq_ignore_ascii_case(device_id_hex);
                if matches {
                    let sha = if peer.pubkey_sha384.len() == SHA384_BYTES {
                        peer.pubkey_sha384.clone()
                    } else if peer.mldsa87_pubkey.len() == MLDSA87_PUBKEY_BYTES {
                        sha384_bytes(&peer.mldsa87_pubkey).to_vec()
                    } else {
                        peer.pubkey_sha384.clone()
                    };
                    if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(peer.mldsa87_pubkey.as_slice()) {
                        removed_pubkeys.push(pk);
                    }
                    removed_device_ids.push(peer.device_id);
                    removed_entries.push((peer.device_id, sha));
                }
                !matches
            });
            if blob.trusted_peers.len() == before {
                return Ok(false);
            }
            for (id, sha) in removed_entries {
                blob.record_revoked_peer(id, &sha);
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
                sync_trust_state_from_creds(ctx, &blob, &removed_pubkeys, &[])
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
            for pk in &to_disconnect {
                ctx.disconnect_pubkey(pk);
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
                online_peers: 0,
                peers: Vec::new(),
                pending_lua: None,
            });
        };
        Ok(HubAccountStatusView {
            linked: blob.device_token.is_some(),
            device_id_hex: format_uuid(&blob.device_id),
            self_device_name: pc_name,
            hub_base_url: blob.hub_base_url.clone(),
            stun_ipv4: None,
            online_peers: 0,
            peers: Vec::new(),
            pending_lua: None,
        })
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
                        match client.poll_link(&session) {
                            Ok(HubLinkPollResult::Pending) => {}
                            Ok(HubLinkPollResult::Expired) => {
                                let mut g = link_state.lock().unwrap_or_else(PoisonError::into_inner);
                                if matches!(&*g, HubLinkUiState::Waiting { link_gen: cg, session: cs, .. } if *cg == link_gen && cs.link_id == session.link_id) {
                                    *g = HubLinkUiState::Expired;
                                }
                            }
                            Ok(HubLinkPollResult::Linked {
                                self_device_id,
                                device_token,
                                peers,
                            }) => {
                                let token_zero = Zeroizing::new(device_token);
                                // Lock order: `switch_state` -> `creds_lock` -> `trust_state` / `hub_link_state`.
                                let st = switch_state
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                let save_res = (|| -> io::Result<Option<([u8; 16], Vec<[u8; MLDSA87_PUBKEY_BYTES]>)>> {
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
                                            // Session cancelled/replaced while polling: discard and zeroize token.
                                            return Ok(None);
                                        }
                                    }
                                    let Some(mut blob) = env_credentials.load(&creds_path)? else {
                                        return Err(io::Error::new(
                                            io::ErrorKind::NotFound,
                                            "device credentials missing",
                                        ));
                                    };
                                    if self_device_id != [0_u8; 16] {
                                        blob.device_id = self_device_id;
                                    }
                                    let final_id = blob.device_id;
                                    blob.device_token = Some(*token_zero);
                                    let merged = merge_hub_peers_into_creds(
                                        &mut blob,
                                        self_device_id,
                                        &peers,
                                        false,
                                    );
                                    env_credentials.save(&creds_path, &blob)?;
                                    let to_disconnect = if let SwitchState::On(bridge) = &*st
                                        && let Some(ref ctx) = bridge.ctx
                                    {
                                        *ctx.pc_device_id
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner) = final_id;
                                        sync_trust_state_from_creds(
                                            ctx,
                                            &blob,
                                            &merged.evicted_pubkeys,
                                            &merged.accepted_names,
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
                                                for pk in &to_disconnect {
                                                    ctx.disconnect_pubkey(pk);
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
            if let Some(ref mut tok) = blob.device_token {
                tok.zeroize();
            }
            blob.device_token = None;
            let mut removed = Vec::new();
            blob.trusted_peers.retain(|peer| {
                if peer.hub_only {
                    if let Ok(pk) =
                        <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(peer.mldsa87_pubkey.as_slice())
                    {
                        removed.push(pk);
                    }
                    false
                } else {
                    true
                }
            });
            self.env.credentials.save(&path, &blob)?;
            let disc = if let SwitchState::On(bridge) = &*state
                && let Some(ref ctx) = bridge.ctx
            {
                bridge.clear_hub_runtime();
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
            for pk in &to_disconnect {
                ctx.disconnect_pubkey(pk);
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

async fn dispatch_accepted_peer(peer: AcceptedPeer, ctx: Option<HostBridgeContext>) {
    match peer.auth {
        PeerAuth::Pinned => handle_peer_connection(peer.conn, peer.peer_pubkey, ctx).await,
        PeerAuth::Quarantined { nonce, permit } => {
            let remote = peer.conn.remote_address();
            if is_virtual_relay_ip(remote.ip()) {
                drop(permit);
                peer.conn.close(0u32.into(), b"relay-pairing-forbidden");
                if let Some(ref c) = ctx {
                    // Brief scheduling grace lets Quinn emit the encrypted APPLICATION_CLOSE frame
                    // before tearing down the virtual relay slot so the peer observes the reason.
                    tokio::time::sleep(RELAY_FORBIDDEN_CLOSE_GRACE).await;
                    c.close_relay_slot_for_addr(remote);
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
                handle_peer_connection(conn, peer.peer_pubkey, Some(ctx)).await;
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
    // Only burn/update if this exact pairing window (`nonce` / `request_id`) is still active;
    // refreshing the QR code must never be sabotaged by an older connection waking up.
    // Lock order: `pairing_ui` -> `trust_state`.
    let burn_and_close = |reason: &str, expected_req_id: Option<u64>| {
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
        let matched_window = {
            let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
            let is_mine = trust
                .active_pairing
                .as_ref()
                .is_some_and(|w| w.nonce == nonce);
            if is_mine {
                trust.active_pairing = None;
            }
            is_mine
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
        return None;
    };
    if env.kind != "pair.request.v2" {
        burn_and_close("收到无效配对消息类型，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"invalid-pairing-kind");
        return None;
    }
    let Ok(req) = serde_json::from_str::<PairRequestV2>(&env.body) else {
        burn_and_close("配对请求格式错误，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"invalid-pairing-json");
        return None;
    };
    let Ok(device_name) = sanitize_device_name(&req.device_name) else {
        burn_and_close("对端设备名称非法，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"invalid-device-name");
        return None;
    };
    let Ok(peer_device_id) = decode_hex_16(&req.device_id_hex) else {
        burn_and_close("对端设备 ID 非法，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"invalid-device-id");
        return None;
    };
    let Ok(ekm) = export_pairing_ekm(&conn, &nonce) else {
        burn_and_close("配对密钥导出失败，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"ekm-failed");
        return None;
    };
    let mobile_fp48 = sha384_bytes(&peer_pubkey);
    let Ok(proof) = decode_proof_b64(&req.proof_b64) else {
        burn_and_close("配对口令证明解码失败，二维码已失效，请刷新重试。", None);
        conn.close(0u32.into(), b"proof-decode-failed");
        return None;
    };
    if verify_pair_request_proof(&nonce, &ekm, &mobile_fp48, &ctx.pc_fp48, &proof).is_err() {
        burn_and_close("配对校验失败，二维码已熔断失效，请刷新重试。", None);
        conn.close(0u32.into(), b"proof-mismatch");
        return None;
    }

    let sas_code = derive_sas_code(&ekm, &ctx.pc_fp48, &mobile_fp48);
    let request_id = NEXT_PAIRING_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let expires_at = Instant::now() + PAIRING_CONFIRM_TIMEOUT;
    let fp_short: String = encode_hex(&mobile_fp48).chars().take(16).collect();
    {
        // Lock order: `pairing_ui` -> `trust_state`. Atomically consume `active_pairing` when
        // the FIRST valid `PairRequestV2` enters `ConfirmSas`, and reject any concurrent 2nd one.
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
        let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        let window_matches = trust
            .active_pairing
            .as_ref()
            .is_some_and(|w| w.nonce == nonce && w.expires_at > now);
        if !matches!(ui.phase, PairingUiPhase::Waiting { .. }) || !window_matches {
            drop(trust);
            drop(ui);
            conn.close(0u32.into(), b"pairing-busy-or-closed");
            return None;
        }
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
        let reject_ack = PairAckV2 {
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
                    kind: "pair.ack.v2".to_owned(),
                    revision: 2,
                    body,
                },
            )
            .await;
            let _ = send.finish();
        }
        conn.close(0u32.into(), b"pairing-rejected");
        return None;
    }

    // Confirmed by user on Windows: persist DPAPI trusted peer off the async worker, promote key, and burn window.
    let new_peer = TrustedPeer {
        device_id: peer_device_id,
        device_name: device_name.clone(),
        platform: req.platform,
        can_serve_compute: false,
        pubkey_sha384: mobile_fp48.to_vec(),
        mldsa87_pubkey: peer_pubkey.to_vec(),
        mdns_secret: None,
        hub_only: false,
    };
    let creds_store_io = Arc::clone(&ctx.env.credentials);
    let creds_lock_io = Arc::clone(&ctx.creds_lock);
    let creds_path_io = ctx.creds_path.clone();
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
        blob.unrevoke_peer(&peer_device_id, &mobile_fp48);
        blob.trusted_peers
            .retain(|p| p.device_id != peer_device_id && p.pubkey_sha384 != mobile_fp48.as_slice());
        blob.trusted_peers.push(new_peer);
        creds_store_io.save(&creds_path_io, &blob)?;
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
            if let Some((_, slot)) = names.iter_mut().find(|(k, _)| k == &peer_pubkey) {
                *slot = device_name_io;
            } else {
                names.push((peer_pubkey, device_name_io));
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
        return None;
    }

    let current_mdns_secret = Zeroizing::new(
        **ctx
            .mdns_secret
            .lock()
            .unwrap_or_else(PoisonError::into_inner),
    );
    let ack_proof = compute_pair_ack_proof(&nonce, &ekm, &ctx.pc_fp48, &mobile_fp48);
    let ack = PairAckV2 {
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
                kind: "pair.ack.v2".to_owned(),
                revision: 2,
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
pub struct UserDataSyncReq {
    pub since_bucket: u32,
    pub chunks_b64: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct UserDataSyncResp {
    pub changed: bool,
    pub chunks_b64: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct UserDataSyncChunkV2 {
    since_bucket: u32,
    chunk_b64: String,
}

#[derive(Serialize, Deserialize)]
struct UserDataSyncDoneV2 {
    since_bucket: u32,
    chunk_count: u32,
}

#[derive(Serialize, Deserialize)]
struct UserDataSyncAckChunkV2 {
    chunk_b64: String,
}

#[derive(Serialize, Deserialize)]
struct UserDataSyncAckDoneV2 {
    changed: bool,
    chunk_count: u32,
}

#[derive(Serialize, Deserialize)]
pub struct LuaProposeReq {
    pub from_device_name: String,
    pub script: String,
}

async fn handle_peer_connection(
    conn: P2pConnection,
    peer_pubkey: [u8; MLDSA87_PUBKEY_BYTES],
    ctx: Option<HostBridgeContext>,
) {
    let _active_guard = if let Some(ref c) = ctx {
        let id = NEXT_ACTIVE_CONN_ID.fetch_add(1, Ordering::Relaxed);
        {
            let mut list = c
                .active_conns
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let same_pk = list.iter().filter(|(_, pk, _)| pk == &peer_pubkey).count();
            if same_pk >= MAX_CONNS_PER_PUBKEY {
                drop(list);
                c.close_conn_and_relay_slot(&conn, b"too_many_conns");
                return;
            }
            list.push((id, peer_pubkey, conn.clone()));
        }
        let guard = ActiveConnGuard {
            id,
            conns: Arc::clone(&c.active_conns),
        };
        // Re-check pin status immediately after registration to close the revocation TOCTOU window.
        if !c.is_pubkey_pinned(&peer_pubkey) {
            c.close_conn_and_relay_slot(&conn, b"peer_revoked");
            return;
        }
        Some(guard)
    } else {
        None
    };
    let infer_sem = ctx
        .as_ref()
        .map(|c| Arc::clone(&c.infer_sem))
        .unwrap_or_else(|| Arc::new(tokio::sync::Semaphore::new(MAX_GLOBAL_INFER_CONCURRENCY)));
    let datagram_conn = conn.clone();
    let dg_ctx = ctx.clone();
    let datagram_fut = async move {
        while let Ok(frame) = recv_cnip_datagram(&datagram_conn).await {
            if let Some(ref c) = dg_ctx
                && !c.is_pubkey_pinned(&peer_pubkey)
            {
                c.close_conn_and_relay_slot(&datagram_conn, b"peer_revoked");
                break;
            }
            match frame.header.kind {
                MessageKind::RankRequest => {
                    let Ok(req) = RankRequestPayload::decode(&frame.payload) else {
                        continue;
                    };
                    let Ok(permit) = Arc::clone(&infer_sem).try_acquire_owned() else {
                        continue;
                    };
                    let hdr = frame.header;
                    let reply_conn = datagram_conn.clone();
                    let reply_ctx = dg_ctx.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let Ok(resp) =
                            tokio::task::spawn_blocking(move || score_rank_request(&req)).await
                        else {
                            return;
                        };
                        if let Some(ref c) = reply_ctx
                            && !c.is_pubkey_pinned(&peer_pubkey)
                        {
                            c.close_conn_and_relay_slot(&reply_conn, b"peer_revoked");
                            return;
                        }
                        let Ok(payload) = resp.encode() else {
                            return;
                        };
                        let Ok(reply) = Frame::new(
                            MessageKind::RankResponse,
                            payload,
                            hdr.session_nonce,
                            hdr.request_id,
                            hdr.context_id,
                            hdr.generation,
                        ) else {
                            return;
                        };
                        let _ = send_cnip_datagram(&reply_conn, &reply);
                    });
                }
                MessageKind::NextWordRequest => {
                    let Ok(req) = NextWordRequestPayload::decode(&frame.payload) else {
                        continue;
                    };
                    let Ok(permit) = Arc::clone(&infer_sem).try_acquire_owned() else {
                        continue;
                    };
                    let hdr = frame.header;
                    let reply_conn = datagram_conn.clone();
                    let reply_ctx = dg_ctx.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let Ok(resp) = tokio::task::spawn_blocking(move || {
                            compute_next_word_response(&req, None)
                        })
                        .await
                        else {
                            return;
                        };
                        if let Some(ref c) = reply_ctx
                            && !c.is_pubkey_pinned(&peer_pubkey)
                        {
                            c.close_conn_and_relay_slot(&reply_conn, b"peer_revoked");
                            return;
                        }
                        let Ok(payload) = resp.encode() else {
                            return;
                        };
                        let Ok(reply) = Frame::new(
                            MessageKind::NextWordResponse,
                            payload,
                            hdr.session_nonce,
                            hdr.request_id,
                            hdr.context_id,
                            hdr.generation,
                        ) else {
                            return;
                        };
                        let _ = send_cnip_datagram(&reply_conn, &reply);
                    });
                }
                _ => {}
            }
        }
    };

    let sync_conn = conn.clone();
    let sync_ctx = ctx.clone();
    let sync_fut = async move {
        while let Ok((send, recv)) = sync_conn.accept_bi().await {
            if let Some(ref c) = sync_ctx
                && !c.is_pubkey_pinned(&peer_pubkey)
            {
                c.close_conn_and_relay_slot(&sync_conn, b"peer_revoked");
                break;
            }
            let stream_ctx = sync_ctx.clone();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(
                    BI_STREAM_TIMEOUT,
                    handle_peer_bi_stream(send, recv, peer_pubkey, stream_ctx),
                )
                .await;
            });
        }
    };

    let clip_conn = conn.clone();
    let clip_ctx = ctx;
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
                        if !c.is_pubkey_pinned(&peer_pubkey) {
                            c.close_conn_and_relay_slot(&clip_conn, b"peer_revoked");
                            break;
                        }
                        if !c.clipboard_state.is_enabled() {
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
                        let push_trust = Arc::clone(&c.trust_state);
                        let push_clip_state = Arc::clone(&c.clipboard_state);
                        tokio::spawn(async move {
                            let _clip_permit = clip_permit;
                            let mut env = env;
                            let _ = tokio::time::timeout(Duration::from_secs(3), async {
                                let (mut send, mut recv) = push_conn.open_bi().await.ok()?;
                                let still_pinned = push_trust
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .pinned_pubkeys
                                    .iter()
                                    .any(|k| k == &peer_pubkey);
                                if !still_pinned || !push_clip_state.is_enabled() {
                                    if !still_pinned {
                                        push_conn.close(0u32.into(), b"peer_revoked");
                                    }
                                    env.body.zeroize();
                                    return None;
                                }
                                write_envelope_frame_with_limit(
                                    &mut send,
                                    &env,
                                    MAX_CLIPBOARD_ENVELOPE_BYTES,
                                )
                                .await
                                .ok()?;
                                env.body.zeroize();
                                let _ = send.finish();
                                let _ = read_envelope_frame(&mut recv, MAX_PROBE_ENVELOPE_BYTES).await;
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
}

async fn handle_peer_bi_stream(
    mut send: ime_p2p_quic::P2pSendStream,
    mut recv: ime_p2p_quic::P2pRecvStream,
    peer_pubkey: [u8; MLDSA87_PUBKEY_BYTES],
    ctx: Option<HostBridgeContext>,
) {
    const MAX_INCOMING_SYNC_CHUNK_BYTES: usize = 2 * 1024 * 1024 + 64;
    const MAX_INCOMING_SYNC_CHUNK_B64_LEN: usize = MAX_INCOMING_SYNC_CHUNK_BYTES.div_ceil(3) * 4;
    const MAX_INCOMING_SYNC_TOTAL_BYTES: usize = 32 * 1024 * 1024;
    if let Some(ref c) = ctx
        && !c.is_pubkey_pinned(&peer_pubkey)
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
    let Ok(mut env) = read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await else {
        return;
    };
    // Re-check pin status after reading the frame before executing CRDT/Lua/clipboard handlers.
    if let Some(ref c) = ctx
        && !c.is_pubkey_pinned(&peer_pubkey)
    {
        env.body.zeroize();
        return;
    }
    match env.kind.as_str() {
        "sync.userdata.chunk.v2" | "sync.userdata.done.v2" => {
            let crdt_permit = if let Some(ref c) = ctx {
                match Arc::clone(&c.crdt_sem).try_acquire_owned() {
                    Ok(p) => Some(p),
                    Err(_) => {
                        let _ = write_envelope_frame_with_limit(
                            &mut send,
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
            let (expected_count, since_bucket) = if env.kind == "sync.userdata.done.v2" {
                let Ok(done) = serde_json::from_str::<UserDataSyncDoneV2>(&env.body) else {
                    return;
                };
                (done.chunk_count, done.since_bucket)
            } else {
                let Ok(first) = serde_json::from_str::<UserDataSyncChunkV2>(&env.body) else {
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
                    let Ok(next_env) =
                        read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await
                    else {
                        return;
                    };
                    match next_env.kind.as_str() {
                        "sync.userdata.chunk.v2" => {
                            if incoming.len() >= MAX_SYNC_CHUNKS_RECV {
                                return;
                            }
                            let Ok(item) =
                                serde_json::from_str::<UserDataSyncChunkV2>(&next_env.body)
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
                        "sync.userdata.done.v2" => {
                            let Ok(done) =
                                serde_json::from_str::<UserDataSyncDoneV2>(&next_env.body)
                            else {
                                return;
                            };
                            break (done.chunk_count, done.since_bucket);
                        }
                        _ => return,
                    }
                }
            };
            if let Some(ref c) = ctx
                && !c.is_pubkey_pinned(&peer_pubkey)
            {
                return;
            }
            if incoming.len() != expected_count as usize {
                let _ = write_envelope_frame_with_limit(
                    &mut send,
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
            let handler = ctx.as_ref().and_then(|c| c.crdt_sync.clone());
            // Move `crdt_permit` into `spawn_blocking` so outer `BI_STREAM_TIMEOUT` cancellation
            // cannot release the global CRDT slot before the blocking sync actually finishes.
            let sync_res = match handler {
                Some(h) => tokio::task::spawn_blocking(move || {
                    let _permit = crdt_permit;
                    h(&incoming, since_bucket)
                })
                .await
                .ok(),
                None => None,
            };
            match sync_res {
                Some(Ok((changed, outgoing))) => {
                    let out_count = u32::try_from(outgoing.len()).unwrap_or(u32::MAX);
                    for chunk in outgoing {
                        let Ok(body) = serde_json::to_string(&UserDataSyncAckChunkV2 {
                            chunk_b64: BASE64_STD.encode(chunk),
                        }) else {
                            return;
                        };
                        if write_envelope_frame_with_limit(
                            &mut send,
                            &SyncEnvelope {
                                kind: "sync.userdata.ack_chunk.v2".to_owned(),
                                revision: 2,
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
                    let done_body = serde_json::to_string(&UserDataSyncAckDoneV2 {
                        changed,
                        chunk_count: out_count,
                    })
                    .unwrap_or_else(|_| r#"{"changed":false,"chunk_count":0}"#.to_owned());
                    if write_envelope_frame_with_limit(
                        &mut send,
                        &SyncEnvelope {
                            kind: "sync.userdata.ack_done.v2".to_owned(),
                            revision: 2,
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
                _ => {
                    let _ = write_envelope_frame_with_limit(
                        &mut send,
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
        "sync.userdata.v1" => {
            let crdt_permit = if let Some(ref c) = ctx {
                match Arc::clone(&c.crdt_sem).try_acquire_owned() {
                    Ok(p) => Some(p),
                    Err(_) => {
                        let _ = write_envelope_frame_with_limit(
                            &mut send,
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
            let Ok(req) = serde_json::from_str::<UserDataSyncReq>(&env.body) else {
                return;
            };
            if req.chunks_b64.len() > MAX_SYNC_CHUNKS_RECV {
                return;
            }
            let mut incoming = Vec::with_capacity(req.chunks_b64.len());
            let mut total_bytes: usize = 0;
            for b64 in &req.chunks_b64 {
                let b64_trimmed = b64.trim();
                if b64_trimmed.len() > MAX_INCOMING_SYNC_CHUNK_B64_LEN {
                    return;
                }
                let Ok(bytes) = BASE64_STD.decode(b64_trimmed) else {
                    return;
                };
                if bytes.len() > MAX_INCOMING_SYNC_CHUNK_BYTES {
                    return;
                }
                total_bytes = total_bytes.saturating_add(bytes.len());
                if total_bytes > MAX_INCOMING_SYNC_TOTAL_BYTES {
                    return;
                }
                incoming.push(bytes);
            }
            if let Some(ref c) = ctx
                && !c.is_pubkey_pinned(&peer_pubkey)
            {
                return;
            }
            let handler = ctx.as_ref().and_then(|c| c.crdt_sync.clone());
            let since = req.since_bucket;
            let sync_res = match handler {
                Some(h) => tokio::task::spawn_blocking(move || {
                    let _permit = crdt_permit;
                    h(&incoming, since)
                })
                .await
                .ok(),
                None => None,
            };
            let resp_env = match sync_res {
                Some(Ok((changed, outgoing))) => {
                    let chunks_b64 = outgoing
                        .into_iter()
                        .map(|c| BASE64_STD.encode(c))
                        .collect();
                    let body = serde_json::to_string(&UserDataSyncResp {
                        changed,
                        chunks_b64,
                    })
                    .unwrap_or_else(|_| r#"{"changed":false,"chunks_b64":[]}"#.to_owned());
                    SyncEnvelope {
                        kind: "sync.userdata.ack.v1".to_owned(),
                        revision: 1,
                        body,
                    }
                }
                _ => SyncEnvelope {
                    kind: "sync.error.v1".to_owned(),
                    revision: 1,
                    body: r#"{"error":"crdt_sync_unavailable"}"#.to_owned(),
                },
            };
            if write_envelope_frame_with_limit(&mut send, &resp_env, MAX_SYNC_ENVELOPE_BYTES)
                .await
                .is_ok()
            {
                let _ = send.finish();
            }
        }
        "sync.lua.propose.v1" => {
            let Ok(req) = serde_json::from_str::<LuaProposeReq>(&env.body) else {
                return;
            };
            // Syntax + BiDi/control check off the async runtime under a global permit:
            // NEVER execute top-level Lua code, and keep the permit held until blocking work ends.
            let valid = if req.script.trim().is_empty() || req.script.len() > MAX_LUA_PROPOSAL_BYTES {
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
                            if write_envelope_frame(&mut send, &busy_env).await.is_ok() {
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
                && !c.is_pubkey_pinned(&peer_pubkey)
            {
                return;
            }
            let resp_env = if valid {
                let from_name = ctx
                    .as_ref()
                    .and_then(|c| c.peer_device_name(&peer_pubkey))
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
            if write_envelope_frame(&mut send, &resp_env).await.is_ok() {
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
            };
            let Ok(body) = serde_json::to_string(&pong) else {
                return;
            };
            let resp_env = SyncEnvelope {
                kind: PROBE_PONG_KIND.to_owned(),
                revision: 1,
                body,
            };
            if write_envelope_frame_with_limit(&mut send, &resp_env, MAX_PROBE_ENVELOPE_BYTES)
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
                if write_envelope_frame_with_limit(&mut send, &resp_env, MAX_PROBE_ENVELOPE_BYTES)
                    .await
                    .is_ok()
                {
                    let _ = send.finish();
                }
                return;
            };
            let parsed = serde_json::from_str::<ClipboardSyncItemV1>(&env.body)
                .ok()
                .filter(|item| item.validate().is_ok());
            env.body.zeroize();
            let resp_env = if let Some(mut item) = parsed {
                let adapter = Arc::clone(&c.env.clipboard);
                let state = Arc::clone(&c.clipboard_state);
                let text = Zeroizing::new(std::mem::take(&mut item.text));
                let sha = Zeroizing::new(std::mem::take(&mut item.sha384_hex));
                let ok = tokio::task::spawn_blocking(move || {
                    adapter.write_remote_text(&state, &text, &sha)
                })
                .await
                .ok()
                .and_then(|r| r.ok())
                .is_some();
                if ok {
                    SyncEnvelope {
                        kind: CLIPBOARD_ACK_KIND.to_owned(),
                        revision: 1,
                        body: r#"{"accepted":true}"#.to_owned(),
                    }
                } else {
                    SyncEnvelope {
                        kind: "sync.error.v1".to_owned(),
                        revision: 1,
                        body: r#"{"error":"clipboard_write_failed"}"#.to_owned(),
                    }
                }
            } else {
                SyncEnvelope {
                    kind: "sync.error.v1".to_owned(),
                    revision: 1,
                    body: r#"{"error":"invalid_clipboard_item"}"#.to_owned(),
                }
            };
            if write_envelope_frame_with_limit(&mut send, &resp_env, MAX_PROBE_ENVELOPE_BYTES)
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
                if write_envelope_frame_with_limit(&mut send, &resp_env, MAX_PROBE_ENVELOPE_BYTES)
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
            if write_envelope_frame_with_limit(&mut send, &resp_env, MAX_CLIPBOARD_ENVELOPE_BYTES)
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

fn resolve_stun_probe_addr() -> Option<SocketAddr> {
    let raw = std::env::var("CNIME_STUN_PROBE_ADDR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_STUN_PROBE_HOST.to_owned());
    raw.to_socket_addrs().ok()?.find(SocketAddr::is_ipv4)
}

fn collect_local_ips_for_socket(listen_addr: SocketAddr, is_dual_stack: bool) -> Vec<IpAddr> {
    let mut ips = Vec::new();
    let allow_v4 = listen_addr.is_ipv4() || is_dual_stack;
    let allow_v6 = listen_addr.is_ipv6();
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

struct HubMergeOutcome {
    changed: bool,
    summaries: Vec<HubPeerSummaryView>,
    online_cnt: usize,
    evicted_pubkeys: Vec<[u8; MLDSA87_PUBKEY_BYTES]>,
    accepted_names: Vec<([u8; MLDSA87_PUBKEY_BYTES], String)>,
}

/// Safely merges Hub-supplied peer entries into `cur` without ever allowing Hub to:
/// 1) resurrect revoked device IDs or revoked pubkey SHA-384 digests,
/// 2) overwrite a locally QR-paired (`!hub_only`) peer's pubkey or `device_id`,
/// 3) promote any Hub-supplied pubkey to `hub_only = false`.
fn merge_hub_peers_into_creds(
    cur: &mut DeviceCredentialsBlob,
    self_device_id: [u8; 16],
    peers: &[HubPeerEntry],
    prune_missing_hub_only: bool,
) -> HubMergeOutcome {
    let mut changed = false;
    if self_device_id != [0_u8; 16] && cur.device_id == [0_u8; 16] {
        cur.device_id = self_device_id;
        changed = true;
    }
    let effective_self_id = cur.device_id;
    let mut active_hub_ids = Vec::new();
    let mut summaries = Vec::new();
    let mut online_cnt = 0_usize;
    let mut evicted_pubkeys = Vec::new();
    let mut accepted_names = Vec::new();

    for p in peers {
        if p.device_id == effective_self_id
            || (self_device_id != [0_u8; 16] && p.device_id == self_device_id)
        {
            continue;
        }
        if p.device_id != p.trusted_peer.device_id || p.trusted_peer.validate().is_err() {
            continue;
        }
        if cur.is_peer_revoked(&p.device_id, &p.trusted_peer.pubkey_sha384) {
            continue;
        }
        // Reject any Hub entry colliding with a locally QR-paired (`!hub_only`) peer whose
        // pubkey OR device_id does not match identically.
        let qr_conflict = cur.trusted_peers.iter().any(|t| {
            !t.hub_only
                && ((t.device_id == p.device_id
                    && t.pubkey_sha384 != p.trusted_peer.pubkey_sha384)
                    || (t.pubkey_sha384 == p.trusted_peer.pubkey_sha384
                        && t.device_id != p.device_id))
        });
        if qr_conflict {
            continue;
        }

        let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(p.trusted_peer.mldsa87_pubkey.as_slice())
        else {
            continue;
        };
        active_hub_ids.push(p.device_id);
        if p.online {
            online_cnt += 1;
        }
        summaries.push(HubPeerSummaryView {
            device_id_hex: format_uuid(&p.device_id),
            device_name: p.device_name.clone(),
            platform: platform_label(p.platform).to_owned(),
            online: p.online,
            can_serve_compute: p.can_serve_compute,
            stun_ipv4: p.stun_ipv4.clone(),
        });
        accepted_names.push((pk, p.trusted_peer.device_name.clone()));

        if let Some(local_qr) = cur.trusted_peers.iter_mut().find(|t| {
            !t.hub_only
                && t.device_id == p.device_id
                && t.pubkey_sha384 == p.trusted_peer.pubkey_sha384
        }) {
            if local_qr.device_name != p.trusted_peer.device_name
                || local_qr.can_serve_compute != p.trusted_peer.can_serve_compute
            {
                local_qr.device_name = p.trusted_peer.device_name.clone();
                local_qr.can_serve_compute = p.trusted_peer.can_serve_compute;
                changed = true;
            }
            cur.trusted_peers.retain(|t| {
                if t.hub_only
                    && (t.device_id == p.device_id
                        || t.pubkey_sha384 == p.trusted_peer.pubkey_sha384)
                {
                    if let Ok(old_pk) =
                        <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(t.mldsa87_pubkey.as_slice())
                    {
                        evicted_pubkeys.push(old_pk);
                    }
                    changed = true;
                    false
                } else {
                    true
                }
            });
            continue;
        }

        let already_exact = cur.trusted_peers.iter().any(|t| {
            t.hub_only
                && t.device_id == p.device_id
                && t.pubkey_sha384 == p.trusted_peer.pubkey_sha384
                && t.device_name == p.trusted_peer.device_name
                && t.can_serve_compute == p.trusted_peer.can_serve_compute
        });
        if !already_exact {
            let existing_sec = cur
                .trusted_peers
                .iter()
                .find(|t| {
                    t.hub_only
                        && t.device_id == p.device_id
                        && t.pubkey_sha384 == p.trusted_peer.pubkey_sha384
                })
                .and_then(|t| t.mdns_secret);
            cur.trusted_peers.retain(|t| {
                if t.hub_only
                    && (t.device_id == p.device_id
                        || t.pubkey_sha384 == p.trusted_peer.pubkey_sha384)
                {
                    if t.mldsa87_pubkey != p.trusted_peer.mldsa87_pubkey
                        && let Ok(old_pk) =
                            <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(t.mldsa87_pubkey.as_slice())
                    {
                        evicted_pubkeys.push(old_pk);
                    }
                    false
                } else {
                    true
                }
            });
            let mut tp = p.trusted_peer.clone();
            if tp.mdns_secret.is_none() {
                tp.mdns_secret = existing_sec;
            }
            tp.hub_only = true;
            cur.trusted_peers.push(tp);
            changed = true;
        }
    }

    if prune_missing_hub_only {
        cur.trusted_peers.retain(|t| {
            if t.hub_only && !active_hub_ids.contains(&t.device_id) {
                if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(t.mldsa87_pubkey.as_slice()) {
                    evicted_pubkeys.push(pk);
                }
                changed = true;
                false
            } else {
                true
            }
        });
    }

    evicted_pubkeys.retain(|ev| {
        !cur.trusted_peers
            .iter()
            .any(|t| t.mldsa87_pubkey.as_slice() == ev.as_slice())
    });
    HubMergeOutcome {
        changed,
        summaries,
        online_cnt,
        evicted_pubkeys,
        accepted_names,
    }
}

/// Rebuilds `trust_state.pinned_pubkeys` and `peer_names` atomically from `cur` while caller holds
/// `creds_lock`. Returns every pubkey removed from `pinned_pubkeys` so the caller can disconnect
/// them after releasing `trust_state`.
fn sync_trust_state_from_creds(
    ctx: &HostBridgeContext,
    cur: &DeviceCredentialsBlob,
    extra_evicted: &[[u8; MLDSA87_PUBKEY_BYTES]],
    accepted_names: &[([u8; MLDSA87_PUBKEY_BYTES], String)],
) -> Vec<[u8; MLDSA87_PUBKEY_BYTES]> {
    let mut new_pinned = Vec::with_capacity(cur.trusted_peers.len());
    for peer in &cur.trusted_peers {
        if peer.validate().is_ok()
            && !cur.is_peer_revoked(&peer.device_id, &peer.pubkey_sha384)
            && let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(peer.mldsa87_pubkey.as_slice())
            && !new_pinned.iter().any(|k| k == &pk)
        {
            new_pinned.push(pk);
        }
    }
    let mut to_disconnect: Vec<[u8; MLDSA87_PUBKEY_BYTES]> = Vec::new();
    {
        let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
        for old_pk in &trust.pinned_pubkeys {
            if !new_pinned.iter().any(|k| k == old_pk) && !to_disconnect.iter().any(|k| k == old_pk) {
                to_disconnect.push(*old_pk);
            }
        }
        trust.pinned_pubkeys = new_pinned.clone();
    }
    for pk in extra_evicted {
        if !new_pinned.iter().any(|k| k == pk) && !to_disconnect.iter().any(|k| k == pk) {
            to_disconnect.push(*pk);
        }
    }
    {
        let mut names = ctx.peer_names.lock().unwrap_or_else(PoisonError::into_inner);
        names.retain(|(k, _)| new_pinned.iter().any(|p| p == k));
        for peer in &cur.trusted_peers {
            if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(peer.mldsa87_pubkey.as_slice())
                && new_pinned.iter().any(|p| p == &pk)
                && !names.iter().any(|(k, _)| k == &pk)
            {
                names.push((pk, peer.device_name.clone()));
            }
        }
        for (pk, name) in accepted_names {
            if new_pinned.iter().any(|p| p == pk) {
                if let Some((_, slot)) = names.iter_mut().find(|(k, _)| k == pk) {
                    *slot = name.clone();
                } else {
                    names.push((*pk, name.clone()));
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
        if let Some(ref mut tok) = cur.device_token {
            tok.zeroize();
        }
        cur.device_token = None;
        let mut evicted = Vec::new();
        cur.trusted_peers.retain(|t| {
            if t.hub_only {
                if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(t.mldsa87_pubkey.as_slice()) {
                    evicted.push(pk);
                }
                false
            } else {
                true
            }
        });
        let _ = ctx.env.credentials.save(&ctx.creds_path, &cur);
        if let Some(ref link_state) = ctx.hub_link_state {
            let mut g = link_state.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(*g, HubLinkUiState::Linked) {
                *g = HubLinkUiState::Idle;
            }
        }
        sync_trust_state_from_creds(ctx, &cur, &evicted, &[])
    };
    ctx.cancel_all_relays();
    for pk in &to_disconnect {
        ctx.disconnect_pubkey(pk);
    }
    *ctx.hub_runtime
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = HubRuntimeSnapshot::default();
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
) -> HashMap<[u8; 16], [u8; MLDSA87_PUBKEY_BYTES]> {
    blob.trusted_peers
        .iter()
        .filter_map(|p| {
            if p.validate().is_err() || blob.is_peer_revoked(&p.device_id, &p.pubkey_sha384) {
                return None;
            }
            let pk = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(p.mldsa87_pubkey.as_slice()).ok()?;
            Some((p.device_id, pk))
        })
        .collect()
}

fn has_matching_hub_token(ctx: &HostBridgeContext, token: &[u8; DEVICE_TOKEN_BYTES]) -> bool {
    let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
    ctx.env
        .credentials
        .load(&ctx.creds_path)
        .ok()
        .flatten()
        .is_some_and(|b| hub_token_matches(b.device_token.as_ref(), token))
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

fn apply_punch_signals(
    signals: &[PunchSignal],
    allowed_ids: &HashSet<[u8; 16]>,
    stun_mux_slot: &Arc<Mutex<Option<P2pStunMuxHandle>>>,
    rt_handle: &tokio::runtime::Handle,
) {
    if signals.is_empty() || allowed_ids.is_empty() {
        return;
    }
    let Some(mux) = stun_mux_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
    else {
        return;
    };
    let targets: Vec<SocketAddr> = filter_punch_targets(signals, allowed_ids, cfg!(test))
        .into_iter()
        .filter(|addr| mux.supports_target(*addr))
        .collect();
    if targets.is_empty() {
        return;
    }
    rt_handle.spawn(async move {
        mux.send_punch_burst(&targets).await;
    });
}

fn wait_hub_or_stop(wake_hub: &(Mutex<bool>, Condvar), stop_flag: &AtomicBool, timeout: Duration) {
    let (lock, cvar) = wake_hub;
    let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
    if !stop_flag.load(Ordering::Acquire) {
        let _ = cvar.wait_timeout(guard, timeout);
    }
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

fn apply_relay_signals(
    ctx: &HostBridgeContext,
    signals: &[PunchSignal],
    allowed_peers: &HashMap<[u8; 16], [u8; MLDSA87_PUBKEY_BYTES]>,
    hub_base_url: &str,
    token: &[u8; DEVICE_TOKEN_BYTES],
    rt_handle: &tokio::runtime::Handle,
    stop_flag: &Arc<AtomicBool>,
) {
    if signals.is_empty() || allowed_peers.is_empty() || stop_flag.load(Ordering::Acquire) {
        return;
    }
    let Some(mux) = ctx
        .stun_mux_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
    else {
        return;
    };
    // Capture relay epoch strictly BEFORE checking the Hub token so a concurrent
    // unlink/revocation advancing the epoch aborts the entire batch.
    let start_epoch = *ctx.relay_epoch_tx.borrow();
    let mut token_verified = false;

    for sig in signals {
        if stop_flag.load(Ordering::Acquire) || *ctx.relay_epoch_tx.borrow() != start_epoch {
            return;
        }
        let Some(raw_sid) = sig.relay_session_id.as_deref() else {
            continue;
        };
        if raw_sid.trim().is_empty() || !is_valid_relay_session_id(raw_sid) {
            continue;
        }
        let Ok(from_id) = parse_uuid_bytes(sig.from_device_id.trim()) else {
            continue;
        };
        let Some(&peer_pubkey) = allowed_peers.get(&from_id) else {
            continue;
        };
        if !token_verified {
            if !has_matching_hub_token(ctx, token) {
                return;
            }
            token_verified = true;
        }
        if *ctx.relay_epoch_tx.borrow() != start_epoch {
            return;
        }
        if stop_flag.load(Ordering::Acquire) || !ctx.is_pubkey_pinned(&peer_pubkey) {
            continue;
        }

        let relay_id = NEXT_ACTIVE_RELAY_ID.fetch_add(1, Ordering::Relaxed);
        let (session_cancel_tx, mut session_cancel_rx) = tokio::sync::watch::channel(false);
        let now = Instant::now();
        let mut epoch_changed = false;
        let reserved = {
            let mut st = ctx
                .relay_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if *ctx.relay_epoch_tx.borrow() != start_epoch {
                epoch_changed = true;
                false
            } else {
                st.prune_locked(now);
                if st.active.contains_key(raw_sid)
                    || st.seen_sessions.iter().any(|(s, _)| s == raw_sid)
                {
                    false
                } else if st.active.len() >= MAX_HOST_RELAY_SESSIONS
                    || st.recent_joins.len() >= MAX_RELAY_JOINS_PER_WINDOW
                {
                    break;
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
                            peer_pubkey,
                            virtual_addr: None,
                            cancel_tx: session_cancel_tx.clone(),
                        },
                    );
                    true
                }
            }
        };
        if epoch_changed {
            return;
        }
        if !reserved {
            continue;
        }

        let remove_provisional = |relay_state: &Arc<Mutex<HostRelayState>>, sid: &str, id: u64| {
            let mut st = relay_state.lock().unwrap_or_else(PoisonError::into_inner);
            if st.active.get(sid).is_some_and(|e| e.id == id) {
                st.active.remove(sid);
            }
        };

        let Ok(slot) = mux.allocate_relay_slot() else {
            remove_provisional(&ctx.relay_state, raw_sid, relay_id);
            continue;
        };
        let virtual_addr = slot.virtual_addr();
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
            || !ctx.is_pubkey_pinned(&peer_pubkey)
        {
            remove_provisional(&ctx.relay_state, raw_sid, relay_id);
            let _ = session_cancel_tx.send(true);
            drop(slot);
            continue;
        }

        // Strip unused callbacks so spawned relay tasks never pin `PersonalizationState` or DPAPI handles.
        let mut relay_ctx = ctx.clone();
        relay_ctx.crdt_sync = None;
        relay_ctx.lua_apply = None;
        relay_ctx.on_node_id = None;
        let mux_task = mux.clone();
        let ws_path = format!("{RELAY_WS_PATH_PREFIX}{raw_sid}");
        let base_url = hub_base_url.to_owned();
        let token_task = Zeroizing::new(*token);
        let sid_owned = raw_sid.to_owned();
        let mut epoch_cancel_rx = ctx.relay_epoch_tx.subscribe();
        let stop_flag_task = Arc::clone(stop_flag);
        let session_cancel_tx_task = session_cancel_tx;

        rt_handle.spawn(async move {
            let _guard = ActiveRelayGuard {
                session_id: sid_owned,
                id: relay_id,
                relay_state: Arc::clone(&relay_ctx.relay_state),
            };
            let mut slot_closed_rx = slot.subscribe_closed();
            let ws = tokio::select! {
                biased;
                _ = wait_relay_cancelled(&mut session_cancel_rx, &mut epoch_cancel_rx, start_epoch, &mut slot_closed_rx) => {
                    drop(slot);
                    return;
                }
                res = RelayWsConn::connect_with_timeout(&base_url, &ws_path, &token_task, RELAY_CONNECT_TIMEOUT) => {
                    match res {
                        Ok(ws) => ws,
                        Err(RelayError::HttpStatus(401)) => {
                            drop(slot);
                            let revoke_ctx = relay_ctx.clone();
                            let _ = tokio::task::spawn_blocking(move || {
                                revoke_hub_token_and_hub_peers(&revoke_ctx, &token_task);
                            })
                            .await;
                            return;
                        }
                        Err(_) => {
                            drop(slot);
                            return;
                        }
                    }
                }
            };
            drop(token_task);
            if *session_cancel_rx.borrow()
                || *epoch_cancel_rx.borrow() != start_epoch
                || *slot_closed_rx.borrow()
                || stop_flag_task.load(Ordering::Acquire)
                || !relay_ctx.is_pubkey_pinned(&peer_pubkey)
            {
                drop(slot);
                return;
            }
            let mut bridge_task = spawn_relay_bridge(mux_task.clone(), slot, ws, session_cancel_rx);
            tokio::select! {
                biased;
                _ = &mut bridge_task => {}
                _ = wait_epoch_changed(&mut epoch_cancel_rx, start_epoch) => {
                    let _ = session_cancel_tx_task.send(true);
                    mux_task.close_relay_slot_for_addr(virtual_addr);
                    if tokio::time::timeout(Duration::from_millis(250), &mut bridge_task)
                        .await
                        .is_err()
                    {
                        bridge_task.abort();
                    }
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
) {
    // Strip unused CRDT/Lua callbacks so detached Hub threads NEVER extend the lifetime of
    // `PersonalizationState` or pin `user-data.dpapi` directory handles after `stop()`.
    let mut hb_ctx = ctx.clone();
    hb_ctx.crdt_sync = None;
    hb_ctx.lua_apply = None;
    let hb_rt = rt_handle.clone();
    let hb_stop = Arc::clone(&stop_flag);
    let hb_alive = HubWorkerAliveGuard::enter(&hb_ctx.hub_workers_alive);
    if thread::Builder::new()
        .name("cnime-hub-heartbeat".to_owned())
        .spawn(move || {
            let _alive = hb_alive;
            let mut last_peers_sync: Option<Instant> = None;
            while !hb_stop.load(Ordering::Acquire) {
                let maybe_creds = {
                    let _g = hb_ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
                    hb_ctx.env.credentials.load(&hb_ctx.creds_path).ok().flatten()
                };
                if let Some(blob) = maybe_creds {
                    if let Some(raw_token) = blob.device_token {
                        let token = Zeroizing::new(raw_token);
                        let stun_ipv4 = resolve_stun_probe_addr().and_then(|probe| {
                            let mux = hb_ctx
                                .stun_mux_slot
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .clone()?;
                            if !mux.supports_target(probe) {
                                return None;
                            }
                            hb_rt
                                .block_on(mux.probe_public_addr(
                                    probe,
                                    Duration::from_millis(STUN_PROBE_TIMEOUT_MS),
                                ))
                                .ok()
                                .map(|a| a.to_string())
                        });
                        let (lan, ipv6) = collect_local_addrs_for_socket(listen_addr, is_dual_stack);
                        if let Ok(client) = HubClient::new(&blob.hub_base_url) {
                            let mut unauthorized = false;
                            match client.heartbeat(
                                &token,
                                &lan,
                                &ipv6,
                                stun_ipv4.as_deref(),
                                i16::try_from(HOST_COMPUTE_TELEMETRY.infer_benchmark_ms())
                                    .unwrap_or(200),
                                hb_ctx.env.probe.is_on_ac_power(),
                            ) {
                                Ok(signals) => {
                                    if !signals.is_empty() && !hb_stop.load(Ordering::Acquire) {
                                        let (allowed_ids, allowed_peers) = {
                                            let _g = hb_ctx
                                                .creds_lock
                                                .lock()
                                                .unwrap_or_else(PoisonError::into_inner);
                                            hb_ctx
                                                .env
                                                .credentials
                                                .load(&hb_ctx.creds_path)
                                                .ok()
                                                .flatten()
                                                .filter(|b| {
                                                    hub_token_matches(b.device_token.as_ref(), &token)
                                                })
                                                .map(|b| {
                                                    (
                                                        allowed_punch_device_ids(&b),
                                                        allowed_relay_peers(&b),
                                                    )
                                                })
                                                .unwrap_or_default()
                                        };
                                        apply_punch_signals(
                                            &signals,
                                            &allowed_ids,
                                            &hb_ctx.stun_mux_slot,
                                            &hb_rt,
                                        );
                                        apply_relay_signals(
                                            &hb_ctx,
                                            &signals,
                                            &allowed_peers,
                                            &blob.hub_base_url,
                                            &token,
                                            &hb_rt,
                                            &hb_stop,
                                        );
                                    }
                                }
                                Err(err) if err.is_unauthorized() => {
                                    unauthorized = true;
                                    revoke_hub_token_and_hub_peers(&hb_ctx, &token);
                                }
                                Err(_) => {}
                            }
                            let due_peers = !unauthorized
                                && last_peers_sync
                                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
                            if due_peers {
                                match client.get_peers(&token) {
                                    Ok(snapshot) => {
                                        last_peers_sync = Some(Instant::now());
                                        let mut new_device_id: Option<[u8; 16]> = None;
                                        let mut to_disconnect = Vec::new();
                                        if !hb_stop.load(Ordering::Acquire) {
                                            let _g = hb_ctx
                                                .creds_lock
                                                .lock()
                                                .unwrap_or_else(PoisonError::into_inner);
                                            if let Ok(Some(mut cur)) =
                                                hb_ctx.env.credentials.load(&hb_ctx.creds_path)
                                                && cur.device_token.as_ref() == Some(&*token)
                                                && !hb_stop.load(Ordering::Acquire)
                                            {
                                                let prev_id = cur.device_id;
                                                let merged = merge_hub_peers_into_creds(
                                                    &mut cur,
                                                    snapshot.self_device_id,
                                                    &snapshot.peers,
                                                    true,
                                                );
                                                let saved_ok = if merged.changed {
                                                    hb_ctx
                                                        .env
                                                        .credentials
                                                        .save(&hb_ctx.creds_path, &cur)
                                                        .is_ok()
                                                } else {
                                                    true
                                                };
                                                if saved_ok {
                                                    if cur.device_id != prev_id {
                                                        *hb_ctx
                                                            .pc_device_id
                                                            .lock()
                                                            .unwrap_or_else(PoisonError::into_inner) =
                                                            cur.device_id;
                                                        new_device_id = Some(cur.device_id);
                                                    }
                                                    to_disconnect = sync_trust_state_from_creds(
                                                        &hb_ctx,
                                                        &cur,
                                                        &merged.evicted_pubkeys,
                                                        &merged.accepted_names,
                                                    );
                                                    let mut rt_snap = hb_ctx
                                                        .hub_runtime
                                                        .lock()
                                                        .unwrap_or_else(PoisonError::into_inner);
                                                    rt_snap.stun_ipv4 = stun_ipv4;
                                                    rt_snap.online_peers = merged.online_cnt;
                                                    rt_snap.peers = merged.summaries;
                                                }
                                            }
                                        }
                                        for pk in &to_disconnect {
                                            hb_ctx.disconnect_pubkey(pk);
                                        }
                                        if let (Some(new_id), Some(cb)) =
                                            (new_device_id, hb_ctx.on_node_id.as_ref())
                                        {
                                            cb(ime_user_data::derive_node_id(&new_id));
                                        }
                                    }
                                    Err(err) if err.is_unauthorized() => {
                                        revoke_hub_token_and_hub_peers(&hb_ctx, &token);
                                    }
                                    Err(_) => {}
                                }
                            } else if !unauthorized {
                                let _g = hb_ctx
                                    .creds_lock
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                if let Ok(Some(cur)) =
                                    hb_ctx.env.credentials.load(&hb_ctx.creds_path)
                                    && cur.device_token.as_ref() == Some(&*token)
                                {
                                    let mut rt_snap = hb_ctx
                                        .hub_runtime
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner);
                                    rt_snap.stun_ipv4 = stun_ipv4;
                                }
                            }
                        }
                    }
                }

                let (lock, cvar) = &*hb_ctx.wake_hub;
                let mut wake = lock.lock().unwrap_or_else(PoisonError::into_inner);
                if !*wake && !hb_stop.load(Ordering::Acquire) {
                    let (w, _) = cvar
                        .wait_timeout(wake, Duration::from_secs(45))
                        .unwrap_or_else(PoisonError::into_inner);
                    wake = w;
                }
                *wake = false;
            }
        })
        .is_err()
    {
        eprintln!("failed to spawn cnime-hub-heartbeat thread");
    }

    let mut punch_ctx = ctx;
    punch_ctx.crdt_sync = None;
    punch_ctx.lua_apply = None;
    punch_ctx.on_node_id = None;
    let punch_alive = HubWorkerAliveGuard::enter(&punch_ctx.hub_workers_alive);
    if thread::Builder::new()
        .name("cnime-hub-punch-wait".to_owned())
        .spawn(move || {
            let _alive = punch_alive;
            let mut recent_bursts: VecDeque<Instant> = VecDeque::new();
            while !stop_flag.load(Ordering::Acquire) {
                let creds = {
                    let _g = punch_ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
                    punch_ctx
                        .env
                        .credentials
                        .load(&punch_ctx.creds_path)
                        .ok()
                        .flatten()
                };
                let Some((raw_token, base_url)) =
                    creds.and_then(|b| b.device_token.map(|t| (t, b.hub_base_url.clone())))
                else {
                    wait_hub_or_stop(&punch_ctx.wake_hub, &stop_flag, Duration::from_secs(2));
                    continue;
                };
                let token = Zeroizing::new(raw_token);
                let Ok(client) = HubClient::new(&base_url) else {
                    wait_hub_or_stop(&punch_ctx.wake_hub, &stop_flag, Duration::from_secs(5));
                    continue;
                };
                let call_started = Instant::now();
                match client.wait_punch(&token, 25) {
                    Ok(signals) => {
                        if !signals.is_empty() && !stop_flag.load(Ordering::Acquire) {
                            let has_punch_addrs = signals.iter().any(|sig| {
                                !sig.stun_ipv4.trim().is_empty()
                                    || !sig.lan_addrs.is_empty()
                                    || !sig.ipv6_addrs.is_empty()
                            });
                            let has_relay_signals = signals.iter().any(|sig| {
                                sig.relay_session_id
                                    .as_deref()
                                    .is_some_and(|s| !s.trim().is_empty())
                            });
                            let now = Instant::now();
                            while recent_bursts
                                .front()
                                .is_some_and(|ts| now.saturating_duration_since(*ts) >= PUNCH_RATE_WINDOW)
                            {
                                recent_bursts.pop_front();
                            }
                            let allow_punch =
                                has_punch_addrs && recent_bursts.len() < MAX_PUNCH_BURSTS_PER_WINDOW;
                            if allow_punch || has_relay_signals {
                                let (allowed_ids, allowed_peers) = {
                                    let _g = punch_ctx
                                        .creds_lock
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner);
                                    punch_ctx
                                        .env
                                        .credentials
                                        .load(&punch_ctx.creds_path)
                                        .ok()
                                        .flatten()
                                        .filter(|b| {
                                            hub_token_matches(b.device_token.as_ref(), &token)
                                        })
                                        .map(|b| {
                                            (
                                                allowed_punch_device_ids(&b),
                                                allowed_relay_peers(&b),
                                            )
                                        })
                                        .unwrap_or_default()
                                };
                                if allow_punch {
                                    recent_bursts.push_back(now);
                                    apply_punch_signals(
                                        &signals,
                                        &allowed_ids,
                                        &punch_ctx.stun_mux_slot,
                                        &rt_handle,
                                    );
                                }
                                if has_relay_signals {
                                    apply_relay_signals(
                                        &punch_ctx,
                                        &signals,
                                        &allowed_peers,
                                        &base_url,
                                        &token,
                                        &rt_handle,
                                        &stop_flag,
                                    );
                                }
                            }
                        }
                        let elapsed = call_started.elapsed();
                        if elapsed < PUNCH_WAIT_COOLDOWN && !stop_flag.load(Ordering::Acquire) {
                            wait_hub_or_stop(
                                &punch_ctx.wake_hub,
                                &stop_flag,
                                PUNCH_WAIT_COOLDOWN - elapsed,
                            );
                        }
                    }
                    Err(err) if err.is_unauthorized() => {
                        revoke_hub_token_and_hub_peers(&punch_ctx, &token);
                        wait_hub_or_stop(&punch_ctx.wake_hub, &stop_flag, Duration::from_secs(2));
                    }
                    Err(_) => {
                        wait_hub_or_stop(&punch_ctx.wake_hub, &stop_flag, Duration::from_secs(3));
                    }
                }
            }
        })
        .is_err()
    {
        eprintln!("failed to spawn cnime-hub-punch-wait thread");
    }
}

pub fn score_rank_request(req: &RankRequestPayload) -> RankResponsePayload {
    let started = Instant::now();
    let mut neural_scores_opt = None;
    if HOST_COMPUTE_TELEMETRY.has_neural_active()
        && let Some(neural_mtx) = PRIMARY_NEURAL.get()
    {
        let refs: Vec<&str> = req.candidates.iter().map(|c| c.text.as_str()).collect();
        if refs.len() <= ime_model_ort::MAX_NEURAL_CANDIDATES {
            let neural_started = Instant::now();
            if let Ok(mut model) = neural_mtx.lock()
                && let Ok(neural_scores) = model.score(
                    &req.left_context,
                    &refs,
                    ime_model_ort::MAX_NEURAL_CONTEXT_TOKENS,
                )
                && neural_scores.len() == req.candidates.len()
                && neural_scores.iter().all(|s| s.is_finite())
            {
                let neural_us =
                    u64::try_from(neural_started.elapsed().as_micros()).unwrap_or(u64::MAX);
                HOST_COMPUTE_TELEMETRY.record_inference_sample(neural_us);
                neural_scores_opt = Some(neural_scores);
            }
        }
    }
    let has_lm = LATTICE_LM.get().is_some();
    score_rank_request_with(req, neural_scores_opt.as_deref(), has_lm, started)
}

fn score_rank_request_with(
    req: &RankRequestPayload,
    neural_scores: Option<&[f32]>,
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

    // Only emit `"cnime-host-neural"` when `model.score(...)` actually returned valid finite
    // scores. On LM fallback (`"cnime-host-lm"`), do NOT re-add `0.70 * cont_lp` because the
    // mobile client already folded local `0.70 * char_lp` into `base_score`. Plain echo emits
    // `"cnime-host-base"`.
    let model_id = if let Some(nl_scores) = neural_scores
        .filter(|s| s.len() == req.candidates.len() && s.iter().all(|v| v.is_finite()))
    {
        for ((cand, slot), &nl) in req
            .candidates
            .iter()
            .zip(scores.iter_mut())
            .zip(nl_scores.iter())
        {
            if cand.consumed_input_bytes == max_consumed {
                *slot += 1.15 * nl;
            }
        }
        "cnime-host-neural"
    } else if has_lm {
        "cnime-host-lm"
    } else {
        "cnime-host-base"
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
        model_version: "1".to_owned(),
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
    use ime_p2p_quic::{P2pClient, compute_pair_request_proof, export_pairing_ekm};

    fn make_hub_peer(
        id: [u8; 16],
        name: &str,
        pk_id: &MlDsa87Identity,
    ) -> HubPeerEntry {
        let pk = pk_id.public_key_bytes().to_vec();
        let sha = sha384_bytes(&pk).to_vec();
        HubPeerEntry {
            device_id: id,
            device_name: name.to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            online: true,
            lan_addrs: Vec::new(),
            ipv6_addrs: Vec::new(),
            stun_ipv4: None,
            infer_benchmark_ms: 10,
            on_ac_power: true,
            trusted_peer: TrustedPeer {
                device_id: id,
                device_name: name.to_owned(),
                platform: PlatformKind::Android,
                can_serve_compute: false,
                pubkey_sha384: sha,
                mldsa87_pubkey: pk,
                mdns_secret: None,
                hub_only: true,
            },
        }
    }

    #[test]
    fn hub_sync_protects_qr_peer_filters_revoked_and_evicts_replaced_hub_only_keys() {
        let self_id = MlDsa87Identity::generate().unwrap();
        let qr_id = MlDsa87Identity::generate().unwrap();
        let attacker_id = MlDsa87Identity::generate().unwrap();
        let hub_old_id = MlDsa87Identity::generate().unwrap();
        let hub_new_id = MlDsa87Identity::generate().unwrap();
        let revoked_id = MlDsa87Identity::generate().unwrap();

        let mut creds = DeviceCredentialsBlob::new_unlinked([0; 16], &self_id);
        let qr_uuid = [0x11; 16];
        let hub_uuid = [0x22; 16];
        let rev_uuid = [0x33; 16];
        let real_self_uuid = [0x99; 16];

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
        });
        let mut hub_old = make_hub_peer(hub_uuid, "Hub-Old", &hub_old_id).trusted_peer;
        hub_old.hub_only = true;
        creds.trusted_peers.push(hub_old);
        creds.record_revoked_peer(rev_uuid, &revoked_id.fingerprint_sha384());

        let mut mismatched_id_peer = make_hub_peer([0x66; 16], "Mismatch-ID", &attacker_id);
        mismatched_id_peer.trusted_peer.device_id = [0x67; 16];

        let incoming = vec![
            // Attacker tries to overwrite QR-paired device_id with attacker's pubkey -> REJECTED!
            make_hub_peer(qr_uuid, "Evil-Overwrite", &attacker_id),
            // Attacker tries to hijack QR-paired pubkey under a different device_id -> REJECTED!
            make_hub_peer([0x44; 16], "Evil-Clone", &qr_id),
            // Revoked pubkey under brand-new device_id -> REJECTED!
            make_hub_peer([0x55; 16], "Revoked-Reborn", &revoked_id),
            // Outer device_id disagrees with embedded trusted_peer.device_id -> REJECTED!
            mismatched_id_peer,
            // Legitimate Hub-only peer rotates its pubkey -> old pubkey evicted, stays hub_only=true!
            make_hub_peer(hub_uuid, "Hub-New", &hub_new_id),
        ];

        let out = merge_hub_peers_into_creds(&mut creds, real_self_uuid, &incoming, true);
        assert!(out.changed);
        assert_eq!(creds.device_id, real_self_uuid);
        assert!(out.evicted_pubkeys.contains(&hub_old_id.public_key_array()));
        assert!(!out.evicted_pubkeys.contains(&qr_id.public_key_array()));
        assert_eq!(creds.trusted_peers.len(), 2);

        let qr_after = creds.trusted_peers.iter().find(|p| p.device_id == qr_uuid).unwrap();
        assert!(!qr_after.hub_only);
        assert_eq!(qr_after.mldsa87_pubkey, qr_id.public_key_bytes());
        assert_eq!(qr_after.mdns_secret, Some(qr_secret));

        let hub_after = creds.trusted_peers.iter().find(|p| p.device_id == hub_uuid).unwrap();
        assert!(hub_after.hub_only);
        assert_eq!(hub_after.mldsa87_pubkey, hub_new_id.public_key_bytes());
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
        let bad_req = PairRequestV2 {
            device_id_hex: "11".repeat(16),
            device_name: "Attacker".to_owned(),
            platform: PlatformKind::Android,
            proof_b64: encode_proof_b64(&[0xEE; SHA384_BYTES]),
        };
        write_envelope_frame(
            &mut s,
            &SyncEnvelope {
                kind: "pair.request.v2".to_owned(),
                revision: 2,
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
        let trust_ref = Arc::clone(&bridge.ctx.as_ref().unwrap().trust_state);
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

        // Send valid PairRequestV2 from client 1 first.
        let send_valid = |conn: &P2pConnection, id: &MlDsa87Identity, hex_id: &str, name: &str| {
            let ekm = export_pairing_ekm(conn, &ticket.nonce).unwrap();
            let proof = compute_pair_request_proof(
                &ticket.nonce,
                &ekm,
                &id.fingerprint_sha384(),
                &ticket.fingerprint_sha384,
            );
            PairRequestV2 {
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
                kind: "pair.request.v2".to_owned(),
                revision: 2,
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

        // Now client 2 sends a valid PairRequestV2: must NOT overwrite ConfirmSas!
        let req2 = send_valid(&conn2, &mob2, &"bb".repeat(16), "SecondPhone");
        let (mut s2, _r2) = conn2.open_bi().await.unwrap();
        let _ = write_envelope_frame(
            &mut s2,
            &SyncEnvelope {
                kind: "pair.request.v2".to_owned(),
                revision: 2,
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
        let ack: PairAckV2 = serde_json::from_str(&ack_env.body).unwrap();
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
                relay_session_id: None,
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
                relay_session_id: None,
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
            if let Some(target) = expected_total {
                if raw.len() >= target {
                    break;
                }
            }
            if let Some(start) = chunked_body_start {
                if raw[start..].windows(5).any(|w| w == b"0\r\n\r\n") {
                    break;
                }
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
            if expected_total.is_none() && chunked_body_start.is_none() {
                if let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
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
        blob.trusted_peers.push(make_hub_peer([0x22; 16], "HubPeer", &hub_peer_id).trusted_peer);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x33; 16],
            device_name: "QrPeer".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: qr_peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: qr_peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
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
        let crdt_sync: CrdtSyncHandler = Arc::new(move |_, _| {
            crdt_cb_ref.fetch_add(1, Ordering::Relaxed);
            Ok((false, Vec::new()))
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

    #[test]
    fn hub_punch_wait_enforces_cooldown_on_empty_200_responses() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let wait_hits = Arc::new(AtomicU64::new(0));
        let wait_hits_srv = Arc::clone(&wait_hits);
        let self_uuid_str = format_uuid(&[0x01; 16]);
        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let req = read_mock_http_request(&mut stream);
                        let body = if req.contains("/api/v1/ime/punch/wait") {
                            wait_hits_srv.fetch_add(1, Ordering::Relaxed);
                            r#"{"punch_signals":[]}"#.to_owned()
                        } else if req.contains("/api/v1/ime/peers") {
                            format!(r#"{{"self_device_id":"{self_uuid_str}","peers":[]}}"#)
                        } else {
                            r#"{"punch_signals":[]}"#.to_owned()
                        };
                        write_mock_http_response(&mut stream, "200 OK", &body);
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        let store = Arc::new(InMemoryCredentialsStore::default());
        let dir = PathBuf::from("mem-punch-cooldown-test");
        let self_id = MlDsa87Identity::generate().unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &self_id);
        blob.hub_base_url = base_url;
        blob.device_token = Some([0x5C; DEVICE_TOKEN_BYTES]);
        let creds_path = dir.join(store.credentials_filename());
        store.save(&creds_path, &blob).unwrap();

        let env = P2pPlatformEnv {
            probe: Arc::new(DefaultSystemProbe::new(PlatformKind::Windows)),
            credentials: store,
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

        let started = Instant::now();
        while wait_hits.load(Ordering::Relaxed) == 0 && started.elapsed() < Duration::from_secs(2) {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(wait_hits.load(Ordering::Relaxed) >= 1, "mock /punch/wait must be hit");
        let before = wait_hits.load(Ordering::Relaxed);
        thread::sleep(Duration::from_millis(750));
        let delta = wait_hits.load(Ordering::Relaxed).saturating_sub(before);
        // With a 500ms cooldown after each instant empty 200 response, 750ms allows at most 2 polls.
        assert!(
            delta <= 2,
            "empty 200 /punch/wait must respect cooldown (expected <= 2 extra polls in 750ms, got {delta})"
        );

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
        let crdt_sync: CrdtSyncHandler = Arc::new(move |_, _| {
            if let Some(tx) = entered_slot.lock().unwrap().take() {
                let _ = tx.send(());
            }
            let _ = release_slot.lock().unwrap().recv_timeout(Duration::from_secs(5));
            if let Some(tx) = finished_slot.lock().unwrap().take() {
                let _ = tx.send(());
            }
            Ok((false, Vec::new()))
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
                handle_peer_bi_stream(s_in, r_in, srv2_pk, Some(ctx_for_stream)),
            )
            .await;
        });
        let (mut cs2, _cr2) = cli2_conn.open_bi().await.unwrap();
        write_envelope_frame(
            &mut cs2,
            &SyncEnvelope {
                kind: "sync.userdata.done.v2".to_owned(),
                revision: 2,
                body: serde_json::to_string(&UserDataSyncDoneV2 {
                    chunk_count: 0,
                    since_bucket: 0,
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
            if let Some((_, _, c)) = ctx
                .active_conns
                .lock()
                .unwrap()
                .iter()
                .find(|(_, pk, _)| pk == &mob_pk)
            {
                srv_conn = Some(c.clone());
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let srv_conn = srv_conn.expect("pinned relay connection must register in active_conns");

        ctx.disconnect_pubkey(&mob_pk);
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
    fn apply_relay_signals_enforces_sender_auth_dedup_concurrency_and_rate_limits() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let ws_paths: Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>> =
            Arc::new(Mutex::new(Vec::new()));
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
                        } else if req_line.contains("/api/v1/ime/peers") {
                            // Keep peer sync neutral (503) so background heartbeat does not evict seeded hub_only peers.
                            write_mock_http_response(
                                &mut stream,
                                "503 Service Unavailable",
                                r#"{"error":{"code":"unavailable","message":"test"}}"#,
                            );
                        } else {
                            write_mock_http_response(&mut stream, "200 OK", r#"{"punch_signals":[]}"#);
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
        let expected_auth = format!("Bearer {}", BASE64_STD.encode(token));
        let peer_a_id = MlDsa87Identity::generate().unwrap();
        let peer_b_id = MlDsa87Identity::generate().unwrap();
        let revoked_id = MlDsa87Identity::generate().unwrap();
        let peer_a_uuid = [0x11; 16];
        let peer_b_uuid = [0x22; 16];
        let revoked_uuid = [0x33; 16];
        let unknown_uuid = [0x99; 16];
        let peer_a = make_hub_peer(peer_a_uuid, "PhoneA", &peer_a_id).trusted_peer;
        let peer_b = make_hub_peer(peer_b_uuid, "PhoneB", &peer_b_id).trusted_peer;

        let (mut bridge, store, creds_path) =
            start_test_bridge_with_store("relay-limits", base_url.clone(), token, vec![peer_a, peer_b]);
        let mut blob = store.load(&creds_path).unwrap().unwrap();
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

        // 1. Unknown, revoked, and malformed session IDs are ignored before touching dedup/rate limits.
        let bad_signals = vec![
            PunchSignal {
                from_device_id: format_uuid(&unknown_uuid),
                lan_addrs: Vec::new(),
                ipv6_addrs: Vec::new(),
                stun_ipv4: String::new(),
                relay_session_id: Some(make_valid_sid(1)),
            },
            PunchSignal {
                from_device_id: format_uuid(&revoked_uuid),
                lan_addrs: Vec::new(),
                ipv6_addrs: Vec::new(),
                stun_ipv4: String::new(),
                relay_session_id: Some(make_valid_sid(2)),
            },
            PunchSignal {
                from_device_id: format_uuid(&peer_a_uuid),
                lan_addrs: Vec::new(),
                ipv6_addrs: Vec::new(),
                stun_ipv4: String::new(),
                relay_session_id: Some("short-invalid".to_owned()),
            },
        ];
        apply_relay_signals(&ctx, &bad_signals, &allowed_peers, &base_url, &token, rt.handle(), &stop_flag);
        thread::sleep(Duration::from_millis(80));
        assert_eq!(ws_paths.lock().unwrap().len(), 0);

        // 2. Duplicate sid is deduplicated; 5th concurrent session is rejected by MAX_HOST_RELAY_SESSIONS=4.
        let dup_sid = make_valid_sid(10);
        let batch: Vec<PunchSignal> = [
            (peer_a_uuid, dup_sid.clone()),
            (peer_a_uuid, dup_sid.clone()),
            (peer_a_uuid, make_valid_sid(11)),
            (peer_b_uuid, make_valid_sid(12)),
            (peer_b_uuid, make_valid_sid(13)),
            (peer_b_uuid, make_valid_sid(14)), // 5th distinct -> over concurrency cap 4
        ]
        .into_iter()
        .map(|(from, sid)| PunchSignal {
            from_device_id: format_uuid(&from),
            lan_addrs: Vec::new(),
            ipv6_addrs: Vec::new(),
            stun_ipv4: String::new(),
            relay_session_id: Some(sid),
        })
        .collect();
        apply_relay_signals(&ctx, &batch, &allowed_peers, &base_url, &token, rt.handle(), &stop_flag);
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
                assert_eq!(auth.as_deref(), Some(expected_auth.as_str()));
                assert!(origin.is_none(), "WS upgrade must not send Origin header");
            }
        }
        assert_eq!(ctx.relay_state.lock().unwrap().active.len(), MAX_HOST_RELAY_SESSIONS);
        assert_eq!(mux.active_relay_slots(), MAX_HOST_RELAY_SESSIONS);

        // 3. disconnect_pubkey cancels only peer_a's 2 relays; peer_b's 2 relays remain active.
        ctx.disconnect_pubkey(&peer_a_id.public_key_array());
        assert_eq!(ctx.relay_state.lock().unwrap().active.len(), 2);
        for _ in 0..40 {
            if mux.active_relay_slots() == 2 {
                break;
            }
            thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(mux.active_relay_slots(), 2);

        // 4. Rate limit: 4 already joined in window; send 3 more distinct sids -> only 2 more connect (total 6).
        let extra: Vec<PunchSignal> = [make_valid_sid(15), make_valid_sid(16), make_valid_sid(17)]
            .into_iter()
            .map(|sid| PunchSignal {
                from_device_id: format_uuid(&peer_b_uuid),
                lan_addrs: Vec::new(),
                ipv6_addrs: Vec::new(),
                stun_ipv4: String::new(),
                relay_session_id: Some(sid),
            })
            .collect();
        apply_relay_signals(&ctx, &extra, &allowed_peers, &base_url, &token, rt.handle(), &stop_flag);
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
        apply_relay_signals(
            &ctx,
            &[PunchSignal {
                from_device_id: format_uuid(&peer_a_uuid),
                lan_addrs: Vec::new(),
                ipv6_addrs: Vec::new(),
                stun_ipv4: String::new(),
                relay_session_id: Some(dup_sid),
            }],
            &allowed_peers,
            &base_url,
            &token,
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
    fn hub_heartbeat_and_wait_punch_both_trigger_relay_even_when_punch_window_saturated() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let hb_sid = make_valid_sid(0x21);
        let wait_sid = make_valid_sid(0x22);
        let hb_sid_srv = hb_sid.clone();
        let wait_sid_srv = wait_sid.clone();
        let peer_uuid = [0x55; 16];
        let peer_uuid_str = format_uuid(&peer_uuid);
        let ws_sids: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let ws_sids_srv = Arc::clone(&ws_sids);
        let hb_sent = Arc::new(AtomicBool::new(false));
        let hb_sent_srv = Arc::clone(&hb_sent);
        let wait_calls = Arc::new(AtomicU64::new(0));
        let wait_calls_srv = Arc::clone(&wait_calls);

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
                        } else if req_line.contains("/api/v1/ime/heartbeat") {
                            let body = if !hb_sent_srv.swap(true, Ordering::AcqRel) {
                                format!(
                                    r#"{{"punch_signals":[{{"from_device_id":"{peer_uuid_str}","relay_session_id":"{hb_sid_srv}"}}]}}"#
                                )
                            } else {
                                r#"{"punch_signals":[]}"#.to_owned()
                            };
                            write_mock_http_response(&mut stream, "200 OK", &body);
                        } else if req_line.contains("/api/v1/ime/punch/wait") {
                            let n = wait_calls_srv.fetch_add(1, Ordering::Relaxed);
                            let body = if n < MAX_PUNCH_BURSTS_PER_WINDOW as u64 {
                                // Saturate `recent_bursts` with pure STUN punch signals.
                                format!(
                                    r#"{{"punch_signals":[{{"from_device_id":"{peer_uuid_str}","lan_addrs":["192.0.2.1:41890"]}}]}}"#
                                )
                            } else if n == MAX_PUNCH_BURSTS_PER_WINDOW as u64 {
                                // Deliver duplicate hb_sid AND brand-new wait_sid while punch window is saturated.
                                format!(
                                    r#"{{"punch_signals":[{{"from_device_id":"{peer_uuid_str}","relay_session_id":"{hb_sid_srv}"}},{{"from_device_id":"{peer_uuid_str}","relay_session_id":"{wait_sid_srv}"}}]}}"#
                                )
                            } else {
                                r#"{"punch_signals":[]}"#.to_owned()
                            };
                            write_mock_http_response(&mut stream, "200 OK", &body);
                        } else if req_line.contains("/api/v1/ime/peers") {
                            // Keep peer sync neutral (503) so background heartbeat does not evict seeded hub_only peers.
                            write_mock_http_response(
                                &mut stream,
                                "503 Service Unavailable",
                                r#"{"error":{"code":"unavailable","message":"test"}}"#,
                            );
                        } else {
                            write_mock_http_response(&mut stream, "200 OK", r#"{"punch_signals":[]}"#);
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

        let peer_id = MlDsa87Identity::generate().unwrap();
        let peer = TrustedPeer {
            device_id: peer_uuid,
            device_name: "DualPathPhone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
        };
        let (mut bridge, _, _) =
            start_test_bridge_with_store("relay-dual-entry", base_url, [0x61; DEVICE_TOKEN_BYTES], vec![peer]);

        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(10) {
            let sids = ws_sids.lock().unwrap();
            if sids.contains(&hb_sid) && sids.contains(&wait_sid) {
                break;
            }
            drop(sids);
            thread::sleep(Duration::from_millis(25));
        }
        // Allow a short window to verify duplicate hb_sid from wait_punch does not double-connect.
        thread::sleep(Duration::from_millis(120));
        let sids = ws_sids.lock().unwrap().clone();
        assert_eq!(
            sids.iter().filter(|s| s.as_str() == hb_sid).count(),
            1,
            "heartbeat relay_session_id must connect exactly once across both workers, got {sids:?}"
        );
        assert_eq!(
            sids.iter().filter(|s| s.as_str() == wait_sid).count(),
            1,
            "wait_punch relay_session_id must connect even when recent_bursts is saturated, got {sids:?}"
        );

        bridge.stop();
        done.store(true, Ordering::Release);
        let _ = srv.join();
    }

    #[test]
    fn relay_ws_401_revokes_token_and_allows_relink_while_other_statuses_preserve_token() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let done = Arc::new(AtomicBool::new(false));
        let done_srv = Arc::clone(&done);
        let next_status = Arc::new(Mutex::new("403 Forbidden".to_owned()));
        let next_status_srv = Arc::clone(&next_status);
        let relay_hits = Arc::new(AtomicU64::new(0));
        let relay_hits_srv = Arc::clone(&relay_hits);

        let srv = thread::spawn(move || {
            listener.set_nonblocking(true).unwrap();
            let mut ws_threads = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let raw = read_mock_http_request(&mut stream);
                        let (req_line, headers) = parse_mock_request_line_and_headers(&raw);
                        if req_line.contains("/api/v1/ime/relay?session=") {
                            relay_hits_srv.fetch_add(1, Ordering::Relaxed);
                            let status = next_status_srv.lock().unwrap().clone();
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
                                    r#"{"error":{"code":"err","message":"rejected"}}"#,
                                );
                            }
                        } else if req_line.contains("/api/v1/ime/peers") {
                            // Keep peer sync neutral (503) so background heartbeat does not evict seeded hub_only peers.
                            write_mock_http_response(
                                &mut stream,
                                "503 Service Unavailable",
                                r#"{"error":{"code":"unavailable","message":"test"}}"#,
                            );
                        } else {
                            write_mock_http_response(&mut stream, "200 OK", r#"{"punch_signals":[]}"#);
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
        let hub_peer_id = MlDsa87Identity::generate().unwrap();
        let qr_peer_id = MlDsa87Identity::generate().unwrap();
        let hub_uuid = [0x44; 16];
        let qr_uuid = [0x45; 16];
        let hub_peer = make_hub_peer(hub_uuid, "HubPhone", &hub_peer_id).trusted_peer;
        let qr_peer = TrustedPeer {
            device_id: qr_uuid,
            device_name: "QrPhone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: qr_peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: qr_peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
        };
        let (mut bridge, store, creds_path) =
            start_test_bridge_with_store("relay-status", base_url.clone(), token1, vec![hub_peer, qr_peer.clone()]);
        let ctx = bridge.ctx.as_ref().unwrap().clone();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let stop_flag = Arc::new(AtomicBool::new(false));
        let allowed_peers = allowed_relay_peers(&store.load(&creds_path).unwrap().unwrap());

        // Non-401 statuses must NEVER revoke device_token or evict hub_only peers.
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
            *next_status.lock().unwrap() = status.to_owned();
            let before_hits = relay_hits.load(Ordering::Relaxed);
            apply_relay_signals(
                &ctx,
                &[PunchSignal {
                    from_device_id: format_uuid(&hub_uuid),
                    lan_addrs: Vec::new(),
                    ipv6_addrs: Vec::new(),
                    stun_ipv4: String::new(),
                    relay_session_id: Some(make_valid_sid(0x40 + idx as u8)),
                }],
                &allowed_peers,
                &base_url,
                &token1,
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

        // 401 MUST revoke device_token, evict hub_only peer, preserve QR peer, and bump relay_epoch.
        let epoch_before = *ctx.relay_epoch_tx.borrow();
        *next_status.lock().unwrap() = "401 Unauthorized".to_owned();
        apply_relay_signals(
            &ctx,
            &[PunchSignal {
                from_device_id: format_uuid(&hub_uuid),
                lan_addrs: Vec::new(),
                ipv6_addrs: Vec::new(),
                stun_ipv4: String::new(),
                relay_session_id: Some(make_valid_sid(0x50)),
            }],
            &allowed_peers,
            &base_url,
            &token1,
            rt.handle(),
            &stop_flag,
        );
        let mut revoked = false;
        for _ in 0..40 {
            let cur = store.load(&creds_path).unwrap().unwrap();
            if cur.device_token.is_none() {
                assert_eq!(cur.trusted_peers.len(), 1);
                assert_eq!(cur.trusted_peers[0].device_id, qr_uuid);
                revoked = true;
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(revoked, "HTTP 401 from relay WS must revoke Hub token and hub_only peers");
        assert_ne!(*ctx.relay_epoch_tx.borrow(), epoch_before);

        // Re-linking a new token must still allow new Tier-4 relays without restarting bridge.
        // Clear the 10s test rate window because the 5 non-401 probes + 1 401 probe already hit 6/6.
        ctx.relay_state.lock().unwrap().recent_joins.clear();
        let token2 = [0x88; DEVICE_TOKEN_BYTES];
        let mut relinked = store.load(&creds_path).unwrap().unwrap();
        relinked.device_token = Some(token2);
        store.save(&creds_path, &relinked).unwrap();
        let qr_allowed = allowed_relay_peers(&relinked);
        *next_status.lock().unwrap() = "101".to_owned();
        let before_relink_hits = relay_hits.load(Ordering::Relaxed);
        apply_relay_signals(
            &ctx,
            &[PunchSignal {
                from_device_id: format_uuid(&qr_uuid),
                lan_addrs: Vec::new(),
                ipv6_addrs: Vec::new(),
                stun_ipv4: String::new(),
                relay_session_id: Some(make_valid_sid(0x60)),
            }],
            &qr_allowed,
            &base_url,
            &token2,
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
        assert!(relink_connected, "re-linked Hub token must be able to establish new relays");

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
            if thread::current().id() == self.target_thread {
                if let Some(cb) = self.on_load.lock().unwrap().take() {
                    cb();
                }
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
    fn apply_relay_signals_aborts_when_epoch_advances_during_token_check() {
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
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
        let self_id = MlDsa87Identity::generate().unwrap();
        let peer_id = MlDsa87Identity::generate().unwrap();
        let peer_uuid = [0x77; 16];
        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &self_id);
        blob.hub_base_url = base_url.clone();
        blob.device_token = Some(token);
        blob.trusted_peers.push(TrustedPeer {
            device_id: peer_uuid,
            device_name: "ToctouPhone".to_owned(),
            platform: PlatformKind::Android,
            can_serve_compute: false,
            pubkey_sha384: peer_id.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: peer_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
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

        // Simulate concurrent `unlink_hub_account` / `cancel_all_relays` advancing the epoch
        // right inside `has_matching_hub_token` (after `start_epoch` is read, while token check
        // still observes the old token and returns true).
        let ctx_bump = ctx.clone();
        *store.on_load.lock().unwrap() = Some(Box::new(move || {
            ctx_bump.cancel_all_relays();
        }));
        let epoch_before = *ctx.relay_epoch_tx.borrow();

        apply_relay_signals(
            &ctx,
            &[PunchSignal {
                from_device_id: format_uuid(&peer_uuid),
                lan_addrs: Vec::new(),
                ipv6_addrs: Vec::new(),
                stun_ipv4: String::new(),
                relay_session_id: Some(make_valid_sid(0x70)),
            }],
            &allowed_peers,
            &base_url,
            &token,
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
                .push((10_000 + i as u64, mob_pk, acc.conn));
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
                peer_pubkey: mob_pk,
                virtual_addr: Some(ov_remote),
                cancel_tx: ov_cancel_tx,
            },
        );
        let ov_srv_conn = overflow_acc.conn.clone();
        handle_peer_connection(overflow_acc.conn, mob_pk, Some(ctx.clone())).await;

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
            sa.close();
            ca.close();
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
                peer_pubkey: mob_pk,
                virtual_addr: Some(mid_remote),
                cancel_tx: mid_cancel_tx,
            },
        );
        let mid_task = tokio::spawn(handle_peer_connection(mid_acc.conn, mob_pk, Some(ctx.clone())));
        for _ in 0..40 {
            if !ctx.active_conns.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        ctx.trust_state.lock().unwrap().pinned_pubkeys.clear();
        let frame = Frame::new(MessageKind::RankRequest, vec![0_u8; 4], 1, 1, 1, 1).unwrap();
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
            normalized_pinyin: "xi huan shen se diao".to_owned(),
            left_context: String::new(),
            candidates: vec![
                RankCandidatePayload {
                    stable_id: 1,
                    text: "喜欢深色调".to_owned(),
                    base_score: 0.0,
                    base_rank: 0,
                    consumed_input_bytes: 16,
                },
                RankCandidatePayload {
                    stable_id: 2,
                    text: "喜欢神色调".to_owned(),
                    base_score: -1.0,
                    base_rank: 1,
                    consumed_input_bytes: 16,
                },
            ],
        };

        // 1) Genuine neural scores -> "cnime-host-neural" with exact +1.15 * nl.
        let neural_resp =
            score_rank_request_with(&req, Some(&[-12.0, -20.0]), true, Instant::now());
        assert_eq!(neural_resp.model_id, "cnime-host-neural");
        assert!((neural_resp.scores[0].score - (0.0 + 1.15 * -12.0)).abs() < 1e-4);
        assert!((neural_resp.scores[1].score - (-1.0 + 1.15 * -20.0)).abs() < 1e-4);

        // 2) Non-finite or mismatched neural output falls back cleanly without claiming neural.
        let bad_nl = score_rank_request_with(&req, Some(&[f32::NAN, -10.0]), true, Instant::now());
        assert_eq!(bad_nl.model_id, "cnime-host-lm");
        assert!((bad_nl.scores[0].score - 0.0).abs() < 1e-6);
        assert!((bad_nl.scores[1].score - -1.0).abs() < 1e-6);

        // 3) LM fallback preserves base_score without double-counting 0.70 * cont_lp.
        let lm_resp = score_rank_request_with(&req, None, true, Instant::now());
        assert_eq!(lm_resp.model_id, "cnime-host-lm");
        assert!((lm_resp.scores[0].score - 0.0).abs() < 1e-6);
        assert!((lm_resp.scores[1].score - -1.0).abs() < 1e-6);

        // 4) No neural & no LM -> "cnime-host-base".
        let base_resp = score_rank_request_with(&req, None, false, Instant::now());
        assert_eq!(base_resp.model_id, "cnime-host-base");
        assert!((base_resp.scores[0].score - 0.0).abs() < 1e-6);
        assert!((base_resp.scores[1].score - -1.0).abs() < 1e-6);
    }
}

