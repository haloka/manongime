#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::hmac::{HMAC_SHA384, Key, sign};
use aws_lc_rs::rand as aws_rand;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, Runtime as QuinnRuntime, TokioRuntime, UdpPoller};
pub use sdr_udp_relay::{
    LeasedPacketBuf, MAX_RELAY_SLOT_RX_FRAMES, MAX_RELAY_SLOT_TX_FRAMES,
    MAX_RELAY_SLOTS_PER_SOCKET, PacketBufPool, RelayMuxSlotRegistry, RelayStatsSnapshot,
    SdrRelayMuxHandle, SdrRelayMuxSocket, VIRTUAL_RELAY_PORT,
};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tokio::net::UdpSocket as TokioUdpSocket;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use zeroize::Zeroize;

use crate::passport::{LAN_DISCOVERY_KEY_BYTES, NatType};
use crate::protocol::CNIME_NET_PROTOCOL_VERSION;
use crate::relay_ws::{RelayError, RelayWsConn};
use crate::stun_probe::{
    STUN_RESP_BYTES, STUN_RESP_MAGIC, StunError, decode_probe_response, encode_probe_request,
};

pub const PUNCH_MAGIC: &[u8; 4] = b"CNHP";
pub const PUNCH_V3_VERSION: u8 = 3;
pub const PUNCH_V3_PACKET_BYTES: usize = 34;
pub const CNHP_V3_ROTATION_SECS: u64 = 600;
pub const MAX_PRFLX_CANDIDATES: usize = 4;
pub const DUAL_STUN_TOTAL_TIMEOUT_MS: u64 = 800;
const DUAL_STUN_RETRANSMIT_OFFSETS_MS: [u64; 3] = [0, 200, 450];
const CNHP_V3_DOMAIN: &[u8] = b"mnime-cnhp-v3\0";
const CNHP_V3_REPLAY_CAP: usize = 256;
const CNHP_V3_REPLAY_TTL: Duration = Duration::from_secs(20 * 60);
const MAX_PRFLX_VERIFY_PER_WINDOW: usize = 64;
const PRFLX_RATE_WINDOW: Duration = Duration::from_secs(1);
const MAX_PRFLX_LISTENERS: usize = 16;
pub const PUNCH_BURST_DELAYS_MS: [u64; 5] = [0, 50, 125, 250, 425];
const RECENT_PROBE_GRACE: Duration = Duration::from_secs(30);
const MAX_EMPTY_RECV_SPINS: usize = 8;

/// Returns `true` for RFC 2544 benchmarking addresses (`198.18.0.0/15` and IPv4-mapped IPv6
/// `::ffff:198.18.0.0/111`) reserved exclusively for local virtual relay slots.
#[must_use]
pub fn is_virtual_relay_ip(ip: IpAddr) -> bool {
    let v4 = match ip {
        IpAddr::V4(v4) => v4,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(mapped) => mapped,
            None => return false,
        },
    };
    let octets = v4.octets();
    octets[0] == 198 && (octets[1] == 18 || octets[1] == 19)
}

#[must_use]
pub fn is_virtual_relay_addr(addr: SocketAddr) -> bool {
    is_virtual_relay_ip(addr.ip())
}

/// RAII guard for a virtual relay slot backed by `sdr_udp_relay::RelaySlotGuard` (1024-frame
/// pooled buffers + exact `RelayMuxSlotRegistry`). Dropping this guard immediately reclaims
/// the slot, purges queued inbound frames, closes the outbound channel, and notifies `subscribe_closed()`.
pub struct RelaySlotGuard {
    inner: Option<sdr_udp_relay::RelaySlotGuard>,
    slot_id: u16,
    norm_addr: SocketAddr,
    mapped_addr: SocketAddr,
    closed_tx: watch::Sender<bool>,
    closed_rx: watch::Receiver<bool>,
    slot_closers: Arc<Mutex<HashMap<SocketAddr, watch::Sender<bool>>>>,
}

impl RelaySlotGuard {
    #[must_use]
    pub fn slot_id(&self) -> u16 {
        self.slot_id
    }

    #[must_use]
    pub fn norm_addr(&self) -> SocketAddr {
        self.norm_addr
    }

    #[must_use]
    pub fn virtual_addr(&self) -> SocketAddr {
        self.mapped_addr
    }

    #[must_use]
    pub fn subscribe_closed(&self) -> watch::Receiver<bool> {
        self.closed_rx.clone()
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        *self.closed_rx.borrow()
            || self
                .inner
                .as_ref()
                .is_none_or(|g| *g.subscribe_closed().borrow())
    }

    pub fn set_rtt_hint(&self, rtt_local_to_relay: Duration) {
        if let Some(ref g) = self.inner {
            g.set_rtt_hint(rtt_local_to_relay);
        }
    }

    /// Consumes this wrapper and returns the underlying `sdr_udp_relay::RelaySlotGuard` for
    /// zero-copy handoff to `sdr_udp_relay::CnurV3UdpRelayClient` / `CnurUdpRelayClient`.
    pub fn into_sdr_guard(mut self) -> Option<sdr_udp_relay::RelaySlotGuard> {
        let _ = self.closed_tx.send(true);
        if let Ok(mut map) = self.slot_closers.lock() {
            map.remove(&self.norm_addr);
        }
        self.inner.take()
    }

    /// Takes the zero-copy `LeasedPacketBuf` outbound channel directly from `sdr-udp-relay`.
    pub fn take_leased_outbound_rx(&mut self) -> Option<mpsc::Receiver<LeasedPacketBuf>> {
        self.inner.as_mut()?.take_outbound_rx()
    }

    /// Compatibility adapter returning `mpsc::Receiver<Vec<u8>>` for legacy callers and unit tests.
    pub fn take_outbound_rx(&mut self) -> Option<mpsc::Receiver<Vec<u8>>> {
        let mut leased_rx = self.take_leased_outbound_rx()?;
        let (tx, rx) = mpsc::channel(MAX_RELAY_SLOT_TX_FRAMES);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                while let Some(buf) = leased_rx.recv().await {
                    if tx.send(buf.as_slice().to_vec()).await.is_err() {
                        break;
                    }
                }
            });
        } else {
            // Non-runtime sync unit-test fallback: drain any synchronously queued frames.
            while let Ok(buf) = leased_rx.try_recv() {
                let _ = tx.try_send(buf.as_slice().to_vec());
            }
        }
        Some(rx)
    }

    /// Injects an inbound datagram into the underlying `sdr-udp-relay` pooled RX queue.
    pub fn inject_inbound(&self, pkt: Vec<u8>) -> bool {
        self.inject_inbound_slice(&pkt)
    }

    pub fn inject_inbound_slice(&self, pkt: &[u8]) -> bool {
        let Some(ref g) = self.inner else {
            return false;
        };
        if pkt.is_empty() {
            return false;
        }
        let Some(mut buf) = g.pool().try_lease() else {
            return false;
        };
        if !buf.write_at_zero(pkt) {
            return false;
        }
        let mut batch = vec![buf];
        g.inject_inbound_batch(&mut batch) > 0
    }

    pub fn close(&mut self) {
        let _ = self.closed_tx.send(true);
        if let Ok(mut map) = self.slot_closers.lock() {
            map.remove(&self.norm_addr);
        }
        self.inner.take();
    }
}

impl Drop for RelaySlotGuard {
    fn drop(&mut self) {
        self.close();
    }
}

