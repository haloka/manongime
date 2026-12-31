#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::hmac::{HMAC_SHA384, Key, sign};
use aws_lc_rs::rand as aws_rand;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use zeroize::Zeroize;

use crate::passport::{LAN_DISCOVERY_KEY_BYTES, is_valid_cached_lan_addr};
use crate::protocol::CNIME_NET_PROTOCOL_VERSION;

/// L0 zero-server LAN UDP discovery port on compute PCs (passive; 0 idle broadcasts).
pub const LAN_DISCOVERY_UDP_PORT: u16 = 41891;
/// 10-minute rotating HMAC bucket.
pub const LAN_DISCOVERY_ROTATION_SECS: u64 = 600;
/// Maximum distinct source IP candidates accepted per compute device per wakeup.
pub const MAX_LAN_DISCOVERY_CANDIDATES_PER_PEER: usize = 4;

const LAN_TAG_DOMAIN: &[u8] = b"mnime-lan-v2\0";
const LAN_RESP_MAC_DOMAIN: &[u8] = b"mnime-lan-resp-v2\0";
const LAN_PROBE_MAGIC: &[u8; 4] = b"MNLP";
const LAN_RESP_MAGIC: &[u8; 4] = b"MNLR";
const LAN_DISCOVERY_VERSION: u8 = 2;
pub const LAN_PROBE_PACKET_BYTES: usize = 26;
pub const LAN_RESP_PACKET_BYTES: usize = 26;

const RESPONDER_PER_IP_COOLDOWN: Duration = Duration::from_millis(100);
const RESPONDER_GLOBAL_WINDOW: Duration = Duration::from_secs(1);
const RESPONDER_GLOBAL_MAX_PER_WINDOW: usize = 64;
const RESPONDER_GLOBAL_MAX_VERIFY_PER_WINDOW: usize = 256;
const RESPONDER_REPLAY_RING_CAP: usize = 128;
const RESPONDER_REPLAY_TTL: Duration = Duration::from_secs(20 * 60);
const PROBE_MULTI_TARGET_GRACE: Duration = Duration::from_millis(25);

/// Computes the 8-byte rotating anonymous LAN tag (`v2`, bound to `protocol_version` and `nonce`):
/// `Truncate8(HMAC-SHA-384(lan_discovery_key, "mnime-lan-v2\0" || u16_be(2) || device_id_16B || u64_be(unix_sec / 600) || nonce_8B))`
#[must_use]
pub fn compute_lan_discovery_tag8(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    device_id: &[u8; 16],
    nonce: &[u8; 8],
    unix_secs: u64,
) -> [u8; 8] {
    compute_lan_discovery_tag8_for_bucket(
        lan_discovery_key,
        device_id,
        nonce,
        unix_secs / LAN_DISCOVERY_ROTATION_SECS,
    )
}

#[must_use]
fn compute_lan_discovery_tag8_for_bucket(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    device_id: &[u8; 16],
    nonce: &[u8; 8],
    bucket: u64,
) -> [u8; 8] {
    let key = Key::new(HMAC_SHA384, lan_discovery_key);
    let mut msg = [0_u8; 13 + 2 + 16 + 8 + 8];
    msg[0..13].copy_from_slice(LAN_TAG_DOMAIN);
    msg[13..15].copy_from_slice(&CNIME_NET_PROTOCOL_VERSION.to_be_bytes());
    msg[15..31].copy_from_slice(device_id);
    msg[31..39].copy_from_slice(&bucket.to_be_bytes());
    msg[39..47].copy_from_slice(nonce);
    let mac = sign(&key, &msg);
    let mut out = [0_u8; 8];
    out.copy_from_slice(&mac.as_ref()[..8]);
    out
}

/// Verifies `tag` (bound to `nonce`) against `[bucket-1, bucket, bucket+1]` in constant time.
#[must_use]
pub fn verify_lan_discovery_tag8(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    device_id: &[u8; 16],
    tag: &[u8; 8],
    nonce: &[u8; 8],
    unix_secs: u64,
) -> bool {
    let now_bucket = unix_secs / LAN_DISCOVERY_ROTATION_SECS;
    let buckets = [
        now_bucket.saturating_sub(1),
        now_bucket,
        now_bucket.saturating_add(1),
    ];
    let mut matched = false;
    for b in buckets {
        let expected = compute_lan_discovery_tag8_for_bucket(lan_discovery_key, device_id, nonce, b);
        if verify_slices_are_equal(&expected, tag).is_ok() {
            matched = true;
        }
    }
    matched
}

