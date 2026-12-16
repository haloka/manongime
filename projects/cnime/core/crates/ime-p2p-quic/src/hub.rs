#![forbid(unsafe_code)]

use std::fmt::{self, Display, Formatter};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use serde::{Deserialize, Serialize};
use ureq::Agent;
use ureq::config::Config;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::crypto::{
    CryptoError, DEFAULT_HUB_BASE_URL, DEVICE_TOKEN_BYTES, MLDSA87_PUBKEY_BYTES, MlDsa87Identity,
    PlatformKind, TrustedPeer, sha384_bytes,
};
use crate::pairing::sanitize_device_name;

pub const DEFAULT_STUN_PROBE_HOST: &str = "stun.imehub.socie.link:3478";
const MAX_HUB_RESPONSE_BYTES: u64 = 512 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 512;

#[derive(Debug)]
pub enum HubError {
    InvalidUrl(String),
    Http(String),
    Status { status: u16, code: String, message: String },
    Decode(String),
    Crypto(CryptoError),
}

impl Display for HubError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(m) => write!(f, "invalid hub URL: {m}"),
            Self::Http(m) => write!(f, "hub HTTP error: {m}"),
            Self::Status {
                status,
                code,
                message,
            } => write!(f, "hub HTTP {status} ({code}): {message}"),
            Self::Decode(m) => write!(f, "hub decode error: {m}"),
            Self::Crypto(e) => write!(f, "hub crypto error: {e}"),
        }
    }
}

impl std::error::Error for HubError {}

