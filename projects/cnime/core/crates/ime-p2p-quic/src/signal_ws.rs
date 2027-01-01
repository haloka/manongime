#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::hub::{PunchSignal, RelayInviteSignal};
use crate::passport::{NatType, SignedEnvelope};
use crate::protocol::RelayTransportKind;
use crate::relay_ws::{
    CLOSE_FLUSH_TIMEOUT, FrameDecoder, MAX_SIGNAL_SERVER_TEXT_BYTES, OP_CLOSE, OP_PING, OP_PONG,
    OP_TEXT, RelayError, RelayStream, WsFrame, connect_ws_stream, encode_client_frame,
    encode_close_payload, parse_hub_origin, resolve_http_proxy,
};

pub const SIGNAL_WS_PATH: &str = "/api/v1/ime/signal";
pub const SIGNAL_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const SIGNAL_IDLE_PING_INTERVAL: Duration = Duration::from_secs(40);
pub const SIGNAL_PONG_TIMEOUT: Duration = Duration::from_secs(10);

/// Compute PC -> cloud `/signal` `presence` JSON frame.
/// Exact field set strictly matching Go `imewire.SignalPresence` (`DisallowUnknownFields`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SignalPresenceFrame {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub lan_addrs: Vec<String>,
    pub ipv6_addrs: Vec<String>,
    pub stun_ipv4: String,
    pub nat_type: String,
    pub infer_benchmark_ms: i16,
    pub on_ac_power: bool,
}

impl SignalPresenceFrame {
    #[must_use]
    pub fn new(
        lan_addrs: Vec<String>,
        ipv6_addrs: Vec<String>,
        stun_ipv4: Option<String>,
        nat_type: NatType,
        infer_benchmark_ms: i16,
        on_ac_power: bool,
    ) -> Self {
        Self {
            kind: "presence",
            lan_addrs,
            ipv6_addrs,
            stun_ipv4: stun_ipv4.unwrap_or_default(),
            nat_type: nat_type.as_str().to_owned(),
            infer_benchmark_ms: infer_benchmark_ms.max(0),
            on_ac_power,
        }
    }
}

/// Typed events pushed server -> compute PC on the persistent `/api/v1/ime/signal` WebSocket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignalServerEvent {
    Welcome {
        node_id: String,
        server_time: String,
        ping_interval_s: u64,
    },
    Punch(PunchSignal),
    RelayInvite(RelayInviteSignal),
    PeerRevoked {
        proof: SignedEnvelope,
    },
    UserRevoked {
        proof: SignedEnvelope,
    },
    DirUpdated {
        dir_seq: u64,
    },
    Unknown,
}

fn deserialize_null_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

fn deserialize_signal_legs<'de, D>(
    deserializer: D,
) -> Result<Option<Vec<sdr_wire::PathLegDescriptor>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw_opt = Option::<Vec<serde_json::Value>>::deserialize(deserializer)?;
    let Some(items) = raw_opt else {
        return Ok(None);
    };
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if item
            .get("kind")
            .and_then(serde_json::Value::as_str)
            == Some("cnur_v2")
        {
            // Isolate retired `"cnur_v2"` legs on the persistent `/signal` stream so an
            // un-upgraded node or legacy invite never disconnects `/signal` WS; the invite
            // then flows cleanly into `apply_relay_invites` -> `reject_reason=unsupported_v2`.
            continue;
        }
        let leg: sdr_wire::PathLegDescriptor =
            serde_json::from_value(item).map_err(serde::de::Error::custom)?;
        out.push(leg);
    }
    Ok(if out.is_empty() { None } else { Some(out) })
}

