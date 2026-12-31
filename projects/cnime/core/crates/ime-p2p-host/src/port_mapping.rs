#![forbid(unsafe_code)]

//! Pure-safe Rust home-router UDP port mapping (`PCP -> NAT-PMP -> UPnP IGD`) with strict
//! SSRF, XXE, redirect, gateway-spoof, lease-0, and double-NAT/CGNAT defenses.
//!
//! Opt-in only (`preferences.collaboration.port_mapping`, default `false`, forced `false` on
//! backup import). Never exposes the 120s pairing window to public WAN IPs.

use std::fmt::{self, Display, Formatter};
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::time::Duration;

use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use ime_p2p_quic::{is_cgnat_100_64_ipv4, is_virtual_relay_ip};

pub const PORT_MAPPING_MIN_PORT: u16 = 1024;
pub const PORT_MAPPING_LIFETIME_SECS: u32 = 1_800;
pub const PORT_MAPPING_RENEW_INTERVAL_SECS: u64 = 900;
pub const PORT_MAPPING_IO_TIMEOUT: Duration = Duration::from_secs(2);
pub const UPNP_MAX_XML_BYTES: usize = 64 * 1024;
pub const UPNP_MAX_XML_DEPTH: usize = 16;
pub const PCP_NATPMP_UDP_PORT: u16 = 5351;
pub const SSDP_MULTICAST_ADDR: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortMappingProtocol {
    Pcp,
    NatPmp,
    UpnpIgd,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortMappingLease {
    pub protocol: PortMappingProtocol,
    pub gateway_ip: Ipv4Addr,
    pub internal_ip: Ipv4Addr,
    pub internal_port: u16,
    pub external_ip: Ipv4Addr,
    pub external_port: u16,
    pub lifetime_secs: u32,
    /// PCP 96-bit mapping nonce (populated for `Protocol::Pcp` so renewals & releases match).
    pub pcp_nonce: Option<[u8; 12]>,
    /// UPnP validated SOAP control target `(gateway_ip, port, path, service_type)`.
    pub upnp_control: Option<(Ipv4Addr, u16, String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortMapError {
    InvalidRequest(&'static str),
    ForbiddenGateway(String),
    InvalidUrl(&'static str),
    RedirectForbidden(u16),
    ResponseTooLarge,
    UnsafeXml(&'static str),
    ProtocolError(String),
    DoubleNatOrCgnat(String),
    Io(String),
}

impl Display for PortMapError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(m) => write!(f, "invalid port mapping request: {m}"),
            Self::ForbiddenGateway(m) => write!(f, "forbidden gateway: {m}"),
            Self::InvalidUrl(m) => write!(f, "invalid UPnP URL: {m}"),
            Self::RedirectForbidden(code) => write!(f, "HTTP redirect {code} forbidden"),
            Self::ResponseTooLarge => write!(f, "UPnP response exceeds 64 KiB limit"),
            Self::UnsafeXml(m) => write!(f, "unsafe UPnP XML rejected: {m}"),
            Self::ProtocolError(m) => write!(f, "port mapping protocol error: {m}"),
            Self::DoubleNatOrCgnat(m) => write!(f, "double NAT or CGNAT detected: {m}"),
            Self::Io(m) => write!(f, "port mapping I/O error: {m}"),
        }
    }
}

impl std::error::Error for PortMapError {}

/// Validates that `internal_port >= 1024` and `1 <= lifetime_secs <= 1800` (hard-rejects `0`).
pub fn validate_port_mapping_request(
    internal_port: u16,
    lifetime_secs: u32,
) -> Result<(), PortMapError> {
    if internal_port < PORT_MAPPING_MIN_PORT {
        return Err(PortMapError::InvalidRequest("internal port must be >= 1024"));
    }
    if lifetime_secs == 0 || lifetime_secs > PORT_MAPPING_LIFETIME_SECS {
        return Err(PortMapError::InvalidRequest(
            "lease lifetime must be in 1..=1800 seconds (permanent lease 0 is forbidden)",
        ));
    }
    Ok(())
}

/// Strictly validates that `ip` is an RFC 1918 private IPv4 literal (`10/8`, `172.16/12`, `192.168/16`).
/// Explicitly rejects loopback (`127/8`), APIPA (`169.254/16`), virtual relay (`198.18/15`),
/// CGNAT (`100.64/10`), public, multicast, broadcast, and unspecified addresses.
pub fn validate_rfc1918_gateway_ipv4(ip: Ipv4Addr) -> Result<(), PortMapError> {
    let oct = ip.octets();
    let is_rfc1918 = oct[0] == 10
        || (oct[0] == 172 && (16..=31).contains(&oct[1]))
        || (oct[0] == 192 && oct[1] == 168);
    if !is_rfc1918
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || is_cgnat_100_64_ipv4(ip)
        || is_virtual_relay_ip(IpAddr::V4(ip))
    {
        return Err(PortMapError::ForbiddenGateway(format!(
            "gateway {ip} is not a valid RFC 1918 private IPv4 address"
        )));
    }
    Ok(())
}

fn has_forbidden_url_chars(raw: &str) -> bool {
    raw.is_empty()
        || raw.len() > 2048
        || !raw.is_ascii()
        || raw
            .bytes()
            .any(|b| b <= 0x20 || b >= 0x7f || b == b'#')
}

/// Strictly parses and validates a UPnP SSDP `LOCATION` URL:
/// - ASCII-only `http://` (rejects non-ASCII, `https://`, custom schemes);
/// - Zero whitespace, control characters (`\r`/`\n`/`\0`), fragments (`#`), or userinfo (`@`);
/// - Host MUST be an IPv4 literal strictly equal to `expected_ssdp_source_ip` (no DNS!);
/// - `expected_ssdp_source_ip` MUST be RFC 1918 (unless `allow_loopback_in_test` in `#[cfg(test)]`);
/// - Path must start with `/` and NOT `//`.
pub fn validate_ssdp_location_url(
    location: &str,
    expected_ssdp_source_ip: Ipv4Addr,
) -> Result<(Ipv4Addr, u16, String), PortMapError> {
    validate_rfc1918_gateway_ipv4(expected_ssdp_source_ip)?;
    parse_strict_http_ipv4_url(location, expected_ssdp_source_ip)
}

fn parse_strict_http_ipv4_url(
    url: &str,
    expected_ip: Ipv4Addr,
) -> Result<(Ipv4Addr, u16, String), PortMapError> {
    if has_forbidden_url_chars(url) {
        return Err(PortMapError::InvalidUrl(
            "URL contains non-ASCII, whitespace, control characters, or fragment",
        ));
    }
    let Some(scheme_prefix) = url.get(..7) else {
        return Err(PortMapError::InvalidUrl("only http:// scheme is allowed"));
    };
    let rest = if scheme_prefix.eq_ignore_ascii_case("http://") {
        url.get(7..)
            .ok_or(PortMapError::InvalidUrl("only http:// scheme is allowed"))?
    } else {
        return Err(PortMapError::InvalidUrl("only http:// scheme is allowed"));
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') || authority.contains('[') {
        return Err(PortMapError::InvalidUrl(
            "authority must be bare IPv4[:port] without userinfo",
        ));
    }
    let (host_str, port) = match authority.rsplit_once(':') {
        Some((h, p)) => {
            let parsed_port: u16 = p
                .parse()
                .map_err(|_| PortMapError::InvalidUrl("invalid port number"))?;
            if parsed_port == 0 {
                return Err(PortMapError::InvalidUrl("port 0 is forbidden"));
            }
            (h, parsed_port)
        }
        None => (authority, 80),
    };
    let host_ip: Ipv4Addr = host_str
        .parse()
        .map_err(|_| PortMapError::InvalidUrl("host must be an IPv4 literal (DNS forbidden)"))?;
    if host_ip != expected_ip {
        return Err(PortMapError::InvalidUrl(
            "host IP literal does not match SSDP gateway source IP",
        ));
    }
    if !path.starts_with('/') || path.starts_with("//") {
        return Err(PortMapError::InvalidUrl(
            "URL path must start with single '/' (protocol-relative '//' forbidden)",
        ));
    }
    Ok((host_ip, port, path.to_owned()))
}

/// Strictly validates a UPnP SOAP `<controlURL>`:
/// - Rejects whitespace, control chars (`\r`/`\n`/`\0`), and `#`;
/// - Relative URLs MUST satisfy `starts_with('/') && !starts_with("//")` (blocks `//evil.com`);
/// - Absolute URLs MUST pass [`validate_ssdp_location_url`] with the same RFC 1918 gateway IP.
pub fn validate_upnp_control_url(
    control_url: &str,
    expected_gateway_ip: Ipv4Addr,
    base_port: u16,
) -> Result<(Ipv4Addr, u16, String), PortMapError> {
    validate_rfc1918_gateway_ipv4(expected_gateway_ip)?;
    validate_upnp_control_url_inner(control_url, expected_gateway_ip, base_port)
}

fn validate_upnp_control_url_inner(
    control_url: &str,
    expected_gateway_ip: Ipv4Addr,
    base_port: u16,
) -> Result<(Ipv4Addr, u16, String), PortMapError> {
    if has_forbidden_url_chars(control_url) {
        return Err(PortMapError::InvalidUrl(
            "controlURL contains whitespace, control characters, or fragment",
        ));
    }
    if control_url.starts_with('/') {
        if control_url.starts_with("//") {
            return Err(PortMapError::InvalidUrl(
                "protocol-relative controlURL '//' is forbidden",
            ));
        }
        if base_port == 0 {
            return Err(PortMapError::InvalidUrl("base port cannot be 0"));
        }
        return Ok((expected_gateway_ip, base_port, control_url.to_owned()));
    }
    parse_strict_http_ipv4_url(control_url, expected_gateway_ip)
}

/// Validates that a router-reported external IPv4 is genuinely public and strictly matches
/// dual-node STUN (`Some(stun_ip)` is mandatory for fail-closed verification); rejects RFC 1918,
/// `100.64.0.0/10` CGNAT, `198.18.0.0/15`, loopback, link-local, missing STUN IP, or STUN mismatch.
pub fn validate_mapped_external_ip_against_stun(
    mapped_ip: Ipv4Addr,
    stun_public_ip: Option<Ipv4Addr>,
) -> Result<Ipv4Addr, PortMapError> {
    if mapped_ip.is_private()
        || mapped_ip.is_loopback()
        || mapped_ip.is_link_local()
        || mapped_ip.is_unspecified()
        || mapped_ip.is_multicast()
        || mapped_ip.is_broadcast()
        || is_cgnat_100_64_ipv4(mapped_ip)
        || is_virtual_relay_ip(IpAddr::V4(mapped_ip))
    {
        return Err(PortMapError::DoubleNatOrCgnat(format!(
            "mapped external IP {mapped_ip} is non-public/CGNAT"
        )));
    }
    let Some(stun_ip) = stun_public_ip else {
        return Err(PortMapError::DoubleNatOrCgnat(
            "dual-node STUN public IPv4 is required to verify mapped external IP".to_owned(),
        ));
    };
    if mapped_ip != stun_ip {
        return Err(PortMapError::DoubleNatOrCgnat(format!(
            "mapped external IP {mapped_ip} differs from STUN public IP {stun_ip}"
        )));
    }
    Ok(mapped_ip)
}

/// Scans a UPnP XML document with strict safety bounds:
/// - Size `<= 64 KiB`
/// - Zero `<!DOCTYPE` or `<!ENTITY` (case-insensitive byte scan -> blocks XXE / billion laughs)
/// - Element nesting depth `<= 16`
pub fn validate_upnp_xml_safety(xml: &[u8]) -> Result<&str, PortMapError> {
    if xml.len() > UPNP_MAX_XML_BYTES {
        return Err(PortMapError::ResponseTooLarge);
    }
    let text =
        std::str::from_utf8(xml).map_err(|_| PortMapError::UnsafeXml("XML is not valid UTF-8"))?;
    let lower = text.to_ascii_lowercase();
    if lower.contains("<!doctype") || lower.contains("<!entity") {
        return Err(PortMapError::UnsafeXml(
            "DOCTYPE/ENTITY declarations are strictly forbidden",
        ));
    }
    // Verify bounded nesting depth (<= 16) with a lightweight tag scanner.
    let mut depth: usize = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'>') else {
                return Err(PortMapError::UnsafeXml("unterminated XML tag"));
            };
            let tag = text[i + 1..i + 1 + rel_end].trim();
            i += rel_end + 2;
            if tag.is_empty() || tag.starts_with('?') || tag.starts_with('!') {
                continue;
            }
            if tag.starts_with('/') {
                depth = depth.saturating_sub(1);
            } else if !tag.ends_with('/') {
                depth = depth.saturating_add(1);
                if depth > UPNP_MAX_XML_DEPTH {
                    return Err(PortMapError::UnsafeXml("XML nesting depth exceeds 16"));
                }
            }
        } else {
            i += 1;
        }
    }
    Ok(text)
}

/// Extracts `(service_type, control_url)` for `WANIPConnection:1`, `WANIPConnection:2`, or
/// `WANPPPConnection:1` from a safety-validated UPnP IGD root description XML.
pub fn parse_upnp_igd_control_url(xml: &[u8]) -> Result<(String, String), PortMapError> {
    let text = validate_upnp_xml_safety(xml)?;
    const SERVICE_TYPES: [&str; 3] = [
        "urn:schemas-upnp-org:service:WANIPConnection:2",
        "urn:schemas-upnp-org:service:WANIPConnection:1",
        "urn:schemas-upnp-org:service:WANPPPConnection:1",
    ];
    let lower = text.to_ascii_lowercase();
    let mut search_from = 0;
    while let Some(rel_start) = lower[search_from..].find("<service>") {
        let block_start = search_from + rel_start;
        let Some(rel_end) = lower[block_start..].find("</service>") else {
            break;
        };
        let block_end = block_start + rel_end + "</service>".len();
        let block = &text[block_start..block_end];
        if let Some(st) = extract_xml_tag_text(block, "serviceType") {
            let st_trim = st.trim();
            if SERVICE_TYPES.contains(&st_trim) {
                if let Some(ctrl) = extract_xml_tag_text(block, "controlURL") {
                    return Ok((st_trim.to_owned(), ctrl.trim().to_owned()));
                }
            }
        }
        search_from = block_end;
    }
    Err(PortMapError::ProtocolError(
        "no WANIPConnection/WANPPPConnection service found in IGD XML".to_owned(),
    ))
}

/// Extracts `<NewExternalIPAddress>` from a safety-validated UPnP SOAP response.
pub fn parse_upnp_external_ip_xml(xml: &[u8]) -> Result<Ipv4Addr, PortMapError> {
    let text = validate_upnp_xml_safety(xml)?;
    let raw = extract_xml_tag_text(text, "NewExternalIPAddress").ok_or_else(|| {
        PortMapError::ProtocolError("missing NewExternalIPAddress in SOAP response".to_owned())
    })?;
    raw.trim()
        .parse::<Ipv4Addr>()
        .map_err(|_| PortMapError::ProtocolError("invalid NewExternalIPAddress IPv4".to_owned()))
}

fn extract_xml_tag_text<'a>(xml: &'a str, tag_name: &str) -> Option<&'a str> {
    let lower = xml.to_ascii_lowercase();
    let needle = tag_name.to_ascii_lowercase();
    let mut pos = 0;
    while let Some(rel_lt) = lower[pos..].find('<') {
        let lt = pos + rel_lt;
        let gt = lt + 1 + lower[lt + 1..].find('>')?;
        let open_inner = lower[lt + 1..gt].trim();
        // Match `<tagName>` or `<prefix:tagName ...>`.
        let open_name = open_inner.split_ascii_whitespace().next().unwrap_or("");
        let stripped = open_name.rsplit_once(':').map_or(open_name, |(_, n)| n);
        if stripped == needle && !open_inner.ends_with('/') {
            let content_start = gt + 1;
            let close_rel = lower[content_start..].find("</")?;
            let close_start = content_start + close_rel;
            return Some(&xml[content_start..close_start]);
        }
        pos = gt + 1;
    }
    None
}

