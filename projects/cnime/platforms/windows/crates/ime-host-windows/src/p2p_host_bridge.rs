use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use ime_ipc_protocol::{
    DecodeCandidatePayload, DecodeResolutionKind, DecodeResponsePayload, DecodeStatus, Frame,
    MAX_DECODE_CANDIDATE_CHARS, MAX_DECODE_CANDIDATE_UTF8_BYTES, MAX_DECODE_CANDIDATES,
    MAX_DECODE_PINYIN_BYTES, MessageKind, NextWordRequestPayload, RankRequestPayload,
    RankResponsePayload, RankScorePayload,
};
use ime_lexicon::stable_candidate_id;
use ime_lua::{
    LuaCandidate, LuaInputContext, LuaRuleEngine, set_local_utc_offset_minutes,
    validate_syntax as validate_lua_syntax,
};
use ime_p2p_quic::{
    AcceptedPeer, CLIPBOARD_ACK_KIND, CLIPBOARD_DISABLED_KIND, CLIPBOARD_EMPTY_KIND,
    CLIPBOARD_LATEST_KIND, CLIPBOARD_SYNC_KIND, ClipboardSyncAckV1, ClipboardSyncItemV1,
    ClipboardSyncLatestReqV1, DEFAULT_STUN_PROBE_HOST, HubClient, HubLinkPollResult,
    HubLinkSession, MAX_CLIPBOARD_ENVELOPE_BYTES, MAX_PAIRING_ENVELOPE_BYTES,
    MAX_PROBE_ENVELOPE_BYTES, MDNS_ROTATION_SECS, MDNS_SECRET_BYTES, MDNS_SERVICE_TYPE,
    MLDSA87_PUBKEY_BYTES, MlDsa87Identity, PAIRING_NONCE_BYTES, PROBE_PING_KIND, PROBE_PONG_KIND,
    P2pConnection, P2pServer, P2pStunMuxHandle, PairAckV2, PairRequestV2, PairingWindow, PeerAuth,
    PlatformKind, ProbePingV1, ProbePongV1, PunchSignal, QrPairingTicket, SHA384_BYTES,
    ServerTrustState, SyncEnvelope, TrustPolicy, TrustedPeer, compute_mdns_tag16_from_secret,
    compute_pair_ack_proof, decode_proof_b64, derive_sas_code, encode_mdns_secret_b64,
    encode_proof_b64, export_pairing_ekm, format_sas_grouped, format_uuid, generate_mdns_secret,
    read_envelope_frame, recv_cnip_datagram, sanitize_device_name, send_cnip_datagram,
    sha384_bytes, verify_pair_request_proof, write_envelope_frame,
    write_envelope_frame_with_limit,
};
use serde::{Deserialize, Serialize};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

const TIME_ZONE_ID_STANDARD: u32 = 1;
const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
const PAIRING_REQUEST_READ_TIMEOUT: Duration = Duration::from_secs(5);
const PAIRING_CONFIRM_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_SYNC_ENVELOPE_BYTES: usize = 4 * 1024 * 1024;
const MAX_SYNC_CHUNKS_RECV: usize = 2_048;
const MAX_LUA_PROPOSAL_BYTES: usize = 64 * 1024;
const BI_STREAM_TIMEOUT: Duration = Duration::from_secs(15);
static NEXT_PAIRING_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
static LUA_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub type CrdtSyncHandler =
    Arc<dyn Fn(&[Vec<u8>], u32) -> io::Result<(bool, Vec<Vec<u8>>)> + Send + Sync>;
pub type LuaApplyHandler = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;
pub type NodeIdChangeHandler = Arc<dyn Fn([u8; 8]) + Send + Sync>;

use crate::clipboard_watcher::{ClipboardSyncState, ClipboardWatcherHandle};
use crate::p2p_credentials_store::{fill_random, load_credentials, load_or_init_credentials, save_credentials};

/// Live host compute telemetry reported via `imehub` heartbeat and `probe.ping.v1` replies.
/// Stores EMA inference latency in tenths of milliseconds (`ms * 10`) to avoid rounding drift.
pub(crate) struct HostComputeTelemetry {
    infer_ms_x10: AtomicU32,
    has_neural: AtomicBool,
}

impl HostComputeTelemetry {
    pub(crate) const fn new() -> Self {
        Self {
            infer_ms_x10: AtomicU32::new(40),
            has_neural: AtomicBool::new(false),
        }
    }

    pub(crate) fn set_benchmark(&self, median_ms: u32, has_neural: bool) {
        let clamped_ms = median_ms.clamp(1, 200);
        self.infer_ms_x10
            .store(clamped_ms.saturating_mul(10), Ordering::Release);
        self.has_neural.store(has_neural, Ordering::Release);
    }

    /// Updates inference latency using EMA: `new = 0.8 * old + 0.2 * sample_ms`, clamped to `1..=200 ms`.
    pub(crate) fn record_inference_sample(&self, elapsed_us: u64) {
        let sample_x10 = u32::try_from((elapsed_us / 100).clamp(10, 2_000)).unwrap_or(2_000);
        let mut prev = self.infer_ms_x10.load(Ordering::Acquire);
        loop {
            let next = ((u64::from(prev) * 8 + u64::from(sample_x10) * 2 + 5) / 10)
                .clamp(10, 2_000) as u32;
            match self.infer_ms_x10.compare_exchange_weak(
                prev,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => prev = actual,
            }
        }
    }

    pub(crate) fn has_neural_active(&self) -> bool {
        let loaded = self.has_neural.load(Ordering::Acquire) || crate::PRIMARY_NEURAL.get().is_some();
        if !loaded {
            return false;
        }
        crate::PRIMARY_NEURAL_FORCED.load(Ordering::Relaxed)
            || !ime_preferences_windows::active()
            || ime_preferences_windows::current()
                .preferences
                .general
                .enhanced_model
    }

    pub(crate) fn infer_benchmark_ms(&self) -> u32 {
        if !self.has_neural_active() {
            return 1;
        }
        ((self.infer_ms_x10.load(Ordering::Acquire) + 5) / 10).clamp(1, 200)
    }
}

pub(crate) static HOST_COMPUTE_TELEMETRY: HostComputeTelemetry = HostComputeTelemetry::new();

/// Queries Win32 `GetSystemPowerStatus` for real AC vs battery power state.
/// Returns `false` only when explicitly running on battery (`ACLineStatus == 0`); desktop / unknown
/// (`1` or `255`) returns `true`.
pub(crate) fn query_windows_on_ac_power() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is a valid mutable `SYSTEM_POWER_STATUS` struct.
    if unsafe { GetSystemPowerStatus(&mut status) }.is_ok() {
        status.ACLineStatus != 0
    } else {
        true
    }
}

/// Runs a 3-warmup + 5-timed ORT benchmark on a background thread after `PRIMARY_NEURAL` loads
/// so heartbeat and `probe.ping.v1` advertise real host inference latency.
pub(crate) fn spawn_primary_neural_benchmark() {
    HOST_COMPUTE_TELEMETRY.has_neural.store(true, Ordering::Release);
    let _ = thread::Builder::new()
        .name("cnime-neural-bench".to_owned())
        .spawn(|| {
            let Some(neural_mtx) = crate::PRIMARY_NEURAL.get() else {
                return;
            };
            const BENCH_CTX: &str = "今天天气真不错我们一起去";
            const BENCH_CANDS: [&str; 4] = ["公园", "吃饭", "看电影", "散步"];
            let mut samples_ms = Vec::with_capacity(5);
            for round in 0..8 {
                let started = Instant::now();
                let ok = neural_mtx.lock().ok().and_then(|mut model| {
                    model
                        .score(
                            BENCH_CTX,
                            &BENCH_CANDS,
                            ime_model_ort::MAX_NEURAL_CONTEXT_TOKENS,
                        )
                        .ok()
                });
                if ok.is_none() {
                    return;
                }
                if round >= 3 {
                    let ms = u32::try_from(started.elapsed().as_millis()).unwrap_or(200);
                    samples_ms.push(ms.clamp(1, 200));
                }
            }
            if !samples_ms.is_empty() {
                samples_ms.sort_unstable();
                let median = samples_ms[samples_ms.len() / 2];
                HOST_COMPUTE_TELEMETRY.set_benchmark(median, true);
            }
        });
}

/// Initializes `ime-lua` process-wide local UTC offset from Windows timezone configuration.
pub fn init_windows_local_timezone_offset() {
    let mut tzi = TIME_ZONE_INFORMATION::default();
    // SAFETY: `tzi` is a valid mutable `TIME_ZONE_INFORMATION` struct.
    let rc = unsafe { GetTimeZoneInformation(&mut tzi) };
    let extra_bias = if rc == TIME_ZONE_ID_DAYLIGHT {
        tzi.DaylightBias
    } else if rc == TIME_ZONE_ID_STANDARD {
        tzi.StandardBias
    } else {
        0
    };
    // Win32 Bias satisfies UTC = local_time + Bias => offset = -(Bias + extra_bias).
    let utc_offset_minutes = -tzi.Bias.saturating_add(extra_bias);
    set_local_utc_offset_minutes(utc_offset_minutes);
}

/// Optional host-side Lua rule extension loaded from `<config_dir>/rules.lua`.
pub struct HostLuaExtension {
    engine: Mutex<LuaRuleEngine>,
}

impl HostLuaExtension {
    pub fn load_if_present(dir: &Path) -> Option<Arc<Self>> {
        let path = dir.join("rules.lua");
        if !path.is_file() {
            return None;
        }
        let script = fs::read_to_string(&path).ok()?;
        let engine = LuaRuleEngine::new(&script, 50_000).ok()?;
        Some(Arc::new(Self {
            engine: Mutex::new(engine),
        }))
    }

    pub fn from_script(script: &str) -> Result<Arc<Self>, String> {
        let engine = LuaRuleEngine::new(script, 50_000).map_err(|e| e.to_string())?;
        Ok(Arc::new(Self {
            engine: Mutex::new(engine),
        }))
    }

