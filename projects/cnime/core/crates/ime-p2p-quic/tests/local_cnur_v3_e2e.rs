//! Local cross-language E2E integration test against a real `bpimerelay serve -dev` process
//! paired with an in-process mock `imehub` serving Ed25519-signed `GET /api/v1/sdr/relay-map`.
//!
//! Covers:
//! 1. `:3479` CNUR v3 whitened UDP relay bind + `resolve_relay_udp_v3_target_async` verification
//!    + `HybridBalanced` (`minisdr-ime/1-hyb768`) QUIC handshake + `0x0A` IME burst datagram
//!    + `0x04` multi-turn CRDT v3 BiStream over the live Go relay.
//! 2. `:3478` CNUR v2 fallback + `Cnsa2Strict` QUIC handshake over the live Go relay.
//! 3. WSS fallback over the live Go relay.
//! 4. Shared v2+v3 per-subject session cap (5th concurrent session returns HTTP `429`).
//!
//! Set `CNIME_TEST_RELAY_BIN` to the compiled `bpimerelay` binary path to execute.
//! When `CNIME_TEST_RELAY_BIN_REQUIRED=1`, missing binary fails the test instead of skipping.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use aws_lc_rs::digest::{SHA256, digest};
use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use ime_ipc_protocol::{CancelPayload, Frame, MessageKind};
use ime_p2p_quic::{
    AppAlpnNamespace, CNIME_NET_PROTOCOL_VERSION, CNIME_PROTO_HTTP_HEADER,
    CNIME_PROTO_HTTP_HEADER_VALUE, ChannelKind, ClientKeySet, ClientPublicKey, CnurBindingKey,
    CnurSessionCredentials, CnurSessionToken, CnurUdpRelayClient, CnurV3ClientConfig,
    CryptoProfileId,
    FecGroupAssembler, FecTier, HubClient, ImeBurstInnerHeaderV1, MlDsa87Identity, P2pClient,
    P2pMultiProfileServer, PairedPeerRecord, RelayNodeClient, RelayTransportKind,
    RelayWsConn, SdrControlBiStreamFrame, SdrWireMode, SignalPresenceFrame, SignalServerEvent,
    SignalWsConn, SmallBurstFecSender, SyncEnvelope, TransportProfile, TrustPolicy,
    UnifiedTrustState, build_cnur_v3_credentials, decode_ime_burst_wire, decode_strict_b64url,
    encode_b64url, encode_hex, encode_ime_burst_message, format_uuid, read_sdr_control_frame,
    read_sdr_stream_preamble, recv_cnip_datagram, resolve_udp_relay_addr, send_cnip_datagram,
    spawn_cnur_v3_relay_client, spawn_relay_bridge, spawn_udp_relay_bridge,
    write_sdr_control_envelope, write_sdr_stream_preamble,
};
use sdr_wire::{
    PathLegKind, RedactedSecretB64, SdrRelayMapNodeV3, SdrRelayMapV3,
};
use serde::Serialize;
use tokio::sync::watch;

struct ChildKillGuard(Child);

impl Drop for ChildKillGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_tcp_port() -> u16 {
    let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind tcp ephemeral");
    l.local_addr().unwrap().port()
}

fn free_udp_port() -> u16 {
    let s = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind udp ephemeral");
    s.local_addr().unwrap().port()
}

fn sign_domain(kp: &Ed25519KeyPair, domain: &[u8], payload: &[u8]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(domain.len() + payload.len());
    msg.extend_from_slice(domain);
    msg.extend_from_slice(payload);
    kp.sign(&msg).as_ref().to_vec()
}

fn issue_test_passport(
    relay_kp: &Ed25519KeyPair,
    kid: &str,
    uid: [u8; 16],
    did: [u8; 16],
    pk_sha384: &[u8; 48],
    srv: bool,
    now_unix: i64,
) -> String {
    #[derive(Serialize)]
    struct Wire {
        v: u16,
        pv: u16,
        kid: String,
        uid: String,
        did: String,
        srv: bool,
        pk: String,
        #[serde(rename = "gen")]
        generation: i64,
        ue: i64,
        iat: i64,
        exp: i64,
    }
    let w = Wire {
        v: 2,
        pv: CNIME_NET_PROTOCOL_VERSION,
        kid: kid.to_owned(),
        uid: format_uuid(&uid),
        did: format_uuid(&did),
        srv,
        pk: encode_b64url(pk_sha384),
        generation: 1,
        ue: 1,
        iat: now_unix,
        exp: now_unix + 3600,
    };
    let raw = serde_json::to_vec(&w).expect("marshal passport");
    let sig = sign_domain(relay_kp, b"mnime-passport-v2\0", &raw);
    format!(
        "v2.{kid}.{}.{}",
        encode_b64url(&raw),
        encode_b64url(&sig)
    )
}