impl From<CryptoError> for HubError {
    fn from(value: CryptoError) -> Self {
        Self::Crypto(value)
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubLinkSession {
    pub link_id: String,
    pub user_code: String,
    pub verify_url: String,
    pub signature_b64: String,
}

impl fmt::Debug for HubLinkSession {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("HubLinkSession")
            .field("link_id", &self.link_id)
            .field("user_code", &self.user_code)
            .field("verify_url", &self.verify_url)
            .field("signature_b64", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubPeerEntry {
    pub device_id: [u8; 16],
    pub device_name: String,
    pub platform: PlatformKind,
    pub can_serve_compute: bool,
    pub online: bool,
    pub lan_addrs: Vec<String>,
    pub ipv6_addrs: Vec<String>,
    pub stun_ipv4: Option<String>,
    pub infer_benchmark_ms: i16,
    pub on_ac_power: bool,
    pub trusted_peer: TrustedPeer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubPeersSnapshot {
    pub self_device_id: [u8; 16],
    pub peers: Vec<HubPeerEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HubLinkPollResult {
    Pending,
    Expired,
    Linked {
        self_device_id: [u8; 16],
        device_token: [u8; DEVICE_TOKEN_BYTES],
        peers: Vec<HubPeerEntry>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PunchSignal {
    pub from_device_id: String,
    #[serde(default)]
    pub lan_addrs: Vec<String>,
    #[serde(default)]
    pub ipv6_addrs: Vec<String>,
    #[serde(default)]
    pub stun_ipv4: String,
}

#[derive(Clone)]
pub struct HubClient {
    base_url: String,
    agent: Agent,
}

fn is_loopback_http_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    authority == "127.0.0.1"
        || authority.starts_with("127.0.0.1:")
        || authority == "[::1]"
        || authority.starts_with("[::1]:")
        || authority.eq_ignore_ascii_case("localhost")
        || authority
            .get(..10)
            .is_some_and(|p| p.eq_ignore_ascii_case("localhost:"))
}

fn extract_origin(url: &str) -> Option<&str> {
    let scheme_end = url.find("://")?;
    let after_scheme = &url[scheme_end + 3..];
    if after_scheme.is_empty() {
        return None;
    }
    let host_end = after_scheme.find('/').unwrap_or(after_scheme.len());
    Some(&url[..scheme_end + 3 + host_end])
}

/// Validates that a Hub-supplied `verify_url` is a clean `https://` (or loopback `http://` matching
/// a loopback test Hub) URL on the exact same origin as `hub_base_url` with no whitespace/controls.
pub fn validate_hub_verify_url(verify_url: &str, hub_base_url: &str) -> Result<(), HubError> {
    let trimmed = verify_url.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(HubError::InvalidUrl(
            "verify_url contains invalid characters or length".to_owned(),
        ));
    }
    let Some(base_origin) = extract_origin(hub_base_url.trim()) else {
        return Err(HubError::InvalidUrl("invalid hub_base_url origin".to_owned()));
    };
    let Some(verify_origin) = extract_origin(trimmed) else {
        return Err(HubError::InvalidUrl("verify_url missing origin".to_owned()));
    };
    if !trimmed.starts_with("https://") && !(is_loopback_http_url(hub_base_url) && is_loopback_http_url(trimmed)) {
        return Err(HubError::InvalidUrl(
            "verify_url must use https://".to_owned(),
        ));
    }
    if !verify_origin.eq_ignore_ascii_case(base_origin) {
        return Err(HubError::InvalidUrl(
            "verify_url origin does not match hub_base_url".to_owned(),
        ));
    }
    let after_origin = &trimmed[verify_origin.len()..];
    if !after_origin.starts_with('/') {
        return Err(HubError::InvalidUrl(
            "verify_url must contain a path starting with '/'".to_owned(),
        ));
    }
    Ok(())
}

impl HubClient {
    pub fn new(base_url: &str) -> Result<Self, HubError> {
        let trimmed = base_url.trim().trim_end_matches('/');
        if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
            return Err(HubError::InvalidUrl(
                "hub base_url contains invalid whitespace or controls".to_owned(),
            ));
        }
        let allowed_scheme = trimmed.starts_with("https://") || is_loopback_http_url(trimmed);
        if !allowed_scheme {
            return Err(HubError::InvalidUrl(
                "hub base_url must use https:// (http:// is allowed for loopback only)".to_owned(),
            ));
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::PlatformVerifier)
            .unversioned_rustls_crypto_provider(provider)
            .build();
        let config = Config::builder()
            .tls_config(tls)
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(35)))
            .build();
        Ok(Self {
            base_url: trimmed.to_owned(),
            agent: Agent::new_with_config(config),
        })
    }

    pub fn default_prod() -> Result<Self, HubError> {
        Self::new(DEFAULT_HUB_BASE_URL)
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Starts the device authorization flow (`POST /link/init` + immediate `POST /link/prove`).
    pub fn start_link(
        &self,
        identity: &MlDsa87Identity,
        device_name: &str,
        platform: PlatformKind,
        can_serve_compute: bool,
    ) -> Result<HubLinkSession, HubError> {
        #[derive(Serialize)]
        struct InitReq<'a> {
            device_name: &'a str,
            platform: &'a str,
            can_serve_compute: bool,
            mldsa87_pubkey_b64: String,
        }
        #[derive(Deserialize)]
        struct InitResp {
            link_id: String,
            user_code: String,
            challenge_b64: String,
            verify_url: String,
        }

        let init_req = InitReq {
            device_name,
            platform: platform_slug(platform),
            can_serve_compute,
            mldsa87_pubkey_b64: BASE64_STD.encode(identity.public_key_bytes()),
        };
        let url = format!("{}/api/v1/ime/link/init", self.base_url);
        let init: InitResp = post_json_ok(&self.agent, &url, None, &init_req)?;
        validate_hub_verify_url(&init.verify_url, &self.base_url)?;

        let link_id_bytes = parse_uuid_bytes(&init.link_id)?;
        let challenge_raw = BASE64_STD
            .decode(init.challenge_b64.trim())
            .map_err(|e| HubError::Decode(format!("challenge_b64: {e}")))?;
        let challenge: [u8; 48] = challenge_raw
            .try_into()
            .map_err(|_| HubError::Decode("challenge must be 48 bytes".to_owned()))?;
        let sig = identity.sign_link_pop(&link_id_bytes, &challenge)?;
        let signature_b64 = BASE64_STD.encode(sig);

        #[derive(Serialize)]
        struct ProveReq<'a> {
            link_id: &'a str,
            signature_b64: &'a str,
        }
        #[derive(Deserialize)]
        struct ProveResp {
            pop_verified: bool,
        }
        let prove_url = format!("{}/api/v1/ime/link/prove", self.base_url);
        let prove: ProveResp = post_json_ok(
            &self.agent,
            &prove_url,
            None,
            &ProveReq {
                link_id: &init.link_id,
                signature_b64: &signature_b64,
            },
        )?;
        if !prove.pop_verified {
            return Err(HubError::Decode("hub did not confirm pop_verified".to_owned()));
        }

        Ok(HubLinkSession {
            link_id: init.link_id,
            user_code: init.user_code,
            verify_url: init.verify_url,
            signature_b64,
        })
    }

    /// Polls `POST /api/v1/ime/link/poll`, strictly handling HTTP 202 (`pending`) and HTTP 200
    /// (`linked`), and immediately fetches `GET /api/v1/ime/peers` to obtain `self_device_id`.
    pub fn poll_link(&self, session: &HubLinkSession) -> Result<HubLinkPollResult, HubError> {
        #[derive(Serialize)]
        struct PollReq<'a> {
            link_id: &'a str,
            signature_b64: &'a str,
        }
        #[derive(Deserialize)]
        struct PollResp {
            status: String,
            #[serde(default)]
            device_token_b64: String,
            #[serde(default)]
            self_device_id: String,
        }

        let url = format!("{}/api/v1/ime/link/poll", self.base_url);
        let (status, bytes) = post_json_raw(
            &self.agent,
            &url,
            None,
            &PollReq {
                link_id: &session.link_id,
                signature_b64: &session.signature_b64,
            },
        )?;
        match status {
            202 => return Ok(HubLinkPollResult::Pending),
            410 => return Ok(HubLinkPollResult::Expired),
            200 => {}
            other => return Err(parse_error_status(other, &bytes)),
        }

        let resp: PollResp = serde_json::from_slice(&bytes)
            .map_err(|e| HubError::Decode(format!("poll json: {e}")))?;
        if resp.status != "linked" {
            return Err(HubError::Decode(format!(
                "unexpected 200 poll status: {}",
                resp.status
            )));
        }
        let tok_vec = BASE64_STD
            .decode(resp.device_token_b64.trim())
            .map_err(|e| HubError::Decode(format!("device_token_b64: {e}")))?;
        let device_token: [u8; DEVICE_TOKEN_BYTES] = tok_vec
            .try_into()
            .map_err(|_| HubError::Decode("device_token must decode to 32 bytes".to_owned()))?;

        // Never discard the one-time `device_token` if the follow-up `get_peers` call fails
        // transiently; fall back to `self_device_id` from the poll body (or zero placeholder).
        let poll_self_id = parse_uuid_bytes(resp.self_device_id.trim()).ok();
        match self.get_peers(&device_token) {
            Ok(snapshot) => Ok(HubLinkPollResult::Linked {
                self_device_id: snapshot.self_device_id,
                device_token,
                peers: snapshot.peers,
            }),
            Err(_) => Ok(HubLinkPollResult::Linked {
                self_device_id: poll_self_id.unwrap_or([0_u8; 16]),
                device_token,
                peers: Vec::new(),
            }),
        }
    }

    pub fn heartbeat(
        &self,
        device_token: &[u8; DEVICE_TOKEN_BYTES],
        lan_addrs: &[String],
        ipv6_addrs: &[String],
        stun_ipv4: Option<&str>,
        infer_benchmark_ms: i16,
        on_ac_power: bool,
    ) -> Result<Vec<PunchSignal>, HubError> {
        #[derive(Serialize)]
        struct HeartbeatReq<'a> {
            lan_addrs: &'a [String],
            ipv6_addrs: &'a [String],
            stun_ipv4: &'a str,
            infer_benchmark_ms: i16,
            on_ac_power: bool,
        }
        #[derive(Deserialize)]
        struct HeartbeatResp {
            #[serde(default)]
            punch_signals: Vec<PunchSignal>,
        }
        let url = format!("{}/api/v1/ime/heartbeat", self.base_url);
        let resp: HeartbeatResp = post_json_ok(
            &self.agent,
            &url,
            Some(device_token),
            &HeartbeatReq {
                lan_addrs,
                ipv6_addrs,
                stun_ipv4: stun_ipv4.unwrap_or(""),
                infer_benchmark_ms,
                on_ac_power,
            },
        )?;
        Ok(resp.punch_signals)
    }

