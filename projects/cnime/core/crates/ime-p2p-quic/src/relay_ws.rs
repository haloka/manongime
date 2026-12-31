#![forbid(unsafe_code)]

use std::fmt::{self, Display, Formatter, Write as _};
use std::io::{self, Cursor, Read as _};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use aws_lc_rs::digest::{Context as DigestContext, SHA1_FOR_LEGACY_USE_ONLY};
use aws_lc_rs::rand as aws_rand;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use rustls::pki_types::ServerName;
use rustls_platform_verifier::BuilderVerifierExt as _;
use serde::{Deserialize, Serialize};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

use crate::hub::{
    AuthRejectKind, HubError, RelayOpenResponse, classify_http_401_code, extract_authority,
    format_uuid, is_loopback_http_url, is_loopback_ws_url, is_valid_authority, is_valid_port,
    is_valid_relay_ws_path, parse_error_status_with_retry_after, parse_uuid_bytes,
    validate_relay_open_response,
};
use crate::pairing::strip_disallowed_and_truncate;
use crate::protocol::{
    CNIME_PROTO_HTTP_HEADER, CNIME_PROTO_HTTP_HEADER_VALUE, CNIME_PROTOCOL_MISMATCH_CODE,
    RelayTransportKind, parse_retry_after_secs,
};
use crate::stun_mux::{LeasedPacketBuf, RelaySlotGuard, is_virtual_relay_ip};

pub const MAX_RELAY_DATAGRAM_BYTES: usize = 2048;
pub const RELAY_READY_TIMEOUT: Duration = Duration::from_secs(10);
pub const RELAY_IDLE_PING_INTERVAL: Duration = Duration::from_secs(45);
pub const RELAY_PONG_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) const MAX_SIGNAL_SERVER_TEXT_BYTES: usize = 16 * 1024;
pub(crate) const MAX_SIGNAL_CLIENT_TEXT_BYTES: usize = 8 * 1024;
const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_CONNECT_RESP_BYTES: usize = 8 * 1024;
pub(crate) const MAX_UPGRADE_RESP_BYTES: usize = 16 * 1024;
const MAX_OPEN_RELAY_RESP_HEADER_BYTES: usize = 16 * 1024;
const MAX_OPEN_RELAY_RESP_BODY_BYTES: usize = 16 * 1024;
const MAX_CHUNKED_TRAILER_BYTES: usize = 2048;
const MAX_UPGRADE_ERR_BODY_BYTES: usize = 2048;
const MAX_HTTP_HEADER_LINES: usize = 64;
const MAX_CONTROL_FRAME_BYTES: usize = 125;
const MAX_READY_TEXT_BYTES: usize = 256;
const MAX_CLOSE_REASON_CHARS: usize = 64;
const MAX_TX_DATAGRAM_BUF_BYTES: usize = 256 * 1024;
const MAX_TX_CONTROL_MARGIN_BYTES: usize = 16 * 1024;
pub(crate) const MAX_BUFFERED_RX_BYTES: usize = 64 * 1024;
const IO_CHUNK_BYTES: usize = 4096;
pub(crate) const CLOSE_FLUSH_TIMEOUT: Duration = Duration::from_millis(200);
const WS_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Custom WebSocket close codes.
pub const WS_CLOSE_SUPERSEDED: u16 = 4001;
pub const WS_CLOSE_PASSPORT_EXPIRED: u16 = 4002;
pub const WS_CLOSE_PASSPORT_SUPERSEDED: u16 = 4003;
pub const WS_CLOSE_PROTOCOL_MISMATCH: u16 = 4004;
pub const WS_CLOSE_DAILY_QUOTA_EXCEEDED: u16 = 4008;
pub const WS_CLOSE_MONTHLY_FUSE_TRIPPED: u16 = 4009;
pub const WS_CLOSE_POLICY_VIOLATION: u16 = 1008;

const OP_CONT: u8 = 0x00;
pub(crate) const OP_TEXT: u8 = 0x01;
pub(crate) const OP_BINARY: u8 = 0x02;
pub(crate) const OP_CLOSE: u8 = 0x08;
pub(crate) const OP_PING: u8 = 0x09;
pub(crate) const OP_PONG: u8 = 0x0A;

/// Redacted error type for cloud `/signal` and Tier-4 `/relay` WSS connections.
/// Never contains `Passport`, `device_token`, `Authorization` headers, `Proxy-Authorization`
/// headers, or plaintext `session_id` values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayError {
    InvalidUrl(String),
    Proxy(String),
    Tls(String),
    Io(String),
    HttpStatus {
        status: u16,
        code: String,
        retry_after_secs: Option<u64>,
    },
    Handshake(String),
    Protocol(String),
    FrameTooLarge { len: usize, max: usize },
    ReadyTimeout,
    PongTimeout,
    Closed { code: Option<u16>, reason: String },
}

impl RelayError {
    #[must_use]
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::HttpStatus { status, .. } => Some(*status),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_ws_superseded(&self) -> bool {
        matches!(
            self,
            Self::Closed {
                code: Some(WS_CLOSE_SUPERSEDED),
                ..
            }
        )
    }

    /// Returns `true` ONLY when an authoritative protocol mismatch occurred:
    /// HTTP `426` with `code == "protocol_version_mismatch"` (distinguished from proxy
    /// `426 upgrade_required`), or WS Close `4004`.
    #[must_use]
    pub fn is_protocol_version_mismatch(&self) -> bool {
        matches!(
            self,
            Self::HttpStatus {
                status: 426,
                code,
                ..
            } if code == CNIME_PROTOCOL_MISMATCH_CODE
        ) || matches!(
            self,
            Self::Closed {
                code: Some(WS_CLOSE_PROTOCOL_MISMATCH),
                ..
            }
        )
    }

    /// Returns `true` on HTTP `429 daily_quota_exceeded` or WS Close `4008`.
    #[must_use]
    pub fn is_daily_quota_exceeded(&self) -> bool {
        matches!(
            self,
            Self::HttpStatus {
                status: 429,
                code,
                ..
            } if code == "daily_quota_exceeded"
        ) || matches!(
            self,
            Self::Closed {
                code: Some(WS_CLOSE_DAILY_QUOTA_EXCEEDED),
                ..
            }
        )
    }

    /// Returns `true` on HTTP `503 monthly_fuse_tripped` / `quota_table_full` or WS Close `4009`.
    #[must_use]
    pub fn is_monthly_fuse_or_table_full(&self) -> bool {
        matches!(
            self,
            Self::HttpStatus {
                status: 503,
                code,
                ..
            } if matches!(code.as_str(), "monthly_fuse_tripped" | "quota_table_full")
        ) || matches!(
            self,
            Self::Closed {
                code: Some(WS_CLOSE_MONTHLY_FUSE_TRIPPED),
                ..
            }
        )
    }

    /// Returns `true` on node quota/fuse rejection: HTTP `429 daily_quota_exceeded`,
    /// HTTP `503 monthly_fuse_tripped` / `quota_table_full`, or WS Close `4008` / `4009`.
    #[must_use]
    pub fn is_quota_or_fuse_rejected(&self) -> bool {
        self.is_daily_quota_exceeded() || self.is_monthly_fuse_or_table_full()
    }

    /// Returns server-supplied `Retry-After` seconds from HTTP status headers or WS Close
    /// `4008`/`4009` reasons (`retry_after=<sec>`), clamped to `1..=MAX_RETRY_AFTER_SECS`.
    #[must_use]
    pub fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::HttpStatus {
                retry_after_secs, ..
            } => *retry_after_secs,
            Self::Closed {
                code: Some(WS_CLOSE_DAILY_QUOTA_EXCEEDED | WS_CLOSE_MONTHLY_FUSE_TRIPPED),
                reason,
            } => parse_ws_close_retry_after_secs(reason),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_revocations_not_synced(&self) -> bool {
        matches!(
            self,
            Self::HttpStatus {
                status: 503,
                code,
                ..
            } if code == "revocations_not_synced"
        )
    }

    /// Classifies HTTP 401 upgrade rejections and WS close codes (`4002` / `4003` / `1008`).
    #[must_use]
    pub fn auth_reject_kind(&self) -> Option<AuthRejectKind> {
        match self {
            Self::HttpStatus {
                status: 401, code, ..
            } => Some(classify_http_401_code(code)),
            Self::Closed {
                code: Some(WS_CLOSE_PASSPORT_EXPIRED),
                ..
            } => Some(AuthRejectKind::PassportExpired),
            Self::Closed {
                code: Some(WS_CLOSE_PASSPORT_SUPERSEDED),
                ..
            } => Some(AuthRejectKind::PassportSuperseded),
            Self::Closed {
                code: Some(WS_CLOSE_POLICY_VIOLATION),
                reason,
            } => {
                if reason == "presence_timeout" {
                    None
                } else {
                    Some(AuthRejectKind::AuthRevoked)
                }
            }
            _ => None,
        }
    }
}

fn parse_ws_close_retry_after_secs(reason: &str) -> Option<u64> {
    for tok in reason.split_ascii_whitespace() {
        let Some(raw) = tok.strip_prefix("retry_after=") else {
            continue;
        };
        if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(secs) = raw.parse::<u64>() {
            return Some(secs.clamp(1, crate::protocol::MAX_RETRY_AFTER_SECS));
        }
    }
    None
}

impl Display for RelayError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl(m) => write!(f, "invalid relay URL: {m}"),
            Self::Proxy(m) => write!(f, "relay proxy error: {m}"),
            Self::Tls(m) => write!(f, "relay TLS error: {m}"),
            Self::Io(m) => write!(f, "relay IO error: {m}"),
            Self::HttpStatus { status, code, .. } => {
                if code.is_empty() {
                    write!(f, "relay HTTP upgrade rejected: {status}")
                } else {
                    write!(f, "relay HTTP upgrade rejected: {status} ({code})")
                }
            }
            Self::Handshake(m) => write!(f, "relay handshake error: {m}"),
            Self::Protocol(m) => write!(f, "relay protocol error: {m}"),
            Self::FrameTooLarge { len, max } => {
                write!(f, "relay frame length {len} exceeds max {max}")
            }
            Self::ReadyTimeout => write!(f, "timed out waiting for relay ready event"),
            Self::PongTimeout => write!(f, "timed out waiting for relay pong"),
            Self::Closed { code, reason } => match code {
                Some(c) if !reason.is_empty() => write!(f, "relay closed ({c}): {reason}"),
                Some(c) => write!(f, "relay closed ({c})"),
                None if !reason.is_empty() => write!(f, "relay closed: {reason}"),
                None => write!(f, "relay closed"),
            },
        }
    }
}

impl std::error::Error for RelayError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedHubOrigin {
    pub(crate) use_tls: bool,
    pub(crate) is_loopback: bool,
    pub(crate) connect_host: String,
    pub(crate) port: u16,
    pub(crate) host_header: String,
    pub(crate) connect_authority: String,
}

impl ParsedHubOrigin {
    pub(crate) fn same_transport_origin(&self, other: &Self) -> bool {
        self.use_tls == other.use_tls
            && self.is_loopback == other.is_loopback
            && self.port == other.port
            && self.connect_host.eq_ignore_ascii_case(&other.connect_host)
            && self.host_header.eq_ignore_ascii_case(&other.host_header)
            && self
                .connect_authority
                .eq_ignore_ascii_case(&other.connect_authority)
    }
}

/// Idle, clean HTTP/1.1 transport stream retained from `POST /api/v1/ime/relay/open`
/// for same-origin WebSocket Upgrade reuse (`GET /api/v1/ime/relay`).
/// Dropping this handle closes the underlying socket immediately.
pub struct ReusableRelayTransport {
    origin: ParsedHubOrigin,
    stream: RelayStream,
}

/// Output of [`open_relay_reusable_async`], pairing the validated relay session metadata
/// with an optional Keep-Alive transport stream eligible for same-origin Upgrade reuse.
pub struct PreparedRelayOpen {
    pub response: RelayOpenResponse,
    pub reusable: Option<ReusableRelayTransport>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedRelayUrl {
    origin: ParsedHubOrigin,
    ws_path: String,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ProxyConfig {
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) auth_basic_b64: Option<Zeroizing<String>>,
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field(
                "auth_basic_b64",
                &self.auth_basic_b64.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadyEvent {
    event: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WsFrame {
    Text(Vec<u8>),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close { code: Option<u16>, reason: String },
}

fn split_authority_host_port(authority: &str, default_port: u16) -> Result<(String, u16, bool), RelayError> {
    if let Some(rest) = authority.strip_prefix('[') {
        let Some((addr_str, after)) = rest.split_once(']') else {
            return Err(RelayError::InvalidUrl("malformed IPv6 host".to_owned()));
        };
        let ip = addr_str
            .parse::<Ipv6Addr>()
            .map_err(|_| RelayError::InvalidUrl("invalid IPv6 host".to_owned()))?;
        if is_virtual_relay_ip(IpAddr::V6(ip)) {
            return Err(RelayError::InvalidUrl(
                "virtual relay subnet is not a valid hub host".to_owned(),
            ));
        }
        let (port, explicit) = if after.is_empty() {
            (default_port, false)
        } else if let Some(p_str) = after.strip_prefix(':') {
            let port = p_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p >= 1)
                .ok_or_else(|| RelayError::InvalidUrl("invalid port".to_owned()))?;
            (port, true)
        } else {
            return Err(RelayError::InvalidUrl("malformed authority".to_owned()));
        };
        return Ok((addr_str.to_owned(), port, explicit));
    }

    let (host, port, explicit) = if let Some((h, p_str)) = authority.split_once(':') {
        if p_str.contains(':') || h.is_empty() || !is_valid_port(p_str) {
            return Err(RelayError::InvalidUrl("invalid host or port".to_owned()));
        }
        let port = p_str
            .parse::<u16>()
            .ok()
            .filter(|&p| p >= 1)
            .ok_or_else(|| RelayError::InvalidUrl("invalid port".to_owned()))?;
        (h.to_owned(), port, true)
    } else {
        (authority.to_owned(), default_port, false)
    };
    if let Ok(ip) = host.parse::<IpAddr>()
        && is_virtual_relay_ip(ip)
    {
        return Err(RelayError::InvalidUrl(
            "virtual relay subnet is not a valid hub host".to_owned(),
        ));
    }
    Ok((host, port, explicit))
}

pub(crate) fn parse_hub_origin(hub_base_url: &str) -> Result<ParsedHubOrigin, RelayError> {
    let trimmed = hub_base_url.trim().trim_end_matches('/');
    if trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(RelayError::InvalidUrl(
            "hub base_url contains disallowed characters".to_owned(),
        ));
    }
    let Some((scheme, authority)) = extract_authority(trimmed) else {
        return Err(RelayError::InvalidUrl(
            "hub base_url missing valid origin".to_owned(),
        ));
    };
    if !is_valid_authority(authority) {
        return Err(RelayError::InvalidUrl(
            "hub base_url has invalid authority".to_owned(),
        ));
    }
    let after_origin = &trimmed[scheme.len() + 3 + authority.len()..];
    if !after_origin.is_empty() {
        return Err(RelayError::InvalidUrl(
            "hub base_url must be an origin without path".to_owned(),
        ));
    }
    let (use_tls, default_port, is_loopback) =
        if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("wss") {
            let loopback = is_loopback_host_in_authority(authority);
            (true, 443_u16, loopback)
        } else if is_loopback_http_url(trimmed) || is_loopback_ws_url(trimmed) {
            (false, 80_u16, true)
        } else {
            return Err(RelayError::InvalidUrl(
                "relay URL must use https:// or wss:// (http:// / ws:// allowed for loopback only)"
                    .to_owned(),
            ));
        };
    let (connect_host, port, explicit_port) = split_authority_host_port(authority, default_port)?;
    let is_ipv6 = connect_host.contains(':');
    let bracketed_host = if is_ipv6 {
        format!("[{connect_host}]")
    } else {
        connect_host.clone()
    };
    let connect_authority = format!("{bracketed_host}:{port}");
    let host_header = if explicit_port && (port != default_port || is_loopback) {
        format!("{bracketed_host}:{port}")
    } else {
        bracketed_host
    };
    Ok(ParsedHubOrigin {
        use_tls,
        is_loopback,
        connect_host,
        port,
        host_header,
        connect_authority,
    })
}

fn parse_relay_url(hub_base_url: &str, ws_path: &str) -> Result<ParsedRelayUrl, RelayError> {
    if !is_valid_relay_ws_path(ws_path) {
        return Err(RelayError::InvalidUrl("invalid relay ws_path".to_owned()));
    }
    let origin = parse_hub_origin(hub_base_url)?;
    Ok(ParsedRelayUrl {
        origin,
        ws_path: ws_path.to_owned(),
    })
}

fn is_loopback_host_in_authority(authority: &str) -> bool {
    if let Some(rest) = authority.strip_prefix('[') {
        return rest
            .split_once(']')
            .and_then(|(ip, _)| ip.parse::<Ipv6Addr>().ok())
            .is_some_and(|ip| ip.is_loopback());
    }
    let host = authority.split_once(':').map_or(authority, |(h, _)| h);
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn percent_decode(input: &str) -> Result<Zeroizing<String>, RelayError> {
    let bytes = input.as_bytes();
    let mut out = Zeroizing::new(Vec::with_capacity(bytes.len()));
    let mut i = 0_usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(RelayError::Proxy("invalid proxy credential encoding".to_owned()));
            }
            let hi = (bytes[i + 1] as char)
                .to_digit(16)
                .ok_or_else(|| RelayError::Proxy("invalid proxy credential encoding".to_owned()))?;
            let lo = (bytes[i + 2] as char)
                .to_digit(16)
                .ok_or_else(|| RelayError::Proxy("invalid proxy credential encoding".to_owned()))?;
            out.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    let s = String::from_utf8(std::mem::take(&mut *out))
        .map_err(|_| RelayError::Proxy("invalid UTF-8 in proxy credentials".to_owned()))?;
    Ok(Zeroizing::new(s))
}

fn host_matches_no_proxy(host: &str, port: u16, no_proxy_raw: &str) -> bool {
    let host_lc = host.to_ascii_lowercase();
    let host_ip = host.parse::<IpAddr>().ok();
    for raw_entry in no_proxy_raw.split(',') {
        let entry = raw_entry.trim();
        if entry.is_empty() {
            continue;
        }
        if entry == "*" {
            return true;
        }
        let (entry_host, entry_port) = if let Some(rest) = entry.strip_prefix('[') {
            if let Some((ip_part, after)) = rest.split_once(']') {
                let p = if after.is_empty() {
                    None
                } else if let Some(ps) = after.strip_prefix(':') {
                    match ps.parse::<u16>() {
                        Ok(v) if v >= 1 => Some(v),
                        _ => continue,
                    }
                } else {
                    continue;
                };
                (ip_part, p)
            } else {
                continue;
            }
        } else if entry.matches(':').count() == 1 {
            let (h, ps) = entry.split_once(':').unwrap();
            match ps.parse::<u16>() {
                Ok(v) if v >= 1 => (h, Some(v)),
                _ => continue,
            }
        } else {
            (entry, None)
        };
        if let Some(ep) = entry_port
            && ep != port
        {
            continue;
        }
        if let (Some(h_ip), Ok(e_ip)) = (host_ip, entry_host.parse::<IpAddr>())
            && h_ip == e_ip
        {
            return true;
        }
        let e_lc = entry_host.to_ascii_lowercase();
        if let Some(stripped) = e_lc.strip_prefix('.') {
            if host_lc == stripped || host_lc.ends_with(&e_lc) {
                return true;
            }
        } else if host_lc == e_lc || host_lc.ends_with(&format!(".{e_lc}")) {
            return true;
        }
    }
    false
}

fn parse_proxy_url(raw: &str) -> Result<ProxyConfig, RelayError> {
    let trimmed = raw.trim();
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) || trimmed.contains('\\') {
        return Err(RelayError::Proxy("proxy URL contains disallowed characters".to_owned()));
    }
    let Some((scheme, after_scheme)) = trimmed.split_once("://") else {
        return Err(RelayError::Proxy("proxy URL missing scheme".to_owned()));
    };
    if !scheme.eq_ignore_ascii_case("http") {
        return Err(RelayError::Proxy("unsupported proxy scheme".to_owned()));
    }
    let auth_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..auth_end];
    if authority.is_empty() {
        return Err(RelayError::Proxy("proxy URL missing host".to_owned()));
    }
    let (auth_basic_b64, host_port) = if let Some((userinfo, hp)) = authority.rsplit_once('@') {
        let userinfo = Zeroizing::new(userinfo.to_owned());
        let (user_raw, pass_raw) = userinfo.split_once(':').unwrap_or((userinfo.as_str(), ""));
        let user = percent_decode(user_raw)?;
        let pass = percent_decode(pass_raw)?;
        if user.contains(':') || user.chars().any(char::is_control) || pass.chars().any(char::is_control) {
            return Err(RelayError::Proxy("invalid proxy credential characters".to_owned()));
        }
        let mut combined = Zeroizing::new(String::with_capacity(user.len() + 1 + pass.len()));
        combined.push_str(&user);
        combined.push(':');
        combined.push_str(&pass);
        let encoded = Zeroizing::new(BASE64_STD.encode(combined.as_bytes()));
        (Some(encoded), hp)
    } else {
        (None, authority)
    };
    if !is_valid_authority(host_port) {
        return Err(RelayError::Proxy("proxy URL has invalid host or port".to_owned()));
    }
    let (host, port, _) =
        split_authority_host_port(host_port, 80).map_err(|_| RelayError::Proxy("invalid proxy host or port".to_owned()))?;
    Ok(ProxyConfig {
        host,
        port,
        auth_basic_b64,
    })
}