#[must_use]
fn compute_lan_resp_mac8(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    device_id: &[u8; 16],
    nonce: &[u8; 8],
    quic_port: u16,
) -> [u8; 8] {
    let key = Key::new(HMAC_SHA384, lan_discovery_key);
    let mut msg = [0_u8; 18 + 2 + 16 + 8 + 2];
    msg[0..18].copy_from_slice(LAN_RESP_MAC_DOMAIN);
    msg[18..20].copy_from_slice(&CNIME_NET_PROTOCOL_VERSION.to_be_bytes());
    msg[20..36].copy_from_slice(device_id);
    msg[36..44].copy_from_slice(nonce);
    msg[44..46].copy_from_slice(&quic_port.to_be_bytes());
    let mac = sign(&key, &msg);
    let mut out = [0_u8; 8];
    out.copy_from_slice(&mac.as_ref()[..8]);
    out
}

/// Encodes a 26-byte Big-Endian `MNLP` v2 L0 LAN discovery probe packet for `target_device_id`:
/// `[0..4] "MNLP" | [4] 2 | [5] 0 | [6..8] u16_be(2) | [8..10] [0,0] | [10..18] tag8 | [18..26] nonce8`.
#[must_use]
pub fn encode_lan_probe(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    target_device_id: &[u8; 16],
    nonce: [u8; 8],
    unix_secs: u64,
) -> [u8; LAN_PROBE_PACKET_BYTES] {
    let tag = compute_lan_discovery_tag8(lan_discovery_key, target_device_id, &nonce, unix_secs);
    let mut pkt = [0_u8; LAN_PROBE_PACKET_BYTES];
    pkt[0..4].copy_from_slice(LAN_PROBE_MAGIC);
    pkt[4] = LAN_DISCOVERY_VERSION;
    pkt[5] = 0;
    pkt[6..8].copy_from_slice(&CNIME_NET_PROTOCOL_VERSION.to_be_bytes());
    pkt[8..10].copy_from_slice(&[0, 0]);
    pkt[10..18].copy_from_slice(&tag);
    pkt[18..26].copy_from_slice(&nonce);
    pkt
}

/// Parses an incoming 26-byte `MNLP` v2 probe into `(tag, nonce)`.
#[must_use]
pub fn decode_lan_probe(raw: &[u8]) -> Option<([u8; 8], [u8; 8])> {
    if raw.len() != LAN_PROBE_PACKET_BYTES
        || &raw[0..4] != LAN_PROBE_MAGIC
        || raw[4] != LAN_DISCOVERY_VERSION
        || raw[5] != 0
        || u16::from_be_bytes([raw[6], raw[7]]) != CNIME_NET_PROTOCOL_VERSION
        || raw[8..10] != [0, 0]
    {
        return None;
    }
    let tag: [u8; 8] = raw[10..18].try_into().ok()?;
    let nonce: [u8; 8] = raw[18..26].try_into().ok()?;
    Some((tag, nonce))
}

/// Encodes a 26-byte Big-Endian authenticated `MNLR` v2 unicast discovery response carrying `quic_port`:
/// `[0..4] "MNLR" | [4] 2 | [5] 0 | [6..8] u16_be(2) | [8..10] u16_be(quic_port) | [10..18] nonce8 | [18..26] mac8`.
#[must_use]
pub fn encode_lan_response(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    self_device_id: &[u8; 16],
    nonce: &[u8; 8],
    quic_port: u16,
) -> [u8; LAN_RESP_PACKET_BYTES] {
    let mac = compute_lan_resp_mac8(lan_discovery_key, self_device_id, nonce, quic_port);
    let mut pkt = [0_u8; LAN_RESP_PACKET_BYTES];
    pkt[0..4].copy_from_slice(LAN_RESP_MAGIC);
    pkt[4] = LAN_DISCOVERY_VERSION;
    pkt[5] = 0;
    pkt[6..8].copy_from_slice(&CNIME_NET_PROTOCOL_VERSION.to_be_bytes());
    pkt[8..10].copy_from_slice(&quic_port.to_be_bytes());
    pkt[10..18].copy_from_slice(nonce);
    pkt[18..26].copy_from_slice(&mac);
    pkt
}

