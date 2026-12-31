#![forbid(unsafe_code)]

use std::fmt::{self, Display, Formatter};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use serde::{Deserialize, Serialize};
use ureq::Agent;
use ureq::config::Config;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
use zeroize::{Zeroize, Zeroizing};

use crate::crypto::{
    CryptoError, DEFAULT_HUB_BASE_URL, DEVICE_TOKEN_BYTES, MlDsa87Identity, PlatformKind,
    TrustedPeer,
};
use crate::pairing::strip_disallowed_and_truncate;
use crate::passport::{
    ClientKeySet, EnvelopeError, NatType, SignedEnvelope, VerifiedPeerDirectory, VerifiedRelayMap,
    VerifiedSdrRelayMapV3, decode_strict_b64url, inspect_passport_expiry_unix,
    parse_canonical_uuid, parse_rfc3339_unix_secs, validate_kid, verify_peer_directory,
    verify_relay_map,
};
use crate::protocol::{
    CNIME_NET_PROTOCOL_VERSION, CNIME_PROTO_HTTP_HEADER, CNIME_PROTO_HTTP_HEADER_VALUE,
    CNIME_PROTOCOL_MISMATCH_CODE, RelayTransportKind, parse_retry_after_secs,
};

pub const RELAY_WS_PATH_PREFIX: &str = "/api/v1/ime/relay?session=";
pub const RELAY_SESSION_ID_LEN: usize = 43;
pub const MIN_RELAY_MAX_FRAME_BYTES: usize = 1200;
pub const MAX_RELAY_MAX_FRAME_BYTES: usize = 65535;
const MAX_HUB_RESPONSE_BYTES: u64 = 512 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 512;
const MAX_ERROR_CODE_CHARS: usize = 64;
const MAX_USER_CODE_CHARS: usize = 32;
const DEFAULT_HUB_TIMEOUT: Duration = Duration::from_secs(15);

/// Precise authentication rejection classification across HTTP 401 and WS Close codes
/// (`4002 passport_expired` / `4003 passport_superseded` / `1008 auth_revoked`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthRejectKind {
    PassportExpired,
    PassportSuperseded,
    AuthRevoked,
    Unauthorized,
}

#[derive(Debug)]
pub enum HubError {
    InvalidUrl(String),
    Http(String),
    Status {
        status: u16,
        code: String,
        message: String,
        retry_after_secs: Option<u64>,
    },
    Decode(String),
    Crypto(CryptoError),
    Envelope(EnvelopeError),
}

impl HubError {
    #[must_use]
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Status { status: 401, .. })
    }

    #[must_use]
    pub fn auth_reject_kind(&self) -> Option<AuthRejectKind> {
        let Self::Status {
            status: 401, code, ..
        } = self
        else {
            return None;
        };
        Some(classify_http_401_code(code))
    }

    #[must_use]
    pub fn is_protocol_version_mismatch(&self) -> bool {
        matches!(
            self,
            Self::Status {
                status: 426,
                code,
                ..
            } if code == CNIME_PROTOCOL_MISMATCH_CODE
        )
    }

    #[must_use]
    pub fn is_daily_quota_exceeded(&self) -> bool {
        matches!(
            self,
            Self::Status {
                status: 429,
                code,
                ..
            } if code == "daily_quota_exceeded"
        )
    }

    #[must_use]
    pub fn is_monthly_fuse_or_table_full(&self) -> bool {
        matches!(
            self,
            Self::Status {
                status: 503,
                code,
                ..
            } if matches!(code.as_str(), "monthly_fuse_tripped" | "quota_table_full")
        )
    }

    #[must_use]
    pub fn is_udp_relay_disabled(&self) -> bool {
        matches!(
            self,
            Self::Status {
                status: 503,
                code,
                ..
            } if code == "udp_relay_disabled"
        )
    }

    #[must_use]
    pub fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::Status {
                retry_after_secs, ..
            } => *retry_after_secs,
            _ => None,
        }
    }

    #[must_use]
    pub fn is_revocations_not_synced(&self) -> bool {
        matches!(
            self,
            Self::Status {
                status: 503,
                code,
                ..
            } if code == "revocations_not_synced"
        )
    }
}

#[must_use]
pub fn classify_http_401_code(code: &str) -> AuthRejectKind {
    match code.trim() {
        "passport_expired" => AuthRejectKind::PassportExpired,
        "passport_superseded" => AuthRejectKind::PassportSuperseded,
        "passport_revoked" | "auth_revoked" => AuthRejectKind::AuthRevoked,
        _ => AuthRejectKind::Unauthorized,
    }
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
                ..
            } => write!(f, "hub HTTP {status} ({code}): {message}"),
            Self::Decode(m) => write!(f, "hub decode error: {m}"),
            Self::Crypto(e) => write!(f, "hub crypto error: {e}"),
            Self::Envelope(e) => write!(f, "hub envelope verification error: {e}"),
        }
    }
}

impl std::error::Error for HubError {}

impl From<CryptoError> for HubError {
    fn from(value: CryptoError) -> Self {
        Self::Crypto(value)
    }
}