// ---------------------------------------------------------------------------
// PCP (RFC 6887) & NAT-PMP (RFC 6886) Pure Packet Codecs
// ---------------------------------------------------------------------------

pub const PCP_MAP_REQ_BYTES: usize = 60;
pub const PCP_MAP_RESP_BYTES: usize = 60;
pub const NATPMP_MAP_REQ_BYTES: usize = 12;
pub const NATPMP_MAP_RESP_BYTES: usize = 16;
const PCP_VERSION: u8 = 2;
const PCP_OPCODE_MAP: u8 = 1;
const PCP_PROTO_UDP: u8 = 17;
const NATPMP_VERSION: u8 = 0;
const NATPMP_OPCODE_UDP_MAP: u8 = 1;

/// Encodes an RFC 6887 PCP MAP UDP request (60 bytes).
/// Note: `lifetime_secs == 0` is permitted ONLY by `encode_pcp_release_request` for explicit teardown.
pub fn encode_pcp_map_request(
    client_ip: Ipv4Addr,
    nonce: [u8; 12],
    internal_port: u16,
    suggested_external_port: u16,
    lifetime_secs: u32,
) -> Result<[u8; PCP_MAP_REQ_BYTES], PortMapError> {
    validate_port_mapping_request(internal_port, lifetime_secs)?;
    Ok(encode_pcp_map_raw(
        client_ip,
        nonce,
        internal_port,
        suggested_external_port,
        lifetime_secs,
    ))
}

