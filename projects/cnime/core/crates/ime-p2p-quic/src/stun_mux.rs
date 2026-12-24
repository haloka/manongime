#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use aws_lc_rs::rand as aws_rand;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, Runtime as QuinnRuntime, TokioRuntime, UdpPoller};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tokio::net::UdpSocket as TokioUdpSocket;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::relay_ws::{MAX_RELAY_DATAGRAM_BYTES, RelayError, RelayWsConn};
use crate::stun_probe::{
    STUN_RESP_BYTES, STUN_RESP_MAGIC, StunError, decode_probe_response, encode_probe_request,
};

pub const PUNCH_MAGIC: &[u8; 4] = b"CNHP";
pub const PUNCH_VERSION: u8 = 1;
pub const PUNCH_PACKET_BYTES: usize = 16;
pub const VIRTUAL_RELAY_PORT: u16 = 41890;
pub const MAX_RELAY_SLOTS_PER_SOCKET: usize = 16;
pub const MAX_RELAY_SLOT_TX_FRAMES: usize = 64;
pub const MAX_RELAY_SLOT_RX_FRAMES: usize = 64;
pub const PUNCH_BURST_DELAYS_MS: [u64; 5] = [0, 50, 125, 250, 425];
const MAX_RELAY_GLOBAL_RX_FRAMES: usize = 512;
const MAX_RELAY_SLOT_ID: u16 = 65534;
const RECENT_PROBE_GRACE: Duration = Duration::from_secs(30);
const MAX_EMPTY_RECV_SPINS: usize = 8;

/// Returns `true` for RFC 2544 benchmarking addresses (`198.18.0.0/15` and IPv4-mapped IPv6
/// `::ffff:198.18.0.0/111`) reserved exclusively for local virtual WSS relay slots.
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RelayStatsSnapshot {
    pub tx_dropped_full: u64,
    pub tx_dropped_closed: u64,
    pub tx_dropped_oversize: u64,
    pub rx_dropped_full: u64,
    pub rx_dropped_oversize: u64,
}

#[derive(Debug, Default)]
struct RelayStats {
    tx_dropped_full: AtomicU64,
    tx_dropped_closed: AtomicU64,
    tx_dropped_oversize: AtomicU64,
    rx_dropped_full: AtomicU64,
    rx_dropped_oversize: AtomicU64,
}

impl RelayStats {
    fn snapshot(&self) -> RelayStatsSnapshot {
        RelayStatsSnapshot {
            tx_dropped_full: self.tx_dropped_full.load(Ordering::Relaxed),
            tx_dropped_closed: self.tx_dropped_closed.load(Ordering::Relaxed),
            tx_dropped_oversize: self.tx_dropped_oversize.load(Ordering::Relaxed),
            rx_dropped_full: self.rx_dropped_full.load(Ordering::Relaxed),
            rx_dropped_oversize: self.rx_dropped_oversize.load(Ordering::Relaxed),
        }
    }
}

struct RelaySlotEntry {
    mapped_addr: SocketAddr,
    out_tx: mpsc::Sender<Vec<u8>>,
    closed_tx: watch::Sender<bool>,
    rx_queued: usize,
}

struct RelayInner {
    next_slot_cursor: u16,
    slots: HashMap<u16, RelaySlotEntry>,
    addr_to_slot: HashMap<SocketAddr, u16>,
    rx_queue: VecDeque<(u16, SocketAddr, Vec<u8>)>,
    recv_waker: Option<Waker>,
}

impl std::fmt::Debug for RelayInner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayInner")
            .field("next_slot_cursor", &self.next_slot_cursor)
            .field("active_slots", &self.slots.len())
            .field("rx_queue_len", &self.rx_queue.len())
            .finish()
    }
}

#[derive(Debug)]
pub(crate) struct RelayState {
    mu: Mutex<RelayInner>,
    is_dual_stack: bool,
    stats: RelayStats,
}