fn sync_initial_revocations(
    relay_base_url: &str,
    host_header: &str,
    node_id: &str,
    relay_kp: &Ed25519KeyPair,
    kid: &str,
    now_unix: i64,
) {
    let body = br#"{"snapshot_id":1,"entries":[]}"#;
    let body_sha256 = digest(&SHA256, body);
    let body_hex = encode_hex(body_sha256.as_ref());
    let nonce_hex = "0102030405060708090a0b0c0d0e0f10";
    let ts_str = now_unix.to_string();
    let path_query = "/_hub/v1/revocations/sync";
    let canonical = format!(
        "{kid}\n{node_id}\n{}\nPOST\n{path_query}\n{ts_str}\n{nonce_hex}\n{body_hex}",
        host_header.to_ascii_lowercase()
    );
    let sig = sign_domain(relay_kp, b"mnime-hub-admin-v1\0", canonical.as_bytes());
    let url = format!("{relay_base_url}{path_query}");
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .proxy(None)
        .build()
        .new_agent();
    let resp = agent
        .post(&url)
        .header("Content-Type", "application/json")
        .header("X-IME-Hub-Key-ID", kid)
        .header("X-IME-Hub-Node-ID", node_id)
        .header("X-IME-Hub-TS", &ts_str)
        .header("X-IME-Hub-Nonce", nonce_hex)
        .header("X-IME-Hub-Sig", &encode_b64url(&sig))
        .send(body.as_slice())
        .expect("revocations sync POST");
    assert_eq!(resp.status().as_u16(), 200, "revocations sync must succeed");
}