#[must_use]
pub fn encode_pcp_release_request(
    client_ip: Ipv4Addr,
    nonce: [u8; 12],
    internal_port: u16,
) -> [u8; PCP_MAP_REQ_BYTES] {
    encode_pcp_map_raw(client_ip, nonce, internal_port, 0, 0)
}

fn encode_pcp_map_raw(
    client_ip: Ipv4Addr,
    nonce: [u8; 12],
    internal_port: u16,
    suggested_external_port: u16,
    lifetime_secs: u32,
) -> [u8; PCP_MAP_REQ_BYTES] {
    let mut buf = [0_u8; PCP_MAP_REQ_BYTES];
    buf[0] = PCP_VERSION;
    buf[1] = PCP_OPCODE_MAP;
    buf[4..8].copy_from_slice(&lifetime_secs.to_be_bytes());
    // Client IPv4 encoded as IPv4-mapped IPv6 (`::ffff:a.b.c.d`).
    buf[18] = 0xff;
    buf[19] = 0xff;
    buf[20..24].copy_from_slice(&client_ip.octets());
    // MAP opcode payload (36 bytes at offset 24..60).
    buf[24..36].copy_from_slice(&nonce);
    buf[36] = PCP_PROTO_UDP;
    buf[40..42].copy_from_slice(&internal_port.to_be_bytes());
    buf[42..44].copy_from_slice(&suggested_external_port.to_be_bytes());
    // Suggested external IP = `::ffff:0.0.0.0`.
    buf[54] = 0xff;
    buf[55] = 0xff;
    buf
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcpMapResponse {
    pub external_ip: Ipv4Addr,
    pub external_port: u16,
    pub lifetime_secs: u32,
}

pub fn decode_pcp_map_response(
    pkt: &[u8],
    expected_nonce: &[u8; 12],
    expected_internal_port: u16,
) -> Result<PcpMapResponse, PortMapError> {
    if pkt.len() < PCP_MAP_RESP_BYTES {
        return Err(PortMapError::ProtocolError("truncated PCP response".to_owned()));
    }
    if pkt[0] != PCP_VERSION || pkt[1] != (0x80 | PCP_OPCODE_MAP) {
        return Err(PortMapError::ProtocolError("unexpected PCP version/opcode".to_owned()));
    }
    let result_code = pkt[3];
    if result_code != 0 {
        return Err(PortMapError::ProtocolError(format!(
            "PCP server returned result code {result_code}"
        )));
    }
    let lifetime_secs = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    if lifetime_secs == 0 {
        return Err(PortMapError::ProtocolError(
            "PCP server returned 0 lifetime".to_owned(),
        ));
    }
    if &pkt[24..36] != expected_nonce {
        return Err(PortMapError::ProtocolError("PCP response nonce mismatch".to_owned()));
    }
    if pkt[36] != PCP_PROTO_UDP {
        return Err(PortMapError::ProtocolError("PCP response protocol mismatch".to_owned()));
    }
    let internal_port = u16::from_be_bytes([pkt[40], pkt[41]]);
    if internal_port != expected_internal_port {
        return Err(PortMapError::ProtocolError(
            "PCP response internal port mismatch".to_owned(),
        ));
    }
    let external_port = u16::from_be_bytes([pkt[42], pkt[43]]);
    if external_port == 0 {
        return Err(PortMapError::ProtocolError(
            "PCP server returned external port 0".to_owned(),
        ));
    }
    // Extract IPv4-mapped external IPv6 (`::ffff:a.b.c.d`).
    if pkt[44..54] != [0_u8; 10] || pkt[54] != 0xff || pkt[55] != 0xff {
        return Err(PortMapError::ProtocolError(
            "PCP external address is not IPv4-mapped".to_owned(),
        ));
    }
    let external_ip = Ipv4Addr::new(pkt[56], pkt[57], pkt[58], pkt[59]);
    Ok(PcpMapResponse {
        external_ip,
        external_port,
        lifetime_secs: lifetime_secs.min(PORT_MAPPING_LIFETIME_SECS),
    })
}

/// Encodes an RFC 6886 NAT-PMP UDP mapping request (12 bytes).
pub fn encode_natpmp_map_request(
    internal_port: u16,
    suggested_external_port: u16,
    lifetime_secs: u32,
) -> Result<[u8; NATPMP_MAP_REQ_BYTES], PortMapError> {
    validate_port_mapping_request(internal_port, lifetime_secs)?;
    Ok(encode_natpmp_map_raw(
        internal_port,
        suggested_external_port,
        lifetime_secs,
    ))
}

#[must_use]
pub fn encode_natpmp_release_request(internal_port: u16) -> [u8; NATPMP_MAP_REQ_BYTES] {
    encode_natpmp_map_raw(internal_port, 0, 0)
}

fn encode_natpmp_map_raw(
    internal_port: u16,
    suggested_external_port: u16,
    lifetime_secs: u32,
) -> [u8; NATPMP_MAP_REQ_BYTES] {
    let mut buf = [0_u8; NATPMP_MAP_REQ_BYTES];
    buf[0] = NATPMP_VERSION;
    buf[1] = NATPMP_OPCODE_UDP_MAP;
    buf[4..6].copy_from_slice(&internal_port.to_be_bytes());
    buf[6..8].copy_from_slice(&suggested_external_port.to_be_bytes());
    buf[8..12].copy_from_slice(&lifetime_secs.to_be_bytes());
    buf
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NatPmpMapResponse {
    pub external_port: u16,
    pub lifetime_secs: u32,
}

pub fn decode_natpmp_map_response(
    pkt: &[u8],
    expected_internal_port: u16,
) -> Result<NatPmpMapResponse, PortMapError> {
    if pkt.len() < NATPMP_MAP_RESP_BYTES {
        return Err(PortMapError::ProtocolError("truncated NAT-PMP response".to_owned()));
    }
    if pkt[0] != NATPMP_VERSION || pkt[1] != (0x80 | NATPMP_OPCODE_UDP_MAP) {
        return Err(PortMapError::ProtocolError(
            "unexpected NAT-PMP version/opcode".to_owned(),
        ));
    }
    let result_code = u16::from_be_bytes([pkt[2], pkt[3]]);
    if result_code != 0 {
        return Err(PortMapError::ProtocolError(format!(
            "NAT-PMP server returned error code {result_code}"
        )));
    }
    let internal_port = u16::from_be_bytes([pkt[8], pkt[9]]);
    if internal_port != expected_internal_port {
        return Err(PortMapError::ProtocolError(
            "NAT-PMP response internal port mismatch".to_owned(),
        ));
    }
    let external_port = u16::from_be_bytes([pkt[10], pkt[11]]);
    let lifetime_secs = u32::from_be_bytes([pkt[12], pkt[13], pkt[14], pkt[15]]);
    if external_port == 0 || lifetime_secs == 0 {
        return Err(PortMapError::ProtocolError(
            "NAT-PMP server returned 0 port/lifetime".to_owned(),
        ));
    }
    Ok(NatPmpMapResponse {
        external_port,
        lifetime_secs: lifetime_secs.min(PORT_MAPPING_LIFETIME_SECS),
    })
}

pub fn decode_natpmp_external_ip_response(pkt: &[u8]) -> Result<Ipv4Addr, PortMapError> {
    if pkt.len() < 12 || pkt[0] != NATPMP_VERSION || pkt[1] != 0x80 {
        return Err(PortMapError::ProtocolError(
            "invalid NAT-PMP external IP response".to_owned(),
        ));
    }
    let result_code = u16::from_be_bytes([pkt[2], pkt[3]]);
    if result_code != 0 {
        return Err(PortMapError::ProtocolError(format!(
            "NAT-PMP external IP error code {result_code}"
        )));
    }
    Ok(Ipv4Addr::new(pkt[8], pkt[9], pkt[10], pkt[11]))
}

// ---------------------------------------------------------------------------
// Direct IPv4 Socket Transport (Zero DNS, Zero 3xx Redirects, 2s Timeout, 64 KiB Cap)
// ---------------------------------------------------------------------------

fn udp_exchange_strict_gateway(
    gateway: SocketAddrV4,
    payload: &[u8],
    timeout: Duration,
) -> Result<Vec<u8>, PortMapError> {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|e| PortMapError::Io(e.to_string()))?;
    sock.set_read_timeout(Some(timeout))
        .map_err(|e| PortMapError::Io(e.to_string()))?;
    sock.set_write_timeout(Some(timeout))
        .map_err(|e| PortMapError::Io(e.to_string()))?;
    sock.send_to(payload, gateway)
        .map_err(|e| PortMapError::Io(e.to_string()))?;
    let mut buf = [0_u8; 256];
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(PortMapError::Io("gateway UDP response timed out".to_owned()));
        }
        let _ = sock.set_read_timeout(Some(deadline.saturating_duration_since(now)));
        let (n, from) = sock
            .recv_from(&mut buf)
            .map_err(|e| PortMapError::Io(e.to_string()))?;
        // Strict anti-spoofing: accept packets ONLY from the exact target gateway IP + port!
        if from == SocketAddr::V4(gateway) {
            return Ok(buf[..n].to_vec());
        }
    }
}