#[derive(Deserialize)]
struct RawSignalFrame {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    node_id: String,
    #[serde(default)]
    server_time: String,
    #[serde(default)]
    ping_interval_s: u64,
    #[serde(default)]
    from_device_id: String,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    lan_addrs: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    ipv6_addrs: Vec<String>,
    #[serde(default)]
    stun_ipv4: String,
    #[serde(default)]
    nat_type: String,
    #[serde(default)]
    sent_at: String,
    #[serde(default)]
    protocol_version: u16,
    #[serde(default)]
    transport: RelayTransportKind,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    relay_id: String,
    #[serde(default)]
    ws_path: String,
    #[serde(default)]
    expires_in_s: u64,
    #[serde(default)]
    udp_addr: String,
    #[serde(default)]
    udp_session_token_b64: String,
    #[serde(default)]
    udp_binding_key_b64: String,
    #[serde(default)]
    udp_max_payload_bytes: usize,
    #[serde(default)]
    udp_idle_timeout_s: u64,
    #[serde(default)]
    tier: Option<String>,
    #[serde(default)]
    server_unix_ms: Option<u64>,
    #[serde(default)]
    hard_expire_unix_ms: Option<u64>,
    #[serde(default)]
    hard_expire_in_ms: Option<u64>,
    #[serde(default)]
    udp_v3_obf_key_b64: String,
    #[serde(default, deserialize_with = "deserialize_signal_legs")]
    legs: Option<Vec<sdr_wire::PathLegDescriptor>>,
    #[serde(default)]
    proof: Option<SignedEnvelope>,
    #[serde(default)]
    dir_seq: u64,
}

fn decode_signal_text(payload: &[u8]) -> Result<SignalServerEvent, RelayError> {
    let raw: RawSignalFrame = serde_json::from_slice(payload)
        .map_err(|_| RelayError::Protocol("invalid /signal JSON text frame".to_owned()))?;
    match raw.kind.as_str() {
        "welcome" => Ok(SignalServerEvent::Welcome {
            node_id: raw.node_id,
            server_time: raw.server_time,
            ping_interval_s: raw.ping_interval_s,
        }),
        "punch" => Ok(SignalServerEvent::Punch(PunchSignal {
            from_device_id: raw.from_device_id,
            lan_addrs: raw.lan_addrs,
            ipv6_addrs: raw.ipv6_addrs,
            stun_ipv4: raw.stun_ipv4,
            nat_type: raw.nat_type,
            sent_at: raw.sent_at,
        })),
        "relay_invite" => Ok(SignalServerEvent::RelayInvite(RelayInviteSignal {
            protocol_version: raw.protocol_version,
            transport: raw.transport,
            session_id: raw.session_id,
            from_device_id: raw.from_device_id,
            relay_id: raw.relay_id,
            ws_path: raw.ws_path,
            expires_in_s: raw.expires_in_s,
            sent_at: raw.sent_at,
            udp_addr: raw.udp_addr,
            udp_session_token_b64: raw.udp_session_token_b64,
            udp_binding_key_b64: raw.udp_binding_key_b64,
            udp_max_payload_bytes: raw.udp_max_payload_bytes,
            udp_idle_timeout_s: raw.udp_idle_timeout_s,
            tier: raw.tier,
            server_unix_ms: raw.server_unix_ms,
            hard_expire_unix_ms: raw.hard_expire_unix_ms,
            hard_expire_in_ms: raw.hard_expire_in_ms,
            udp_v3_obf_key_b64: raw.udp_v3_obf_key_b64,
            legs: raw.legs,
        })),
        "peer_revoked" => {
            let proof = raw.proof.ok_or_else(|| {
                RelayError::Protocol("peer_revoked missing proof envelope".to_owned())
            })?;
            Ok(SignalServerEvent::PeerRevoked { proof })
        }
        "user_revoked" => {
            let proof = raw.proof.ok_or_else(|| {
                RelayError::Protocol("user_revoked missing proof envelope".to_owned())
            })?;
            Ok(SignalServerEvent::UserRevoked { proof })
        }
        "dir_updated" => Ok(SignalServerEvent::DirUpdated {
            dir_seq: raw.dir_seq,
        }),
        _ => Ok(SignalServerEvent::Unknown),
    }
}

/// Persistent compute-PC signaling WebSocket client (`GET /api/v1/ime/signal`) enforcing
/// ALPN `http/1.1`, `Authorization: Bearer <passport>`, zero compression, and automatic Pong replies.
pub struct SignalWsConn {
    stream: RelayStream,
    decoder: FrameDecoder,
    last_rx: Instant,
    awaiting_pong: Option<Instant>,
}