pub(crate) fn resolve_http_proxy(
    target_host: &str,
    target_port: u16,
    is_loopback: bool,
    env_lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<ProxyConfig>, RelayError> {
    if is_loopback {
        return Ok(None);
    }
    for key in ["NO_PROXY", "no_proxy"] {
        if let Some(val) = env_lookup(key)
            && !val.trim().is_empty()
            && host_matches_no_proxy(target_host, target_port, &val)
        {
            return Ok(None);
        }
    }
    for key in ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        if let Some(val) = env_lookup(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return parse_proxy_url(trimmed).map(Some);
            }
        }
    }
    Ok(None)
}

static CACHED_TLS_CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();

/// Returns an `aws-lc-rs` `CryptoProvider` restricted strictly to TLS 1.3 cipher suites
/// (preserving `prefer-post-quantum` key-exchange groups such as `X25519MLKEM768`).
/// Shared by `relay_ws::build_tls_config` and `hub::build_http_agent` so even `ureq`'s
/// internal `ALL_VERSIONS` builder never offers TLS 1.2 in `ClientHello`.
pub(crate) fn tls13_only_crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider
        .cipher_suites
        .retain(|cs| cs.version() == &rustls::version::TLS13);
    assert!(
        !provider.cipher_suites.is_empty(),
        "aws-lc-rs CryptoProvider must contain TLS 1.3 cipher suites"
    );
    Arc::new(provider)
}

fn build_tls_config() -> Result<Arc<rustls::ClientConfig>, RelayError> {
    if let Some(cfg) = CACHED_TLS_CONFIG.get() {
        return Ok(Arc::clone(cfg));
    }
    let provider = tls13_only_crypto_provider();
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| RelayError::Tls("failed to configure TLS versions".to_owned()))?
        .with_platform_verifier()
        .map_err(|_| RelayError::Tls("failed to initialize platform TLS verifier".to_owned()))?
        .with_no_client_auth();
    // Force ALPN `http/1.1` so `bpimerelay` (advertising `h2` + `http/1.1`) always negotiates
    // HTTP/1.1 for WebSocket Upgrade on `/signal` and `/relay` (`docs/ime-relay-design.md` §4.2(2)).
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let arc = Arc::new(cfg);
    // Cache strictly after successful verifier initialization; failed attempts retry next call.
    Ok(Arc::clone(CACHED_TLS_CONFIG.get_or_init(|| Arc::clone(&arc))))
}

#[cfg(test)]
pub(crate) fn build_tls_config_with_custom_root(
    root_der: rustls::pki_types::CertificateDer<'static>,
) -> Arc<rustls::ClientConfig> {
    let provider = tls13_only_crypto_provider();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(root_der).expect("add test root cert");
    let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("tls13 version")
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(cfg)
}

struct TlsTransport {
    conn: rustls::ClientConnection,
    pre_tls_leftover: Vec<u8>,
    peer_closed: bool,
}

impl TlsTransport {
    fn new(
        host_for_tls: &str,
        pre_tls_leftover: Vec<u8>,
        tls_cfg_override: Option<Arc<rustls::ClientConfig>>,
    ) -> Result<Self, RelayError> {
        let cfg = match tls_cfg_override {
            Some(c) => c,
            None => build_tls_config()?,
        };
        let server_name = ServerName::try_from(host_for_tls.to_owned())
            .map_err(|_| RelayError::Tls("invalid TLS server name".to_owned()))?;
        let conn = rustls::ClientConnection::new(cfg, server_name)
            .map_err(|_| RelayError::Tls("failed to create TLS client connection".to_owned()))?;
        Ok(Self {
            conn,
            pre_tls_leftover,
            peer_closed: false,
        })
    }

    fn drain_tls_tx(&mut self, tx_buf: &mut Vec<u8>) -> Result<(), RelayError> {
        while self.conn.wants_write() {
            self.conn
                .write_tls(tx_buf)
                .map_err(|e| RelayError::Tls(format!("TLS write failed: {}", e.kind())))?;
        }
        Ok(())
    }

    fn drain_plaintext(&mut self, dst: &mut Vec<u8>) -> Result<usize, RelayError> {
        let mut total = 0_usize;
        let mut tmp = [0_u8; IO_CHUNK_BYTES];
        loop {
            match self.conn.reader().read(&mut tmp) {
                Ok(0) => {
                    self.peer_closed = true;
                    break;
                }
                Ok(n) => {
                    dst.extend_from_slice(&tmp[..n]);
                    total += n;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(RelayError::Tls(format!("TLS read failed: {}", e.kind()))),
            }
        }
        Ok(total)
    }

    fn ingest_ciphertext(&mut self, src: &[u8], dst: &mut Vec<u8>) -> Result<usize, RelayError> {
        let mut off = 0_usize;
        let mut plaintext_added = 0_usize;
        while off < src.len() {
            let mut cursor = Cursor::new(&src[off..]);
            let consumed = self
                .conn
                .read_tls(&mut cursor)
                .map_err(|e| RelayError::Tls(format!("TLS deframe failed: {}", e.kind())))?;
            if consumed == 0 {
                return Err(RelayError::Tls("TLS deframer stalled".to_owned()));
            }
            off += consumed;
            let state = self
                .conn
                .process_new_packets()
                .map_err(|_| RelayError::Tls("TLS handshake or record verification failed".to_owned()))?;
            plaintext_added += self.drain_plaintext(dst)?;
            if state.peer_has_closed() {
                self.peer_closed = true;
            }
        }
        Ok(plaintext_added)
    }
}

pub(crate) struct RelayStream {
    pub(crate) tcp: TcpStream,
    tls: Option<Box<TlsTransport>>,
    tx_buf: Vec<u8>,
    tx_off: usize,
    pub(crate) leftover: Vec<u8>,
    pub(crate) eof: bool,
}

impl RelayStream {
    fn new_plain(tcp: TcpStream) -> Self {
        Self {
            tcp,
            tls: None,
            tx_buf: Vec::new(),
            tx_off: 0,
            leftover: Vec::new(),
            eof: false,
        }
    }

    fn new_tls(
        tcp: TcpStream,
        host_for_tls: &str,
        pre_tls_leftover: Vec<u8>,
        tls_cfg_override: Option<Arc<rustls::ClientConfig>>,
    ) -> Result<Self, RelayError> {
        let tls = TlsTransport::new(host_for_tls, pre_tls_leftover, tls_cfg_override)?;
        Ok(Self {
            tcp,
            tls: Some(Box::new(tls)),
            tx_buf: Vec::new(),
            tx_off: 0,
            leftover: Vec::new(),
            eof: false,
        })
    }

    pub(crate) fn is_peer_closed(&self) -> bool {
        self.eof || self.tls.as_ref().is_some_and(|t| t.peer_closed)
    }

    fn pending_tx_len(&self) -> usize {
        self.tx_buf.len().saturating_sub(self.tx_off)
    }

    pub(crate) fn has_pending_tx(&self) -> bool {
        self.pending_tx_len() > 0
    }

    fn can_queue_datagram(&self, wire_len: usize) -> bool {
        self.pending_tx_len().saturating_add(wire_len) <= MAX_TX_DATAGRAM_BUF_BYTES
    }

    pub(crate) fn queue_bytes(&mut self, bytes: &[u8], is_control: bool) -> Result<bool, RelayError> {
        let limit = if is_control {
            MAX_TX_DATAGRAM_BUF_BYTES + MAX_TX_CONTROL_MARGIN_BYTES
        } else {
            MAX_TX_DATAGRAM_BUF_BYTES
        };
        if self.pending_tx_len().saturating_add(bytes.len()) > limit {
            return Ok(false);
        }
        if let Some(tls) = self.tls.as_mut() {
            use std::io::Write as _;
            tls.conn
                .writer()
                .write_all(bytes)
                .map_err(|e| RelayError::Tls(format!("TLS buffer write failed: {}", e.kind())))?;
            tls.drain_tls_tx(&mut self.tx_buf)?;
        } else {
            self.tx_buf.extend_from_slice(bytes);
        }
        Ok(true)
    }

    pub(crate) fn try_flush_tx(&mut self) -> Result<(), RelayError> {
        while self.tx_off < self.tx_buf.len() {
            match self.tcp.try_write(&self.tx_buf[self.tx_off..]) {
                Ok(0) => {
                    return Err(RelayError::Io("TCP write returned 0 bytes".to_owned()));
                }
                Ok(n) => {
                    self.tx_off += n;
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    return Err(RelayError::Io(format!("TCP write failed: {}", e.kind())));
                }
            }
        }
        if self.tx_off >= self.tx_buf.len() {
            self.tx_buf.clear();
            self.tx_off = 0;
        } else if self.tx_off >= 16 * 1024 && self.tx_off * 2 >= self.tx_buf.len() {
            self.tx_buf.drain(..self.tx_off);
            self.tx_off = 0;
        }
        Ok(())
    }

    pub(crate) fn try_read_into_leftover(&mut self) -> Result<bool, RelayError> {
        if self.eof {
            return Ok(false);
        }
        let mut scratch = [0_u8; IO_CHUNK_BYTES];
        let mut made_progress = false;
        loop {
            match self.tcp.try_read(&mut scratch) {
                Ok(0) => {
                    self.eof = true;
                    break;
                }
                Ok(n) => {
                    made_progress = true;
                    if let Some(tls) = self.tls.as_mut() {
                        if let Err(err) = tls.ingest_ciphertext(&scratch[..n], &mut self.leftover) {
                            // Best-effort flush of any fatal TLS alert queued by rustls before
                            // surfacing the error so peers observe the protocol alert cleanly.
                            let _ = tls.drain_tls_tx(&mut self.tx_buf);
                            let _ = self.try_flush_tx();
                            return Err(err);
                        }
                        tls.drain_tls_tx(&mut self.tx_buf)?;
                        if tls.peer_closed {
                            self.eof = true;
                            break;
                        }
                    } else {
                        self.leftover.extend_from_slice(&scratch[..n]);
                    }
                    if self.leftover.len() >= MAX_BUFFERED_RX_BYTES {
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => {
                    return Err(RelayError::Io(format!("TCP read failed: {}", e.kind())));
                }
            }
        }
        Ok(made_progress)
    }

    pub(crate) async fn flush_all(&mut self) -> Result<(), RelayError> {
        while self.has_pending_tx() {
            self.tcp
                .writable()
                .await
                .map_err(|e| RelayError::Io(format!("TCP wait writable failed: {}", e.kind())))?;
            self.try_flush_tx()?;
        }
        Ok(())
    }

    pub(crate) async fn read_more(&mut self) -> Result<bool, RelayError> {
        if self.eof {
            return Ok(false);
        }
        let before = self.leftover.len();
        loop {
            self.try_read_into_leftover()?;
            if self.has_pending_tx() {
                let _ = self.try_flush_tx();
            }
            if self.leftover.len() > before {
                return Ok(true);
            }
            if self.eof {
                return Ok(false);
            }
            self.tcp
                .readable()
                .await
                .map_err(|e| RelayError::Io(format!("TCP wait readable failed: {}", e.kind())))?;
        }
    }

    async fn drive_tls_handshake(&mut self) -> Result<(), RelayError> {
        let Some(tls) = self.tls.as_mut() else {
            return Ok(());
        };
        let pre = std::mem::take(&mut tls.pre_tls_leftover);
        tls.drain_tls_tx(&mut self.tx_buf)?;
        if !pre.is_empty() {
            tls.ingest_ciphertext(&pre, &mut self.leftover)?;
            tls.drain_tls_tx(&mut self.tx_buf)?;
        }
        loop {
            let handshaking = self
                .tls
                .as_ref()
                .is_some_and(|t| t.conn.is_handshaking());
            if !handshaking && !self.has_pending_tx() {
                return Ok(());
            }
            if self.has_pending_tx() {
                let _ = self.try_flush_tx();
            }
            let still_handshaking = self
                .tls
                .as_ref()
                .is_some_and(|t| t.conn.is_handshaking());
            if still_handshaking {
                let prev_eof = self.eof;
                self.try_read_into_leftover()?;
                if self.eof && !prev_eof && self.tls.as_ref().is_some_and(|t| t.conn.is_handshaking()) {
                    return Err(RelayError::Tls("TLS handshake EOF".to_owned()));
                }
            }
            let need_write = self.has_pending_tx();
            let need_read = self
                .tls
                .as_ref()
                .is_some_and(|t| t.conn.is_handshaking());
            if !need_write && !need_read {
                return Ok(());
            }
            if self.eof && need_read {
                return Err(RelayError::Tls("TLS handshake closed unexpectedly".to_owned()));
            }
            tokio::select! {
                res = self.tcp.writable(), if need_write => {
                    res.map_err(|e| RelayError::Io(format!("TCP wait writable failed: {}", e.kind())))?;
                }
                res = self.tcp.readable(), if need_read => {
                    res.map_err(|e| RelayError::Io(format!("TCP wait readable failed: {}", e.kind())))?;
                }
            }
        }
    }

    pub(crate) async fn best_effort_close_notify(&mut self) {
        if let Some(tls) = self.tls.as_mut() {
            tls.conn.send_close_notify();
            let _ = tls.drain_tls_tx(&mut self.tx_buf);
        }
        let _ = tokio::time::timeout(CLOSE_FLUSH_TIMEOUT, self.flush_all()).await;
        use tokio::io::AsyncWriteExt as _;
        let _ = self.tcp.shutdown().await;
    }
}

async fn perform_http_connect(
    tcp: &mut TcpStream,
    target_authority: &str,
    proxy: &ProxyConfig,
) -> Result<Vec<u8>, RelayError> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut req = Zeroizing::new(String::with_capacity(256));
    let _ = write!(
        req,
        "CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\n"
    );
    if let Some(b64) = proxy.auth_basic_b64.as_ref() {
        let _ = write!(req, "Proxy-Authorization: Basic {}\r\n", b64.as_str());
    }
    req.push_str("\r\n");
    tcp.write_all(req.as_bytes())
        .await
        .map_err(|e| RelayError::Proxy(format!("proxy CONNECT write failed: {}", e.kind())))?;
    tcp.flush()
        .await
        .map_err(|e| RelayError::Proxy(format!("proxy CONNECT flush failed: {}", e.kind())))?;
    drop(req);

    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0_u8; 1024];
    let hdr_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_CONNECT_RESP_BYTES {
            return Err(RelayError::Proxy(
                "proxy CONNECT response header too large".to_owned(),
            ));
        }
        let n = tcp
            .read(&mut tmp)
            .await
            .map_err(|e| RelayError::Proxy(format!("proxy CONNECT read failed: {}", e.kind())))?;
        if n == 0 {
            return Err(RelayError::Proxy("proxy CONNECT closed before response".to_owned()));
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    if hdr_end > MAX_CONNECT_RESP_BYTES {
        return Err(RelayError::Proxy(
            "proxy CONNECT response header too large".to_owned(),
        ));
    }
    let (status, _headers) = parse_http_headers(&buf[..hdr_end], true)
        .map_err(|_| RelayError::Proxy("proxy CONNECT invalid response headers".to_owned()))?;
    if !(200..=299).contains(&status) {
        return Err(RelayError::Proxy(format!(
            "proxy CONNECT rejected with HTTP {status}"
        )));
    }
    buf.drain(..hdr_end + 4);
    Ok(buf)
}

pub(crate) fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

pub(crate) type ParsedHttpHeaders<'a> = (u16, Vec<(&'a str, &'a str)>);

pub(crate) fn parse_http_headers(
    header_bytes: &[u8],
    allow_http10: bool,
) -> Result<ParsedHttpHeaders<'_>, RelayError> {
    let text = std::str::from_utf8(header_bytes)
        .map_err(|_| RelayError::Handshake("HTTP response header is not UTF-8".to_owned()))?;
    let lines: Vec<&str> = text.split("\r\n").collect();
    if lines.is_empty() || lines.len() > MAX_HTTP_HEADER_LINES {
        return Err(RelayError::Handshake(
            "invalid HTTP response header count".to_owned(),
        ));
    }
    if lines[0].contains('\r') || lines[0].contains('\n') {
        return Err(RelayError::Handshake(
            "HTTP status line contains bare CR/LF".to_owned(),
        ));
    }
    let status = parse_http_status_line(lines[0], allow_http10)?;
    let mut headers = Vec::with_capacity(lines.len().saturating_sub(1));
    for line in &lines[1..] {
        if line.is_empty() || line.contains('\r') || line.contains('\n') {
            return Err(RelayError::Handshake(
                "HTTP header line invalid or contains bare CR/LF".to_owned(),
            ));
        }
        let Some((name, raw_val)) = line.split_once(':') else {
            return Err(RelayError::Handshake("malformed HTTP header".to_owned()));
        };
        if name.is_empty()
            || name != name.trim()
            || name.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(RelayError::Handshake("invalid HTTP header name".to_owned()));
        }
        if raw_val.chars().any(|c| c.is_control() && c != '\t') {
            return Err(RelayError::Handshake("invalid HTTP header value".to_owned()));
        }
        headers.push((name, raw_val.trim()));
    }
    Ok((status, headers))
}

