#![forbid(unsafe_code)]

use std::fmt::{self, Display, Formatter};
use std::net::SocketAddr;

use aws_lc_rs::digest::{SHA384, digest};
use aws_lc_rs::hmac::{HMAC_SHA384, Key, sign, verify};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use quinn::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};

use crate::crypto::{MDNS_SECRET_BYTES, PlatformKind, SHA384_BYTES};
use crate::transport::{SyncEnvelope, TransportError};

pub const PAIRING_NONCE_BYTES: usize = 32;
pub const MAX_PAIRING_ENVELOPE_BYTES: usize = 16 * 1024;
const EKM_PAIRING_LABEL: &[u8] = b"cnime-pair-ekm-v2";
const SAS_DOMAIN_LABEL: &[u8] = b"cnime-sas-v2";
const PAIR_REQ_PROOF_DOMAIN: &[u8] = b"cnime-pair-req-v2";
const PAIR_ACK_PROOF_DOMAIN: &[u8] = b"cnime-pair-ack-v2";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingError {
    InvalidScheme,
    MissingField(&'static str),
    InvalidFingerprint,
    InvalidAddr,
    InvalidNonce,
    InvalidDeviceName,
    ProofMismatch,
    Rejected(String),
    Protocol(String),
}

impl Display for PairingError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScheme => write!(f, "invalid pairing URI scheme"),
            Self::MissingField(name) => write!(f, "missing pairing field: {name}"),
            Self::InvalidFingerprint => write!(f, "invalid SHA-384 fingerprint"),
            Self::InvalidAddr => write!(f, "invalid peer socket address"),
            Self::InvalidNonce => write!(f, "invalid pairing nonce"),
            Self::InvalidDeviceName => write!(f, "invalid pairing device name"),
            Self::ProofMismatch => write!(f, "pairing EKM proof verification failed"),
            Self::Rejected(reason) => write!(f, "pairing rejected: {reason}"),
            Self::Protocol(msg) => write!(f, "pairing protocol error: {msg}"),
        }
    }
}

impl std::error::Error for PairingError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrPairingTicket {
    pub fingerprint_sha384: [u8; SHA384_BYTES],
    pub addr: SocketAddr,
    pub nonce: [u8; PAIRING_NONCE_BYTES],
}

impl QrPairingTicket {
    #[must_use]
    pub fn to_uri(&self) -> String {
        let fp = URL_SAFE_NO_PAD.encode(self.fingerprint_sha384);
        let nonce = URL_SAFE_NO_PAD.encode(self.nonce);
        format!("cnime://pair?v=2&fp={fp}&addr={}&nonce={nonce}", self.addr)
    }

    pub fn from_uri(uri: &str) -> Result<Self, PairingError> {
        let trimmed = uri.trim();
        let rest = trimmed
            .strip_prefix("cnime://pair?")
            .ok_or(PairingError::InvalidScheme)?;
        let mut version_seen = false;
        let mut fp_raw: Option<&str> = None;
        let mut addr_raw: Option<&str> = None;
        let mut nonce_raw: Option<&str> = None;

        for pair in rest.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                return Err(PairingError::InvalidScheme);
            };
            match k {
                "v" => {
                    if version_seen || v != "2" {
                        return Err(PairingError::InvalidScheme);
                    }
                    version_seen = true;
                }
                "fp" => {
                    if fp_raw.replace(v).is_some() {
                        return Err(PairingError::InvalidFingerprint);
                    }
                }
                "addr" => {
                    if addr_raw.replace(v).is_some() {
                        return Err(PairingError::InvalidAddr);
                    }
                }
                "nonce" => {
                    if nonce_raw.replace(v).is_some() {
                        return Err(PairingError::InvalidNonce);
                    }
                }
                _ => {}
            }
        }
        if !version_seen {
            return Err(PairingError::InvalidScheme);
        }
        let fp_bytes = URL_SAFE_NO_PAD
            .decode(fp_raw.ok_or(PairingError::MissingField("fp"))?)
            .map_err(|_| PairingError::InvalidFingerprint)?;
        let fingerprint_sha384: [u8; SHA384_BYTES] = fp_bytes
            .try_into()
            .map_err(|_| PairingError::InvalidFingerprint)?;

        let addr: SocketAddr = addr_raw
            .ok_or(PairingError::MissingField("addr"))?
            .parse()
            .map_err(|_| PairingError::InvalidAddr)?;
        if addr.port() == 0 || addr.ip().is_unspecified() || addr.ip().is_multicast() {
            return Err(PairingError::InvalidAddr);
        }

        let nonce_bytes = URL_SAFE_NO_PAD
            .decode(nonce_raw.ok_or(PairingError::MissingField("nonce"))?)
            .map_err(|_| PairingError::InvalidNonce)?;
        let nonce: [u8; PAIRING_NONCE_BYTES] = nonce_bytes
            .try_into()
            .map_err(|_| PairingError::InvalidNonce)?;

        Ok(Self {
            fingerprint_sha384,
            addr,
            nonce,
        })
    }
}