    pub fn apply_to_decode_response(
        &self,
        raw_pinyin: &str,
        left_context: &str,
        resp: &mut DecodeResponsePayload,
    ) {
        if resp.status == DecodeStatus::GenerationUnavailable {
            return;
        }
        let Ok(guard) = self.engine.lock() else {
            return;
        };
        let input: Vec<LuaCandidate> = resp
            .candidates
            .iter()
            .map(|c| LuaCandidate {
                text: c.text.clone(),
                annotation: None,
                tag: None,
                pin: false,
            })
            .collect();
        let ctx = LuaInputContext::now(raw_pinyin, left_context);
        let Ok(out) = guard.apply_on_candidates(&ctx, input) else {
            return;
        };
        if out.is_empty() {
            return;
        }

        let upgrading_from_empty = resp.status == DecodeStatus::NoCandidates;
        let max_consumed = if upgrading_from_empty {
            u16::try_from(raw_pinyin.len().min(MAX_DECODE_PINYIN_BYTES))
                .unwrap_or(1)
                .max(1)
        } else {
            resp.consumed_input_bytes
                .clamp(1, MAX_DECODE_PINYIN_BYTES as u16)
        };

        let existing = resp.candidates.clone();
        let mut merged = Vec::with_capacity(out.len().min(MAX_DECODE_CANDIDATES));
        let mut seen_texts: HashSet<String> = HashSet::new();
        let mut seen_ids: HashSet<u64> = HashSet::new();

        for item in out {
            if merged.len() >= MAX_DECODE_CANDIDATES {
                break;
            }
            if item.text.is_empty()
                || item.text.chars().count() > MAX_DECODE_CANDIDATE_CHARS
                || item.text.len() > MAX_DECODE_CANDIDATE_UTF8_BYTES
                || !seen_texts.insert(item.text.clone())
            {
                continue;
            }
            if let Some(found) = existing.iter().find(|c| c.text == item.text) {
                let mut cand = found.clone();
                cand.consumed_input_bytes = cand.consumed_input_bytes.clamp(1, max_consumed);
                if cand.stable_id == 0 || !seen_ids.insert(cand.stable_id) {
                    let mut id = cand.stable_id.max(1);
                    while !seen_ids.insert(id) {
                        id = id.wrapping_add(1).max(1);
                    }
                    cand.stable_id = id;
                }
                merged.push(cand);
            } else {
                let mut id = stable_candidate_id(&item.text, raw_pinyin).max(1);
                while !seen_ids.insert(id) {
                    id = id.wrapping_add(1).max(1);
                }
                merged.push(DecodeCandidatePayload {
                    stable_id: id,
                    text: item.text,
                    score: 0.0,
                    base_rank: 0,
                    consumed_input_bytes: max_consumed,
                });
            }
        }
        if merged.is_empty() {
            return;
        }
        for (rank, cand) in merged.iter_mut().enumerate() {
            cand.base_rank = rank as u8;
        }

        let changed = merged.len() != existing.len()
            || merged
                .iter()
                .zip(&existing)
                .any(|(a, b)| a.stable_id != b.stable_id || a.text != b.text);
        if upgrading_from_empty {
            resp.status = DecodeStatus::Ready;
            resp.resolution = DecodeResolutionKind::Exact;
            resp.consumed_input_bytes = max_consumed;
            resp.rerank_preview = None;
        } else if changed {
            // Clear stale rerank_preview so primary_ranks indices stay valid under IPC encoding.
            resp.rerank_preview = None;
        }
        resp.candidates = merged;
    }
}

/// Default UDP port for Windows P2P phone collaboration (falls back to an ephemeral port if taken).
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
    Starting,
    Waiting {
        session: HubLinkSession,
        hub_base_url: String,
    },
    Linked,
    Expired,
    Error(String),
}

#[derive(Clone)]
struct HostBridgeContext {
    dir: PathBuf,
    creds_path: PathBuf,
    creds_lock: Arc<Mutex<()>>,
    pc_device_id: Arc<Mutex<[u8; 16]>>,
    pc_device_name: String,
    pc_fp48: [u8; SHA384_BYTES],
    mdns_secret: [u8; MDNS_SECRET_BYTES],
    trust_state: Arc<Mutex<ServerTrustState>>,
    pairing_ui: Arc<Mutex<PairingUiRuntime>>,
    hub_runtime: Arc<Mutex<HubRuntimeSnapshot>>,
    pending_lua: Arc<Mutex<Option<PendingLuaView>>>,
    crdt_sync: Option<CrdtSyncHandler>,
    lua_apply: Option<LuaApplyHandler>,
    wake_hub: Arc<(Mutex<bool>, Condvar)>,
    clipboard_state: Arc<ClipboardSyncState>,
    clipboard_tx: tokio::sync::broadcast::Sender<ClipboardSyncItemV1>,
}

/// Runs the Windows Host PQC QUIC server (`ML-DSA-87 + ML-KEM-1024 + AES-256-GCM`) to answer
/// mobile `RankRequest` frames using the host's neural/hybrid language models.
pub struct P2pHostBridge {
    listen_addr: SocketAddr,
    is_dual_stack: bool,
    fingerprint_short: String,
    pairing_uri: String,
    ctx: Option<HostBridgeContext>,
    clipboard_watcher: Mutex<Option<ClipboardWatcherHandle>>,
    stop_flag: Arc<AtomicBool>,
    stop_tx: Option<tokio::sync::watch::Sender<bool>>,
    join: Option<JoinHandle<()>>,
}

impl P2pHostBridge {
    pub fn start_from_dir(dir: &Path, bind_addr: SocketAddr) -> io::Result<Self> {
        Self::start_from_dir_with_hooks(dir, bind_addr, None, None)
    }

    pub fn start_from_dir_with_hooks(
        dir: &Path,
        bind_addr: SocketAddr,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
    ) -> io::Result<Self> {
        Self::start_from_dir_full(
            dir,
            bind_addr,
            Arc::new(Mutex::new(())),
            crdt_sync,
            lua_apply,
            None,
        )
    }