/// Spawns a full-duplex bridge task pumping QUIC ciphertext datagrams between a `RelayWsConn`
/// and the virtual relay slot owned by `slot` (backed by `sdr_udp_relay::RelaySlotGuard` pool).
pub fn spawn_relay_bridge(
    _mux: P2pStunMuxHandle,
    mut slot: RelaySlotGuard,
    mut ws: RelayWsConn,
    cancel_rx: watch::Receiver<bool>,
) -> JoinHandle<Result<(), RelayError>> {
    let closed_rx = slot.subscribe_closed();
    let sdr_closed_rx = slot
        .inner
        .as_ref()
        .map(sdr_udp_relay::RelaySlotGuard::subscribe_closed);
    let out_rx = slot.take_leased_outbound_rx();
    tokio::spawn(async move {
        let Some(out_rx) = out_rx else {
            return Err(RelayError::Protocol(
                "relay slot outbound channel already taken".to_owned(),
            ));
        };
        ws.pump(slot, out_rx, closed_rx, sdr_closed_rx, cancel_rx)
            .await
    })
}

static NEXT_PRFLX_LISTENER_ID: AtomicU64 = AtomicU64::new(1);

/// Result of dual-IP pure-IPv4 STUN-lite probing on a single bound QUIC UDP socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DualStunResult {
    pub public_ipv4: Option<SocketAddr>,
    pub nat_type: NatType,
}

struct PrflxListener {
    id: u64,
    lan_discovery_key: [u8; LAN_DISCOVERY_KEY_BYTES],
    expected_sender_id: [u8; 16],
    local_device_id: [u8; 16],
    allow_test_local: bool,
    tx: mpsc::Sender<SocketAddr>,
    emitted: HashSet<SocketAddr>,
    replay_ring: VecDeque<([u8; 16], [u8; 8], Instant)>,
    rate_window_start: Instant,
    rate_verifications: usize,
}

impl std::fmt::Debug for PrflxListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrflxListener")
            .field("id", &self.id)
            .field("emitted_len", &self.emitted.len())
            .finish()
    }
}

impl Drop for PrflxListener {
    fn drop(&mut self) {
        self.lan_discovery_key.zeroize();
    }
}

/// RAII registration guard for an authenticated `CNHP` v2 `prflx` source-port observer.
pub struct PrflxWatchGuard {
    id: u64,
    state: Arc<Mutex<MuxState>>,
}

impl Drop for PrflxWatchGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.prflx_listeners.retain(|l| l.id != self.id);
        }
    }
}

#[derive(Debug)]
struct PendingProbe {
    probe_server: SocketAddr,
    tx: oneshot::Sender<Result<SocketAddr, StunError>>,
}

#[derive(Debug)]
struct MuxState {
    pending: HashMap<[u8; 16], PendingProbe>,
    recent_servers: HashMap<SocketAddr, Instant>,
    prflx_listeners: Vec<PrflxListener>,
}

impl MuxState {
    fn new() -> Self {
        Self {
            pending: HashMap::new(),
            recent_servers: HashMap::new(),
            prflx_listeners: Vec::new(),
        }
    }

    fn prune(&mut self, now: Instant) {
        self.recent_servers.retain(|_, exp| *exp > now);
        self.pending.retain(|_, entry| !entry.tx.is_closed());
        self.prflx_listeners.retain(|l| !l.tx.is_closed());
    }

    fn is_probe_server_known(&mut self, norm_remote: SocketAddr, now: Instant) -> bool {
        self.prune(now);
        self.recent_servers.contains_key(&norm_remote)
            || self
                .pending
                .values()
                .any(|entry| entry.probe_server == norm_remote)
    }
}

struct PendingProbeGuard {
    state: Arc<Mutex<MuxState>>,
    tx_id: [u8; 16],
}

impl Drop for PendingProbeGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.pending.remove(&self.tx_id);
        }
    }
}

/// Shared handle to send STUN-lite probes, NAT punch bursts, and manage `sdr-udp-relay`
/// 1024-frame pooled virtual relay slots on the exact UDP socket owned by a `quinn::Endpoint`.
#[derive(Clone)]
pub struct P2pStunMuxHandle {
    send_sock: Arc<TokioUdpSocket>,
    state: Arc<Mutex<MuxState>>,
    sdr_mux: SdrRelayMuxHandle,
    slot_closers: Arc<Mutex<HashMap<SocketAddr, watch::Sender<bool>>>>,
    unregistered_closed_drops: Arc<AtomicU64>,
    is_dual_stack: bool,
}