fn spawn_mock_sdr_relay_map_hub(map_json: String) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind mock hub");
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let _ = listener.set_nonblocking(false);
        for stream_res in listener.incoming().take(4) {
            let Ok(mut stream) = stream_res else { break };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut buf = [0_u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let resp = if req.starts_with("GET /api/v1/sdr/relay-map") {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n{CNIME_PROTO_HTTP_HEADER}: {CNIME_PROTO_HTTP_HEADER_VALUE}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    map_json.len(),
                    map_json
                )
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
            };
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn local_bpimerelay_cnur_v3_hybrid_0x0a_0x04_v2_wss_and_429_e2e() {
    let required = std::env::var("CNIME_TEST_RELAY_BIN_REQUIRED")
        .ok()
        .is_some_and(|v| v.trim() == "1");
    let Some(relay_bin) = std::env::var("CNIME_TEST_RELAY_BIN")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
    else {
        if required {
            panic!("CNIME_TEST_RELAY_BIN_REQUIRED=1 but CNIME_TEST_RELAY_BIN is unset");
        }
        eprintln!("skipping local_bpimerelay_cnur_v3_e2e (CNIME_TEST_RELAY_BIN unset)");
        return;
    };

    let relay_kid = "dev1";
    let relay_seed = [0x31_u8; 32];
    let relay_kp = Ed25519KeyPair::from_seed_unchecked(&relay_seed).expect("relay ed25519");
    let relay_pub_b64 = encode_b64url(relay_kp.public_key().as_ref());

    let client_kid = "ck-dev1";
    let client_seed = [0x42_u8; 32];
    let client_kp = Ed25519KeyPair::from_seed_unchecked(&client_seed).expect("client ed25519");
    let client_pub: [u8; 32] = client_kp.public_key().as_ref().try_into().unwrap();
    let client_keys = ClientKeySet::new(vec![ClientPublicKey {
        kid: client_kid.to_owned(),
        pubkey: client_pub,
    }])
    .expect("client keyset");

    let obf_key = [0xA7_u8; 32];
    let obf_key_b64 = encode_b64url(&obf_key);

    let http_port = free_tcp_port();
    let udp_v2_port = free_udp_port();
    let udp_v3_port = free_udp_port();
    let http_addr = format!("127.0.0.1:{http_port}");
    let udp_v2_addr = format!("127.0.0.1:{udp_v2_port}");
    let udp_v3_addr = format!("127.0.0.1:{udp_v3_port}");
    let relay_base_url = format!("http://{http_addr}");
    let relay_ws_base_url = format!("ws://{http_addr}");
    let node_id = "local-dev-1";

    let state_dir = std::env::temp_dir().join(format!(
        "cnime-local-cnur-v3-e2e-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&state_dir).expect("create state dir");

    let child = Command::new(&relay_bin)
        .args(["serve", "-dev"])
        .env("BP_IMERELAY_NODE_ID", node_id)
        .env("BP_IMERELAY_HOST", "127.0.0.1")
        .env("BP_IMERELAY_ADDR", &http_addr)
        .env("BP_IMERELAY_STUN_ADDR", &udp_v2_addr)
        .env("BP_IMERELAY_UDP_RELAY_ADDR", &udp_v2_addr)
        .env("BP_IMERELAY_UDP_RELAY_V3_LISTEN_ADDR", &udp_v3_addr)
        .env("BP_IMERELAY_UDP_RELAY_V3_ADDR", &udp_v3_addr)
        .env("BP_IMERELAY_UDP_RELAY_V3_OBF_KEY_B64", &obf_key_b64)
        .env("BP_IMERELAY_HUB_PUBKEYS", format!("{relay_kid}:{relay_pub_b64}"))
        .env("BP_IMERELAY_ALLOW_QUOTA_BOOTSTRAP", "true")
        .env("BP_IMERELAY_STATE_DIR", &state_dir)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| panic!("failed to spawn relay binary {relay_bin:?}: {e}"));
    let mut child_guard = ChildKillGuard(child);

    // Wait until TCP listener is accepting HTTP requests (cold start returns 503 before revocations sync).
    let ping_agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_millis(500)))
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .new_agent();
    let ping_url = format!("{relay_base_url}/ping");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut ready = false;
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child_guard.0.try_wait() {
            let mut err_buf = String::new();
            if let Some(mut stderr) = child_guard.0.stderr.take() {
                let _ = stderr.read_to_string(&mut err_buf);
            }
            panic!("bpimerelay serve -dev exited prematurely ({status}): {err_buf}");
        }
        if let Ok(resp) = ping_agent.get(&ping_url).call() {
            let code = resp.status().as_u16();
            if code == 200 || code == 503 {
                ready = true;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    if !ready {
        let _ = child_guard.0.kill();
        let mut err_buf = String::new();
        if let Some(mut stderr) = child_guard.0.stderr.take() {
            let _ = stderr.read_to_string(&mut err_buf);
        }
        panic!("bpimerelay serve -dev did not become healthy on {ping_url}; stderr={err_buf}");
    }

    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    sync_initial_revocations(&relay_base_url, &http_addr, node_id, &relay_kp, relay_kid, now_unix);
    let post_sync_ping = ping_agent.get(&ping_url).call().expect("post-sync /ping");
    assert_eq!(
        post_sync_ping.status().as_u16(),
        200,
        "GET /ping must return 200 OK after revocations sync"
    );

    // Build and sign SdrRelayMapV3 served by in-process mock imehub.
    let mut map_v3 = SdrRelayMapV3 {
        version: 3,
        map_seq: 1,
        generated_at: now_unix,
        expires_at: now_unix + 3600,
        nodes: vec![SdrRelayMapNodeV3 {
            id: node_id.to_owned(),
            region: "local".to_owned(),
            signal_base_url: relay_base_url.clone(),
            relay_ws_base_url: relay_ws_base_url.clone(),
            stun_addrs: vec![udp_v2_addr.clone()],
            udp_relay_addr: udp_v2_addr.clone(),
            udp_relay_v3_addr: Some(udp_v3_addr.clone()),
            udp_v3_obf_key_b64: Some(RedactedSecretB64::new(obf_key_b64.clone())),
            priority: 10,
            protocol_version: CNIME_NET_PROTOCOL_VERSION,
        }],
        kid: client_kid.to_owned(),
        signature_b64: encode_b64url(&[0_u8; 64]),
        extra_sigs: Vec::new(),
    };
    let sign_msg = map_v3.signing_message().expect("v3 signing_message");
    map_v3.signature_b64 = encode_b64url(client_kp.sign(&sign_msg).as_ref());
    let map_json = serde_json::to_string(&map_v3).expect("serialize v3 map");
    let (mock_hub_url, _hub_thread) = spawn_mock_sdr_relay_map_hub(map_json);

    let uid = [0x11_u8; 16];
    let pc_did = [0x22_u8; 16];
    let mob_did = [0x33_u8; 16];
    let pc_id = MlDsa87Identity::from_seed([0x55_u8; 32]).expect("pc id");
    let mob_id = MlDsa87Identity::from_seed([0x66_u8; 32]).expect("mob id");
    let pc_fp = pc_id.fingerprint_sha384();
    let mob_fp = mob_id.fingerprint_sha384();
    let pc_passport = issue_test_passport(&relay_kp, relay_kid, uid, pc_did, &pc_fp, true, now_unix);
    let mob_passport =
        issue_test_passport(&relay_kp, relay_kid, uid, mob_did, &mob_fp, false, now_unix);

    // Fetch & verify SdrRelayMapV3 from mock imehub.
    let hub_cli = HubClient::new_with_timeout(&mock_hub_url, Duration::from_secs(5)).expect("hub cli");
    let (verified_v3_map, _) = hub_cli
        .fetch_sdr_relay_map_v3(&mob_passport, &client_keys, true)
        .expect("fetch_sdr_relay_map_v3");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("tokio rt");

    rt.block_on(async move {
        // Connect callee (PC) presence WebSocket so bpimerelay sees PC online & delivers invites.
        let mut pc_sig = SignalWsConn::connect_with_timeout(
            &relay_base_url,
            &pc_passport,
            Duration::from_secs(5),
        )
        .await
        .expect("pc signal ws");
        pc_sig
            .send_presence(&SignalPresenceFrame {
                kind: "presence",
                lan_addrs: Vec::new(),
                ipv6_addrs: Vec::new(),
                stun_ipv4: String::new(),
                nat_type: "cone".to_owned(),
                infer_benchmark_ms: 4,
                on_ac_power: true,
            })
            .await
            .expect("send pc presence");
        // Wait briefly for presence registration.
        tokio::time::sleep(Duration::from_millis(120)).await;

        // Build Host multi-profile server (Cnsa2Strict + HybridBalanced) and Mobile client.
        let host_trust = Arc::new(Mutex::new(UnifiedTrustState::default()));
        {
            let mut ut = host_trust.lock().unwrap();
            let _ = ut.pair_or_repin_peer(mob_id.public_key_array());
            let mob_proof = mob_id
                .as_sdr_identity()
                .build_ed25519_binding_proof()
                .expect("mob binding proof");
            ut.bind_ed25519_subkey(&mob_proof)
                .expect("bind mob ed25519 subkey");
        }
        let pc_server = P2pMultiProfileServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &pc_id,
            Arc::clone(&host_trust),
        )
        .expect("bind multi-profile server");

        let mob_client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .expect("mobile client");

        let pc_ed: [u8; 32] = pc_id
            .as_sdr_identity()
            .ed25519_public_key_bytes()
            .try_into()
            .unwrap();
        let pc_record_for_mob = PairedPeerRecord {
            canonical_fp_sha384: pc_fp,
            mldsa87_pubkey: pc_id.public_key_array(),
            ed25519_pubkey: Some(pc_ed),
        };

        // =====================================================================
        // 1. :3479 CNUR v3 + HybridBalanced + 0x0A IME burst + 0x04 CRDT v3
        // =====================================================================
        let relay_cli = RelayNodeClient::new_with_timeout(&relay_base_url, Duration::from_secs(5))
            .expect("relay cli");
        let v3_open = relay_cli
            .open_relay_sdr(&mob_passport, &pc_did, RelayTransportKind::Udp, Some(3))
            .expect("open_relay_sdr cnur_version=3");
        let v3_leg = v3_open
            .legs
            .as_ref()
            .and_then(|ls| ls.iter().find(|l| l.kind == PathLegKind::CnurV3))
            .expect("cnur_v3 leg present");
        let v3_addr_str = v3_leg
            .udp_addr
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(v3_open.udp_addr.as_str());
        let v3_obf_b64 = v3_leg
            .udp_v3_obf_key_b64
            .as_ref()
            .map(RedactedSecretB64::as_str)
            .unwrap_or("");
        let (mob_v3_sa, mob_v3_obf) = verified_v3_map
            .resolve_relay_udp_v3_target_async(v3_open.relay_id.trim(), v3_addr_str, v3_obf_b64, true)
            .await
            .expect("caller resolve_relay_udp_v3_target");
        let open_unix_sec = v3_open
            .server_open_unix_sec()
            .expect("server_open_unix_sec present");

        // Callee receives SignalRelayInvite over presence WS.
        let pc_invite = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match pc_sig.next_event().await.expect("pc signal event") {
                    SignalServerEvent::RelayInvite(inv) => break inv,
                    _ => continue,
                }
            }
        })
        .await
        .expect("pc received cnur v3 invite");
        assert!(pc_invite.cnur_v3_leg().is_some(), "callee invite must carry cnur_v3 leg");
        let pc_v3_addr_str = pc_invite
            .cnur_v3_leg()
            .and_then(|l| l.udp_addr.as_deref())
            .filter(|s| !s.is_empty())
            .unwrap_or(pc_invite.udp_addr.as_str());
        let pc_v3_obf_b64 = pc_invite
            .cnur_v3_leg()
            .and_then(|l| l.udp_v3_obf_key_b64.as_ref())
            .map(RedactedSecretB64::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(pc_invite.udp_v3_obf_key_b64.trim());
        let (pc_v3_sa, pc_v3_obf) = verified_v3_map
            .resolve_relay_udp_v3_target_async(
                pc_invite.relay_id.trim(),
                pc_v3_addr_str,
                pc_v3_obf_b64,
                true,
            )
            .await
            .expect("callee resolve_relay_udp_v3_target");
        assert_eq!(mob_v3_sa, pc_v3_sa);
        assert_eq!(mob_v3_obf, pc_v3_obf);

        let mob_creds = build_cnur_v3_credentials(
            mob_v3_sa,
            v3_open.udp_session_token_b64.as_str(),
            v3_open.udp_binding_key_b64.as_str(),
            mob_v3_obf,
            open_unix_sec,
            v3_open.udp_max_payload_bytes,
            v3_open.udp_idle_timeout_s,
        )
        .expect("mob v3 creds");
        let pc_creds = build_cnur_v3_credentials(
            pc_v3_sa,
            &pc_invite.udp_session_token_b64,
            &pc_invite.udp_binding_key_b64,
            pc_v3_obf,
            pc_invite.server_open_unix_sec().unwrap_or(open_unix_sec),
            pc_invite.udp_max_payload_bytes,
            pc_invite.udp_idle_timeout_s,
        )
        .expect("pc v3 creds");

        let mob_slot = mob_client.stun_mux().allocate_sdr_relay_slot().unwrap();
        let mob_vaddr = mob_slot.virtual_addr();
        let pc_slot = pc_server.stun_mux().allocate_sdr_relay_slot().unwrap();
        let pc_vaddr = pc_slot.virtual_addr();

        let mut mob_v3 = spawn_cnur_v3_relay_client(
            mob_creds,
            CnurV3ClientConfig::default(),
            mob_slot,
            None,
        )
        .expect("spawn mob cnur v3");
        let mut pc_v3 = spawn_cnur_v3_relay_client(
            pc_creds,
            CnurV3ClientConfig::default(),
            pc_slot,
            None,
        )
        .expect("spawn pc cnur v3");

        let (mob_b, pc_b) = tokio::join!(
            mob_v3.wait_bound(Duration::from_secs(3)),
            pc_v3.wait_bound(Duration::from_secs(3)),
        );
        let mob_b = mob_b.expect("mob v3 bound");
        let pc_b = pc_b.expect("pc v3 bound");
        if !mob_b.peer_bound {
            mob_v3.wait_peer_bound(Duration::from_secs(3)).await.expect("mob peer_bound");
        }
        if !pc_b.peer_bound {
            pc_v3.wait_peer_bound(Duration::from_secs(3)).await.expect("pc peer_bound");
        }

        // HybridBalanced QUIC over live Go :3479 CNUR v3 tunnel!
        let (mob_conn_res, srv_acc_res) = tokio::join!(
            mob_client.connect_multi_profile(
                mob_vaddr,
                &pc_record_for_mob,
                CryptoProfileId::HybridBalanced,
                AppAlpnNamespace::MiniSdrImeSyncV1,
                TransportProfile::UdpRelay,
            ),
            pc_server.accept_multi_profile(),
        );
        let (mob_conn, mob_wm) = mob_conn_res.expect("HybridBalanced over CNUR v3");
        let srv_acc = srv_acc_res.expect("server accept").expect("server accepted");
        assert_eq!(mob_wm, SdrWireMode::SdrNativeV1);
        assert_eq!(srv_acc.negotiated_profile, CryptoProfileId::HybridBalanced);
        assert_eq!(srv_acc.wire_mode, SdrWireMode::SdrNativeV1);

        // 0x0A IME burst datagram over CNUR v3!
        let req_frame = Frame::new_p2p_v2(
            MessageKind::Cancel,
            CancelPayload {
                canceled_request_kind: MessageKind::RankRequest as u16,
                reason_code: 1,
            }
            .encode()
            .to_vec(),
            1,
            901,
            1,
            1,
        )
        .unwrap();
        let req_cnip = req_frame.encode_p2p_v2().unwrap();
        let burst_msg = encode_ime_burst_message(
            ImeBurstInnerHeaderV1 {
                boot_epoch_id: 1,
                sender_mono_us: 1000,
            },
            &req_cnip,
        )
        .unwrap();
        let mut fec_tx = SmallBurstFecSender::new(0);
        let (pkts, parity) = fec_tx
            .encode_burst(ChannelKind::ImeBurstDatagram, FecTier::Off, 1120, &[burst_msg])
            .unwrap();
        assert_eq!(parity, 0, "0% loss must produce 0 parity bytes");
        for p in pkts {
            mob_conn.send_datagram(p).unwrap();
        }
        let srv_dgram = tokio::time::timeout(Duration::from_secs(3), srv_acc.conn.read_datagram())
            .await
            .expect("dgram timeout")
            .expect("read dgram");
        let mut fec_rx = FecGroupAssembler::new(0);
        let _ = fec_rx.on_packet(&srv_dgram, 1000, 0).unwrap();
        let (_, inner_hdr, got_frame) = decode_ime_burst_wire(&srv_dgram).unwrap();
        assert_eq!(inner_hdr.boot_epoch_id, 1);
        assert_eq!(got_frame.header.request_id, 901);

        // 0x04 multi-turn CRDT v3 BiStream over CNUR v3!
        let srv_conn_bi = srv_acc.conn.clone();
        let srv_bi_task = tokio::spawn(async move {
            let (mut send, mut recv) = srv_conn_bi.accept_bi().await.unwrap();
            let pre = read_sdr_stream_preamble(&mut recv).await.unwrap();
            assert_eq!(pre.channel_kind, ChannelKind::ControlBiStream);
            let f1 = read_sdr_control_frame(&mut recv, 64 * 1024).await.unwrap();
            let f2 = read_sdr_control_frame(&mut recv, 64 * 1024).await.unwrap();
            match (f1, f2) {
                (SdrControlBiStreamFrame::Envelope(e1), SdrControlBiStreamFrame::Envelope(e2)) => {
                    assert_eq!(e1.kind, "sync.userdata.chunk.v3");
                    assert_eq!(e2.kind, "sync.userdata.done.v3");
                }
                _ => panic!("expected 2 envelopes on 0x04 stream"),
            }
            write_sdr_stream_preamble(&mut send, ChannelKind::ControlBiStream, 1)
                .await
                .unwrap();
            write_sdr_control_envelope(
                &mut send,
                &SyncEnvelope {
                    kind: "sync.userdata.ack_done.v3".to_owned(),
                    revision: 3,
                    body: "{}".to_owned(),
                },
                64 * 1024,
            )
            .await
            .unwrap();
            send.finish().unwrap();
        });
        let (mut cs, mut cr) = mob_conn.open_bi().await.unwrap();
        write_sdr_stream_preamble(&mut cs, ChannelKind::ControlBiStream, 1)
            .await
            .unwrap();
        write_sdr_control_envelope(
            &mut cs,
            &SyncEnvelope {
                kind: "sync.userdata.chunk.v3".to_owned(),
                revision: 3,
                body: r#"{"chunk_b64":""}"#.to_owned(),
            },
            64 * 1024,
        )
        .await
        .unwrap();
        write_sdr_control_envelope(
            &mut cs,
            &SyncEnvelope {
                kind: "sync.userdata.done.v3".to_owned(),
                revision: 3,
                body: r#"{"chunk_count":1,"since_seq":0}"#.to_owned(),
            },
            64 * 1024,
        )
        .await
        .unwrap();
        cs.finish().unwrap();
        let _ = read_sdr_stream_preamble(&mut cr).await.unwrap();
        match read_sdr_control_frame(&mut cr, 64 * 1024).await.unwrap() {
            SdrControlBiStreamFrame::Envelope(ack) => {
                assert_eq!(ack.kind, "sync.userdata.ack_done.v3");
            }
            _ => panic!("expected ack_done envelope"),
        }
        srv_bi_task.await.unwrap();

        mob_conn.close(0u32.into(), b"idle");
        srv_acc.conn.close(0u32.into(), b"idle");
        mob_v3.abort();
        pc_v3.abort();
        mob_client.stun_mux().close_relay_slot_for_addr(mob_vaddr);
        pc_server.stun_mux().close_relay_slot_for_addr(pc_vaddr);

        // =====================================================================
        // 2. :3478 CNUR v2 fallback + Cnsa2Strict QUIC over live Go relay
        // =====================================================================
        let v2_open = relay_cli
            .open_relay_with_transport(&mob_passport, &pc_did, RelayTransportKind::Udp)
            .expect("open_relay v2");
        let pc_v2_inv = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match pc_sig.next_event().await.expect("pc signal v2") {
                    SignalServerEvent::RelayInvite(inv) => break inv,
                    _ => continue,
                }
            }
        })
        .await
        .expect("pc v2 invite");
        let v2_sa = resolve_udp_relay_addr(v2_open.udp_addr.trim(), true)
            .await
            .expect("resolve v2 addr");
        let decode_16 = |s: &str| -> [u8; 16] {
            decode_strict_b64url(s.trim()).unwrap().try_into().unwrap()
        };
        let decode_32 = |s: &str| -> [u8; 32] {
            decode_strict_b64url(s.trim()).unwrap().try_into().unwrap()
        };
        let mob_v2_creds = CnurSessionCredentials {
            relay_addr: v2_sa,
            session_token: CnurSessionToken::new(decode_16(&v2_open.udp_session_token_b64)),
            binding_key: CnurBindingKey::new(decode_32(&v2_open.udp_binding_key_b64)),
            max_payload_bytes: v2_open.udp_max_payload_bytes,
            idle_timeout: Duration::from_secs(v2_open.udp_idle_timeout_s.max(30)),
        };
        let pc_v2_creds = CnurSessionCredentials {
            relay_addr: v2_sa,
            session_token: CnurSessionToken::new(decode_16(&pc_v2_inv.udp_session_token_b64)),
            binding_key: CnurBindingKey::new(decode_32(&pc_v2_inv.udp_binding_key_b64)),
            max_payload_bytes: pc_v2_inv.udp_max_payload_bytes,
            idle_timeout: Duration::from_secs(pc_v2_inv.udp_idle_timeout_s.max(30)),
        };
        let (_v2_stop_tx, v2_stop_rx) = watch::channel(false);
        let (mob_v2_cli, pc_v2_cli) = tokio::join!(
            CnurUdpRelayClient::bind_and_wait_peer(
                mob_v2_creds,
                true,
                Duration::from_secs(3),
                v2_stop_rx.clone()
            ),
            CnurUdpRelayClient::bind_and_wait_peer(
                pc_v2_creds,
                true,
                Duration::from_secs(3),
                v2_stop_rx.clone()
            ),
        );
        let mob_v2_slot = mob_client.stun_mux().allocate_relay_slot().unwrap();
        let mob_v2_vaddr = mob_v2_slot.virtual_addr();
        let pc_v2_slot = pc_server.stun_mux().allocate_relay_slot().unwrap();
        let pc_v2_vaddr = pc_v2_slot.virtual_addr();
        let mob_v2_bridge = spawn_udp_relay_bridge(
            mob_client.stun_mux().clone(),
            mob_v2_slot,
            mob_v2_cli.expect("mob v2 bind"),
            v2_stop_rx.clone(),
        );
        let pc_v2_bridge = spawn_udp_relay_bridge(
            pc_server.stun_mux().clone(),
            pc_v2_slot,
            pc_v2_cli.expect("pc v2 bind"),
            v2_stop_rx.clone(),
        );
        let (mob_v2_q, srv_v2_q) = tokio::join!(
            mob_client.connect_to_pinned(mob_v2_vaddr, &pc_fp, TransportProfile::UdpRelay),
            pc_server.accept_multi_profile(),
        );
        let mob_v2_q = mob_v2_q.expect("Cnsa2Strict over CNUR v2");
        let srv_v2_q = srv_v2_q.expect("accept v2").expect("v2 accepted");
        send_cnip_datagram(&mob_v2_q, &req_frame).unwrap();
        let got_v2 = tokio::time::timeout(Duration::from_secs(3), recv_cnip_datagram(&srv_v2_q.conn))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got_v2.header.request_id, 901);
        mob_v2_q.close(0u32.into(), b"idle");
        srv_v2_q.conn.close(0u32.into(), b"idle");
        mob_v2_bridge.abort();
        pc_v2_bridge.abort();
        mob_client.stun_mux().close_relay_slot_for_addr(mob_v2_vaddr);
        pc_server.stun_mux().close_relay_slot_for_addr(pc_v2_vaddr);

        // =====================================================================
        // 3. WSS relay fallback over live Go relay
        // =====================================================================
        let wss_open = relay_cli
            .open_relay_with_transport(&mob_passport, &pc_did, RelayTransportKind::Wss)
            .expect("open_relay wss");
        let pc_wss_inv = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match pc_sig.next_event().await.expect("pc signal wss") {
                    SignalServerEvent::RelayInvite(inv) => break inv,
                    _ => continue,
                }
            }
        })
        .await
        .expect("pc wss invite");
        let (mob_ws, pc_ws) = tokio::join!(
            RelayWsConn::connect(&relay_ws_base_url, &wss_open.ws_path, &mob_passport),
            RelayWsConn::connect(&relay_ws_base_url, &pc_wss_inv.ws_path, &pc_passport),
        );
        let mob_ws = mob_ws.expect("mob wss connect");
        let pc_ws = pc_ws.expect("pc wss connect");
        let (_ws_stop_tx, ws_stop_rx) = watch::channel(false);
        let mob_ws_slot = mob_client.stun_mux().allocate_relay_slot().unwrap();
        let mob_ws_vaddr = mob_ws_slot.virtual_addr();
        let pc_ws_slot = pc_server.stun_mux().allocate_relay_slot().unwrap();
        let pc_ws_vaddr = pc_ws_slot.virtual_addr();
        let mob_ws_bridge = spawn_relay_bridge(
            mob_client.stun_mux().clone(),
            mob_ws_slot,
            mob_ws,
            ws_stop_rx.clone(),
        );
        let pc_ws_bridge = spawn_relay_bridge(
            pc_server.stun_mux().clone(),
            pc_ws_slot,
            pc_ws,
            ws_stop_rx,
        );
        let (mob_ws_q, srv_ws_q) = tokio::join!(
            mob_client.connect_to_pinned(mob_ws_vaddr, &pc_fp, TransportProfile::WssRelay),
            pc_server.accept_multi_profile(),
        );
        let mob_ws_q = mob_ws_q.expect("QUIC over WSS");
        let srv_ws_q = srv_ws_q.expect("accept wss").expect("wss accepted");
        mob_ws_q.close(0u32.into(), b"idle");
        srv_ws_q.conn.close(0u32.into(), b"idle");
        mob_ws_bridge.abort();
        pc_ws_bridge.abort();
        mob_client.stun_mux().close_relay_slot_for_addr(mob_ws_vaddr);
        pc_server.stun_mux().close_relay_slot_for_addr(pc_ws_vaddr);

        // =====================================================================
        // 4. Shared v2 + v3 concurrent session cap (5th session -> HTTP 429)
        // =====================================================================
        let mut saw_429 = false;
        for idx in 0..8_u8 {
            let res = if idx % 2 == 0 {
                relay_cli
                    .open_relay_sdr(&mob_passport, &pc_did, RelayTransportKind::Udp, Some(3))
                    .map(|_| ())
            } else {
                relay_cli
                    .open_relay_with_transport(&mob_passport, &pc_did, RelayTransportKind::Udp)
                    .map(|_| ())
            };
            if let Err(err) = res {
                assert!(
                    err.is_daily_quota_exceeded() || err.to_string().contains("429"),
                    "expected HTTP 429 quota exceeded on excess concurrent session, got {err}"
                );
                saw_429 = true;
                break;
            }
        }
        assert!(
            saw_429,
            "combined v2 + v3 concurrent UDP relay cap must reject 5th+ session with HTTP 429"
        );

        pc_server.close();
        mob_client.close();
    });

    let _ = std::fs::remove_dir_all(&state_dir);
}