    fn start_from_dir_full(
        dir: &Path,
        bind_addr: SocketAddr,
        creds_lock: Arc<Mutex<()>>,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
        on_node_id: Option<NodeIdChangeHandler>,
    ) -> io::Result<Self> {
        let creds_path = dir.join("p2p-credentials.dpapi");
        let blob = {
            let _g = creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let mut b = load_or_init_credentials(&creds_path)?;
            if b.mdns_secret.is_none() {
                if let Ok(sec) = generate_mdns_secret() {
                    b.mdns_secret = Some(sec);
                    let _ = save_credentials(&creds_path, &b);
                }
            }
            b
        };
        if let Some(ref cb) = on_node_id {
            cb(ime_user_data::derive_node_id(&blob.device_id));
        }
        let identity =
            MlDsa87Identity::from_seed(blob.mldsa87_seed).map_err(|e| io::Error::other(e.to_string()))?;
        let mdns_secret = blob
            .mdns_secret
            .unwrap_or_else(|| generate_mdns_secret().unwrap_or([0xA5; MDNS_SECRET_BYTES]));
        let mut trusted_keys = Vec::with_capacity(blob.trusted_peers.len());
        for peer in &blob.trusted_peers {
            if peer.validate().is_ok() {
                if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(peer.mldsa87_pubkey.as_slice()) {
                    trusted_keys.push(pk);
                }
            }
        }
        let trust_state = Arc::new(Mutex::new(ServerTrustState {
            pinned_pubkeys: trusted_keys,
            active_pairing: None,
        }));
        let pc_device_name = std::env::var("COMPUTERNAME")
            .ok()
            .and_then(|raw| sanitize_device_name(&raw).ok())
            .unwrap_or_else(|| "Windows-PC".to_owned());
        let ctx = HostBridgeContext {
            dir: dir.to_path_buf(),
            creds_path,
            creds_lock,
            pc_device_id: Arc::new(Mutex::new(blob.device_id)),
            pc_device_name,
            pc_fp48: identity.fingerprint_sha384(),
            mdns_secret,
            trust_state: Arc::clone(&trust_state),
            pairing_ui: Arc::new(Mutex::new(PairingUiRuntime::default())),
            hub_runtime: Arc::new(Mutex::new(HubRuntimeSnapshot::default())),
            pending_lua: Arc::new(Mutex::new(None)),
            crdt_sync,
            lua_apply,
            wake_hub: Arc::new((Mutex::new(false), Condvar::new())),
            clipboard_state: Arc::new(ClipboardSyncState::new(false)),
            clipboard_tx: tokio::sync::broadcast::channel(16).0,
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
        let mdns_secret = ctx
            .as_ref()
            .map(|c| c.mdns_secret)
            .unwrap_or_else(|| generate_mdns_secret().unwrap_or([0x5A; MDNS_SECRET_BYTES]));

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
                    let _ = ready_tx.send(Ok((addr, is_dual_stack)));

                    // Hold the shared STUN mux inside an Option cleared immediately on shutdown so
                    // detached Hub worker threads NEVER pin UDP port 41890 after `stop()`.
                    let stun_mux_slot: Arc<Mutex<Option<P2pStunMuxHandle>>> =
                        Arc::new(Mutex::new(Some(server.stun_mux().clone())));
                    let rt_handle = tokio::runtime::Handle::current();
                    if let Some(hub_ctx) = loop_ctx.clone() {
                        spawn_hub_workers(
                            hub_ctx,
                            addr,
                            is_dual_stack,
                            Arc::clone(&stun_mux_slot),
                            rt_handle,
                            stop_flag_rt,
                        );
                    }

                    let mdns_advertiser = if enable_mdns {
                        MdnsAdvertiser::start(addr, is_dual_stack, mdns_secret)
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
                    // Drop every UDP socket handle before closing the server so the OS frees the port at once.
                    {
                        let mut slot = stun_mux_slot.lock().unwrap_or_else(PoisonError::into_inner);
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
                match ClipboardWatcherHandle::start(
                    Arc::clone(&ctx.clipboard_state),
                    device_id_hex,
                    ctx.pc_device_name.clone(),
                    Arc::new(move |item| {
                        let _ = tx.send(item);
                    }),
                ) {
                    Ok(handle) => *slot = Some(handle),
                    Err(err) => {
                        eprintln!("clipboard watcher failed to start: {err}");
                        ctx.clipboard_state.set_enabled(false);
                    }
                }
            }
        } else {
            // Drops the handle synchronously (RemoveClipboardFormatListener + zeroize recent).
            slot.take();
        }
    }

    #[cfg(test)]
    pub(crate) fn simulate_local_clipboard_for_test(&self, text: &str) {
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
        if let Ok(item) = ClipboardSyncItemV1::new(
            format!("test-pc-{now_ms}"),
            dev_id,
            ctx.pc_device_name.clone(),
            now_ms,
            text.to_owned(),
        ) {
            ctx.clipboard_state.record_local_item(item.clone());
            let _ = ctx.clipboard_tx.send(item);
        }
    }

    pub fn begin_pairing_window(&self, ttl: Duration) -> io::Result<PairingTicketView> {
        let Some(ctx) = &self.ctx else {
            return Err(io::Error::other("bridge has no dynamic pairing context"));
        };
        let mut nonce = [0_u8; PAIRING_NONCE_BYTES];
        fill_random(&mut nonce)?;
        let now = Instant::now();
        let expires_at = now + ttl;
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
            } => {
                if *expires_at <= now {
                    let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
                    trust.active_pairing = None;
                    let reason = "配对二维码已过期（120 秒），请刷新重试。".to_owned();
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
            let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
            trust.pinned_pubkeys.retain(|k| k != &pk);
        }
    }

    pub fn stop(&mut self) {
        if let Ok(mut slot) = self.clipboard_watcher.lock() {
            slot.take();
        }
        self.stop_flag.store(true, Ordering::Release);
        if let Some(ctx) = &self.ctx {
            ctx.clipboard_state.set_enabled(false);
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
    }

    fn hub_account_status(&self) -> io::Result<HubAccountStatusView> {
        let Some(ctx) = &self.ctx else {
            return Err(io::Error::other("bridge has no dynamic hub context"));
        };
        let blob = {
            let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            load_or_init_credentials(&ctx.creds_path)?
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
        // Compile/apply in sandbox FIRST; write `rules.lua` atomically ONLY after apply succeeds.
        if let Some(ref apply) = ctx.lua_apply {
            apply(&proposal.script).map_err(io::Error::other)?;
        } else {
            HostLuaExtension::from_script(&proposal.script).map_err(io::Error::other)?;
        }
        let rules_path = ctx.dir.join("rules.lua");
        write_text_atomic(&rules_path, proposal.script.as_bytes())?;
        Ok(true)
    }

    fn update_device_id(&self, new_id: [u8; 16]) {
        if let Some(ctx) = &self.ctx {
            *ctx.pc_device_id
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = new_id;
        }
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
            if let Ok(blob) = {
                let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
                load_or_init_credentials(&ctx.creds_path)
            } {
                *ctx.pc_device_id
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = blob.device_id;
                let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
                for peer in &blob.trusted_peers {
                    if peer.validate().is_ok() {
                        if let Ok(pk) =
                            <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(peer.mldsa87_pubkey.as_slice())
                        {
                            if !trust.pinned_pubkeys.iter().any(|k| k == &pk) {
                                trust.pinned_pubkeys.push(pk);
                            }
                        }
                    }
                }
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
        let mut f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if path.exists() {
        let _ = fs::remove_file(path);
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
    mdns_secret: [u8; MDNS_SECRET_BYTES],
    state: Mutex<(u64, Option<String>)>,
}

impl MdnsAdvertiser {
    fn start(
        listen_addr: SocketAddr,
        is_dual_stack: bool,
        mdns_secret: [u8; MDNS_SECRET_BYTES],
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

    fn refresh_if_slot_changed(&self) {
        let unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let slot = unix_secs / MDNS_ROTATION_SECS;
        let prev_fullname = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if st.0 == slot {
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
        // Rotate BOTH instance name and host name on every 15-minute slot to prevent passive tracking.
        let instance_name = format!("cnime-{}", encode_hex(&rand_bytes));
        let host_name = format!("{instance_name}.local.");
        let tag16 = compute_mdns_tag16_from_secret(&self.mdns_secret, unix_secs);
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
    creds_lock: Arc<Mutex<()>>,
    crdt_sync: Option<CrdtSyncHandler>,
    lua_apply: Option<LuaApplyHandler>,
    on_node_id: Option<NodeIdChangeHandler>,
    hub_link_state: Arc<Mutex<HubLinkUiState>>,
    hub_poll_in_flight: Arc<AtomicBool>,
    clipboard_sync: AtomicBool,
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
    pub fn new(directory: PathBuf, bind_addr: SocketAddr) -> Self {
        Self::new_with_hooks(directory, bind_addr, None, None)
    }

    #[must_use]
    pub fn new_with_hooks(
        directory: PathBuf,
        bind_addr: SocketAddr,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
    ) -> Self {
        Self::new_with_all_hooks(directory, bind_addr, crdt_sync, lua_apply, None)
    }

    #[must_use]
    pub fn new_with_all_hooks(
        directory: PathBuf,
        bind_addr: SocketAddr,
        crdt_sync: Option<CrdtSyncHandler>,
        lua_apply: Option<LuaApplyHandler>,
        on_node_id: Option<NodeIdChangeHandler>,
    ) -> Self {
        Self {
            directory,
            bind_addr,
            creds_lock: Arc::new(Mutex::new(())),
            crdt_sync,
            lua_apply,
            on_node_id,
            hub_link_state: Arc::new(Mutex::new(HubLinkUiState::Idle)),
            hub_poll_in_flight: Arc::new(AtomicBool::new(false)),
            clipboard_sync: AtomicBool::new(false),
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
            *state = match P2pHostBridge::start_from_dir_full(
                &self.directory,
                self.bind_addr,
                Arc::clone(&self.creds_lock),
                self.crdt_sync.clone(),
                self.lua_apply.clone(),
                self.on_node_id.clone(),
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
    pub fn listen_addr(&self) -> Option<SocketAddr> {
        match &*self.state.lock().unwrap_or_else(PoisonError::into_inner) {
            SwitchState::On(bridge) => Some(bridge.listen_addr()),
            _ => None,
        }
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
        *state = match P2pHostBridge::start_from_dir_full(
            &self.directory,
            self.bind_addr,
            Arc::clone(&self.creds_lock),
            self.crdt_sync.clone(),
            self.lua_apply.clone(),
            self.on_node_id.clone(),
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
        let path = self.directory.join("p2p-credentials.dpapi");
        let maybe_blob = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            load_credentials(&path)?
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
        let path = self.directory.join("p2p-credentials.dpapi");
        let removed_pubkeys = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(mut blob) = load_credentials(&path)? else {
                return Ok(false);
            };
            let mut removed = Vec::new();
            let before = blob.trusted_peers.len();
            blob.trusted_peers.retain(|peer| {
                let matches = encode_hex(&peer.device_id).eq_ignore_ascii_case(device_id_hex);
                if matches {
                    removed.push(peer.mldsa87_pubkey.clone());
                }
                !matches
            });
            if blob.trusted_peers.len() == before {
                return Ok(false);
            }
            save_credentials(&path, &blob)?;
            removed
        };
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let SwitchState::On(bridge) = &*state {
            for pk in &removed_pubkeys {
                bridge.remove_pinned_pubkey(pk);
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
        let path = self.directory.join("p2p-credentials.dpapi");
        let blob = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            load_or_init_credentials(&path)?
        };
        let pc_name = std::env::var("COMPUTERNAME")
            .ok()
            .and_then(|raw| sanitize_device_name(&raw).ok())
            .unwrap_or_else(|| "Windows-PC".to_owned());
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
        let path = self.directory.join("p2p-credentials.dpapi");
        let blob = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            load_or_init_credentials(&path)?
        };
        let seed = blob.mldsa87_seed;
        let base_url = blob.hub_base_url.clone();
        let pc_name = std::env::var("COMPUTERNAME")
            .ok()
            .and_then(|raw| sanitize_device_name(&raw).ok())
            .unwrap_or_else(|| "Windows-PC".to_owned());
        {
            let mut guard = self
                .hub_link_state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *guard = HubLinkUiState::Starting;
        }
        self.hub_poll_in_flight.store(false, Ordering::Release);

        let link_state = Arc::clone(&self.hub_link_state);
        let _ = thread::Builder::new()
            .name("cnime-hub-link-start".to_owned())
            .spawn(move || {
                let res = (|| -> io::Result<HubLinkSession> {
                    let identity = MlDsa87Identity::from_seed(seed)
                        .map_err(|e| io::Error::other(e.to_string()))?;
                    let client = HubClient::new(&base_url).map_err(io::Error::other)?;
                    client
                        .start_link(&identity, &pc_name, PlatformKind::Windows, true)
                        .map_err(io::Error::other)
                })();
                let mut guard = link_state.lock().unwrap_or_else(PoisonError::into_inner);
                if !matches!(*guard, HubLinkUiState::Starting) {
                    return;
                }
                match res {
                    Ok(session) => {
                        *guard = HubLinkUiState::Waiting {
                            session,
                            hub_base_url: base_url,
                        };
                    }
                    Err(err) => {
                        *guard = HubLinkUiState::Error(err.to_string());
                    }
                }
            });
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
                HubLinkUiState::Starting => (HubLinkPollView::Starting, None),
                HubLinkUiState::Linked => (HubLinkPollView::Linked, None),
                HubLinkUiState::Expired => (HubLinkPollView::Expired, None),
                HubLinkUiState::Error(msg) => (
                    HubLinkPollView::Error {
                        message: msg.clone(),
                    },
                    None,
                ),
                HubLinkUiState::Waiting {
                    session,
                    hub_base_url,
                } => (
                    HubLinkPollView::Waiting {
                        user_code: session.user_code.clone(),
                        verify_url: session.verify_url.clone(),
                        hub_base_url: hub_base_url.clone(),
                    },
                    Some((session.clone(), hub_base_url.clone())),
                ),
            }
        };

        if let Some((session, base_url)) = maybe_waiting {
            if self
                .hub_poll_in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                let in_flight = Arc::clone(&self.hub_poll_in_flight);
                let link_state = Arc::clone(&self.hub_link_state);
                let creds_lock = Arc::clone(&self.creds_lock);
                let creds_path = self.directory.join("p2p-credentials.dpapi");
                let switch_state = Arc::clone(&self.state);
                let on_node_id = self.on_node_id.clone();
                let _ = thread::Builder::new()
                    .name("cnime-hub-link-poll".to_owned())
                    .spawn(move || {
                        struct FlagReset(Arc<AtomicBool>);
                        impl Drop for FlagReset {
                            fn drop(&mut self) {
                                self.0.store(false, Ordering::Release);
                            }
                        }
                        let _reset = FlagReset(in_flight);
                        let client = match HubClient::new(&base_url) {
                            Ok(c) => c,
                            Err(e) => {
                                *link_state.lock().unwrap_or_else(PoisonError::into_inner) =
                                    HubLinkUiState::Error(e.to_string());
                                return;
                            }
                        };
                        match client.poll_link(&session) {
                            Ok(HubLinkPollResult::Pending) => {}
                            Ok(HubLinkPollResult::Expired) => {
                                *link_state.lock().unwrap_or_else(PoisonError::into_inner) =
                                    HubLinkUiState::Expired;
                            }
                            Ok(HubLinkPollResult::Linked {
                                self_device_id,
                                device_token,
                                peers,
                            }) => {
                                let save_res = (|| -> io::Result<[u8; 16]> {
                                    let _g =
                                        creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
                                    let mut blob = load_or_init_credentials(&creds_path)?;
                                    if self_device_id != [0_u8; 16] {
                                        blob.device_id = self_device_id;
                                    }
                                    let final_id = blob.device_id;
                                    blob.device_token = Some(device_token);
                                    for peer in peers {
                                        if peer.device_id == final_id {
                                            continue;
                                        }
                                        if peer.trusted_peer.validate().is_ok() {
                                            let existing_sec = blob
                                                .trusted_peers
                                                .iter()
                                                .find(|p| {
                                                    p.device_id == peer.device_id
                                                        || p.pubkey_sha384
                                                            == peer.trusted_peer.pubkey_sha384
                                                })
                                                .and_then(|p| p.mdns_secret);
                                            let mut tp = peer.trusted_peer;
                                            if tp.mdns_secret.is_none() {
                                                tp.mdns_secret = existing_sec;
                                            }
                                            blob.trusted_peers.retain(|p| {
                                                p.device_id != peer.device_id
                                                    && p.pubkey_sha384 != tp.pubkey_sha384
                                            });
                                            blob.trusted_peers.push(tp);
                                        }
                                    }
                                    save_credentials(&creds_path, &blob)?;
                                    Ok(final_id)
                                })();
                                match save_res {
                                    Ok(final_id) => {
                                        if let Some(ref cb) = on_node_id {
                                            cb(ime_user_data::derive_node_id(&final_id));
                                        }
                                        *link_state
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner) =
                                            HubLinkUiState::Linked;
                                        let st = switch_state
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner);
                                        if let SwitchState::On(bridge) = &*st {
                                            bridge.update_device_id(final_id);
                                            bridge.wake_hub_sync();
                                        }
                                    }
                                    Err(err) => {
                                        *link_state
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner) =
                                            HubLinkUiState::Error(err.to_string());
                                    }
                                }
                            }
                            Err(err) => {
                                *link_state.lock().unwrap_or_else(PoisonError::into_inner) =
                                    HubLinkUiState::Error(err.to_string());
                            }
                        }
                    });
            }
        }
        Ok(view)
    }

    pub fn unlink_hub_account(&self) -> io::Result<bool> {
        let path = self.directory.join("p2p-credentials.dpapi");
        let was_linked = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(mut blob) = load_credentials(&path)? else {
                return Ok(false);
            };
            let linked = blob.device_token.is_some();
            blob.device_token = None;
            save_credentials(&path, &blob)?;
            linked
        };
        *self
            .hub_link_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = HubLinkUiState::Idle;
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let SwitchState::On(bridge) = &*state {
            bridge.clear_hub_runtime();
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
        PeerAuth::Pinned => handle_peer_connection(peer.conn, ctx).await,
        PeerAuth::Quarantined { nonce, permit } => {
            let Some(ctx) = ctx else {
                drop(permit);
                peer.conn.close(0u32.into(), b"no-pairing-ctx");
                return;
            };
            if let Some(conn) =
                handle_quarantined_connection(peer.conn, peer.peer_pubkey, nonce, ctx.clone()).await
            {
                drop(permit);
                handle_peer_connection(conn, Some(ctx)).await;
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
    let burn_and_close = |reason: &str, expected_req_id: Option<u64>| {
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
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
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
        burn_and_close("未在 5 秒内收到配对请求，配对口令已失效。", None);
        conn.close(0u32.into(), b"pairing-timeout");
        return None;
    };
    let Ok(Ok(env)) = tokio::time::timeout(
        PAIRING_REQUEST_READ_TIMEOUT,
        read_envelope_frame(&mut recv, MAX_PAIRING_ENVELOPE_BYTES),
    )
    .await
    else {
        burn_and_close("读取配对报文失败，配对口令已失效。", None);
        conn.close(0u32.into(), b"pairing-read-failed");
        return None;
    };
    if env.kind != "pair.request.v2" {
        burn_and_close("收到非法的配对报文类型，配对口令已失效。", None);
        conn.close(0u32.into(), b"invalid-pairing-kind");
        return None;
    }
    let Ok(req) = serde_json::from_str::<PairRequestV2>(&env.body) else {
        burn_and_close("配对请求格式错误，配对口令已失效。", None);
        conn.close(0u32.into(), b"invalid-pairing-json");
        return None;
    };
    let Ok(device_name) = sanitize_device_name(&req.device_name) else {
        burn_and_close("对端设备名非法，配对口令已失效。", None);
        conn.close(0u32.into(), b"invalid-device-name");
        return None;
    };
    let Ok(peer_device_id) = decode_hex_16(&req.device_id_hex) else {
        burn_and_close("对端设备 ID 非法，配对口令已失效。", None);
        conn.close(0u32.into(), b"invalid-device-id");
        return None;
    };
    let Ok(ekm) = export_pairing_ekm(&conn, &nonce) else {
        burn_and_close("无法导出 TLS 会话绑定材料。", None);
        conn.close(0u32.into(), b"ekm-failed");
        return None;
    };
    let mobile_fp48 = sha384_bytes(&peer_pubkey);
    let Ok(proof) = decode_proof_b64(&req.proof_b64) else {
        burn_and_close("配对口令证明格式错误，已销毁本次二维码。", None);
        conn.close(0u32.into(), b"proof-decode-failed");
        return None;
    };
    if verify_pair_request_proof(&nonce, &ekm, &mobile_fp48, &ctx.pc_fp48, &proof).is_err() {
        burn_and_close("配对口令校验失败（单次失败即焚），请刷新二维码重试。", None);
        conn.close(0u32.into(), b"proof-mismatch");
        return None;
    }

    let sas_code = derive_sas_code(&ekm, &ctx.pc_fp48, &mobile_fp48);
    let request_id = NEXT_PAIRING_REQUEST_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = tokio::sync::oneshot::channel();
    let expires_at = Instant::now() + PAIRING_CONFIRM_TIMEOUT;
    let fp_short: String = encode_hex(&mobile_fp48).chars().take(16).collect();
    {
        let mut ui = ctx.pairing_ui.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, old_tx)) = ui.confirm_responder.take() {
            let _ = old_tx.send(false);
        }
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
            pc_platform: PlatformKind::Windows,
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
    };
    let creds_lock_io = Arc::clone(&ctx.creds_lock);
    let creds_path_io = ctx.creds_path.clone();
    let persist_res = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let _guard = creds_lock_io.lock().unwrap_or_else(PoisonError::into_inner);
        let mut blob = load_or_init_credentials(&creds_path_io)?;
        blob.trusted_peers
            .retain(|p| p.device_id != peer_device_id && p.pubkey_sha384 != mobile_fp48.as_slice());
        blob.trusted_peers.push(new_peer);
        save_credentials(&creds_path_io, &blob)
    })
    .await
    .map_err(|e| io::Error::other(e.to_string()))
    .and_then(|r| r);
    if let Err(err) = persist_res {
        burn_and_close(&format!("保存设备信任凭据失败：{err}"), Some(request_id));
        conn.close(0u32.into(), b"persist-failed");
        return None;
    }

    {
        let mut trust = ctx.trust_state.lock().unwrap_or_else(PoisonError::into_inner);
        if !trust.pinned_pubkeys.iter().any(|k| k == &peer_pubkey) {
            trust.pinned_pubkeys.push(peer_pubkey);
        }
        if trust.active_pairing.as_ref().is_some_and(|w| w.nonce == nonce) {
            trust.active_pairing = None;
        }
    }

    let ack_proof = compute_pair_ack_proof(&nonce, &ekm, &ctx.pc_fp48, &mobile_fp48);
    let ack = PairAckV2 {
        accepted: true,
        pc_device_id_hex: encode_hex(&current_pc_id),
        pc_device_name: ctx.pc_device_name.clone(),
        pc_platform: PlatformKind::Windows,
        ack_proof_b64: encode_proof_b64(&ack_proof),
        reason: None,
        mdns_secret_b64: Some(encode_mdns_secret_b64(&ctx.mdns_secret)),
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
struct UserDataSyncReq {
    since_bucket: u32,
    chunks_b64: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct UserDataSyncResp {
    changed: bool,
    chunks_b64: Vec<String>,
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
struct LuaProposeReq {
    from_device_name: String,
    script: String,
}

async fn handle_peer_connection(conn: P2pConnection, ctx: Option<HostBridgeContext>) {
    let datagram_conn = conn.clone();
    let datagram_fut = async move {
        while let Ok(frame) = recv_cnip_datagram(&datagram_conn).await {
            match frame.header.kind {
                MessageKind::RankRequest => {
                    let Ok(req) = RankRequestPayload::decode(&frame.payload) else {
                        continue;
                    };
                    let hdr = frame.header;
                    let reply_conn = datagram_conn.clone();
                    tokio::spawn(async move {
                        let Ok(resp) =
                            tokio::task::spawn_blocking(move || score_rank_request(&req)).await
                        else {
                            return;
                        };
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
                    let hdr = frame.header;
                    let reply_conn = datagram_conn.clone();
                    tokio::spawn(async move {
                        let Ok(resp) = tokio::task::spawn_blocking(move || {
                            crate::compute_next_word_response(&req, None)
                        })
                        .await
                        else {
                            return;
                        };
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
            let stream_ctx = sync_ctx.clone();
            tokio::spawn(async move {
                let _ = tokio::time::timeout(
                    BI_STREAM_TIMEOUT,
                    handle_peer_bi_stream(send, recv, stream_ctx),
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
                        if !c.clipboard_state.is_enabled() {
                            continue;
                        }
                        let Ok(body) = serde_json::to_string(&item) else {
                            continue;
                        };
                        let env = SyncEnvelope {
                            kind: CLIPBOARD_SYNC_KIND.to_owned(),
                            revision: 1,
                            body,
                        };
                        let push_conn = clip_conn.clone();
                        tokio::spawn(async move {
                            let _ = tokio::time::timeout(Duration::from_secs(3), async move {
                                let (mut send, mut recv) = push_conn.open_bi().await.ok()?;
                                write_envelope_frame_with_limit(
                                    &mut send,
                                    &env,
                                    MAX_CLIPBOARD_ENVELOPE_BYTES,
                                )
                                .await
                                .ok()?;
                                let _ = send.finish();
                                let _ = read_envelope_frame(&mut recv, MAX_PROBE_ENVELOPE_BYTES).await;
                                Some(())
                            })
                            .await;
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
    ctx: Option<HostBridgeContext>,
) {
    let Ok(env) = read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await else {
        return;
    };
    match env.kind.as_str() {
        "sync.userdata.chunk.v2" | "sync.userdata.done.v2" => {
            let mut incoming: Vec<Vec<u8>> = Vec::new();
            let (expected_count, since_bucket) = if env.kind == "sync.userdata.done.v2" {
                let Ok(done) = serde_json::from_str::<UserDataSyncDoneV2>(&env.body) else {
                    return;
                };
                (done.chunk_count, done.since_bucket)
            } else {
                let Ok(first) = serde_json::from_str::<UserDataSyncChunkV2>(&env.body) else {
                    return;
                };
                let Ok(raw) = BASE64_STD.decode(first.chunk_b64.trim()) else {
                    return;
                };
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
                            let Ok(raw) = BASE64_STD.decode(item.chunk_b64.trim()) else {
                                return;
                            };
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
            let sync_res = match handler {
                Some(h) => tokio::task::spawn_blocking(move || h(&incoming, since_bucket))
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
            let Ok(req) = serde_json::from_str::<UserDataSyncReq>(&env.body) else {
                return;
            };
            let mut incoming = Vec::with_capacity(req.chunks_b64.len());
            for b64 in &req.chunks_b64 {
                let Ok(bytes) = BASE64_STD.decode(b64.trim()) else {
                    return;
                };
                incoming.push(bytes);
            }
            let handler = ctx.as_ref().and_then(|c| c.crdt_sync.clone());
            let since = req.since_bucket;
            let sync_res = match handler {
                Some(h) => tokio::task::spawn_blocking(move || h(&incoming, since))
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
            // Syntax-only check: NEVER execute top-level untrusted Lua code before human review!
            let valid = !req.script.trim().is_empty()
                && req.script.len() <= MAX_LUA_PROPOSAL_BYTES
                && validate_lua_syntax(&req.script).is_ok();
            let resp_env = if valid {
                let from_name = sanitize_device_name(&req.from_device_name)
                    .unwrap_or_else(|_| "手机".to_owned());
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
                .unwrap_or_else(|| "Windows PC".to_owned());
            let pong = ProbePongV1 {
                client_ts_us: ping.client_ts_us,
                device_name,
                infer_benchmark_ms: HOST_COMPUTE_TELEMETRY.infer_benchmark_ms(),
                on_ac_power: query_windows_on_ac_power(),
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
            let resp_env = if let Some(item) = parsed {
                let state = Arc::clone(&c.clipboard_state);
                let text = item.text;
                let sha = item.sha384_hex;
                let ok = tokio::task::spawn_blocking(move || {
                    state.write_remote_text_to_windows_clipboard(&text, &sha)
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
            let resp_env = match c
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
        if v4.is_ipv4() && !v4.ip().is_loopback() && !v4.ip().is_unspecified() {
            ips.push(v4.ip());
        }
    }
    if allow_v6 {
        let v6 = resolve_pairing_addr(SocketAddr::from((Ipv6Addr::UNSPECIFIED, listen_addr.port())));
        if let IpAddr::V6(addr6) = v6.ip() {
            let is_ula = (addr6.segments()[0] & 0xfe00) == 0xfc00;
            let is_ll = (addr6.segments()[0] & 0xffc0) == 0xfe80;
            if !addr6.is_loopback() && !addr6.is_unspecified() && !is_ula && !is_ll {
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

fn apply_punch_signals(
    signals: &[PunchSignal],
    stun_mux_slot: &Arc<Mutex<Option<P2pStunMuxHandle>>>,
    rt_handle: &tokio::runtime::Handle,
) {
    if signals.is_empty() {
        return;
    }
    let Some(mux) = stun_mux_slot
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
    else {
        return;
    };
    let mut targets = Vec::new();
    for sig in signals {
        if let Ok(addr) = sig.stun_ipv4.parse::<SocketAddr>() {
            if mux.supports_target(addr) {
                targets.push(addr);
            }
        }
        for s in sig.lan_addrs.iter().chain(sig.ipv6_addrs.iter()) {
            if let Ok(addr) = s.parse::<SocketAddr>() {
                if mux.supports_target(addr) {
                    targets.push(addr);
                }
            }
        }
    }
    if targets.is_empty() {
        return;
    }
    rt_handle.spawn(async move {
        mux.send_punch_burst(&targets).await;
    });
}

fn spawn_hub_workers(
    ctx: HostBridgeContext,
    listen_addr: SocketAddr,
    is_dual_stack: bool,
    stun_mux_slot: Arc<Mutex<Option<P2pStunMuxHandle>>>,
    rt_handle: tokio::runtime::Handle,
    stop_flag: Arc<AtomicBool>,
) {
    let hb_ctx = ctx.clone();
    let hb_mux_slot = Arc::clone(&stun_mux_slot);
    let hb_rt = rt_handle.clone();
    let hb_stop = Arc::clone(&stop_flag);
    let _ = thread::Builder::new()
        .name("cnime-hub-heartbeat".to_owned())
        .spawn(move || {
            let mut last_peers_sync: Option<Instant> = None;
            while !hb_stop.load(Ordering::Acquire) {
                let maybe_creds = {
                    let _g = hb_ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
                    load_credentials(&hb_ctx.creds_path).ok().flatten()
                };
                if let Some(blob) = maybe_creds {
                    if let Some(token) = blob.device_token {
                        let stun_ipv4 = resolve_stun_probe_addr().and_then(|probe| {
                            let mux = hb_mux_slot
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .clone()?;
                            if !mux.supports_target(probe) {
                                return None;
                            }
                            hb_rt
                                .block_on(mux.probe_public_addr(probe, Duration::from_millis(800)))
                                .ok()
                                .map(|a| a.to_string())
                        });
                        let (lan, ipv6) = collect_local_addrs_for_socket(listen_addr, is_dual_stack);
                        if let Ok(client) = HubClient::new(&blob.hub_base_url) {
                            if let Ok(signals) = client.heartbeat(
                                &token,
                                &lan,
                                &ipv6,
                                stun_ipv4.as_deref(),
                                i16::try_from(HOST_COMPUTE_TELEMETRY.infer_benchmark_ms())
                                    .unwrap_or(200),
                                query_windows_on_ac_power(),
                            ) {
                                if !hb_stop.load(Ordering::Acquire) {
                                    apply_punch_signals(&signals, &hb_mux_slot, &hb_rt);
                                }
                            }
                            let due_peers = last_peers_sync
                                .is_none_or(|t| t.elapsed() >= Duration::from_secs(60));
                            if due_peers {
                                if let Ok(snapshot) = client.get_peers(&token) {
                                    last_peers_sync = Some(Instant::now());
                                    let mut online_cnt = 0_usize;
                                    let mut summaries = Vec::new();
                                    {
                                        let _g = hb_ctx
                                            .creds_lock
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner);
                                        if let Ok(mut cur) = load_or_init_credentials(&hb_ctx.creds_path) {
                                            let mut changed = false;
                                            let mut trust = hb_ctx
                                                .trust_state
                                                .lock()
                                                .unwrap_or_else(PoisonError::into_inner);
                                            for p in &snapshot.peers {
                                                if p.device_id == snapshot.self_device_id {
                                                    continue;
                                                }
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
                                                if p.trusted_peer.validate().is_ok() {
                                                    if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(
                                                        p.trusted_peer.mldsa87_pubkey.as_slice(),
                                                    ) {
                                                        if !trust.pinned_pubkeys.iter().any(|k| k == &pk) {
                                                            trust.pinned_pubkeys.push(pk);
                                                        }
                                                    }
                                                    let already = cur.trusted_peers.iter().any(|t| {
                                                        t.device_id == p.device_id
                                                            && t.pubkey_sha384
                                                                == p.trusted_peer.pubkey_sha384
                                                    });
                                                    if !already {
                                                        let existing_sec = cur
                                                            .trusted_peers
                                                            .iter()
                                                            .find(|t| {
                                                                t.device_id == p.device_id
                                                                    || t.pubkey_sha384
                                                                        == p.trusted_peer.pubkey_sha384
                                                            })
                                                            .and_then(|t| t.mdns_secret);
                                                        let mut tp = p.trusted_peer.clone();
                                                        if tp.mdns_secret.is_none() {
                                                            tp.mdns_secret = existing_sec;
                                                        }
                                                        cur.trusted_peers.retain(|t| {
                                                            t.device_id != p.device_id
                                                                && t.pubkey_sha384
                                                                    != tp.pubkey_sha384
                                                        });
                                                        cur.trusted_peers.push(tp);
                                                        changed = true;
                                                    }
                                                }
                                            }
                                            if changed {
                                                let _ = save_credentials(&hb_ctx.creds_path, &cur);
                                            }
                                        }
                                    }
                                    let mut rt_snap = hb_ctx
                                        .hub_runtime
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner);
                                    rt_snap.stun_ipv4 = stun_ipv4;
                                    rt_snap.online_peers = online_cnt;
                                    rt_snap.peers = summaries;
                                }
                            } else {
                                let mut rt_snap = hb_ctx
                                    .hub_runtime
                                    .lock()
                                    .unwrap_or_else(PoisonError::into_inner);
                                rt_snap.stun_ipv4 = stun_ipv4;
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
        });

    let _ = thread::Builder::new()
        .name("cnime-hub-punch-wait".to_owned())
        .spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                let creds = {
                    let _g = ctx.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
                    load_credentials(&ctx.creds_path).ok().flatten()
                };
                let Some(blob) = creds else {
                    thread::sleep(Duration::from_secs(2));
                    continue;
                };
                let Some(token) = blob.device_token else {
                    thread::sleep(Duration::from_secs(2));
                    continue;
                };
                let Ok(client) = HubClient::new(&blob.hub_base_url) else {
                    thread::sleep(Duration::from_secs(5));
                    continue;
                };
                match client.wait_punch(&token, 25) {
                    Ok(signals) => {
                        if !stop_flag.load(Ordering::Acquire) {
                            apply_punch_signals(&signals, &stun_mux_slot, &rt_handle);
                        }
                    }
                    Err(_) => {
                        for _ in 0..6 {
                            if stop_flag.load(Ordering::Acquire) {
                                break;
                            }
                            thread::sleep(Duration::from_millis(500));
                        }
                    }
                }
            }
        });
}

fn score_rank_request(req: &RankRequestPayload) -> RankResponsePayload {
    let started = Instant::now();
    let max_consumed = req
        .candidates
        .iter()
        .map(|c| c.consumed_input_bytes)
        .max()
        .unwrap_or(0);
    let mut scores: Vec<f32> = req.candidates.iter().map(|c| c.base_score).collect();

    if HOST_COMPUTE_TELEMETRY.has_neural_active()
        && let Some(neural_mtx) = crate::PRIMARY_NEURAL.get()
    {
        let refs: Vec<&str> = req.candidates.iter().map(|c| c.text.as_str()).collect();
        if refs.len() <= ime_model_ort::MAX_NEURAL_CANDIDATES {
            let neural_started = Instant::now();
            if let Ok(mut model) = neural_mtx.lock() {
                if let Ok(neural_scores) = model.score(
                    &req.left_context,
                    &refs,
                    ime_model_ort::MAX_NEURAL_CONTEXT_TOKENS,
                ) {
                    let neural_us =
                        u64::try_from(neural_started.elapsed().as_micros()).unwrap_or(u64::MAX);
                    HOST_COMPUTE_TELEMETRY.record_inference_sample(neural_us);
                    for ((cand, slot), nl) in req
                        .candidates
                        .iter()
                        .zip(scores.iter_mut())
                        .zip(neural_scores.into_iter())
                    {
                        if cand.consumed_input_bytes == max_consumed {
                            *slot += 1.15 * nl;
                        }
                    }
                }
            }
        }
    } else if let Some(lm) = crate::LATTICE_LM.get() {
        for (idx, cand) in req.candidates.iter().enumerate() {
            if cand.consumed_input_bytes != max_consumed {
                continue;
            }
            let (cont_lp, unknown) = lm.char_continuation_score(&req.left_context, &cand.text);
            if !unknown {
                scores[idx] += 0.70 * cont_lp;
            }
        }
    }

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
        model_id: "cnime-host-pqc".to_owned(),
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

fn encode_hex(bytes: &[u8]) -> String {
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
    use std::net::Ipv4Addr;

    use ime_ipc_protocol::{DecodeResolutionKind, RankCandidatePayload};
    use ime_p2p_quic::{
        P2pClient, compute_pair_request_proof, verify_pair_ack_proof,
    };

    #[test]
    fn host_lua_extension_injects_and_preserves_decode_candidates() {
        let ext = HostLuaExtension::from_script(ime_lua::DEFAULT_LUA_RULES).expect("lua ext");
        let mut resp = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: ime_ipc_protocol::DecodeStatus::Ready,
            resolution: DecodeResolutionKind::Exact,
            correction: ime_ipc_protocol::DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 1,
            elapsed_us: 100,
            engine_generation_id: [0; 32],
            lexicon_schema: ime_ipc_protocol::LEXICON_SCHEMA_VERSION,
            decoder_schema: ime_ipc_protocol::DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 2,
            candidates: vec![DecodeCandidatePayload {
                stable_id: 99,
                text: "日期".to_owned(),
                score: -1.0,
                base_rank: 0,
                consumed_input_bytes: 2,
            }],
        };
        ext.apply_to_decode_response("rq", "", &mut resp);
        assert!(resp.candidates.len() >= 2);
        // First item is Lua-injected ISO date, second preserves existing stable_id=99.
        assert_eq!(resp.candidates[0].text.len(), 10);
        assert_eq!(resp.candidates[1].text, "日期");
        assert_eq!(resp.candidates[1].stable_id, 99);
        assert!(resp.encode().is_ok(), "Lua-modified Ready response must pass IPC validation");

        // Built-in Lua rule `uuid` on NoCandidates response must upgrade to Ready/Exact and encode cleanly!
        let mut empty_resp = DecodeResponsePayload {
            rerank_preview: None,
            context_rank_ticket: 0,
            status: DecodeStatus::NoCandidates,
            resolution: DecodeResolutionKind::None,
            correction: ime_ipc_protocol::DecodeCorrectionKind::None,
            correction_start: 0,
            correction_end: 0,
            corrected_syllable: String::new(),
            context_epoch: 1,
            elapsed_us: 50,
            engine_generation_id: [0; 32],
            lexicon_schema: ime_ipc_protocol::LEXICON_SCHEMA_VERSION,
            decoder_schema: ime_ipc_protocol::DECODER_SCHEMA_VERSION,
            consumed_input_bytes: 0,
            candidates: Vec::new(),
        };
        ext.apply_to_decode_response("uuid", "", &mut empty_resp);
        assert_eq!(empty_resp.status, DecodeStatus::Ready);
        assert_eq!(empty_resp.resolution, DecodeResolutionKind::Exact);
        assert_eq!(empty_resp.consumed_input_bytes, 4);
        assert_eq!(empty_resp.candidates.len(), 1);
        assert!(empty_resp.encode().is_ok(), "Lua-upgraded NoCandidates response must pass IPC validation");
    }

    #[test]
    fn phone_collaboration_switch_opens_nothing_until_turned_on_and_frees_the_port_when_off() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("cnime-p2p-switch-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let credentials = dir.join("p2p-credentials.dpapi");
        let switch = P2pSwitch::new(dir.clone(), SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));

        // Off (the default): no listener, and no device credentials are created.
        switch.apply(false);
        assert!(switch.listen_addr().is_none());
        assert!(!credentials.exists());
        assert!(switch.status_line().contains("已关闭"));

        switch.apply(true);
        let addr = switch.listen_addr().expect("listening once switched on");
        assert!(credentials.exists());
        assert!(switch.status_line().contains(&addr.to_string()));
        // Applying the same state again keeps the same listener.
        switch.apply(true);
        assert_eq!(switch.listen_addr(), Some(addr));

        switch.apply(false);
        assert!(switch.listen_addr().is_none());
        assert!(switch.status_line().contains("已关闭"));
        // The UDP port is really released.
        std::net::UdpSocket::bind(addr).expect("port freed after switching off");

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn p2p_host_bridge_answers_rank_request_over_pqc_quic() {
        let host_id = MlDsa87Identity::generate().expect("host id");
        let mobile_id = MlDsa87Identity::generate().expect("mobile id");
        let host_pk = host_id.public_key_array();
        let mobile_pk = mobile_id.public_key_array();

        let mut bridge = P2pHostBridge::start_with_identity(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            host_id,
            TrustPolicy::PinnedPubkeys(vec![mobile_pk]),
        )
        .expect("start bridge");
        let addr = bridge.listen_addr();
        assert!(bridge.pairing_uri().starts_with("cnime://pair?v=2"));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        rt.block_on(async move {
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PinnedPubkeys(vec![host_pk]),
            )
            .expect("client");
            let conn = client.connect(addr).await.expect("connect bridge");

            let req = RankRequestPayload {
                context_epoch: 7,
                pool_revision: 11,
                deadline_ms: 45,
                syllable_count: 2,
                normalized_pinyin: "ma nong".to_owned(),
                left_context: "当".to_owned(),
                candidates: vec![
                    RankCandidatePayload {
                        stable_id: 1,
                        text: "码农".to_owned(),
                        base_score: -1.0,
                        base_rank: 0,
                        consumed_input_bytes: 6,
                    },
                    RankCandidatePayload {
                        stable_id: 2,
                        text: "马农".to_owned(),
                        base_score: -5.0,
                        base_rank: 1,
                        consumed_input_bytes: 6,
                    },
                ],
            };
            let frame = Frame::new(
                MessageKind::RankRequest,
                req.encode().expect("encode req"),
                1,
                11,
                7,
                11,
            )
            .expect("frame");
            send_cnip_datagram(&conn, &frame).expect("send");

            let reply = recv_cnip_datagram(&conn).await.expect("recv");
            assert_eq!(reply.header.kind, MessageKind::RankResponse);
            let resp = RankResponsePayload::decode(&reply.payload).expect("decode resp");
            assert_eq!(resp.context_epoch, 7);
            assert_eq!(resp.pool_revision, 11);
            assert_eq!(resp.model_id, "cnime-host-pqc");
            assert_eq!(resp.scores.len(), 2);
            conn.close(0u32.into(), b"done");
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
            client.close();
        });
        bridge.stop();
    }

    #[test]
    fn wildcard_bind_emits_non_unspecified_pairing_uri_and_switch_reload_works() {
        let host_id = MlDsa87Identity::generate().expect("host id");
        let bridge = P2pHostBridge::start_with_identity(
            SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
            host_id,
            TrustPolicy::PinnedPubkeys(vec![]),
        )
        .expect("start wildcard bridge");
        let ticket = QrPairingTicket::from_uri(bridge.pairing_uri()).expect("parse pairing uri");
        assert!(!ticket.addr.ip().is_unspecified(), "pairing uri used wildcard ip: {}", ticket.addr);
        assert_eq!(ticket.addr.port(), bridge.listen_addr().port());
        drop(bridge);

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("cnime-p2p-reload-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let switch = P2pSwitch::new(dir.clone(), SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        switch.reload_if_running();
        assert!(switch.listen_addr().is_none());

        switch.apply(true);
        let first_addr = switch.listen_addr().expect("first addr");
        switch.reload_if_running();
        assert!(switch.listen_addr().is_some());
        switch.stop();
        let _ = first_addr;
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn p2p_switch_full_pairing_sas_confirm_rerank_and_unpair_flow() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("cnime-p2p-sas-flow-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let switch = Arc::new(P2pSwitch::new(
            dir.clone(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        ));
        switch.apply(true);

        let ticket_view = switch
            .begin_pairing_window(Duration::from_secs(120))
            .expect("begin pairing");
        let ticket = QrPairingTicket::from_uri(&ticket_view.uri).expect("parse ticket");

        let mobile_id = MlDsa87Identity::generate().expect("mobile id");
        let mobile_fp48 = mobile_id.fingerprint_sha384();
        let learned_pc_pk = Arc::new(Mutex::new(None));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let switch_bg = Arc::clone(&switch);
        rt.block_on(async move {
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PairingFingerprint {
                    expected_sha384: ticket.fingerprint_sha384,
                    learned_pubkey: Arc::clone(&learned_pc_pk),
                },
            )
            .expect("client");
            let conn = client.connect(ticket.addr).await.expect("connect");
            let ekm = export_pairing_ekm(&conn, &ticket.nonce).expect("ekm");
            let mobile_sas = format_sas_grouped(&derive_sas_code(
                &ekm,
                &ticket.fingerprint_sha384,
                &mobile_fp48,
            ));
            let proof = compute_pair_request_proof(
                &ticket.nonce,
                &ekm,
                &mobile_fp48,
                &ticket.fingerprint_sha384,
            );
            let req = PairRequestV2 {
                device_id_hex: "de".repeat(16),
                device_name: "SH-51C\x07".to_owned(),
                platform: PlatformKind::Android,
                proof_b64: encode_proof_b64(&proof),
            };
            let (mut send, mut recv) = conn.open_bi().await.expect("open_bi");
            write_envelope_frame(
                &mut send,
                &SyncEnvelope {
                    kind: "pair.request.v2".to_owned(),
                    revision: 2,
                    body: serde_json::to_string(&req).unwrap(),
                },
            )
            .await
            .expect("write req");
            send.finish().expect("finish send");

            // Wait for switch to enter ConfirmSas and check matching SAS before confirming.
            let mut confirmed = false;
            for _ in 0..40 {
                if let PairingPollView::ConfirmSas {
                    request_id,
                    device_name,
                    sas_code,
                    ..
                } = switch_bg.poll_pairing_state()
                {
                    assert_eq!(device_name, "SH-51C");
                    assert_eq!(sas_code, mobile_sas);
                    switch_bg.respond_pairing(request_id, true).expect("confirm");
                    confirmed = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(confirmed, "pairing never reached ConfirmSas");

            let ack_env = read_envelope_frame(&mut recv, MAX_PAIRING_ENVELOPE_BYTES)
                .await
                .expect("read ack");
            let ack: PairAckV2 = serde_json::from_str(&ack_env.body).expect("parse ack");
            assert!(ack.accepted);
            let ack_proof = decode_proof_b64(&ack.ack_proof_b64).expect("ack proof");
            verify_pair_ack_proof(
                &ticket.nonce,
                &ekm,
                &ticket.fingerprint_sha384,
                &mobile_fp48,
                &ack_proof,
            )
            .expect("valid ack proof");

            // Upgraded connection immediately answers RankRequest Datagrams.
            let rank_req = RankRequestPayload {
                context_epoch: 1,
                pool_revision: 1,
                deadline_ms: 45,
                syllable_count: 2,
                normalized_pinyin: "ma nong".to_owned(),
                left_context: String::new(),
                candidates: vec![
                    RankCandidatePayload {
                        stable_id: 1,
                        text: "码农".to_owned(),
                        base_score: -1.0,
                        base_rank: 0,
                        consumed_input_bytes: 6,
                    },
                    RankCandidatePayload {
                        stable_id: 2,
                        text: "马农".to_owned(),
                        base_score: -5.0,
                        base_rank: 1,
                        consumed_input_bytes: 6,
                    },
                ],
            };
            let frame = Frame::new(
                MessageKind::RankRequest,
                rank_req.encode().unwrap(),
                1,
                1,
                1,
                1,
            )
            .unwrap();
            send_cnip_datagram(&conn, &frame).unwrap();
            let reply = recv_cnip_datagram(&conn).await.unwrap();
            assert_eq!(reply.header.kind, MessageKind::RankResponse);

            conn.close(0u32.into(), b"done");
            tokio::time::sleep(Duration::from_millis(5)).await;
            client.close();
        });

        let phones = switch.list_paired_phones().expect("list phones");
        assert_eq!(phones.len(), 1);
        assert_eq!(phones[0].device_name, "SH-51C");
        assert!(switch.unpair_phone(&phones[0].device_id_hex).expect("unpair"));
        assert!(switch.list_paired_phones().expect("empty list").is_empty());

        switch.stop();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn score_rank_request_keeps_shorter_prefix_candidates_below_full_span() {
        let req = RankRequestPayload {
            context_epoch: 1,
            pool_revision: 1,
            deadline_ms: 45,
            syllable_count: 4,
            normalized_pinyin: "ni hao shi jie".to_owned(),
            left_context: String::new(),
            candidates: vec![
                RankCandidatePayload {
                    stable_id: 1,
                    text: "你好世界".to_owned(),
                    base_score: -5.0,
                    base_rank: 0,
                    consumed_input_bytes: 10,
                },
                RankCandidatePayload {
                    stable_id: 2,
                    text: "你好".to_owned(),
                    base_score: -1.0,
                    base_rank: 1,
                    consumed_input_bytes: 5,
                },
            ],
        };
        let resp = score_rank_request(&req);
        assert_eq!(resp.scores.len(), 2);
        assert!(
            resp.scores[0].score > resp.scores[1].score,
            "shorter candidate outranked full-span candidate: {:?}",
            resp.scores
        );
    }

    #[test]
    fn p2p_sync_crdt_and_lua_manual_review_work_over_quic() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("cnime-p2p-crdt-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        let store_path = dir.join("user-data.dpapi");

        let pc_store = Arc::new(crate::PersonalizationState::open_configured(&store_path, true, None).unwrap());
        let lua_applied = Arc::new(Mutex::new(Option::<String>::None));

        let switch_crdt = Arc::clone(&pc_store);
        let crdt_cb: CrdtSyncHandler =
            Arc::new(move |incoming, since_bucket| switch_crdt.sync_crdt_chunks(incoming, since_bucket));
        let switch_lua = Arc::clone(&lua_applied);
        let lua_cb: LuaApplyHandler = Arc::new(move |script| {
            *switch_lua.lock().unwrap() = Some(script.to_owned());
            Ok(())
        });

        let switch = P2pSwitch::new_with_hooks(
            dir.clone(),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            Some(crdt_cb),
            Some(lua_cb),
        );
        switch.apply(true);

        // Initialize PC creds + node_id + record 5 selections via PersonalizationWrite::Feedback?
        // Simpler: record 5 selections on PC by applying initial mobile_ud? Wait: let's add_explicit + record_term_selection directly via SyncCrdt chunks!
        let pc_creds = load_credentials(&dir.join("p2p-credentials.dpapi")).unwrap().unwrap();
        let pc_node = ime_user_data::derive_node_id(&pc_creds.device_id);
        pc_store.set_node_id(pc_node);
        let mut pc_seed_ud = ime_user_data::UserData::default();
        pc_seed_ud.set_node_id(pc_node);
        let pc_tid = pc_seed_ud
            .add_explicit(ime_user_data::TermInput::new("协同收敛", "xie tong shou lian"))
            .unwrap();
        for _ in 0..5 {
            pc_seed_ud.record_term_selection(pc_tid, 200, false);
        }
        let seed_chunks = pc_seed_ud.export_sync_chunks(0, 256 * 1024).unwrap();
        pc_store.sync_crdt_chunks(&seed_chunks, 0).unwrap();

        // Pair mobile client and record 5 selections on phone.
        let ticket_view = switch.begin_pairing_window(Duration::from_secs(60)).unwrap();
        let ticket = QrPairingTicket::from_uri(&ticket_view.uri).unwrap();
        let mobile_id = MlDsa87Identity::generate().unwrap();
        let mobile_fp48 = mobile_id.fingerprint_sha384();
        let mut mobile_ud = ime_user_data::UserData::default();
        let mobile_uuid = [0x99_u8; 16];
        mobile_ud.set_node_id(ime_user_data::derive_node_id(&mobile_uuid));
        let mob_tid = mobile_ud
            .add_explicit(ime_user_data::TermInput::new("协同收敛", "xie tong shou lian"))
            .unwrap();
        for _ in 0..5 {
            mobile_ud.record_term_selection(mob_tid, 201, false);
        }

        let confirm_thread = {
            let deadline = Instant::now() + Duration::from_secs(5);
            std::thread::spawn(move || {
                // External thread polls & accepts pairing? Handled directly via switch below.
                deadline
            })
        };

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PairingFingerprint {
                    expected_sha384: ticket.fingerprint_sha384,
                    learned_pubkey: Arc::new(Mutex::new(None)),
                },
            )
            .unwrap();
            let conn = client.connect(ticket.addr).await.unwrap();
            let ekm = export_pairing_ekm(&conn, &ticket.nonce).unwrap();
            let proof = compute_pair_request_proof(
                &ticket.nonce,
                &ekm,
                &mobile_fp48,
                &ticket.fingerprint_sha384,
            );
            let (mut s, mut r) = conn.open_bi().await.unwrap();
            let req = PairRequestV2 {
                device_id_hex: crate::p2p_host_bridge::encode_hex(&mobile_uuid),
                device_name: "Pixel-Test".to_owned(),
                platform: PlatformKind::Android,
                proof_b64: encode_proof_b64(&proof),
            };
            write_envelope_frame(
                &mut s,
                &SyncEnvelope {
                    kind: "pair.request.v2".to_owned(),
                    revision: 2,
                    body: serde_json::to_string(&req).unwrap(),
                },
            )
            .await
            .unwrap();
            s.finish().unwrap();

            for _ in 0..50 {
                if let PairingPollView::ConfirmSas { request_id, .. } = switch.poll_pairing_state() {
                    switch.respond_pairing(request_id, true).unwrap();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let ack = read_envelope_frame(&mut r, MAX_PAIRING_ENVELOPE_BYTES).await.unwrap();
            assert!(serde_json::from_str::<PairAckV2>(&ack.body).unwrap().accepted);

            // 1. CRDT sync over QUIC bi stream.
            let mob_chunks = mobile_ud.export_sync_chunks(0, 256 * 1024).unwrap();
            let sync_req = UserDataSyncReq {
                since_bucket: 0,
                chunks_b64: mob_chunks.iter().map(|c| BASE64_STD.encode(c)).collect(),
            };
            let (mut ss, mut sr) = conn.open_bi().await.unwrap();
            write_envelope_frame(
                &mut ss,
                &SyncEnvelope {
                    kind: "sync.userdata.v1".to_owned(),
                    revision: 1,
                    body: serde_json::to_string(&sync_req).unwrap(),
                },
            )
            .await
            .unwrap();
            ss.finish().unwrap();
            let sync_ack = read_envelope_frame(&mut sr, MAX_SYNC_ENVELOPE_BYTES).await.unwrap();
            assert_eq!(sync_ack.kind, "sync.userdata.ack.v1");
            let ack_body: UserDataSyncResp = serde_json::from_str(&sync_ack.body).unwrap();
            let remote_chunks: Vec<Vec<u8>> = ack_body
                .chunks_b64
                .iter()
                .map(|b| BASE64_STD.decode(b).unwrap())
                .collect();
            mobile_ud.apply_sync_chunks(&remote_chunks).unwrap();

            // 2. Propose Lua script -> must be queued, NEVER silently applied.
            let lua_script = "function transform_candidates(ctx, list)\n  return list\nend";
            let (mut ls, mut lr) = conn.open_bi().await.unwrap();
            write_envelope_frame(
                &mut ls,
                &SyncEnvelope {
                    kind: "sync.lua.propose.v1".to_owned(),
                    revision: 1,
                    body: serde_json::to_string(&LuaProposeReq {
                        from_device_name: "Pixel-Test".to_owned(),
                        script: lua_script.to_owned(),
                    })
                    .unwrap(),
                },
            )
            .await
            .unwrap();
            ls.finish().unwrap();
            let lua_ack = read_envelope_frame(&mut lr, MAX_PAIRING_ENVELOPE_BYTES).await.unwrap();
            assert_eq!(lua_ack.kind, "sync.lua.queued.v1");

            conn.close(0u32.into(), b"done");
            client.close();
        });
        let _ = confirm_thread.join();

        // Verify CRDT 5 + 5 = 10 on BOTH mobile & PC!
        assert_eq!(
            mobile_ud.query("xie tong shou lian", 4, false).unwrap()[0]
                .entry
                .selection_count,
            10
        );
        assert_eq!(
            pc_store
                .snapshot()
                .query("xie tong shou lian", 4, false)
                .unwrap()[0]
                .entry
                .selection_count,
            10
        );

        // Verify Lua proposal is NOT applied yet, hash-mismatch is rejected, then apply explicitly!
        assert!(lua_applied.lock().unwrap().is_none());
        assert!(!dir.join("rules.lua").exists());
        let status = switch.hub_account_status().unwrap();
        let pending = status.pending_lua.expect("pending lua");
        assert!(!switch.respond_pending_lua(true, &"00".repeat(48)).unwrap());
        assert!(switch.hub_account_status().unwrap().pending_lua.is_some());
        assert!(switch.respond_pending_lua(true, &pending.sha384_hex).unwrap());
        assert!(lua_applied.lock().unwrap().is_some());
        assert!(dir.join("rules.lua").is_file());

        switch.stop();
        drop(switch);
        drop(pc_store);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn p2p_clipboard_sync_opt_in_push_latest_and_disabled_rejection_over_quic() {
        let dir = std::env::temp_dir().join(format!(
            "cnime-p2p-clip-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let mobile_id = MlDsa87Identity::generate().unwrap();
        let switch = P2pSwitch::new(dir.clone(), SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
        // Default clipboard_sync = false!
        switch.apply_collaboration_config(true, false);
        let ticket = switch.begin_pairing_window(Duration::from_secs(60)).unwrap();
        let parsed = QrPairingTicket::from_uri(&ticket.uri).unwrap();
        let server_addr = switch.listen_addr().unwrap();

        let switch_confirm = P2pSwitch {
            directory: dir.clone(),
            bind_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            creds_lock: Arc::clone(&switch.creds_lock),
            crdt_sync: None,
            lua_apply: None,
            on_node_id: None,
            hub_link_state: Arc::clone(&switch.hub_link_state),
            hub_poll_in_flight: Arc::clone(&switch.hub_poll_in_flight),
            clipboard_sync: AtomicBool::new(false),
            state: Arc::clone(&switch.state),
        };
        let confirm_thread = thread::spawn(move || {
            for _ in 0..80 {
                if let PairingPollView::ConfirmSas { request_id, .. } =
                    switch_confirm.poll_pairing_state()
                {
                    let _ = switch_confirm.respond_pairing(request_id, true);
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        });

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pc_pubkey = rt.block_on(async {
            let learned_pk = Arc::new(Mutex::new(None));
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PairingFingerprint {
                    expected_sha384: parsed.fingerprint_sha384,
                    learned_pubkey: Arc::clone(&learned_pk),
                },
            )
            .unwrap();
            let conn = client.connect(server_addr).await.unwrap();
            let ekm = export_pairing_ekm(&conn, &parsed.nonce).unwrap();
            let proof = compute_pair_request_proof(
                &parsed.nonce,
                &ekm,
                &mobile_id.fingerprint_sha384(),
                &parsed.fingerprint_sha384,
            );
            let (mut s, mut r) = conn.open_bi().await.unwrap();
            write_envelope_frame(
                &mut s,
                &SyncEnvelope {
                    kind: "pair.request.v2".to_owned(),
                    revision: 2,
                    body: serde_json::to_string(&PairRequestV2 {
                        device_id_hex: "11223344556677889900aabbccddeeff".to_owned(),
                        device_name: "Pixel-Clip".to_owned(),
                        platform: PlatformKind::Android,
                        proof_b64: encode_proof_b64(&proof),
                    })
                    .unwrap(),
                },
            )
            .await
            .unwrap();
            s.finish().unwrap();
            let ack = read_envelope_frame(&mut r, MAX_PAIRING_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(ack.kind, "pair.ack.v2");
            let pk = learned_pk.lock().unwrap().unwrap();
            conn.close(0u32.into(), b"paired");
            client.close();
            pk
        });
        let _ = confirm_thread.join();

        rt.block_on(async {
            let client = P2pClient::new(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &mobile_id,
                TrustPolicy::PinnedPubkeys(vec![pc_pubkey]),
            )
            .unwrap();
            let conn = client.connect(server_addr).await.unwrap();

            // 1. Disabled by default: probe reports false and latest/push return sync.clipboard.disabled.v1.
            let (_, pong_off) = ime_p2p_quic::probe_peer_rtt(&conn, Duration::from_secs(2))
                .await
                .unwrap();
            assert!(!pong_off.clipboard_sync_enabled);

            let (mut ls, mut lr) = conn.open_bi().await.unwrap();
            write_envelope_frame_with_limit(
                &mut ls,
                &SyncEnvelope {
                    kind: CLIPBOARD_LATEST_KIND.to_owned(),
                    revision: 1,
                    body: r#"{"last_seen_sha384_hex":""}"#.to_owned(),
                },
                MAX_PROBE_ENVELOPE_BYTES,
            )
            .await
            .unwrap();
            ls.finish().unwrap();
            let disabled_resp = read_envelope_frame(&mut lr, MAX_PROBE_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(disabled_resp.kind, CLIPBOARD_DISABLED_KIND);

            // 2. Enable clipboard_sync live -> probe reports true, PC local copy pushes to phone!
            switch.apply_collaboration_config(true, true);
            let (_, pong_on) = ime_p2p_quic::probe_peer_rtt(&conn, Duration::from_secs(2))
                .await
                .unwrap();
            assert!(pong_on.clipboard_sync_enabled);

            // Simulate a PC local copy and verify live push over BiDi stream.
            if let SwitchState::On(ref bridge) = *switch.state.lock().unwrap() {
                bridge.simulate_local_clipboard_for_test("来自 PC 的端到端加密剪贴板");
            }
            let (mut ps, mut pr) = tokio::time::timeout(Duration::from_secs(3), conn.accept_bi())
                .await
                .expect("push stream arrived")
                .unwrap();
            let pushed = read_envelope_frame(&mut pr, MAX_CLIPBOARD_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(pushed.kind, CLIPBOARD_SYNC_KIND);
            let item: ClipboardSyncItemV1 = serde_json::from_str(&pushed.body).unwrap();
            assert_eq!(item.text, "来自 PC 的端到端加密剪贴板");
            assert!(item.validate().is_ok());
            write_envelope_frame_with_limit(
                &mut ps,
                &SyncEnvelope {
                    kind: CLIPBOARD_ACK_KIND.to_owned(),
                    revision: 1,
                    body: r#"{"accepted":true}"#.to_owned(),
                },
                MAX_PROBE_ENVELOPE_BYTES,
            )
            .await
            .unwrap();
            let _ = ps.finish();

            // 3. Cold-wake latest pull: empty hash returns item; matching hash returns empty.
            let (mut s1, mut r1) = conn.open_bi().await.unwrap();
            write_envelope_frame_with_limit(
                &mut s1,
                &SyncEnvelope {
                    kind: CLIPBOARD_LATEST_KIND.to_owned(),
                    revision: 1,
                    body: r#"{"last_seen_sha384_hex":""}"#.to_owned(),
                },
                MAX_PROBE_ENVELOPE_BYTES,
            )
            .await
            .unwrap();
            s1.finish().unwrap();
            let latest_hit = read_envelope_frame(&mut r1, MAX_CLIPBOARD_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(latest_hit.kind, CLIPBOARD_SYNC_KIND);

            let (mut s2, mut r2) = conn.open_bi().await.unwrap();
            write_envelope_frame_with_limit(
                &mut s2,
                &SyncEnvelope {
                    kind: CLIPBOARD_LATEST_KIND.to_owned(),
                    revision: 1,
                    body: serde_json::to_string(&ClipboardSyncLatestReqV1 {
                        last_seen_sha384_hex: item.sha384_hex.clone(),
                    })
                    .unwrap(),
                },
                MAX_PROBE_ENVELOPE_BYTES,
            )
            .await
            .unwrap();
            s2.finish().unwrap();
            let latest_empty = read_envelope_frame(&mut r2, MAX_PROBE_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(latest_empty.kind, CLIPBOARD_EMPTY_KIND);

            conn.close(0u32.into(), b"done");
            client.close();
        });

        switch.stop();
        drop(switch);
        fs::remove_dir_all(&dir).unwrap();
    }
}