impl P2pStunMuxHandle {
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.send_sock.local_addr()
    }

    #[must_use]
    pub fn is_dual_stack(&self) -> bool {
        self.is_dual_stack
    }

    #[must_use]
    pub fn sdr_mux(&self) -> &SdrRelayMuxHandle {
        &self.sdr_mux
    }

    #[must_use]
    pub fn registry(&self) -> RelayMuxSlotRegistry {
        self.sdr_mux.registry()
    }

    #[must_use]
    pub fn supports_target(&self, target: SocketAddr) -> bool {
        if is_virtual_relay_addr(target) {
            return false;
        }
        map_target_for_socket(&self.send_sock, self.is_dual_stack, target).is_some()
    }

    /// Allocates a raw `sdr_udp_relay::RelaySlotGuard` directly for zero-copy `CNUR v2/v3` clients.
    pub fn allocate_sdr_relay_slot(&self) -> io::Result<sdr_udp_relay::RelaySlotGuard> {
        self.sdr_mux.allocate_relay_slot()
    }

    /// Allocates a monotonically assigned virtual relay slot in `198.18.0.0/16:41890`
    /// backed by `sdr_udp_relay::SdrRelayMuxHandle` (1024-frame pooled slots + exact registry).
    pub fn allocate_relay_slot(&self) -> io::Result<RelaySlotGuard> {
        let sdr_guard = self.sdr_mux.allocate_relay_slot()?;
        let slot_id = sdr_guard.slot_id();
        let mapped_addr = sdr_guard.virtual_addr();
        let norm_addr = normalize_sockaddr(mapped_addr);
        let (closed_tx, closed_rx) = watch::channel(false);
        if let Ok(mut map) = self.slot_closers.lock() {
            map.insert(norm_addr, closed_tx.clone());
        }
        Ok(RelaySlotGuard {
            inner: Some(sdr_guard),
            slot_id,
            norm_addr,
            mapped_addr,
            closed_tx,
            closed_rx,
            slot_closers: Arc::clone(&self.slot_closers),
        })
    }

    pub fn close_relay_slot_for_addr(&self, addr: SocketAddr) {
        let norm = normalize_sockaddr(addr);
        let closer = self
            .slot_closers
            .lock()
            .ok()
            .and_then(|mut map| map.remove(&norm));
        if let Some(tx) = closer {
            let _ = tx.send(true);
        }
        self.sdr_mux.registry().unregister(norm);
    }

    pub fn close_all_relay_slots(&self) {
        let closers: Vec<watch::Sender<bool>> = self
            .slot_closers
            .lock()
            .ok()
            .map(|mut map| map.drain().map(|(_, tx)| tx).collect())
            .unwrap_or_default();
        for tx in closers {
            let _ = tx.send(true);
        }
        self.sdr_mux.close_all_slots();
    }

    #[must_use]
    pub fn active_relay_slots(&self) -> usize {
        self.sdr_mux.registry().len()
    }

    #[must_use]
    pub fn relay_stats(&self) -> RelayStatsSnapshot {
        let mut snap = self.sdr_mux.stats();
        snap.tx_dropped_closed = snap
            .tx_dropped_closed
            .saturating_add(self.unregistered_closed_drops.load(Ordering::Relaxed));
        snap
    }

    /// Sends a 32-byte `CNST` probe from this QUIC socket to `probe_server` and awaits the
    /// 60-byte `CNSR` reflection demultiplexed out of `P2pStunMuxSocket::poll_recv`.
    pub async fn probe_public_addr(
        &self,
        probe_server: SocketAddr,
        wait: Duration,
    ) -> Result<SocketAddr, StunError> {
        if is_virtual_relay_addr(probe_server) {
            return Err(StunError::Io(
                "refusing STUN probe to virtual relay address".to_owned(),
            ));
        }
        let Some(target) = map_target_for_socket(&self.send_sock, self.is_dual_stack, probe_server)
        else {
            return Err(StunError::Io(
                "probe server address family incompatible with UDP socket".to_owned(),
            ));
        };
        let mut tx_id = [0_u8; 16];
        aws_rand::fill(&mut tx_id).map_err(|_| StunError::Io("rng failure".to_owned()))?;
        let norm_server = normalize_sockaddr(probe_server);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self
                .state
                .lock()
                .map_err(|_| StunError::Io("stun mux state poisoned".to_owned()))?;
            let now = Instant::now();
            guard.prune(now);
            guard.recent_servers.insert(norm_server, now + RECENT_PROBE_GRACE);
            guard.pending.insert(
                tx_id,
                PendingProbe {
                    probe_server: norm_server,
                    tx,
                },
            );
        }
        // Always remove `tx_id` on timeout, error, or future cancellation (`tokio::select!`).
        let _guard = PendingProbeGuard {
            state: Arc::clone(&self.state),
            tx_id,
        };

        let req = encode_probe_request(tx_id);
        if let Err(err) = self.send_sock.send_to(&req, target).await {
            return Err(StunError::Io(err.to_string()));
        }

        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(StunError::Io("stun mux channel closed".to_owned())),
            Err(_) => Err(StunError::Timeout),
        }
    }

    /// Registers a bounded, rate-limited `CNHP` v2 `prflx` observer on this QUIC UDP socket.
    /// Observed peer source addresses are emitted ONLY after constant-time HMAC-SHA-384
    /// verification using `lan_discovery_key` and address safety filtering (capped at 4).
    pub fn register_prflx_listener(
        &self,
        lan_discovery_key: [u8; LAN_DISCOVERY_KEY_BYTES],
        expected_sender_id: [u8; 16],
        local_device_id: [u8; 16],
        allow_test_local: bool,
    ) -> (PrflxWatchGuard, mpsc::Receiver<SocketAddr>) {
        let (tx, rx) = mpsc::channel(MAX_PRFLX_CANDIDATES);
        let id = NEXT_PRFLX_LISTENER_ID.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut guard) = self.state.lock() {
            guard.prune(Instant::now());
            if guard.prflx_listeners.len() >= MAX_PRFLX_LISTENERS {
                guard.prflx_listeners.remove(0);
            }
            guard.prflx_listeners.push(PrflxListener {
                id,
                lan_discovery_key,
                expected_sender_id,
                local_device_id,
                allow_test_local,
                tx,
                emitted: HashSet::new(),
                replay_ring: VecDeque::with_capacity(CNHP_V3_REPLAY_CAP),
                rate_window_start: Instant::now(),
                rate_verifications: 0,
            });
        }
        (
            PrflxWatchGuard {
                id,
                state: Arc::clone(&self.state),
            },
            rx,
        )
    }

    /// Dual-IP pure-IPv4 STUN-lite NAT classifier on this exact UDP socket (`docs/ime-relay-design.md` §4.2(1)):
    /// - Concurrently sends `CNST` to up to 2 distinct IPv4 STUN servers at `t = 0ms`,
    /// - Retransmits to unanswered servers at `t = 200ms` and `t = 450ms`,
    /// - Stops early as soon as both respond, or at `total_timeout` (default `800ms`).
    pub async fn probe_dual_ipv4_nat(
        &self,
        servers: &[SocketAddr],
        total_timeout: Duration,
    ) -> DualStunResult {
        let mut unique_v4: Vec<SocketAddr> = Vec::with_capacity(2);
        for &srv in servers {
            let norm = normalize_sockaddr(srv);
            if !norm.is_ipv4() || norm.port() == 0 || is_virtual_relay_addr(norm) {
                continue;
            }
            if !unique_v4.iter().any(|s| s.ip() == norm.ip() && s.port() == norm.port()) {
                unique_v4.push(norm);
                if unique_v4.len() >= 2 {
                    break;
                }
            }
        }
        if unique_v4.is_empty() {
            return DualStunResult {
                public_ipv4: None,
                nat_type: NatType::Blocked,
            };
        }

        let mut slots: Vec<DualProbeSlot> = Vec::with_capacity(unique_v4.len());
        for srv in unique_v4 {
            let Some(mapped_target) =
                map_target_for_socket(&self.send_sock, self.is_dual_stack, srv)
            else {
                continue;
            };
            let mut tx_id = [0_u8; 16];
            if aws_rand::fill(&mut tx_id).is_err() {
                continue;
            }
            let (tx, rx) = oneshot::channel();
            {
                let Ok(mut guard) = self.state.lock() else {
                    continue;
                };
                let now = Instant::now();
                guard.prune(now);
                guard.recent_servers.insert(srv, now + RECENT_PROBE_GRACE);
                guard.pending.insert(
                    tx_id,
                    PendingProbe {
                        probe_server: srv,
                        tx,
                    },
                );
            }
            slots.push(DualProbeSlot {
                mapped_target,
                req: encode_probe_request(tx_id),
                rx: Some(rx),
                observed: None,
                _guard: PendingProbeGuard {
                    state: Arc::clone(&self.state),
                    tx_id,
                },
            });
        }
        if slots.is_empty() {
            return DualStunResult {
                public_ipv4: None,
                nat_type: NatType::Blocked,
            };
        }

        let started = Instant::now();
        let deadline = started + total_timeout;
        for (round_idx, &offset_ms) in DUAL_STUN_RETRANSMIT_OFFSETS_MS.iter().enumerate() {
            let send_at = started + Duration::from_millis(offset_ms);
            if send_at >= deadline {
                break;
            }
            if round_idx > 0 {
                let now = Instant::now();
                if send_at > now {
                    // Wait until retransmit tick while collecting any early responses.
                    let wait_until = send_at.min(deadline);
                    poll_probe_slots_until(&mut slots, wait_until).await;
                }
            }
            if slots.iter().all(|s| s.observed.is_some()) {
                break;
            }
            for slot in &slots {
                if slot.observed.is_none() {
                    let _ = self.send_sock.send_to(&slot.req, slot.mapped_target).await;
                }
            }
            let next_wait = DUAL_STUN_RETRANSMIT_OFFSETS_MS
                .get(round_idx + 1)
                .map_or(deadline, |&next_ms| {
                    (started + Duration::from_millis(next_ms)).min(deadline)
                });
            poll_probe_slots_until(&mut slots, next_wait).await;
            if slots.iter().all(|s| s.observed.is_some()) {
                break;
            }
        }

        let obs0 = slots.first().and_then(|s| s.observed);
        let obs1 = slots.get(1).and_then(|s| s.observed);
        match (obs0, obs1) {
            (Some(a), Some(b)) => {
                let nat_type = if a == b {
                    NatType::Cone
                } else {
                    NatType::Symmetric
                };
                DualStunResult {
                    public_ipv4: Some(a),
                    nat_type,
                }
            }
            (Some(a), None) => DualStunResult {
                public_ipv4: Some(a),
                nat_type: NatType::Unknown,
            },
            (None, Some(b)) => DualStunResult {
                public_ipv4: Some(b),
                nat_type: NatType::Unknown,
            },
            (None, None) => DualStunResult {
                public_ipv4: None,
                nat_type: NatType::Blocked,
            },
        }
    }

    /// Sends a single authenticated `CNHP` v3 (34B BE) UDP pinhole packet to each compatible
    /// non-virtual target immediately.
    pub async fn send_punch_once_v3(
        &self,
        targets: &[SocketAddr],
        lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
        sender_id: &[u8; 16],
        target_id: &[u8; 16],
    ) {
        let unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        for target in targets
            .iter()
            .copied()
            .filter(|t| !is_virtual_relay_addr(*t))
            .take(8)
        {
            let Some(mapped) = map_target_for_socket(&self.send_sock, self.is_dual_stack, target)
            else {
                continue;
            };
            let pkt = encode_punch_packet_v3(lan_discovery_key, sender_id, target_id, unix_secs);
            let _ = self.send_sock.send_to(&pkt, mapped).await;
        }
    }

    /// Sends 5 progressive authenticated `CNHP` v3 UDP hole-punch rounds (`[0, 50, 125, 250, 425] ms`)
    /// signed with `lan_discovery_key` (bound to `protocol_version`, `sender_id`, `target_id`, 10m bucket, and `nonce`).
    pub async fn send_punch_burst_v3(
        &self,
        targets: &[SocketAddr],
        lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
        sender_id: &[u8; 16],
        target_id: &[u8; 16],
    ) {
        let mut prev_ms = 0_u64;
        for &delay_ms in &PUNCH_BURST_DELAYS_MS {
            let wait_ms = delay_ms.saturating_sub(prev_ms);
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            prev_ms = delay_ms;
            self.send_punch_once_v3(targets, lan_discovery_key, sender_id, target_id)
                .await;
        }
    }
}