    pub fn get_peers(&self, device_token: &[u8; DEVICE_TOKEN_BYTES]) -> Result<HubPeersSnapshot, HubError> {
        #[derive(Deserialize)]
        struct RawDevice {
            device_id: String,
            device_name: String,
            platform: String,
            can_serve_compute: bool,
            mldsa87_pubkey_b64: String,
            pubkey_sha384_hex: String,
            #[serde(default)]
            infer_benchmark_ms: i16,
            #[serde(default)]
            online: bool,
            #[serde(default)]
            lan_addrs: Vec<String>,
            #[serde(default)]
            ipv6_addrs: Vec<String>,
            #[serde(default)]
            stun_ipv4: String,
            #[serde(default)]
            on_ac_power: bool,
        }
        #[derive(Deserialize)]
        struct PeersResp {
            self_device_id: String,
            peers: Vec<RawDevice>,
        }

        let url = format!("{}/api/v1/ime/peers", self.base_url);
        let resp: PeersResp = get_json_ok(&self.agent, &url, device_token)?;
        let self_device_id = parse_uuid_bytes(&resp.self_device_id)?;
        let mut peers = Vec::with_capacity(resp.peers.len());
        for raw in resp.peers {
            let Ok(device_id) = parse_uuid_bytes(&raw.device_id) else {
                continue;
            };
            let Ok(platform) = parse_platform_slug(&raw.platform) else {
                continue;
            };
            let Ok(mldsa87_pubkey) = BASE64_STD.decode(raw.mldsa87_pubkey_b64.trim()) else {
                continue;
            };
            if mldsa87_pubkey.len() != MLDSA87_PUBKEY_BYTES {
                continue;
            }
            let actual_sha = sha384_bytes(&mldsa87_pubkey);
            let Ok(declared_sha) = decode_hex_48(&raw.pubkey_sha384_hex) else {
                continue;
            };
            if actual_sha != declared_sha {
                continue;
            }
            let clean_name = sanitize_device_name(&raw.device_name)
                .unwrap_or_else(|_| "Peer".to_owned());
            let trusted_peer = TrustedPeer {
                device_id,
                device_name: clean_name.clone(),
                platform,
                can_serve_compute: raw.can_serve_compute,
                pubkey_sha384: actual_sha.to_vec(),
                mldsa87_pubkey,
                mdns_secret: None,
                hub_only: true,
            };
            if trusted_peer.validate().is_err() {
                continue;
            }
            peers.push(HubPeerEntry {
                device_id,
                device_name: clean_name,
                platform,
                can_serve_compute: raw.can_serve_compute,
                online: raw.online,
                lan_addrs: raw.lan_addrs,
                ipv6_addrs: raw.ipv6_addrs,
                stun_ipv4: (!raw.stun_ipv4.trim().is_empty()).then_some(raw.stun_ipv4),
                infer_benchmark_ms: raw.infer_benchmark_ms,
                on_ac_power: raw.on_ac_power,
                trusted_peer,
            });
        }
        Ok(HubPeersSnapshot {
            self_device_id,
            peers,
        })
    }