impl From<EnvelopeError> for HubError {
    fn from(value: EnvelopeError) -> Self {
        Self::Envelope(value)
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

/// Merged peer view combining verified `PeerDirectory` trust data with live cloud `/peers` endpoints.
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
    #[serde(default)]
    pub nat_type: NatType,
    pub infer_benchmark_ms: i16,
    pub on_ac_power: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_id: Option<String>,
    #[serde(default)]
    pub signal_ready: bool,
    #[serde(default)]
    pub updated_at: String,
    pub trusted_peer: TrustedPeer,
}

/// Dynamic online compute peer entry returned by cloud `GET /api/v1/ime/peers`.
/// Contains ONLY ephemeral endpoint state (never trusted public keys!).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudOnlinePeer {
    pub device_id: [u8; 16],
    pub protocol_version: u16,
    pub lan_addrs: Vec<String>,
    pub ipv6_addrs: Vec<String>,
    pub stun_ipv4: Option<String>,
    pub nat_type: NatType,
    pub infer_benchmark_ms: i16,
    pub on_ac_power: bool,
    pub relay_id: String,
    pub signal_ready: bool,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudPeersSnapshot {
    pub self_device_id: [u8; 16],
    pub node_id: String,
    pub peers: Vec<CloudOnlinePeer>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RelayPingResponse {
    pub ok: bool,
    pub ready: bool,
    #[serde(default)]
    pub node_id: String,
    #[serde(default)]
    pub protocol_version: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PunchAckResponse {
    pub delivered: bool,
    pub target_nat_type: NatType,
}

#[derive(Clone, PartialEq, Eq)]
pub struct PassportRefreshResult {
    pub passport: String,
    pub passport_expires_at_unix: i64,
    pub peer_directory: VerifiedPeerDirectory,
    pub relay_map: VerifiedRelayMap,
    pub relay_map_envelope: SignedEnvelope,
}

impl fmt::Debug for PassportRefreshResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("PassportRefreshResult")
            .field("passport", &"<redacted>")
            .field("passport_expires_at_unix", &self.passport_expires_at_unix)
            .field("peer_directory", &self.peer_directory)
            .field("relay_map_seq", &self.relay_map.map_seq)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum HubLinkPollResult {
    Pending,
    Expired,
    Linked {
        user_id: [u8; 16],
        self_device_id: [u8; 16],
        device_token: [u8; DEVICE_TOKEN_BYTES],
        passport: String,
        passport_expires_at_unix: i64,
        peer_directory: Box<VerifiedPeerDirectory>,
        relay_map: Box<VerifiedRelayMap>,
        relay_map_envelope: Box<SignedEnvelope>,
    },
}

impl fmt::Debug for HubLinkPollResult {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pending => write!(f, "HubLinkPollResult::Pending"),
            Self::Expired => write!(f, "HubLinkPollResult::Expired"),
            Self::Linked {
                user_id,
                self_device_id,
                passport_expires_at_unix,
                peer_directory,
                relay_map,
                ..
            } => f
                .debug_struct("HubLinkPollResult::Linked")
                .field("user_id", &format_uuid(user_id))
                .field("self_device_id", &format_uuid(self_device_id))
                .field("device_token", &"<redacted>")
                .field("passport", &"<redacted>")
                .field("passport_expires_at_unix", passport_expires_at_unix)
                .field("peer_directory", peer_directory)
                .field("relay_map_seq", &relay_map.map_seq)
                .finish(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PunchSignal {
    pub from_device_id: String,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    pub lan_addrs: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    pub ipv6_addrs: Vec<String>,
    #[serde(default)]
    pub stun_ipv4: String,
    #[serde(default)]
    pub nat_type: String,
    #[serde(default)]
    pub sent_at: String,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct RelayInviteSignal {
    #[serde(default)]
    pub protocol_version: u16,
    #[serde(default)]
    pub transport: RelayTransportKind,
    pub session_id: String,
    pub from_device_id: String,
    pub relay_id: String,
    #[serde(default)]
    pub ws_path: String,
    #[serde(default)]
    pub expires_in_s: u64,
    #[serde(default)]
    pub sent_at: String,
    #[serde(default)]
    pub udp_addr: String,
    #[serde(default)]
    pub udp_session_token_b64: String,
    #[serde(default)]
    pub udp_binding_key_b64: String,
    #[serde(default)]
    pub udp_max_payload_bytes: usize,
    #[serde(default)]
    pub udp_idle_timeout_s: u64,
    #[serde(default)]
    pub tier: Option<String>,
    #[serde(default)]
    pub server_unix_ms: Option<u64>,
    #[serde(default)]
    pub hard_expire_unix_ms: Option<u64>,
    #[serde(default)]
    pub hard_expire_in_ms: Option<u64>,
    #[serde(default)]
    pub udp_v3_obf_key_b64: String,
    #[serde(default)]
    pub legs: Option<Vec<sdr_wire::PathLegDescriptor>>,
}

impl RelayInviteSignal {
    /// Returns the CNUR v3 leg descriptor when this invite targets `:3479` `CNUR v3`.
    #[must_use]
    pub fn cnur_v3_leg(&self) -> Option<&sdr_wire::PathLegDescriptor> {
        self.legs
            .as_ref()?
            .iter()
            .find(|l| l.kind == sdr_wire::PathLegKind::CnurV3)
    }

    /// Returns the effective server-anchored Unix timestamp (seconds) for CNUR v3 bucket derivation.
    #[must_use]
    pub fn server_open_unix_sec(&self) -> Option<u64> {
        if let Some(ms) = self.server_unix_ms
            && ms > 0
        {
            return Some(ms / 1000);
        }
        match (self.hard_expire_unix_ms, self.hard_expire_in_ms) {
            (Some(exp), Some(in_ms)) if exp >= in_ms => Some((exp - in_ms) / 1000),
            _ => None,
        }
    }
}

impl fmt::Debug for RelayInviteSignal {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayInviteSignal")
            .field("protocol_version", &self.protocol_version)
            .field("transport", &self.transport)
            .field("session_id", &"<redacted>")
            .field("from_device_id", &self.from_device_id)
            .field("relay_id", &self.relay_id)
            .field("ws_path", &"/api/v1/ime/relay?session=<redacted>")
            .field("expires_in_s", &self.expires_in_s)
            .field("udp_addr", &self.udp_addr)
            .field("udp_session_token_b64", &"<redacted>")
            .field("udp_binding_key_b64", &"<redacted>")
            .field("udp_v3_obf_key_b64", &"<redacted>")
            .field("udp_max_payload_bytes", &self.udp_max_payload_bytes)
            .field("udp_idle_timeout_s", &self.udp_idle_timeout_s)
            .field("has_cnur_v3_leg", &self.cnur_v3_leg().is_some())
            .finish()
    }
}

impl Drop for RelayInviteSignal {
    fn drop(&mut self) {
        self.session_id.zeroize();
        self.ws_path.zeroize();
        self.udp_session_token_b64.zeroize();
        self.udp_binding_key_b64.zeroize();
        self.udp_v3_obf_key_b64.zeroize();
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayOpenResponse {
    pub protocol_version: u16,
    #[serde(default)]
    pub transport: RelayTransportKind,
    pub session_id: String,
    pub relay_id: String,
    #[serde(default)]
    pub ws_path: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub expires_in_s: u64,
    pub max_frame_bytes: usize,
    pub pair_timeout_s: u64,
    pub idle_timeout_s: u64,
    pub max_lifetime_s: u64,
    #[serde(default)]
    pub udp_addr: String,
    #[serde(default)]
    pub udp_session_token_b64: String,
    #[serde(default)]
    pub udp_binding_key_b64: String,
    #[serde(default)]
    pub udp_max_payload_bytes: usize,
    #[serde(default)]
    pub udp_idle_timeout_s: u64,
}

impl fmt::Debug for RelayOpenResponse {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("RelayOpenResponse")
            .field("protocol_version", &self.protocol_version)
            .field("transport", &self.transport)
            .field("session_id", &"<redacted>")
            .field("relay_id", &self.relay_id)
            .field("ws_path", &"/api/v1/ime/relay?session=<redacted>")
            .field("expires_at", &self.expires_at)
            .field("expires_in_s", &self.expires_in_s)
            .field("max_frame_bytes", &self.max_frame_bytes)
            .field("pair_timeout_s", &self.pair_timeout_s)
            .field("idle_timeout_s", &self.idle_timeout_s)
            .field("max_lifetime_s", &self.max_lifetime_s)
            .field("udp_addr", &self.udp_addr)
            .field("udp_session_token_b64", &"<redacted>")
            .field("udp_binding_key_b64", &"<redacted>")
            .field("udp_max_payload_bytes", &self.udp_max_payload_bytes)
            .field("udp_idle_timeout_s", &self.udp_idle_timeout_s)
            .finish()
    }
}

impl Drop for RelayOpenResponse {
    fn drop(&mut self) {
        self.session_id.zeroize();
        self.ws_path.zeroize();
        self.udp_session_token_b64.zeroize();
        self.udp_binding_key_b64.zeroize();
    }
}

#[must_use]
pub fn is_valid_relay_session_id(session_id: &str) -> bool {
    session_id.len() == RELAY_SESSION_ID_LEN
        && session_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

#[must_use]
pub fn is_valid_relay_ws_path(ws_path: &str) -> bool {
    if ws_path.contains('\\')
        || ws_path.contains('#')
        || ws_path.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    ws_path
        .strip_prefix(RELAY_WS_PATH_PREFIX)
        .is_some_and(is_valid_relay_session_id)
}

pub(crate) fn extract_authority(url: &str) -> Option<(&str, &str)> {
    let (scheme, after_scheme) = url.split_once("://")?;
    if scheme.is_empty() || after_scheme.is_empty() {
        return None;
    }
    let host_end = after_scheme.find('/').unwrap_or(after_scheme.len());
    let authority = &after_scheme[..host_end];
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.contains('?')
        || authority.contains('#')
    {
        return None;
    }
    Some((scheme, authority))
}

pub(crate) fn is_valid_port(port_str: &str) -> bool {
    !port_str.is_empty()
        && port_str.bytes().all(|b| b.is_ascii_digit())
        && port_str.parse::<u16>().is_ok_and(|p| p >= 1)
}

pub(crate) fn is_valid_authority(authority: &str) -> bool {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((addr, after)) = rest.split_once(']') else {
            return false;
        };
        if addr.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        return after.is_empty() || after.strip_prefix(':').is_some_and(is_valid_port);
    }
    if authority.contains('[') || authority.contains(']') {
        return false;
    }
    if let Some((host, port)) = authority.split_once(':') {
        if port.contains(':') || host.is_empty() || !is_valid_port(port) {
            return false;
        }
        return true;
    }
    !authority.is_empty()
}

pub(crate) fn is_loopback_authority(authority: &str) -> bool {
    if let Some(rest) = authority.strip_prefix("[::1]") {
        return rest.is_empty() || rest.strip_prefix(':').is_some_and(is_valid_port);
    }
    if let Some((host, port)) = authority.split_once(':') {
        if port.contains(':') {
            return false;
        }
        let host_ok = host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost");
        return host_ok && is_valid_port(port);
    }
    authority == "127.0.0.1" || authority.eq_ignore_ascii_case("localhost")
}

pub(crate) fn is_loopback_http_url(url: &str) -> bool {
    let Some((scheme, authority)) = extract_authority(url) else {
        return false;
    };
    scheme.eq_ignore_ascii_case("http") && is_loopback_authority(authority)
}

pub(crate) fn is_loopback_ws_url(url: &str) -> bool {
    let Some((scheme, authority)) = extract_authority(url) else {
        return false;
    };
    scheme.eq_ignore_ascii_case("ws") && is_loopback_authority(authority)
}

fn extract_origin(url: &str) -> Option<&str> {
    let (scheme, authority) = extract_authority(url)?;
    if !is_valid_authority(authority) {
        return None;
    }
    Some(&url[..scheme.len() + 3 + authority.len()])
}

/// Validates that a Hub-supplied `verify_url` is a clean `https://` (or loopback `http://` matching
/// a loopback test Hub) URL on the exact same origin as `hub_base_url` with no whitespace/controls.
pub fn validate_hub_verify_url(verify_url: &str, hub_base_url: &str) -> Result<(), HubError> {
    let trimmed = verify_url.trim();
    let base_trimmed = hub_base_url.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(HubError::InvalidUrl(
            "verify_url contains invalid characters or length".to_owned(),
        ));
    }
    let Some(base_origin) = extract_origin(base_trimmed) else {
        return Err(HubError::InvalidUrl("invalid hub_base_url origin".to_owned()));
    };
    let Some(verify_origin) = extract_origin(trimmed) else {
        return Err(HubError::InvalidUrl("verify_url missing origin".to_owned()));
    };
    let Some((scheme, _)) = extract_authority(trimmed) else {
        return Err(HubError::InvalidUrl("verify_url missing authority".to_owned()));
    };
    if !scheme.eq_ignore_ascii_case("https")
        && !(is_loopback_http_url(base_trimmed) && is_loopback_http_url(trimmed))
    {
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

fn validate_and_build_agent(base_url: &str, timeout: Duration) -> Result<(String, Agent), HubError> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.contains('\\') || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(HubError::InvalidUrl(
            "base_url contains invalid whitespace or controls".to_owned(),
        ));
    }
    let Some((scheme, authority)) = extract_authority(trimmed) else {
        return Err(HubError::InvalidUrl(
            "base_url has invalid origin or authority".to_owned(),
        ));
    };
    if !is_valid_authority(authority) {
        return Err(HubError::InvalidUrl(
            "base_url has invalid host or port".to_owned(),
        ));
    }
    let allowed_scheme = scheme.eq_ignore_ascii_case("https") || is_loopback_http_url(trimmed);
    if !allowed_scheme {
        return Err(HubError::InvalidUrl(
            "base_url must use https:// (http:// is allowed for loopback only)".to_owned(),
        ));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(HubError::InvalidUrl(
            "base_url must not contain query or fragment".to_owned(),
        ));
    }
    let agent = build_http_agent(timeout);
    Ok((trimmed.to_owned(), agent))
}

fn build_http_agent(timeout: Duration) -> Agent {
    let provider = crate::relay_ws::tls13_only_crypto_provider();
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    let config = Config::builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(timeout.min(Duration::from_secs(4))))
        .build();
    Agent::new_with_config(config)
}

#[cfg(test)]
pub(crate) fn build_http_agent_with_custom_root(timeout: Duration, root_der: &[u8]) -> Agent {
    let provider = crate::relay_ws::tls13_only_crypto_provider();
    let cert = ureq::tls::Certificate::from_der(root_der).to_owned();
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::new_with_certs(&[cert]))
        .unversioned_rustls_crypto_provider(provider)
        .build();
    let config = Config::builder()
        .tls_config(tls)
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(timeout.min(Duration::from_secs(4))))
        .build();
    Agent::new_with_config(config)
}

/// Cold Control Plane client (`imehub.socie.link`).
/// Strictly the ONLY client permitted to send long-lived `device_token_b64` credentials.
#[derive(Clone)]
pub struct HubClient {
    base_url: String,
    agent: Agent,
}

impl HubClient {
    pub fn new(base_url: &str) -> Result<Self, HubError> {
        Self::new_with_timeout(base_url, DEFAULT_HUB_TIMEOUT)
    }

    pub fn new_with_timeout(base_url: &str, timeout: Duration) -> Result<Self, HubError> {
        let (clean, agent) = validate_and_build_agent(base_url, timeout)?;
        Ok(Self {
            base_url: clean,
            agent,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_with_custom_root_for_test(
        base_url: &str,
        timeout: Duration,
        root_der: &[u8],
    ) -> Result<Self, HubError> {
        let (clean, _) = validate_and_build_agent(base_url, timeout)?;
        Ok(Self {
            base_url: clean,
            agent: build_http_agent_with_custom_root(timeout, root_der),
        })
    }

    pub fn default_prod() -> Result<Self, HubError> {
        Self::new(DEFAULT_HUB_BASE_URL)
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    #[must_use]
    pub fn is_loopback(&self) -> bool {
        is_loopback_http_url(&self.base_url)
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

        let clean_user_code = strip_disallowed_and_truncate(&init.user_code, MAX_USER_CODE_CHARS);
        if clean_user_code.is_empty() {
            return Err(HubError::Decode("empty user_code from hub".to_owned()));
        }

        Ok(HubLinkSession {
            link_id: init.link_id,
            user_code: clean_user_code,
            verify_url: init.verify_url,
            signature_b64,
        })
    }

    /// Polls `POST /api/v1/ime/link/poll` and cryptographically verifies the returned
    /// `PeerDirectory` (bound to `user_id`) and `RelayMap` envelopes with `client_keys`.
    pub fn poll_link(
        &self,
        session: &HubLinkSession,
        client_keys: &ClientKeySet,
        allow_dev_relay_urls: bool,
    ) -> Result<HubLinkPollResult, HubError> {
        #[derive(Serialize)]
        struct PollReq<'a> {
            link_id: &'a str,
            signature_b64: &'a str,
        }
        #[derive(Deserialize)]
        struct PollResp {
            status: String,
            user_id: String,
            self_device_id: String,
            device_token_b64: String,
            passport: String,
            passport_expires_at: String,
            peer_directory: SignedEnvelope,
            relay_map: SignedEnvelope,
        }

        let url = format!("{}/api/v1/ime/link/poll", self.base_url);
        let (status, bytes, retry_after) = post_json_raw(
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
            other => return Err(parse_error_status_with_retry_after(other, &bytes, retry_after)),
        }

        let resp: PollResp = serde_json::from_slice(&bytes)
            .map_err(|e| HubError::Decode(format!("poll json: {e}")))?;
        if resp.status != "linked" {
            return Err(HubError::Decode(format!(
                "unexpected 200 poll status: {}",
                resp.status
            )));
        }
        let user_id = parse_canonical_uuid(resp.user_id.trim())?;
        let self_device_id = parse_canonical_uuid(resp.self_device_id.trim())?;
        let tok_vec = BASE64_STD
            .decode(resp.device_token_b64.trim())
            .map_err(|e| HubError::Decode(format!("device_token_b64: {e}")))?;
        let device_token: [u8; DEVICE_TOKEN_BYTES] = tok_vec
            .try_into()
            .map_err(|_| HubError::Decode("device_token must decode to 32 bytes".to_owned()))?;
        let exp_from_passport = inspect_passport_expiry_unix(resp.passport.trim())?;
        let exp_from_header = parse_rfc3339_unix_secs(&resp.passport_expires_at)
            .unwrap_or(exp_from_passport);
        let passport_expires_at_unix = exp_from_passport.min(exp_from_header);

        let peer_directory =
            verify_peer_directory(&resp.peer_directory, client_keys, Some(user_id))?;
        let relay_map = verify_relay_map(&resp.relay_map, client_keys, allow_dev_relay_urls)?;

        Ok(HubLinkPollResult::Linked {
            user_id,
            self_device_id,
            device_token,
            passport: resp.passport.trim().to_owned(),
            passport_expires_at_unix,
            peer_directory: Box::new(peer_directory),
            relay_map: Box::new(relay_map),
            relay_map_envelope: Box::new(resp.relay_map),
        })
    }

    /// Refreshes the 14-day offline `Passport`, `PeerDirectory`, and `RelayMap` via
    /// `POST /api/v1/ime/passport/refresh` (only place sending `device_token_b64` post-pairing).
    pub fn refresh_passport(
        &self,
        device_token: &[u8; DEVICE_TOKEN_BYTES],
        expected_uid: Option<[u8; 16]>,
        infer_benchmark_ms: Option<i16>,
        client_keys: &ClientKeySet,
        allow_dev_relay_urls: bool,
    ) -> Result<PassportRefreshResult, HubError> {
        #[derive(Serialize)]
        struct RefreshReq {
            #[serde(skip_serializing_if = "Option::is_none")]
            infer_benchmark_ms: Option<i16>,
        }
        #[derive(Deserialize)]
        struct RefreshResp {
            passport: String,
            passport_expires_at: String,
            peer_directory: SignedEnvelope,
            relay_map: SignedEnvelope,
        }

        let url = format!("{}/api/v1/ime/passport/refresh", self.base_url);
        let auth = Zeroizing::new(format!("Bearer {}", BASE64_STD.encode(device_token)));
        let clean_bench = infer_benchmark_ms.map(|v| v.clamp(0, 32767));
        let resp: RefreshResp = post_json_ok(
            &self.agent,
            &url,
            Some(auth.as_str()),
            &RefreshReq {
                infer_benchmark_ms: clean_bench,
            },
        )?;
        let exp_from_passport = inspect_passport_expiry_unix(resp.passport.trim())?;
        let exp_from_field = parse_rfc3339_unix_secs(&resp.passport_expires_at)
            .unwrap_or(exp_from_passport);
        let passport_expires_at_unix = exp_from_passport.min(exp_from_field);

        let peer_directory =
            verify_peer_directory(&resp.peer_directory, client_keys, expected_uid)?;
        let relay_map = verify_relay_map(&resp.relay_map, client_keys, allow_dev_relay_urls)?;

        Ok(PassportRefreshResult {
            passport: resp.passport.trim().to_owned(),
            passport_expires_at_unix,
            peer_directory,
            relay_map,
            relay_map_envelope: resp.relay_map,
        })
    }

    /// Fetches the public signed `RelayMap` from `GET /api/v1/ime/relay-map`.
    pub fn fetch_relay_map(
        &self,
        client_keys: &ClientKeySet,
        allow_dev_relay_urls: bool,
    ) -> Result<(VerifiedRelayMap, SignedEnvelope), HubError> {
        let url = format!("{}/api/v1/ime/relay-map", self.base_url);
        let env: SignedEnvelope = get_json_ok(&self.agent, &url, None, true)?;
        let verified = verify_relay_map(&env, client_keys, allow_dev_relay_urls)?;
        Ok((verified, env))
    }

    /// Fetches and verifies the Passport-authenticated `SdrRelayMapV3` directory from center
    /// `bp-ime` (`GET /api/v1/sdr/relay-map`, `190 §6.4(1)`).
    pub fn fetch_sdr_relay_map_v3(
        &self,
        passport: &str,
        client_keys: &ClientKeySet,
        allow_dev_relay_urls: bool,
    ) -> Result<(VerifiedSdrRelayMapV3, sdr_wire::SdrRelayMapV3), HubError> {
        let url = format!("{}/api/v1/sdr/relay-map", self.base_url);
        let auth = Zeroizing::new(format!("Bearer {}", passport.trim()));
        let raw_map: sdr_wire::SdrRelayMapV3 =
            get_json_ok(&self.agent, &url, Some(auth.as_str()), true)?;
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
        let verified = VerifiedSdrRelayMapV3::verify_and_check(
            &raw_map,
            client_keys,
            now_unix,
            allow_dev_relay_urls,
        )?;
        Ok((verified, raw_map))
    }
}

/// Fetches and verifies a static signed `relay-map.json` (e.g. `https://ime.socie.link/relay-map.json`)
/// as the offline disaster-recovery source when `imehub` is unreachable.
pub fn fetch_signed_relay_map_url(
    url: &str,
    client_keys: &ClientKeySet,
    allow_dev_relay_urls: bool,
    timeout: Duration,
) -> Result<(VerifiedRelayMap, SignedEnvelope), HubError> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(HubError::InvalidUrl("invalid relay-map URL".to_owned()));
    }
    let Some((scheme, authority)) = extract_authority(trimmed) else {
        return Err(HubError::InvalidUrl(
            "relay-map URL missing authority".to_owned(),
        ));
    };
    if !is_valid_authority(authority) {
        return Err(HubError::InvalidUrl(
            "relay-map URL has invalid authority".to_owned(),
        ));
    }
    let allowed = scheme.eq_ignore_ascii_case("https")
        || (allow_dev_relay_urls && is_loopback_http_url(trimmed));
    if !allowed {
        return Err(HubError::InvalidUrl(
            "relay-map URL must use https://".to_owned(),
        ));
    }
    let agent = build_http_agent(timeout);
    let env: SignedEnvelope = get_json_ok(&agent, trimmed, None, false)?;
    let verified = verify_relay_map(&env, client_keys, allow_dev_relay_urls)?;
    Ok((verified, env))
}

/// Cloud Hot-Plane signaling & relay REST client (e.g. `https://relay-jp1.socie.link`).
/// Strictly authenticates ONLY with a short-lived signed `Passport` (NEVER `device_token_b64`).
#[derive(Clone)]
pub struct RelayNodeClient {
    base_url: String,
    agent: Agent,
}

impl RelayNodeClient {
    pub fn new(signal_base_url: &str) -> Result<Self, HubError> {
        Self::new_with_timeout(signal_base_url, DEFAULT_HUB_TIMEOUT)
    }

    pub fn new_with_timeout(signal_base_url: &str, timeout: Duration) -> Result<Self, HubError> {
        let (clean, agent) = validate_and_build_agent(signal_base_url, timeout)?;
        Ok(Self {
            base_url: clean,
            agent,
        })
    }

    #[cfg(test)]
    pub(crate) fn new_with_custom_root_for_test(
        signal_base_url: &str,
        timeout: Duration,
        root_der: &[u8],
    ) -> Result<Self, HubError> {
        let (clean, _) = validate_and_build_agent(signal_base_url, timeout)?;
        Ok(Self {
            base_url: clean,
            agent: build_http_agent_with_custom_root(timeout, root_der),
        })
    }

    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Health & revocation-sync readiness probe (`GET /ping`, headerless per §3.4.1).
    pub fn ping(&self) -> Result<RelayPingResponse, HubError> {
        let url = format!("{}/ping", self.base_url);
        get_json_ok(&self.agent, &url, None, false)
    }

    /// Fetches dynamic online compute endpoints on this cloud node (`GET /api/v1/ime/peers`).
    /// Filters strictly to peers running `protocol_version == CNIME_NET_PROTOCOL_VERSION` (2).
    pub fn get_peers(&self, passport: &str) -> Result<CloudPeersSnapshot, HubError> {
        #[derive(Deserialize)]
        struct RawOnlinePeer {
            device_id: String,
            #[serde(default)]
            protocol_version: u16,
            #[serde(default, deserialize_with = "deserialize_null_vec")]
            lan_addrs: Vec<String>,
            #[serde(default, deserialize_with = "deserialize_null_vec")]
            ipv6_addrs: Vec<String>,
            #[serde(default)]
            stun_ipv4: String,
            #[serde(default)]
            nat_type: String,
            #[serde(default)]
            infer_benchmark_ms: i16,
            #[serde(default)]
            on_ac_power: bool,
            #[serde(default)]
            relay_id: String,
            #[serde(default)]
            signal_ready: bool,
            #[serde(default)]
            updated_at: String,
        }
        #[derive(Deserialize)]
        struct PeersResp {
            self_device_id: String,
            #[serde(default)]
            node_id: String,
            #[serde(default, deserialize_with = "deserialize_null_vec")]
            peers: Vec<RawOnlinePeer>,
        }

        let url = format!("{}/api/v1/ime/peers", self.base_url);
        let auth = Zeroizing::new(format!("Bearer {}", passport.trim()));
        let resp: PeersResp = get_json_ok(&self.agent, &url, Some(auth.as_str()), true)?;
        let self_device_id = parse_uuid_bytes(&resp.self_device_id)?;
        let mut peers = Vec::with_capacity(resp.peers.len());
        for raw in resp.peers {
            if raw.protocol_version != CNIME_NET_PROTOCOL_VERSION {
                continue;
            }
            let Ok(device_id) = parse_uuid_bytes(&raw.device_id) else {
                continue;
            };
            let relay_id = if !raw.relay_id.trim().is_empty() {
                raw.relay_id.trim().to_owned()
            } else {
                resp.node_id.trim().to_owned()
            };
            peers.push(CloudOnlinePeer {
                device_id,
                protocol_version: raw.protocol_version,
                lan_addrs: raw.lan_addrs,
                ipv6_addrs: raw.ipv6_addrs,
                stun_ipv4: (!raw.stun_ipv4.trim().is_empty())
                    .then(|| raw.stun_ipv4.trim().to_owned()),
                nat_type: NatType::from_wire_str(&raw.nat_type),
                infer_benchmark_ms: raw.infer_benchmark_ms,
                on_ac_power: raw.on_ac_power,
                relay_id,
                signal_ready: raw.signal_ready,
                updated_at: raw.updated_at,
            });
        }
        Ok(CloudPeersSnapshot {
            self_device_id,
            node_id: resp.node_id,
            peers,
        })
    }

    /// Signals a target online compute PC on this cloud node (`POST /api/v1/ime/punch`).
    pub fn request_punch(
        &self,
        passport: &str,
        target_device_id: &[u8; 16],
        lan_addrs: &[String],
        ipv6_addrs: &[String],
        stun_ipv4: Option<&str>,
        nat_type: NatType,
    ) -> Result<PunchAckResponse, HubError> {
        #[derive(Serialize)]
        struct PunchReq<'a> {
            target_device_id: String,
            lan_addrs: &'a [String],
            ipv6_addrs: &'a [String],
            stun_ipv4: &'a str,
            nat_type: &'a str,
        }
        #[derive(Deserialize)]
        struct PunchResp {
            #[serde(default)]
            delivered: bool,
            #[serde(default)]
            target_nat_type: String,
        }
        let url = format!("{}/api/v1/ime/punch", self.base_url);
        let auth = Zeroizing::new(format!("Bearer {}", passport.trim()));
        let resp: PunchResp = post_json_ok(
            &self.agent,
            &url,
            Some(auth.as_str()),
            &PunchReq {
                target_device_id: format_uuid(target_device_id),
                lan_addrs,
                ipv6_addrs,
                stun_ipv4: stun_ipv4.unwrap_or(""),
                nat_type: nat_type.as_str(),
            },
        )?;
        Ok(PunchAckResponse {
            delivered: resp.delivered,
            target_nat_type: NatType::from_wire_str(&resp.target_nat_type),
        })
    }

    /// Requests a Tier-4 WSS relay session (`POST /api/v1/ime/relay/open`, `"transport": "wss"`).
    pub fn open_relay(
        &self,
        passport: &str,
        target_device_id: &[u8; 16],
    ) -> Result<RelayOpenResponse, HubError> {
        self.open_relay_with_transport(passport, target_device_id, RelayTransportKind::Wss)
    }

    /// Requests an explicit single-transport (`"udp"` or `"wss"`) relay session via
    /// `POST /api/v1/ime/relay/open`.
    pub fn open_relay_with_transport(
        &self,
        passport: &str,
        target_device_id: &[u8; 16],
        transport: RelayTransportKind,
    ) -> Result<RelayOpenResponse, HubError> {
        #[derive(Serialize)]
        struct OpenRelayReq {
            target_device_id: String,
            transport: RelayTransportKind,
        }
        let url = format!("{}/api/v1/ime/relay/open", self.base_url);
        let auth = Zeroizing::new(format!("Bearer {}", passport.trim()));
        let resp: RelayOpenResponse = post_json_ok(
            &self.agent,
            &url,
            Some(auth.as_str()),
            &OpenRelayReq {
                target_device_id: format_uuid(target_device_id),
                transport,
            },
        )?;
        validate_relay_open_response(resp, transport)
    }

    /// Requests a `mini-sdr` relay session (`CNUR v3` on `:3479` when `cnur_version == Some(3)`,
    /// or `CNUR v2` / WSS) via `POST /api/v1/ime/relay/open` under the `ime_free` tier (`190 §6.4`).
    pub fn open_relay_sdr(
        &self,
        passport: &str,
        target_device_id: &[u8; 16],
        transport: RelayTransportKind,
        cnur_version: Option<u8>,
    ) -> Result<sdr_wire::SdrRelayOpenResponse, HubError> {
        #[derive(Serialize)]
        struct OpenRelaySdrReq {
            target_device_id: String,
            transport: RelayTransportKind,
            tier: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            cnur_version: Option<u8>,
        }
        let url = format!("{}/api/v1/ime/relay/open", self.base_url);
        let auth = Zeroizing::new(format!("Bearer {}", passport.trim()));
        let resp: sdr_wire::SdrRelayOpenResponse = post_json_ok(
            &self.agent,
            &url,
            Some(auth.as_str()),
            &OpenRelaySdrReq {
                target_device_id: format_uuid(target_device_id),
                transport,
                tier: "ime_free",
                cnur_version,
            },
        )?;
        if resp.transport != transport.as_str() {
            return Err(HubError::Decode(format!(
                "relay open transport mismatch (expected {}, got {})",
                transport, resp.transport
            )));
        }
        sdr_wire::validate_relay_open_response(&resp)
            .map_err(|e| HubError::Decode(e.to_string()))?;
        Ok(resp)
    }

    /// Reports a minimal, secret-free link-state diagnostic observation (`POST /api/v1/ime/link-state`)
    /// to this cloud node for RAM-only topology rendering on `imehub/devices`.
    #[allow(clippy::too_many_arguments)]
    pub fn report_link_state(
        &self,
        passport: &str,
        target_device_id: Option<&[u8; 16]>,
        state: &str,
        channel: &str,
        rtt_ms: u32,
        direct_fail_reason: &str,
        nat_type: NatType,
    ) -> Result<(), HubError> {
        #[derive(Serialize)]
        struct LinkStateReq<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            target_device_id: Option<String>,
            state: &'a str,
            channel: &'a str,
            rtt_ms: u32,
            direct_fail_reason: &'a str,
            nat_type: &'a str,
        }
        #[derive(Deserialize)]
        struct LinkStateResp {
            #[allow(dead_code)]
            ok: bool,
        }
        let url = format!("{}/api/v1/ime/link-state", self.base_url);
        let auth = Zeroizing::new(format!("Bearer {}", passport.trim()));
        let _: LinkStateResp = post_json_ok(
            &self.agent,
            &url,
            Some(auth.as_str()),
            &LinkStateReq {
                target_device_id: target_device_id.map(format_uuid),
                state,
                channel,
                rtt_ms: rtt_ms.min(60_000),
                direct_fail_reason,
                nat_type: nat_type.as_str(),
            },
        )?;
        Ok(())
    }
}

pub(crate) fn validate_relay_open_response(
    resp: RelayOpenResponse,
    expected_transport: RelayTransportKind,
) -> Result<RelayOpenResponse, HubError> {
    if resp.protocol_version != CNIME_NET_PROTOCOL_VERSION {
        return Err(HubError::Decode(format!(
            "unexpected relay open protocol_version {}",
            resp.protocol_version
        )));
    }
    if resp.transport != expected_transport {
        return Err(HubError::Decode(format!(
            "relay open transport mismatch (expected {}, got {})",
            expected_transport, resp.transport
        )));
    }
    if validate_kid(&resp.relay_id).is_err() {
        return Err(HubError::Decode("invalid relay_id format".to_owned()));
    }
    if !is_valid_relay_session_id(&resp.session_id) {
        return Err(HubError::Decode(
            "invalid relay session_id format".to_owned(),
        ));
    }
    if !(MIN_RELAY_MAX_FRAME_BYTES..=MAX_RELAY_MAX_FRAME_BYTES).contains(&resp.max_frame_bytes) {
        return Err(HubError::Decode(
            "invalid relay max_frame_bytes".to_owned(),
        ));
    }
    match resp.transport {
        RelayTransportKind::Wss => {
            if !is_valid_relay_ws_path(&resp.ws_path)
                || resp.ws_path.strip_prefix(RELAY_WS_PATH_PREFIX) != Some(resp.session_id.as_str())
            {
                return Err(HubError::Decode("invalid relay ws_path".to_owned()));
            }
        }
        RelayTransportKind::Udp => {
            if !resp.ws_path.is_empty()
                && (!is_valid_relay_ws_path(&resp.ws_path)
                    || resp.ws_path.strip_prefix(RELAY_WS_PATH_PREFIX)
                        != Some(resp.session_id.as_str()))
            {
                return Err(HubError::Decode("invalid relay ws_path".to_owned()));
            }
            if resp.udp_addr.trim().is_empty() {
                return Err(HubError::Decode("udp relay open missing udp_addr".to_owned()));
            }
            if resp.udp_session_token_b64.len() != 22
                || decode_strict_b64url(&resp.udp_session_token_b64)
                    .map_or(true, |b| b.len() != 16)
            {
                return Err(HubError::Decode(
                    "invalid udp_session_token_b64 (must decode to 16 bytes)".to_owned(),
                ));
            }
            if resp.udp_binding_key_b64.len() != 43
                || decode_strict_b64url(&resp.udp_binding_key_b64).map_or(true, |b| b.len() != 32)
            {
                return Err(HubError::Decode(
                    "invalid udp_binding_key_b64 (must decode to 32 bytes)".to_owned(),
                ));
            }
            if !(1200..=1500).contains(&resp.udp_max_payload_bytes) {
                return Err(HubError::Decode(
                    "invalid udp_max_payload_bytes".to_owned(),
                ));
            }
        }
    }
    Ok(resp)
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
    let b = text.as_bytes();
    if b.len() != 36 || b[8] != b'-' || b[13] != b'-' || b[18] != b'-' || b[23] != b'-' {
        return Err(HubError::Decode(format!("invalid UUID: {text}")));
    }
    let mut out = [0_u8; 16];
    let mut src = 0_usize;
    for byte in &mut out {
        if matches!(src, 8 | 13 | 18 | 23) {
            src += 1;
        }
        let hi = (b[src] as char)
            .to_digit(16)
            .ok_or_else(|| HubError::Decode(format!("invalid UUID hex: {text}")))?;
        let lo = (b[src + 1] as char)
            .to_digit(16)
            .ok_or_else(|| HubError::Decode(format!("invalid UUID hex: {text}")))?;
        *byte = ((hi << 4) | lo) as u8;
        src += 2;
    }
    Ok(out)
}

fn deserialize_null_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

fn platform_slug(p: PlatformKind) -> &'static str {
    match p {
        PlatformKind::Windows => "windows",
        PlatformKind::MacOS => "macos",
        PlatformKind::Android => "android",
    }
}