/// Decodes and authenticates a 26-byte `MNLR` v2 response against `(lan_key, device_id, expected_nonce)`.
/// Returns the peer's advertised `quic_port` ONLY on constant-time MAC match.
#[must_use]
pub fn decode_and_verify_lan_response(
    raw: &[u8],
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    expected_device_id: &[u8; 16],
    expected_nonce: &[u8; 8],
) -> Option<u16> {
    if raw.len() != LAN_RESP_PACKET_BYTES
        || &raw[0..4] != LAN_RESP_MAGIC
        || raw[4] != LAN_DISCOVERY_VERSION
        || raw[5] != 0
        || u16::from_be_bytes([raw[6], raw[7]]) != CNIME_NET_PROTOCOL_VERSION
    {
        return None;
    }
    if verify_slices_are_equal(&raw[10..18], expected_nonce).is_err() {
        return None;
    }
    let quic_port = u16::from_be_bytes([raw[8], raw[9]]);
    let expected_mac =
        compute_lan_resp_mac8(lan_discovery_key, expected_device_id, expected_nonce, quic_port);
    if verify_slices_are_equal(&raw[18..26], &expected_mac).is_err() {
        return None;
    }
    Some(quic_port)
}

/// Shared state snapshot polled by the passive PC L0 LAN discovery responder.
#[derive(Clone, Default)]
pub struct LanResponderState {
    pub lan_discovery_key: Option<[u8; LAN_DISCOVERY_KEY_BYTES]>,
    pub self_device_id: [u8; 16],
    pub quic_port: u16,
}

impl Drop for LanResponderState {
    fn drop(&mut self) {
        if let Some(ref mut key) = self.lan_discovery_key {
            key.zeroize();
        }
    }
}

/// Runs the passive PC L0 UDP LAN responder: zero idle packets, constant-time tag verification
/// across `[bucket-1, bucket, bucket+1]`, 128-entry `(tag8, nonce8)` replay ring, per-IP + global
/// rate limiting, and unicast replies.
pub async fn run_lan_discovery_responder(
    socket: UdpSocket,
    state: Arc<Mutex<LanResponderState>>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut buf = [0_u8; 64];
    let mut per_ip_last: HashMap<IpAddr, Instant> = HashMap::new();
    let mut replay_ring: VecDeque<([u8; 8], [u8; 8], Instant)> =
        VecDeque::with_capacity(RESPONDER_REPLAY_RING_CAP);
    let mut global_window_start = Instant::now();
    let mut global_count = 0_usize;
    let mut global_verify_count = 0_usize;

    loop {
        tokio::select! {
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() {
                    break;
                }
            }
            recv = socket.recv_from(&mut buf) => {
                let Ok((n, from)) = recv else {
                    continue;
                };
                let Some((tag, nonce)) = decode_lan_probe(&buf[..n]) else {
                    continue;
                };
                let now = Instant::now();
                if now.saturating_duration_since(global_window_start) >= RESPONDER_GLOBAL_WINDOW {
                    global_window_start = now;
                    global_count = 0;
                    global_verify_count = 0;
                    if per_ip_last.len() > 128 {
                        per_ip_last.retain(|_, ts| now.saturating_duration_since(*ts) < Duration::from_secs(5));
                    }
                }
                if global_count >= RESPONDER_GLOBAL_MAX_PER_WINDOW
                    || global_verify_count >= RESPONDER_GLOBAL_MAX_VERIFY_PER_WINDOW
                {
                    continue;
                }
                if per_ip_last
                    .get(&from.ip())
                    .is_some_and(|ts| now.saturating_duration_since(*ts) < RESPONDER_PER_IP_COOLDOWN)
                {
                    continue;
                }

                let snap = match state.lock() {
                    Ok(g) => g.clone(),
                    Err(e) => e.into_inner().clone(),
                };
                let (Some(lan_key), quic_port) = (snap.lan_discovery_key, snap.quic_port) else {
                    continue;
                };
                if snap.self_device_id == [0_u8; 16] || quic_port == 0 {
                    continue;
                }
                global_verify_count += 1;
                let unix_secs = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs());
                if !verify_lan_discovery_tag8(&lan_key, &snap.self_device_id, &tag, &nonce, unix_secs) {
                    continue;
                }
                while replay_ring
                    .front()
                    .is_some_and(|(_, _, ts)| now.saturating_duration_since(*ts) > RESPONDER_REPLAY_TTL)
                {
                    replay_ring.pop_front();
                }
                if replay_ring
                    .iter()
                    .any(|(seen_tag, seen_nonce, _)| *seen_tag == tag && *seen_nonce == nonce)
                {
                    continue;
                }
                if replay_ring.len() >= RESPONDER_REPLAY_RING_CAP {
                    replay_ring.pop_front();
                }
                replay_ring.push_back((tag, nonce, now));

                per_ip_last.insert(from.ip(), now);
                global_count += 1;
                let reply = encode_lan_response(&lan_key, &snap.self_device_id, &nonce, quic_port);
                let _ = socket.send_to(&reply, from).await;
            }
        }
    }
}