fn parse_http_status_line(line: &str, allow_http10: bool) -> Result<u16, RelayError> {
    let rest = if let Some(r) = line.strip_prefix("HTTP/1.1 ") {
        r
    } else if allow_http10 {
        line.strip_prefix("HTTP/1.0 ")
            .ok_or_else(|| RelayError::Handshake("unexpected HTTP version".to_owned()))?
    } else {
        return Err(RelayError::Handshake(
            "WebSocket upgrade requires HTTP/1.1".to_owned(),
        ));
    };
    let b = rest.as_bytes();
    if b.len() < 3
        || !b[0].is_ascii_digit()
        || !b[1].is_ascii_digit()
        || !b[2].is_ascii_digit()
        || (b.len() > 3 && b[3] != b' ')
    {
        return Err(RelayError::Handshake("malformed HTTP status line".to_owned()));
    }
    let code = (b[0] - b'0') as u16 * 100 + (b[1] - b'0') as u16 * 10 + (b[2] - b'0') as u16;
    Ok(code)
}

pub(crate) fn compute_ws_accept(ws_key: &str) -> String {
    let mut ctx = DigestContext::new(&SHA1_FOR_LEGACY_USE_ONLY);
    ctx.update(ws_key.as_bytes());
    ctx.update(WS_GUID);
    BASE64_STD.encode(ctx.finish().as_ref())
}

fn header_has_token(value: &str, token: &str) -> bool {
    value
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case(token))
}

pub(crate) fn validate_upgrade_response(
    header_bytes: &[u8],
    expected_accept: &str,
) -> Result<(), RelayError> {
    let (status, headers) = parse_http_headers(header_bytes, false)?;
    if status != 101 {
        return Err(RelayError::HttpStatus {
            status,
            code: String::new(),
            retry_after_secs: None,
        });
    }
    let mut has_upgrade = false;
    let mut has_connection = false;
    let mut accept_value: Option<&str> = None;
    for (name, val) in headers {
        if name.eq_ignore_ascii_case("Upgrade") {
            if header_has_token(val, "websocket") {
                has_upgrade = true;
            }
        } else if name.eq_ignore_ascii_case("Connection") {
            if header_has_token(val, "upgrade") {
                has_connection = true;
            }
        } else if name.eq_ignore_ascii_case("Sec-WebSocket-Accept") {
            if accept_value.is_some() {
                return Err(RelayError::Handshake(
                    "duplicate Sec-WebSocket-Accept header".to_owned(),
                ));
            }
            accept_value = Some(val);
        } else if name.eq_ignore_ascii_case("Sec-WebSocket-Extensions") && !val.is_empty() {
            return Err(RelayError::Handshake(
                "unexpected WebSocket extensions negotiated".to_owned(),
            ));
        }
    }
    if !has_upgrade || !has_connection {
        return Err(RelayError::Handshake(
            "missing Upgrade or Connection header".to_owned(),
        ));
    }
    if accept_value != Some(expected_accept) {
        return Err(RelayError::Handshake("Sec-WebSocket-Accept mismatch".to_owned()));
    }
    Ok(())
}

pub(crate) fn encode_client_frame(opcode: u8, payload: &[u8]) -> Result<Vec<u8>, RelayError> {
    match opcode {
        OP_PING | OP_PONG | OP_CLOSE if payload.len() > MAX_CONTROL_FRAME_BYTES => {
            return Err(RelayError::FrameTooLarge {
                len: payload.len(),
                max: MAX_CONTROL_FRAME_BYTES,
            });
        }
        OP_BINARY if payload.len() > MAX_RELAY_DATAGRAM_BYTES => {
            return Err(RelayError::FrameTooLarge {
                len: payload.len(),
                max: MAX_RELAY_DATAGRAM_BYTES,
            });
        }
        OP_TEXT if payload.len() > MAX_SIGNAL_CLIENT_TEXT_BYTES => {
            return Err(RelayError::FrameTooLarge {
                len: payload.len(),
                max: MAX_SIGNAL_CLIENT_TEXT_BYTES,
            });
        }
        _ => {}
    }
    let mut mask = [0_u8; 4];
    aws_rand::fill(&mut mask).map_err(|_| RelayError::Protocol("rng failure".to_owned()))?;
    let header_len = if payload.len() <= 125 { 2 + 4 } else { 4 + 4 };
    let mut frame = Vec::with_capacity(header_len + payload.len());
    frame.push(0x80 | (opcode & 0x0F));
    if payload.len() <= 125 {
        frame.push(0x80 | (payload.len() as u8));
    } else {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    }
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i & 3]);
    }
    Ok(frame)
}

pub(crate) fn encode_close_payload(code: u16, reason: &[u8]) -> Vec<u8> {
    let cap = MAX_CONTROL_FRAME_BYTES.saturating_sub(2).min(reason.len());
    let mut out = Vec::with_capacity(2 + cap);
    out.extend_from_slice(&code.to_be_bytes());
    out.extend_from_slice(&reason[..cap]);
    out
}

pub(crate) struct FrameDecoder {
    max_text_bytes: usize,
    frag_opcode: Option<u8>,
    frag_buf: Vec<u8>,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new(MAX_READY_TEXT_BYTES)
    }
}

impl FrameDecoder {
    pub(crate) fn new(max_text_bytes: usize) -> Self {
        Self {
            max_text_bytes,
            frag_opcode: None,
            frag_buf: Vec::new(),
        }
    }

    pub(crate) fn try_decode(&mut self, buf: &mut Vec<u8>) -> Result<Option<WsFrame>, RelayError> {
        loop {
            if buf.len() < 2 {
                return Ok(None);
            }
            let b0 = buf[0];
            let b1 = buf[1];
            let fin = (b0 & 0x80) != 0;
            let rsv = b0 & 0x70;
            let opcode = b0 & 0x0F;
            let masked = (b1 & 0x80) != 0;
            let len7 = b1 & 0x7F;

            if rsv != 0 {
                return Err(RelayError::Protocol("non-zero RSV bits".to_owned()));
            }
            if masked {
                return Err(RelayError::Protocol(
                    "server frame must not be masked".to_owned(),
                ));
            }
            if !matches!(
                opcode,
                OP_CONT | OP_TEXT | OP_BINARY | OP_CLOSE | OP_PING | OP_PONG
            ) {
                return Err(RelayError::Protocol("unknown WebSocket opcode".to_owned()));
            }
            let is_control = matches!(opcode, OP_CLOSE | OP_PING | OP_PONG);
            if is_control && !fin {
                return Err(RelayError::Protocol(
                    "control frames must not be fragmented".to_owned(),
                ));
            }
            if opcode == OP_CONT && self.frag_opcode.is_none() {
                return Err(RelayError::Protocol(
                    "unexpected continuation frame".to_owned(),
                ));
            }
            if matches!(opcode, OP_TEXT | OP_BINARY) && self.frag_opcode.is_some() {
                return Err(RelayError::Protocol(
                    "data frame started while fragmented message in progress".to_owned(),
                ));
            }

            let (header_len, payload_len) = match len7 {
                0..=125 => (2_usize, len7 as usize),
                126 => {
                    if buf.len() < 4 {
                        return Ok(None);
                    }
                    let raw = u16::from_be_bytes([buf[2], buf[3]]) as usize;
                    if raw < 126 {
                        return Err(RelayError::Protocol("non-minimal frame length".to_owned()));
                    }
                    (4_usize, raw)
                }
                127 => {
                    if buf.len() < 10 {
                        return Ok(None);
                    }
                    let raw = u64::from_be_bytes([
                        buf[2], buf[3], buf[4], buf[5], buf[6], buf[7], buf[8], buf[9],
                    ]);
                    if (raw & (1_u64 << 63)) != 0 || raw < 65_536 {
                        return Err(RelayError::Protocol(
                            "invalid 64-bit frame length".to_owned(),
                        ));
                    }
                    let len = usize::try_from(raw).map_err(|_| RelayError::FrameTooLarge {
                        len: usize::MAX,
                        max: MAX_RELAY_DATAGRAM_BYTES,
                    })?;
                    (10_usize, len)
                }
                _ => unreachable!(),
            };

            if is_control {
                if payload_len > MAX_CONTROL_FRAME_BYTES {
                    return Err(RelayError::FrameTooLarge {
                        len: payload_len,
                        max: MAX_CONTROL_FRAME_BYTES,
                    });
                }
            } else {
                let effective_op = if opcode == OP_CONT {
                    self.frag_opcode.unwrap_or(OP_BINARY)
                } else {
                    opcode
                };
                let max_len = if effective_op == OP_TEXT {
                    self.max_text_bytes
                } else {
                    MAX_RELAY_DATAGRAM_BYTES
                };
                let existing = if opcode == OP_CONT {
                    self.frag_buf.len()
                } else {
                    0
                };
                let combined_len = existing
                    .checked_add(payload_len)
                    .ok_or(RelayError::FrameTooLarge {
                        len: usize::MAX,
                        max: max_len,
                    })?;
                if combined_len > max_len {
                    return Err(RelayError::FrameTooLarge {
                        len: combined_len,
                        max: max_len,
                    });
                }
            }

            let total_len = header_len
                .checked_add(payload_len)
                .ok_or_else(|| RelayError::Protocol("frame length overflow".to_owned()))?;
            if buf.len() < total_len {
                return Ok(None);
            }
            let payload = buf[header_len..total_len].to_vec();
            buf.drain(..total_len);

            match opcode {
                OP_PING => return Ok(Some(WsFrame::Ping(payload))),
                OP_PONG => return Ok(Some(WsFrame::Pong(payload))),
                OP_CLOSE => {
                    if payload.is_empty() {
                        return Ok(Some(WsFrame::Close {
                            code: None,
                            reason: String::new(),
                        }));
                    }
                    if payload.len() == 1 {
                        return Err(RelayError::Protocol(
                            "invalid 1-byte close frame".to_owned(),
                        ));
                    }
                    let code = u16::from_be_bytes([payload[0], payload[1]]);
                    let raw_reason = std::str::from_utf8(&payload[2..]).map_err(|_| {
                        RelayError::Protocol("close frame reason is not UTF-8".to_owned())
                    })?;
                    let reason = strip_disallowed_and_truncate(raw_reason, MAX_CLOSE_REASON_CHARS);
                    return Ok(Some(WsFrame::Close {
                        code: Some(code),
                        reason,
                    }));
                }
                OP_TEXT | OP_BINARY => {
                    if fin {
                        return Ok(Some(if opcode == OP_TEXT {
                            WsFrame::Text(payload)
                        } else {
                            WsFrame::Binary(payload)
                        }));
                    }
                    self.frag_opcode = Some(opcode);
                    self.frag_buf = payload;
                }
                OP_CONT => {
                    self.frag_buf.extend_from_slice(&payload);
                    if fin {
                        let active_op = self.frag_opcode.take().unwrap_or(OP_BINARY);
                        let complete = std::mem::take(&mut self.frag_buf);
                        return Ok(Some(if active_op == OP_TEXT {
                            WsFrame::Text(complete)
                        } else {
                            WsFrame::Binary(complete)
                        }));
                    }
                }
                _ => unreachable!(),
            }
        }
    }
}

#[cfg(test)]
fn try_decode_frame(buf: &mut Vec<u8>) -> Result<Option<WsFrame>, RelayError> {
    FrameDecoder::default().try_decode(buf)
}

fn parse_ready_event(payload: &[u8]) -> Result<(), RelayError> {
    let ev: ReadyEvent = serde_json::from_slice(payload)
        .map_err(|_| RelayError::Protocol("invalid ready text payload".to_owned()))?;
    if ev.event != "ready" {
        return Err(RelayError::Protocol("unexpected text event".to_owned()));
    }
    Ok(())
}

async fn open_relay_transport_with_tls_config(
    origin: &ParsedHubOrigin,
    proxy: Option<ProxyConfig>,
    tls_cfg_override: Option<Arc<rustls::ClientConfig>>,
) -> Result<RelayStream, RelayError> {
    let (tcp, pre_tls_leftover) = if let Some(proxy_cfg) = proxy {
        let mut tcp = TcpStream::connect((proxy_cfg.host.as_str(), proxy_cfg.port))
            .await
            .map_err(|e| RelayError::Proxy(format!("proxy TCP connect failed: {}", e.kind())))?;
        let _ = tcp.set_nodelay(true);
        let tail = perform_http_connect(&mut tcp, &origin.connect_authority, &proxy_cfg).await?;
        (tcp, tail)
    } else {
        let tcp = TcpStream::connect((origin.connect_host.as_str(), origin.port))
            .await
            .map_err(|e| RelayError::Io(format!("TCP connect failed: {}", e.kind())))?;
        let _ = tcp.set_nodelay(true);
        (tcp, Vec::new())
    };
    if origin.use_tls {
        let mut s = RelayStream::new_tls(tcp, &origin.connect_host, pre_tls_leftover, tls_cfg_override)?;
        s.drive_tls_handshake().await?;
        Ok(s)
    } else {
        let mut s = RelayStream::new_plain(tcp);
        s.leftover = pre_tls_leftover;
        Ok(s)
    }
}

fn headers_have_token(headers: &[(&str, &str)], target_name: &str, target_token: &str) -> bool {
    headers.iter().any(|(name, val)| {
        name.eq_ignore_ascii_case(target_name) && header_has_token(val, target_token)
    })
}

async fn read_http_body_bounded(
    stream: &mut RelayStream,
    headers: &[(&str, &str)],
    max_body_bytes: usize,
) -> Result<(Vec<u8>, bool), HubError> {
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    for (name, val) in headers {
        if name.eq_ignore_ascii_case("Transfer-Encoding") {
            if is_chunked || !val.trim().eq_ignore_ascii_case("chunked") {
                return Err(HubError::Http(
                    "unsupported relay open Transfer-Encoding".to_owned(),
                ));
            }
            is_chunked = true;
        } else if name.eq_ignore_ascii_case("Content-Length") {
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return Err(HubError::Http(
                    "invalid relay open Content-Length".to_owned(),
                ));
            }
            let parsed = val
                .parse::<usize>()
                .map_err(|_| HubError::Http("relay open Content-Length overflow".to_owned()))?;
            if let Some(prev) = content_length
                && prev != parsed
            {
                return Err(HubError::Http(
                    "conflicting relay open Content-Length headers".to_owned(),
                ));
            }
            content_length = Some(parsed);
        }
    }
    if is_chunked && content_length.is_some() {
        return Err(HubError::Http(
            "ambiguous HTTP response framing".to_owned(),
        ));
    }

    if is_chunked {
        let mut body = Vec::new();
        loop {
            let line_end = loop {
                if let Some(pos) = stream.leftover.windows(2).position(|w| w == b"\r\n") {
                    break pos;
                }
                if stream.leftover.len() > 256 {
                    return Err(HubError::Http("chunk size line too long".to_owned()));
                }
                if !stream
                    .read_more()
                    .await
                    .map_err(|_| HubError::Http("relay open chunk read failed".to_owned()))?
                {
                    return Err(HubError::Http("relay open chunked EOF".to_owned()));
                }
            };
            let size_line = std::str::from_utf8(&stream.leftover[..line_end])
                .map_err(|_| HubError::Http("invalid chunk size encoding".to_owned()))?;
            let hex_part = size_line.split(';').next().unwrap_or("").trim();
            if hex_part.is_empty() || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(HubError::Http("malformed chunk size".to_owned()));
            }
            let chunk_len = usize::from_str_radix(hex_part, 16)
                .map_err(|_| HubError::Http("chunk size overflow".to_owned()))?;
            stream.leftover.drain(..line_end + 2);
            if chunk_len == 0 {
                // Consume optional RFC 9112 chunked trailer section + terminating CRLF so
                // Keep-Alive reuse starts strictly at the next HTTP response boundary.
                while stream.leftover.len() < 2 {
                    if !stream
                        .read_more()
                        .await
                        .map_err(|_| HubError::Http("relay open chunk trailer read failed".to_owned()))?
                    {
                        return Err(HubError::Http("relay open chunked trailer EOF".to_owned()));
                    }
                }
                if stream.leftover.starts_with(b"\r\n") {
                    stream.leftover.drain(..2);
                } else {
                    let trailer_end = loop {
                        if let Some(pos) = find_header_end(&stream.leftover) {
                            break pos;
                        }
                        if stream.leftover.len() >= MAX_CHUNKED_TRAILER_BYTES {
                            return Err(HubError::Http(
                                "relay open chunked trailers too large".to_owned(),
                            ));
                        }
                        if !stream.read_more().await.map_err(|_| {
                            HubError::Http("relay open chunk trailer read failed".to_owned())
                        })? {
                            return Err(HubError::Http(
                                "relay open chunked trailer EOF".to_owned(),
                            ));
                        }
                    };
                    if trailer_end + 4 > MAX_CHUNKED_TRAILER_BYTES {
                        return Err(HubError::Http(
                            "relay open chunked trailers too large".to_owned(),
                        ));
                    }
                    stream.leftover.drain(..trailer_end + 4);
                }
                break;
            }
            let new_total = body
                .len()
                .checked_add(chunk_len)
                .ok_or_else(|| HubError::Http("relay open body too large".to_owned()))?;
            if new_total > max_body_bytes {
                return Err(HubError::Http("relay open body too large".to_owned()));
            }
            let need = chunk_len + 2;
            while stream.leftover.len() < need {
                if !stream
                    .read_more()
                    .await
                    .map_err(|_| HubError::Http("relay open chunk body read failed".to_owned()))?
                {
                    return Err(HubError::Http("relay open truncated chunk".to_owned()));
                }
            }
            if &stream.leftover[chunk_len..need] != b"\r\n" {
                return Err(HubError::Http("malformed chunk terminator".to_owned()));
            }
            body.extend_from_slice(&stream.leftover[..chunk_len]);
            stream.leftover.drain(..need);
        }
        return Ok((body, true));
    }

    if let Some(len) = content_length {
        if len > max_body_bytes {
            return Err(HubError::Http("relay open body too large".to_owned()));
        }
        while stream.leftover.len() < len {
            if !stream
                .read_more()
                .await
                .map_err(|_| HubError::Http("relay open body read failed".to_owned()))?
            {
                return Err(HubError::Http("relay open truncated body".to_owned()));
            }
        }
        let body = stream.leftover[..len].to_vec();
        stream.leftover.drain(..len);
        return Ok((body, true));
    }

    while !stream.eof {
        if stream.leftover.len() > max_body_bytes {
            return Err(HubError::Http("relay open body too large".to_owned()));
        }
        let _ = stream
            .read_more()
            .await
            .map_err(|_| HubError::Http("relay open body read failed".to_owned()))?;
    }
    if stream.leftover.len() > max_body_bytes {
        return Err(HubError::Http("relay open body too large".to_owned()));
    }
    Ok((std::mem::take(&mut stream.leftover), false))
}

/// Fully async, cancel-safe `POST /api/v1/ime/relay/open` client (WSS transport) using
/// `Connection: keep-alive` and returning a [`ReusableRelayTransport`] for same-origin WS Upgrade reuse.
pub async fn open_relay_reusable_async(
    signal_base_url: &str,
    passport: &str,
    target_device_id_uuid: &str,
    timeout: Duration,
) -> Result<PreparedRelayOpen, HubError> {
    open_relay_reusable_with_transport_async(
        signal_base_url,
        passport,
        target_device_id_uuid,
        RelayTransportKind::Wss,
        timeout,
    )
    .await
}