pub(crate) fn is_disallowed_name_char(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{00AD}'
                | '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{2028}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{FEFF}'
        )
}

pub(crate) fn strip_disallowed_and_truncate(raw: &str, max_chars: usize) -> String {
    raw.chars()
        .filter(|ch| !is_disallowed_name_char(*ch))
        .take(max_chars)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// Strips Unicode control, BiDi, zero-width/format, and outer whitespace chars,
/// then enforces `1..=64` Unicode scalar chars.
pub fn sanitize_device_name(raw: &str) -> Result<String, PairingError> {
    let cleaned: String = raw
        .chars()
        .filter(|ch| !is_disallowed_name_char(*ch))
        .collect::<String>()
        .trim()
        .to_owned();
    let count = cleaned.chars().count();
    if !(1..=64).contains(&count) {
        return Err(PairingError::InvalidDeviceName);
    }
    Ok(cleaned)
}

pub fn export_pairing_ekm(
    conn: &Connection,
    nonce: &[u8; PAIRING_NONCE_BYTES],
) -> Result<[u8; SHA384_BYTES], TransportError> {
    let mut ekm = [0_u8; SHA384_BYTES];
    conn.export_keying_material(&mut ekm, EKM_PAIRING_LABEL, nonce)
        .map_err(|_| TransportError::Crypto("export_keying_material unavailable".to_owned()))?;
    Ok(ekm)
}

#[must_use]
pub fn derive_sas_code(
    ekm: &[u8; SHA384_BYTES],
    pc_fp48: &[u8; SHA384_BYTES],
    mobile_fp48: &[u8; SHA384_BYTES],
) -> String {
    let mut input = Vec::with_capacity(SAS_DOMAIN_LABEL.len() + SHA384_BYTES * 3);
    input.extend_from_slice(SAS_DOMAIN_LABEL);
    input.extend_from_slice(ekm);
    input.extend_from_slice(pc_fp48);
    input.extend_from_slice(mobile_fp48);
    let out = digest(&SHA384, &input);
    let bytes = out.as_ref();
    let raw = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    format!("{:06}", raw % 1_000_000)
}

#[must_use]
pub fn format_sas_grouped(sas: &str) -> String {
    if sas.len() == 6 && sas.is_ascii() {
        format!("{} {}", &sas[..3], &sas[3..])
    } else {
        sas.to_owned()
    }
}

#[must_use]
pub fn compute_pair_request_proof(
    nonce: &[u8; PAIRING_NONCE_BYTES],
    ekm: &[u8; SHA384_BYTES],
    mobile_fp48: &[u8; SHA384_BYTES],
    pc_fp48: &[u8; SHA384_BYTES],
) -> [u8; SHA384_BYTES] {
    let key = Key::new(HMAC_SHA384, nonce);
    let mut msg = Vec::with_capacity(PAIR_REQ_PROOF_DOMAIN.len() + SHA384_BYTES * 3);
    msg.extend_from_slice(PAIR_REQ_PROOF_DOMAIN);
    msg.extend_from_slice(ekm);
    msg.extend_from_slice(mobile_fp48);
    msg.extend_from_slice(pc_fp48);
    let tag = sign(&key, &msg);
    tag.as_ref()
        .try_into()
        .expect("HMAC-SHA384 tag must be 48 bytes")
}

pub fn verify_pair_request_proof(
    nonce: &[u8; PAIRING_NONCE_BYTES],
    ekm: &[u8; SHA384_BYTES],
    mobile_fp48: &[u8; SHA384_BYTES],
    pc_fp48: &[u8; SHA384_BYTES],
    proof: &[u8],
) -> Result<(), PairingError> {
    if proof.len() != SHA384_BYTES {
        return Err(PairingError::ProofMismatch);
    }
    let key = Key::new(HMAC_SHA384, nonce);
    let mut msg = Vec::with_capacity(PAIR_REQ_PROOF_DOMAIN.len() + SHA384_BYTES * 3);
    msg.extend_from_slice(PAIR_REQ_PROOF_DOMAIN);
    msg.extend_from_slice(ekm);
    msg.extend_from_slice(mobile_fp48);
    msg.extend_from_slice(pc_fp48);
    verify(&key, &msg, proof).map_err(|_| PairingError::ProofMismatch)
}

#[must_use]
pub fn compute_pair_ack_proof(
    nonce: &[u8; PAIRING_NONCE_BYTES],
    ekm: &[u8; SHA384_BYTES],
    pc_fp48: &[u8; SHA384_BYTES],
    mobile_fp48: &[u8; SHA384_BYTES],
) -> [u8; SHA384_BYTES] {
    let key = Key::new(HMAC_SHA384, nonce);
    let mut msg = Vec::with_capacity(PAIR_ACK_PROOF_DOMAIN.len() + SHA384_BYTES * 3);
    msg.extend_from_slice(PAIR_ACK_PROOF_DOMAIN);
    msg.extend_from_slice(ekm);
    msg.extend_from_slice(pc_fp48);
    msg.extend_from_slice(mobile_fp48);
    let tag = sign(&key, &msg);
    tag.as_ref()
        .try_into()
        .expect("HMAC-SHA384 tag must be 48 bytes")
}

pub fn verify_pair_ack_proof(
    nonce: &[u8; PAIRING_NONCE_BYTES],
    ekm: &[u8; SHA384_BYTES],
    pc_fp48: &[u8; SHA384_BYTES],
    mobile_fp48: &[u8; SHA384_BYTES],
    proof: &[u8],
) -> Result<(), PairingError> {
    if proof.len() != SHA384_BYTES {
        return Err(PairingError::ProofMismatch);
    }
    let key = Key::new(HMAC_SHA384, nonce);
    let mut msg = Vec::with_capacity(PAIR_ACK_PROOF_DOMAIN.len() + SHA384_BYTES * 3);
    msg.extend_from_slice(PAIR_ACK_PROOF_DOMAIN);
    msg.extend_from_slice(ekm);
    msg.extend_from_slice(pc_fp48);
    msg.extend_from_slice(mobile_fp48);
    verify(&key, &msg, proof).map_err(|_| PairingError::ProofMismatch)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequestV2 {
    pub device_id_hex: String,
    pub device_name: String,
    pub platform: PlatformKind,
    pub proof_b64: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairAckV2 {
    pub accepted: bool,
    pub pc_device_id_hex: String,
    pub pc_device_name: String,
    pub pc_platform: PlatformKind,
    pub ack_proof_b64: String,
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mdns_secret_b64: Option<String>,
}

#[must_use]
pub fn encode_proof_b64(proof: &[u8; SHA384_BYTES]) -> String {
    STANDARD.encode(proof)
}

pub fn decode_proof_b64(encoded: &str) -> Result<[u8; SHA384_BYTES], PairingError> {
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| PairingError::ProofMismatch)?;
    bytes.try_into().map_err(|_| PairingError::ProofMismatch)
}

#[must_use]
pub fn encode_mdns_secret_b64(secret: &[u8; MDNS_SECRET_BYTES]) -> String {
    STANDARD.encode(secret)
}

pub fn decode_mdns_secret_b64(encoded: &str) -> Result<[u8; MDNS_SECRET_BYTES], PairingError> {
    let bytes = STANDARD
        .decode(encoded.trim())
        .map_err(|_| PairingError::Protocol("invalid mdns_secret_b64".to_owned()))?;
    bytes
        .try_into()
        .map_err(|_| PairingError::Protocol("mdns_secret must be 32 bytes".to_owned()))
}

pub async fn write_envelope_frame_with_limit(
    send: &mut SendStream,
    env: &SyncEnvelope,
    max_len: usize,
) -> Result<(), PairingError> {
    let bytes = serde_json::to_vec(env).map_err(|e| PairingError::Protocol(e.to_string()))?;
    if bytes.is_empty() || bytes.len() > max_len {
        return Err(PairingError::Protocol(format!(
            "envelope size {} exceeds limit {max_len}",
            bytes.len()
        )));
    }
    let len_u32 = u32::try_from(bytes.len())
        .map_err(|_| PairingError::Protocol("envelope length overflow".to_owned()))?;
    send.write_all(&len_u32.to_be_bytes())
        .await
        .map_err(|e| PairingError::Protocol(e.to_string()))?;
    send.write_all(&bytes)
        .await
        .map_err(|e| PairingError::Protocol(e.to_string()))?;
    Ok(())
}

pub async fn write_envelope_frame(
    send: &mut SendStream,
    env: &SyncEnvelope,
) -> Result<(), PairingError> {
    write_envelope_frame_with_limit(send, env, MAX_PAIRING_ENVELOPE_BYTES).await
}

pub async fn read_envelope_frame(
    recv: &mut RecvStream,
    max_len: usize,
) -> Result<SyncEnvelope, PairingError> {
    let mut len_buf = [0_u8; 4];
    recv.read_exact(&mut len_buf)
        .await
        .map_err(|e| PairingError::Protocol(e.to_string()))?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > max_len {
        return Err(PairingError::Protocol(format!(
            "invalid pairing envelope frame length: {len}"
        )));
    }
    let mut body = Vec::with_capacity(len.min(64 * 1024));
    let mut remaining = len;
    let mut chunk = [0_u8; 8192];
    while remaining > 0 {
        let want = remaining.min(chunk.len());
        recv.read_exact(&mut chunk[..want])
            .await
            .map_err(|e| PairingError::Protocol(e.to_string()))?;
        body.extend_from_slice(&chunk[..want]);
        remaining -= want;
    }
    serde_json::from_slice(&body).map_err(|e| PairingError::Protocol(e.to_string()))
}
