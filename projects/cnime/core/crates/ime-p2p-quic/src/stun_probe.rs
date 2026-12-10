#![forbid(unsafe_code)]

use std::fmt::{self, Display, Formatter};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::time::timeout;

use crate::crypto::sha384_bytes;

pub const STUN_REQ_MAGIC: &[u8; 4] = b"CNST";
pub const STUN_RESP_MAGIC: &[u8; 4] = b"CNSR";
pub const STUN_REQ_BYTES: usize = 32;
pub const STUN_RESP_BYTES: usize = 60;
pub const STUN_VERSION: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StunError {
    InvalidLength(usize),
    InvalidMagic,
    InvalidFamily(u8),
    InvalidAddress,
    IntegrityMismatch,
    TransactionMismatch,
    Io(String),
    Timeout,
}

impl Display for StunError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength(n) => write!(f, "invalid STUN-lite packet length: {n}"),
            Self::InvalidMagic => write!(f, "invalid STUN-lite magic"),
            Self::InvalidFamily(fam) => write!(f, "invalid address family: {fam}"),
            Self::InvalidAddress => write!(f, "invalid reflected STUN-lite socket address"),
            Self::IntegrityMismatch => write!(f, "STUN-lite SHA-384 tag mismatch"),
            Self::TransactionMismatch => write!(f, "STUN-lite transaction id mismatch"),
            Self::Io(msg) => write!(f, "STUN-lite IO error: {msg}"),
            Self::Timeout => write!(f, "STUN-lite probe timed out"),
        }
    }
}

impl std::error::Error for StunError {}

#[must_use]
pub fn encode_probe_request(tx_id: [u8; 16]) -> [u8; STUN_REQ_BYTES] {
    let mut buf = [0_u8; STUN_REQ_BYTES];
    buf[0..4].copy_from_slice(STUN_REQ_MAGIC);
    buf[4] = STUN_VERSION;
    buf[8..24].copy_from_slice(&tx_id);
    buf
}

/// Encodes a stateless 60-byte STUN-lite UDP reflection response.
///
/// Security note: the 20-byte `SHA-384(header || "CNST")` suffix is an unkeyed transport
/// corruption checksum (analogous to RFC 5389 FINGERPRINT), NOT a cryptographic MAC. Endpoint
/// spoofing cannot compromise confidentiality or integrity because the actual P2P connection
/// enforces mutual ML-DSA-87 + ML-KEM-1024 authentication and falls back locally on failure.
#[must_use]
pub fn encode_probe_response(observed: SocketAddr, tx_id: [u8; 16]) -> [u8; STUN_RESP_BYTES] {
    let mut buf = [0_u8; STUN_RESP_BYTES];
    buf[0..4].copy_from_slice(STUN_RESP_MAGIC);
    match observed.ip() {
        IpAddr::V4(v4) => {
            buf[4] = 4;
            buf[8..12].copy_from_slice(&v4.octets());
        }
        IpAddr::V6(v6) => {
            buf[4] = 6;
            buf[8..24].copy_from_slice(&v6.octets());
        }
    }
    buf[5..7].copy_from_slice(&observed.port().to_be_bytes());
    buf[24..40].copy_from_slice(&tx_id);

    let mut mac_input = [0_u8; 44];
    mac_input[0..40].copy_from_slice(&buf[0..40]);
    mac_input[40..44].copy_from_slice(STUN_REQ_MAGIC);
    let digest = sha384_bytes(&mac_input);
    buf[40..60].copy_from_slice(&digest[..20]);
    buf
}

pub fn decode_probe_response(
    raw: &[u8],
    expected_tx_id: &[u8; 16],
) -> Result<SocketAddr, StunError> {
    if raw.len() != STUN_RESP_BYTES {
        return Err(StunError::InvalidLength(raw.len()));
    }
    if &raw[0..4] != STUN_RESP_MAGIC {
        return Err(StunError::InvalidMagic);
    }
    let mut mac_input = [0_u8; 44];
    mac_input[0..40].copy_from_slice(&raw[0..40]);
    mac_input[40..44].copy_from_slice(STUN_REQ_MAGIC);
    let expected_tag = sha384_bytes(&mac_input);
    if raw[40..60] != expected_tag[..20] {
        return Err(StunError::IntegrityMismatch);
    }
    if &raw[24..40] != expected_tx_id {
        return Err(StunError::TransactionMismatch);
    }

    let port = u16::from_be_bytes([raw[5], raw[6]]);
    let ip = match raw[4] {
        4 => {
            let octets: [u8; 4] = raw[8..12].try_into().expect("4 bytes");
            IpAddr::V4(Ipv4Addr::from(octets))
        }
        6 => {
            let octets: [u8; 16] = raw[8..24].try_into().expect("16 bytes");
            IpAddr::V6(Ipv6Addr::from(octets))
        }
        other => return Err(StunError::InvalidFamily(other)),
    };
    if port == 0 || ip.is_unspecified() || ip.is_multicast() {
        return Err(StunError::InvalidAddress);
    }
    Ok(SocketAddr::new(ip, port))
}

fn normalize_sockaddr(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V4(_) => addr,
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => addr,
        },
    }
}

pub async fn probe_public_addr(
    socket: &UdpSocket,
    probe_server: SocketAddr,
    tx_id: [u8; 16],
    wait: Duration,
) -> Result<SocketAddr, StunError> {
    let req = encode_probe_request(tx_id);
    socket
        .send_to(&req, probe_server)
        .await
        .map_err(|e| StunError::Io(e.to_string()))?;
    let expected_from = normalize_sockaddr(probe_server);
    let deadline = Instant::now() + wait;
    let mut buf = [0_u8; 128];
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(StunError::Timeout);
        };
        let (n, from) = timeout(remaining, socket.recv_from(&mut buf))
            .await
            .map_err(|_| StunError::Timeout)?
            .map_err(|e| StunError::Io(e.to_string()))?;
        if normalize_sockaddr(from) != expected_from {
            continue;
        }
        if let Ok(observed) = decode_probe_response(&buf[..n], &tx_id) {
            return Ok(observed);
        }
    }
}