/// Fully async, cancel-safe `POST /api/v1/ime/relay/open` client supporting explicit single-transport
/// selection (`"udp"` or `"wss"`).
pub async fn open_relay_reusable_with_transport_async(
    signal_base_url: &str,
    passport: &str,
    target_device_id_uuid: &str,
    transport: RelayTransportKind,
    timeout: Duration,
) -> Result<PreparedRelayOpen, HubError> {
    let target_bytes = parse_uuid_bytes(target_device_id_uuid.trim())?;
    let origin =
        parse_hub_origin(signal_base_url).map_err(|e| HubError::InvalidUrl(e.to_string()))?;
    let proxy = resolve_http_proxy(&origin.connect_host, origin.port, origin.is_loopback, |k| {
        std::env::var(k).ok()
    })
    .map_err(|e| HubError::Http(e.to_string()))?;
    open_relay_async_inner(
        origin,
        proxy,
        passport,
        &target_bytes,
        transport,
        timeout,
        None,
    )
    .await
}

#[cfg(test)]
pub(crate) async fn open_relay_reusable_async_with_tls_config(
    signal_base_url: &str,
    passport: &str,
    target_device_id_uuid: &str,
    timeout: Duration,
    tls_cfg: Arc<rustls::ClientConfig>,
) -> Result<PreparedRelayOpen, HubError> {
    let target_bytes = parse_uuid_bytes(target_device_id_uuid.trim())?;
    let origin =
        parse_hub_origin(signal_base_url).map_err(|e| HubError::InvalidUrl(e.to_string()))?;
    open_relay_async_inner(
        origin,
        None,
        passport,
        &target_bytes,
        RelayTransportKind::Wss,
        timeout,
        Some(tls_cfg),
    )
    .await
}

/// Fully async, cancel-safe `POST /api/v1/ime/relay/open` client reusing the zero-dependency
/// TCP + HTTP `CONNECT` proxy + `rustls-platform-verifier` TLS transport.
pub async fn open_relay_async(
    signal_base_url: &str,
    passport: &str,
    target_device_id: &[u8; 16],
    timeout: Duration,
) -> Result<RelayOpenResponse, HubError> {
    let target_uuid = format_uuid(target_device_id);
    open_relay_reusable_async(signal_base_url, passport, &target_uuid, timeout)
        .await
        .map(|prepared| prepared.response)
}

async fn open_relay_async_inner(
    origin: ParsedHubOrigin,
    proxy: Option<ProxyConfig>,
    passport: &str,
    target_device_id: &[u8; 16],
    transport: RelayTransportKind,
    timeout: Duration,
    tls_cfg_override: Option<Arc<rustls::ClientConfig>>,
) -> Result<PreparedRelayOpen, HubError> {
    #[derive(Serialize)]
    struct OpenRelayReq {
        target_device_id: String,
        transport: RelayTransportKind,
    }
    let body = serde_json::to_vec(&OpenRelayReq {
        target_device_id: format_uuid(target_device_id),
        transport,
    })
    .map_err(|_| HubError::Decode("failed to encode relay open request".to_owned()))?;
    let clean_passport = Zeroizing::new(passport.trim().to_owned());
    if clean_passport.is_empty()
        || clean_passport
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(HubError::Decode("invalid passport header value".to_owned()));
    }
    let mut req = Zeroizing::new(String::with_capacity(288 + clean_passport.len()));
    let _ = write!(
        req,
        "POST /api/v1/ime/relay/open HTTP/1.1\r\n\
         Host: {}\r\n\
         {}: {}\r\n\
         Content-Type: application/json\r\n\
         Accept: application/json\r\n\
         Authorization: Bearer {}\r\n\
         Content-Length: {}\r\n\
         Connection: keep-alive\r\n\
         \r\n",
        origin.host_header,
        CNIME_PROTO_HTTP_HEADER,
        CNIME_PROTO_HTTP_HEADER_VALUE,
        clean_passport.as_str(),
        body.len(),
    );
    drop(clean_passport);

    tokio::time::timeout(timeout, async move {
        let mut stream = open_relay_transport_with_tls_config(&origin, proxy, tls_cfg_override)
            .await
            .map_err(|e| HubError::Http(e.to_string()))?;
        let mut wire = Zeroizing::new(Vec::with_capacity(req.len() + body.len()));
        wire.extend_from_slice(req.as_bytes());
        wire.extend_from_slice(&body);
        drop(req);
        if !stream
            .queue_bytes(&wire, true)
            .map_err(|e| HubError::Http(e.to_string()))?
        {
            return Err(HubError::Http("relay open request buffer full".to_owned()));
        }
        drop(wire);
        stream
            .flush_all()
            .await
            .map_err(|e| HubError::Http(e.to_string()))?;

        let hdr_end = loop {
            if let Some(pos) = find_header_end(&stream.leftover) {
                break pos;
            }
            if stream.leftover.len() >= MAX_OPEN_RELAY_RESP_HEADER_BYTES {
                return Err(HubError::Http(
                    "relay open response header too large".to_owned(),
                ));
            }
            if !stream
                .read_more()
                .await
                .map_err(|e| HubError::Http(e.to_string()))?
            {
                return Err(HubError::Http(
                    "relay open connection closed before headers".to_owned(),
                ));
            }
        };
        if hdr_end > MAX_OPEN_RELAY_RESP_HEADER_BYTES {
            return Err(HubError::Http(
                "relay open response header too large".to_owned(),
            ));
        }
        let header_bytes = stream.leftover[..hdr_end].to_vec();
        stream.leftover.drain(..hdr_end + 4);
        let is_http11 = header_bytes.starts_with(b"HTTP/1.1 ");
        let (status, headers) = parse_http_headers(&header_bytes, true)
            .map_err(|_| HubError::Http("invalid relay open response headers".to_owned()))?;
        let retry_after_secs = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("Retry-After"))
            .and_then(|(_, v)| parse_retry_after_secs(v));
        let server_sent_connection_close = headers_have_token(&headers, "Connection", "close");
        let (resp_body, exact_body_framing) =
            read_http_body_bounded(&mut stream, &headers, MAX_OPEN_RELAY_RESP_BODY_BYTES).await?;
        if status != 200 {
            return Err(parse_error_status_with_retry_after(
                status,
                &resp_body,
                retry_after_secs,
            ));
        }
        let resp: RelayOpenResponse = serde_json::from_slice(&resp_body)
            .map_err(|_| HubError::Decode("invalid relay open response json".to_owned()))?;
        let response = validate_relay_open_response(resp, transport)?;
        let reusable = if is_http11
            && !server_sent_connection_close
            && exact_body_framing
            && !stream.is_peer_closed()
            && !stream.has_pending_tx()
            && stream.leftover.is_empty()
        {
            Some(ReusableRelayTransport { origin, stream })
        } else {
            drop(stream);
            None
        };
        Ok(PreparedRelayOpen { response, reusable })
    })
    .await
    .map_err(|_| HubError::Http("relay open request timed out".to_owned()))?
}

/// Performs the HTTP/1.1 WebSocket Upgrade exchange on an already-connected `RelayStream`.
async fn upgrade_ws_on_stream(
    mut stream: RelayStream,
    host_header: &str,
    ws_path: &str,
    clean_passport: &str,
) -> Result<RelayStream, (RelayError, bool)> {
    let mut key_bytes = [0_u8; 16];
    aws_rand::fill(&mut key_bytes)
        .map_err(|_| (RelayError::Handshake("rng failure".to_owned()), false))?;
    let ws_key = BASE64_STD.encode(key_bytes);
    let expected_accept = compute_ws_accept(&ws_key);

    let mut req = Zeroizing::new(String::with_capacity(288 + clean_passport.len()));
    let _ = write!(
        req,
        "GET {} HTTP/1.1\r\n\
         Host: {}\r\n\
         {}: {}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {}\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Authorization: Bearer {}\r\n\
         \r\n",
        ws_path,
        host_header,
        CNIME_PROTO_HTTP_HEADER,
        CNIME_PROTO_HTTP_HEADER_VALUE,
        ws_key,
        clean_passport,
    );
    if !stream
        .queue_bytes(req.as_bytes(), true)
        .map_err(|e| (e, false))?
    {
        return Err((
            RelayError::Handshake("upgrade request buffer full".to_owned()),
            false,
        ));
    }
    drop(req);
    stream.flush_all().await.map_err(|e| (e, false))?;

    let mut received_any_bytes = !stream.leftover.is_empty();
    let hdr_end = loop {
        if let Some(pos) = find_header_end(&stream.leftover) {
            break pos;
        }
        if stream.leftover.len() >= MAX_UPGRADE_RESP_BYTES {
            return Err((
                RelayError::Handshake("upgrade response header too large".to_owned()),
                received_any_bytes,
            ));
        }
        match stream.read_more().await {
            Ok(true) => {
                received_any_bytes = true;
            }
            Ok(false) => {
                let err = if !received_any_bytes {
                    RelayError::Io("connection closed before HTTP 101".to_owned())
                } else {
                    RelayError::Handshake("connection closed before HTTP 101".to_owned())
                };
                return Err((err, received_any_bytes));
            }
            Err(e) => return Err((e, received_any_bytes)),
        }
    };
    if hdr_end > MAX_UPGRADE_RESP_BYTES {
        return Err((
            RelayError::Handshake("upgrade response header too large".to_owned()),
            true,
        ));
    }
    let header_bytes = stream.leftover[..hdr_end].to_vec();
    stream.leftover.drain(..hdr_end + 4);
    match validate_upgrade_response(&header_bytes, &expected_accept) {
        Ok(()) => Ok(stream),
        Err(RelayError::HttpStatus { status, .. }) => {
            // Best-effort bounded read of JSON error code & Retry-After (e.g. `426 protocol_version_mismatch`,
            // `426 upgrade_required`, `429 daily_quota_exceeded`, `503 monthly_fuse_tripped`, `401 passport_expired`).
            let mut code = String::new();
            let mut retry_after_secs = None;
            if matches!(status, 401 | 403 | 426 | 429 | 503)
                && let Ok((_, headers)) = parse_http_headers(&header_bytes, true)
            {
                retry_after_secs = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("Retry-After"))
                    .and_then(|(_, v)| parse_retry_after_secs(v));
                if let Ok(Ok((body, _))) = tokio::time::timeout(
                    Duration::from_millis(200),
                    read_http_body_bounded(&mut stream, &headers, MAX_UPGRADE_ERR_BODY_BYTES),
                )
                .await
                    && let HubError::Status { code: parsed, .. } =
                        parse_error_status_with_retry_after(status, &body, retry_after_secs)
                {
                    code = parsed;
                }
            }
            Err((
                RelayError::HttpStatus {
                    status,
                    code,
                    retry_after_secs,
                },
                true,
            ))
        }
        Err(other) => Err((other, true)),
    }
}

/// Shared WebSocket HTTP/1.1 Upgrade helper (ALPN `http/1.1`, no `Origin`, no compression,
/// `Authorization: Bearer <passport>`, parses JSON error `code` on non-101 HTTP responses).
pub(crate) async fn connect_ws_stream(
    origin: ParsedHubOrigin,
    ws_path: String,
    passport: &str,
    proxy: Option<ProxyConfig>,
    connect_timeout: Duration,
) -> Result<RelayStream, RelayError> {
    connect_ws_stream_with_tls_config(origin, ws_path, passport, proxy, connect_timeout, None).await
}

pub(crate) async fn connect_ws_stream_with_tls_config(
    origin: ParsedHubOrigin,
    ws_path: String,
    passport: &str,
    proxy: Option<ProxyConfig>,
    connect_timeout: Duration,
    tls_cfg_override: Option<Arc<rustls::ClientConfig>>,
) -> Result<RelayStream, RelayError> {
    let clean_passport = Zeroizing::new(passport.trim().to_owned());
    if clean_passport.is_empty()
        || clean_passport
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(RelayError::Handshake("invalid passport value".to_owned()));
    }
    tokio::time::timeout(connect_timeout, async move {
        let stream =
            open_relay_transport_with_tls_config(&origin, proxy, tls_cfg_override).await?;
        upgrade_ws_on_stream(stream, &origin.host_header, &ws_path, clean_passport.as_str())
            .await
            .map_err(|(err, _)| err)
    })
    .await
    .map_err(|_| RelayError::Handshake("websocket connect timed out".to_owned()))?
}

/// Minimal RFC 6455 binary WebSocket client built solely on `tokio`, `rustls`,
/// `rustls-platform-verifier`, `aws-lc-rs`, and `base64` with `#![forbid(unsafe_code)]`.
pub struct RelayWsConn {
    stream: RelayStream,
    decoder: FrameDecoder,
    ready: bool,
    last_rx: Instant,
    awaiting_pong: Option<Instant>,
}

impl RelayWsConn {
    pub async fn connect(
        relay_ws_base_url: &str,
        ws_path: &str,
        passport: &str,
    ) -> Result<Self, RelayError> {
        Self::connect_with_timeout(relay_ws_base_url, ws_path, passport, DEFAULT_CONNECT_TIMEOUT)
            .await
    }

    pub async fn connect_with_timeout(
        relay_ws_base_url: &str,
        ws_path: &str,
        passport: &str,
        connect_timeout: Duration,
    ) -> Result<Self, RelayError> {
        let parsed = parse_relay_url(relay_ws_base_url, ws_path)?;
        let proxy = resolve_http_proxy(
            &parsed.origin.connect_host,
            parsed.origin.port,
            parsed.origin.is_loopback,
            |k| std::env::var(k).ok(),
        )?;
        Self::connect_parsed(parsed, passport, proxy, connect_timeout, None).await
    }

