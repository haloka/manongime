#![forbid(unsafe_code)]

//! Tier-3.5 `:3479` full-packet-whitened UDP encrypted relay (`CNUR v3`) client wrappers
//! backed by `sdr-udp-relay` and `sdr-wire`.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

pub use sdr_udp_relay::{
    CalleeRelayInviteDedupCache, CnurV3BoundInfo, CnurV3ClientConfig, CnurV3RelayClientHandle,
    CnurV3RelayEvent, CnurV3SessionCredentials, CnurV3UdpRelayClient, OsQuinnUdpIo,
    compute_cnur_v3_initial_rtt,
};
pub use sdr_wire::{
    CNUR_V3_MAX_QUIC_PAYLOAD_BYTES, CNUR_V3_MAX_WIRE_BYTES, CnurV3Key, CnurV3ObfKey, CnurV3Token,
    normalize_udp_addr,
};
use tokio::sync::mpsc;
use zeroize::Zeroize;

use crate::passport::decode_strict_b64url;
use crate::relay_ws::RelayError;
use crate::stun_mux::is_virtual_relay_ip;

pub const CNUR_DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// `ime_free` tier directional wire rate ceiling (`2 MiB/s`).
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

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use tokio::net::UdpSocket;
    use tokio::sync::watch;

    use super::*;
    use crate::passport::encode_b64url;
    use crate::stun_mux::P2pStunMuxSocket;

    #[test]
    fn build_cnur_v3_credentials_validates_8b_token_and_rejects_legacy_16b_token() {
        let relay_sa: SocketAddr = "203.0.113.10:3479".parse().unwrap();
        let tok8 = encode_b64url(&[0x11_u8; 8]);
        let tok16 = encode_b64url(&[0x11_u8; 16]);
        let key32 = encode_b64url(&[0x22_u8; 32]);
        let obf = [0x33_u8; 32];

        let creds = build_cnur_v3_credentials(relay_sa, &tok8, &key32, obf, 1_798_592_400, 1220, 60)
            .expect("8B token + 32B key must build CNUR v3 credentials");
        assert_eq!(creds.max_payload_bytes, CNUR_V3_MAX_QUIC_PAYLOAD_BYTES);
        assert_eq!(creds.idle_timeout, Duration::from_secs(60));
        let dbg = format!("{creds:?}");
        assert!(!dbg.contains("203.0.113.10"));

        assert!(
            build_cnur_v3_credentials(relay_sa, &tok16, &key32, obf, 1_798_592_400, 1220, 60)
                .is_err(),
            "legacy 16B CNUR v2 token must be rejected"
        );
    }

    #[tokio::test]
    async fn spawn_cnur_v3_relay_client_rejects_virtual_relay_subnet() {
        let (_mux_sock, mux_handle) =
            P2pStunMuxSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let slot = mux_handle.allocate_sdr_relay_slot().unwrap();
        let creds = build_cnur_v3_credentials(
            "198.18.0.1:3479".parse().unwrap(),
            &encode_b64url(&[0x11_u8; 8]),
            &encode_b64url(&[0x22_u8; 32]),
            [0x33_u8; 32],
            1_798_592_400,
            1220,
            60,
        )
        .unwrap();
        let err = match spawn_cnur_v3_relay_client(creds, CnurV3ClientConfig::default(), slot, None)
        {
            Ok(_) => panic!("virtual 198.18.0.0/15 relay address must be rejected"),
            Err(e) => e,
        };
        assert!(matches!(err, RelayError::InvalidUrl(_)));
    }

    /// In-process loopback CNUR v3 (`:3479`) dual-timer test:
    /// 1. UDP blackhole -> `wait_bound(800ms)` times out -> direct WSS fallback.
    /// 2. `BIND_ACK(peer_bound=false)` only -> `wait_bound(800ms)` succeeds, then
    ///    `wait_peer_bound(1200ms)` times out -> direct WSS fallback (zero `:3478` v2 attempt).
    #[tokio::test]
    async fn test_inproc_cnur_v3_800ms_bind_timeout_and_1200ms_peer_timeout_to_wss() {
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
        // `wait_peer_bound(1200ms)` times out -> direct WSS fallback!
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
            "missing peer_bound must time out Stage 1B (1200ms) -> direct WSS fallback"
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
}