    pub fn request_punch(
        &self,
        device_token: &[u8; DEVICE_TOKEN_BYTES],
        target_device_id: &[u8; 16],
        lan_addrs: &[String],
        ipv6_addrs: &[String],
        stun_ipv4: Option<&str>,
    ) -> Result<(), HubError> {
        #[derive(Serialize)]
        struct PunchReq<'a> {
            target_device_id: String,
            lan_addrs: &'a [String],
            ipv6_addrs: &'a [String],
            stun_ipv4: &'a str,
        }
        #[derive(Deserialize)]
        struct PunchResp {
            #[allow(dead_code)]
            queued: bool,
        }
        let url = format!("{}/api/v1/ime/punch", self.base_url);
        let _: PunchResp = post_json_ok(
            &self.agent,
            &url,
            Some(device_token),
            &PunchReq {
                target_device_id: format_uuid(target_device_id),
                lan_addrs,
                ipv6_addrs,
                stun_ipv4: stun_ipv4.unwrap_or(""),
            },
        )?;
        Ok(())
    }

    pub fn wait_punch(
        &self,
        device_token: &[u8; DEVICE_TOKEN_BYTES],
        timeout_s: u8,
    ) -> Result<Vec<PunchSignal>, HubError> {
        #[derive(Deserialize)]
        struct WaitResp {
            #[serde(default)]
            punch_signals: Vec<PunchSignal>,
        }
        let sec = timeout_s.clamp(1, 30);
        let url = format!("{}/api/v1/ime/punch/wait?timeout_s={sec}", self.base_url);
        let resp: WaitResp = get_json_ok(&self.agent, &url, device_token)?;
        Ok(resp.punch_signals)
    }
}

#[must_use]
pub fn format_uuid(id: &[u8; 16]) -> String {
    let mut s = String::with_capacity(36);
    for (idx, b) in id.iter().enumerate() {
        if matches!(idx, 4 | 6 | 8 | 10) {
            s.push('-');
        }
        s.push_str(&format!("{b:02x}"));
    }
    s
}