impl RelayState {
    fn new(is_dual_stack: bool) -> Self {
        Self {
            mu: Mutex::new(RelayInner {
                next_slot_cursor: 1,
                slots: HashMap::new(),
                addr_to_slot: HashMap::new(),
                rx_queue: VecDeque::new(),
                recv_waker: None,
            }),
            is_dual_stack,
            stats: RelayStats::default(),
        }
    }

    pub(crate) fn inject_inbound(&self, slot_id: u16, pkt: Vec<u8>) -> bool {
        if pkt.is_empty() {
            return false;
        }
        if pkt.len() > MAX_RELAY_DATAGRAM_BYTES {
            self.stats
                .rx_dropped_oversize
                .fetch_add(1, Ordering::Relaxed);
            return false;
        }
        let waker_to_wake = {
            let Ok(mut guard) = self.mu.lock() else {
                return false;
            };
            let global_len = guard.rx_queue.len();
            let Some(entry) = guard.slots.get_mut(&slot_id) else {
                return false;
            };
            if entry.rx_queued >= MAX_RELAY_SLOT_RX_FRAMES
                || global_len >= MAX_RELAY_GLOBAL_RX_FRAMES
            {
                self.stats.rx_dropped_full.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            let mapped_addr = entry.mapped_addr;
            entry.rx_queued += 1;
            guard.rx_queue.push_back((slot_id, mapped_addr, pkt));
            guard.recv_waker.take()
        };
        if let Some(waker) = waker_to_wake {
            waker.wake();
        }
        true
    }

    fn close_slot(&self, slot_id: u16, expected_norm_addr: Option<SocketAddr>) {
        let closed_tx = {
            let Ok(mut guard) = self.mu.lock() else {
                return;
            };
            let Some(entry) = guard.slots.remove(&slot_id) else {
                return;
            };
            if let Some(norm) = expected_norm_addr {
                if guard.addr_to_slot.get(&norm) == Some(&slot_id) {
                    guard.addr_to_slot.remove(&norm);
                }
            } else {
                guard.addr_to_slot.retain(|_, &mut id| id != slot_id);
            }
            guard.rx_queue.retain(|(id, _, _)| *id != slot_id);
            entry.closed_tx
        };
        let _ = closed_tx.send(true);
    }

    fn close_slot_for_addr(&self, addr: SocketAddr) {
        let norm = normalize_sockaddr(addr);
        let closed_tx = {
            let Ok(mut guard) = self.mu.lock() else {
                return;
            };
            let Some(slot_id) = guard.addr_to_slot.remove(&norm) else {
                return;
            };
            guard.rx_queue.retain(|(id, _, _)| *id != slot_id);
            guard.slots.remove(&slot_id).map(|e| e.closed_tx)
        };
        if let Some(tx) = closed_tx {
            let _ = tx.send(true);
        }
    }

    fn close_all_slots(&self) {
        let senders: Vec<watch::Sender<bool>> = {
            let Ok(mut guard) = self.mu.lock() else {
                return;
            };
            guard.addr_to_slot.clear();
            guard.rx_queue.clear();
            guard.slots.drain().map(|(_, e)| e.closed_tx).collect()
        };
        for tx in senders {
            let _ = tx.send(true);
        }
    }
}

/// RAII guard for a virtual relay slot (`198.18.hi.lo:41890`).
/// Dropping this guard immediately reclaims the slot, purges queued inbound frames,
/// closes the outbound channel, and notifies `subscribe_closed()`.
pub struct RelaySlotGuard {
    slot_id: u16,
    norm_addr: SocketAddr,
    mapped_addr: SocketAddr,
    relay: Arc<RelayState>,
    out_rx: Option<mpsc::Receiver<Vec<u8>>>,
    closed_rx: watch::Receiver<bool>,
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
    }

    pub fn take_outbound_rx(&mut self) -> Option<mpsc::Receiver<Vec<u8>>> {
        self.out_rx.take()
    }

    pub fn inject_inbound(&self, pkt: Vec<u8>) -> bool {
        self.relay.inject_inbound(self.slot_id, pkt)
    }

    pub fn close(&self) {
        self.relay.close_slot(self.slot_id, Some(self.norm_addr));
    }
}