fn post_json_raw<T: Serialize>(
    agent: &Agent,
    url: &str,
    auth_header: Option<&str>,
    body: &T,
) -> Result<(u16, Vec<u8>, Option<u64>), HubError> {
    let payload = serde_json::to_vec(body).map_err(|e| HubError::Decode(e.to_string()))?;
    let mut req = agent
        .post(url)
        .header("Content-Type", "application/json")
        .header(CNIME_PROTO_HTTP_HEADER, CNIME_PROTO_HTTP_HEADER_VALUE);
    if let Some(auth) = auth_header {
        req = req.header("Authorization", auth);
    }
    let mut resp = req
        .send(payload.as_slice())
        .map_err(|e| HubError::Http(e.to_string()))?;
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get("Retry-After")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_retry_after_secs);
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_HUB_RESPONSE_BYTES)
        .read_to_vec()
        .map_err(|e| HubError::Http(e.to_string()))?;
    Ok((status, bytes, retry_after))
}

fn post_json_ok<Req: Serialize, Resp: for<'de> Deserialize<'de>>(
    agent: &Agent,
    url: &str,
    auth_header: Option<&str>,
    body: &Req,
) -> Result<Resp, HubError> {
    let (status, bytes, retry_after) = post_json_raw(agent, url, auth_header, body)?;
    if status != 200 {
        return Err(parse_error_status_with_retry_after(
            status,
            &bytes,
            retry_after,
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| HubError::Decode(e.to_string()))
}

fn get_json_ok<Resp: for<'de> Deserialize<'de>>(
    agent: &Agent,
    url: &str,
    auth_header: Option<&str>,
    include_proto_header: bool,
) -> Result<Resp, HubError> {
    let mut req = agent.get(url);
    if include_proto_header {
        req = req.header(CNIME_PROTO_HTTP_HEADER, CNIME_PROTO_HTTP_HEADER_VALUE);
    }
    if let Some(auth) = auth_header {
        req = req.header("Authorization", auth);
    }
    let mut resp = req.call().map_err(|e| HubError::Http(e.to_string()))?;
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get("Retry-After")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_retry_after_secs);
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_HUB_RESPONSE_BYTES)
        .read_to_vec()
        .map_err(|e| HubError::Http(e.to_string()))?;
    if status != 200 {
        return Err(parse_error_status_with_retry_after(
            status,
            &bytes,
            retry_after,
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| HubError::Decode(e.to_string()))
}

pub(crate) fn parse_error_status_with_retry_after(
    status: u16,
    bytes: &[u8],
    retry_after_secs: Option<u64>,
) -> HubError {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum ErrorField {
        Nested {
            #[serde(default)]
            code: String,
            #[serde(default)]
            message: String,
        },
        Flat(String),
    }
    #[derive(Deserialize)]
    struct ErrBody {
        #[serde(default)]
        error: Option<ErrorField>,
        #[serde(default)]
        message: String,
    }
    if let Ok(parsed) = serde_json::from_slice::<ErrBody>(bytes) {
        let (raw_code, raw_message) = match parsed.error {
            Some(ErrorField::Nested { code, message }) => {
                let msg = if message.is_empty() {
                    parsed.message
                } else {
                    message
                };
                (code, msg)
            }
            Some(ErrorField::Flat(code)) => (code, parsed.message),
            None => (String::new(), parsed.message),
        };
        return HubError::Status {
            status,
            code: strip_disallowed_and_truncate(&raw_code, MAX_ERROR_CODE_CHARS),
            message: strip_disallowed_and_truncate(&raw_message, MAX_ERROR_BODY_BYTES),
            retry_after_secs,
        };
    }
    let capped = &bytes[..bytes.len().min(MAX_ERROR_BODY_BYTES)];
    let raw_msg = String::from_utf8_lossy(capped);
    HubError::Status {
        status,
        code: String::new(),
        message: strip_disallowed_and_truncate(&raw_msg, MAX_ERROR_BODY_BYTES),
        retry_after_secs,
    }
}