impl SignalWsConn {
    pub async fn connect_with_timeout(
        signal_base_url: &str,
        passport: &str,
        connect_timeout: Duration,
    ) -> Result<Self, RelayError> {
        let origin = parse_hub_origin(signal_base_url)?;
        let proxy = resolve_http_proxy(&origin.connect_host, origin.port, origin.is_loopback, |k| {
            std::env::var(k).ok()
        })?;
        let stream = connect_ws_stream(
            origin,
            SIGNAL_WS_PATH.to_owned(),
            passport,
            proxy,
            connect_timeout,
        )
        .await?;
        Ok(Self {
            stream,
            decoder: FrameDecoder::new(MAX_SIGNAL_SERVER_TEXT_BYTES),
            last_rx: Instant::now(),
            awaiting_pong: None,
        })
    }

    #[cfg(test)]
    pub(crate) async fn connect_with_tls_config(
        signal_base_url: &str,
        passport: &str,
        connect_timeout: Duration,
        tls_cfg: std::sync::Arc<rustls::ClientConfig>,
    ) -> Result<Self, RelayError> {
        let origin = parse_hub_origin(signal_base_url)?;
        let stream = crate::relay_ws::connect_ws_stream_with_tls_config(
            origin,
            SIGNAL_WS_PATH.to_owned(),
            passport,
            None,
            connect_timeout,
            Some(tls_cfg),
        )
        .await?;
        Ok(Self {
            stream,
            decoder: FrameDecoder::new(MAX_SIGNAL_SERVER_TEXT_BYTES),
            last_rx: Instant::now(),
            awaiting_pong: None,
        })
    }

    pub async fn send_presence(&mut self, presence: &SignalPresenceFrame) -> Result<(), RelayError> {
        let body = serde_json::to_vec(presence)
            .map_err(|_| RelayError::Protocol("failed to serialize presence frame".to_owned()))?;
        let frame = encode_client_frame(OP_TEXT, &body)?;
        if !self.stream.queue_bytes(&frame, true)? {
            return Err(RelayError::Io("signal send buffer saturated".to_owned()));
        }
        self.stream.flush_all().await
    }

    /// Reads the next server event while answering incoming WS `Ping` frames and running a client-side
    /// liveness probe if the connection goes completely silent beyond `SIGNAL_IDLE_PING_INTERVAL`.
    pub async fn next_event(&mut self) -> Result<SignalServerEvent, RelayError> {
        loop {
            if let Some(frame) = self.decoder.try_decode(&mut self.stream.leftover)? {
                self.last_rx = Instant::now();
                self.awaiting_pong = None;
                match frame {
                    WsFrame::Text(payload) => return decode_signal_text(&payload),
                    WsFrame::Ping(payload) => {
                        let pong = encode_client_frame(OP_PONG, &payload)?;
                        let _ = self.stream.queue_bytes(&pong, true)?;
                        self.stream.flush_all().await?;
                    }
                    WsFrame::Pong(_) => {}
                    WsFrame::Binary(_) => {
                        let _ = self.close_best_effort(1003, b"binary-not-allowed").await;
                        return Err(RelayError::Protocol(
                            "unexpected binary frame on /signal".to_owned(),
                        ));
                    }
                    WsFrame::Close { code, reason } => {
                        let _ = self
                            .close_best_effort(code.unwrap_or(1000), b"")
                            .await;
                        return Err(RelayError::Closed { code, reason });
                    }
                }
                continue;
            }
            if self.stream.eof {
                return Err(RelayError::Closed {
                    code: None,
                    reason: "eof".to_owned(),
                });
            }

            let timer_deadline = if let Some(sent_at) = self.awaiting_pong {
                sent_at + SIGNAL_PONG_TIMEOUT
            } else {
                self.last_rx + SIGNAL_IDLE_PING_INTERVAL
            };
            let wait = timer_deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(wait, self.stream.read_more()).await {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => {
                    return Err(RelayError::Closed {
                        code: None,
                        reason: "eof".to_owned(),
                    });
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    if self.awaiting_pong.is_some() {
                        let _ = self.close_best_effort(1001, b"pong-timeout").await;
                        return Err(RelayError::PongTimeout);
                    }
                    let ping = encode_client_frame(OP_PING, &[])?;
                    let _ = self.stream.queue_bytes(&ping, true)?;
                    self.stream.flush_all().await?;
                    self.awaiting_pong = Some(Instant::now());
                }
            }
        }
    }

    pub async fn close(&mut self, code: u16, reason: &[u8]) {
        let _ = self.close_best_effort(code, reason).await;
    }