/// Inner physical UDP demultiplexer intercepting ONLY stateless `CNSR` STUN reflections and
/// authenticated `CNHP` v3 NAT punch probes while forwarding all QUIC datagrams to the outer
/// `sdr_udp_relay::SdrRelayMuxSocket` (`190 §3.2`).
#[derive(Debug)]
struct StunPunchDemuxSocket {
    inner: Arc<dyn AsyncUdpSocket>,
    state: Arc<Mutex<MuxState>>,
    unregistered_closed_drops: Arc<AtomicU64>,
}

impl StunPunchDemuxSocket {
    fn poll_inner_filtered(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut empty_spins = 0_usize;
        loop {
            let n = std::task::ready!(self.inner.poll_recv(cx, bufs, meta))?;
            let mut kept = 0_usize;
            for i in 0..n {
                let mut m = meta[i];
                // Drop any spoofed external UDP packet claiming the local virtual relay subnet.
                if is_virtual_relay_ip(m.addr.ip()) {
                    continue;
                }
                let total_len = m.len;
                let seg_stride = if m.stride == 0 {
                    total_len
                } else {
                    m.stride.min(total_len)
                };

                if seg_stride == 0 || seg_stride >= total_len {
                    let slice = &bufs[i][..total_len];
                    if self.is_intercepted_segment(slice, m.addr) {
                        continue;
                    }
                    if kept != i {
                        let (head, tail) = bufs.split_at_mut(i);
                        head[kept][..total_len].copy_from_slice(&tail[0][..total_len]);
                        meta[kept] = m;
                    }
                    kept += 1;
                    continue;
                }

                let mut kept_ranges: Vec<(usize, usize)> = Vec::new();
                let mut any_intercepted = false;
                let mut offset = 0_usize;
                while offset < total_len {
                    let end = (offset + seg_stride).min(total_len);
                    let seg = &bufs[i][offset..end];
                    if self.is_intercepted_segment(seg, m.addr) {
                        any_intercepted = true;
                    } else {
                        kept_ranges.push((offset, end));
                    }
                    offset = end;
                }
                if kept_ranges.is_empty() {
                    continue;
                }
                if !any_intercepted {
                    if kept != i {
                        let (head, tail) = bufs.split_at_mut(i);
                        head[kept][..total_len].copy_from_slice(&tail[0][..total_len]);
                        meta[kept] = m;
                    }
                    kept += 1;
                } else {
                    let mut compacted = Vec::with_capacity(total_len);
                    for (s, e) in kept_ranges {
                        compacted.extend_from_slice(&bufs[i][s..e]);
                    }
                    m.len = compacted.len();
                    if m.len <= m.stride {
                        m.stride = m.len;
                    }
                    bufs[kept][..m.len].copy_from_slice(&compacted);
                    meta[kept] = m;
                    kept += 1;
                }
            }
            if kept > 0 {
                return Poll::Ready(Ok(kept));
            }
            empty_spins += 1;
            if empty_spins >= MAX_EMPTY_RECV_SPINS {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
        }
    }

    fn try_handle_stun_response(&self, packet: &[u8], remote: SocketAddr) -> bool {
        if packet.len() != STUN_RESP_BYTES || &packet[..4] != STUN_RESP_MAGIC {
            return false;
        }
        let norm_remote = normalize_sockaddr(remote);
        let tx_id: [u8; 16] = match packet[24..40].try_into() {
            Ok(id) => id,
            Err(_) => return false,
        };
        let Ok(mut guard) = self.state.lock() else {
            return false;
        };
        let now = Instant::now();
        let known = guard.is_probe_server_known(norm_remote, now);
        if !known {
            return false;
        }
        let matches_pending = guard
            .pending
            .get(&tx_id)
            .is_some_and(|pending| pending.probe_server == norm_remote);
        if matches_pending {
            if let Ok(observed) = decode_probe_response(packet, &tx_id)
                && let Some(pending) = guard.pending.remove(&tx_id)
            {
                let _ = pending.tx.send(Ok(observed));
            }
        }
        true
    }

    fn try_handle_punch_v3(&self, seg: &[u8], remote: SocketAddr) {
        if seg.len() != PUNCH_V3_PACKET_BYTES
            || &seg[..4] != PUNCH_MAGIC
            || seg[4] != PUNCH_V3_VERSION
            || seg[5] != 0
            || u16::from_be_bytes([seg[6], seg[7]]) != CNIME_NET_PROTOCOL_VERSION
            || seg[8..10] != [0, 0]
        {
            return;
        }
        let Ok(nonce): Result<[u8; 8], _> = seg[10..18].try_into() else {
            return;
        };
        let Ok(mac): Result<[u8; 16], _> = seg[18..34].try_into() else {
            return;
        };
        let norm_remote = normalize_sockaddr(remote);
        let now = Instant::now();
        let unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        guard.prflx_listeners.retain(|l| !l.tx.is_closed());
        for listener in &mut guard.prflx_listeners {
            if listener.emitted.len() >= MAX_PRFLX_CANDIDATES {
                continue;
            }
            if !is_valid_prflx_addr(norm_remote, listener.allow_test_local) {
                continue;
            }
            if listener.emitted.contains(&norm_remote) {
                continue;
            }
            if now.saturating_duration_since(listener.rate_window_start) >= PRFLX_RATE_WINDOW {
                listener.rate_window_start = now;
                listener.rate_verifications = 0;
            }
            if listener.rate_verifications >= MAX_PRFLX_VERIFY_PER_WINDOW {
                continue;
            }
            listener.rate_verifications += 1;
            if !verify_punch_packet_v3(
                seg,
                &listener.lan_discovery_key,
                &listener.expected_sender_id,
                &listener.local_device_id,
                unix_secs,
            ) {
                continue;
            }
            while listener
                .replay_ring
                .front()
                .is_some_and(|(_, _, ts)| now.saturating_duration_since(*ts) > CNHP_V3_REPLAY_TTL)
            {
                listener.replay_ring.pop_front();
            }
            if listener
                .replay_ring
                .iter()
                .any(|(seen_mac, seen_nonce, _)| *seen_mac == mac && *seen_nonce == nonce)
            {
                continue;
            }
            if listener.replay_ring.len() >= CNHP_V3_REPLAY_CAP {
                listener.replay_ring.pop_front();
            }
            listener.replay_ring.push_back((mac, nonce, now));
            if listener.tx.try_send(norm_remote).is_ok() {
                listener.emitted.insert(norm_remote);
            }
        }
    }

    fn is_intercepted_segment(&self, seg: &[u8], remote: SocketAddr) -> bool {
        if seg.len() == STUN_RESP_BYTES
            && &seg[..4] == STUN_RESP_MAGIC
            && self.try_handle_stun_response(seg, remote)
        {
            return true;
        }
        if seg.len() == PUNCH_V3_PACKET_BYTES
            && &seg[..4] == PUNCH_MAGIC
            && seg[4] == PUNCH_V3_VERSION
        {
            self.try_handle_punch_v3(seg, remote);
            return true;
        }
        false
    }
}

impl AsyncUdpSocket for StunPunchDemuxSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Arc::clone(&self.inner).create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        // Any packet targeting an unregistered virtual relay slot (198.18.0.0/15:41890)
        // MUST NOT penetrate to the physical OS UDP socket.
        if is_virtual_relay_addr(transmit.destination)
            && transmit.destination.port() == VIRTUAL_RELAY_PORT
        {
            self.unregistered_closed_drops
                .fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        self.inner.try_send(transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        self.poll_inner_filtered(cx, bufs, meta)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }

    fn max_transmit_segments(&self) -> usize {
        self.inner.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }
}

/// Layered `quinn::AsyncUdpSocket` combining inner [`StunPunchDemuxSocket`] (STUN + `CNHP v3`)
/// with outer [`sdr_udp_relay::SdrRelayMuxSocket`] (1024-frame pooled virtual relay slots + exact
/// `RelayMuxSlotRegistry`).
#[derive(Debug)]
pub struct P2pStunMuxSocket {
    sdr_sock: Arc<SdrRelayMuxSocket>,
    #[cfg(test)]
    stun_inner: Arc<StunPunchDemuxSocket>,
}

impl P2pStunMuxSocket {
    pub fn bind(bind_addr: SocketAddr) -> io::Result<(Arc<Self>, P2pStunMuxHandle)> {
        let (std_sock, is_dual_stack) = match bind_addr {
            SocketAddr::V4(_) => {
                let sock = StdUdpSocket::bind(bind_addr)?;
                sock.set_nonblocking(true)?;
                (sock, false)
            }
            SocketAddr::V6(v6) => {
                let sock = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
                let dual_stack = if v6.ip().is_unspecified() {
                    sock.set_only_v6(false).is_ok()
                } else {
                    false
                };
                sock.set_nonblocking(true)?;
                sock.bind(&SockAddr::from(bind_addr))?;
                (StdUdpSocket::from(sock), dual_stack)
            }
        };
        let clone_std = std_sock.try_clone()?;
        let send_sock = Arc::new(TokioUdpSocket::from_std(clone_std)?);
        let inner = TokioRuntime.wrap_udp_socket(std_sock)?;
        let state = Arc::new(Mutex::new(MuxState::new()));
        let unregistered_closed_drops = Arc::new(AtomicU64::new(0));
        let stun_inner = Arc::new(StunPunchDemuxSocket {
            inner,
            state: Arc::clone(&state),
            unregistered_closed_drops: Arc::clone(&unregistered_closed_drops),
        });
        let (sdr_sock, sdr_mux) = SdrRelayMuxSocket::wrap_async_udp(
            Arc::clone(&stun_inner) as Arc<dyn AsyncUdpSocket>,
            is_dual_stack,
            PacketBufPool::new(),
            None,
        );
        let handle = P2pStunMuxHandle {
            send_sock,
            state,
            sdr_mux,
            slot_closers: Arc::new(Mutex::new(HashMap::new())),
            unregistered_closed_drops,
            is_dual_stack,
        };
        let sock = Arc::new(Self {
            sdr_sock,
            #[cfg(test)]
            stun_inner,
        });
        Ok((sock, handle))
    }