fn http_request_no_redirect_bounded(
    target: SocketAddrV4,
    request: &[u8],
    timeout: Duration,
) -> Result<(u16, Vec<u8>), PortMapError> {
    let deadline = std::time::Instant::now() + timeout;
    let mut stream = TcpStream::connect_timeout(&SocketAddr::V4(target), timeout)
        .map_err(|e| PortMapError::Io(e.to_string()))?;
    let rem_write = deadline.saturating_duration_since(std::time::Instant::now());
    if rem_write.is_zero() {
        return Err(PortMapError::Io("HTTP request timed out before write".to_owned()));
    }
    let _ = stream.set_write_timeout(Some(rem_write));
    stream
        .write_all(request)
        .map_err(|e| PortMapError::Io(e.to_string()))?;
    let _ = stream.flush();

    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0_u8; 4096];
    let cap = UPNP_MAX_XML_BYTES + 8 * 1024;
    loop {
        let now = std::time::Instant::now();
        if now >= deadline {
            return Err(PortMapError::Io("HTTP response read timed out".to_owned()));
        }
        let remaining = deadline.saturating_duration_since(now);
        let _ = stream.set_read_timeout(Some(remaining));
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if raw.len().saturating_add(n) > cap {
                    return Err(PortMapError::ResponseTooLarge);
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                return Err(PortMapError::Io("HTTP response read timed out".to_owned()));
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(PortMapError::Io(e.to_string())),
        }
    }
    parse_http_response_no_redirect(&raw)
}

fn parse_http_response_no_redirect(raw: &[u8]) -> Result<(u16, Vec<u8>), PortMapError> {
    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| PortMapError::ProtocolError("malformed HTTP response".to_owned()))?;
    let header_str = std::str::from_utf8(&raw[..sep])
        .map_err(|_| PortMapError::ProtocolError("non-UTF8 HTTP headers".to_owned()))?;
    let status_line = header_str
        .lines()
        .next()
        .ok_or_else(|| PortMapError::ProtocolError("empty HTTP status line".to_owned()))?;
    let code: u16 = status_line
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| PortMapError::ProtocolError("invalid HTTP status code".to_owned()))?;
    if (300..400).contains(&code) {
        return Err(PortMapError::RedirectForbidden(code));
    }
    let body = &raw[sep + 4..];
    if body.len() > UPNP_MAX_XML_BYTES {
        return Err(PortMapError::ResponseTooLarge);
    }
    Ok((code, body.to_vec()))
}

fn try_pcp_map_on_addr(
    gateway_sock: SocketAddrV4,
    internal_ip: Ipv4Addr,
    internal_port: u16,
    lifetime_secs: u32,
    timeout: Duration,
) -> Result<PortMappingLease, PortMapError> {
    try_pcp_map_on_addr_with_nonce(
        gateway_sock,
        internal_ip,
        internal_port,
        lifetime_secs,
        None,
        timeout,
    )
}

fn try_pcp_map_on_addr_with_nonce(
    gateway_sock: SocketAddrV4,
    internal_ip: Ipv4Addr,
    internal_port: u16,
    lifetime_secs: u32,
    existing_nonce: Option<[u8; 12]>,
    timeout: Duration,
) -> Result<PortMappingLease, PortMapError> {
    let nonce = match existing_nonce {
        Some(n) => n,
        None => {
            let mut n = [0_u8; 12];
            SystemRandom::new()
                .fill(&mut n)
                .map_err(|_| PortMapError::Io("CSPRNG failure".to_owned()))?;
            n
        }
    };
    let req = encode_pcp_map_request(
        internal_ip,
        nonce,
        internal_port,
        internal_port,
        lifetime_secs,
    )?;
    let resp_pkt = udp_exchange_strict_gateway(gateway_sock, &req, timeout)?;
    let resp = decode_pcp_map_response(&resp_pkt, &nonce, internal_port)?;
    Ok(PortMappingLease {
        protocol: PortMappingProtocol::Pcp,
        gateway_ip: *gateway_sock.ip(),
        internal_ip,
        internal_port,
        external_ip: resp.external_ip,
        external_port: resp.external_port,
        lifetime_secs: resp.lifetime_secs,
        pcp_nonce: Some(nonce),
        upnp_control: None,
    })
}

fn try_natpmp_map_on_addr(
    gateway_sock: SocketAddrV4,
    internal_ip: Ipv4Addr,
    internal_port: u16,
    lifetime_secs: u32,
    timeout: Duration,
) -> Result<PortMappingLease, PortMapError> {
    let ext_req = [NATPMP_VERSION, 0_u8];
    let ext_resp = udp_exchange_strict_gateway(gateway_sock, &ext_req, timeout)?;
    let external_ip = decode_natpmp_external_ip_response(&ext_resp)?;
    let map_req = encode_natpmp_map_request(internal_port, internal_port, lifetime_secs)?;
    let map_resp_pkt = udp_exchange_strict_gateway(gateway_sock, &map_req, timeout)?;
    let map_resp = decode_natpmp_map_response(&map_resp_pkt, internal_port)?;
    Ok(PortMappingLease {
        protocol: PortMappingProtocol::NatPmp,
        gateway_ip: *gateway_sock.ip(),
        internal_ip,
        internal_port,
        external_ip,
        external_port: map_resp.external_port,
        lifetime_secs: map_resp.lifetime_secs,
        pcp_nonce: None,
        upnp_control: None,
    })
}