impl Drop for RelaySlotGuard {
    fn drop(&mut self) {
        self.close();
    }
}

/// Spawns a full-duplex bridge task pumping QUIC ciphertext datagrams between a `RelayWsConn`
/// and the virtual relay slot owned by `slot`. Dropping or cancelling the slot immediately tears
/// down the bridge and reclaims the virtual address.
pub fn spawn_relay_bridge(
    mux: P2pStunMuxHandle,
    mut slot: RelaySlotGuard,
    mut ws: RelayWsConn,
    cancel_rx: watch::Receiver<bool>,
) -> JoinHandle<Result<(), RelayError>> {
    let slot_id = slot.slot_id();
    let closed_rx = slot.subscribe_closed();
    let out_rx = slot.take_outbound_rx();
    let relay_state = Arc::clone(&mux.relay);
    tokio::spawn(async move {
        let _slot = slot;
        let Some(out_rx) = out_rx else {
            return Err(RelayError::Protocol(
                "relay slot outbound channel already taken".to_owned(),
            ));
        };
        ws.pump(relay_state, slot_id, out_rx, closed_rx, cancel_rx)
            .await
    })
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
}

impl MuxState {
    fn new() -> Self {
        Self {
            pending: HashMap::new(),
            recent_servers: HashMap::new(),
        }
    }

    fn prune(&mut self, now: Instant) {
        self.recent_servers.retain(|_, exp| *exp > now);
        self.pending.retain(|_, entry| !entry.tx.is_closed());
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

/// Shared handle to send STUN-lite probes, NAT punch bursts, and manage virtual relay slots
/// on the exact UDP socket owned by a `quinn::Endpoint`.
#[derive(Clone)]
pub struct P2pStunMuxHandle {
    send_sock: Arc<TokioUdpSocket>,
    state: Arc<Mutex<MuxState>>,
    relay: Arc<RelayState>,
    is_dual_stack: bool,
}

impl P2pStunMuxHandle {
    #[must_use]
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.send_sock.local_addr()
    }

    #[must_use]
    pub fn is_dual_stack(&self) -> bool {
        self.is_dual_stack
    }

    #[must_use]
    pub fn supports_target(&self, target: SocketAddr) -> bool {
        if is_virtual_relay_addr(target) {
            return false;
        }
        map_target_for_socket(&self.send_sock, self.is_dual_stack, target).is_some()
    }

    /// Allocates a monotonically assigned virtual relay slot in `198.18.0.0/16:41890`.
    pub fn allocate_relay_slot(&self) -> io::Result<RelaySlotGuard> {
        let mut guard = self
            .relay
            .mu
            .lock()
            .map_err(|_| io::Error::other("relay mux state poisoned"))?;
        if guard.slots.len() >= MAX_RELAY_SLOTS_PER_SOCKET {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "max virtual relay slots reached",
            ));
        }
        let mut allocated = None;
        for _ in 0..MAX_RELAY_SLOT_ID {
            let candidate = guard.next_slot_cursor;
            guard.next_slot_cursor = if candidate >= MAX_RELAY_SLOT_ID {
                1
            } else {
                candidate + 1
            };
            if !guard.slots.contains_key(&candidate) {
                allocated = Some(candidate);
                break;
            }
        }
        let slot_id = allocated.ok_or_else(|| {
            io::Error::new(io::ErrorKind::AddrInUse, "no virtual relay slots available")
        })?;
        let v4 = Ipv4Addr::new(198, 18, (slot_id >> 8) as u8, slot_id as u8);
        let norm_addr = SocketAddr::new(IpAddr::V4(v4), VIRTUAL_RELAY_PORT);
        let mapped_addr = if self.relay.is_dual_stack {
            SocketAddr::new(IpAddr::V6(v4.to_ipv6_mapped()), VIRTUAL_RELAY_PORT)
        } else {
            norm_addr
        };
        let (out_tx, out_rx) = mpsc::channel(MAX_RELAY_SLOT_TX_FRAMES);
        let (closed_tx, closed_rx) = watch::channel(false);
        guard.slots.insert(
            slot_id,
            RelaySlotEntry {
                mapped_addr,
                out_tx,
                closed_tx,
                rx_queued: 0,
            },
        );
        guard.addr_to_slot.insert(norm_addr, slot_id);
        Ok(RelaySlotGuard {
            slot_id,
            norm_addr,
            mapped_addr,
            relay: Arc::clone(&self.relay),
            out_rx: Some(out_rx),
            closed_rx,
        })
    }

    pub fn close_relay_slot_for_addr(&self, addr: SocketAddr) {
        self.relay.close_slot_for_addr(addr);
    }

    pub fn close_all_relay_slots(&self) {
        self.relay.close_all_slots();
    }

    #[must_use]
    pub fn active_relay_slots(&self) -> usize {
        self.relay.mu.lock().map(|g| g.slots.len()).unwrap_or(0)
    }

    #[must_use]
    pub fn relay_stats(&self) -> RelayStatsSnapshot {
        self.relay.stats.snapshot()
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

    /// Sends 5 progressive `CNHP` UDP hole-punch rounds (`[0, 50, 125, 250, 425] ms`)
    /// per compatible non-virtual target from the shared QUIC port.
    pub async fn send_punch_burst(&self, targets: &[SocketAddr]) {
        let pkt = encode_punch_packet();
        let mut prev_ms = 0_u64;
        for &delay_ms in &PUNCH_BURST_DELAYS_MS {
            let wait_ms = delay_ms.saturating_sub(prev_ms);
            if wait_ms > 0 {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
            }
            prev_ms = delay_ms;
            for target in targets
                .iter()
                .copied()
                .filter(|t| !is_virtual_relay_addr(*t))
                .take(8)
            {
                let Some(mapped) =
                    map_target_for_socket(&self.send_sock, self.is_dual_stack, target)
                else {
                    continue;
                };
                let _ = self.send_sock.send_to(&pkt, mapped).await;
            }
        }
    }
}