/// Phone-side L0 LAN UDP probe targeting `target_device_ids` on `probe_destinations`
/// (typically `[255.255.255.255:41891]` plus optional directed subnet broadcast).
pub async fn probe_lan_peers(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    target_device_ids: &[[u8; 16]],
    probe_destinations: &[SocketAddr],
    wait: Duration,
    allow_test_local: bool,
) -> io::Result<HashMap<[u8; 16], Vec<SocketAddr>>> {
    let mut results: HashMap<[u8; 16], Vec<SocketAddr>> = HashMap::new();
    if target_device_ids.is_empty() || probe_destinations.is_empty() {
        return Ok(results);
    }

    let sock = UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))).await?;
    let _ = sock.set_broadcast(true);

    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    let mut nonces: Vec<([u8; 16], [u8; 8])> = Vec::with_capacity(target_device_ids.len().min(16));
    for &dev_id in target_device_ids.iter().take(16) {
        if dev_id == [0_u8; 16] {
            continue;
        }
        let mut nonce = [0_u8; 8];
        if aws_rand::fill(&mut nonce).is_err() {
            continue;
        }
        let pkt = encode_lan_probe(lan_discovery_key, &dev_id, nonce, unix_secs);
        for &dest in probe_destinations {
            if dest.is_ipv4() {
                let _ = sock.send_to(&pkt, dest).await;
            }
        }
        nonces.push((dev_id, nonce));
    }
    if nonces.is_empty() {
        return Ok(results);
    }

    let mut deadline = Instant::now() + wait;
    let target_count = nonces.len();
    let mut first_reply_seen = false;
    let mut buf = [0_u8; 128];
    let mut seen_per_peer: HashMap<[u8; 16], HashSet<SocketAddr>> = HashMap::new();
    loop {
        if results.len() >= target_count {
            break;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        let recv = tokio::time::timeout(remaining, sock.recv_from(&mut buf)).await;
        let Ok(Ok((n, from))) = recv else {
            break;
        };
        for &(dev_id, nonce) in &nonces {
            let Some(quic_port) =
                decode_and_verify_lan_response(&buf[..n], lan_discovery_key, &dev_id, &nonce)
            else {
                continue;
            };
            let observed_ip = match from.ip() {
                IpAddr::V4(v4) => IpAddr::V4(v4),
                IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
            };
            let cand = SocketAddr::new(observed_ip, quic_port);
            if !is_valid_cached_lan_addr(cand, allow_test_local) {
                continue;
            }
            let entry = results.entry(dev_id).or_default();
            if entry.len() >= MAX_LAN_DISCOVERY_CANDIDATES_PER_PEER {
                continue;
            }
            if seen_per_peer.entry(dev_id).or_default().insert(cand) {
                entry.push(cand);
                if results.len() >= target_count {
                    return Ok(results);
                }
                if !first_reply_seen {
                    first_reply_seen = true;
                    let grace = Instant::now() + PROBE_MULTI_TARGET_GRACE;
                    if grace < deadline {
                        deadline = grace;
                    }
                }
            }
            break;
        }
    }
    Ok(results)
}