fn upnp_add_and_fetch_external_ip(
    target: SocketAddrV4,
    control_path: &str,
    service_type: &str,
    internal_ip: Ipv4Addr,
    internal_port: u16,
    lifetime_secs: u32,
    timeout: Duration,
) -> Result<PortMappingLease, PortMapError> {
    validate_port_mapping_request(internal_port, lifetime_secs)?;
    let add_soap = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:AddPortMapping xmlns:u=\"{service_type}\">\
         <NewRemoteHost></NewRemoteHost>\
         <NewExternalPort>{internal_port}</NewExternalPort>\
         <NewProtocol>UDP</NewProtocol>\
         <NewInternalPort>{internal_port}</NewInternalPort>\
         <NewInternalClient>{internal_ip}</NewInternalClient>\
         <NewEnabled>1</NewEnabled>\
         <NewPortMappingDescription>MaNongIme</NewPortMappingDescription>\
         <NewLeaseDuration>{lifetime_secs}</NewLeaseDuration>\
         </u:AddPortMapping></s:Body></s:Envelope>"
    );
    let add_req = format!(
        "POST {control_path} HTTP/1.1\r\n\
         Host: {}:{}\r\n\
         Content-Type: text/xml; charset=\"utf-8\"\r\n\
         SOAPAction: \"{service_type}#AddPortMapping\"\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{add_soap}",
        target.ip(),
        target.port(),
        add_soap.len()
    );
    let (add_status, add_body) =
        match http_request_no_redirect_bounded(target, add_req.as_bytes(), timeout) {
            Ok(resp) => resp,
            Err(err) => {
                // Best-effort cleanup in case the router processed AddPortMapping before the
                // response timed out or failed framing validation.
                send_upnp_delete_port_mapping(
                    target,
                    control_path,
                    service_type,
                    internal_port,
                    Duration::from_millis(800),
                );
                return Err(err);
            }
        };
    if let Err(err) = validate_upnp_xml_safety(&add_body) {
        if (200..300).contains(&add_status) {
            send_upnp_delete_port_mapping(
                target,
                control_path,
                service_type,
                internal_port,
                Duration::from_millis(800),
            );
        }
        return Err(err);
    }
    if !(200..300).contains(&add_status) {
        return Err(PortMapError::ProtocolError(format!(
            "UPnP AddPortMapping returned HTTP {add_status}"
        )));
    }

    let ext_soap = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:GetExternalIPAddress xmlns:u=\"{service_type}\"></u:GetExternalIPAddress></s:Body></s:Envelope>"
    );
    let ext_req = format!(
        "POST {control_path} HTTP/1.1\r\n\
         Host: {}:{}\r\n\
         Content-Type: text/xml; charset=\"utf-8\"\r\n\
         SOAPAction: \"{service_type}#GetExternalIPAddress\"\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{ext_soap}",
        target.ip(),
        target.port(),
        ext_soap.len()
    );
    let ext_result = (|| -> Result<Ipv4Addr, PortMapError> {
        let (ext_status, ext_body) =
            http_request_no_redirect_bounded(target, ext_req.as_bytes(), timeout)?;
        if !(200..300).contains(&ext_status) {
            return Err(PortMapError::ProtocolError(format!(
                "UPnP GetExternalIPAddress returned HTTP {ext_status}"
            )));
        }
        parse_upnp_external_ip_xml(&ext_body)
    })();
    let external_ip = match ext_result {
        Ok(ip) => ip,
        Err(err) => {
            // Cleanup residual router mapping immediately if AddPortMapping succeeded but
            // GetExternalIPAddress failed.
            send_upnp_delete_port_mapping(
                target,
                control_path,
                service_type,
                internal_port,
                Duration::from_millis(800),
            );
            return Err(err);
        }
    };
    Ok(PortMappingLease {
        protocol: PortMappingProtocol::UpnpIgd,
        gateway_ip: *target.ip(),
        internal_ip,
        internal_port,
        external_ip,
        external_port: internal_port,
        lifetime_secs,
        pcp_nonce: None,
        upnp_control: Some((
            *target.ip(),
            target.port(),
            control_path.to_owned(),
            service_type.to_owned(),
        )),
    })
}

fn send_upnp_delete_port_mapping(
    target: SocketAddrV4,
    control_path: &str,
    service_type: &str,
    external_port: u16,
    timeout: Duration,
) {
    let del_soap = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:DeletePortMapping xmlns:u=\"{service_type}\">\
         <NewRemoteHost></NewRemoteHost>\
         <NewExternalPort>{external_port}</NewExternalPort>\
         <NewProtocol>UDP</NewProtocol>\
         </u:DeletePortMapping></s:Body></s:Envelope>"
    );
    let req = format!(
        "POST {control_path} HTTP/1.1\r\n\
         Host: {}:{}\r\n\
         Content-Type: text/xml; charset=\"utf-8\"\r\n\
         SOAPAction: \"{service_type}#DeletePortMapping\"\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{del_soap}",
        target.ip(),
        target.port(),
        del_soap.len()
    );
    let _ = http_request_no_redirect_bounded(target, req.as_bytes(), timeout);
}

fn discover_rfc1918_gateway_candidates(local_v4: Ipv4Addr) -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    if validate_rfc1918_gateway_ipv4(local_v4).is_ok() {
        let oct = local_v4.octets();
        for last_octet in [1_u8, 254_u8] {
            let candidate = Ipv4Addr::new(oct[0], oct[1], oct[2], last_octet);
            if candidate != local_v4
                && validate_rfc1918_gateway_ipv4(candidate).is_ok()
                && !out.contains(&candidate)
            {
                out.push(candidate);
            }
        }
    }
    out
}

/// Returns `true` for recoverable single-datagram receive errors (e.g. Windows `WSAEMSGSIZE`
/// `10040` when a rogue LAN peer sends an oversized UDP packet, or `EINTR`) so the SSDP loop
/// skips that packet instead of aborting discovery early.
fn is_ignorable_udp_datagram_err(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::Interrupted || err.raw_os_error() == Some(10040)
}

fn discover_upnp_via_ssdp(
    internal_ip: Ipv4Addr,
    timeout: Duration,
) -> Result<(Ipv4Addr, u16, String), PortMapError> {
    let sock = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0))
        .map_err(|e| PortMapError::Io(e.to_string()))?;
    let preferred_gateways = discover_rfc1918_gateway_candidates(internal_ip);
    let primary_gw = preferred_gateways.first().copied();
    let secondary_gw = preferred_gateways.get(1).copied();
    let msearch = b"M-SEARCH * HTTP/1.1\r\n\
                    HOST: 239.255.255.250:1900\r\n\
                    MAN: \"ssdp:discover\"\r\n\
                    MX: 1\r\n\
                    ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\r\n";
    sock.send_to(msearch, SSDP_MULTICAST_ADDR)
        .map_err(|e| PortMapError::Io(e.to_string()))?;
    let mut buf = [0_u8; 4096];
    let overall_deadline = std::time::Instant::now() + timeout;
    let mut secondary_fallback: Option<(Ipv4Addr, u16, String)> = None;
    let mut generic_fallback: Option<(Ipv4Addr, u16, String)> = None;
    let mut fallback_deadline: Option<std::time::Instant> = None;
    loop {
        let now = std::time::Instant::now();
        let effective_deadline = match fallback_deadline {
            Some(fb) => fb.min(overall_deadline),
            None => overall_deadline,
        };
        if now >= effective_deadline {
            break;
        }
        let _ = sock.set_read_timeout(Some(effective_deadline.saturating_duration_since(now)));
        let (n, from) = match sock.recv_from(&mut buf) {
            Ok(res) => res,
            Err(e) if is_ignorable_udp_datagram_err(&e) => continue,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(_) => break,
        };
        let SocketAddr::V4(src_v4) = from else {
            continue;
        };
        if validate_rfc1918_gateway_ipv4(*src_v4.ip()).is_err() {
            continue;
        }
        let Ok(resp_str) = std::str::from_utf8(&buf[..n]) else {
            continue;
        };
        for line in resp_str.lines() {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case("LOCATION") {
                    if let Ok(validated) = validate_ssdp_location_url(v.trim(), *src_v4.ip()) {
                        // Prefer same-subnet `.1` gateway immediately; hold `.254` and other
                        // RFC 1918 responders across the full `MX: 1` (1050ms) window so a rogue
                        // LAN device cannot race ahead of the real router.
                        if primary_gw == Some(*src_v4.ip()) {
                            return Ok(validated);
                        }
                        if secondary_gw == Some(*src_v4.ip()) {
                            if secondary_fallback.is_none() {
                                secondary_fallback = Some(validated);
                            }
                        } else if generic_fallback.is_none() {
                            generic_fallback = Some(validated);
                        }
                        if fallback_deadline.is_none() {
                            fallback_deadline =
                                Some(std::time::Instant::now() + Duration::from_millis(1_050));
                        }
                    }
                }
            }
        }
    }
    secondary_fallback.or(generic_fallback).ok_or_else(|| {
        PortMapError::Io("no valid RFC 1918 UPnP IGD found via SSDP".to_owned())
    })
}