    #[cfg(test)]
    fn try_handle_punch_v3(&self, seg: &[u8], remote: SocketAddr) {
        self.stun_inner.try_handle_punch_v3(seg, remote);
    }
}

impl AsyncUdpSocket for P2pStunMuxSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Arc::clone(&self.sdr_sock).create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        self.sdr_sock.try_send(transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        self.sdr_sock.poll_recv(cx, bufs, meta)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.sdr_sock.local_addr()
    }

    fn may_fragment(&self) -> bool {
        self.sdr_sock.may_fragment()
    }

    fn max_transmit_segments(&self) -> usize {
        self.sdr_sock.max_transmit_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.sdr_sock.max_receive_segments()
    }
}

#[must_use]
fn compute_cnhp_v3_mac16(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    sender_id: &[u8; 16],
    target_id: &[u8; 16],
    bucket: u64,
    nonce: &[u8; 8],
) -> [u8; 16] {
    let key = Key::new(HMAC_SHA384, lan_discovery_key);
    let mut msg = [0_u8; 14 + 2 + 16 + 16 + 8 + 8];
    msg[0..14].copy_from_slice(CNHP_V3_DOMAIN);
    msg[14..16].copy_from_slice(&CNIME_NET_PROTOCOL_VERSION.to_be_bytes());
    msg[16..32].copy_from_slice(sender_id);
    msg[32..48].copy_from_slice(target_id);
    msg[48..56].copy_from_slice(&bucket.to_be_bytes());
    msg[56..64].copy_from_slice(nonce);
    let mac = sign(&key, &msg);
    let mut out = [0_u8; 16];
    out.copy_from_slice(&mac.as_ref()[..16]);
    out
}

