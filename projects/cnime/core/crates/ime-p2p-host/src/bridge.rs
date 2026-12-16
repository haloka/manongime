use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
use ime_lua::{set_local_utc_offset_minutes, validate_syntax as validate_lua_syntax};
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
static NEXT_PAIRING_REQUEST_ID: AtomicU64 = AtomicU64::new(1);
static LUA_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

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
    env: P2pPlatformEnv,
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
    active_conns: Arc<Mutex<Vec<(u64, [u8; MLDSA87_PUBKEY_BYTES], P2pConnection)>>>,
    peer_names: Arc<Mutex<Vec<([u8; MLDSA87_PUBKEY_BYTES], String)>>>,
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

    fn set_peer_name(&self, pk: [u8; MLDSA87_PUBKEY_BYTES], name: String) {
        let mut names = self
            .peer_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some((_, slot)) = names.iter_mut().find(|(k, _)| k == &pk) {
            *slot = name;
        } else {
            names.push((pk, name));
        }
    }

    fn disconnect_pubkey(&self, pk: &[u8; MLDSA87_PUBKEY_BYTES]) {
        let mut conns = self
            .active_conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut i = 0;
        while i < conns.len() {
            if &conns[i].1 == pk {
                let (_, _, conn) = conns.swap_remove(i);
                conn.close(0u32.into(), b"peer_revoked");
            } else {
                i += 1;
            }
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
        set_local_utc_offset_minutes(env.probe.local_utc_offset_minutes());
        let creds_path = dir.join(env.credentials.credentials_filename());
        let blob = {
            let _g = creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let mut b = env.credentials.load_or_init(&creds_path)?;
            if b.mdns_secret.is_none() {
                if let Ok(sec) = generate_mdns_secret() {
                    b.mdns_secret = Some(sec);
                    if let Err(err) = env.credentials.save(&creds_path, &b) {
                        eprintln!("failed to persist initial mDNS secret: {err}");
                    }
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
        let mut initial_peer_names = Vec::with_capacity(blob.trusted_peers.len());
        for peer in &blob.trusted_peers {
            if peer.validate().is_ok() {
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
            active_conns: Arc::new(Mutex::new(Vec::new())),
            peer_names: Arc::new(Mutex::new(initial_peer_names)),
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
            ctx.env.credentials.load_or_init(&ctx.creds_path)?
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
            if !accept {
                let _ = slot.take();
                return Ok(false);
            }
            slot.clone()
        };
        let Some(proposal) = proposal else {
            return Ok(false);
        };
        // Validate syntax before touching disk, write `rules.lua` atomically, then install in memory
        // and consume `pending_lua` only after both succeed.
        validate_lua_syntax(&proposal.script).map_err(|e| io::Error::other(e.to_string()))?;
        let rules_path = ctx.dir.join("rules.lua");
        write_text_atomic(&rules_path, proposal.script.as_bytes())?;
        if let Some(ref apply) = ctx.lua_apply {
            apply(&proposal.script).map_err(io::Error::other)?;
        } else {
            install_host_lua_extension(&proposal.script).map_err(io::Error::other)?;
        }
        let mut slot = ctx
            .pending_lua
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|p| {
            p.sha384_hex
                .eq_ignore_ascii_case(expected_sha384_hex.trim())
        }) {
            let _ = slot.take();
        }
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
                ctx.env.credentials.load_or_init(&ctx.creds_path)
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
    env: P2pPlatformEnv,
    creds_lock: Arc<Mutex<()>>,
    crdt_sync: Option<CrdtSyncHandler>,
    lua_apply: Option<LuaApplyHandler>,
    on_node_id: Option<NodeIdChangeHandler>,
    hub_link_state: Arc<Mutex<HubLinkUiState>>,
    hub_poll_in_flight: Arc<AtomicBool>,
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
            hub_poll_in_flight: Arc::new(AtomicBool::new(false)),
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
            *state = match P2pHostBridge::start_from_dir_with_env(
                &self.directory,
                self.bind_addr,
                self.env.clone(),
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
            hub_poll_in_flight: Arc::clone(&self.hub_poll_in_flight),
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
        *state = match P2pHostBridge::start_from_dir_with_env(
            &self.directory,
            self.bind_addr,
            self.env.clone(),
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
        let removed_pubkeys = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(mut blob) = self.env.credentials.load(&path)? else {
                return Ok(false);
            };
            let mut removed = Vec::new();
            let mut removed_ids = Vec::new();
            let before = blob.trusted_peers.len();
            blob.trusted_peers.retain(|peer| {
                let matches = encode_hex(&peer.device_id).eq_ignore_ascii_case(device_id_hex);
                if matches {
                    removed.push(peer.mldsa87_pubkey.clone());
                    removed_ids.push(peer.device_id);
                }
                !matches
            });
            if blob.trusted_peers.len() == before {
                return Ok(false);
            }
            for id in removed_ids {
                if !blob.revoked_peer_ids.contains(&id) {
                    if blob.revoked_peer_ids.len() >= 256 {
                        blob.revoked_peer_ids.remove(0);
                    }
                    blob.revoked_peer_ids.push(id);
                }
            }
            self.env.credentials.save(&path, &blob)?;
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
        let path = self.directory.join(self.env.credentials.credentials_filename());
        let blob = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            self.env.credentials.load_or_init(&path)?
        };
        let pc_name = self.env.probe.host_device_name();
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
        let path = self.directory.join(self.env.credentials.credentials_filename());
        let blob = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            self.env.credentials.load_or_init(&path)?
        };
        let seed = blob.mldsa87_seed;
        let base_url = blob.hub_base_url.clone();
        let pc_name = self.env.probe.host_device_name();
        let platform_kind = self.env.probe.platform_kind();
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
                        .start_link(&identity, &pc_name, platform_kind, true)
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
                let env_credentials = Arc::clone(&self.env.credentials);
                let creds_path = self.directory.join(self.env.credentials.credentials_filename());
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
                                    let mut blob = env_credentials.load_or_init(&creds_path)?;
                                    if self_device_id != [0_u8; 16] {
                                        blob.device_id = self_device_id;
                                    }
                                    let final_id = blob.device_id;
                                    blob.device_token = Some(device_token);
                                    for peer in peers {
                                        if peer.device_id == final_id
                                            || blob.revoked_peer_ids.contains(&peer.device_id)
                                        {
                                            continue;
                                        }
                                        if peer.trusted_peer.validate().is_ok() {
                                            let existing_local = blob.trusted_peers.iter().find(|p| {
                                                p.device_id == peer.device_id
                                                    || p.pubkey_sha384
                                                        == peer.trusted_peer.pubkey_sha384
                                            });
                                            let existing_sec =
                                                existing_local.and_then(|p| p.mdns_secret);
                                            let keep_local =
                                                existing_local.is_some_and(|p| !p.hub_only);
                                            let mut tp = peer.trusted_peer;
                                            if tp.mdns_secret.is_none() {
                                                tp.mdns_secret = existing_sec;
                                            }
                                            tp.hub_only = !keep_local;
                                            blob.trusted_peers.retain(|p| {
                                                p.device_id != peer.device_id
                                                    && p.pubkey_sha384 != tp.pubkey_sha384
                                            });
                                            blob.trusted_peers.push(tp);
                                        }
                                    }
                                    env_credentials.save(&creds_path, &blob)?;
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
        let path = self.directory.join(self.env.credentials.credentials_filename());
        let (was_linked, removed_pubkeys) = {
            let _g = self.creds_lock.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(mut blob) = self.env.credentials.load(&path)? else {
                return Ok(false);
            };
            let linked = blob.device_token.is_some();
            blob.device_token = None;
            let mut removed = Vec::new();
            blob.trusted_peers.retain(|peer| {
                if peer.hub_only {
                    removed.push(peer.mldsa87_pubkey.clone());
                    false
                } else {
                    true
                }
            });
            self.env.credentials.save(&path, &blob)?;
            (linked, removed)
        };
        *self
            .hub_link_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = HubLinkUiState::Idle;
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let SwitchState::On(bridge) = &*state {
            bridge.clear_hub_runtime();
            for pk in &removed_pubkeys {
                bridge.remove_pinned_pubkey(pk);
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
        conn.close(0u32.into(), b"pairing-timeout");
        return None;
    };
    let Ok(Ok(env)) = tokio::time::timeout(
        PAIRING_REQUEST_READ_TIMEOUT,
        read_envelope_frame(&mut recv, MAX_PAIRING_ENVELOPE_BYTES),
    )
    .await
    else {
        conn.close(0u32.into(), b"pairing-read-failed");
        return None;
    };
    if env.kind != "pair.request.v2" {
        conn.close(0u32.into(), b"invalid-pairing-kind");
        return None;
    }
    let Ok(req) = serde_json::from_str::<PairRequestV2>(&env.body) else {
        conn.close(0u32.into(), b"invalid-pairing-json");
        return None;
    };
    let Ok(device_name) = sanitize_device_name(&req.device_name) else {
        conn.close(0u32.into(), b"invalid-device-name");
        return None;
    };
    let Ok(peer_device_id) = decode_hex_16(&req.device_id_hex) else {
        conn.close(0u32.into(), b"invalid-device-id");
        return None;
    };
    let Ok(ekm) = export_pairing_ekm(&conn, &nonce) else {
        conn.close(0u32.into(), b"ekm-failed");
        return None;
    };
    let mobile_fp48 = sha384_bytes(&peer_pubkey);
    let Ok(proof) = decode_proof_b64(&req.proof_b64) else {
        conn.close(0u32.into(), b"proof-decode-failed");
        return None;
    };
    if verify_pair_request_proof(&nonce, &ekm, &mobile_fp48, &ctx.pc_fp48, &proof).is_err() {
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
    let persist_res = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let _guard = creds_lock_io.lock().unwrap_or_else(PoisonError::into_inner);
        let mut blob = creds_store_io.load_or_init(&creds_path_io)?;
        blob.revoked_peer_ids.retain(|id| id != &peer_device_id);
        blob.trusted_peers
            .retain(|p| p.device_id != peer_device_id && p.pubkey_sha384 != mobile_fp48.as_slice());
        blob.trusted_peers.push(new_peer);
        creds_store_io.save(&creds_path_io, &blob)
    })
    .await
    .map_err(|e| io::Error::other(e.to_string()))
    .and_then(|r| r);
    if let Err(err) = persist_res {
        burn_and_close(&format!("保存设备信任凭据失败：{err}"), Some(request_id));
        conn.close(0u32.into(), b"persist-failed");
        return None;
    }
    ctx.set_peer_name(peer_pubkey, device_name.clone());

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
        pc_platform: ctx.env.probe.platform_kind(),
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
    let _active_guard = ctx.as_ref().map(|c| {
        let id = NEXT_ACTIVE_CONN_ID.fetch_add(1, Ordering::Relaxed);
        c.active_conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((id, peer_pubkey, conn.clone()));
        ActiveConnGuard {
            id,
            conns: Arc::clone(&c.active_conns),
        }
    });
    let infer_sem = Arc::new(tokio::sync::Semaphore::new(4));
    let datagram_conn = conn.clone();
    let datagram_fut = async move {
        while let Ok(frame) = recv_cnip_datagram(&datagram_conn).await {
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
                    tokio::spawn(async move {
                        let _permit = permit;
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
                    let Ok(permit) = Arc::clone(&infer_sem).try_acquire_owned() else {
                        continue;
                    };
                    let hdr = frame.header;
                    let reply_conn = datagram_conn.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        let Ok(resp) = tokio::task::spawn_blocking(move || {
                            compute_next_word_response(&req, None)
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
            if let Some(ref c) = sync_ctx
                && !c.is_pubkey_pinned(&peer_pubkey)
            {
                sync_conn.close(0u32.into(), b"peer_revoked");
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
                            clip_conn.close(0u32.into(), b"peer_revoked");
                            break;
                        }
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
    peer_pubkey: [u8; MLDSA87_PUBKEY_BYTES],
    ctx: Option<HostBridgeContext>,
) {
    const MAX_INCOMING_SYNC_CHUNK_BYTES: usize = 2 * 1024 * 1024 + 64;
    const MAX_INCOMING_SYNC_TOTAL_BYTES: usize = 32 * 1024 * 1024;
    if let Some(ref c) = ctx
        && !c.is_pubkey_pinned(&peer_pubkey)
    {
        return;
    }
    let Ok(env) = read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await else {
        return;
    };
    match env.kind.as_str() {
        "sync.userdata.chunk.v2" | "sync.userdata.done.v2" => {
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
                let Ok(raw) = BASE64_STD.decode(first.chunk_b64.trim()) else {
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
                            let Ok(raw) = BASE64_STD.decode(item.chunk_b64.trim()) else {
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
            if req.chunks_b64.len() > MAX_SYNC_CHUNKS_RECV {
                return;
            }
            let mut incoming = Vec::with_capacity(req.chunks_b64.len());
            let mut total_bytes: usize = 0;
            for b64 in &req.chunks_b64 {
                let Ok(bytes) = BASE64_STD.decode(b64.trim()) else {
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
                let adapter = Arc::clone(&c.env.clipboard);
                let state = Arc::clone(&c.clipboard_state);
                let text = item.text;
                let sha = item.sha384_hex;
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
                    hb_ctx.env.credentials.load(&hb_ctx.creds_path).ok().flatten()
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
                                hb_ctx.env.probe.is_on_ac_power(),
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
                                    let mut evicted_pubkeys = Vec::new();
                                    if !hb_stop.load(Ordering::Acquire) {
                                        let _g = hb_ctx
                                            .creds_lock
                                            .lock()
                                            .unwrap_or_else(PoisonError::into_inner);
                                        if let Ok(mut cur) = hb_ctx.env.credentials.load_or_init(&hb_ctx.creds_path)
                                            && cur.device_token.is_some()
                                            && !hb_stop.load(Ordering::Acquire)
                                        {
                                            let mut changed = false;
                                            let mut active_hub_ids = Vec::new();
                                            let mut trust = hb_ctx
                                                .trust_state
                                                .lock()
                                                .unwrap_or_else(PoisonError::into_inner);
                                            for p in &snapshot.peers {
                                                if p.device_id == snapshot.self_device_id
                                                    || cur.revoked_peer_ids.contains(&p.device_id)
                                                {
                                                    continue;
                                                }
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
                                                if p.trusted_peer.validate().is_ok() {
                                                    if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(
                                                        p.trusted_peer.mldsa87_pubkey.as_slice(),
                                                    ) {
                                                        if !trust.pinned_pubkeys.iter().any(|k| k == &pk) {
                                                            trust.pinned_pubkeys.push(pk);
                                                        }
                                                        hb_ctx.set_peer_name(pk, p.trusted_peer.device_name.clone());
                                                    }
                                                    let existing_local = cur.trusted_peers.iter().find(|t| {
                                                        t.device_id == p.device_id
                                                            || t.pubkey_sha384
                                                                == p.trusted_peer.pubkey_sha384
                                                    });
                                                    let already = existing_local.is_some_and(|t| {
                                                        t.device_id == p.device_id
                                                            && t.pubkey_sha384
                                                                == p.trusted_peer.pubkey_sha384
                                                            && t.device_name == p.trusted_peer.device_name
                                                    });
                                                    if !already {
                                                        let existing_sec = existing_local.and_then(|t| t.mdns_secret);
                                                        let keep_local = existing_local.is_some_and(|t| !t.hub_only);
                                                        let mut tp = p.trusted_peer.clone();
                                                        if tp.mdns_secret.is_none() {
                                                            tp.mdns_secret = existing_sec;
                                                        }
                                                        tp.hub_only = !keep_local;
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
                                            cur.trusted_peers.retain(|t| {
                                                if t.hub_only && !active_hub_ids.contains(&t.device_id) {
                                                    if let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(
                                                        t.mldsa87_pubkey.as_slice(),
                                                    ) {
                                                        evicted_pubkeys.push(pk);
                                                    }
                                                    changed = true;
                                                    false
                                                } else {
                                                    true
                                                }
                                            });
                                            for pk in &evicted_pubkeys {
                                                trust.pinned_pubkeys.retain(|k| k != pk);
                                                hb_ctx
                                                    .peer_names
                                                    .lock()
                                                    .unwrap_or_else(PoisonError::into_inner)
                                                    .retain(|(k, _)| k != pk);
                                            }
                                            drop(trust);
                                            for pk in &evicted_pubkeys {
                                                hb_ctx.disconnect_pubkey(pk);
                                            }
                                            if changed {
                                                let _ = hb_ctx.env.credentials.save(&hb_ctx.creds_path, &cur);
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
                    ctx.env.credentials.load(&ctx.creds_path).ok().flatten()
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

pub fn score_rank_request(req: &RankRequestPayload) -> RankResponsePayload {
    let started = Instant::now();
    let max_consumed = req
        .candidates
        .iter()
        .map(|c| c.consumed_input_bytes)
        .max()
        .unwrap_or(0);
    let mut scores: Vec<f32> = req.candidates.iter().map(|c| c.base_score).collect();

    if HOST_COMPUTE_TELEMETRY.has_neural_active()
        && let Some(neural_mtx) = PRIMARY_NEURAL.get()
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
    } else if let Some(lm) = LATTICE_LM.get() {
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

pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

