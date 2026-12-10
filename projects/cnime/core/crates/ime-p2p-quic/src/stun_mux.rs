#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io::{self, IoSliceMut};
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use aws_lc_rs::rand as aws_rand;
use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, Runtime as QuinnRuntime, TokioRuntime, UdpPoller};
use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tokio::net::UdpSocket as TokioUdpSocket;
use tokio::sync::oneshot;

use crate::stun_probe::{
    STUN_RESP_BYTES, STUN_RESP_MAGIC, StunError, decode_probe_response, encode_probe_request,
};

pub const PUNCH_MAGIC: &[u8; 4] = b"CNHP";
pub const PUNCH_VERSION: u8 = 1;
pub const PUNCH_PACKET_BYTES: usize = 16;
const RECENT_PROBE_GRACE: Duration = Duration::from_secs(30);
const MAX_EMPTY_RECV_SPINS: usize = 8;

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

/// Shared handle to send STUN-lite probes and NAT punch bursts on the exact UDP socket
/// owned by a `quinn::Endpoint`.
#[derive(Clone)]
pub struct P2pStunMuxHandle {
    send_sock: Arc<TokioUdpSocket>,
    state: Arc<Mutex<MuxState>>,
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
        map_target_for_socket(&self.send_sock, self.is_dual_stack, target).is_some()
    }

    /// Sends a 32-byte `CNST` probe from this QUIC socket to `probe_server` and awaits the
    /// 60-byte `CNSR` reflection demultiplexed out of `P2pStunMuxSocket::poll_recv`.
    pub async fn probe_public_addr(
        &self,
        probe_server: SocketAddr,
        wait: Duration,
    ) -> Result<SocketAddr, StunError> {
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

    /// Sends 3 lightweight `CNHP` UDP hole-punch packets per compatible target from the shared QUIC port.
    pub async fn send_punch_burst(&self, targets: &[SocketAddr]) {
        let pkt = encode_punch_packet();
        for round in 0..3 {
            for &target in targets.iter().take(8) {
                let Some(mapped) = map_target_for_socket(&self.send_sock, self.is_dual_stack, target)
                else {
                    continue;
                };
                let _ = self.send_sock.send_to(&pkt, mapped).await;
            }
            if round < 2 {
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        }
    }
}

/// Custom `quinn::AsyncUdpSocket` multiplexing stateless `CNSR` STUN reflections and `CNHP` NAT
/// punch probes with QUIC traffic on the exact same UDP port.
#[derive(Debug)]
pub struct P2pStunMuxSocket {
    inner: Arc<dyn AsyncUdpSocket>,
    state: Arc<Mutex<MuxState>>,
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
        let handle = P2pStunMuxHandle {
            send_sock,
            state: Arc::clone(&state),
            is_dual_stack,
        };
        let sock = Arc::new(Self { inner, state });
        Ok((sock, handle))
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
        self.inner.try_send(transmit)
    }

    fn poll_recv(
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