/// Computes local IPv4 broadcast destination(s) for L0 LAN discovery.
#[must_use]
pub fn default_lan_probe_destinations() -> Vec<SocketAddr> {
    let mut dests = vec![SocketAddr::from((
        Ipv4Addr::BROADCAST,
        LAN_DISCOVERY_UDP_PORT,
    ))];
    if let Ok(sock) = std::net::UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
        && sock
            .connect(SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 80)))
            .is_ok()
        && let Ok(SocketAddr::V4(local)) = sock.local_addr()
    {
        let ip = *local.ip();
        if ip.is_private() && !ip.is_loopback() && !ip.is_link_local() {
            let oct = ip.octets();
            let directed = SocketAddr::from((
                Ipv4Addr::new(oct[0], oct[1], oct[2], 255),
                LAN_DISCOVERY_UDP_PORT,
            ));
            if !dests.contains(&directed) {
                dests.push(directed);
            }
        }
    }
    dests
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_v2_tag_binds_nonce_rotates_every_10_minutes_and_accepts_adjacent_buckets() {
        let key = [0x42_u8; LAN_DISCOVERY_KEY_BYTES];
        let dev = [0xAA_u8; 16];
        let other_dev = [0xBB_u8; 16];
        let nonce = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88];
        let mut altered_nonce = nonce;
        altered_nonce[0] ^= 0xFF;
        let t = 1_798_400_400_u64;

        let tag_now = compute_lan_discovery_tag8(&key, &dev, &nonce, t);
        let tag_prev = compute_lan_discovery_tag8(&key, &dev, &nonce, t - LAN_DISCOVERY_ROTATION_SECS);
        let tag_next = compute_lan_discovery_tag8(&key, &dev, &nonce, t + LAN_DISCOVERY_ROTATION_SECS);
        let tag_old = compute_lan_discovery_tag8(&key, &dev, &nonce, t - LAN_DISCOVERY_ROTATION_SECS * 2);
        let tag_other = compute_lan_discovery_tag8(&key, &other_dev, &nonce, t);

        assert_ne!(tag_now, tag_prev);
        assert!(verify_lan_discovery_tag8(&key, &dev, &tag_now, &nonce, t));
        assert!(verify_lan_discovery_tag8(&key, &dev, &tag_prev, &nonce, t));
        assert!(verify_lan_discovery_tag8(&key, &dev, &tag_next, &nonce, t));
        assert!(!verify_lan_discovery_tag8(&key, &dev, &tag_now, &altered_nonce, t));
        assert!(!verify_lan_discovery_tag8(&key, &dev, &tag_old, &nonce, t));
        assert!(!verify_lan_discovery_tag8(&key, &dev, &tag_other, &nonce, t));

        // 26-byte wire format check
        let pkt = encode_lan_probe(&key, &dev, nonce, t);
        assert_eq!(pkt.len(), 26);
        assert_eq!(&pkt[0..8], &[b'M', b'N', b'L', b'P', 2, 0, 0, 2]);
        assert_eq!(decode_lan_probe(&pkt), Some((tag_now, nonce)));
        // Mutating protocol version fails decode
        let mut wrong_pv = pkt;
        wrong_pv[7] = 1;
        assert_eq!(decode_lan_probe(&wrong_pv), None);

        let resp = encode_lan_response(&key, &dev, &nonce, 41890);
        assert_eq!(resp.len(), 26);
        assert_eq!(&resp[0..8], &[b'M', b'N', b'L', b'R', 2, 0, 0, 2]);
        assert_eq!(
            decode_and_verify_lan_response(&resp, &key, &dev, &nonce),
            Some(41890)
        );
    }

    #[tokio::test]
    async fn passive_responder_replies_once_and_blocks_replayed_probes() {
        let key = [0x55_u8; LAN_DISCOVERY_KEY_BYTES];
        let wrong_key = [0x99_u8; LAN_DISCOVERY_KEY_BYTES];
        let pc_id = [0x12_u8; 16];

        let sock = UdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let resp_addr = sock.local_addr().unwrap();
        let state = Arc::new(Mutex::new(LanResponderState {
            lan_discovery_key: Some(key),
            self_device_id: pc_id,
            quic_port: 41890,
        }));
        let (stop_tx, stop_rx) = watch::channel(false);
        let task = tokio::spawn(run_lan_discovery_responder(sock, state, stop_rx));

        // 1. Wrong key gets silent drop.
        let wrong = probe_lan_peers(
            &wrong_key,
            &[pc_id],
            &[resp_addr],
            Duration::from_millis(80),
            true,
        )
        .await
        .unwrap();
        assert!(wrong.is_empty());

        // 2. Valid probe receives response, replaying the exact same probe is dropped by replay ring.
        let client = UdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap();
        let unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let nonce = [0x7A_u8; 8];
        let probe = encode_lan_probe(&key, &pc_id, nonce, unix_secs);
        client.send_to(&probe, resp_addr).await.unwrap();
        let mut rbuf = [0_u8; 64];
        let (rn, _) = tokio::time::timeout(Duration::from_millis(200), client.recv_from(&mut rbuf))
            .await
            .expect("first valid probe must get reply")
            .unwrap();
        assert_eq!(
            decode_and_verify_lan_response(&rbuf[..rn], &key, &pc_id, &nonce),
            Some(41890)
        );

        // Wait past per-IP cooldown (100ms) and replay exact same probe -> MUST be dropped by replay ring!
        tokio::time::sleep(Duration::from_millis(120)).await;
        client.send_to(&probe, resp_addr).await.unwrap();
        let replay_res =
            tokio::time::timeout(Duration::from_millis(100), client.recv_from(&mut rbuf)).await;
        assert!(replay_res.is_err(), "replayed MNLP probe must be dropped");

        let _ = stop_tx.send(true);
        let _ = task.await;
    }
}