pub fn parse_uuid_bytes(text: &str) -> Result<[u8; 16], HubError> {
    let hex_only: String = text.chars().filter(|c| *c != '-').collect();
    if hex_only.len() != 32 {
        return Err(HubError::Decode(format!("invalid UUID: {text}")));
    }
    let bytes = hex_only.as_bytes();
    let mut out = [0_u8; 16];
    for i in 0..16 {
        let hi = (bytes[i * 2] as char)
            .to_digit(16)
            .ok_or_else(|| HubError::Decode(format!("invalid UUID hex: {text}")))?;
        let lo = (bytes[i * 2 + 1] as char)
            .to_digit(16)
            .ok_or_else(|| HubError::Decode(format!("invalid UUID hex: {text}")))?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Ok(out)
}

fn decode_hex_48(hex: &str) -> Result<[u8; 48], HubError> {
    let trimmed = hex.trim();
    if trimmed.len() != 96 {
        return Err(HubError::Decode("pubkey_sha384_hex must be 96 chars".to_owned()));
    }
    let bytes = trimmed.as_bytes();
    let mut out = [0_u8; 48];
    for i in 0..48 {
        let hi = (bytes[i * 2] as char)
            .to_digit(16)
            .ok_or_else(|| HubError::Decode("invalid sha384 hex".to_owned()))?;
        let lo = (bytes[i * 2 + 1] as char)
            .to_digit(16)
            .ok_or_else(|| HubError::Decode("invalid sha384 hex".to_owned()))?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Ok(out)
}

fn platform_slug(p: PlatformKind) -> &'static str {
    match p {
        PlatformKind::Windows => "windows",
        PlatformKind::MacOS => "macos",
        PlatformKind::Android => "android",
    }
}

fn parse_platform_slug(s: &str) -> Result<PlatformKind, HubError> {
    match s.trim().to_ascii_lowercase().as_str() {
        "windows" => Ok(PlatformKind::Windows),
        "macos" => Ok(PlatformKind::MacOS),
        "android" => Ok(PlatformKind::Android),
        other => Err(HubError::Decode(format!("unknown platform: {other}"))),
    }
}

fn bearer_header(token: &[u8; DEVICE_TOKEN_BYTES]) -> String {
    format!("Bearer {}", BASE64_STD.encode(token))
}

fn post_json_raw<T: Serialize>(
    agent: &Agent,
    url: &str,
    token: Option<&[u8; DEVICE_TOKEN_BYTES]>,
    body: &T,
) -> Result<(u16, Vec<u8>), HubError> {
    let payload = serde_json::to_vec(body).map_err(|e| HubError::Decode(e.to_string()))?;
    let mut req = agent
        .post(url)
        .header("Content-Type", "application/json");
    if let Some(tok) = token {
        req = req.header("Authorization", &bearer_header(tok));
    }
    let mut resp = req
        .send(payload.as_slice())
        .map_err(|e| HubError::Http(e.to_string()))?;
    let status = resp.status().as_u16();
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_HUB_RESPONSE_BYTES)
        .read_to_vec()
        .map_err(|e| HubError::Http(e.to_string()))?;
    Ok((status, bytes))
}

fn post_json_ok<Req: Serialize, Resp: for<'de> Deserialize<'de>>(
    agent: &Agent,
    url: &str,
    token: Option<&[u8; DEVICE_TOKEN_BYTES]>,
    body: &Req,
) -> Result<Resp, HubError> {
    let (status, bytes) = post_json_raw(agent, url, token, body)?;
    if status != 200 {
        return Err(parse_error_status(status, &bytes));
    }
    serde_json::from_slice(&bytes).map_err(|e| HubError::Decode(e.to_string()))
}

fn get_json_ok<Resp: for<'de> Deserialize<'de>>(
    agent: &Agent,
    url: &str,
    token: &[u8; DEVICE_TOKEN_BYTES],
) -> Result<Resp, HubError> {
    let mut resp = agent
        .get(url)
        .header("Authorization", &bearer_header(token))
        .call()
        .map_err(|e| HubError::Http(e.to_string()))?;
    let status = resp.status().as_u16();
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_HUB_RESPONSE_BYTES)
        .read_to_vec()
        .map_err(|e| HubError::Http(e.to_string()))?;
    if status != 200 {
        return Err(parse_error_status(status, &bytes));
    }
    serde_json::from_slice(&bytes).map_err(|e| HubError::Decode(e.to_string()))
}

fn parse_error_status(status: u16, bytes: &[u8]) -> HubError {
    #[derive(Deserialize)]
    struct ErrBody {
        #[serde(default)]
        error: String,
        #[serde(default)]
        message: String,
    }
    if let Ok(parsed) = serde_json::from_slice::<ErrBody>(bytes) {
        return HubError::Status {
            status,
            code: parsed.error,
            message: parsed.message,
        };
    }
    let capped = &bytes[..bytes.len().min(MAX_ERROR_BODY_BYTES)];
    HubError::Status {
        status,
        code: String::new(),
        message: String::from_utf8_lossy(capped).into_owned(),
    }
}