    async fn close_best_effort(&mut self, code: u16, reason: &[u8]) -> Result<(), RelayError> {
        let payload = encode_close_payload(code, reason);
        let frame = encode_client_frame(OP_CLOSE, &payload)?;
        let _ = self.stream.queue_bytes(&frame, true)?;
        let _ = tokio::time::timeout(CLOSE_FLUSH_TIMEOUT, self.stream.flush_all()).await;
        self.stream.best_effort_close_notify().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::{AuthRejectKind, format_uuid};
    use crate::passport::{
        ClientKeySet, ClientSigningKey, DOMAIN_REVOCATION_PROOF, RevocationProofKind,
        RevocationProofWire, sign_envelope, verify_revocation_proof,
    };
    use crate::relay_ws::{
        WS_CLOSE_PASSPORT_EXPIRED, WS_CLOSE_PASSPORT_SUPERSEDED, WS_CLOSE_SUPERSEDED,
        compute_ws_accept, find_header_end,
    };
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};

    const TEST_PASSPORT: &str = "v2.rk2026.eyJ2IjoyLCJwdiI6Miwia2lkIjoicmsyMDI2IiwicGsiOiJBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBIiwidWUiOjEsImV4cCI6MTk5OTk5OTk5OX0.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn server_frame(opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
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

