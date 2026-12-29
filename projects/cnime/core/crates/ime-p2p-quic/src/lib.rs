#![forbid(unsafe_code)]

pub mod crypto;
pub mod hub;
pub mod lan_discovery;
pub mod mdns;
pub mod pairing;
pub mod passport;
pub mod relay_ws;
pub mod selection;
pub mod signal_ws;
pub mod stun_mux;
pub mod stun_probe;
pub mod transport;

pub use crypto::{
    CachedLanPeerAddrs, CryptoError, DEFAULT_HUB_BASE_URL, DEVICE_TOKEN_BYTES,
    DeviceCredentialsBlob, MAX_CACHED_LAN_ADDRS_PER_PEER, MAX_REVOKED_ENTRIES, MDNS_SECRET_BYTES,
    MLDSA87_PUBKEY_BYTES, MLDSA87_SEED_BYTES, MLDSA87_SIG_BYTES, MlDsa87Identity,
    POP_DOMAIN_PREFIX, PlatformKind, PqcManifestPayload, PqcSignedManifest, SHA384_BYTES,
    TrustedPeer, encode_hex, extract_mldsa87_pubkey_from_cert, generate_device_id,
    generate_mdns_secret, sha384_bytes, verify_link_pop, verify_mldsa87,
};
pub use hub::{
    AuthRejectKind, CloudOnlinePeer, CloudPeersSnapshot, HubClient, HubError, HubLinkPollResult,
    HubLinkSession, HubPeerEntry, MAX_RELAY_MAX_FRAME_BYTES, MIN_RELAY_MAX_FRAME_BYTES,
    PassportRefreshResult, PunchAckResponse, PunchSignal, RELAY_SESSION_ID_LEN,
    RELAY_WS_PATH_PREFIX, RelayInviteSignal, RelayNodeClient, RelayOpenResponse,
    RelayPingResponse, classify_http_401_code, fetch_signed_relay_map_url, format_uuid,
    is_valid_relay_session_id, is_valid_relay_ws_path, parse_uuid_bytes, validate_hub_verify_url,
};
pub use lan_discovery::{
    LAN_DISCOVERY_ROTATION_SECS, LAN_DISCOVERY_UDP_PORT, LAN_PROBE_PACKET_BYTES,
    LAN_RESP_PACKET_BYTES, LanResponderState, MAX_LAN_DISCOVERY_CANDIDATES_PER_PEER,
    compute_lan_discovery_tag8, decode_and_verify_lan_response, decode_lan_probe,
    default_lan_probe_destinations, encode_lan_probe, encode_lan_response, probe_lan_peers,
    run_lan_discovery_responder, verify_lan_discovery_tag8,
};
pub use passport::{
    ClientKeySet, ClientPublicKey, ClientSigningKey, DEFAULT_FALLBACK_RELAY_MAP_URL,
    DEFAULT_STUN_PROBE_HOSTS, DOMAIN_PEER_DIRECTORY, DOMAIN_RELAY_MAP, DOMAIN_REVOCATION_PROOF,
    EMBEDDED_CLIENT_PUBKEYS, EMBEDDED_RELAY_MAP_JSON, EnvelopeError, EnvelopeSignature,
    LAN_DISCOVERY_KEY_BYTES, NatType, PeerDirectoryDeviceWire, PeerDirectoryWire, RelayMapNode,
    RelayMapWire, RevocationProofKind, RevocationProofWire, SignedEnvelope, VerifiedPeerDirectory,
    ApplyPeerDirOutcome, VerifiedPeerDirectoryDevice, VerifiedRelayMap, VerifiedRevocationProof,
    apply_verified_peer_directory, apply_verified_relay_map, apply_verified_revocation_proof,
    decode_strict_b64url, embedded_relay_map, encode_b64url, inspect_passport_expiry_unix,
    is_dev_loopback_hub_url, is_valid_cached_lan_addr, load_active_relay_map,
    parse_canonical_uuid, parse_rfc3339_unix_secs, sign_envelope, validate_ed25519_pubkey,
    validate_kid, validate_relay_node_urls, verify_envelope, verify_peer_directory,
    verify_relay_map, verify_revocation_proof,
};
pub use relay_ws::{
    MAX_RELAY_DATAGRAM_BYTES, PreparedRelayOpen, RELAY_IDLE_PING_INTERVAL, RELAY_PONG_TIMEOUT,
    RELAY_READY_TIMEOUT, RelayError, RelayWsConn, ReusableRelayTransport,
    WS_CLOSE_PASSPORT_EXPIRED, WS_CLOSE_PASSPORT_SUPERSEDED, WS_CLOSE_POLICY_VIOLATION,
    WS_CLOSE_SUPERSEDED, open_relay_async, open_relay_reusable_async,
};
pub use signal_ws::{
    SIGNAL_CONNECT_TIMEOUT, SIGNAL_WS_PATH, SignalPresenceFrame, SignalServerEvent, SignalWsConn,
};
pub use stun_mux::{
    CNHP_V2_ROTATION_SECS, DUAL_STUN_TOTAL_TIMEOUT_MS, DualStunResult, MAX_PRFLX_CANDIDATES,
    MAX_RELAY_SLOTS_PER_SOCKET, MAX_RELAY_SLOT_RX_FRAMES, MAX_RELAY_SLOT_TX_FRAMES,
    P2pStunMuxHandle, P2pStunMuxSocket, PUNCH_BURST_DELAYS_MS, PUNCH_PACKET_BYTES,
    PUNCH_V2_PACKET_BYTES, PrflxWatchGuard, RelaySlotGuard, RelayStatsSnapshot, VIRTUAL_RELAY_PORT,
    encode_punch_packet, encode_punch_packet_v2, is_valid_prflx_addr, is_virtual_relay_addr,
    is_virtual_relay_ip, resolve_stun_addrs_v4_only, spawn_relay_bridge, verify_punch_packet_v2,
};
pub use mdns::{
    MDNS_ROTATION_SECS, MDNS_SERVICE_TYPE, compute_mdns_tag16, compute_mdns_tag16_from_secret,
    match_mdns_tag16,
};
pub use pairing::{
    MAX_PAIRING_ENVELOPE_BYTES, PAIRING_NONCE_BYTES, PairAckV2, PairRequestV2, PairingError,
    QrPairingTicket, compute_pair_ack_proof, compute_pair_request_proof, decode_mdns_secret_b64,
    decode_proof_b64, derive_sas_code, encode_mdns_secret_b64, encode_proof_b64,
    export_pairing_ekm, format_sas_grouped, read_envelope_frame, sanitize_device_name,
    verify_pair_ack_proof, verify_pair_request_proof, write_envelope_frame,
    write_envelope_frame_with_limit,
};
pub use selection::{
    BATTERY_PENALTY_MS, COLLAB_TIER_THRESHOLD_MS, ComputePeerProbe, FAST_LAN_SHORTCIRCUIT_MS,
    FAST_TIER_THRESHOLD_MS, FusionOutcome, FusionTier, NO_NEURAL_PENALTY_MS,
    fuse_remote_candidates, fuse_remote_candidates_stable, select_best_compute_peer,
};
pub use stun_probe::{
    STUN_REQ_BYTES, STUN_RESP_BYTES, StunError, decode_probe_response, encode_probe_request,
    encode_probe_response, probe_public_addr,
};
pub use quinn::Connection as P2pConnection;
pub use quinn::ConnectionError as P2pConnectionError;
pub use quinn::RecvStream as P2pRecvStream;
pub use quinn::SendStream as P2pSendStream;
pub use transport::{
    AcceptedPeer, CLIPBOARD_ACK_KIND, CLIPBOARD_DISABLED_KIND, CLIPBOARD_EMPTY_KIND,
    CLIPBOARD_LATEST_KIND, CLIPBOARD_RECENT_TTL, CLIPBOARD_SYNC_KIND, CNIME_P2P_ALPN,
    ClipboardSyncAckV1, ClipboardSyncItemV1, ClipboardSyncLatestReqV1,
    DEFAULT_CLIENT_KEEP_ALIVE, DEFAULT_RETRY_IN_FLIGHT_THRESHOLD, MAX_CLIPBOARD_ENVELOPE_BYTES,
    MAX_CLIPBOARD_TEXT_BYTES,
    MAX_DATAGRAM_FRAME_BYTES, MAX_PROBE_ENVELOPE_BYTES, MAX_QUARANTINED_CONNECTIONS,
    MAX_SESSION_TICKET_AGE, PROBE_PING_KIND, PROBE_PONG_KIND, P2pClient, P2pServer, PairingWindow,
    PeerAuth, ProbePingV1, ProbePongV1, QuarantinePermit, SECP384R1_MLKEM1024,
    SECP384R1_MLKEM1024_GROUP, ServerTrustState, SyncEnvelope, TransportError, TrustPolicy,
    extract_peer_mldsa87_pubkey, pqc_crypto_provider, probe_peer_rtt, recv_cnip_datagram,
    recv_sync_json, send_cnip_datagram, send_sync_json,
};

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use ime_ipc_protocol::{Frame, MessageKind};

    use super::*;

    #[test]
    fn mldsa87_seed_pop_and_manifest_roundtrip() {
        let id = MlDsa87Identity::generate().expect("generate identity");
        assert_eq!(id.public_key_bytes().len(), MLDSA87_PUBKEY_BYTES);

        let id_rebuilt = MlDsa87Identity::from_seed(*id.seed()).expect("rebuild from 32B seed");
        assert_eq!(id.public_key_bytes(), id_rebuilt.public_key_bytes());

        let (cert, _key) = id.generate_self_signed_cert("cnime-test").expect("self signed cert");
        let extracted = extract_mldsa87_pubkey_from_cert(cert.as_ref()).expect("extract pubkey");
        assert_eq!(extracted.as_slice(), id.public_key_bytes());

        let link_id = [7_u8; 16];
        let challenge = [9_u8; SHA384_BYTES];
        let sig = id.sign_link_pop(&link_id, &challenge).expect("sign pop");
        assert_eq!(sig.len(), MLDSA87_SIG_BYTES);
        verify_link_pop(id.public_key_bytes(), &link_id, &challenge, &sig).expect("verify pop");

        let mut bad_challenge = challenge;
        bad_challenge[0] ^= 0xFF;
        assert!(verify_link_pop(id.public_key_bytes(), &link_id, &bad_challenge, &sig).is_err());

        let artifact = b"cnime-lexicon-v1-bytes";
        let manifest = PqcSignedManifest::sign(
            PqcManifestPayload {
                product: "cnime-lexicon".to_owned(),
                version: "20261203.170000".to_owned(),
                artifact_name: "lexicon.bin".to_owned(),
                size: artifact.len() as u64,
                sha384_hex: crypto::encode_hex(&sha384_bytes(artifact)),
            },
            &id,
        )
        .expect("sign manifest");
        manifest
            .verify(id.public_key_bytes(), artifact)
            .expect("verify manifest");
        assert!(manifest.verify(id.public_key_bytes(), b"tampered").is_err());
    }

    #[test]
    fn qr_pairing_and_stun_probe_codec_work() {
        let id = MlDsa87Identity::generate().expect("id");
        let ticket = QrPairingTicket {
            fingerprint_sha384: id.fingerprint_sha384(),
            addr: SocketAddr::from((Ipv4Addr::new(192, 168, 1, 50), 41890)),
            nonce: [0xAB; PAIRING_NONCE_BYTES],
        };
        let uri = ticket.to_uri();
        assert!(uri.len() <= 190, "QR payload too long: {}", uri.len());
        let parsed = QrPairingTicket::from_uri(&uri).expect("parse QR uri");
        assert_eq!(parsed, ticket);

        let tx_id = [0x42; 16];
        let req = encode_probe_request(tx_id);
        assert_eq!(req.len(), STUN_REQ_BYTES);
        let observed = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 19), 54321));
        let mut resp = encode_probe_response(observed, tx_id);
        assert_eq!(resp.len(), STUN_RESP_BYTES);
        assert_eq!(decode_probe_response(&resp, &tx_id).unwrap(), observed);

        resp[42] ^= 0x01;
        assert_eq!(
            decode_probe_response(&resp, &tx_id),
            Err(StunError::IntegrityMismatch)
        );
    }

    #[test]
    fn peer_selection_and_three_tier_fusion_enforce_anti_jump() {
        let desk = ComputePeerProbe {
            device_id: [1; 16],
            quic_rtt_ms: 8,
            infer_benchmark_ms: 4,
            on_ac_power: true,
            has_neural: true,
        };
        let laptop_battery = ComputePeerProbe {
            device_id: [2; 16],
            quic_rtt_ms: 6,
            infer_benchmark_ms: 5,
            on_ac_power: false,
            has_neural: true,
        };
        let no_neural_lan = ComputePeerProbe {
            device_id: [3; 16],
            quic_rtt_ms: 2,
            infer_benchmark_ms: 1,
            on_ac_power: true,
            has_neural: false,
        };
        assert_eq!(no_neural_lan.effective_ms(), 43);
        assert_eq!(
            select_best_compute_peer(&[no_neural_lan, laptop_battery, desk]),
            Some([1; 16])
        );

        let local = vec!["本地首选".to_owned(), "本地次选".to_owned()];
        let remote = vec!["云端整句".to_owned(), "本地次选".to_owned()];

        let fast = fuse_remote_candidates(&local, &remote, 18, 1, 2, 1, 2);
        assert_eq!(fast.tier, FusionTier::FastReplace);
        assert_eq!(fast.candidates[0], "云端整句");

        let collab = fuse_remote_candidates(&local, &remote, 75, 1, 2, 1, 2);
        assert_eq!(collab.tier, FusionTier::CollabLockedFirst);
        assert_eq!(collab.candidates[0], "本地首选");
        assert_eq!(collab.candidates[1], "云端整句");

        let stale = fuse_remote_candidates(&local, &remote, 20, 1, 3, 1, 2);
        assert_eq!(stale.tier, FusionTier::FallbackLocalOnly);
        assert_eq!(stale.candidates, local);
    }

    #[tokio::test]
    async fn pqc_quic_mutual_auth_qr_pairing_and_cnip_datagram_roundtrip() {
        let server_id = MlDsa87Identity::generate().expect("server id");
        let client_id = MlDsa87Identity::generate().expect("client id");
        let rogue_id = MlDsa87Identity::generate().expect("rogue id");

        let server_pk = server_id.public_key_array();
        let client_pk = client_id.public_key_array();
        let learned_server_pk = Arc::new(Mutex::new(None));

        let server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &server_id,
            TrustPolicy::PinnedPubkeys(vec![client_pk]),
        )
        .expect("bind server");
        let server_addr = server.local_addr().expect("server local addr");

        // QR pairing client learns and verifies server's 2592B ML-DSA-87 pubkey via SHA-384 fingerprint.
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &client_id,
            TrustPolicy::PairingFingerprint {
                expected_sha384: server_id.fingerprint_sha384(),
                learned_pubkey: Arc::clone(&learned_server_pk),
            },
        )
        .expect("create client");

        let server_task = tokio::spawn(async move {
            let conn = server
                .accept()
                .await
                .expect("accept ok")
                .expect("connection present");
            let frame = recv_cnip_datagram(&conn).await.expect("recv frame");
            assert_eq!(frame.header.kind, MessageKind::RankRequest);
            assert_eq!(frame.payload, b"ping-cnip");

            let reply = Frame::new(
                MessageKind::RankResponse,
                b"pong-cnip".to_vec(),
                frame.header.session_nonce,
                frame.header.request_id,
                frame.header.context_id,
                frame.header.generation,
            )
            .expect("build reply");
            send_cnip_datagram(&conn, &reply).expect("send reply");

            // Reject rogue client attempting to connect with untrusted ML-DSA-87 key.
            let rogue_res = tokio::time::timeout(Duration::from_secs(3), server.accept()).await;
            match rogue_res {
                Ok(Err(_)) | Ok(Ok(None)) => {}
                Ok(Ok(Some(_))) => panic!("rogue client must not be accepted"),
                Err(_) => panic!("timed out waiting for rogue rejection"),
            }
            server.close();
        });

        let conn = client.connect(server_addr).await.expect("client connect");
        assert_eq!(*learned_server_pk.lock().unwrap(), Some(server_pk));

        let req = Frame::new(MessageKind::RankRequest, b"ping-cnip".to_vec(), 1, 2, 3, 4)
            .expect("build req");
        send_cnip_datagram(&conn, &req).expect("send req");
        let resp = recv_cnip_datagram(&conn).await.expect("recv resp");
        assert_eq!(resp.header.kind, MessageKind::RankResponse);
        assert_eq!(resp.payload, b"pong-cnip");

        // Rogue client connection attempt must be rejected by server mTLS auth.
        let rogue_client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &rogue_id,
            TrustPolicy::PinnedPubkeys(vec![server_pk]),
        )
        .expect("rogue client");
        if let Ok(rogue_conn) = rogue_client.connect(server_addr).await {
            let err = tokio::time::timeout(Duration::from_secs(3), rogue_conn.accept_uni())
                .await
                .expect("rogue closed promptly");
            assert!(err.is_err(), "rogue connection must be closed by server");
        }

        client.close();
        rogue_client.close();
        server_task.await.expect("server task finish");
    }

    #[tokio::test]
    async fn strict_aes256_cipher_and_adaptive_retry_and_resumption_work() {
        let server_id = MlDsa87Identity::generate().expect("server id");
        let client_id = MlDsa87Identity::generate().expect("client id");
        let client_pk = client_id.public_key_array();
        let server_pk = server_id.public_key_array();

        let mut server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &server_id,
            TrustPolicy::PinnedPubkeys(vec![client_pk]),
        )
        .expect("bind server");
        // Force Retry for first unverified connection, then verified IP skips Retry on reconnect.
        server.set_retry_threshold(0);
        let server_addr = server.local_addr().expect("server local addr");

        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &client_id,
            TrustPolicy::PinnedPubkeys(vec![server_pk]),
        )
        .expect("client");

        // Also build a rogue-cipher client offering ONLY AES-128-GCM-SHA256 (non-CNSA).
        let (cert, key) = client_id
            .generate_self_signed_cert("cnime-client")
            .expect("cert");
        let mut weak_provider = (*pqc_crypto_provider()).clone();
        weak_provider.cipher_suites =
            vec![rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256];
        #[derive(Debug)]
        struct AllowAnyServer;
        impl rustls::client::danger::ServerCertVerifier for AllowAnyServer {
            fn verify_server_cert(
                &self,
                _: &rustls::pki_types::CertificateDer<'_>,
                _: &[rustls::pki_types::CertificateDer<'_>],
                _: &rustls::pki_types::ServerName<'_>,
                _: &[u8],
                _: rustls::pki_types::UnixTime,
            ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
                Ok(rustls::client::danger::ServerCertVerified::assertion())
            }
            fn verify_tls12_signature(
                &self,
                _: &[u8],
                _: &rustls::pki_types::CertificateDer<'_>,
                _: &rustls::DigitallySignedStruct,
            ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
                Err(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::BadSignature,
                ))
            }
            fn verify_tls13_signature(
                &self,
                _: &[u8],
                _: &rustls::pki_types::CertificateDer<'_>,
                _: &rustls::DigitallySignedStruct,
            ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
                Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
            }
            fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                vec![rustls::SignatureScheme::ML_DSA_87]
            }
        }
        let mut weak_tls = rustls::ClientConfig::builder_with_provider(Arc::new(weak_provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("tls")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AllowAnyServer))
            .with_client_auth_cert(vec![cert], (*key).clone_key())
            .expect("client cert");
        weak_tls.alpn_protocols = vec![CNIME_P2P_ALPN.to_vec()];
        let weak_quic_tls = quinn::crypto::rustls::QuicClientConfig::try_from(weak_tls).unwrap();
        let mut weak_ep =
            quinn::Endpoint::client(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        weak_ep.set_default_client_config(quinn::ClientConfig::new(Arc::new(weak_quic_tls)));

        let server_task = tokio::spawn(async move {
            // 1. Accept first connection (after Retry since threshold=0).
            let c1 = server.accept().await.expect("c1").expect("conn1");
            let mut s1 = c1.open_uni().await.expect("s1");
            s1.finish().expect("finish s1");
            let _ = c1.closed().await;
            // 2. Accept second connection from same client (verified IP + session resumption).
            let c2 = server.accept().await.expect("c2").expect("conn2");
            let mut s2 = c2.open_uni().await.expect("s2");
            s2.finish().expect("finish s2");
            let _ = c2.closed().await;
            // 3. Reject weak AES-128-only handshake.
            let weak_res = tokio::time::timeout(Duration::from_secs(3), server.accept()).await;
            if let Ok(Ok(Some(_))) = weak_res {
                panic!("AES-128-only client must never negotiate a session");
            }
            server.close();
        });

        let conn1 = client.connect(server_addr).await.expect("connect 1");
        let _ = conn1.accept_uni().await.expect("server accepted 1");
        conn1.close(0u32.into(), b"bye1");
        let conn2 = client.connect(server_addr).await.expect("connect 2");
        let _ = conn2.accept_uni().await.expect("server accepted 2");
        conn2.close(0u32.into(), b"bye2");

        let weak_connect = tokio::time::timeout(
            Duration::from_secs(3),
            weak_ep.connect(server_addr, "cnime-pc").unwrap(),
        )
        .await;
        if let Ok(Ok(conn)) = weak_connect {
            let err = tokio::time::timeout(Duration::from_secs(2), conn.accept_uni())
                .await
                .expect("weak closed promptly");
            assert!(err.is_err(), "AES-128-only connection must be closed");
        }

        client.close();
        weak_ep.close(0u32.into(), b"done");
        server_task.await.expect("server finish");
    }

    #[test]
    fn mdns_rotating_tag_matches_adjacent_slots_and_rejects_expired_or_unknown() {
        let pc_id = MlDsa87Identity::generate().expect("pc id");
        let other_id = MlDsa87Identity::generate().expect("other id");
        let pc_pk = pc_id.public_key_array();
        let peer = TrustedPeer {
            device_id: [0xAA; 16],
            device_name: "Office-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: sha384_bytes(&pc_pk).to_vec(),
            mldsa87_pubkey: pc_pk.to_vec(),
            mdns_secret: None,
            hub_only: false,
        };
        let base_secs = 1_800_000_000_u64;
        let tag_now = compute_mdns_tag16(&pc_pk, base_secs);
        let tag_prev = compute_mdns_tag16(&pc_pk, base_secs - MDNS_ROTATION_SECS);
        let tag_next = compute_mdns_tag16(&pc_pk, base_secs + MDNS_ROTATION_SECS);
        let tag_old = compute_mdns_tag16(&pc_pk, base_secs - MDNS_ROTATION_SECS * 2);
        let tag_other = compute_mdns_tag16(&other_id.public_key_array(), base_secs);

        assert_eq!(tag_now.len(), 16);
        assert_ne!(tag_now, tag_prev);
        assert_eq!(
            match_mdns_tag16(&tag_now, std::slice::from_ref(&peer), base_secs),
            Some(&peer)
        );
        assert_eq!(
            match_mdns_tag16(&tag_prev, std::slice::from_ref(&peer), base_secs),
            Some(&peer)
        );
        assert_eq!(
            match_mdns_tag16(&tag_next, std::slice::from_ref(&peer), base_secs),
            Some(&peer)
        );
        assert_eq!(
            match_mdns_tag16(&tag_old, std::slice::from_ref(&peer), base_secs),
            None
        );
        assert_eq!(match_mdns_tag16(&tag_other, &[peer], base_secs), None);
    }

    #[test]
    fn sanitize_device_name_strips_controls_and_enforces_bounds() {
        assert_eq!(
            sanitize_device_name("  \x07SH-51C\nPhone\u{007f}  ").unwrap(),
            "SH-51CPhone"
        );
        assert_eq!(sanitize_device_name("\x00\x1f  "), Err(PairingError::InvalidDeviceName));
        assert_eq!(
            sanitize_device_name(&"a".repeat(65)),
            Err(PairingError::InvalidDeviceName)
        );
        assert_eq!(sanitize_device_name(&"中".repeat(64)).unwrap().chars().count(), 64);
    }

    #[tokio::test]
    async fn dynamic_server_pairing_enforces_quarantine_limit_single_failure_burn_and_sas_upgrade() {
        let pc_id = MlDsa87Identity::generate().expect("pc id");
        let mob1_id = MlDsa87Identity::generate().expect("mob1 id");
        let mob2_id = MlDsa87Identity::generate().expect("mob2 id");
        let mob3_id = MlDsa87Identity::generate().expect("mob3 id");
        let pc_fp = pc_id.fingerprint_sha384();
        let mob1_pk = mob1_id.public_key_array();

        let state = Arc::new(Mutex::new(ServerTrustState::default()));
        let server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &pc_id,
            TrustPolicy::DynamicServer(Arc::clone(&state)),
        )
        .expect("bind server");
        let server_addr = server.local_addr().expect("addr");

        // 1. When active_pairing is None, unknown clients are rejected during TLS handshake.
        let c1 = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob1_id,
            TrustPolicy::PairingFingerprint {
                expected_sha384: pc_fp,
                learned_pubkey: Arc::new(Mutex::new(None)),
            },
        )
        .expect("c1");
        let closed_attempt = tokio::time::timeout(Duration::from_secs(2), c1.connect(server_addr)).await;
        if let Ok(Ok(conn)) = closed_attempt {
            assert!(
                tokio::time::timeout(Duration::from_secs(2), conn.accept_uni())
                    .await
                    .expect("prompt close")
                    .is_err()
            );
        }
        // Drain the rejected incoming handshake on the server side so later steps start clean.
        assert!(
            tokio::time::timeout(Duration::from_secs(2), server.accept_classified())
                .await
                .expect("rejected handshake drained")
                .is_err()
        );

        // 2. Open pairing window with wrong proof -> burned in 1 attempt!
        let nonce_a = [0x11; PAIRING_NONCE_BYTES];
        {
            let mut g = state.lock().unwrap();
            g.active_pairing = Some(PairingWindow {
                nonce: nonce_a,
                expires_at: std::time::Instant::now() + Duration::from_secs(60),
                active_quarantined: 0,
            });
        }

        // Concurrently hold 2 quarantined connections (mob2 & mob3) to verify 3rd is blocked at MAX=2,
        // and verify bad proof from mob1 burns the window.
        let c2 = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob2_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .expect("c2");
        let c3 = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob3_id,
            TrustPolicy::PinnedPubkeys(vec![pc_id.public_key_array()]),
        )
        .expect("c3");

        let server_arc = Arc::new(server);
        let srv_handle = Arc::clone(&server_arc);
        let state_srv = Arc::clone(&state);
        let release_q2 = Arc::new(tokio::sync::Notify::new());
        let release_q2_srv = Arc::clone(&release_q2);
        let srv_task = tokio::spawn(async move {
            async fn next_accepted(srv: &P2pServer) -> AcceptedPeer {
                loop {
                    match srv.accept_classified().await {
                        Ok(Some(peer)) => return peer,
                        Ok(None) => panic!("server closed early"),
                        Err(_) => continue,
                    }
                }
            }
            let p1 = next_accepted(&srv_handle).await;
            let p2 = next_accepted(&srv_handle).await;
            assert!(matches!(p1.auth, PeerAuth::Quarantined { .. }));
            assert!(matches!(p2.auth, PeerAuth::Quarantined { .. }));
            assert_eq!(state_srv.lock().unwrap().active_pairing.as_ref().unwrap().active_quarantined, 2);

            // Hold p1 and p2 in quarantine until the test finishes checking that c1 (3rd peer) is blocked.
            release_q2_srv.notified().await;
            drop(p1);
            drop(p2);
            assert_eq!(state_srv.lock().unwrap().active_pairing.as_ref().unwrap().active_quarantined, 0);

            // Next quarantined peer sends WRONG proof -> burn active_pairing immediately.
            let bad = next_accepted(&srv_handle).await;
            let PeerAuth::Quarantined { nonce, permit } = bad.auth else {
                panic!("expected quarantined");
            };
            let (_s, mut r) = bad.conn.accept_bi().await.unwrap();
            let env = read_envelope_frame(&mut r, MAX_PAIRING_ENVELOPE_BYTES).await.unwrap();
            let req: PairRequestV2 = serde_json::from_str(&env.body).unwrap();
            let ekm = export_pairing_ekm(&bad.conn, &nonce).unwrap();
            let proof = decode_proof_b64(&req.proof_b64).unwrap();
            assert!(verify_pair_request_proof(&nonce, &ekm, &sha384_bytes(&bad.peer_pubkey), &pc_fp, &proof).is_err());
            state_srv.lock().unwrap().active_pairing = None;
            drop(permit);
            bad.conn.close(0u32.into(), b"bad-proof");

            // Re-open window for legitimate SAS pairing with mob1.
            let nonce_b = [0x22; PAIRING_NONCE_BYTES];
            state_srv.lock().unwrap().active_pairing = Some(PairingWindow {
                nonce: nonce_b,
                expires_at: std::time::Instant::now() + Duration::from_secs(60),
                active_quarantined: 0,
            });
            let good = srv_handle.accept_classified().await.unwrap().unwrap();
            let PeerAuth::Quarantined { nonce: n2, permit: perm2 } = good.auth else {
                panic!("expected quarantined");
            };
            let (mut send, mut recv) = good.conn.accept_bi().await.unwrap();
            let env = read_envelope_frame(&mut recv, MAX_PAIRING_ENVELOPE_BYTES).await.unwrap();
            let req: PairRequestV2 = serde_json::from_str(&env.body).unwrap();
            let ekm = export_pairing_ekm(&good.conn, &n2).unwrap();
            let m_fp = sha384_bytes(&good.peer_pubkey);
            let proof = decode_proof_b64(&req.proof_b64).unwrap();
            verify_pair_request_proof(&n2, &ekm, &m_fp, &pc_fp, &proof).expect("valid proof");
            let server_sas = derive_sas_code(&ekm, &pc_fp, &m_fp);

            // Simulate human confirmation: pin peer key, destroy window, send ack.
            {
                let mut g = state_srv.lock().unwrap();
                g.pinned_pubkeys.push(good.peer_pubkey);
                g.active_pairing = None;
            }
            drop(perm2);
            let ack_proof = compute_pair_ack_proof(&n2, &ekm, &pc_fp, &m_fp);
            let ack = PairAckV2 {
                accepted: true,
                pc_device_id_hex: "00".repeat(16),
                pc_device_name: "Win-PC".to_owned(),
                pc_platform: PlatformKind::Windows,
                ack_proof_b64: encode_proof_b64(&ack_proof),
                reason: None,
                mdns_secret_b64: None,
            };
            write_envelope_frame(
                &mut send,
                &SyncEnvelope {
                    kind: "pair.ack.v2".to_owned(),
                    revision: 2,
                    body: serde_json::to_string(&ack).unwrap(),
                },
            )
            .await
            .unwrap();
            send.finish().unwrap();

            // Reconnect later with window closed: mob1 must now be Pinned!
            let pinned = next_accepted(&srv_handle).await;
            assert!(matches!(pinned.auth, PeerAuth::Pinned));
            assert_eq!(pinned.peer_pubkey, mob1_pk);
            let mut uni = pinned.conn.open_uni().await.unwrap();
            uni.finish().unwrap();
            let _ = pinned.conn.closed().await;
            srv_handle.close();
            server_sas
        });

        let conn_c2 = c2.connect(server_addr).await.expect("c2 connect");
        let conn_c3 = c3.connect(server_addr).await.expect("c3 connect");
        for _ in 0..40 {
            if state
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
        // 3rd concurrent quarantined connection must fail TLS verification while 2 are active.
        if let Ok(Ok(c1_blocked)) = tokio::time::timeout(Duration::from_millis(500), c1.connect(server_addr)).await {
            let err = tokio::time::timeout(Duration::from_secs(2), c1_blocked.accept_uni())
                .await
                .expect("blocked peer closed promptly");
            assert!(err.is_err(), "3rd quarantined connection must be closed by server");
        }
        release_q2.notify_one();
        conn_c2.close(0u32.into(), b"done");
        conn_c3.close(0u32.into(), b"done");
        for _ in 0..40 {
            if state
                .lock()
                .unwrap()
                .active_pairing
                .as_ref()
                .is_some_and(|w| w.active_quarantined == 0)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        // Wrong proof triggers single-failure burn.
        let bad_conn = c1.connect(server_addr).await.expect("bad connect");
        let (mut bad_s, _bad_r) = bad_conn.open_bi().await.unwrap();
        let bad_req = PairRequestV2 {
            device_id_hex: "11".repeat(16),
            device_name: "Rogue-Attempt".to_owned(),
            platform: PlatformKind::Android,
            proof_b64: encode_proof_b64(&[0xFF; 48]),
        };
        write_envelope_frame(
            &mut bad_s,
            &SyncEnvelope {
                kind: "pair.request.v2".to_owned(),
                revision: 2,
                body: serde_json::to_string(&bad_req).unwrap(),
            },
        )
        .await
        .unwrap();
        bad_s.finish().unwrap();
        let _ = bad_conn.closed().await;

        // Wait briefly for server to re-open nonce_b window.
        for _ in 0..20 {
            if state.lock().unwrap().active_pairing.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let nonce_b = [0x22; PAIRING_NONCE_BYTES];
        let good_conn = c1.connect(server_addr).await.expect("good connect");
        let ekm = export_pairing_ekm(&good_conn, &nonce_b).unwrap();
        let m_fp = mob1_id.fingerprint_sha384();
        let client_sas = derive_sas_code(&ekm, &pc_fp, &m_fp);
        let proof = compute_pair_request_proof(&nonce_b, &ekm, &m_fp, &pc_fp);
        let (mut good_s, mut good_r) = good_conn.open_bi().await.unwrap();
        let req = PairRequestV2 {
            device_id_hex: "aa".repeat(16),
            device_name: "SH-51C".to_owned(),
            platform: PlatformKind::Android,
            proof_b64: encode_proof_b64(&proof),
        };
        write_envelope_frame(
            &mut good_s,
            &SyncEnvelope {
                kind: "pair.request.v2".to_owned(),
                revision: 2,
                body: serde_json::to_string(&req).unwrap(),
            },
        )
        .await
        .unwrap();
        good_s.finish().unwrap();

        let ack_env = read_envelope_frame(&mut good_r, MAX_PAIRING_ENVELOPE_BYTES).await.unwrap();
        let ack: PairAckV2 = serde_json::from_str(&ack_env.body).unwrap();
        assert!(ack.accepted);
        let ack_proof = decode_proof_b64(&ack.ack_proof_b64).unwrap();
        verify_pair_ack_proof(&nonce_b, &ekm, &pc_fp, &m_fp, &ack_proof).unwrap();
        good_conn.close(0u32.into(), b"paired");

        // Reconnect without active_pairing window.
        let pinned_conn = c1.connect(server_addr).await.expect("pinned reconnect");
        let _ = pinned_conn.accept_uni().await.expect("pinned stream");
        pinned_conn.close(0u32.into(), b"done");

        let server_sas = srv_task.await.expect("server finish");
        assert_eq!(client_sas, server_sas);
        c1.close();
        c2.close();
        c3.close();
    }

    #[tokio::test]
    async fn stun_mux_coexists_with_pqc_quic_datagrams_and_punch_packets() {
        let srv_id = MlDsa87Identity::generate().expect("srv");
        let cli_id = MlDsa87Identity::generate().expect("cli");
        let server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &srv_id,
            TrustPolicy::PinnedPubkeys(vec![cli_id.public_key_array()]),
        )
        .expect("bind server");
        let server_addr = server.local_addr().expect("srv addr");

        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &cli_id,
            TrustPolicy::PinnedPubkeys(vec![srv_id.public_key_array()]),
        )
        .expect("client");
        let cli_mux = client.stun_mux().clone();
        let cli_port_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, cli_mux.local_addr().unwrap().port()));

        // Mock STUN UDP responder reflecting observed source addr + sending CNHP punch burst.
        let stun_sock = tokio::net::UdpSocket::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .expect("bind mock stun");
        let stun_addr = stun_sock.local_addr().unwrap();
        let stun_task = tokio::spawn(async move {
            let mut buf = [0_u8; 64];
            let (n, peer) = stun_sock.recv_from(&mut buf).await.unwrap();
            assert_eq!(n, STUN_REQ_BYTES);
            let tx_id: [u8; 16] = buf[8..24].try_into().unwrap();
            let reflected = SocketAddr::from((Ipv4Addr::new(203, 0, 113, 88), peer.port()));
            let resp = encode_probe_response(reflected, tx_id);
            stun_sock.send_to(&resp, peer).await.unwrap();
            // Also inject CNHP hole-punch packets directly at the QUIC client socket.
            let punch = encode_punch_packet();
            stun_sock.send_to(&punch, cli_port_addr).await.unwrap();
        });

        let srv_task = tokio::spawn(async move {
            let conn = server.accept().await.unwrap().unwrap();
            let req = recv_cnip_datagram(&conn).await.unwrap();
            assert_eq!(req.payload, b"mux-ok");
            let reply = Frame::new(
                MessageKind::RankResponse,
                b"mux-ack".to_vec(),
                req.header.session_nonce,
                req.header.request_id,
                req.header.context_id,
                req.header.generation,
            )
            .unwrap();
            send_cnip_datagram(&conn, &reply).unwrap();
            let _ = conn.closed().await;
            server.close();
        });

        let conn = client.connect(server_addr).await.expect("connect");
        let observed = cli_mux
            .probe_public_addr(stun_addr, Duration::from_secs(2))
            .await
            .expect("stun mux probe");
        assert_eq!(observed.ip(), IpAddr::V4(Ipv4Addr::new(203, 0, 113, 88)));
        assert_eq!(observed.port(), cli_port_addr.port());

        let f = Frame::new(MessageKind::RankRequest, b"mux-ok".to_vec(), 9, 8, 7, 6).unwrap();
        send_cnip_datagram(&conn, &f).unwrap();
        let r = recv_cnip_datagram(&conn).await.unwrap();
        assert_eq!(r.payload, b"mux-ack");

        conn.close(0u32.into(), b"done");
        client.close();
        srv_task.await.unwrap();
        stun_task.await.unwrap();
    }

    fn read_mock_http_request(stream: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut raw = Vec::with_capacity(4096);
        let mut chunk = [0_u8; 4096];
        let mut expected_total: Option<usize> = None;
        let mut chunked_body_start: Option<usize> = None;
        loop {
            if let Some(target) = expected_total
                && raw.len() >= target
            {
                break;
            }
            if let Some(start) = chunked_body_start
                && raw[start..].windows(5).any(|w| w == b"0\r\n\r\n")
            {
                break;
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
            if expected_total.is_none()
                && chunked_body_start.is_none()
                && let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n")
            {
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
        String::from_utf8_lossy(&raw).into_owned()
    }

    fn write_mock_http_response(stream: &mut std::net::TcpStream, status: &str, body: &str) {
        use std::io::{Read, Write};
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(resp.as_bytes()).unwrap();
        let _ = stream.flush();
        // Graceful half-close + EOF drain prevents Windows Winsock from emitting TCP RST (10053)
        // before the HTTP client finishes reading the response.
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut drain = [0_u8; 64];
        while matches!(stream.read(&mut drain), Ok(n) if n > 0) {}
    }

    fn make_test_passport(kid: &str, exp: i64) -> String {
        let payload = serde_json::json!({
            "v": 1,
            "kid": kid,
            "uid": "11111111-1111-7111-8111-111111111111",
            "did": "22222222-2222-7222-8222-222222222222",
            "srv": false,
            "pk": encode_b64url(&[0xAA_u8; 48]),
            "gen": 1,
            "ue": 1,
            "iat": exp - 86400,
            "exp": exp,
        });
        let raw = serde_json::to_vec(&payload).unwrap();
        format!(
            "v1.{kid}.{}.{}",
            encode_b64url(&raw),
            encode_b64url(&[0x11_u8; 64])
        )
    }

    #[test]
    fn hub_client_link_poll_passport_refresh_and_cloud_relay_node_client_flow() {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD as B64;
        use std::net::TcpListener;

        let pc_id = MlDsa87Identity::generate().unwrap();
        let phone_id = MlDsa87Identity::generate().unwrap();
        let uid = [0x01_u8; 16];
        let pc_uuid = [0x11_u8; 16];
        let phone_uuid = [0x22_u8; 16];
        let tok = [0x5A_u8; DEVICE_TOKEN_BYTES];
        let link_uuid = [0x33_u8; 16];
        let challenge = [0x44_u8; SHA384_BYTES];
        let lan_key = [0x88_u8; 32];

        let client_sk = ClientSigningKey::generate("ck-test").unwrap();
        let client_ks = ClientKeySet::new(vec![client_sk.public_key()]).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let ws_base_url = format!("ws://{}", listener.local_addr().unwrap());
        let mock_verify_url = format!("{base_url}/link?code=ABCD-2345");
        let passport_tok = make_test_passport("rk-test", 1_900_000_000);

        let peer_dir_env = sign_envelope(
            DOMAIN_PEER_DIRECTORY,
            &PeerDirectoryWire {
                v: 1,
                uid: format_uuid(&uid),
                user_epoch: 1,
                dir_seq: 3,
                lan_discovery_key_b64: encode_b64url(&lan_key),
                issued_at: 1_798_400_000,
                devices: vec![
                    PeerDirectoryDeviceWire {
                        device_id: format_uuid(&pc_uuid),
                        device_name: "Sam-PC".to_owned(),
                        platform: "windows".to_owned(),
                        can_serve_compute: true,
                        mldsa87_pubkey_b64: B64.encode(pc_id.public_key_bytes()),
                        pubkey_sha384_hex: encode_hex(&pc_id.fingerprint_sha384()),
                        passport_gen: 1,
                    },
                    PeerDirectoryDeviceWire {
                        device_id: format_uuid(&phone_uuid),
                        device_name: "SH-51C".to_owned(),
                        platform: "android".to_owned(),
                        can_serve_compute: false,
                        mldsa87_pubkey_b64: B64.encode(phone_id.public_key_bytes()),
                        pubkey_sha384_hex: encode_hex(&phone_id.fingerprint_sha384()),
                        passport_gen: 1,
                    },
                ],
            },
            &[&client_sk],
        )
        .unwrap();
        let relay_map_env = sign_envelope(
            DOMAIN_RELAY_MAP,
            &RelayMapWire {
                v: 1,
                map_seq: 2,
                generated_at: 1_798_400_000,
                nodes: vec![RelayMapNode {
                    id: "jp-osaka-1".to_owned(),
                    region: "ap-osaka".to_owned(),
                    signal_base_url: base_url.clone(),
                    relay_ws_base_url: ws_base_url,
                    stun_addrs: vec!["127.0.0.1:3478".to_owned()],
                    priority: 100,
                }],
            },
            &[&client_sk],
        )
        .unwrap();

        let phone_pk_raw = phone_id.public_key_bytes().to_vec();
        let passport_srv = passport_tok.clone();
        let dir_srv = peer_dir_env.clone();
        let rmap_srv = relay_map_env.clone();

        let srv = std::thread::spawn(move || {
            let mut poll_calls = 0_u32;
            for _ in 0..8 {
                let (mut stream, _) = listener.accept().unwrap();
                let text = read_mock_http_request(&mut stream);
                let first_line = text.lines().next().unwrap_or("");
                let body = text.split_once("\r\n\r\n").map(|x| x.1).unwrap_or("");
                let (status, json_body) = if first_line.starts_with("POST /api/v1/ime/link/init") {
                    (
                        "200 OK",
                        serde_json::json!({
                            "link_id": format_uuid(&link_uuid),
                            "user_code": "ABCD-2345",
                            "challenge_b64": B64.encode(challenge),
                            "verify_url": mock_verify_url,
                        })
                        .to_string(),
                    )
                } else if first_line.starts_with("POST /api/v1/ime/link/prove") {
                    let v: serde_json::Value = serde_json::from_str(body).unwrap();
                    let sig = B64.decode(v["signature_b64"].as_str().unwrap()).unwrap();
                    verify_link_pop(&phone_pk_raw, &link_uuid, &challenge, &sig).unwrap();
                    ("200 OK", r#"{"pop_verified":true}"#.to_owned())
                } else if first_line.starts_with("POST /api/v1/ime/link/poll") {
                    poll_calls += 1;
                    if poll_calls == 1 {
                        ("202 Accepted", r#"{"status":"pending"}"#.to_owned())
                    } else {
                        (
                            "200 OK",
                            serde_json::json!({
                                "status": "linked",
                                "user_id": format_uuid(&uid),
                                "self_device_id": format_uuid(&phone_uuid),
                                "device_token_b64": B64.encode(tok),
                                "passport": passport_srv,
                                "passport_expires_at": "2030-03-17T00:00:00Z",
                                "peer_directory": dir_srv,
                                "relay_map": rmap_srv,
                            })
                            .to_string(),
                        )
                    }
                } else if first_line.starts_with("POST /api/v1/ime/passport/refresh") {
                    assert!(text.contains(&format!("Bearer {}", B64.encode(tok))));
                    let v: serde_json::Value = serde_json::from_str(body).unwrap();
                    assert_eq!(v["infer_benchmark_ms"].as_i64(), Some(19));
                    (
                        "200 OK",
                        serde_json::json!({
                            "passport": passport_srv,
                            "passport_expires_at": "2030-03-17T00:00:00Z",
                            "peer_directory": dir_srv,
                            "relay_map": rmap_srv,
                        })
                        .to_string(),
                    )
                } else if first_line.starts_with("GET /ping") {
                    (
                        "200 OK",
                        r#"{"ok":true,"ready":true,"node_id":"jp-osaka-1"}"#.to_owned(),
                    )
                } else if first_line.starts_with("GET /api/v1/ime/peers") {
                    assert!(text.contains(&format!("Bearer {passport_srv}")));
                    assert!(!text.contains(&B64.encode(tok)));
                    (
                        "200 OK",
                        serde_json::json!({
                            "self_device_id": format_uuid(&phone_uuid),
                            "node_id": "jp-osaka-1",
                            "peers": [{
                                "device_id": format_uuid(&pc_uuid),
                                "lan_addrs": ["192.168.1.50:41890"],
                                "ipv6_addrs": ["[2001:db8::1]:41890"],
                                "stun_ipv4": "203.0.113.10:41890",
                                "nat_type": "cone",
                                "infer_benchmark_ms": 4,
                                "on_ac_power": true,
                                "relay_id": "jp-osaka-1",
                                "signal_ready": true,
                                "updated_at": "2026-12-28T00:00:00Z"
                            }]
                        })
                        .to_string(),
                    )
                } else if first_line.starts_with("POST /api/v1/ime/punch") {
                    assert!(text.contains(&format!("Bearer {passport_srv}")));
                    ("200 OK", r#"{"delivered":true,"target_nat_type":"cone"}"#.to_owned())
                } else {
                    ("404 Not Found", r#"{"error":"not_found"}"#.to_owned())
                };
                write_mock_http_response(&mut stream, status, &json_body);
            }
        });

        let client = HubClient::new(&base_url).unwrap();
        let sess = client
            .start_link(&phone_id, "SH-51C", PlatformKind::Android, false)
            .unwrap();
        assert_eq!(sess.user_code, "ABCD-2345");
        assert_eq!(
            client.poll_link(&sess, &client_ks, true).unwrap(),
            HubLinkPollResult::Pending
        );
        let linked = client.poll_link(&sess, &client_ks, true).unwrap();
        let HubLinkPollResult::Linked {
            user_id,
            self_device_id,
            device_token,
            passport,
            peer_directory,
            relay_map,
            ..
        } = linked
        else {
            panic!("expected linked outcome");
        };
        assert_eq!(user_id, uid);
        assert_eq!(self_device_id, phone_uuid);
        assert_eq!(device_token, tok);
        assert_eq!(peer_directory.dir_seq, 3);
        assert_eq!(peer_directory.lan_discovery_key, lan_key);
        assert_eq!(relay_map.map_seq, 2);

        let refreshed = client
            .refresh_passport(&tok, Some(uid), Some(19), &client_ks, true)
            .unwrap();
        assert_eq!(refreshed.passport, passport);

        let node_client = RelayNodeClient::new(&relay_map.nodes[0].signal_base_url).unwrap();
        let ping = node_client.ping().unwrap();
        assert!(ping.ok && ping.ready && ping.node_id == "jp-osaka-1");

        let peers_snap = node_client.get_peers(&passport).unwrap();
        assert_eq!(peers_snap.peers.len(), 1);
        assert_eq!(peers_snap.peers[0].nat_type, NatType::Cone);
        assert_eq!(peers_snap.peers[0].relay_id, "jp-osaka-1");
        assert_eq!(
            peers_snap.peers[0].stun_ipv4.as_deref(),
            Some("203.0.113.10:41890")
        );

        let punch_ack = node_client
            .request_punch(
                &passport,
                &pc_uuid,
                &["192.168.1.88:50000".to_owned()],
                &[],
                Some("198.51.100.2:50000"),
                NatType::Cone,
            )
            .unwrap();
        assert!(punch_ack.delivered);
        assert_eq!(punch_ack.target_nat_type, NatType::Cone);

        srv.join().unwrap();
    }

    #[tokio::test]
    async fn pinned_only_session_storage_blocks_quarantined_and_revoked_resumption() {
        let pc_id = MlDsa87Identity::generate().expect("pc id");
        let mob_id = MlDsa87Identity::generate().expect("mob id");
        let pc_pk = pc_id.public_key_array();
        let mob_pk = mob_id.public_key_array();

        let state = Arc::new(Mutex::new(ServerTrustState {
            pinned_pubkeys: Vec::new(),
            active_pairing: Some(PairingWindow {
                nonce: [0x55; PAIRING_NONCE_BYTES],
                expires_at: std::time::Instant::now() + Duration::from_secs(60),
                active_quarantined: 0,
            }),
        }));
        let server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &pc_id,
            TrustPolicy::DynamicServer(Arc::clone(&state)),
        )
        .expect("bind");
        let addr = server.local_addr().unwrap();

        // Client with resumption enabled connects during pairing window (quarantined).
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &mob_id,
            TrustPolicy::PinnedPubkeys(vec![pc_pk]),
        )
        .expect("client");

        let state_srv = Arc::clone(&state);
        let srv_task = tokio::spawn(async move {
            // 1. Quarantined connection succeeds while window open.
            let p1 = server.accept_classified().await.unwrap().unwrap();
            assert!(matches!(p1.auth, PeerAuth::Quarantined { .. }));
            let mut s1 = p1.conn.open_uni().await.unwrap();
            s1.finish().unwrap();
            let _ = p1.conn.closed().await;
            drop(p1);

            // Close pairing window: quarantined client MUST NOT resume via PSK ticket!
            state_srv.lock().unwrap().active_pairing = None;
            let rej1 = tokio::time::timeout(Duration::from_secs(2), server.accept_classified()).await;
            assert!(!matches!(rej1, Ok(Ok(Some(_)))), "quarantined peer resumed after window closed");

            // 2. Now pin peer -> connect (gets ticket) -> unpin peer -> reconnect MUST be rejected!
            state_srv.lock().unwrap().pinned_pubkeys.push(mob_pk);
            let p2 = loop {
                match server.accept_classified().await {
                    Ok(Some(peer)) => break peer,
                    Err(_) => continue,
                    Ok(None) => panic!("closed"),
                }
            };
            assert!(matches!(p2.auth, PeerAuth::Pinned));
            let mut s2 = p2.conn.open_uni().await.unwrap();
            s2.finish().unwrap();
            let _ = p2.conn.closed().await;
            drop(p2);

            // Revoke peer from pinned_pubkeys.
            state_srv.lock().unwrap().pinned_pubkeys.clear();
            let rej2 = tokio::time::timeout(Duration::from_secs(2), server.accept_classified()).await;
            assert!(!matches!(rej2, Ok(Ok(Some(_)))), "revoked peer resumed via cached ticket");
            server.close();
        });

        let c1 = client.connect(addr).await.expect("quarantined connect");
        let _ = c1.accept_uni().await.expect("stream 1");
        c1.close(0u32.into(), b"bye");
        tokio::time::sleep(Duration::from_millis(80)).await;

        // Reconnect after window closed -> must fail!
        if let Ok(Ok(c_bad)) = tokio::time::timeout(Duration::from_secs(2), client.connect(addr)).await {
            let err = tokio::time::timeout(Duration::from_secs(1), c_bad.accept_uni()).await;
            assert!(!matches!(err, Ok(Ok(_))), "quarantined peer must be rejected after window closes");
        }

        // Wait until pinned by server task, connect and receive ticket.
        for _ in 0..30 {
            if !state.lock().unwrap().pinned_pubkeys.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let c2 = client.connect(addr).await.expect("pinned connect");
        let _ = c2.accept_uni().await.expect("stream 2");
        tokio::time::sleep(Duration::from_millis(50)).await;
        c2.close(0u32.into(), b"bye2");

        // Wait until revoked by server task, then attempt resumption -> must fail!
        for _ in 0..30 {
            if state.lock().unwrap().pinned_pubkeys.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        if let Ok(Ok(c_revoked)) = tokio::time::timeout(Duration::from_secs(2), client.connect(addr)).await {
            let err = tokio::time::timeout(Duration::from_secs(1), c_revoked.accept_uni()).await;
            assert!(!matches!(err, Ok(Ok(_))), "revoked peer must not resume");
        }

        client.close();
        srv_task.await.unwrap();
    }

    #[test]
    fn mdns_secret_tag_and_security_validators_work() {
        let pc_id = MlDsa87Identity::generate().unwrap();
        let pk = pc_id.public_key_array();
        let secret = generate_mdns_secret().unwrap();
        let peer = TrustedPeer {
            device_id: [0xBB; 16],
            device_name: "Secret-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: sha384_bytes(&pk).to_vec(),
            mldsa87_pubkey: pk.to_vec(),
            mdns_secret: Some(secret),
            hub_only: false,
        };
        let now = 1_800_000_000_u64;
        let secret_tag = compute_mdns_tag16_from_secret(&secret, now);
        let legacy_tag = compute_mdns_tag16(&pk, now);
        assert_ne!(secret_tag, legacy_tag);
        assert_eq!(
            match_mdns_tag16(&secret_tag, std::slice::from_ref(&peer), now),
            Some(&peer)
        );
        // Peer with `mdns_secret` must NOT match publicly derivable legacy pubkey tag.
        assert_eq!(match_mdns_tag16(&legacy_tag, &[peer], now), None);

        // Non-ASCII 6-byte string must not panic in format_sas_grouped.
        assert_eq!(format_sas_grouped("你好"), "你好");
        assert_eq!(format_sas_grouped("123456"), "123 456");

        // BiDi override stripped in sanitize_device_name.
        assert_eq!(sanitize_device_name("PC\u{202E}evil\u{200B}").unwrap(), "PCevil");

        // HubClient rejects remote cleartext http:// and cross-origin verify_url.
        assert!(HubClient::new("http://evil.example.com").is_err());
        assert!(HubClient::new("https://imehub.socie.link").is_ok());
        assert!(validate_hub_verify_url("https://imehub.socie.link/link?code=AB", "https://imehub.socie.link").is_ok());
        assert!(validate_hub_verify_url("https://evil.example.com/link?code=AB", "https://imehub.socie.link").is_err());
        assert!(validate_hub_verify_url("file:///C:/Windows/calc.exe", "https://imehub.socie.link").is_err());

        // Redacted Debug never prints secrets.
        let blob = DeviceCredentialsBlob::new_unlinked([1; 16], &pc_id);
        let dbg = format!("{blob:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains(&encode_hex(pc_id.seed())));
    }

    #[test]
    fn hub_url_uuid_null_punch_signals_and_nested_error_contracts() {
        use std::net::TcpListener;

        // URL bypasses must all be rejected.
        assert!(HubClient::new("http://127.0.0.1@evil.example.com").is_err());
        assert!(HubClient::new("http://127.0.0.1\\evil.example.com").is_err());
        assert!(HubClient::new("http://127.0.0.1?evil=1").is_err());
        assert!(HubClient::new("http://127.0.0.1#frag").is_err());
        assert!(HubClient::new("http://localhost.evil.example.com").is_err());
        assert!(HubClient::new("http://127.0.0.1:0").is_err());
        assert!(HubClient::new("http://127.0.0.1:99999").is_err());
        assert!(HubClient::new("http://127.0.0.1:abc").is_err());
        assert!(HubClient::new("http://[::1]:41890").is_ok());
        assert!(HubClient::new("http://[::1]:0").is_err());
        assert!(HubClient::new("https://imehub.socie.link@evil.com").is_err());
        assert!(HubClient::new("https://imehub.socie.link\\evil.com").is_err());
        assert!(validate_hub_verify_url(
            "https://imehub.socie.link@evil.com/link",
            "https://imehub.socie.link"
        )
        .is_err());
        assert!(validate_hub_verify_url(
            "https://imehub.socie.link/link\\evil",
            "https://imehub.socie.link"
        )
        .is_err());
        assert!(validate_hub_verify_url(
            "https://imehub.socie.link?next=evil.com",
            "https://imehub.socie.link"
        )
        .is_err());
        assert!(validate_hub_verify_url(
            "https://imehub.socie.link:443/link?code=AB",
            "https://imehub.socie.link:443"
        )
        .is_ok());

        // Strict canonical UUID format check.
        assert!(parse_uuid_bytes("11111111-2222-3333-4444-555555555555").is_ok());
        assert!(parse_uuid_bytes("11111111222233334444555555555555").is_err());
        assert!(parse_uuid_bytes("1-1111111-2222-3333-4444-55555555555").is_err());
        assert!(parse_uuid_bytes("11111111-2222-3333-4444-555555555555-").is_err());

        // Mock cloud node returning exact 401 passport_expired / passport_superseded / passport_revoked.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let srv = std::thread::spawn(move || {
            for idx in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = read_mock_http_request(&mut stream);
                let (status, body) = match idx {
                    0 => (
                        "401 Unauthorized",
                        r#"{"error":{"code":"passport_expired","message":"expired"}}"#,
                    ),
                    1 => (
                        "401 Unauthorized",
                        r#"{"error":{"code":"passport_superseded","message":"superseded"}}"#,
                    ),
                    _ => (
                        "401 Unauthorized",
                        "{\"error\":{\"code\":\"passport_revoked\\u202e\",\"message\":\"bad\\u0007token\"}}",
                    ),
                };
                write_mock_http_response(&mut stream, status, body);
            }
        });
        let node = RelayNodeClient::new_with_timeout(&base_url, Duration::from_secs(3)).unwrap();
        let pass = make_test_passport("rk-1", 1_900_000_000);
        let e1 = node.get_peers(&pass).unwrap_err();
        assert_eq!(e1.auth_reject_kind(), Some(AuthRejectKind::PassportExpired));
        let e2 = node.get_peers(&pass).unwrap_err();
        assert_eq!(e2.auth_reject_kind(), Some(AuthRejectKind::PassportSuperseded));
        let e3 = node.get_peers(&pass).unwrap_err();
        assert_eq!(e3.auth_reject_kind(), Some(AuthRejectKind::AuthRevoked));
        match e3 {
            HubError::Status { status, code, message } => {
                assert_eq!(status, 401);
                assert_eq!(code, "passport_revoked");
                assert_eq!(message, "badtoken");
            }
            other => panic!("unexpected error: {other:?}"),
        }
        srv.join().unwrap();
    }

    #[test]
    fn credentials_revocation_lists_serde_default_debug_and_bounds() {
        let id = MlDsa87Identity::generate().unwrap();
        let mut blob = DeviceCredentialsBlob::new_unlinked([0xAA; 16], &id);
        let raw_old = serde_json::json!({
            "version": 1,
            "device_id": vec![1_u8; 16],
            "mldsa87_seed": id.seed().to_vec(),
            "device_token": null,
            "hub_base_url": DEFAULT_HUB_BASE_URL,
            "trusted_peers": []
        });
        let decoded: DeviceCredentialsBlob = serde_json::from_value(raw_old).unwrap();
        assert!(decoded.revoked_pubkey_sha384.is_empty());

        for i in 0..(MAX_REVOKED_ENTRIES + 10) {
            let mut did = [0_u8; 16];
            did[..8].copy_from_slice(&(i as u64).to_be_bytes());
            let mut sha = [0_u8; SHA384_BYTES];
            sha[..8].copy_from_slice(&(i as u64).to_be_bytes());
            blob.record_revoked_peer(did, &sha);
        }
        assert_eq!(blob.revoked_peer_ids.len(), MAX_REVOKED_ENTRIES);
        assert_eq!(blob.revoked_pubkey_sha384.len(), MAX_REVOKED_ENTRIES);
        let last_id = {
            let mut d = [0_u8; 16];
            d[..8].copy_from_slice(&((MAX_REVOKED_ENTRIES + 9) as u64).to_be_bytes());
            d
        };
        let last_sha = {
            let mut s = [0_u8; SHA384_BYTES];
            s[..8].copy_from_slice(&((MAX_REVOKED_ENTRIES + 9) as u64).to_be_bytes());
            s
        };
        assert!(blob.is_peer_revoked(&last_id, &[0_u8; SHA384_BYTES]));
        assert!(blob.is_peer_revoked(&[0xFF; 16], &last_sha));
        let dbg = format!("{blob:?}");
        assert!(dbg.contains("revoked_pubkey_sha384_len: 1024"));
        blob.unrevoke_peer(&last_id, &last_sha);
        assert!(!blob.is_peer_revoked(&last_id, &last_sha));
    }

    #[test]
    fn cert_extractor_rejects_trailing_garbage_and_non_minimal_der_lengths() {
        let id = MlDsa87Identity::generate().unwrap();
        let (cert, _) = id.generate_self_signed_cert("cnime-test").unwrap();
        let valid_der = cert.as_ref();
        assert_eq!(
            extract_mldsa87_pubkey_from_cert(valid_der).unwrap().as_slice(),
            id.public_key_bytes()
        );

        // Trailing garbage after outer Certificate SEQUENCE must be rejected.
        let mut trailing = valid_der.to_vec();
        trailing.push(0x00);
        assert!(extract_mldsa87_pubkey_from_cert(&trailing).is_err());

        // Non-minimal DER length (0x81 0x05 instead of 0x05) inside SPKI OID header must fail.
        let mut non_minimal = valid_der.to_vec();
        let oid = [0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13];
        if let Some(pos) = non_minimal.windows(oid.len()).position(|w| w == oid) {
            // Patch the outer AlgorithmIdentifier SEQ length to include a trailing NULL parameter.
            if pos >= 2 && non_minimal[pos - 2] == 0x30 && non_minimal[pos - 1] == 0x0B {
                non_minimal[pos - 1] = 0x0D;
                non_minimal.insert(pos + oid.len(), 0x05);
                non_minimal.insert(pos + oid.len() + 1, 0x00);
                assert!(extract_mldsa87_pubkey_from_cert(&non_minimal).is_err());
            }
        }
        // Directly assert non-minimal DER length rejected in extract_mldsa87_pubkey_from_cert
        // by wrapping an inner SPKI sequence with 0x81 0x0B.
        let fake_non_minimal = [0x30_u8, 0x81, 0x05, 0x30, 0x00, 0x30, 0x00, 0x03];
        assert!(extract_mldsa87_pubkey_from_cert(&fake_non_minimal).is_err());
    }

    #[test]
    fn hub_punch_signal_compat_and_open_relay_validation() {
        use std::net::TcpListener;

        let punch_json = r#"{
            "from_device_id": "11111111-2222-3333-4444-555555555555",
            "lan_addrs": ["192.168.1.2:41890"],
            "ipv6_addrs": [],
            "stun_ipv4": "203.0.113.1:41890",
            "nat_type": "cone"
        }"#;
        let punch: PunchSignal = serde_json::from_str(punch_json).unwrap();
        assert_eq!(punch.nat_type, "cone");

        let sid = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef0123456789_";
        assert!(is_valid_relay_session_id(sid));
        assert!(!is_valid_relay_session_id("too-short"));
        assert!(!is_valid_relay_session_id(&format!("{}=", &sid[..42])));
        assert!(is_valid_relay_ws_path(&format!("{RELAY_WS_PATH_PREFIX}{sid}")));
        assert!(!is_valid_relay_ws_path(&format!("{RELAY_WS_PATH_PREFIX}{sid}&extra=1")));
        assert!(!is_valid_relay_ws_path(&format!("{RELAY_WS_PATH_PREFIX}{sid}\r\nX: 1")));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let srv = std::thread::spawn(move || {
            let responses = [
                (
                    "200 OK",
                    serde_json::json!({
                        "session_id": sid,
                        "relay_id": "jp-osaka-1",
                        "ws_path": format!("{RELAY_WS_PATH_PREFIX}{sid}"),
                        "expires_at": "2026-12-22T03:10:00Z",
                        "max_frame_bytes": 2048,
                        "pair_timeout_s": 10,
                        "idle_timeout_s": 60,
                        "max_lifetime_s": 1800
                    })
                    .to_string(),
                ),
                (
                    "200 OK",
                    serde_json::json!({
                        "session_id": "bad-id",
                        "relay_id": "jp-osaka-1",
                        "ws_path": "/api/v1/ime/relay?session=bad-id",
                        "max_frame_bytes": 2048,
                        "pair_timeout_s": 10,
                        "idle_timeout_s": 60,
                        "max_lifetime_s": 1800
                    })
                    .to_string(),
                ),
                (
                    "200 OK",
                    serde_json::json!({
                        "session_id": sid,
                        "relay_id": "jp-osaka-1",
                        "ws_path": "https://evil.example.com/relay",
                        "max_frame_bytes": 2048,
                        "pair_timeout_s": 10,
                        "idle_timeout_s": 60,
                        "max_lifetime_s": 1800
                    })
                    .to_string(),
                ),
                (
                    "200 OK",
                    serde_json::json!({
                        "session_id": sid,
                        "relay_id": "jp-osaka-1",
                        "ws_path": format!("{RELAY_WS_PATH_PREFIX}{sid}"),
                        "relay_ws_url": "wss://evil.example.com/relay",
                        "max_frame_bytes": 2048,
                        "pair_timeout_s": 10,
                        "idle_timeout_s": 60,
                        "max_lifetime_s": 1800
                    })
                    .to_string(),
                ),
                ("401 Unauthorized", r#"{"error":{"code":"passport_expired","message":"expired"}}"#.to_owned()),
                ("403 Forbidden", r#"{"error":"target_not_compute"}"#.to_owned()),
                ("404 Not Found", r#"{"error":"peer_offline"}"#.to_owned()),
                ("405 Method Not Allowed", r#"{"error":"method_not_allowed"}"#.to_owned()),
                ("429 Too Many Requests", r#"{"error":"rate_limited"}"#.to_owned()),
                ("503 Service Unavailable", r#"{"error":"relay_busy"}"#.to_owned()),
            ];
            for (status, body) in responses {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_mock_http_request(&mut stream);
                assert!(req.starts_with("POST /api/v1/ime/relay/open "));
                write_mock_http_response(&mut stream, status, &body);
            }
        });

        let client = RelayNodeClient::new_with_timeout(&format!("{base_url}/"), Duration::from_secs(3)).unwrap();
        assert_eq!(client.base_url(), base_url);
        let pass = make_test_passport("rk-1", 1_900_000_000);
        let target = [0x77; 16];

        let ok = client.open_relay(&pass, &target).unwrap();
        assert_eq!(ok.session_id, sid);
        assert_eq!(ok.relay_id, "jp-osaka-1");
        assert_eq!(ok.max_frame_bytes, 2048);
        let dbg = format!("{ok:?}");
        assert!(!dbg.contains(sid));
        assert!(dbg.contains("<redacted>"));

        assert!(client.open_relay(&pass, &target).is_err());
        assert!(client.open_relay(&pass, &target).is_err());
        assert!(client.open_relay(&pass, &target).is_err());

        let err_401 = client.open_relay(&pass, &target).unwrap_err();
        assert_eq!(err_401.auth_reject_kind(), Some(AuthRejectKind::PassportExpired));
        for _ in 0..5 {
            let err = client.open_relay(&pass, &target).unwrap_err();
            assert!(!err.is_unauthorized(), "non-401 error must not trigger unauthorized: {err}");
        }
        srv.join().unwrap();
    }

    #[tokio::test]
    async fn pqc_quic_end_to_end_over_relay_ws_skips_retry_and_cleans_slots() {
        use aws_lc_rs::digest::{Context, SHA1_FOR_LEGACY_USE_ONLY};
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD as B64;
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        use tokio::net::TcpListener;
        use tokio::sync::watch;

        fn ws_accept(key: &str) -> String {
            let mut ctx = Context::new(&SHA1_FOR_LEGACY_USE_ONLY);
            ctx.update(key.as_bytes());
            ctx.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
            B64.encode(ctx.finish().as_ref())
        }

        fn make_srv_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(payload.len() + 4);
            out.push(0x80 | opcode);
            if payload.len() <= 125 {
                out.push(payload.len() as u8);
            } else {
                out.push(126);
                out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
            }
            out.extend_from_slice(payload);
            out
        }

        async fn read_cli_frame(s: &mut tokio::net::tcp::OwnedReadHalf) -> Option<(u8, Vec<u8>)> {
            let mut hdr = [0_u8; 2];
            if s.read_exact(&mut hdr).await.is_err() {
                return None;
            }
            let opcode = hdr[0] & 0x0F;
            let len = match hdr[1] & 0x7F {
                126 => {
                    let mut ext = [0_u8; 2];
                    s.read_exact(&mut ext).await.ok()?;
                    u16::from_be_bytes(ext) as usize
                }
                n => n as usize,
            };
            let mut mask = [0_u8; 4];
            s.read_exact(&mut mask).await.ok()?;
            let mut data = vec![0_u8; len];
            s.read_exact(&mut data).await.ok()?;
            for (i, b) in data.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
            Some((opcode, data))
        }

        async fn accept_ws_peer(listener: &TcpListener) -> tokio::net::TcpStream {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0_u8; 1024];
            while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut tmp).await.unwrap();
                assert!(n > 0);
                buf.extend_from_slice(&tmp[..n]);
            }
            let req = String::from_utf8(buf).unwrap();
            let key = req
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("Sec-WebSocket-Key")
                        .then(|| v.trim().to_owned())
                })
                .unwrap();
            // Coalesce HTTP 101 and ready event in one TCP segment.
            let mut resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {}\r\n\r\n",
                ws_accept(&key)
            )
            .into_bytes();
            resp.extend_from_slice(&make_srv_frame(0x01, br#"{"event":"ready"}"#));
            s.write_all(&resp).await.unwrap();
            s
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let ws_path = format!("{RELAY_WS_PATH_PREFIX}ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef0123456789_");
        let relay_task = tokio::spawn(async move {
            let a = accept_ws_peer(&listener).await;
            let b = accept_ws_peer(&listener).await;
            let (mut ar, mut aw) = a.into_split();
            let (mut br, mut bw) = b.into_split();
            let f1 = tokio::spawn(async move {
                while let Some((op, data)) = read_cli_frame(&mut ar).await {
                    if op == 0x08 {
                        let _ = bw.write_all(&make_srv_frame(0x08, &data)).await;
                        break;
                    }
                    if op == 0x02 && bw.write_all(&make_srv_frame(0x02, &data)).await.is_err() {
                        break;
                    }
                }
            });
            let f2 = tokio::spawn(async move {
                while let Some((op, data)) = read_cli_frame(&mut br).await {
                    if op == 0x08 {
                        let _ = aw.write_all(&make_srv_frame(0x08, &data)).await;
                        break;
                    }
                    if op == 0x02 && aw.write_all(&make_srv_frame(0x02, &data)).await.is_err() {
                        break;
                    }
                }
            });
            let _ = tokio::join!(f1, f2);
        });

        let srv_id = MlDsa87Identity::generate().unwrap();
        let cli_id = MlDsa87Identity::generate().unwrap();
        let mut server = P2pServer::bind(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &srv_id,
            TrustPolicy::PinnedPubkeys(vec![cli_id.public_key_array()]),
        )
        .unwrap();
        // Force Retry threshold = 0 so only the virtual relay bypass lets it skip Retry.
        server.set_retry_threshold(0);
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &cli_id,
            TrustPolicy::PinnedPubkeys(vec![srv_id.public_key_array()]),
        )
        .unwrap();

        let pass = make_test_passport("rk-1", 1_900_000_000);
        let mut srv_ws = RelayWsConn::connect(&hub_url, &ws_path, &pass).await.unwrap();
        let mut cli_ws = RelayWsConn::connect(&hub_url, &ws_path, &pass).await.unwrap();
        srv_ws.wait_ready(Duration::from_secs(2)).await.unwrap();
        cli_ws.wait_ready(Duration::from_secs(2)).await.unwrap();

        let srv_mux = server.stun_mux().clone();
        let cli_mux = client.stun_mux().clone();
        let srv_slot = srv_mux.allocate_relay_slot().unwrap();
        let cli_slot = cli_mux.allocate_relay_slot().unwrap();
        let cli_vaddr = cli_slot.virtual_addr();
        let (_cancel_tx, cancel_rx) = watch::channel(false);

        let srv_bridge = spawn_relay_bridge(srv_mux.clone(), srv_slot, srv_ws, cancel_rx.clone());
        let cli_bridge = spawn_relay_bridge(cli_mux.clone(), cli_slot, cli_ws, cancel_rx);

        let srv_task = tokio::spawn(async move {
            let conn = server.accept().await.unwrap().unwrap();
            assert!(is_virtual_relay_addr(conn.remote_address()));
            let req = recv_cnip_datagram(&conn).await.unwrap();
            assert_eq!(req.payload, b"relay-pqc-ping");
            let reply = Frame::new(
                MessageKind::RankResponse,
                b"relay-pqc-pong".to_vec(),
                req.header.session_nonce,
                req.header.request_id,
                req.header.context_id,
                req.header.generation,
            )
            .unwrap();
            send_cnip_datagram(&conn, &reply).unwrap();

            // Respond to probe.ping.v1
            let (mut send, mut recv) = conn.accept_bi().await.unwrap();
            let env = read_envelope_frame(&mut recv, MAX_PROBE_ENVELOPE_BYTES)
                .await
                .unwrap();
            assert_eq!(env.kind, PROBE_PING_KIND);
            let ping: ProbePingV1 = serde_json::from_str(&env.body).unwrap();
            let pong = ProbePongV1 {
                client_ts_us: ping.client_ts_us,
                device_name: "Test-PC".to_owned(),
                infer_benchmark_ms: 5,
                on_ac_power: true,
                has_neural: true,
                clipboard_sync_enabled: false,
                max_rank_candidate_chars: Some(12),
            };
            write_envelope_frame(
                &mut send,
                &SyncEnvelope {
                    kind: PROBE_PONG_KIND.to_owned(),
                    revision: 1,
                    body: serde_json::to_string(&pong).unwrap(),
                },
            )
            .await
            .unwrap();
            send.finish().unwrap();

            let _ = conn.closed().await;
            server.close();
        });

        let conn = client.connect(cli_vaddr).await.expect("PQC QUIC over relay WS");
        assert!(is_virtual_relay_addr(conn.remote_address()));
        let req = Frame::new(MessageKind::RankRequest, b"relay-pqc-ping".to_vec(), 1, 2, 3, 4)
            .unwrap();
        send_cnip_datagram(&conn, &req).unwrap();
        let resp = recv_cnip_datagram(&conn).await.unwrap();
        assert_eq!(resp.payload, b"relay-pqc-pong");

        let (_rtt, pong) = probe_peer_rtt(&conn, Duration::from_secs(3)).await.unwrap();
        assert_eq!(pong.device_name, "Test-PC");
        assert_eq!(pong.max_rank_candidate_chars, Some(12));

        conn.close(0u32.into(), b"done");
        client.close();
        srv_task.await.unwrap();

        cli_mux.close_relay_slot_for_addr(cli_vaddr);
        srv_mux.close_all_relay_slots();
        let _ = tokio::time::timeout(Duration::from_secs(2), cli_bridge).await.unwrap();
        let _ = tokio::time::timeout(Duration::from_secs(2), srv_bridge).await.unwrap();
        assert_eq!(cli_mux.active_relay_slots(), 0);
        assert_eq!(srv_mux.active_relay_slots(), 0);
        let _ = tokio::time::timeout(Duration::from_secs(2), relay_task).await;
    }

    #[test]
    fn hub_report_link_state_posts_whitelisted_payload_and_detects_401() {
        use std::io::{Read as _, Write as _};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured_bg = Arc::clone(&captured);

        let srv = std::thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut raw = Vec::new();
                let mut tmp = [0_u8; 1024];
                let mut expected_total: Option<usize> = None;
                while raw.len() < 8192 {
                    match stream.read(&mut tmp) {
                        Ok(0) => break,
                        Ok(n) => {
                            raw.extend_from_slice(&tmp[..n]);
                            if expected_total.is_none()
                                && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                            {
                                let hdr = String::from_utf8_lossy(&raw[..pos]);
                                let cl = hdr
                                    .lines()
                                    .find_map(|l| {
                                        let (k, v) = l.split_once(':')?;
                                        k.trim()
                                            .eq_ignore_ascii_case("content-length")
                                            .then(|| v.trim().parse::<usize>().ok())
                                            .flatten()
                                    })
                                    .unwrap_or(0);
                                expected_total = Some(pos + 4 + cl);
                            }
                            if expected_total.is_some_and(|need| raw.len() >= need) {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
                let req = String::from_utf8_lossy(&raw).to_string();
                captured_bg.lock().unwrap().push(req);
                let resp = if idx == 0 {
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}"
                } else {
                    "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: 27\r\nConnection: close\r\n\r\n{\"error\":{\"code\":\"unauth\"}}"
                };
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Write);
            }
        });

        let client = RelayNodeClient::new_with_timeout(&format!("http://{addr}"), Duration::from_secs(3))
            .unwrap();
        let pass = make_test_passport("rk-1", 1_900_000_000);
        let target_id = [0x11_u8; 16];

        client
            .report_link_state(&pass, Some(&target_id), "connected", "LAN", 5, "", NatType::Cone)
            .expect("200 link-state");

        let err = client
            .report_link_state(&pass, None, "offline", "", 0, "peer_offline", NatType::Blocked)
            .expect_err("401 must fail");
        assert!(err.is_unauthorized(), "expected 401 unauthorized, got {err:?}");

        srv.join().unwrap();
        let reqs = captured.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[0].starts_with("POST /api/v1/ime/link-state HTTP/1.1"));
        assert!(reqs[0].to_ascii_lowercase().contains("authorization: bearer "));
        assert!(reqs[0].contains("\"state\":\"connected\""));
        assert!(reqs[0].contains("\"channel\":\"LAN\""));
        assert!(reqs[0].contains("\"rtt_ms\":5"));
        assert!(reqs[0].contains("\"nat_type\":\"cone\""));
        assert!(reqs[0].contains(&format!("\"target_device_id\":\"{}\"", format_uuid(&target_id))));
        assert!(reqs[1].contains("\"direct_fail_reason\":\"peer_offline\""));
        assert!(reqs[1].contains("\"nat_type\":\"blocked\""));
    }

    #[tokio::test]
    async fn dual_ipv4_stun_classifies_cone_symmetric_unknown_blocked_and_retransmits() {
        use tokio::net::UdpSocket as TokioUdp;

        let cli_id = MlDsa87Identity::generate().unwrap();
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &cli_id,
            TrustPolicy::PinnedPubkeys(vec![]),
        )
        .unwrap();
        let mux = client.stun_mux().clone();

        // 1. Cone NAT (server 2 drops first packet to verify t=200ms retransmit recovery).
        let s1 = TokioUdp::bind("127.0.0.1:0").await.unwrap();
        let s2 = TokioUdp::bind("127.0.0.1:0").await.unwrap();
        let a1 = s1.local_addr().unwrap();
        let a2 = s2.local_addr().unwrap();
        let t1 = tokio::spawn(async move {
            let mut buf = [0_u8; 64];
            let (n, peer) = s1.recv_from(&mut buf).await.unwrap();
            assert_eq!(n, STUN_REQ_BYTES);
            let tx: [u8; 16] = buf[8..24].try_into().unwrap();
            let resp = encode_probe_response(SocketAddr::from((Ipv4Addr::new(203, 0, 113, 10), 45000)), tx);
            s1.send_to(&resp, peer).await.unwrap();
        });
        let t2 = tokio::spawn(async move {
            let mut buf = [0_u8; 64];
            let _ = s2.recv_from(&mut buf).await.unwrap();
            let (n, peer) = s2.recv_from(&mut buf).await.unwrap();
            assert_eq!(n, STUN_REQ_BYTES);
            let tx: [u8; 16] = buf[8..24].try_into().unwrap();
            let resp = encode_probe_response(SocketAddr::from((Ipv4Addr::new(203, 0, 113, 10), 45000)), tx);
            s2.send_to(&resp, peer).await.unwrap();
        });
        let cone = mux.probe_dual_ipv4_nat(&[a1, a2], Duration::from_millis(800)).await;
        assert_eq!(cone.nat_type, NatType::Cone);
        assert_eq!(cone.public_ipv4, Some(SocketAddr::from((Ipv4Addr::new(203, 0, 113, 10), 45000))));
        t1.await.unwrap();
        t2.await.unwrap();

        // 2. Symmetric NAT (two STUN servers observe different ports from the same UDP socket).
        let s3 = TokioUdp::bind("127.0.0.1:0").await.unwrap();
        let s4 = TokioUdp::bind("127.0.0.1:0").await.unwrap();
        let a3 = s3.local_addr().unwrap();
        let a4 = s4.local_addr().unwrap();
        let t3 = tokio::spawn(async move {
            let mut buf = [0_u8; 64];
            let (_, peer) = s3.recv_from(&mut buf).await.unwrap();
            let tx: [u8; 16] = buf[8..24].try_into().unwrap();
            let resp = encode_probe_response(SocketAddr::from((Ipv4Addr::new(104, 28, 206, 119), 41670)), tx);
            s3.send_to(&resp, peer).await.unwrap();
        });
        let t4 = tokio::spawn(async move {
            let mut buf = [0_u8; 64];
            let (_, peer) = s4.recv_from(&mut buf).await.unwrap();
            let tx: [u8; 16] = buf[8..24].try_into().unwrap();
            let resp = encode_probe_response(SocketAddr::from((Ipv4Addr::new(104, 28, 206, 119), 41574)), tx);
            s4.send_to(&resp, peer).await.unwrap();
        });
        let sym = mux.probe_dual_ipv4_nat(&[a3, a4], Duration::from_millis(800)).await;
        assert_eq!(sym.nat_type, NatType::Symmetric);
        assert!(sym.public_ipv4.is_some());
        t3.await.unwrap();
        t4.await.unwrap();

        // 3. Unknown (only 1 responds) and Blocked (0 respond).
        let s5 = TokioUdp::bind("127.0.0.1:0").await.unwrap();
        let s_silent = TokioUdp::bind("127.0.0.1:0").await.unwrap();
        let a5 = s5.local_addr().unwrap();
        let a_silent = s_silent.local_addr().unwrap();
        let t5 = tokio::spawn(async move {
            let mut buf = [0_u8; 64];
            let (_, peer) = s5.recv_from(&mut buf).await.unwrap();
            let tx: [u8; 16] = buf[8..24].try_into().unwrap();
            let resp = encode_probe_response(SocketAddr::from((Ipv4Addr::new(198, 51, 100, 9), 50001)), tx);
            s5.send_to(&resp, peer).await.unwrap();
        });
        let unk = mux
            .probe_dual_ipv4_nat(&[a5, a_silent], Duration::from_millis(300))
            .await;
        assert_eq!(unk.nat_type, NatType::Unknown);
        assert!(unk.public_ipv4.is_some());
        t5.await.unwrap();

        let blk = mux
            .probe_dual_ipv4_nat(&[a_silent], Duration::from_millis(120))
            .await;
        assert_eq!(blk.nat_type, NatType::Blocked);
        assert!(blk.public_ipv4.is_none());

        client.close();
    }

    #[tokio::test]
    async fn cnhp_v2_authenticates_prflx_drops_forged_and_enforces_4_candidate_cap() {
        use tokio::net::UdpSocket as TokioUdp;

        let cli_id = MlDsa87Identity::generate().unwrap();
        let client = P2pClient::new(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
            &cli_id,
            TrustPolicy::PinnedPubkeys(vec![]),
        )
        .unwrap();
        let mux = client.stun_mux().clone();
        let cli_addr = SocketAddr::from((Ipv4Addr::LOCALHOST, mux.local_addr().unwrap().port()));

        let lan_key = [0x3C_u8; LAN_DISCOVERY_KEY_BYTES];
        let wrong_key = [0x99_u8; LAN_DISCOVERY_KEY_BYTES];
        let pc_id = [0xAA_u8; 16];
        let phone_id = [0xBB_u8; 16];

        let (_guard, mut prflx_rx) = mux.register_prflx_listener(lan_key, pc_id, phone_id, true);
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        // 1. Forged CNHP v1, wrong-key CNHP v2, swapped-direction CNHP v2, tampered MAC -> ALL ignored!
        let attacker = TokioUdp::bind("127.0.0.1:0").await.unwrap();
        attacker.send_to(&encode_punch_packet(), cli_addr).await.unwrap();
        attacker
            .send_to(&encode_punch_packet_v2(&wrong_key, &pc_id, &phone_id, now_secs), cli_addr)
            .await
            .unwrap();
        attacker
            .send_to(&encode_punch_packet_v2(&lan_key, &phone_id, &pc_id, now_secs), cli_addr)
            .await
            .unwrap();
        let mut tampered = encode_punch_packet_v2(&lan_key, &pc_id, &phone_id, now_secs);
        tampered[20] ^= 0x01;
        attacker.send_to(&tampered, cli_addr).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(120), prflx_rx.recv())
                .await
                .is_err(),
            "forged or unauthenticated CNHP packets must NEVER emit prflx candidates"
        );

        // 2. Five distinct legitimate sockets send authenticated CNHP v2 -> exactly 4 emitted!
        let mut expected_addrs = Vec::new();
        for _ in 0..5 {
            let s = TokioUdp::bind("127.0.0.1:0").await.unwrap();
            expected_addrs.push(s.local_addr().unwrap());
            let pkt = encode_punch_packet_v2(&lan_key, &pc_id, &phone_id, now_secs);
            s.send_to(&pkt, cli_addr).await.unwrap();
        }
        let mut observed = Vec::new();
        for _ in 0..MAX_PRFLX_CANDIDATES {
            let addr = tokio::time::timeout(Duration::from_secs(1), prflx_rx.recv())
                .await
                .expect("expected authenticated prflx candidate")
                .expect("channel open");
            observed.push(addr);
        }
        assert_eq!(observed.len(), MAX_PRFLX_CANDIDATES);
        for a in &observed {
            assert!(expected_addrs.contains(a));
        }
        assert!(
            tokio::time::timeout(Duration::from_millis(120), prflx_rx.recv())
                .await
                .is_err(),
            "5th distinct source address must be suppressed by 4-candidate cap"
        );

        // 3. Address filter rejects privileged ports, 198.18/15, loopback (in prod), multicast, link-local.
        assert!(!is_valid_prflx_addr("203.0.113.1:53".parse().unwrap(), false));
        assert!(!is_valid_prflx_addr("198.18.0.1:41890".parse().unwrap(), false));
        assert!(!is_valid_prflx_addr("127.0.0.1:41890".parse().unwrap(), false));
        assert!(!is_valid_prflx_addr("169.254.1.2:41890".parse().unwrap(), false));
        assert!(!is_valid_prflx_addr("224.0.0.1:41890".parse().unwrap(), false));
        assert!(is_valid_prflx_addr("203.0.113.1:41890".parse().unwrap(), false));

        client.close();
    }
}