/// Custom `quinn::AsyncUdpSocket` multiplexing stateless `CNSR` STUN reflections, `CNHP` NAT
/// punch probes, and virtual `198.18.0.0/15` WSS relay slots with QUIC traffic on one port.
#[derive(Debug)]
pub struct P2pStunMuxSocket {
    inner: Arc<dyn AsyncUdpSocket>,
    state: Arc<Mutex<MuxState>>,
    relay: Arc<RelayState>,
    poll_relay_first: AtomicBool,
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
        let relay = Arc::new(RelayState::new(is_dual_stack));
        let handle = P2pStunMuxHandle {
            send_sock,
            state: Arc::clone(&state),
            relay: Arc::clone(&relay),
            is_dual_stack,
        };
        let sock = Arc::new(Self {
            inner,
            state,
            relay,
            poll_relay_first: AtomicBool::new(false),
        });
        Ok((sock, handle))
    }

    fn send_to_relay_slot(&self, norm_dest: SocketAddr, transmit: &Transmit) {
        let contents = transmit.contents;
        if contents.is_empty() {
            return;
        }
        let seg_size = transmit
            .segment_size
            .filter(|&s| s > 0)
            .unwrap_or(contents.len());
        let out_tx = {
            let Ok(guard) = self.relay.mu.lock() else {
                self.relay
                    .stats
                    .tx_dropped_closed
                    .fetch_add(1, Ordering::Relaxed);
                return;
            };
            let Some(&slot_id) = guard.addr_to_slot.get(&norm_dest) else {
                self.relay
                    .stats
                    .tx_dropped_closed
                    .fetch_add(1, Ordering::Relaxed);
                return;
            };
            let Some(entry) = guard.slots.get(&slot_id) else {
                self.relay
                    .stats
                    .tx_dropped_closed
                    .fetch_add(1, Ordering::Relaxed);
                return;
            };
            entry.out_tx.clone()
        };
        for seg in contents.chunks(seg_size) {
            if seg.is_empty() {
                continue;
            }
            if seg.len() > MAX_RELAY_DATAGRAM_BYTES {
                self.relay
                    .stats
                    .tx_dropped_oversize
                    .fetch_add(1, Ordering::Relaxed);
                continue;
            }
            match out_tx.try_send(seg.to_vec()) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.relay
                        .stats
                        .tx_dropped_full
                        .fetch_add(1, Ordering::Relaxed);
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    self.relay
                        .stats
                        .tx_dropped_closed
                        .fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    fn try_drain_relay_locked(
        guard: &mut RelayInner,
        stats: &RelayStats,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> usize {
        let mut kept = 0_usize;
        while kept < bufs.len() && kept < meta.len() {
            let Some((slot_id, mapped_addr, pkt)) = guard.rx_queue.pop_front() else {
                break;
            };
            if let Some(entry) = guard.slots.get_mut(&slot_id) {
                entry.rx_queued = entry.rx_queued.saturating_sub(1);
            }
            if pkt.len() > bufs[kept].len() {
                stats.rx_dropped_oversize.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let len = pkt.len();
            bufs[kept][..len].copy_from_slice(&pkt);
            meta[kept] = RecvMeta {
                addr: mapped_addr,
                len,
                stride: len,
                ecn: None,
                dst_ip: None,
            };
            kept += 1;
        }
        kept
    }

    fn try_drain_relay(&self, bufs: &mut [IoSliceMut<'_>], meta: &mut [RecvMeta]) -> Option<usize> {
        let mut guard = self.relay.mu.lock().ok()?;
        let kept = Self::try_drain_relay_locked(&mut guard, &self.relay.stats, bufs, meta);
        (kept > 0).then_some(kept)
    }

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

                // Coalesced UDP_GRO batch (tail segment may be shorter than `seg_stride`):
                // inspect each segment once without short-circuit side effects and compact any kept QUIC segments.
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
                // Bound work per poll so an unauthenticated CNHP flood cannot starve the executor.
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
            // Validate integrity BEFORE removing pending entry so one corrupted packet cannot cancel a live probe.
            if let Ok(observed) = decode_probe_response(packet, &tx_id) {
                if let Some(pending) = guard.pending.remove(&tx_id) {
                    let _ = pending.tx.send(Ok(observed));
                }
            }
        }
        // Absorb any CNSR coming from a known STUN probe server so quinn never logs corrupt short-header drops.
        true
    }

    fn is_intercepted_segment(&self, seg: &[u8], remote: SocketAddr) -> bool {
        if seg.len() == STUN_RESP_BYTES
            && &seg[..4] == STUN_RESP_MAGIC
            && self.try_handle_stun_response(seg, remote)
        {
            return true;
        }
        seg.len() == PUNCH_PACKET_BYTES && &seg[..4] == PUNCH_MAGIC
    }
}

impl AsyncUdpSocket for P2pStunMuxSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        self.inner.clone().create_io_poller()
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        let norm_dest = normalize_sockaddr(transmit.destination);
        if is_virtual_relay_ip(norm_dest.ip()) {
            self.send_to_relay_slot(norm_dest, transmit);
            // NEVER penetrate to the real OS UDP socket and NEVER return WouldBlock (which would
            // spin quinn at 100% CPU because the OS UDP poller remains writable).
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
        let relay_first = self.poll_relay_first.fetch_xor(true, Ordering::Relaxed);
        if relay_first {
            if let Some(kept) = self.try_drain_relay(bufs, meta) {
                return Poll::Ready(Ok(kept));
            }
            if let Poll::Ready(res) = self.poll_inner_filtered(cx, bufs, meta) {
                return Poll::Ready(res);
            }
        } else {
            if let Poll::Ready(res) = self.poll_inner_filtered(cx, bufs, meta) {
                return Poll::Ready(res);
            }
            if let Some(kept) = self.try_drain_relay(bufs, meta) {
                return Poll::Ready(Ok(kept));
            }
        }

        // Lost-wakeup barrier: register `cx.waker()` and re-check `rx_queue` under the same lock
        // after `poll_inner_filtered` has already registered with the OS socket (or self-woken).
        if let Ok(mut guard) = self.relay.mu.lock() {
            guard.recv_waker = Some(cx.waker().clone());
            let kept = Self::try_drain_relay_locked(&mut guard, &self.relay.stats, bufs, meta);
            if kept > 0 {
                guard.recv_waker = None;
                return Poll::Ready(Ok(kept));
            }
        }
        Poll::Pending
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

#[must_use]
pub fn encode_punch_packet() -> [u8; PUNCH_PACKET_BYTES] {
    let mut buf = [0_u8; PUNCH_PACKET_BYTES];
    buf[0..4].copy_from_slice(PUNCH_MAGIC);
    buf[4] = PUNCH_VERSION;
    let _ = aws_rand::fill(&mut buf[8..16]);
    buf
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
        let mut out_rx = slot.take_outbound_rx().unwrap();

        // 1. GSO 4 x 1200B split.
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

        // 2. segment_size == Some(0) must NOT panic and oversize (> 2048B) is dropped and counted.
        let tx_zero = Transmit {
            destination: vaddr,
            ecn: None,
            contents: &batch,
            segment_size: Some(0),
            src_ip: None,
        };
        sock.try_send(&tx_zero).expect("Some(0) must not panic");
        assert_eq!(handle.relay_stats().tx_dropped_oversize, 1);

        // 3. Filling bounded 64-frame queue never returns WouldBlock; 65th frame drops with Ok(()).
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
        assert_eq!(handle.relay_stats().tx_dropped_full, 5);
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
        let mut out_rx = slot_rx_check.take_outbound_rx().unwrap();
        sock.try_send(&Transmit {
            destination: vaddr,
            ecn: None,
            contents: b"dual-tx",
            segment_size: None,
            src_ip: None,
        })
        .unwrap();
        assert_eq!(out_rx.try_recv().unwrap(), b"dual-tx");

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
            "poll_recv timed out at got={got}/{rounds}, wake_count={}, producer_done={}, rx_len={}, has_waker={}, stats={:?}",
            wake_count.0.load(Ordering::Relaxed),
            producer.is_finished(),
            handle.relay.mu.lock().unwrap().rx_queue.len(),
            handle.relay.mu.lock().unwrap().recv_waker.is_some(),
            handle.relay_stats(),
        );
        let sender_slot = producer.await.unwrap();
        assert_eq!(got, rounds);
        // Dropping the slot purges any residual unread frame and zeroes active_relay_slots.
        assert!(sender_slot.inject_inbound(b"residual".to_vec()));
        drop(sender_slot);
        assert_eq!(handle.active_relay_slots(), 0);
        assert_eq!(handle.relay.mu.lock().unwrap().rx_queue.len(), 0);
    }

    #[tokio::test]
    async fn send_punch_burst_uses_five_round_425ms_schedule_and_skips_virtual_addrs() {
        let (_sock, handle) =
            P2pStunMuxSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let target_sock = TokioUdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let target_addr = target_sock.local_addr().unwrap();

        let recv_task = tokio::spawn(async move {
            let mut timestamps = Vec::new();
            let mut buf = [0_u8; 64];
            for _ in 0..5 {
                let (n, _) = tokio::time::timeout(Duration::from_secs(2), target_sock.recv_from(&mut buf))
                    .await
                    .expect("expected 5 punch packets")
                    .unwrap();
                assert_eq!(n, PUNCH_PACKET_BYTES);
                assert_eq!(&buf[..4], PUNCH_MAGIC);
                timestamps.push(Instant::now());
            }
            timestamps
        });

        let mut targets: Vec<SocketAddr> = (1..=8_u8)
            .map(|i| SocketAddr::from((Ipv4Addr::new(198, 18, 0, i), VIRTUAL_RELAY_PORT)))
            .collect();
        targets.push(target_addr);

        let start = Instant::now();
        handle.send_punch_burst(&targets).await;
        let elapsed = start.elapsed();
        let ts = recv_task.await.unwrap();
        assert_eq!(ts.len(), 5);
        assert!(
            elapsed >= Duration::from_millis(380),
            "5-round burst finished too fast: {elapsed:?}"
        );
    }
}