/// Encodes a 34-byte Big-Endian authenticated `CNHP` v3 hole-punch packet:
/// `[0..4] "CNHP" | [4] 3 | [5] 0 | [6..8] u16_be(2) | [8..10] [0,0] | [10..18] nonce8 | [18..34] mac16`.
#[must_use]
pub fn encode_punch_packet_v3(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    sender_id: &[u8; 16],
    target_id: &[u8; 16],
    unix_secs: u64,
) -> [u8; PUNCH_V3_PACKET_BYTES] {
    let mut nonce = [0_u8; 8];
    let _ = aws_rand::fill(&mut nonce);
    let bucket = unix_secs / CNHP_V3_ROTATION_SECS;
    let mac = compute_cnhp_v3_mac16(lan_discovery_key, sender_id, target_id, bucket, &nonce);
    let mut buf = [0_u8; PUNCH_V3_PACKET_BYTES];
    buf[0..4].copy_from_slice(PUNCH_MAGIC);
    buf[4] = PUNCH_V3_VERSION;
    buf[5] = 0;
    buf[6..8].copy_from_slice(&CNIME_NET_PROTOCOL_VERSION.to_be_bytes());
    buf[8..10].copy_from_slice(&[0, 0]);
    buf[10..18].copy_from_slice(&nonce);
    buf[18..34].copy_from_slice(&mac);
    buf
}

/// Verifies a 34-byte authenticated `CNHP` v3 packet across `[bucket-1, bucket, bucket+1]` in
/// constant time.
#[must_use]
pub fn verify_punch_packet_v3(
    packet: &[u8],
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    expected_sender_id: &[u8; 16],
    expected_target_id: &[u8; 16],
    unix_secs: u64,
) -> bool {
    if packet.len() != PUNCH_V3_PACKET_BYTES
        || &packet[0..4] != PUNCH_MAGIC
        || packet[4] != PUNCH_V3_VERSION
        || packet[5] != 0
        || u16::from_be_bytes([packet[6], packet[7]]) != CNIME_NET_PROTOCOL_VERSION
        || packet[8..10] != [0, 0]
    {
        return false;
    }
    let Ok(nonce): Result<[u8; 8], _> = packet[10..18].try_into() else {
        return false;
    };
    let received_mac = &packet[18..34];
    let now_bucket = unix_secs / CNHP_V3_ROTATION_SECS;
    let buckets = [
        now_bucket.saturating_sub(1),
        now_bucket,
        now_bucket.saturating_add(1),
    ];
    let mut matched = false;
    for b in buckets {
        let expected = compute_cnhp_v3_mac16(
            lan_discovery_key,
            expected_sender_id,
            expected_target_id,
            b,
            &nonce,
        );
        if verify_slices_are_equal(&expected, received_mac).is_ok() {
            matched = true;
        }
    }
    matched
}

/// Validates observed `prflx` source addresses: rejects privileged ports (`< 1024`),
/// RFC 2544 `198.18.0.0/15`, loopback, unspecified, multicast, broadcast, and link-local ranges.
#[must_use]
pub fn is_valid_prflx_addr(addr: SocketAddr, allow_test_local: bool) -> bool {
    let norm = normalize_sockaddr(addr);
    if norm.port() < 1024 {
        return false;
    }
    let ip = norm.ip();
    if is_virtual_relay_ip(ip) || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => {
            let oct0 = v4.octets()[0];
            if oct0 == 0
                || oct0 >= 240
                || v4.is_broadcast()
                || v4.is_link_local()
                || (!allow_test_local && v4.is_loopback())
            {
                return false;
            }
            true
        }
        IpAddr::V6(v6) => {
            let is_ll = (v6.segments()[0] & 0xffc0) == 0xfe80;
            if is_ll || (!allow_test_local && v6.is_loopback()) {
                return false;
            }
            true
        }
    }
}

/// Resolves STUN server hostnames concurrently strictly to pure IPv4 (`A` records only) with a
/// bounded timeout, returning up to 2 distinct non-virtual IPv4 `SocketAddr`s (`docs/ime-relay-design.md` §4.2(1)).
pub async fn resolve_stun_addrs_v4_only(hosts: &[String]) -> Vec<SocketAddr> {
    let mut literal_hits: Vec<(usize, SocketAddr)> = Vec::new();
    let mut seen_literals: HashSet<SocketAddr> = HashSet::new();
    let mut seen_dns_hosts: HashSet<String> = HashSet::new();
    let mut dns_tasks: tokio::task::JoinSet<(usize, Vec<SocketAddr>)> = tokio::task::JoinSet::new();
    let mut spawned_dns = 0_usize;

    for (idx, raw) in hosts.iter().take(16).enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(sa) = trimmed.parse::<SocketAddr>() {
            let norm = normalize_sockaddr(sa);
            if norm.is_ipv4()
                && norm.port() != 0
                && !is_virtual_relay_addr(norm)
                && seen_literals.insert(norm)
            {
                literal_hits.push((idx, norm));
                if literal_hits.len() >= 2 && spawned_dns == 0 {
                    break;
                }
            }
            continue;
        }
        if spawned_dns >= 4 {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        if !seen_dns_hosts.insert(lower) {
            continue;
        }
        spawned_dns += 1;
        let owned = trimmed.to_owned();
        dns_tasks.spawn(async move {
            let v4s = match tokio::net::lookup_host(owned.as_str()).await {
                Ok(resolved) => resolved
                    .map(normalize_sockaddr)
                    .filter(|norm| norm.is_ipv4() && norm.port() != 0 && !is_virtual_relay_addr(*norm))
                    .collect(),
                Err(_) => Vec::new(),
            };
            (idx, v4s)
        });
    }

    let mut resolved_by_idx: Vec<(usize, Vec<SocketAddr>)> = literal_hits
        .into_iter()
        .map(|(idx, addr)| (idx, vec![addr]))
        .collect();
    if !dns_tasks.is_empty() {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(DUAL_STUN_TOTAL_TIMEOUT_MS);
        let timeout_fut = tokio::time::sleep_until(deadline);
        tokio::pin!(timeout_fut);
        loop {
            tokio::select! {
                biased;
                joined = dns_tasks.join_next() => {
                    match joined {
                        Some(Ok(entry)) => resolved_by_idx.push(entry),
                        Some(Err(_)) => {}
                        None => break,
                    }
                }
                () = &mut timeout_fut => {
                    dns_tasks.abort_all();
                    break;
                }
            }
        }
    }

    resolved_by_idx.sort_by_key(|(idx, _)| *idx);
    let mut out = Vec::with_capacity(2);
    for (_, addrs) in resolved_by_idx {
        for norm in addrs {
            if !out.contains(&norm) {
                out.push(norm);
                break;
            }
        }
        if out.len() >= 2 {
            break;
        }
    }
    out
}

struct DualProbeSlot {
    mapped_target: SocketAddr,
    req: [u8; 32],
    rx: Option<oneshot::Receiver<Result<SocketAddr, StunError>>>,
    observed: Option<SocketAddr>,
    _guard: PendingProbeGuard,
}