/// Attempts `PCP -> NAT-PMP -> UPnP IGD` UDP mapping for `internal_port` (`>= 1024`) with a
/// bounded `1800s` lease, strictly requiring `Some(stun_public_ip)` to cross-check the mapped
/// external IP and immediately releasing the lease if double NAT / CGNAT is detected!
pub fn acquire_verified_udp_port_mapping(
    internal_ip: Ipv4Addr,
    internal_port: u16,
    stun_public_ip: Option<Ipv4Addr>,
) -> Result<PortMappingLease, PortMapError> {
    validate_port_mapping_request(internal_port, PORT_MAPPING_LIFETIME_SECS)?;
    validate_rfc1918_gateway_ipv4(internal_ip)?;
    let stun_ip = stun_public_ip.ok_or_else(|| {
        PortMapError::DoubleNatOrCgnat(
            "dual-node STUN public IPv4 is required before requesting router port mapping"
                .to_owned(),
        )
    })?;

    let gateways = discover_rfc1918_gateway_candidates(internal_ip);
    let mut acquired: Option<PortMappingLease> = None;

    // 1. PCP (RFC 6887) -> 2. NAT-PMP (RFC 6886)
    for gw in &gateways {
        let gw_sock = SocketAddrV4::new(*gw, PCP_NATPMP_UDP_PORT);
        if let Ok(lease) = try_pcp_map_on_addr(
            gw_sock,
            internal_ip,
            internal_port,
            PORT_MAPPING_LIFETIME_SECS,
            PORT_MAPPING_IO_TIMEOUT,
        ) {
            acquired = Some(lease);
            break;
        }
        if let Ok(lease) = try_natpmp_map_on_addr(
            gw_sock,
            internal_ip,
            internal_port,
            PORT_MAPPING_LIFETIME_SECS,
            PORT_MAPPING_IO_TIMEOUT,
        ) {
            acquired = Some(lease);
            break;
        }
    }

    // 3. UPnP IGD fallback (strict SSDP RFC 1918 source IP == LOCATION IP literal == controlURL IP).
    if acquired.is_none() {
        if let Ok((gw_ip, desc_port, desc_path)) =
            discover_upnp_via_ssdp(internal_ip, PORT_MAPPING_IO_TIMEOUT)
        {
            let desc_req = format!(
                "GET {desc_path} HTTP/1.1\r\nHost: {gw_ip}:{desc_port}\r\nConnection: close\r\n\r\n"
            );
            if let Ok((status, body)) = http_request_no_redirect_bounded(
                SocketAddrV4::new(gw_ip, desc_port),
                desc_req.as_bytes(),
                PORT_MAPPING_IO_TIMEOUT,
            ) {
                if (200..300).contains(&status) {
                    if let Ok((service_type, raw_ctrl)) = parse_upnp_igd_control_url(&body) {
                        if let Ok((ctrl_ip, ctrl_port, ctrl_path)) =
                            validate_upnp_control_url(&raw_ctrl, gw_ip, desc_port)
                        {
                            if let Ok(lease) = upnp_add_and_fetch_external_ip(
                                SocketAddrV4::new(ctrl_ip, ctrl_port),
                                &ctrl_path,
                                &service_type,
                                internal_ip,
                                internal_port,
                                PORT_MAPPING_LIFETIME_SECS,
                                PORT_MAPPING_IO_TIMEOUT,
                            ) {
                                acquired = Some(lease);
                            }
                        }
                    }
                }
            }
        }
    }

    let lease = acquired.ok_or_else(|| {
        PortMapError::Io("router does not support PCP, NAT-PMP, or UPnP IGD".to_owned())
    })?;
    if let Err(err) = validate_mapped_external_ip_against_stun(lease.external_ip, Some(stun_ip)) {
        release_udp_port_mapping(&lease);
        return Err(err);
    }
    Ok(lease)
}

/// Renews an existing verified UDP port mapping lease, reusing the exact RFC 6887 PCP 96-bit
/// mapping nonce when `lease.protocol == PortMappingProtocol::Pcp`.
pub fn renew_verified_udp_port_mapping(
    existing: &PortMappingLease,
    stun_public_ip: Option<Ipv4Addr>,
) -> Result<PortMappingLease, PortMapError> {
    validate_port_mapping_request(existing.internal_port, PORT_MAPPING_LIFETIME_SECS)?;
    validate_rfc1918_gateway_ipv4(existing.internal_ip)?;
    let stun_ip = stun_public_ip.ok_or_else(|| {
        PortMapError::DoubleNatOrCgnat(
            "dual-node STUN public IPv4 is required before renewing router port mapping".to_owned(),
        )
    })?;
    let renewed = match existing.protocol {
        PortMappingProtocol::Pcp => try_pcp_map_on_addr_with_nonce(
            SocketAddrV4::new(existing.gateway_ip, PCP_NATPMP_UDP_PORT),
            existing.internal_ip,
            existing.internal_port,
            PORT_MAPPING_LIFETIME_SECS,
            existing.pcp_nonce,
            PORT_MAPPING_IO_TIMEOUT,
        )?,
        PortMappingProtocol::NatPmp => try_natpmp_map_on_addr(
            SocketAddrV4::new(existing.gateway_ip, PCP_NATPMP_UDP_PORT),
            existing.internal_ip,
            existing.internal_port,
            PORT_MAPPING_LIFETIME_SECS,
            PORT_MAPPING_IO_TIMEOUT,
        )?,
        PortMappingProtocol::UpnpIgd => {
            let Some((ip, port, ref path, ref service_type)) = existing.upnp_control else {
                return Err(PortMapError::ProtocolError(
                    "missing UPnP control metadata for renewal".to_owned(),
                ));
            };
            upnp_add_and_fetch_external_ip(
                SocketAddrV4::new(ip, port),
                path,
                service_type,
                existing.internal_ip,
                existing.internal_port,
                PORT_MAPPING_LIFETIME_SECS,
                PORT_MAPPING_IO_TIMEOUT,
            )?
        }
    };
    if let Err(err) = validate_mapped_external_ip_against_stun(renewed.external_ip, Some(stun_ip)) {
        release_udp_port_mapping(&renewed);
        return Err(err);
    }
    Ok(renewed)
}