    /// Connects to a RelayMap-validated WebSocket target, reusing an idle Keep-Alive transport
    /// from [`open_relay_reusable_async`] when it strictly matches the target origin and has no
    /// leftover bytes or pending writes. Transparently falls back once to dialing a fresh
    /// connection ONLY if the reused stream fails with an IO/EOF error before any HTTP response
    /// bytes are received from the server.
    pub async fn connect_reusing_or_dial(
        reusable: Option<ReusableRelayTransport>,
        relay_ws_base_url: &str,
        ws_path: &str,
        passport: &str,
        connect_timeout: Duration,
    ) -> Result<Self, RelayError> {
        Self::connect_reusing_or_dial_inner(
            reusable,
            relay_ws_base_url,
            ws_path,
            passport,
            connect_timeout,
            None,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn connect_reusing_or_dial_with_tls_config(
        reusable: Option<ReusableRelayTransport>,
        relay_ws_base_url: &str,
        ws_path: &str,
        passport: &str,
        connect_timeout: Duration,
        tls_cfg: Arc<rustls::ClientConfig>,
    ) -> Result<Self, RelayError> {
        Self::connect_reusing_or_dial_inner(
            reusable,
            relay_ws_base_url,
            ws_path,
            passport,
            connect_timeout,
            Some(tls_cfg),
        )
        .await
    }

    async fn connect_reusing_or_dial_inner(
        reusable: Option<ReusableRelayTransport>,
        relay_ws_base_url: &str,
        ws_path: &str,
        passport: &str,
        connect_timeout: Duration,
        tls_cfg_override: Option<Arc<rustls::ClientConfig>>,
    ) -> Result<Self, RelayError> {
        let parsed = parse_relay_url(relay_ws_base_url, ws_path)?;
        let clean_passport = Zeroizing::new(passport.trim().to_owned());
        if clean_passport.is_empty()
            || clean_passport
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(RelayError::Handshake("invalid passport value".to_owned()));
        }
        let deadline = Instant::now() + connect_timeout;
        if let Some(reused) = reusable
            && reused.origin.same_transport_origin(&parsed.origin)
            && reused.stream.leftover.is_empty()
            && !reused.stream.is_peer_closed()
            && !reused.stream.has_pending_tx()
        {
            match tokio::time::timeout(
                connect_timeout,
                upgrade_ws_on_stream(
                    reused.stream,
                    &parsed.origin.host_header,
                    &parsed.ws_path,
                    clean_passport.as_str(),
                ),
            )
            .await
            {
                Ok(Ok(stream)) => {
                    return Ok(Self {
                        stream,
                        decoder: FrameDecoder::default(),
                        ready: false,
                        last_rx: Instant::now(),
                        awaiting_pong: None,
                    });
                }
                Ok(Err((err, false))) if matches!(err, RelayError::Io(_)) => {
                    // Reused stream died before receiving a single HTTP response byte
                    // (e.g. NAT/idle half-close race); transparently dial once within budget.
                }
                Ok(Err((err, _))) => return Err(err),
                Err(_) => {
                    return Err(RelayError::Handshake(
                        "websocket connect timed out".to_owned(),
                    ));
                }
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(RelayError::Handshake(
                "websocket connect timed out".to_owned(),
            ));
        }
        let proxy = if tls_cfg_override.is_some() {
            None
        } else {
            resolve_http_proxy(
                &parsed.origin.connect_host,
                parsed.origin.port,
                parsed.origin.is_loopback,
                |k| std::env::var(k).ok(),
            )?
        };
        Self::connect_parsed(parsed, clean_passport.as_str(), proxy, remaining, tls_cfg_override)
            .await
    }

    #[cfg(test)]
    pub(crate) async fn connect_via_proxy(
        relay_ws_base_url: &str,
        ws_path: &str,
        passport: &str,
        proxy_url: Option<&str>,
        connect_timeout: Duration,
    ) -> Result<Self, RelayError> {
        let parsed = parse_relay_url(relay_ws_base_url, ws_path)?;
        let proxy = proxy_url.map(parse_proxy_url).transpose()?;
        Self::connect_parsed(parsed, passport, proxy, connect_timeout, None).await
    }

    async fn connect_parsed(
        parsed: ParsedRelayUrl,
        passport: &str,
        proxy: Option<ProxyConfig>,
        connect_timeout: Duration,
        tls_cfg_override: Option<Arc<rustls::ClientConfig>>,
    ) -> Result<Self, RelayError> {
        let stream = connect_ws_stream_with_tls_config(
            parsed.origin,
            parsed.ws_path,
            passport,
            proxy,
            connect_timeout,
            tls_cfg_override,
        )
        .await?;
        Ok(Self {
            stream,
            decoder: FrameDecoder::default(),
            ready: false,
            last_rx: Instant::now(),
            awaiting_pong: None,
        })
    }

    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.ready
    }

    /// Waits for the single `Text {"event":"ready"}` control frame from the Hub while answering
    /// any interleaved `Ping` frames. Trailing frames already sitting in `leftover` are preserved.
    pub async fn wait_ready(&mut self, timeout: Duration) -> Result<(), RelayError> {
        if self.ready {
            return Ok(());
        }
        tokio::time::timeout(timeout, async {
            loop {
                match self.next_frame().await? {
                    WsFrame::Text(payload) => {
                        parse_ready_event(&payload)?;
                        self.ready = true;
                        return Ok(());
                    }
                    WsFrame::Ping(payload) => {
                        let pong = encode_client_frame(OP_PONG, &payload)?;
                        let _ = self.stream.queue_bytes(&pong, true)?;
                        self.stream.flush_all().await?;
                    }
                    WsFrame::Pong(_) => {}
                    WsFrame::Close { code, reason } => {
                        let _ = self.send_close_best_effort(code.unwrap_or(1000), b"").await;
                        return Err(RelayError::Closed { code, reason });
                    }
                    WsFrame::Binary(_) => {
                        return Err(RelayError::Protocol(
                            "received binary frame before ready event".to_owned(),
                        ));
                    }
                }
            }
        })
        .await
        .map_err(|_| RelayError::ReadyTimeout)?
    }

    pub async fn send_binary(&mut self, payload: &[u8]) -> Result<(), RelayError> {
        if payload.is_empty() {
            return Ok(());
        }
        let frame = encode_client_frame(OP_BINARY, payload)?;
        if !self.stream.queue_bytes(&frame, false)? {
            return Err(RelayError::Io("relay send buffer saturated".to_owned()));
        }
        self.stream.flush_all().await
    }

    pub async fn recv_binary(&mut self) -> Result<Vec<u8>, RelayError> {
        loop {
            match self.next_frame().await? {
                WsFrame::Binary(payload) => {
                    if payload.is_empty() {
                        continue;
                    }
                    return Ok(payload);
                }
                WsFrame::Ping(payload) => {
                    let pong = encode_client_frame(OP_PONG, &payload)?;
                    let _ = self.stream.queue_bytes(&pong, true)?;
                    self.stream.flush_all().await?;
                }
                WsFrame::Pong(_) => {}
                WsFrame::Text(payload) => {
                    if !self.ready {
                        parse_ready_event(&payload)?;
                        self.ready = true;
                        continue;
                    }
                    return Err(RelayError::Protocol(
                        "unexpected text frame after ready".to_owned(),
                    ));
                }
                WsFrame::Close { code, reason } => {
                    let _ = self.send_close_best_effort(code.unwrap_or(1000), b"").await;
                    return Err(RelayError::Closed { code, reason });
                }
            }
        }
    }

    pub async fn close(&mut self, code: u16, reason: &[u8]) -> Result<(), RelayError> {
        let payload = encode_close_payload(code, reason);
        let frame = encode_client_frame(OP_CLOSE, &payload)?;
        let _ = self.stream.queue_bytes(&frame, true)?;
        let _ = tokio::time::timeout(CLOSE_FLUSH_TIMEOUT, self.stream.flush_all()).await;
        self.stream.best_effort_close_notify().await;
        Ok(())
    }

    async fn send_close_best_effort(&mut self, code: u16, reason: &[u8]) -> Result<(), RelayError> {
        let payload = encode_close_payload(code, reason);
        let frame = encode_client_frame(OP_CLOSE, &payload)?;
        let _ = self.stream.queue_bytes(&frame, true)?;
        let _ = tokio::time::timeout(CLOSE_FLUSH_TIMEOUT, self.stream.flush_all()).await;
        self.stream.best_effort_close_notify().await;
        Ok(())
    }

    async fn next_frame(&mut self) -> Result<WsFrame, RelayError> {
        loop {
            if let Some(frame) = self.decoder.try_decode(&mut self.stream.leftover)? {
                self.last_rx = Instant::now();
                self.awaiting_pong = None;
                return Ok(frame);
            }
            if !self.stream.read_more().await? {
                return Err(RelayError::Closed {
                    code: None,
                    reason: "eof".to_owned(),
                });
            }
        }
    }

    /// Full-duplex cancel-safe bridge pump transferring binary frames between this WebSocket
    /// and a virtual relay slot backed by `sdr_udp_relay::RelaySlotGuard`.
    pub(crate) async fn pump(
        &mut self,
        slot: RelaySlotGuard,
        mut out_rx: mpsc::Receiver<LeasedPacketBuf>,
        mut closed_rx: watch::Receiver<bool>,
        mut sdr_closed_rx: Option<watch::Receiver<bool>>,
        mut cancel_rx: watch::Receiver<bool>,
    ) -> Result<(), RelayError> {
        let ready_deadline = (!self.ready).then(|| Instant::now() + RELAY_READY_TIMEOUT);
        loop {
            let sdr_closed = sdr_closed_rx.as_ref().is_some_and(|rx| *rx.borrow());
            if *cancel_rx.borrow() || *closed_rx.borrow() || sdr_closed {
                let _ = self.send_close_best_effort(1000, b"closed").await;
                return Ok(());
            }

            // Always drain frames already buffered in `leftover` (including those coalesced
            // with HTTP 101) before waiting on socket readiness.
            while let Some(frame) = self.decoder.try_decode(&mut self.stream.leftover)? {
                self.last_rx = Instant::now();
                self.awaiting_pong = None;
                match frame {
                    WsFrame::Binary(payload) => {
                        if !self.ready {
                            let _ = self.send_close_best_effort(1002, b"not-ready").await;
                            return Err(RelayError::Protocol(
                                "received binary frame before ready event".to_owned(),
                            ));
                        }
                        if !payload.is_empty() {
                            let _ = slot.inject_inbound_slice(&payload);
                        }
                    }
                    WsFrame::Ping(payload) => {
                        let pong = encode_client_frame(OP_PONG, &payload)?;
                        let _ = self.stream.queue_bytes(&pong, true)?;
                    }
                    WsFrame::Pong(_) => {}
                    WsFrame::Text(payload) => {
                        if !self.ready {
                            parse_ready_event(&payload)?;
                            self.ready = true;
                        } else {
                            let _ = self.send_close_best_effort(1003, b"unexpected-text").await;
                            return Err(RelayError::Protocol(
                                "unexpected text frame after ready".to_owned(),
                            ));
                        }
                    }
                    WsFrame::Close { code, reason } => {
                        let _ = self.send_close_best_effort(code.unwrap_or(1000), b"").await;
                        return Err(RelayError::Closed { code, reason });
                    }
                }
            }

            if self.stream.eof {
                return Err(RelayError::Closed {
                    code: None,
                    reason: "eof".to_owned(),
                });
            }

            if self.stream.has_pending_tx() {
                self.stream.try_flush_tx()?;
            }

            let can_read_tcp = !self.stream.eof && self.stream.leftover.len() < MAX_BUFFERED_RX_BYTES;
            let need_write = self.stream.has_pending_tx();
            let can_take_outbound = self.ready && self.stream.can_queue_datagram(MAX_RELAY_DATAGRAM_BYTES + 8);
            let timer_deadline = if !self.ready {
                ready_deadline.unwrap_or_else(|| Instant::now() + RELAY_READY_TIMEOUT)
            } else if let Some(sent_at) = self.awaiting_pong {
                sent_at + RELAY_PONG_TIMEOUT
            } else {
                self.last_rx + RELAY_IDLE_PING_INTERVAL
            };

            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        let _ = self.send_close_best_effort(1000, b"cancelled").await;
                        return Ok(());
                    }
                }
                _ = closed_rx.changed() => {
                    if *closed_rx.borrow() {
                        let _ = self.send_close_best_effort(1000, b"slot-closed").await;
                        return Ok(());
                    }
                }
                _ = async {
                    match sdr_closed_rx.as_mut() {
                        Some(rx) => { let _ = rx.changed().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    if sdr_closed_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
                        let _ = self.send_close_best_effort(1000, b"slot-closed").await;
                        return Ok(());
                    }
                }
                maybe_pkt = out_rx.recv(), if can_take_outbound => {
                    let sdr_closed = sdr_closed_rx.as_ref().is_some_and(|rx| *rx.borrow());
                    if *cancel_rx.borrow() || *closed_rx.borrow() || sdr_closed {
                        let _ = self.send_close_best_effort(1000, b"closed").await;
                        return Ok(());
                    }
                    match maybe_pkt {
                        Some(pkt) => {
                            let slice = pkt.as_slice();
                            if slice.is_empty() {
                                continue;
                            }
                            if slice.len() > MAX_RELAY_DATAGRAM_BYTES {
                                continue;
                            }
                            let frame = encode_client_frame(OP_BINARY, slice)?;
                            let _ = self.stream.queue_bytes(&frame, false)?;
                            let _ = self.stream.try_flush_tx();
                        }
                        None => {
                            let _ = self.send_close_best_effort(1000, b"slot-dropped").await;
                            return Ok(());
                        }
                    }
                }
                res = self.stream.tcp.readable(), if can_read_tcp => {
                    res.map_err(|e| RelayError::Io(format!("TCP wait readable failed: {}", e.kind())))?;
                    self.stream.try_read_into_leftover()?;
                }
                res = self.stream.tcp.writable(), if need_write => {
                    res.map_err(|e| RelayError::Io(format!("TCP wait writable failed: {}", e.kind())))?;
                    self.stream.try_flush_tx()?;
                }
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(timer_deadline)) => {
                    if !self.ready {
                        let _ = self.send_close_best_effort(1001, b"ready-timeout").await;
                        return Err(RelayError::ReadyTimeout);
                    }
                    if self.awaiting_pong.is_some() {
                        let _ = self.send_close_best_effort(1001, b"pong-timeout").await;
                        return Err(RelayError::PongTimeout);
                    }
                    let ping = encode_client_frame(OP_PING, &[])?;
                    let _ = self.stream.queue_bytes(&ping, true)?;
                    self.awaiting_pong = Some(Instant::now());
                    let _ = self.stream.try_flush_tx();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    const TEST_SESSION_ID: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdef0123456789_";
    const TEST_PASSPORT: &str = "v2.rk2026.eyJ2IjoyLCJwdiI6Miwia2lkIjoicmsyMDI2IiwicGsiOiJBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBIiwidWUiOjEsImV4cCI6MTk5OTk5OTk5OX0.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn test_ws_path() -> String {
        format!("/api/v1/ime/relay?session={TEST_SESSION_ID}")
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

    fn extract_ws_key(req: &str) -> String {
        req.lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("Sec-WebSocket-Key")
                    .then(|| v.trim().to_owned())
            })
            .unwrap()
    }

