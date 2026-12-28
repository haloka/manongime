#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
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

/// L0 zero-server LAN UDP discovery port on compute PCs (passive; 0 idle broadcasts).
pub const LAN_DISCOVERY_UDP_PORT: u16 = 41891;
/// 10-minute rotating HMAC bucket (`docs/ime-relay-design.md` §4.1).
pub const LAN_DISCOVERY_ROTATION_SECS: u64 = 600;
/// Maximum distinct source IP candidates accepted per compute device per wakeup.
pub const MAX_LAN_DISCOVERY_CANDIDATES_PER_PEER: usize = 4;

const LAN_TAG_DOMAIN: &[u8] = b"mnime-lan-v1\0";
const LAN_RESP_MAC_DOMAIN: &[u8] = b"mnime-lan-resp-v1\0";
const LAN_PROBE_MAGIC: &[u8; 4] = b"MNLP";
const LAN_RESP_MAGIC: &[u8; 4] = b"MNLR";
const LAN_DISCOVERY_VERSION: u8 = 1;
pub const LAN_PROBE_PACKET_BYTES: usize = 24;
pub const LAN_RESP_PACKET_BYTES: usize = 24;

const RESPONDER_PER_IP_COOLDOWN: Duration = Duration::from_millis(100);
const RESPONDER_GLOBAL_WINDOW: Duration = Duration::from_secs(1);
const RESPONDER_GLOBAL_MAX_PER_WINDOW: usize = 64;
const RESPONDER_GLOBAL_MAX_VERIFY_PER_WINDOW: usize = 256;
const PROBE_MULTI_TARGET_GRACE: Duration = Duration::from_millis(25);

/// Computes the 8-byte rotating anonymous LAN tag (§4.1):
/// `Truncate8(HMAC-SHA-384(lan_discovery_key, "mnime-lan-v1\0" || device_id_16B || uint64_be(unix_sec / 600)))`
#[must_use]
pub fn compute_lan_discovery_tag8(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    device_id: &[u8; 16],
    unix_secs: u64,
) -> [u8; 8] {
    compute_lan_discovery_tag8_for_bucket(
        lan_discovery_key,
        device_id,
        unix_secs / LAN_DISCOVERY_ROTATION_SECS,
    )
}

#[must_use]
fn compute_lan_discovery_tag8_for_bucket(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    device_id: &[u8; 16],
    bucket: u64,
) -> [u8; 8] {
    let key = Key::new(HMAC_SHA384, lan_discovery_key);
    let mut msg = [0_u8; 13 + 16 + 8];
    msg[0..13].copy_from_slice(LAN_TAG_DOMAIN);
    msg[13..29].copy_from_slice(device_id);
    msg[29..37].copy_from_slice(&bucket.to_be_bytes());
    let mac = sign(&key, &msg);
    let mut out = [0_u8; 8];
    out.copy_from_slice(&mac.as_ref()[..8]);
    out
}

/// Verifies `tag` against `[bucket-1, bucket, bucket+1]` in constant time.
#[must_use]
pub fn verify_lan_discovery_tag8(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    device_id: &[u8; 16],
    tag: &[u8; 8],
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
        let expected = compute_lan_discovery_tag8_for_bucket(lan_discovery_key, device_id, b);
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
    let mut msg = [0_u8; 18 + 16 + 8 + 2];
    msg[0..18].copy_from_slice(LAN_RESP_MAC_DOMAIN);
    msg[18..34].copy_from_slice(device_id);
    msg[34..42].copy_from_slice(nonce);
    msg[42..44].copy_from_slice(&quic_port.to_be_bytes());
    let mac = sign(&key, &msg);
    let mut out = [0_u8; 8];
    out.copy_from_slice(&mac.as_ref()[..8]);
    out
}

/// Encodes a 24-byte `MNLP` L0 LAN discovery probe packet for `target_device_id`.
#[must_use]
pub fn encode_lan_probe(
    lan_discovery_key: &[u8; LAN_DISCOVERY_KEY_BYTES],
    target_device_id: &[u8; 16],
    nonce: [u8; 8],
    unix_secs: u64,
) -> [u8; LAN_PROBE_PACKET_BYTES] {
    let tag = compute_lan_discovery_tag8(lan_discovery_key, target_device_id, unix_secs);
    let mut pkt = [0_u8; LAN_PROBE_PACKET_BYTES];
    pkt[0..4].copy_from_slice(LAN_PROBE_MAGIC);
    pkt[4] = LAN_DISCOVERY_VERSION;
    pkt[8..16].copy_from_slice(&tag);
    pkt[16..24].copy_from_slice(&nonce);
    pkt
}