    async fn read_http_req(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut tmp = [0_u8; 1024];
        loop {
            if find_header_end(&buf).is_some() {
                break;
            }
            let n = stream.read(&mut tmp).await.unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&tmp[..n]);
        }
        String::from_utf8(buf).unwrap()
    }

    async fn read_masked_client_frame(stream: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut hdr = [0_u8; 2];
        stream.read_exact(&mut hdr).await.unwrap();
        let opcode = hdr[0] & 0x0F;
        let len = match hdr[1] & 0x7F {
            126 => {
                let mut ext = [0_u8; 2];
                stream.read_exact(&mut ext).await.unwrap();
                u16::from_be_bytes(ext) as usize
            }
            n => n as usize,
        };
        let mut mask = [0_u8; 4];
        stream.read_exact(&mut mask).await.unwrap();
        let mut payload = vec![0_u8; len];
        stream.read_exact(&mut payload).await.unwrap();
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= mask[i & 3];
        }
        (opcode, payload)
    }

    #[tokio::test]
    async fn signal_ws_handles_welcome_presence_punch_relay_invite_revoke_and_close_codes() {
        let sk = ClientSigningKey::generate("ck-test").unwrap();
        let ks = ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let uid = [0x11_u8; 16];
        let revoked_did = [0x22_u8; 16];
        let rev_env = sign_envelope(
            DOMAIN_REVOCATION_PROOF,
            &RevocationProofWire {
                v: 2,
                pv: crate::protocol::CNIME_NET_PROTOCOL_VERSION,
                kind: "device_revoke".to_owned(),
                uid: format_uuid(&uid),
                did: format_uuid(&revoked_did),
                min_epoch: 0,
                revoked_at: 1_798_400_000,
                expires_at: 1_801_500_000,
            },
            &[&sk],
        )
        .unwrap();
        let rev_frame_json = serde_json::json!({
            "type": "peer_revoked",
            "proof": rev_env,
        })
        .to_string();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());

        let srv = tokio::spawn(async move {
            // Connection 1: full event roundtrip + 4001 superseded close.
            let (mut s, _) = listener.accept().await.unwrap();
            let req = read_http_req(&mut s).await;
            assert!(req.starts_with("GET /api/v1/ime/signal HTTP/1.1\r\n"));
            assert!(req.contains("X-CNIME-Proto: 2\r\n"));
            assert!(req.contains(&format!("Authorization: Bearer {TEST_PASSPORT}")));
            assert!(!req.to_ascii_lowercase().contains("\r\norigin:"));
            let ws_key = req
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("Sec-WebSocket-Key")
                        .then(|| v.trim().to_owned())
                })
                .unwrap();
            let accept = compute_ws_accept(&ws_key);
            let mut resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .into_bytes();
            resp.extend_from_slice(&server_frame(
                OP_TEXT,
                br#"{"type":"welcome","node_id":"jp-osaka-1","server_time":"2026-12-28T00:00:00Z","ping_interval_s":25}"#,
            ));
            s.write_all(&resp).await.unwrap();

            let (op, pres_bytes) = read_masked_client_frame(&mut s).await;
            assert_eq!(op, OP_TEXT);
            let pres_val: serde_json::Value = serde_json::from_slice(&pres_bytes).unwrap();
            assert_eq!(pres_val["type"], "presence");
            assert_eq!(pres_val["nat_type"], "cone");

            s.write_all(&server_frame(OP_PING, b"ping1")).await.unwrap();
            let (op, pong) = read_masked_client_frame(&mut s).await;
            assert_eq!(op, OP_PONG);
            assert_eq!(pong, b"ping1");

            s.write_all(&server_frame(
                OP_TEXT,
                br#"{"type":"punch","from_device_id":"33333333-3333-3333-3333-333333333333","lan_addrs":["192.168.1.9:5000"],"ipv6_addrs":[],"stun_ipv4":"203.0.113.5:5000","nat_type":"cone","sent_at":"2026-12-28T00:00:01Z"}"#,
            ))
            .await
            .unwrap();
            s.write_all(&server_frame(
                OP_TEXT,
                br#"{"type":"relay_invite","protocol_version":2,"transport":"wss","session_id":"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef0123456789_","from_device_id":"33333333-3333-3333-3333-333333333333","relay_id":"jp-osaka-1","ws_path":"/api/v1/ime/relay?session=ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef0123456789_","expires_in_s":10,"sent_at":"2026-12-28T00:00:02Z"}"#,
            ))
            .await
            .unwrap();
            s.write_all(&server_frame(OP_TEXT, rev_frame_json.as_bytes()))
                .await
                .unwrap();
            s.write_all(&server_frame(
                OP_TEXT,
                br#"{"type":"dir_updated","dir_seq":9}"#,
            ))
            .await
            .unwrap();

            let mut close_body = WS_CLOSE_SUPERSEDED.to_be_bytes().to_vec();
            close_body.extend_from_slice(b"superseded");
            s.write_all(&server_frame(OP_CLOSE, &close_body))
                .await
                .unwrap();

            // Connection 2: HTTP 401 passport_expired rejection parsed cleanly.
            let (mut s2, _) = listener.accept().await.unwrap();
            let _ = read_http_req(&mut s2).await;
            let body = r#"{"error":{"code":"passport_expired","message":"expired"}}"#;
            let http_err = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            s2.write_all(http_err.as_bytes()).await.unwrap();

            // Connection 3: HTTP 401 passport_superseded rejection parsed cleanly.
            let (mut s3, _) = listener.accept().await.unwrap();
            let _ = read_http_req(&mut s3).await;
            let body = r#"{"error":{"code":"passport_superseded","message":"superseded"}}"#;
            let http_err = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            s3.write_all(http_err.as_bytes()).await.unwrap();
        });

        let mut ws = SignalWsConn::connect_with_timeout(&base_url, TEST_PASSPORT, Duration::from_secs(2))
            .await
            .expect("signal connect");
        match ws.next_event().await.unwrap() {
            SignalServerEvent::Welcome { node_id, ping_interval_s, .. } => {
                assert_eq!(node_id, "jp-osaka-1");
                assert_eq!(ping_interval_s, 25);
            }
            other => panic!("expected Welcome, got {other:?}"),
        }
        ws.send_presence(&SignalPresenceFrame::new(
            vec!["192.168.50.2:41890".to_owned()],
            vec![],
            Some("203.0.113.8:51234".to_owned()),
            NatType::Cone,
            12,
            true,
        ))
        .await
        .unwrap();

        match ws.next_event().await.unwrap() {
            SignalServerEvent::Punch(p) => {
                assert_eq!(p.nat_type, "cone");
                assert_eq!(p.stun_ipv4, "203.0.113.5:5000");
            }
            other => panic!("expected Punch, got {other:?}"),
        }
        match ws.next_event().await.unwrap() {
            SignalServerEvent::RelayInvite(inv) => {
                assert_eq!(inv.relay_id, "jp-osaka-1");
            }
            other => panic!("expected RelayInvite, got {other:?}"),
        }
        match ws.next_event().await.unwrap() {
            SignalServerEvent::PeerRevoked { proof } => {
                let verified = verify_revocation_proof(&proof, &ks, Some(uid)).unwrap();
                assert_eq!(
                    verified.kind,
                    RevocationProofKind::DeviceRevoke {
                        device_id: revoked_did
                    }
                );
            }
            other => panic!("expected PeerRevoked, got {other:?}"),
        }
        match ws.next_event().await.unwrap() {
            SignalServerEvent::DirUpdated { dir_seq } => {
                assert_eq!(dir_seq, 9);
            }
            other => panic!("expected DirUpdated, got {other:?}"),
        }
        let close_err = ws.next_event().await.unwrap_err();
        assert!(close_err.is_ws_superseded());

        let err2 = SignalWsConn::connect_with_timeout(&base_url, TEST_PASSPORT, Duration::from_secs(2))
            .await
            .err()
            .unwrap();
        assert_eq!(err2.auth_reject_kind(), Some(AuthRejectKind::PassportExpired));

        let err3 = SignalWsConn::connect_with_timeout(&base_url, TEST_PASSPORT, Duration::from_secs(2))
            .await
            .err()
            .unwrap();
        assert_eq!(err3.auth_reject_kind(), Some(AuthRejectKind::PassportSuperseded));
        let _ = (WS_CLOSE_PASSPORT_EXPIRED, WS_CLOSE_PASSPORT_SUPERSEDED);
        srv.await.unwrap();
    }

    #[test]
    fn decode_signal_text_isolates_retired_cnur_v2_leg_without_killing_signal_ws() {
        let v2_leg_frame = br#"{"type":"relay_invite","protocol_version":2,"transport":"udp","session_id":"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef0123456789_","from_device_id":"33333333-3333-3333-3333-333333333333","relay_id":"jp-osaka-1","ws_path":"","expires_in_s":10,"sent_at":"2026-12-30T01:00:00Z","udp_addr":"203.0.113.50:3478","udp_session_token_b64":"kJGSk5SVlpeYmZqbnJ2enw","udp_binding_key_b64":"oKGio6SlpqeoqaqrrK2ur7CxsrO0tba3uLm6u7y9vr8","udp_max_payload_bytes":1232,"udp_idle_timeout_s":60,"legs":[{"leg_id":1,"kind":"cnur_v2","relay_id":"jp-osaka-1","udp_addr":"203.0.113.50:3478","priority":350,"max_quic_mtu":1200}]}"#;
        let ev = decode_signal_text(v2_leg_frame)
            .expect("retired cnur_v2 leg must not tear down /signal WS");
        match ev {
            SignalServerEvent::RelayInvite(inv) => {
                assert_eq!(inv.transport, RelayTransportKind::Udp);
                assert!(
                    inv.cnur_v3_leg().is_none(),
                    "retired cnur_v2 leg must yield no cnur_v3 leg so apply_relay_invites rejects with unsupported_v2"
                );
                assert!(inv.legs.is_none());
            }
            other => panic!("expected RelayInvite, got {other:?}"),
        }

        let v3_leg_frame = br#"{"type":"relay_invite","protocol_version":2,"transport":"udp","session_id":"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef0123456789_","from_device_id":"33333333-3333-3333-3333-333333333333","relay_id":"jp-osaka-1","ws_path":"","expires_in_s":10,"sent_at":"2026-12-30T01:00:00Z","udp_addr":"203.0.113.50:3479","udp_session_token_b64":"kJGSk5SVlpc","udp_binding_key_b64":"oKGio6SlpqeoqaqrrK2ur7CxsrO0tba3uLm6u7y9vr8","udp_max_payload_bytes":1220,"udp_idle_timeout_s":60,"legs":[{"leg_id":1,"kind":"cnur_v3","relay_id":"jp-osaka-1","udp_addr":"203.0.113.50:3479","priority":320,"max_quic_mtu":1200,"udp_v3_obf_key_b64":"wMHCw8TFxsfIycrLzM3Oz9DR0tPU1dbX2Nna29zd3t8"}]}"#;
        let ev3 = decode_signal_text(v3_leg_frame).expect("valid cnur_v3 invite must decode");
        match ev3 {
            SignalServerEvent::RelayInvite(inv) => {
                assert!(inv.cnur_v3_leg().is_some());
            }
            other => panic!("expected RelayInvite, got {other:?}"),
        }
    }
}