    fn server_frame(opcode: u8, payload: &[u8], masked: bool) -> Vec<u8> {
        let mut out = Vec::new();
        out.push(0x80 | opcode);
        let mask_bit = if masked { 0x80 } else { 0x00 };
        if payload.len() <= 125 {
            out.push(mask_bit | payload.len() as u8);
        } else {
            out.push(mask_bit | 126);
            out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        if masked {
            let mask = [1_u8, 2, 3, 4];
            out.extend_from_slice(&mask);
            for (i, &b) in payload.iter().enumerate() {
                out.push(b ^ mask[i & 3]);
            }
        } else {
            out.extend_from_slice(payload);
        }
        out
    }

    async fn read_masked_client_frame(stream: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut hdr = [0_u8; 2];
        stream.read_exact(&mut hdr).await.unwrap();
        assert_eq!(hdr[0] & 0x70, 0, "RSV bits must be zero");
        assert_eq!(hdr[0] & 0x80, 0x80, "client frame must have FIN=1");
        assert_eq!(hdr[1] & 0x80, 0x80, "client frame MUST be masked");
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
    async fn coalesced_101_ready_binary_ping_pong_and_client_mask() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let ws_path = test_ws_path();

        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let req = read_http_req(&mut s).await;
            assert!(!req.to_ascii_lowercase().contains("\r\norigin:"));
            let accept = compute_ws_accept(&extract_ws_key(&req));
            // Coalesce HTTP 101 + ready Text + Ping + Binary in ONE write!
            let mut combined = format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .into_bytes();
            combined.extend_from_slice(&server_frame(OP_TEXT, br#"{"event":"ready"}"#, false));
            combined.extend_from_slice(&server_frame(OP_PING, b"hi", false));
            combined.extend_from_slice(&server_frame(OP_BINARY, b"quic-pkt-1", false));
            s.write_all(&combined).await.unwrap();

            let (op, pong) = read_masked_client_frame(&mut s).await;
            assert_eq!(op, OP_PONG);
            assert_eq!(pong, b"hi");

            let (op, data) = read_masked_client_frame(&mut s).await;
            assert_eq!(op, OP_BINARY);
            assert_eq!(data, b"cli-pkt-1");

            s.write_all(&server_frame(OP_CLOSE, &1000_u16.to_be_bytes(), false))
                .await
                .unwrap();
        });

        let mut ws = RelayWsConn::connect(&base_url, &ws_path, TEST_PASSPORT)
            .await
            .expect("connect ok");
        ws.wait_ready(Duration::from_secs(2))
            .await
            .expect("coalesced ready");
        assert!(ws.is_ready());
        let pkt = ws.recv_binary().await.expect("coalesced binary after ping");
        assert_eq!(pkt, b"quic-pkt-1");
        ws.send_binary(b"cli-pkt-1").await.expect("send binary");
        let close_err = ws.recv_binary().await.unwrap_err();
        assert!(matches!(close_err, RelayError::Closed { code: Some(1000), .. }));
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_masked_server_oversize_fragmented_unknown_redirect_and_cleartext() {
        // Non-loopback cleartext rejected and URL redacted.
        let err = RelayWsConn::connect("http://relay-jp1.socie.link", &test_ws_path(), TEST_PASSPORT)
            .await
            .err()
            .unwrap();
        let err_str = format!("{err} {err:?}");
        assert!(!err_str.contains(TEST_SESSION_ID));
        assert!(!err_str.contains(TEST_PASSPORT));

        // Reject client sending > MAX_RELAY_DATAGRAM_BYTES.
        assert!(matches!(
            encode_client_frame(OP_BINARY, &vec![0_u8; MAX_RELAY_DATAGRAM_BYTES + 1]),
            Err(RelayError::FrameTooLarge { .. })
        ));

        // Frame decoder rejections.
        assert!(try_decode_frame(&mut server_frame(OP_BINARY, b"abc", true)).is_err());
        assert!(try_decode_frame(&mut vec![OP_PING, 1, b'x']).is_err()); // FIN=0 control frame
        assert!(try_decode_frame(&mut vec![0x80 | OP_CONT, 1, b'x']).is_err()); // orphan continuation
        assert!(try_decode_frame(&mut vec![0x90 | OP_BINARY, 0]).is_err()); // RSV1 set
        assert!(try_decode_frame(&mut vec![0x80 | 0x05, 0]).is_err()); // unknown opcode
        assert!(matches!(
            try_decode_frame(&mut server_frame(
                OP_BINARY,
                &vec![0_u8; MAX_RELAY_DATAGRAM_BYTES + 1],
                false
            )),
            Err(RelayError::FrameTooLarge { .. })
        ));

        // 302 redirect must NOT be followed and must NOT leak token/session.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let _ = read_http_req(&mut s).await;
            let resp = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/evil\r\nContent-Length: 0\r\n\r\n";
            s.write_all(resp.as_bytes()).await.unwrap();
        });
        let err = RelayWsConn::connect(&base_url, &test_ws_path(), TEST_PASSPORT)
            .await
            .err()
            .unwrap();
        assert_eq!(
            err,
            RelayError::HttpStatus {
                status: 302,
                code: String::new(),
                retry_after_secs: None,
            }
        );
        let rendered = format!("{err} {err:?}");
        assert!(!rendered.contains(TEST_SESSION_ID));
        assert!(!rendered.contains(TEST_PASSPORT));
        assert!(!rendered.contains("Authorization"));
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_connect_omits_bearer_and_preserves_leftover_and_no_proxy_works() {
        let env = |k: &str| match k {
            "HTTPS_PROXY" => Some("http://user:p%40ss@127.0.0.1:8888".to_owned()),
            "NO_PROXY" => Some("localhost,.internal.local,10.0.0.1:8443".to_owned()),
            _ => None,
        };
        assert!(resolve_http_proxy("127.0.0.1", 443, true, env).unwrap().is_none());
        assert!(resolve_http_proxy("api.internal.local", 443, false, env).unwrap().is_none());
        assert!(resolve_http_proxy("10.0.0.1", 8443, false, env).unwrap().is_none());
        assert!(resolve_http_proxy("10.0.0.1", 443, false, env).unwrap().is_some());
        let p = resolve_http_proxy("imehub.socie.link", 443, false, env)
            .unwrap()
            .unwrap();
        assert!(!format!("{p:?}").contains("p@ss"));
        assert!(format!("{p:?}").contains("<redacted>"));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let req = read_http_req(&mut s).await;
            assert!(req.starts_with("CONNECT imehub.socie.link:443 HTTP/1.1\r\n"));
            assert!(!req.to_ascii_lowercase().contains("\r\nauthorization:"));
            assert!(req.contains("Proxy-Authorization: Basic "));
            s.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\ntail-bytes")
                .await
                .unwrap();
        });
        let mut cli = TcpStream::connect(addr).await.unwrap();
        let tail = perform_http_connect(&mut cli, "imehub.socie.link:443", &p)
            .await
            .unwrap();
        assert_eq!(tail, b"tail-bytes");
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn server_rejects_text_after_ready_and_redacts_close_reason() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let req = read_http_req(&mut s).await;
            let accept = compute_ws_accept(&extract_ws_key(&req));
            let mut resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .into_bytes();
            resp.extend_from_slice(&server_frame(OP_TEXT, br#"{"event":"ready"}"#, false));
            resp.extend_from_slice(&server_frame(OP_TEXT, br#"{"event":"ready"}"#, false));
            s.write_all(&resp).await.unwrap();
        });
        let mut ws = RelayWsConn::connect(&base_url, &test_ws_path(), TEST_PASSPORT)
            .await
            .unwrap();
        ws.wait_ready(Duration::from_secs(2)).await.unwrap();
        assert!(matches!(
            ws.recv_binary().await,
            Err(RelayError::Protocol(_))
        ));
        srv.await.unwrap();
    }

    #[tokio::test]
    async fn separate_ready_accept_mismatch_and_connect_via_proxy_end_to_end() {
        // 1. Wrong Sec-WebSocket-Accept rejected.
        let bad_accept_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bad_url = format!("http://{}", bad_accept_listener.local_addr().unwrap());
        let bad_srv = tokio::spawn(async move {
            let (mut s, _) = bad_accept_listener.accept().await.unwrap();
            let _ = read_http_req(&mut s).await;
            s.write_all(
                b"HTTP/1.1 101 Switching Protocols\r\n\
                  Upgrade: websocket\r\n\
                  Connection: Upgrade\r\n\
                  Sec-WebSocket-Accept: wrong==\r\n\r\n",
            )
            .await
            .unwrap();
        });
        assert!(matches!(
            RelayWsConn::connect(&bad_url, &test_ws_path(), TEST_PASSPORT).await,
            Err(RelayError::Handshake(_))
        ));
        bad_srv.await.unwrap();

        // 2. End-to-end tunnel through mock HTTP CONNECT proxy forwarding to loopback WS server
        //    with separate `ready` frame and NO Bearer header in CONNECT.
        let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_base_url = format!("ws://{ws_addr}");
        let ws_srv = tokio::spawn(async move {
            let (mut s, _) = ws_listener.accept().await.unwrap();
            let req = read_http_req(&mut s).await;
            assert!(req.contains(&format!("Bearer {TEST_PASSPORT}")));
            let accept = compute_ws_accept(&extract_ws_key(&req));
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\r\n"
            );
            s.write_all(resp.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
            s.write_all(&server_frame(OP_TEXT, br#"{"event":"ready"}"#, false))
                .await
                .unwrap();
            let (op, data) = read_masked_client_frame(&mut s).await;
            assert_eq!(op, OP_BINARY);
            assert_eq!(data, b"through-proxy");
            s.write_all(&server_frame(OP_BINARY, b"proxy-reply", false))
                .await
                .unwrap();
        });

        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_url = format!("http://u:s%3Ap@{}/", proxy_listener.local_addr().unwrap());
        let proxy_srv = tokio::spawn(async move {
            let (mut client, _) = proxy_listener.accept().await.unwrap();
            let req = read_http_req(&mut client).await;
            assert!(req.starts_with(&format!("CONNECT {ws_addr} HTTP/1.1\r\n")));
            assert!(!req.to_ascii_lowercase().contains("\r\nauthorization:"));
            assert!(req.contains("Proxy-Authorization: Basic "));
            let mut upstream = TcpStream::connect(ws_addr).await.unwrap();
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        });

        let mut ws = RelayWsConn::connect_via_proxy(
            &ws_base_url,
            &test_ws_path(),
            TEST_PASSPORT,
            Some(&proxy_url),
            Duration::from_secs(3),
        )
        .await
        .expect("connect via proxy");
        ws.wait_ready(Duration::from_secs(2)).await.expect("ready");
        ws.send_binary(b"through-proxy").await.unwrap();
        assert_eq!(ws.recv_binary().await.unwrap(), b"proxy-reply");
        drop(ws);
        ws_srv.await.unwrap();
        proxy_srv.await.unwrap();

        // 3. NO_PROXY IPv6 & wildcard & proxy non-200 rejection.
        let env_v6 = |k: &str| match k {
            "HTTPS_PROXY" => Some("http://127.0.0.1:9999".to_owned()),
            "NO_PROXY" => Some("[::1]:443".to_owned()),
            _ => None,
        };
        assert!(resolve_http_proxy("::1", 443, false, env_v6).unwrap().is_none());
        assert!(resolve_http_proxy("::1", 8443, false, env_v6).unwrap().is_some());
        assert!(resolve_http_proxy("example.com", 443, false, |k| {
            (k == "NO_PROXY").then(|| "*".to_owned())
        })
        .unwrap()
        .is_none());

        // 4. Close frame reason strips control/BiDi characters.
        let mut close_payload = 1008_u16.to_be_bytes().to_vec();
        close_payload.extend_from_slice("bad\u{202E}\x07token".as_bytes());
        let mut raw_close = server_frame(OP_CLOSE, &close_payload, false);
        assert_eq!(
            try_decode_frame(&mut raw_close).unwrap(),
            Some(WsFrame::Close {
                code: Some(1008),
                reason: "badtoken".to_owned(),
            })
        );
    }

    fn server_raw_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.push((if fin { 0x80 } else { 0x00 }) | (opcode & 0x0F));
        if payload.len() <= 125 {
            out.push(payload.len() as u8);
        } else {
            out.push(126);
            out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        }
        out.extend_from_slice(payload);
        out
    }

    #[tokio::test]
    async fn reassembles_fragmented_ready_and_binary_with_interleaved_ping_and_rejects_bad_fragments() {
        // 1. Live WS stream with fragmented Text ready + fragmented Binary + interleaved Ping.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let req = read_http_req(&mut s).await;
            let accept = compute_ws_accept(&extract_ws_key(&req));
            let mut resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\n\
                 Upgrade: websocket\r\n\
                 Connection: Upgrade\r\n\
                 Sec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .into_bytes();
            resp.extend_from_slice(&server_raw_frame(false, OP_TEXT, br#"{"event":"#));
            resp.extend_from_slice(&server_raw_frame(true, OP_CONT, br#""ready"}"#));
            resp.extend_from_slice(&server_raw_frame(false, OP_BINARY, b"hello-"));
            resp.extend_from_slice(&server_raw_frame(true, OP_PING, b"p1"));
            resp.extend_from_slice(&server_raw_frame(true, OP_CONT, b"world"));
            s.write_all(&resp).await.unwrap();

            let (op, pong) = read_masked_client_frame(&mut s).await;
            assert_eq!(op, OP_PONG);
            assert_eq!(pong, b"p1");
        });

        let mut ws = RelayWsConn::connect(&base_url, &test_ws_path(), TEST_PASSPORT)
            .await
            .unwrap();
        ws.wait_ready(Duration::from_secs(2)).await.unwrap();
        assert_eq!(ws.recv_binary().await.unwrap(), b"hello-world");
        srv.await.unwrap();

        // 2. Orphan OP_CONT rejected.
        let mut dec = FrameDecoder::default();
        assert!(dec.try_decode(&mut server_raw_frame(true, OP_CONT, b"x")).is_err());

        // 3. New start frame while fragmented message is in progress rejected.
        let mut dec = FrameDecoder::default();
        let mut buf = server_raw_frame(false, OP_BINARY, b"part1");
        assert_eq!(dec.try_decode(&mut buf).unwrap(), None);
        let mut bad_start = server_raw_frame(true, OP_BINARY, b"nested");
        assert!(matches!(dec.try_decode(&mut bad_start), Err(RelayError::Protocol(_))));

        // 4. Control frame with FIN=0 rejected.
        let mut dec = FrameDecoder::default();
        assert!(matches!(
            dec.try_decode(&mut server_raw_frame(false, OP_PING, b"x")),
            Err(RelayError::Protocol(_))
        ));

        // 5. Fragmented Binary exceeding 2048B returns FrameTooLarge.
        let mut dec = FrameDecoder::default();
        let mut buf = server_raw_frame(false, OP_BINARY, &vec![0x11; 1500]);
        buf.extend_from_slice(&server_raw_frame(true, OP_CONT, &vec![0x22; 600]));
        assert!(matches!(
            dec.try_decode(&mut buf),
            Err(RelayError::FrameTooLarge { len: 2100, max: MAX_RELAY_DATAGRAM_BYTES })
        ));

        // 6. Fragmented Text exceeding 256B returns FrameTooLarge.
        let mut dec = FrameDecoder::default();
        let mut buf = server_raw_frame(false, OP_TEXT, &[b'a'; 200]);
        buf.extend_from_slice(&server_raw_frame(true, OP_CONT, &[b'b'; 60]));
        assert!(matches!(
            dec.try_decode(&mut buf),
            Err(RelayError::FrameTooLarge { len: 260, max: MAX_READY_TEXT_BYTES })
        ));
    }

    #[test]
    fn rejects_64bit_length_overflow_extensions_and_malformed_http_headers() {
        // 1. 64-bit length frames: MSB=1, < 65536, valid 65536, and i64::MAX.
        for raw_len in [1_u64 << 63, 125_u64, 65_535_u64, 65_536_u64, i64::MAX as u64] {
            let mut f = vec![0x80 | OP_BINARY, 127];
            f.extend_from_slice(&raw_len.to_be_bytes());
            assert!(try_decode_frame(&mut f).is_err(), "raw_len={raw_len} must be rejected");
        }

        // 2. Sec-WebSocket-Extensions rejected.
        let accept = compute_ws_accept("dGhlIHNhbXBsZSBub25jZQ==");
        let with_ext = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}\r\n\
             Sec-WebSocket-Extensions: permessage-deflate"
        );
        assert!(matches!(
            validate_upgrade_response(with_ext.as_bytes(), &accept),
            Err(RelayError::Handshake(_))
        ));

        // 3. Bare CR/LF inside header line rejected.
        let bare_lf = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\nConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}"
        );
        assert!(validate_upgrade_response(bare_lf.as_bytes(), &accept).is_err());

        let bare_cr = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade: websocket\rConnection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}"
        );
        assert!(validate_upgrade_response(bare_cr.as_bytes(), &accept).is_err());

        // 4. Header name with whitespace before colon rejected.
        let bad_name = format!(
            "HTTP/1.1 101 Switching Protocols\r\n\
             Upgrade : websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Accept: {accept}"
        );
        assert!(validate_upgrade_response(bad_name.as_bytes(), &accept).is_err());

        // 5. Cached rustls ClientConfig returns the same Arc instance and forces ALPN http/1.1.
        let c1 = build_tls_config().unwrap();
        let c2 = build_tls_config().unwrap();
        assert!(Arc::ptr_eq(&c1, &c2));
        assert_eq!(c1.alpn_protocols, vec![b"http/1.1".to_vec()]);

        // 6. Error classification for 4002/4003/1008 and HTTP 401 codes.
        assert_eq!(
            RelayError::Closed {
                code: Some(WS_CLOSE_PASSPORT_EXPIRED),
                reason: "passport_expired".to_owned(),
            }
            .auth_reject_kind(),
            Some(AuthRejectKind::PassportExpired)
        );
        assert_eq!(
            RelayError::Closed {
                code: Some(WS_CLOSE_PASSPORT_SUPERSEDED),
                reason: "passport_superseded".to_owned(),
            }
            .auth_reject_kind(),
            Some(AuthRejectKind::PassportSuperseded)
        );
        assert_eq!(
            RelayError::Closed {
                code: Some(WS_CLOSE_POLICY_VIOLATION),
                reason: "auth_revoked".to_owned(),
            }
            .auth_reject_kind(),
            Some(AuthRejectKind::AuthRevoked)
        );
        assert!(RelayError::Closed {
            code: Some(WS_CLOSE_SUPERSEDED),
            reason: "superseded".to_owned(),
        }
        .is_ws_superseded());
    }

    async fn read_http_req_and_body(stream: &mut TcpStream) -> (String, Vec<u8>) {
        let mut buf = Vec::new();
        let mut tmp = [0_u8; 1024];
        let hdr_end = loop {
            if let Some(pos) = find_header_end(&buf) {
                break pos;
            }
            let n = stream.read(&mut tmp).await.unwrap();
            assert!(n > 0);
            buf.extend_from_slice(&tmp[..n]);
        };
        let hdr_text = String::from_utf8(buf[..hdr_end].to_vec()).unwrap();
        let mut body = buf[hdr_end + 4..].to_vec();
        let cl: usize = hdr_text
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("Content-Length")
                    .then(|| v.trim().parse().ok())?
            })
            .unwrap_or(0);
        while body.len() < cl {
            let n = stream.read(&mut tmp).await.unwrap();
            assert!(n > 0);
            body.extend_from_slice(&tmp[..n]);
        }
        body.truncate(cl);
        (hdr_text, body)
    }

    #[tokio::test]
    async fn open_relay_async_handles_status_chunked_limits_and_drop_cancellation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let target_id = [0x44_u8; 16];
        let target_uuid = format_uuid(&target_id);
        let expected_bearer = format!("Bearer {TEST_PASSPORT}");

        let ok_json = serde_json::json!({
            "protocol_version": 2,
            "transport": "wss",
            "session_id": TEST_SESSION_ID,
            "relay_id": "jp-osaka-1",
            "ws_path": format!("/api/v1/ime/relay?session={TEST_SESSION_ID}"),
            "expires_at": "2026-12-22T04:00:00Z",
            "max_frame_bytes": 2048,
            "pair_timeout_s": 10,
            "idle_timeout_s": 60,
            "max_lifetime_s": 1800
        })
        .to_string();
        let bad_low_json = serde_json::json!({
            "protocol_version": 2,
            "transport": "wss",
            "session_id": TEST_SESSION_ID,
            "relay_id": "jp-osaka-1",
            "ws_path": format!("/api/v1/ime/relay?session={TEST_SESSION_ID}"),
            "max_frame_bytes": 1000,
            "pair_timeout_s": 10,
            "idle_timeout_s": 60,
            "max_lifetime_s": 1800
        })
        .to_string();
        let bad_high_json = serde_json::json!({
            "protocol_version": 2,
            "transport": "wss",
            "session_id": TEST_SESSION_ID,
            "relay_id": "jp-osaka-1",
            "ws_path": format!("/api/v1/ime/relay?session={TEST_SESSION_ID}"),
            "max_frame_bytes": 70000,
            "pair_timeout_s": 10,
            "idle_timeout_s": 60,
            "max_lifetime_s": 1800
        })
        .to_string();

        let ok_json_srv = ok_json.clone();
        let expected_bearer_srv = expected_bearer.clone();
        let target_uuid_srv = target_uuid.clone();
        let (cancelled_eof_tx, cancelled_eof_rx) = tokio::sync::oneshot::channel::<bool>();
        let mut cancelled_eof_tx = Some(cancelled_eof_tx);

        let srv = tokio::spawn(async move {
            for idx in 0..8 {
                let (mut s, _) = listener.accept().await.unwrap();
                let (req, body) = read_http_req_and_body(&mut s).await;
                assert!(req.starts_with("POST /api/v1/ime/relay/open HTTP/1.1"));
                assert!(req.contains(&expected_bearer_srv));
                if !body.is_empty() {
                    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(v["target_device_id"].as_str(), Some(target_uuid_srv.as_str()));
                }
                match idx {
                    0 => {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            ok_json_srv.len(),
                            ok_json_srv
                        );
                        s.write_all(resp.as_bytes()).await.unwrap();
                    }
                    1 => {
                        let half = ok_json_srv.len() / 2;
                        let p1 = &ok_json_srv[..half];
                        let p2 = &ok_json_srv[half..];
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{p1}\r\n{:x}\r\n{p2}\r\n0\r\n\r\n",
                            p1.len(),
                            p2.len()
                        );
                        s.write_all(resp.as_bytes()).await.unwrap();
                    }
                    2 => {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            bad_low_json.len(),
                            bad_low_json
                        );
                        s.write_all(resp.as_bytes()).await.unwrap();
                    }
                    3 => {
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            bad_high_json.len(),
                            bad_high_json
                        );
                        s.write_all(resp.as_bytes()).await.unwrap();
                    }
                    4 => {
                        let err_body = r#"{"error":{"code":"unauthorized","message":"invalid token"}}"#;
                        let resp = format!(
                            "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err_body}",
                            err_body.len()
                        );
                        s.write_all(resp.as_bytes()).await.unwrap();
                    }
                    5 => {
                        let err_body = r#"{"error":"target_not_compute"}"#;
                        let resp = format!(
                            "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{err_body}",
                            err_body.len()
                        );
                        s.write_all(resp.as_bytes()).await.unwrap();
                    }
                    6 => {
                        let resp = "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/evil\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        s.write_all(resp.as_bytes()).await.unwrap();
                    }
                    _ => {
                        // Hold connection open without responding; verify drop cancels socket immediately.
                        let mut sink = [0_u8; 64];
                        let read_res =
                            tokio::time::timeout(Duration::from_millis(500), s.read(&mut sink))
                                .await;
                        let closed_promptly = matches!(read_res, Ok(Ok(0)) | Ok(Err(_)));
                        if let Some(tx) = cancelled_eof_tx.take() {
                            let _ = tx.send(closed_promptly);
                        }
                    }
                }
            }
        });

        let r1 = open_relay_async(&base_url, TEST_PASSPORT, &target_id, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(r1.session_id, TEST_SESSION_ID);
        assert_eq!(r1.relay_id, "jp-osaka-1");
        assert!(!format!("{r1:?}").contains(TEST_SESSION_ID));

        let r2 = open_relay_async(&base_url, TEST_PASSPORT, &target_id, Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(r2.max_frame_bytes, 2048);

        assert!(open_relay_async(&base_url, TEST_PASSPORT, &target_id, Duration::from_secs(2)).await.is_err());
        assert!(open_relay_async(&base_url, TEST_PASSPORT, &target_id, Duration::from_secs(2)).await.is_err());

        let err_401 = open_relay_async(&base_url, TEST_PASSPORT, &target_id, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(err_401.is_unauthorized());

        let err_403 = open_relay_async(&base_url, TEST_PASSPORT, &target_id, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(!err_403.is_unauthorized());

        let err_302 = open_relay_async(&base_url, TEST_PASSPORT, &target_id, Duration::from_secs(2))
            .await
            .unwrap_err();
        assert!(!err_302.is_unauthorized());
        assert!(matches!(err_302, HubError::Status { status: 302, .. }));
        let err_302_str = format!("{err_302} {err_302:?}");
        assert!(!err_302_str.contains(TEST_PASSPORT));

        // Cancel in-flight request via drop.
        let fut = open_relay_async(&base_url, TEST_PASSPORT, &target_id, Duration::from_secs(5));
        tokio::select! {
            _ = fut => panic!("expected cancellation before server replied"),
            _ = tokio::time::sleep(Duration::from_millis(30)) => {}
        }
        let closed_promptly = tokio::time::timeout(Duration::from_millis(500), cancelled_eof_rx)
            .await
            .expect("dropping open_relay_async must close socket immediately")
            .unwrap();
        assert!(closed_promptly, "server must observe EOF/RST when future is dropped");

        srv.await.unwrap();
    }

    fn test_ok_relay_open_json() -> String {
        serde_json::json!({
            "protocol_version": 2,
            "transport": "wss",
            "session_id": TEST_SESSION_ID,
            "relay_id": "jp-osaka-1",
            "ws_path": format!("/api/v1/ime/relay?session={TEST_SESSION_ID}"),
            "expires_at": "2026-12-22T04:00:00Z",
            "max_frame_bytes": 2048,
            "pair_timeout_s": 10,
            "idle_timeout_s": 60,
            "max_lifetime_s": 1800
        })
        .to_string()
    }

    #[derive(Debug)]
    struct AuditedClientHello {
        cipher_suites: Vec<u16>,
        supported_versions: Option<Vec<u16>>,
    }

    fn parse_client_hello_wire(handshake_msg: &[u8]) -> AuditedClientHello {
        assert!(handshake_msg.len() >= 4, "handshake header truncated");
        assert_eq!(handshake_msg[0], 0x01, "expected ClientHello (0x01)");
        let body_len = ((handshake_msg[1] as usize) << 16)
            | ((handshake_msg[2] as usize) << 8)
            | (handshake_msg[3] as usize);
        let body = &handshake_msg[4..4 + body_len];
        let mut off = 2 + 32; // legacy_version + random
        let sid_len = body[off] as usize;
        off += 1 + sid_len;
        let cs_len = u16::from_be_bytes([body[off], body[off + 1]]) as usize;
        off += 2;
        assert!(cs_len >= 2 && cs_len % 2 == 0, "invalid cipher_suites len");
        let mut cipher_suites = Vec::with_capacity(cs_len / 2);
        for chunk in body[off..off + cs_len].chunks_exact(2) {
            cipher_suites.push(u16::from_be_bytes([chunk[0], chunk[1]]));
        }
        off += cs_len;
        let comp_len = body[off] as usize;
        off += 1 + comp_len;
        let mut supported_versions = None;
        if off + 2 <= body.len() {
            let ext_total = u16::from_be_bytes([body[off], body[off + 1]]) as usize;
            off += 2;
            let ext_end = off + ext_total;
            while off + 4 <= ext_end {
                let ext_type = u16::from_be_bytes([body[off], body[off + 1]]);
                let ext_len = u16::from_be_bytes([body[off + 2], body[off + 3]]) as usize;
                off += 4;
                let ext_data = &body[off..off + ext_len];
                if ext_type == 0x002b {
                    let vlen = ext_data[0] as usize;
                    assert!(vlen >= 2 && vlen % 2 == 0);
                    let mut versions = Vec::with_capacity(vlen / 2);
                    for vc in ext_data[1..1 + vlen].chunks_exact(2) {
                        versions.push(u16::from_be_bytes([vc[0], vc[1]]));
                    }
                    supported_versions = Some(versions);
                }
                off += ext_len;
            }
        }
        AuditedClientHello {
            cipher_suites,
            supported_versions,
        }
    }

    async fn read_tls_client_hello_handshake(stream: &mut TcpStream) -> Vec<u8> {
        let mut handshake = Vec::new();
        loop {
            let mut rec_hdr = [0_u8; 5];
            stream.read_exact(&mut rec_hdr).await.unwrap();
            assert_eq!(rec_hdr[0], 0x16, "expected TLS Handshake record (0x16)");
            let rec_len = u16::from_be_bytes([rec_hdr[3], rec_hdr[4]]) as usize;
            let mut rec_body = vec![0_u8; rec_len];
            stream.read_exact(&mut rec_body).await.unwrap();
            handshake.extend_from_slice(&rec_body);
            if handshake.len() >= 4 {
                let hs_len = ((handshake[1] as usize) << 16)
                    | ((handshake[2] as usize) << 8)
                    | (handshake[3] as usize);
                if handshake.len() >= 4 + hs_len {
                    return handshake;
                }
            }
        }
    }

    fn build_rfc5246_tls12_server_hello() -> Vec<u8> {
        // Minimal valid RFC 5246 TLS 1.2 ServerHello (no supported_versions extension,
        // legacy_version = 0x0303, cipher_suite = TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256).
        let mut sh = Vec::new();
        sh.extend_from_slice(&[0x03, 0x03]); // TLS 1.2
        sh.extend_from_slice(&[0x42_u8; 32]); // Random (non-downgrade-sentinel)
        sh.push(0x00); // session_id length = 0
        sh.extend_from_slice(&[0xc0, 0x2b]); // TLS 1.2 cipher suite
        sh.push(0x00); // compression = null
        let sh_len = sh.len();
        let mut hs = Vec::with_capacity(4 + sh_len);
        hs.push(0x02); // HandshakeType::ServerHello
        hs.push(((sh_len >> 16) & 0xFF) as u8);
        hs.push(((sh_len >> 8) & 0xFF) as u8);
        hs.push((sh_len & 0xFF) as u8);
        hs.extend_from_slice(&sh);
        let hs_len = hs.len();
        let mut rec = Vec::with_capacity(5 + hs_len);
        rec.extend_from_slice(&[0x16, 0x03, 0x03]); // TLS 1.2 record header
        rec.extend_from_slice(&(hs_len as u16).to_be_bytes());
        rec.extend_from_slice(&hs);
        rec
    }

    fn assert_client_hello_is_strictly_tls13(label: &str, audited: &AuditedClientHello) {
        assert!(
            !audited.cipher_suites.is_empty(),
            "{label}: ClientHello offered no cipher suites"
        );
        for &cs in &audited.cipher_suites {
            assert!(
                matches!(cs, 0x1301 | 0x1302 | 0x1303),
                "{label}: ClientHello leaked non-TLS-1.3 cipher suite 0x{cs:04x}: {:?}",
                audited.cipher_suites
            );
        }
        assert_eq!(
            audited.supported_versions.as_deref(),
            Some(&[0x0304][..]),
            "{label}: ClientHello supported_versions must be strictly [TLS 1.3 (0x0304)], got {:?}",
            audited.supported_versions
        );
    }

    #[tokio::test]
    async fn tls13_only_wire_audit_and_tls12_rejection_across_all_five_clients() {
        // Static provider & ClientConfig check.
        let prov = tls13_only_crypto_provider();
        assert!(!prov.cipher_suites.is_empty());
        assert!(
            prov.cipher_suites
                .iter()
                .all(|cs| cs.version() == &rustls::version::TLS13),
            "tls13_only_crypto_provider must only retain TLS 1.3 cipher suites"
        );
        let cfg = build_tls_config().expect("build_tls_config");
        assert_eq!(cfg.alpn_protocols, vec![b"http/1.1".to_vec()]);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let https_url = format!("https://{addr}");
        let wss_url = format!("wss://{addr}");
        let tls12_server_hello = build_rfc5246_tls12_server_hello();

        // Expect 7 connections covering all 5 client classes (including fetch_signed_relay_map_url,
        // open_relay_async, and open_relay_reusable_async).
        let srv = tokio::spawn(async move {
            let mut audited = Vec::new();
            for _ in 0..7 {
                let (mut s, _) = listener.accept().await.unwrap();
                let hs = read_tls_client_hello_handshake(&mut s).await;
                let parsed = parse_client_hello_wire(&hs);
                let _ = s.write_all(&tls12_server_hello).await;
                let _ = s.flush().await;
                let mut alert_buf = Vec::new();
                let mut chunk = [0_u8; 64];
                let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
                while alert_buf.len() < 7 {
                    let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if rem.is_zero() {
                        break;
                    }
                    match tokio::time::timeout(rem, s.read(&mut chunk)).await {
                        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                        Ok(Ok(n)) => alert_buf.extend_from_slice(&chunk[..n]),
                    }
                }
                audited.push((parsed, alert_buf));
            }
            audited
        });

        let assert_not_eof_or_timeout = |label: &str, err_msg: &str| {
            let lc = err_msg.to_ascii_lowercase();
            assert!(
                !lc.contains("eof") && !lc.contains("timed out") && !lc.contains("timeout"),
                "{label}: expected immediate TLS 1.2 ServerHello rejection, not EOF/timeout: {err_msg}"
            );
        };

        let timeout = Duration::from_secs(3);
        let target_id = [0x55_u8; 16];
        let target_uuid = format_uuid(&target_id);

        // 1. HubClient (ureq)
        let hub_url = https_url.clone();
        let hub_err = tokio::task::spawn_blocking(move || {
            let cli = crate::hub::HubClient::new_with_timeout(&hub_url, timeout).unwrap();
            let ks = crate::passport::ClientKeySet::embedded();
            cli.fetch_relay_map(&ks, true)
        })
        .await
        .unwrap()
        .unwrap_err();
        assert!(
            matches!(hub_err, HubError::Http(_)),
            "HubClient must reject TLS 1.2 ServerHello: {hub_err}"
        );
        assert_not_eof_or_timeout("HubClient", &hub_err.to_string());

        // 2. RelayNodeClient (ureq)
        let node_url = https_url.clone();
        let node_err = tokio::task::spawn_blocking(move || {
            let cli = crate::hub::RelayNodeClient::new_with_timeout(&node_url, timeout).unwrap();
            cli.get_peers(TEST_PASSPORT)
        })
        .await
        .unwrap()
        .unwrap_err();
        assert!(
            matches!(node_err, HubError::Http(_)),
            "RelayNodeClient must reject TLS 1.2 ServerHello: {node_err}"
        );
        assert_not_eof_or_timeout("RelayNodeClient", &node_err.to_string());

        // 2b. fetch_signed_relay_map_url (ureq)
        let static_rm_url = format!("{https_url}/relay-map.json");
        let static_rm_err = tokio::task::spawn_blocking(move || {
            let ks = crate::passport::ClientKeySet::embedded();
            crate::hub::fetch_signed_relay_map_url(&static_rm_url, &ks, true, timeout)
        })
        .await
        .unwrap()
        .unwrap_err();
        assert!(
            matches!(static_rm_err, HubError::Http(_)),
            "fetch_signed_relay_map_url must reject TLS 1.2 ServerHello: {static_rm_err}"
        );
        assert_not_eof_or_timeout("fetch_signed_relay_map_url", &static_rm_err.to_string());

        // 3a. open_relay_async
        let open_err = open_relay_async(&https_url, TEST_PASSPORT, &target_id, timeout)
            .await
            .unwrap_err();
        assert!(
            matches!(open_err, HubError::Http(_)),
            "open_relay_async must reject TLS 1.2 ServerHello: {open_err}"
        );
        assert_not_eof_or_timeout("open_relay_async", &open_err.to_string());

        // 3b. open_relay_reusable_async
        let open_reuse_err =
            open_relay_reusable_async(&https_url, TEST_PASSPORT, &target_uuid, timeout)
                .await
                .err()
                .expect("open_relay_reusable_async must reject TLS 1.2");
        assert!(
            matches!(open_reuse_err, HubError::Http(_)),
            "open_relay_reusable_async must reject TLS 1.2 ServerHello: {open_reuse_err}"
        );
        assert_not_eof_or_timeout("open_relay_reusable_async", &open_reuse_err.to_string());

        // 4. RelayWsConn
        let relay_ws_err =
            RelayWsConn::connect_with_timeout(&wss_url, &test_ws_path(), TEST_PASSPORT, timeout)
                .await
                .err()
                .expect("RelayWsConn must reject TLS 1.2");
        assert!(
            matches!(relay_ws_err, RelayError::Tls(_)),
            "RelayWsConn must fail in TLS layer on TLS 1.2 ServerHello, got {relay_ws_err:?}"
        );
        assert_not_eof_or_timeout("RelayWsConn", &relay_ws_err.to_string());

        // 5. SignalWsConn
        let sig_ws_err =
            crate::signal_ws::SignalWsConn::connect_with_timeout(&wss_url, TEST_PASSPORT, timeout)
                .await
                .err()
                .expect("SignalWsConn must reject TLS 1.2");
        assert!(
            matches!(sig_ws_err, RelayError::Tls(_)),
            "SignalWsConn must fail in TLS layer on TLS 1.2 ServerHello, got {sig_ws_err:?}"
        );
        assert_not_eof_or_timeout("SignalWsConn", &sig_ws_err.to_string());

        let all_audited = srv.await.unwrap();
        let labels = [
            "HubClient",
            "RelayNodeClient",
            "fetch_signed_relay_map_url",
            "open_relay_async",
            "open_relay_reusable_async",
            "RelayWsConn",
            "SignalWsConn",
        ];
        for (label, (ch, alert_buf)) in labels.iter().zip(all_audited.iter()) {
            assert_client_hello_is_strictly_tls13(label, ch);
            assert!(
                alert_buf.len() >= 7 && alert_buf[0] == 0x15 && alert_buf[5] == 0x02,
                "{label}: client MUST emit a TLS Fatal Alert record (0x15 ... level=0x02) upon receiving TLS 1.2 ServerHello; got {alert_buf:02x?}"
            );
        }
    }

    async fn drive_tls_server_io(
        tcp: &mut TcpStream,
        srv: &mut rustls::ServerConnection,
        plain_in: &mut Vec<u8>,
        plain_out: &[u8],
    ) {
        use std::io::Write as _;
        if !plain_out.is_empty() {
            srv.writer().write_all(plain_out).unwrap();
        }
        let mut tx = Vec::new();
        while srv.wants_write() {
            srv.write_tls(&mut tx).unwrap();
        }
        if !tx.is_empty() {
            tcp.write_all(&tx).await.unwrap();
            tcp.flush().await.unwrap();
        }
        if !plain_out.is_empty() {
            return;
        }
        let mut buf = [0_u8; 4096];
        let n = tcp.read(&mut buf).await.unwrap();
        if n == 0 {
            return;
        }
        let mut off = 0;
        while off < n {
            let mut cur = Cursor::new(&buf[off..n]);
            let consumed = srv.read_tls(&mut cur).unwrap();
            off += consumed;
            srv.process_new_packets().unwrap();
            let mut tmp = [0_u8; 4096];
            loop {
                match srv.reader().read(&mut tmp) {
                    Ok(0) => break,
                    Ok(k) => plain_in.extend_from_slice(&tmp[..k]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("tls server read error: {e}"),
                }
            }
        }
        let mut tx_after = Vec::new();
        while srv.wants_write() {
            srv.write_tls(&mut tx_after).unwrap();
        }
        if !tx_after.is_empty() {
            tcp.write_all(&tx_after).await.unwrap();
            tcp.flush().await.unwrap();
        }
    }

    async fn tls_server_read_http_req_and_body(
        tcp: &mut TcpStream,
        srv: &mut rustls::ServerConnection,
        plain_in: &mut Vec<u8>,
    ) -> (String, Vec<u8>) {
        let hdr_end = loop {
            if let Some(pos) = find_header_end(plain_in) {
                break pos;
            }
            drive_tls_server_io(tcp, srv, plain_in, &[]).await;
        };
        let hdr_text = String::from_utf8(plain_in[..hdr_end].to_vec()).unwrap();
        plain_in.drain(..hdr_end + 4);
        let cl: usize = hdr_text
            .lines()
            .find_map(|l| {
                let (k, v) = l.split_once(':')?;
                k.trim()
                    .eq_ignore_ascii_case("Content-Length")
                    .then(|| v.trim().parse().ok())?
            })
            .unwrap_or(0);
        while plain_in.len() < cl {
            drive_tls_server_io(tcp, srv, plain_in, &[]).await;
        }
        let body = plain_in[..cl].to_vec();
        plain_in.drain(..cl);
        (hdr_text, body)
    }

    #[tokio::test]
    async fn tls13_end_to_end_handshake_succeeds_across_all_five_clients() {
        let kp = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params =
            rcgen::CertificateParams::new(vec!["127.0.0.1".to_owned(), "localhost".to_owned()])
                .unwrap();
        params.not_before = rcgen::date_time_ymd(2025, 1, 1);
        params.not_after = rcgen::date_time_ymd(2036, 1, 1);
        let cert = params.self_signed(&kp).unwrap();
        let cert_der = cert.der().clone();
        let key_der = rustls::pki_types::PrivateKeyDer::Pkcs8(
            rustls::pki_types::PrivatePkcs8KeyDer::from(kp.serialize_der()),
        );
        let mut srv_cfg = rustls::ServerConfig::builder_with_provider(tls13_only_crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .unwrap();
        srv_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let srv_cfg = Arc::new(srv_cfg);

        let sk = crate::passport::ClientSigningKey::generate("ck-tls13").unwrap();
        let ks = crate::passport::ClientKeySet::new(vec![sk.public_key()]).unwrap();
        let rm_env = crate::passport::sign_envelope(
            crate::passport::DOMAIN_RELAY_MAP,
            &crate::passport::RelayMapWire {
                v: 2,
                pv: crate::protocol::CNIME_NET_PROTOCOL_VERSION,
                map_seq: 1,
                generated_at: 1_798_400_000,
                nodes: vec![crate::passport::RelayMapNode {
                    id: "jp-osaka-1".to_owned(),
                    region: "ap-northeast".to_owned(),
                    signal_base_url: "https://relay-jp1.socie.link".to_owned(),
                    relay_ws_base_url: "wss://relay-jp1.socie.link".to_owned(),
                    stun_addrs: vec![],
                    udp_relay_addr: String::new(),
                    priority: 10,
                    protocol_version: crate::protocol::CNIME_NET_PROTOCOL_VERSION,
                }],
            },
            &[&sk],
        )
        .unwrap();
        let rm_json = serde_json::to_string(&rm_env).unwrap();
        let ok_open_json = test_ok_relay_open_json();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let https_url = format!("https://{addr}");
        let wss_url = format!("wss://{addr}");

        // 4 TLS 1.3 TCP accepts total:
        // 1: HubClient GET /api/v1/ime/relay-map
        // 2: RelayNodeClient GET /ping
        // 3: open_relay_reusable_async + RelayWsConn::connect_reusing_or_dial (SINGLE TLS 1.3 conn!)
        // 4: SignalWsConn GET /api/v1/ime/signal
        let srv_task = tokio::spawn(async move {
            for idx in 0..4 {
                let (mut tcp, _) = listener.accept().await.unwrap();
                let mut conn = rustls::ServerConnection::new(Arc::clone(&srv_cfg)).unwrap();
                let mut plain_in = Vec::new();
                while conn.is_handshaking() {
                    drive_tls_server_io(&mut tcp, &mut conn, &mut plain_in, &[]).await;
                }
                assert_eq!(
                    conn.protocol_version(),
                    Some(rustls::ProtocolVersion::TLSv1_3),
                    "server conn #{idx} must negotiate TLS 1.3"
                );
                match idx {
                    0 => {
                        let (req, _) =
                            tls_server_read_http_req_and_body(&mut tcp, &mut conn, &mut plain_in)
                                .await;
                        assert!(req.starts_with("GET /api/v1/ime/relay-map HTTP/1.1"));
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{rm_json}",
                            rm_json.len()
                        );
                        drive_tls_server_io(&mut tcp, &mut conn, &mut plain_in, resp.as_bytes())
                            .await;
                    }
                    1 => {
                        let (req, _) =
                            tls_server_read_http_req_and_body(&mut tcp, &mut conn, &mut plain_in)
                                .await;
                        assert!(req.starts_with("GET /ping HTTP/1.1"));
                        let body = r#"{"ok":true,"ready":true,"node_id":"jp-osaka-1"}"#;
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        drive_tls_server_io(&mut tcp, &mut conn, &mut plain_in, resp.as_bytes())
                            .await;
                    }
                    2 => {
                        // Request 1 on TLS 1.3 conn: POST /api/v1/ime/relay/open (Keep-Alive)
                        let (req1, _) =
                            tls_server_read_http_req_and_body(&mut tcp, &mut conn, &mut plain_in)
                                .await;
                        assert!(req1.starts_with("POST /api/v1/ime/relay/open HTTP/1.1"));
                        assert!(req1.to_ascii_lowercase().contains("connection: keep-alive"));
                        let resp1 = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{ok_open_json}",
                            ok_open_json.len()
                        );
                        drive_tls_server_io(&mut tcp, &mut conn, &mut plain_in, resp1.as_bytes())
                            .await;

                        // Request 2 on THE SAME TLS 1.3 conn: GET /api/v1/ime/relay Upgrade!
                        let (req2, _) =
                            tls_server_read_http_req_and_body(&mut tcp, &mut conn, &mut plain_in)
                                .await;
                        assert!(req2.starts_with("GET /api/v1/ime/relay?session="));
                        let accept = compute_ws_accept(&extract_ws_key(&req2));
                        let mut resp2 = format!(
                            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                        )
                        .into_bytes();
                        resp2.extend_from_slice(&server_frame(
                            OP_TEXT,
                            br#"{"event":"ready"}"#,
                            false,
                        ));
                        resp2.extend_from_slice(&server_frame(OP_BINARY, b"tls13-reuse-ok", false));
                        drive_tls_server_io(&mut tcp, &mut conn, &mut plain_in, &resp2).await;
                    }
                    3 => {
                        let (req, _) =
                            tls_server_read_http_req_and_body(&mut tcp, &mut conn, &mut plain_in)
                                .await;
                        assert!(req.starts_with("GET /api/v1/ime/signal HTTP/1.1"));
                        let accept = compute_ws_accept(&extract_ws_key(&req));
                        let mut resp = format!(
                            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                        )
                        .into_bytes();
                        resp.extend_from_slice(&server_frame(
                            OP_TEXT,
                            br#"{"type":"welcome","node_id":"jp-osaka-1","server_time":"2026-12-29T00:00:00Z","ping_interval_s":25}"#,
                            false,
                        ));
                        drive_tls_server_io(&mut tcp, &mut conn, &mut plain_in, &resp).await;
                    }
                    _ => unreachable!(),
                }
            }
        });

        let timeout = Duration::from_secs(3);
        let root_bytes = cert_der.as_ref().to_vec();
        let client_tls_cfg = build_tls_config_with_custom_root(cert_der);

        // 1. HubClient TLS 1.3 pass
        let hub_url = https_url.clone();
        let root_for_hub = root_bytes.clone();
        let (rm, _) = tokio::task::spawn_blocking(move || {
            let cli = crate::hub::HubClient::new_with_custom_root_for_test(
                &hub_url,
                timeout,
                &root_for_hub,
            )
            .unwrap();
            cli.fetch_relay_map(&ks, false)
        })
        .await
        .unwrap()
        .expect("HubClient TLS 1.3 handshake must succeed");
        assert_eq!(rm.map_seq, 1);

        // 2. RelayNodeClient TLS 1.3 pass
        let node_url = https_url.clone();
        let root_for_node = root_bytes;
        let ping = tokio::task::spawn_blocking(move || {
            let cli = crate::hub::RelayNodeClient::new_with_custom_root_for_test(
                &node_url,
                timeout,
                &root_for_node,
            )
            .unwrap();
            cli.ping()
        })
        .await
        .unwrap()
        .expect("RelayNodeClient TLS 1.3 handshake must succeed");
        assert!(ping.ok && ping.ready);

        // 3. open_relay_reusable_async + RelayWsConn::connect_reusing_or_dial on SINGLE TLS 1.3 conn
        let target_uuid = format_uuid(&[0x66_u8; 16]);
        let prepared = open_relay_reusable_async_with_tls_config(
            &https_url,
            TEST_PASSPORT,
            &target_uuid,
            timeout,
            Arc::clone(&client_tls_cfg),
        )
        .await
        .expect("open_relay_reusable TLS 1.3 must succeed");
        assert!(prepared.reusable.is_some());
        let mut ws = RelayWsConn::connect_reusing_or_dial_with_tls_config(
            prepared.reusable,
            &wss_url,
            &prepared.response.ws_path,
            TEST_PASSPORT,
            timeout,
            Arc::clone(&client_tls_cfg),
        )
        .await
        .expect("single-conn TLS 1.3 WS upgrade must succeed");
        ws.wait_ready(timeout).await.unwrap();
        assert_eq!(ws.recv_binary().await.unwrap(), b"tls13-reuse-ok");

        // 4. SignalWsConn TLS 1.3 pass
        let mut sig = crate::signal_ws::SignalWsConn::connect_with_tls_config(
            &wss_url,
            TEST_PASSPORT,
            timeout,
            client_tls_cfg,
        )
        .await
        .expect("SignalWsConn TLS 1.3 handshake must succeed");
        match sig.next_event().await.unwrap() {
            crate::signal_ws::SignalServerEvent::Welcome { node_id, .. } => {
                assert_eq!(node_id, "jp-osaka-1");
            }
            other => panic!("expected Welcome, got {other:?}"),
        }

        srv_task.await.unwrap();
    }

    #[tokio::test]
    async fn open_relay_reusable_then_ws_upgrade_reuses_single_tcp_accept() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let http_url = format!("http://{addr}");
        let ws_url = format!("ws://{addr}");
        let accept_count = Arc::new(AtomicUsize::new(0));
        let accept_count_srv = Arc::clone(&accept_count);
        let ok_json = test_ok_relay_open_json();

        let srv = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            accept_count_srv.fetch_add(1, Ordering::SeqCst);

            let (req1, _) = read_http_req_and_body(&mut s).await;
            assert!(req1.starts_with("POST /api/v1/ime/relay/open HTTP/1.1"));
            assert!(
                req1.to_ascii_lowercase().contains("connection: keep-alive"),
                "open_relay_reusable_async must send Connection: keep-alive"
            );
            let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{ok_json}",
                ok_json.len()
            );
            s.write_all(resp1.as_bytes()).await.unwrap();

            // Read 2nd request (WebSocket Upgrade) on the EXACT SAME TcpStream!
            let req2 = read_http_req(&mut s).await;
            assert!(req2.starts_with(&format!("GET {} HTTP/1.1", test_ws_path())));
            let accept = compute_ws_accept(&extract_ws_key(&req2));
            let mut resp2 = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .into_bytes();
            resp2.extend_from_slice(&server_frame(OP_TEXT, br#"{"event":"ready"}"#, false));
            resp2.extend_from_slice(&server_frame(OP_BINARY, b"from-reused-srv", false));
            s.write_all(&resp2).await.unwrap();

            let (op, data) = read_masked_client_frame(&mut s).await;
            assert_eq!(op, OP_BINARY);
            assert_eq!(data, b"from-reused-cli");
        });

        let target_uuid = format_uuid(&[0x44_u8; 16]);
        let prepared = open_relay_reusable_async(
            &http_url,
            TEST_PASSPORT,
            &target_uuid,
            Duration::from_secs(2),
        )
        .await
        .expect("open_relay_reusable_async");
        assert!(
            prepared.reusable.is_some(),
            "HTTP/1.1 200 with Content-Length and no Connection: close must return reusable stream"
        );
        let mut ws = RelayWsConn::connect_reusing_or_dial(
            prepared.reusable,
            &ws_url,
            &prepared.response.ws_path,
            TEST_PASSPORT,
            Duration::from_secs(2),
        )
        .await
        .expect("connect_reusing_or_dial");
        ws.wait_ready(Duration::from_secs(2)).await.unwrap();
        assert_eq!(ws.recv_binary().await.unwrap(), b"from-reused-srv");
        ws.send_binary(b"from-reused-cli").await.unwrap();
        drop(ws);
        srv.await.unwrap();
        assert_eq!(
            accept_count.load(Ordering::SeqCst),
            1,
            "POST /relay/open -> GET /relay Upgrade must reuse exactly 1 TCP accept"
        );
    }

    #[tokio::test]
    async fn open_relay_reusable_chunked_with_trailers_drains_cleanly_and_reuses() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let http_url = format!("http://{addr}");
        let ws_url = format!("ws://{addr}");
        let accept_count = Arc::new(AtomicUsize::new(0));
        let accept_count_srv = Arc::clone(&accept_count);
        let ok_json = test_ok_relay_open_json();

        let srv = tokio::spawn(async move {
            // Conn 1: chunked + trailers -> same-stream WS Upgrade!
            let (mut s, _) = listener.accept().await.unwrap();
            accept_count_srv.fetch_add(1, Ordering::SeqCst);
            let (_req1, _) = read_http_req_and_body(&mut s).await;
            let split = ok_json.len() / 2;
            let p1 = &ok_json[..split];
            let p2 = &ok_json[split..];
            let resp1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n\
                 {:x};ext=1\r\n{p1}\r\n{:x}\r\n{p2}\r\n0\r\nX-Trailer-A: alpha\r\nX-Trailer-B: beta\r\n\r\n",
                p1.len(),
                p2.len()
            );
            s.write_all(resp1.as_bytes()).await.unwrap();

            let req2 = read_http_req(&mut s).await;
            assert!(req2.starts_with(&format!("GET {} HTTP/1.1", test_ws_path())));
            let accept = compute_ws_accept(&extract_ws_key(&req2));
            let mut resp2 = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
            )
            .into_bytes();
            resp2.extend_from_slice(&server_frame(OP_TEXT, br#"{"event":"ready"}"#, false));
            s.write_all(&resp2).await.unwrap();

            // Conn 2: ambiguous Transfer-Encoding + Content-Length MUST be rejected.
            let (mut s2, _) = listener.accept().await.unwrap();
            let (_req, _) = read_http_req_and_body(&mut s2).await;
            let bad = format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: {}\r\n\r\n0\r\n\r\n",
                ok_json.len()
            );
            s2.write_all(bad.as_bytes()).await.unwrap();

            // Conn 3: conflicting duplicate Content-Length MUST be rejected.
            let (mut s3, _) = listener.accept().await.unwrap();
            let (_req, _) = read_http_req_and_body(&mut s3).await;
            s3.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nContent-Length: 4\r\n\r\n{}",
            )
            .await
            .unwrap();
        });

        let target_uuid = format_uuid(&[0x44_u8; 16]);
        let prepared = open_relay_reusable_async(
            &http_url,
            TEST_PASSPORT,
            &target_uuid,
            Duration::from_secs(2),
        )
        .await
        .expect("chunked + trailers open_relay_reusable_async");
        assert!(prepared.reusable.is_some());
        let mut ws = RelayWsConn::connect_reusing_or_dial(
            prepared.reusable,
            &ws_url,
            &prepared.response.ws_path,
            TEST_PASSPORT,
            Duration::from_secs(2),
        )
        .await
        .expect("upgrade after chunked+trailers");
        ws.wait_ready(Duration::from_secs(2)).await.unwrap();
        drop(ws);
        assert_eq!(accept_count.load(Ordering::SeqCst), 1);

        assert!(
            open_relay_reusable_async(&http_url, TEST_PASSPORT, &target_uuid, Duration::from_secs(2))
                .await
                .is_err(),
            "TE + CL coexistence must be rejected"
        );
        assert!(
            open_relay_reusable_async(&http_url, TEST_PASSPORT, &target_uuid, Duration::from_secs(2))
                .await
                .is_err(),
            "conflicting duplicate Content-Length must be rejected"
        );

        srv.await.unwrap();
    }

    #[tokio::test]
    async fn open_relay_reusable_cross_origin_or_connection_close_falls_back_to_second_dial() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let ok_json = test_ok_relay_open_json();
        let target_uuid = format_uuid(&[0x44_u8; 16]);

        // Scenario A: Server sends `Connection: close` -> reusable is None, 2nd TCP accept dials WS.
        {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let http_url = format!("http://{addr}");
            let ws_url = format!("ws://{addr}");
            let accepts = Arc::new(AtomicUsize::new(0));
            let accepts_srv = Arc::clone(&accepts);
            let ok_json_a = ok_json.clone();
            let srv = tokio::spawn(async move {
                let (mut s1, _) = listener.accept().await.unwrap();
                accepts_srv.fetch_add(1, Ordering::SeqCst);
                let _ = read_http_req_and_body(&mut s1).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok_json_a}",
                    ok_json_a.len()
                );
                s1.write_all(resp.as_bytes()).await.unwrap();
                drop(s1);

                let (mut s2, _) = listener.accept().await.unwrap();
                accepts_srv.fetch_add(1, Ordering::SeqCst);
                let req = read_http_req(&mut s2).await;
                let accept = compute_ws_accept(&extract_ws_key(&req));
                let mut r = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                )
                .into_bytes();
                r.extend_from_slice(&server_frame(OP_TEXT, br#"{"event":"ready"}"#, false));
                s2.write_all(&r).await.unwrap();
            });
            let prep = open_relay_reusable_async(&http_url, TEST_PASSPORT, &target_uuid, Duration::from_secs(2))
                .await
                .unwrap();
            assert!(prep.reusable.is_none());
            let mut ws = RelayWsConn::connect_reusing_or_dial(
                prep.reusable,
                &ws_url,
                &prep.response.ws_path,
                TEST_PASSPORT,
                Duration::from_secs(2),
            )
            .await
            .unwrap();
            ws.wait_ready(Duration::from_secs(2)).await.unwrap();
            drop(ws);
            srv.await.unwrap();
            assert_eq!(accepts.load(Ordering::SeqCst), 2);
        }

        // Scenario B: Cross-origin WS target (different port) -> drops old reusable & dials target.
        {
            let sig_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let http_url = format!("http://{}", sig_listener.local_addr().unwrap());
            let other_ws_url = format!("ws://{}", ws_listener.local_addr().unwrap());
            let ok_json_b = ok_json.clone();
            let sig_srv = tokio::spawn(async move {
                let (mut s, _) = sig_listener.accept().await.unwrap();
                let _ = read_http_req_and_body(&mut s).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{ok_json_b}",
                    ok_json_b.len()
                );
                s.write_all(resp.as_bytes()).await.unwrap();
                // Client must drop this connection without sending WS Upgrade on it!
                let mut tmp = [0_u8; 32];
                let n = s.read(&mut tmp).await.unwrap_or(0);
                assert_eq!(n, 0, "cross-origin WS Upgrade must NEVER be sent on sig_url stream");
            });
            let ws_srv = tokio::spawn(async move {
                let (mut s, _) = ws_listener.accept().await.unwrap();
                let req = read_http_req(&mut s).await;
                let accept = compute_ws_accept(&extract_ws_key(&req));
                let mut r = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                )
                .into_bytes();
                r.extend_from_slice(&server_frame(OP_TEXT, br#"{"event":"ready"}"#, false));
                s.write_all(&r).await.unwrap();
            });
            let prep = open_relay_reusable_async(&http_url, TEST_PASSPORT, &target_uuid, Duration::from_secs(2))
                .await
                .unwrap();
            assert!(prep.reusable.is_some());
            let mut ws = RelayWsConn::connect_reusing_or_dial(
                prep.reusable,
                &other_ws_url,
                &prep.response.ws_path,
                TEST_PASSPORT,
                Duration::from_secs(2),
            )
            .await
            .unwrap();
            ws.wait_ready(Duration::from_secs(2)).await.unwrap();
            drop(ws);
            sig_srv.await.unwrap();
            ws_srv.await.unwrap();
        }

        // Scenario C: Server closes Keep-Alive socket right after 200 (0-byte EOF before HTTP 101)
        // -> single transparent fallback dial succeeds!
        {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let http_url = format!("http://{addr}");
            let ws_url = format!("ws://{addr}");
            let accepts = Arc::new(AtomicUsize::new(0));
            let accepts_srv = Arc::clone(&accepts);
            let ok_json_c = ok_json.clone();
            let srv = tokio::spawn(async move {
                let (mut s1, _) = listener.accept().await.unwrap();
                accepts_srv.fetch_add(1, Ordering::SeqCst);
                let _ = read_http_req_and_body(&mut s1).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{ok_json_c}",
                    ok_json_c.len()
                );
                s1.write_all(resp.as_bytes()).await.unwrap();
                // Wait briefly so client observes clean Keep-Alive, then close before answering Upgrade.
                tokio::time::sleep(Duration::from_millis(15)).await;
                let _ = s1.shutdown().await;
                drop(s1);

                let (mut s2, _) = listener.accept().await.unwrap();
                accepts_srv.fetch_add(1, Ordering::SeqCst);
                let req = read_http_req(&mut s2).await;
                let accept = compute_ws_accept(&extract_ws_key(&req));
                let mut r = format!(
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                )
                .into_bytes();
                r.extend_from_slice(&server_frame(OP_TEXT, br#"{"event":"ready"}"#, false));
                s2.write_all(&r).await.unwrap();
            });
            let prep = open_relay_reusable_async(&http_url, TEST_PASSPORT, &target_uuid, Duration::from_secs(2))
                .await
                .unwrap();
            assert!(prep.reusable.is_some());
            // Give server 25ms to close idle connection so Upgrade hits 0-byte EOF/IO error.
            tokio::time::sleep(Duration::from_millis(25)).await;
            let mut ws = RelayWsConn::connect_reusing_or_dial(
                prep.reusable,
                &ws_url,
                &prep.response.ws_path,
                TEST_PASSPORT,
                Duration::from_secs(2),
            )
            .await
            .expect("zero-byte EOF on reused stream must transparently fall back once");
            ws.wait_ready(Duration::from_secs(2)).await.unwrap();
            drop(ws);
            srv.await.unwrap();
            assert_eq!(accepts.load(Ordering::SeqCst), 2);
        }

        // Scenario D: Explicit HTTP 409 on reused stream MUST NOT retry!
        {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let http_url = format!("http://{addr}");
            let ws_url = format!("ws://{addr}");
            let accepts = Arc::new(AtomicUsize::new(0));
            let accepts_srv = Arc::clone(&accepts);
            let ok_json_d = ok_json;
            let srv = tokio::spawn(async move {
                let (mut s1, _) = listener.accept().await.unwrap();
                accepts_srv.fetch_add(1, Ordering::SeqCst);
                let _ = read_http_req_and_body(&mut s1).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{ok_json_d}",
                    ok_json_d.len()
                );
                s1.write_all(resp.as_bytes()).await.unwrap();
                let _req2 = read_http_req(&mut s1).await;
                s1.write_all(b"HTTP/1.1 409 Conflict\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await
                    .unwrap();
            });
            let prep = open_relay_reusable_async(&http_url, TEST_PASSPORT, &target_uuid, Duration::from_secs(2))
                .await
                .unwrap();
            assert!(prep.reusable.is_some());
            let err = RelayWsConn::connect_reusing_or_dial(
                prep.reusable,
                &ws_url,
                &prep.response.ws_path,
                TEST_PASSPORT,
                Duration::from_secs(2),
            )
            .await
            .err()
            .unwrap();
            assert_eq!(
                err,
                RelayError::HttpStatus {
                    status: 409,
                    code: String::new(),
                    retry_after_secs: None,
                }
            );
            srv.await.unwrap();
            assert_eq!(
                accepts.load(Ordering::SeqCst),
                1,
                "explicit HTTP 409 rejection must NOT trigger a second dial"
            );
        }
    }

    #[tokio::test]
    async fn upgrade_426_disambiguates_protocol_mismatch_vs_upgrade_required_and_parses_retry_after() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let srv = tokio::spawn(async move {
            let cases = [
                (
                    "426 Upgrade Required",
                    "Retry-After: 3600\r\n",
                    r#"{"error":{"code":"protocol_version_mismatch","message":"require v2"}}"#,
                ),
                (
                    "426 Upgrade Required",
                    "",
                    r#"{"error":{"code":"upgrade_required","message":"missing upgrade header"}}"#,
                ),
                (
                    "429 Too Many Requests",
                    "Retry-After: 7200\r\n",
                    r#"{"error":{"code":"daily_quota_exceeded","message":"quota reached"}}"#,
                ),
                (
                    "503 Service Unavailable",
                    "Retry-After: 1800\r\n",
                    r#"{"error":{"code":"monthly_fuse_tripped","message":"fuse"}}"#,
                ),
            ];
            for (status_line, extra_hdr, body) in cases {
                let (mut s, _) = listener.accept().await.unwrap();
                let req = read_http_req(&mut s).await;
                assert!(req.contains("X-CNIME-Proto: 2\r\n"));
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                s.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        // 1. 426 + protocol_version_mismatch -> authoritative mismatch!
        let err1 = RelayWsConn::connect(&base_url, &test_ws_path(), TEST_PASSPORT)
            .await
            .err()
            .unwrap();
        assert!(err1.is_protocol_version_mismatch());
        assert_eq!(err1.retry_after_secs(), Some(3600));

        // 2. 426 + upgrade_required -> NOT protocol mismatch!
        let err2 = RelayWsConn::connect(&base_url, &test_ws_path(), TEST_PASSPORT)
            .await
            .err()
            .unwrap();
        assert!(!err2.is_protocol_version_mismatch());
        assert_eq!(err2.http_status(), Some(426));

        // 3. 429 daily_quota_exceeded with Retry-After clamped to 3600s.
        let err3 = RelayWsConn::connect(&base_url, &test_ws_path(), TEST_PASSPORT)
            .await
            .err()
            .unwrap();
        assert!(err3.is_quota_or_fuse_rejected());
        assert_eq!(err3.retry_after_secs(), Some(3600));

        // 4. 503 monthly_fuse_tripped with Retry-After 1800s.
        let err4 = RelayWsConn::connect(&base_url, &test_ws_path(), TEST_PASSPORT)
            .await
            .err()
            .unwrap();
        assert!(err4.is_quota_or_fuse_rejected());
        assert_eq!(err4.retry_after_secs(), Some(1800));

        // 5. WS close codes 4004 / 4008 / 4009 classification & retry_after=<sec> parsing.
        assert!(
            RelayError::Closed {
                code: Some(WS_CLOSE_PROTOCOL_MISMATCH),
                reason: "proto".to_owned(),
            }
            .is_protocol_version_mismatch()
        );
        let ws_4008 = RelayError::Closed {
            code: Some(WS_CLOSE_DAILY_QUOTA_EXCEEDED),
            reason: "daily_quota_exceeded retry_after=120".to_owned(),
        };
        assert!(ws_4008.is_quota_or_fuse_rejected());
        assert!(ws_4008.is_daily_quota_exceeded());
        assert!(!ws_4008.is_monthly_fuse_or_table_full());
        assert_eq!(ws_4008.retry_after_secs(), Some(120));

        let ws_4009 = RelayError::Closed {
            code: Some(WS_CLOSE_MONTHLY_FUSE_TRIPPED),
            reason: "monthly_fuse_tripped retry_after=99999".to_owned(),
        };
        assert!(ws_4009.is_quota_or_fuse_rejected());
        assert!(ws_4009.is_monthly_fuse_or_table_full());
        assert!(!ws_4009.is_daily_quota_exceeded());
        assert_eq!(ws_4009.retry_after_secs(), Some(3600));

        assert_eq!(
            RelayError::Closed {
                code: Some(WS_CLOSE_DAILY_QUOTA_EXCEEDED),
                reason: "daily_quota_exceeded".to_owned(),
            }
            .retry_after_secs(),
            None
        );

        srv.await.unwrap();
    }
}