/// Parses an incoming 24-byte `MNLP` probe into `(tag, nonce)`.
#[must_use]
pub fn decode_lan_probe(raw: &[u8]) -> Option<([u8; 8], [u8; 8])> {
    if raw.len() != LAN_PROBE_PACKET_BYTES
        || &raw[0..4] != LAN_PROBE_MAGIC
        || raw[4] != LAN_DISCOVERY_VERSION
    {
        return None;
    }
    let tag: [u8; 8] = raw[8..16].try_into().ok()?;
    let nonce: [u8; 8] = raw[16..24].try_into().ok()?;
    Some((tag, nonce))
}

/// Encodes a 24-byte authenticated `MNLR` unicast discovery response carrying `quic_port`.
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
    pkt[6..8].copy_from_slice(&quic_port.to_be_bytes());
    pkt[8..16].copy_from_slice(nonce);
    pkt[16..24].copy_from_slice(&mac);
    pkt
}

/// Decodes and authenticates a 24-byte `MNLR` response against `(lan_key, device_id, expected_nonce)`.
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
    {
        return None;
    }
    if verify_slices_are_equal(&raw[8..16], expected_nonce).is_err() {
        return None;
    }
    let quic_port = u16::from_be_bytes([raw[6], raw[7]]);
    let expected_mac =
        compute_lan_resp_mac8(lan_discovery_key, expected_device_id, expected_nonce, quic_port);
    if verify_slices_are_equal(&raw[16..24], &expected_mac).is_err() {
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
/// across `[bucket-1, bucket, bucket+1]`, per-IP + global rate limiting, and unicast replies.
pub async fn run_lan_discovery_responder(
    socket: UdpSocket,
    state: Arc<Mutex<LanResponderState>>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let mut buf = [0_u8; 64];
    let mut per_ip_last: HashMap<IpAddr, Instant> = HashMap::new();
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
                if !verify_lan_discovery_tag8(&lan_key, &snap.self_device_id, &tag, unix_secs) {
                    continue;
                }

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
///
/// Security invariants (§4.1):
/// - Trusts ONLY the observed UDP packet source IP (never payload-supplied IPs);
/// - Accepts ONLY RFC1918 / IPv6 ULA / IPv6 Link-Local (or loopback when `allow_test_local`),
///   rejects RFC2544 `198.18.0.0/15`, and rejects `quic_port < 1024`;
/// - Caps accepted candidates at `MAX_LAN_DISCOVERY_CANDIDATES_PER_PEER` (4) per compute device.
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

/// Computes local IPv4 broadcast destination(s) for L0 LAN discovery:
/// includes both `255.255.255.255:41891` and, when the default route is an RFC1918 IPv4 interface,
/// its `/24` directed subnet broadcast (e.g. `192.168.1.255:41891`) for Wi-Fi APs that filter
/// limited broadcast.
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
    fn lan_tag_rotates_every_10_minutes_and_accepts_adjacent_buckets() {
        let key = [0x42_u8; LAN_DISCOVERY_KEY_BYTES];
        let dev = [0xAA_u8; 16];
        let other_dev = [0xBB_u8; 16];
        let t = 1_798_400_400_u64;

        let tag_now = compute_lan_discovery_tag8(&key, &dev, t);
        let tag_prev = compute_lan_discovery_tag8(&key, &dev, t - LAN_DISCOVERY_ROTATION_SECS);
        let tag_next = compute_lan_discovery_tag8(&key, &dev, t + LAN_DISCOVERY_ROTATION_SECS);
        let tag_old = compute_lan_discovery_tag8(&key, &dev, t - LAN_DISCOVERY_ROTATION_SECS * 2);
        let tag_other = compute_lan_discovery_tag8(&key, &other_dev, t);

        assert_ne!(tag_now, tag_prev);
        assert!(verify_lan_discovery_tag8(&key, &dev, &tag_now, t));
        assert!(verify_lan_discovery_tag8(&key, &dev, &tag_prev, t));
        assert!(verify_lan_discovery_tag8(&key, &dev, &tag_next, t));
        assert!(!verify_lan_discovery_tag8(&key, &dev, &tag_old, t));
        assert!(!verify_lan_discovery_tag8(&key, &dev, &tag_other, t));
    }

    #[tokio::test]
    async fn passive_responder_replies_only_to_matching_hmac_and_caps_candidates() {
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

        // 1. Wrong key gets silent drop (0 responses).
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

        // 2. Valid key discovers loopback source IP + authenticated quic_port 41890.
        let found = probe_lan_peers(
            &key,
            &[pc_id],
            &[resp_addr],
            Duration::from_millis(200),
            true,
        )
        .await
        .unwrap();
        assert_eq!(
            found.get(&pc_id).map(Vec::as_slice),
            Some(&[SocketAddr::from((Ipv4Addr::LOCALHOST, 41890))][..])
        );

        let _ = stop_tx.send(true);
        let _ = task.await;
    }
}