async fn poll_probe_slots_until(slots: &mut [DualProbeSlot], until: Instant) {
    loop {
        if slots.iter().all(|s| s.observed.is_some()) {
            return;
        }
        let Some(remaining) = until.checked_duration_since(Instant::now()) else {
            return;
        };
        if slots.len() == 1 {
            if let Some(rx) = slots[0].rx.as_mut() {
                match tokio::time::timeout(remaining, rx).await {
                    Ok(Ok(Ok(obs))) => {
                        slots[0].observed = Some(obs);
                        slots[0].rx = None;
                    }
                    Ok(_) => {
                        slots[0].rx = None;
                    }
                    Err(_) => return,
                }
            }
            return;
        }
        let (left, right) = slots.split_at_mut(1);
        let r0_active = left[0].rx.is_some();
        let r1_active = right[0].rx.is_some();
        if !r0_active && !r1_active {
            return;
        }
        let sleep_fut = tokio::time::sleep(remaining);
        tokio::pin!(sleep_fut);
        tokio::select! {
            () = &mut sleep_fut => return,
            res = async {
                match left[0].rx.as_mut() {
                    Some(rx) => rx.await,
                    None => std::future::pending().await,
                }
            }, if r0_active => {
                if let Ok(Ok(obs)) = res {
                    left[0].observed = Some(obs);
                }
                left[0].rx = None;
            }
            res = async {
                match right[0].rx.as_mut() {
                    Some(rx) => rx.await,
                    None => std::future::pending().await,
                }
            }, if r1_active => {
                if let Ok(Ok(obs)) = res {
                    right[0].observed = Some(obs);
                }
                right[0].rx = None;
            }
        }
    }
}

fn normalize_sockaddr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V4(_) => addr,
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => addr,
        },
    }
}