/// Actively releases a previously acquired router UDP mapping (best-effort, 2s bounded).
pub fn release_udp_port_mapping(lease: &PortMappingLease) {
    match lease.protocol {
        PortMappingProtocol::Pcp => {
            if let Some(nonce) = lease.pcp_nonce {
                let pkt =
                    encode_pcp_release_request(lease.internal_ip, nonce, lease.internal_port);
                let _ = udp_exchange_strict_gateway(
                    SocketAddrV4::new(lease.gateway_ip, PCP_NATPMP_UDP_PORT),
                    &pkt,
                    Duration::from_millis(800),
                );
            }
        }
        PortMappingProtocol::NatPmp => {
            let pkt = encode_natpmp_release_request(lease.internal_port);
            let _ = udp_exchange_strict_gateway(
                SocketAddrV4::new(lease.gateway_ip, PCP_NATPMP_UDP_PORT),
                &pkt,
                Duration::from_millis(800),
            );
        }
        PortMappingProtocol::UpnpIgd => {
            if let Some((ip, port, ref path, ref service_type)) = lease.upnp_control {
                send_upnp_delete_port_mapping(
                    SocketAddrV4::new(ip, port),
                    path,
                    service_type,
                    lease.external_port,
                    Duration::from_millis(800),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn port_mapping_request_rejects_low_ports_and_permanent_lease_zero() {
        assert!(validate_port_mapping_request(80, 1800).is_err());
        assert!(validate_port_mapping_request(1023, 1800).is_err());
        assert!(validate_port_mapping_request(41890, 0).is_err());
        assert!(validate_port_mapping_request(41890, 1801).is_err());
        assert!(validate_port_mapping_request(1024, 1800).is_ok());
        assert!(validate_port_mapping_request(41890, 1800).is_ok());
    }

    #[test]
    fn ssdp_and_control_url_block_ssrf_dns_userinfo_redirects_crlf_and_protocol_relative() {
        let gw = Ipv4Addr::new(192, 168, 1, 1);
        assert_eq!(
            validate_ssdp_location_url("http://192.168.1.1:5000/rootDesc.xml", gw).unwrap(),
            (gw, 5000, "/rootDesc.xml".to_owned())
        );

        // Reject non-RFC1918 gateways (loopback, APIPA, 198.18/15, CGNAT, public).
        for bad_gw in [
            Ipv4Addr::new(127, 0, 0, 1),
            Ipv4Addr::new(169, 254, 169, 254),
            Ipv4Addr::new(198, 18, 0, 1),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::new(8, 8, 8, 8),
        ] {
            assert!(validate_rfc1918_gateway_ipv4(bad_gw).is_err());
            assert!(
                validate_ssdp_location_url(&format!("http://{bad_gw}:5000/desc.xml"), bad_gw)
                    .is_err()
            );
        }

        // Reject SSRF host mismatch, DNS hostname, https, userinfo, CRLF, fragment, `//`.
        for bad_loc in [
            "http://192.168.1.2:5000/rootDesc.xml",
            "http://router.local:5000/rootDesc.xml",
            "https://192.168.1.1:5000/rootDesc.xml",
            "http://user@192.168.1.1:5000/rootDesc.xml",
            "http://192.168.1.1:5000/rootDesc.xml#frag",
            "http://192.168.1.1:5000/a\r\nX-Inject: 1",
            "http://192.168.1.1:5000//evil.com/x",
        ] {
            assert!(
                validate_ssdp_location_url(bad_loc, gw).is_err(),
                "must reject {bad_loc:?}"
            );
        }

        // controlURL strict checks: single `/` ok, protocol-relative `//evil.com`, whitespace/CRLF/`#` blocked!
        assert_eq!(
            validate_upnp_control_url("/ctl/IPConn", gw, 5000).unwrap(),
            (gw, 5000, "/ctl/IPConn".to_owned())
        );
        assert_eq!(
            validate_upnp_control_url("http://192.168.1.1:5001/ctl/IPConn", gw, 5000).unwrap(),
            (gw, 5001, "/ctl/IPConn".to_owned())
        );
        for bad_ctrl in [
            "//evil.com/ctl/IPConn",
            "/ctl/IPConn#frag",
            "/ctl/IPConn HTTP/1.1\r\nHost: evil",
            "/ctl/IPConn\0",
            "http://10.0.0.1:5000/ctl/IPConn",
            "http://evil.example/ctl/IPConn",
            "https://192.168.1.1:5000/ctl/IPConn",
        ] {
            assert!(
                validate_upnp_control_url(bad_ctrl, gw, 5000).is_err(),
                "must reject controlURL {bad_ctrl:?}"
            );
        }
    }

    #[test]
    fn xml_safety_blocks_xxe_doctype_entity_oversize_and_deep_nesting() {
        let xxe = b"<?xml version=\"1.0\"?><!DOCTYPE foo [<!ENTITY xxe SYSTEM \"file:///etc/passwd\">]><root/>";
        assert!(matches!(
            validate_upnp_xml_safety(xxe),
            Err(PortMapError::UnsafeXml(_))
        ));
        let entity_only = b"<root><!EnTiTy boom \"lol\"></root>";
        assert!(matches!(
            validate_upnp_xml_safety(entity_only),
            Err(PortMapError::UnsafeXml(_))
        ));
        let oversize = vec![b'a'; UPNP_MAX_XML_BYTES + 1];
        assert_eq!(
            validate_upnp_xml_safety(&oversize),
            Err(PortMapError::ResponseTooLarge)
        );
        let mut deep = String::new();
        for _ in 0..=UPNP_MAX_XML_DEPTH {
            deep.push_str("<a>");
        }
        for _ in 0..=UPNP_MAX_XML_DEPTH {
            deep.push_str("</a>");
        }
        assert!(matches!(
            validate_upnp_xml_safety(deep.as_bytes()),
            Err(PortMapError::UnsafeXml(_))
        ));

        let valid_igd = br#"<?xml version="1.0"?>
        <root><device><deviceList><device><serviceList>
          <service>
            <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
            <controlURL>/ctl/IPConn</controlURL>
          </service>
        </serviceList></device></deviceList></device></root>"#;
        assert_eq!(
            parse_upnp_igd_control_url(valid_igd).unwrap(),
            (
                "urn:schemas-upnp-org:service:WANIPConnection:1".to_owned(),
                "/ctl/IPConn".to_owned()
            )
        );
    }

    #[test]
    fn double_nat_and_cgnat_cross_check_rejects_mismatched_or_private_external_ip() {
        let pub_a = Ipv4Addr::new(203, 0, 113, 10);
        let pub_b = Ipv4Addr::new(198, 51, 100, 20);
        assert_eq!(
            validate_mapped_external_ip_against_stun(pub_a, Some(pub_a)).unwrap(),
            pub_a
        );
        assert!(matches!(
            validate_mapped_external_ip_against_stun(pub_a, Some(pub_b)),
            Err(PortMapError::DoubleNatOrCgnat(_))
        ));
        assert!(matches!(
            validate_mapped_external_ip_against_stun(pub_a, None),
            Err(PortMapError::DoubleNatOrCgnat(_))
        ));
        assert!(matches!(
            acquire_verified_udp_port_mapping(Ipv4Addr::new(192, 168, 1, 50), 41890, None),
            Err(PortMapError::DoubleNatOrCgnat(_))
        ));
        for bad in [
            Ipv4Addr::new(100, 64, 1, 2),
            Ipv4Addr::new(192, 168, 0, 2),
            Ipv4Addr::new(10, 0, 0, 5),
            Ipv4Addr::new(198, 18, 0, 2),
            Ipv4Addr::new(127, 0, 0, 1),
        ] {
            assert!(matches!(
                validate_mapped_external_ip_against_stun(bad, Some(bad)),
                Err(PortMapError::DoubleNatOrCgnat(_))
            ));
        }
    }

    #[test]
    fn upnp_add_success_followed_by_get_external_ip_failure_triggers_delete_cleanup() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = match listener.local_addr().unwrap() {
            SocketAddr::V4(v4) => v4,
            SocketAddr::V6(_) => unreachable!(),
        };
        let actions = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let actions_srv = std::sync::Arc::clone(&actions);
        let srv = std::thread::spawn(move || {
            for idx in 0..3 {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0_u8; 2048];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.contains("#AddPortMapping") {
                    actions_srv.lock().unwrap().push("AddPortMapping".to_owned());
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n<ok/>  ",
                    );
                } else if req.contains("#GetExternalIPAddress") {
                    actions_srv
                        .lock()
                        .unwrap()
                        .push("GetExternalIPAddress".to_owned());
                    let _ = s.write_all(
                        b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 9\r\nConnection: close\r\n\r\n<fault/> ",
                    );
                } else if req.contains("#DeletePortMapping") {
                    actions_srv
                        .lock()
                        .unwrap()
                        .push("DeletePortMapping".to_owned());
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\n<ok/>  ",
                    );
                } else {
                    panic!("unexpected SOAP request #{idx}: {req}");
                }
            }
        });
        let res = upnp_add_and_fetch_external_ip(
            addr,
            "/ctl/IPConn",
            "urn:schemas-upnp-org:service:WANIPConnection:1",
            Ipv4Addr::new(192, 168, 1, 50),
            41890,
            1800,
            Duration::from_secs(2),
        );
        assert!(res.is_err());
        srv.join().unwrap();
        assert_eq!(
            *actions.lock().unwrap(),
            vec![
                "AddPortMapping".to_owned(),
                "GetExternalIPAddress".to_owned(),
                "DeletePortMapping".to_owned(),
            ]
        );
    }

    #[test]
    fn http_client_rejects_3xx_redirects_and_pcp_natpmp_ignore_spoofed_gateway_packets() {
        // 1. HTTP 302 redirect MUST be rejected without following!
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = match listener.local_addr().unwrap() {
            SocketAddr::V4(v4) => v4,
            SocketAddr::V6(_) => unreachable!(),
        };
        let srv = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0_u8; 512];
            let _ = s.read(&mut buf);
            let _ = s.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data/\r\nContent-Length: 0\r\n\r\n",
            );
        });
        let res = http_request_no_redirect_bounded(
            addr,
            b"GET /rootDesc.xml HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            Duration::from_secs(2),
        );
        assert_eq!(res, Err(PortMapError::RedirectForbidden(302)));
        srv.join().unwrap();

        // 2. PCP mock server on loopback + spoofed third-party UDP sender dropped.
        let gw_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let gw_addr = match gw_sock.local_addr().unwrap() {
            SocketAddr::V4(v4) => v4,
            SocketAddr::V6(_) => unreachable!(),
        };
        let spoofer = UdpSocket::bind("127.0.0.1:0").unwrap();
        let pcp_srv = std::thread::spawn(move || {
            let mut buf = [0_u8; 128];
            let (n, from) = gw_sock.recv_from(&mut buf).unwrap();
            assert_eq!(n, PCP_MAP_REQ_BYTES);
            // Send a spoofed bogus packet from a different port first -> client must ignore it!
            let _ = spoofer.send_to(&[0xFF; 60], from);
            std::thread::sleep(Duration::from_millis(15));
            let mut resp = [0_u8; PCP_MAP_RESP_BYTES];
            resp[0] = PCP_VERSION;
            resp[1] = 0x80 | PCP_OPCODE_MAP;
            resp[3] = 0; // SUCCESS
            resp[4..8].copy_from_slice(&1800_u32.to_be_bytes());
            resp[24..36].copy_from_slice(&buf[24..36]); // echo nonce
            resp[36] = PCP_PROTO_UDP;
            resp[40..42].copy_from_slice(&buf[40..42]); // echo internal port
            resp[42..44].copy_from_slice(&41890_u16.to_be_bytes());
            resp[54] = 0xff;
            resp[55] = 0xff;
            resp[56..60].copy_from_slice(&[203, 0, 113, 77]);
            let _ = gw_sock.send_to(&resp, from);
        });
        let lease = try_pcp_map_on_addr(
            gw_addr,
            Ipv4Addr::new(192, 168, 1, 50),
            41890,
            1800,
            Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(lease.protocol, PortMappingProtocol::Pcp);
        assert_eq!(lease.external_ip, Ipv4Addr::new(203, 0, 113, 77));
        assert_eq!(lease.external_port, 41890);
        assert_eq!(lease.lifetime_secs, 1800);
        pcp_srv.join().unwrap();

        // 3. NAT-PMP codec roundtrip + error code rejection.
        let nat_req = encode_natpmp_map_request(41890, 41890, 1800).unwrap();
        assert_eq!(nat_req[0], 0);
        assert_eq!(nat_req[1], 1);
        let mut nat_resp = [0_u8; NATPMP_MAP_RESP_BYTES];
        nat_resp[0] = 0;
        nat_resp[1] = 0x81;
        nat_resp[8..10].copy_from_slice(&41890_u16.to_be_bytes());
        nat_resp[10..12].copy_from_slice(&41890_u16.to_be_bytes());
        nat_resp[12..16].copy_from_slice(&1800_u32.to_be_bytes());
        let parsed = decode_natpmp_map_response(&nat_resp, 41890).unwrap();
        assert_eq!(parsed.external_port, 41890);
        assert_eq!(parsed.lifetime_secs, 1800);
        nat_resp[3] = 3; // network failure
        assert!(decode_natpmp_map_response(&nat_resp, 41890).is_err());
    }

    #[test]
    fn non_ascii_urls_never_panic_on_byte_slice_and_are_rejected() {
        let gw = Ipv4Addr::new(192, 168, 1, 1);
        for non_ascii in [
            "aaaaaaé",
            "éhttp://192.168.1.1:5000/rootDesc.xml",
            "http://192.168.1.1:5000/rootDescé.xml",
            "/ctl/IPConn\u{00e9}",
            "中文://192.168.1.1/x",
        ] {
            assert!(
                validate_ssdp_location_url(non_ascii, gw).is_err(),
                "non-ASCII LOCATION must fail cleanly without panicking: {non_ascii:?}"
            );
            assert!(
                validate_upnp_control_url(non_ascii, gw, 5000).is_err(),
                "non-ASCII controlURL must fail cleanly without panicking: {non_ascii:?}"
            );
        }
    }

    #[test]
    fn http_client_enforces_total_deadline_against_slowloris_drip_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = match listener.local_addr().unwrap() {
            SocketAddr::V4(v4) => v4,
            SocketAddr::V6(_) => unreachable!(),
        };
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_srv = std::sync::Arc::clone(&stop);
        let srv = std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut req_buf = [0_u8; 512];
                let _ = s.read(&mut req_buf);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
                // Drip 1 byte every 40ms (faster than per-read timeout, slower than total deadline).
                for _ in 0..40 {
                    if stop_srv.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    if s.write_all(b"a").is_err() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(40));
                }
            }
        });
        let started = std::time::Instant::now();
        let res = http_request_no_redirect_bounded(
            addr,
            b"GET /rootDesc.xml HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            Duration::from_millis(220),
        );
        let elapsed = started.elapsed();
        stop.store(true, std::sync::atomic::Ordering::Release);
        assert!(
            matches!(res, Err(PortMapError::Io(_))),
            "Slowloris drip server must time out by total deadline, got {res:?}"
        );
        assert!(
            elapsed < Duration::from_millis(750),
            "total deadline must prevent Slowloris hang, took {elapsed:?}"
        );
        srv.join().unwrap();
    }

    #[test]
    fn upnp_add_with_unsafe_doctype_response_triggers_delete_cleanup() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = match listener.local_addr().unwrap() {
            SocketAddr::V4(v4) => v4,
            SocketAddr::V6(_) => unreachable!(),
        };
        let actions = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let actions_srv = std::sync::Arc::clone(&actions);
        let srv = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut s, _) = listener.accept().unwrap();
                let mut buf = [0_u8; 2048];
                let n = s.read(&mut buf).unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.contains("#AddPortMapping") {
                    actions_srv.lock().unwrap().push("AddPortMapping".to_owned());
                    let body = b"<!DOCTYPE evil><ok/>";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.write_all(body);
                } else if req.contains("#DeletePortMapping") {
                    actions_srv
                        .lock()
                        .unwrap()
                        .push("DeletePortMapping".to_owned());
                    let _ = s.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n<ok/>",
                    );
                }
            }
        });
        let res = upnp_add_and_fetch_external_ip(
            addr,
            "/ctl/IPConn",
            "urn:schemas-upnp-org:service:WANIPConnection:1",
            Ipv4Addr::new(192, 168, 1, 50),
            41890,
            1800,
            Duration::from_secs(2),
        );
        assert!(matches!(res, Err(PortMapError::UnsafeXml(_))));
        srv.join().unwrap();
        assert_eq!(
            *actions.lock().unwrap(),
            vec![
                "AddPortMapping".to_owned(),
                "DeletePortMapping".to_owned(),
            ]
        );
    }

    #[test]
    fn pcp_renewal_reuses_same_nonce_and_gateway_candidates_prefer_dot1_then_dot254() {
        assert_eq!(
            discover_rfc1918_gateway_candidates(Ipv4Addr::new(192, 168, 50, 12)),
            vec![
                Ipv4Addr::new(192, 168, 50, 1),
                Ipv4Addr::new(192, 168, 50, 254),
            ]
        );
        assert!(is_ignorable_udp_datagram_err(
            &std::io::Error::from_raw_os_error(10040)
        ));

        let gw_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let gw_addr = match gw_sock.local_addr().unwrap() {
            SocketAddr::V4(v4) => v4,
            SocketAddr::V6(_) => unreachable!(),
        };
        let seen_nonces = std::sync::Arc::new(std::sync::Mutex::new(Vec::<[u8; 12]>::new()));
        let seen_srv = std::sync::Arc::clone(&seen_nonces);
        let pcp_srv = std::thread::spawn(move || {
            let mut buf = [0_u8; 128];
            for _ in 0..2 {
                let (n, from) = gw_sock.recv_from(&mut buf).unwrap();
                assert_eq!(n, PCP_MAP_REQ_BYTES);
                let mut nonce = [0_u8; 12];
                nonce.copy_from_slice(&buf[24..36]);
                seen_srv.lock().unwrap().push(nonce);
                let mut resp = [0_u8; PCP_MAP_RESP_BYTES];
                resp[0] = PCP_VERSION;
                resp[1] = 0x80 | PCP_OPCODE_MAP;
                resp[3] = 0;
                resp[4..8].copy_from_slice(&1800_u32.to_be_bytes());
                resp[24..36].copy_from_slice(&nonce);
                resp[36] = PCP_PROTO_UDP;
                resp[40..42].copy_from_slice(&buf[40..42]);
                resp[42..44].copy_from_slice(&41890_u16.to_be_bytes());
                resp[54] = 0xff;
                resp[55] = 0xff;
                resp[56..60].copy_from_slice(&[203, 0, 113, 88]);
                let _ = gw_sock.send_to(&resp, from);
            }
        });
        let lease1 = try_pcp_map_on_addr(
            gw_addr,
            Ipv4Addr::new(192, 168, 1, 50),
            41890,
            1800,
            Duration::from_secs(2),
        )
        .unwrap();
        let lease2 = try_pcp_map_on_addr_with_nonce(
            gw_addr,
            Ipv4Addr::new(192, 168, 1, 50),
            41890,
            1800,
            lease1.pcp_nonce,
            Duration::from_secs(2),
        )
        .unwrap();
        pcp_srv.join().unwrap();
        let nonces = seen_nonces.lock().unwrap();
        assert_eq!(nonces.len(), 2);
        assert_eq!(nonces[0], nonces[1], "PCP renewal must reuse the exact same 96-bit nonce");
        assert_eq!(lease1.pcp_nonce, lease2.pcp_nonce);
    }
}