fn map_target_for_socket(
    sock: &TokioUdpSocket,
    is_dual_stack: bool,
    target: SocketAddr,
) -> Option<SocketAddr> {
    match (sock.local_addr().ok()?, target) {
        (SocketAddr::V4(_), SocketAddr::V4(_)) => Some(target),
        (SocketAddr::V6(_), SocketAddr::V6(_)) => Some(target),
        (SocketAddr::V6(_), SocketAddr::V4(v4)) if is_dual_stack => {
            Some(SocketAddr::new(IpAddr::V6(v4.ip().to_ipv6_mapped()), v4.port()))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::net::Ipv6Addr;
    use std::sync::atomic::AtomicUsize;
    use std::task::{Wake, Waker};

    struct CountWaker(AtomicUsize);
    impl Wake for CountWaker {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[tokio::test]
    async fn virtual_relay_subnet_and_monotonic_slot_allocation() {
        assert!(!is_virtual_relay_ip(IpAddr::V4(Ipv4Addr::new(198, 17, 255, 255))));
        assert!(is_virtual_relay_ip(IpAddr::V4(Ipv4Addr::new(198, 18, 0, 0))));
        assert!(is_virtual_relay_ip(IpAddr::V4(Ipv4Addr::new(198, 18, 12, 34))));
        assert!(is_virtual_relay_ip(IpAddr::V4(Ipv4Addr::new(198, 19, 255, 255))));
        assert!(!is_virtual_relay_ip(IpAddr::V4(Ipv4Addr::new(198, 20, 0, 0))));
        assert!(is_virtual_relay_addr(SocketAddr::new(
            IpAddr::V6(Ipv4Addr::new(198, 18, 0, 1).to_ipv6_mapped()),
            VIRTUAL_RELAY_PORT
        )));
        assert!(!is_virtual_relay_ip(IpAddr::V6(
            Ipv4Addr::new(198, 20, 0, 1).to_ipv6_mapped()
        )));
        assert!(!is_virtual_relay_ip(IpAddr::V6(
            "2001:db8::c612:1".parse::<Ipv6Addr>().unwrap()
        )));

        let (_sock, handle) =
            P2pStunMuxSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let s1 = handle.allocate_relay_slot().unwrap();
        assert_eq!(s1.slot_id(), 1);
        assert_eq!(
            s1.virtual_addr(),
            SocketAddr::from((Ipv4Addr::new(198, 18, 0, 1), VIRTUAL_RELAY_PORT))
        );
        let mut closed_rx = s1.subscribe_closed();
        assert!(!*closed_rx.borrow());
        drop(s1);
        assert!(*closed_rx.borrow_and_update());
        assert_eq!(handle.active_relay_slots(), 0);

        let s2 = handle.allocate_relay_slot().unwrap();
        assert_eq!(s2.slot_id(), 2, "cursor must advance monotonically");
        assert!(!handle.supports_target(s2.virtual_addr()));
        handle.close_all_relay_slots();
        assert_eq!(handle.active_relay_slots(), 0);
    }

    #[tokio::test]
    async fn try_send_gso_split_zero_segment_queue_full_no_wouldblock_and_closed_drops() {
        let (sock, handle) =
            P2pStunMuxSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let mut slot = handle.allocate_relay_slot().unwrap();
        let vaddr = slot.virtual_addr();
        // 1. GSO 4 x 1200B split (via zero-copy leased outbound channel).
        let mut out_rx = slot.take_leased_outbound_rx().unwrap();
        let batch = vec![0xAB_u8; 4800];
        let tx = Transmit {
            destination: vaddr,
            ecn: None,
            contents: &batch,
            segment_size: Some(1200),
            src_ip: None,
        };
        sock.try_send(&tx).expect("gso split must return Ok(())");
        for _ in 0..4 {
            assert_eq!(out_rx.try_recv().unwrap().len(), 1200);
        }
        assert!(out_rx.try_recv().is_err());

        // 2. Oversize (> 1500B) is dropped and counted; segment_size == Some(0) never panics.
        let oversize = vec![0xCD_u8; 1600];
        let tx_over = Transmit {
            destination: vaddr,
            ecn: None,
            contents: &oversize,
            segment_size: None,
            src_ip: None,
        };
        sock.try_send(&tx_over).expect("oversize must return Ok(())");
        assert_eq!(handle.relay_stats().tx_dropped_oversize, 1);

        let small_zero = vec![0xEE_u8; 4];
        let tx_zero = Transmit {
            destination: vaddr,
            ecn: None,
            contents: &small_zero,
            segment_size: Some(0),
            src_ip: None,
        };
        sock.try_send(&tx_zero).expect("Some(0) must not panic");
        while out_rx.try_recv().is_ok() {}

        // 3. Filling bounded 1024-frame queue never returns WouldBlock; extra frames drop with Ok(()).
        let base_full = handle.relay_stats().tx_dropped_full;
        let pkt = vec![0x11_u8; 64];
        let tx_one = Transmit {
            destination: vaddr,
            ecn: None,
            contents: &pkt,
            segment_size: None,
            src_ip: None,
        };
        for _ in 0..(MAX_RELAY_SLOT_TX_FRAMES + 5) {
            sock.try_send(&tx_one).expect("full queue must return Ok(())");
        }
        assert_eq!(handle.relay_stats().tx_dropped_full - base_full, 5);
        for _ in 0..MAX_RELAY_SLOT_TX_FRAMES {
            assert_eq!(out_rx.try_recv().unwrap().len(), 64);
        }

        // 4. Dropped/missing slot never penetrates to real UDP socket and returns Ok(()).
        drop(slot);
        let missing_vaddr = SocketAddr::from((Ipv4Addr::new(198, 18, 99, 99), VIRTUAL_RELAY_PORT));
        sock.try_send(&Transmit {
            destination: vaddr,
            ecn: None,
            contents: &pkt,
            segment_size: None,
            src_ip: None,
        })
        .expect("closed slot must return Ok(())");
        sock.try_send(&Transmit {
            destination: missing_vaddr,
            ecn: None,
            contents: &pkt,
            segment_size: None,
            src_ip: None,
        })
        .expect("missing slot must return Ok(())");
        assert_eq!(handle.relay_stats().tx_dropped_closed, 2);

        // 5. probe_public_addr rejects virtual relay addresses.
        assert!(
            handle
                .probe_public_addr(missing_vaddr, Duration::from_millis(50))
                .await
                .is_err()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn poll_recv_dual_stack_mapped_addr_and_waker_no_lost_wakeup() {
        let (sock, handle) =
            P2pStunMuxSocket::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))).unwrap();
        let slot = handle.allocate_relay_slot().unwrap();
        let vaddr = slot.virtual_addr();
        if handle.is_dual_stack() {
            assert!(matches!(vaddr, SocketAddr::V6(v6) if v6.ip().to_ipv4_mapped().is_some()));
        } else {
            assert!(matches!(vaddr, SocketAddr::V4(_)));
        }
        assert!(is_virtual_relay_addr(vaddr));

        // Verify try_send accepts IPv4-mapped IPv6 destination on the dual-stack slot.
        let mut slot_rx_check = slot;
        let mut out_rx = slot_rx_check.take_leased_outbound_rx().unwrap();
        sock.try_send(&Transmit {
            destination: vaddr,
            ecn: None,
            contents: b"dual-tx",
            segment_size: None,
            src_ip: None,
        })
        .unwrap();
        assert_eq!(out_rx.try_recv().unwrap().as_slice(), b"dual-tx");

        // Verify waker registration before returning Pending catches immediate concurrent injects.
        let wake_count = Arc::new(CountWaker(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&wake_count));
        let mut cx = Context::from_waker(&waker);
        let mut storage = [0_u8; 2048];
        let mut meta = [RecvMeta::default(); 1];
        {
            let mut bufs = [IoSliceMut::new(&mut storage)];
            assert!(matches!(sock.poll_recv(&mut cx, &mut bufs, &mut meta), Poll::Pending));
        }
        assert!(slot_rx_check.inject_inbound(b"dual-rx".to_vec()));
        assert!(wake_count.0.load(Ordering::Relaxed) >= 1);
        {
            let mut bufs = [IoSliceMut::new(&mut storage)];
            let n = match sock.poll_recv(&mut cx, &mut bufs, &mut meta) {
                Poll::Ready(Ok(n)) => n,
                other => panic!("expected Ready(Ok(1)), got {other:?}"),
            };
            assert_eq!(n, 1);
            assert_eq!(meta[0].addr, vaddr);
            assert_eq!(&bufs[0][..meta[0].len], b"dual-rx");
        }

        // High-concurrency multi-round waker stress test (no lost wakeup).
        let rounds = 64_usize;
        let sender_slot = slot_rx_check;
        let producer = tokio::spawn(async move {
            for i in 0..rounds {
                tokio::task::yield_now().await;
                let msg = format!("pkt-{i}").into_bytes();
                while !sender_slot.inject_inbound(msg.clone()) {
                    tokio::task::yield_now().await;
                }
            }
            // Keep the slot guard alive until the consumer finishes draining all packets,
            // since dropping `RelaySlotGuard` intentionally purges unread queued frames.
            sender_slot
        });
        let mut got = 0_usize;
        let drain_res = tokio::time::timeout(Duration::from_secs(5), async {
            while got < rounds {
                let sock_ref = Arc::clone(&sock);
                let n = std::future::poll_fn(|cx| {
                    let mut tmp = [0_u8; 2048];
                    let mut bufs = [IoSliceMut::new(&mut tmp)];
                    let mut metas = [RecvMeta::default(); 1];
                    sock_ref.poll_recv(cx, &mut bufs, &mut metas)
                })
                .await
                .unwrap();
                got += n;
            }
        })
        .await;
        assert!(
            drain_res.is_ok(),
            "poll_recv timed out at got={got}/{rounds}, wake_count={}, producer_done={}, stats={:?}",
            wake_count.0.load(Ordering::Relaxed),
            producer.is_finished(),
            handle.relay_stats(),
        );
        let sender_slot = producer.await.unwrap();
        assert_eq!(got, rounds);
        // Dropping the slot purges any residual unread frame and zeroes active_relay_slots.
        assert!(sender_slot.inject_inbound(b"residual".to_vec()));
        drop(sender_slot);
        assert_eq!(handle.active_relay_slots(), 0);
    }

    #[tokio::test]
    async fn send_punch_burst_v3_uses_five_round_425ms_schedule_skips_virtual_addrs_and_blocks_replay() {
        let (sock, handle) =
            P2pStunMuxSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let target_sock = TokioUdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let target_addr = target_sock.local_addr().unwrap();
        let key = [0x44_u8; LAN_DISCOVERY_KEY_BYTES];
        let sender_id = [0x11_u8; 16];
        let target_id = [0x22_u8; 16];

        let recv_task = tokio::spawn(async move {
            let mut timestamps = Vec::new();
            let mut buf = [0_u8; 64];
            let now_s = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs();
            for _ in 0..5 {
                let (n, _) = tokio::time::timeout(Duration::from_secs(2), target_sock.recv_from(&mut buf))
                    .await
                    .expect("expected 5 punch packets")
                    .unwrap();
                assert_eq!(n, PUNCH_V3_PACKET_BYTES);
                assert_eq!(&buf[..8], &[b'C', b'N', b'H', b'P', 3, 0, 0, 2]);
                assert!(verify_punch_packet_v3(&buf[..n], &key, &sender_id, &target_id, now_s));
                timestamps.push(Instant::now());
            }
            timestamps
        });

        let mut targets: Vec<SocketAddr> = (1..=8_u8)
            .map(|i| SocketAddr::from((Ipv4Addr::new(198, 18, 0, i), VIRTUAL_RELAY_PORT)))
            .collect();
        targets.push(target_addr);

        let start = Instant::now();
        handle
            .send_punch_burst_v3(&targets, &key, &sender_id, &target_id)
            .await;
        let elapsed = start.elapsed();
        let ts = recv_task.await.unwrap();
        assert_eq!(ts.len(), 5);
        assert!(
            elapsed >= Duration::from_millis(380),
            "5-round burst finished too fast: {elapsed:?}"
        );

        // Verify CNHP v3 replay ring blocks replaying the same packet from a spoofed second port.
        let (_guard, mut prflx_rx) = handle.register_prflx_listener(key, sender_id, target_id, true);
        let now_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let pkt = encode_punch_packet_v3(&key, &sender_id, &target_id, now_s);
        let src1 = SocketAddr::from((Ipv4Addr::LOCALHOST, 45001));
        let src2 = SocketAddr::from((Ipv4Addr::LOCALHOST, 45002));
        sock.try_handle_punch_v3(&pkt, src1);
        assert_eq!(prflx_rx.try_recv().ok(), Some(src1));
        // Replaying exact same packet from a different spoofed source MUST be dropped by replay ring!
        sock.try_handle_punch_v3(&pkt, src2);
        assert!(prflx_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn resolve_stun_addrs_v4_only_filters_v6_virtual_dedups_and_preserves_order() {
        let hosts = vec![
            "[::1]:3478".to_owned(),
            "198.18.0.1:3478".to_owned(),
            "203.0.113.10:3478".to_owned(),
            "203.0.113.10:3478".to_owned(),
            "198.51.100.20:3478".to_owned(),
            "192.0.2.30:3478".to_owned(),
        ];
        let resolved = resolve_stun_addrs_v4_only(&hosts).await;
        assert_eq!(
            resolved,
            vec![
                "203.0.113.10:3478".parse::<SocketAddr>().unwrap(),
                "198.51.100.20:3478".parse::<SocketAddr>().unwrap(),
            ]
        );
    }
}
