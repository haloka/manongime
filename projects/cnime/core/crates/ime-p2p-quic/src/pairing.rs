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
use crate::protocol::{CNIME_NET_PROTOCOL_VERSION, CNIME_QR_PAIR_URI_VERSION};
use crate::transport::{SyncEnvelope, TransportError};

pub const PAIRING_NONCE_BYTES: usize = 32;
pub const MAX_PAIRING_ENVELOPE_BYTES: usize = 16 * 1024;
pub const PAIR_REQUEST_KIND: &str = "pair.request.v3";
pub const PAIR_ACK_KIND: &str = "pair.ack.v3";

const EKM_PAIRING_LABEL: &[u8] = b"cnime-pair-ekm-v3";
const SAS_DOMAIN_LABEL: &[u8] = b"cnime-sas-v3";
const PAIR_REQ_PROOF_DOMAIN: &[u8] = b"cnime-pair-req-v3";
const PAIR_ACK_PROOF_DOMAIN: &[u8] = b"cnime-pair-ack-v3";
const QR_FP_B64_LEN: usize = 64;
const QR_NONCE_B64_LEN: usize = 43;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingError {
    InvalidScheme,
    MissingField(&'static str),
    UnknownField(String),
    DuplicateField(String),
    RemoteTooOld { local: u16, remote: Option<u16> },
    LocalTooOld { local: u16, remote: u16 },
    ProtocolVersionMismatch { local: u16, remote: Option<u16> },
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
            Self::UnknownField(name) => write!(f, "unknown pairing field: {name}"),
            Self::DuplicateField(name) => write!(f, "duplicate pairing field: {name}"),
            Self::RemoteTooOld { local, remote } => match remote {
                Some(r) => write!(
                    f,
                    "peer pairing protocol too old (local v{local}, remote v{r})"
                ),
                None => write!(f, "peer pairing protocol too old (local v{local})"),
            },
            Self::LocalTooOld { local, remote } => write!(
                f,
                "local app protocol too old (local v{local}, remote v{remote})"
            ),
            Self::ProtocolVersionMismatch { local, remote } => match remote {
                Some(r) => write!(
                    f,
                    "pairing protocol version mismatch (local v{local}, remote v{r})"
                ),
                None => write!(f, "pairing protocol version mismatch (local v{local})"),
            },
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

/// Zero-packet pre-pairing version probe outcome for QR scan or pasted URI input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingQrVersionCheck {
    CompatibleV2,
    RemoteTooOld { local_pv: u16, remote_pv: Option<u16> },
    LocalTooOld { local_pv: u16, remote_pv: u16 },
    Malformed { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrPairingTicket {
    pub fingerprint_sha384: [u8; SHA384_BYTES],
    pub addr: SocketAddr,
    pub nonce: [u8; PAIRING_NONCE_BYTES],
}

fn parse_strict_ascii_u16(raw: &str) -> Option<u16> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if raw.len() > 1 && raw.starts_with('0') {
        return None;
    }
    raw.parse::<u16>().ok()
}

fn is_strict_b64url_chars(raw: &str) -> bool {
    !raw.is_empty()
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Inspects a pairing QR/pasted URI with zero network packets using strict two-stage parsing:
/// 1. Pre-check exact lowercase `cnime://pair?`, forbid `#`, `%`, whitespace, and controls;
/// 2. Stage 1 extracts ONLY `v` and `pv` (ignoring unknown keys) to classify `RemoteTooOld` vs `LocalTooOld`;
/// 3. Stage 2 (only when `v == 3 && pv == 2`) enforces closed-set keys `{"v","pv","fp","addr","nonce"}`
///    and full field decoding (48B SHA-384 fingerprint, 32B nonce, valid non-zero/non-multicast addr).
#[must_use]
pub fn inspect_pairing_qr_version(uri: &str) -> PairingQrVersionCheck {
    match QrPairingTicket::from_uri(uri) {
        Ok(_) => PairingQrVersionCheck::CompatibleV2,
        Err(PairingError::RemoteTooOld { local, remote }) => PairingQrVersionCheck::RemoteTooOld {
            local_pv: local,
            remote_pv: remote,
        },
        Err(PairingError::LocalTooOld { local, remote }) => PairingQrVersionCheck::LocalTooOld {
            local_pv: local,
            remote_pv: remote,
        },
        Err(other) => PairingQrVersionCheck::Malformed {
            reason: other.to_string(),
        },
    }
}

impl QrPairingTicket {
    #[must_use]
    pub fn to_uri(&self) -> String {
        let fp = URL_SAFE_NO_PAD.encode(self.fingerprint_sha384);
        let nonce = URL_SAFE_NO_PAD.encode(self.nonce);
        format!(
            "cnime://pair?v={}&pv={}&fp={fp}&addr={}&nonce={nonce}",
            CNIME_QR_PAIR_URI_VERSION, CNIME_NET_PROTOCOL_VERSION, self.addr
        )
    }

    pub fn from_uri(uri: &str) -> Result<Self, PairingError> {
        if uri.is_empty()
            || uri.contains('#')
            || uri.contains('%')
            || uri.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(PairingError::InvalidScheme);
        }
        let rest = uri
            .strip_prefix("cnime://pair?")
            .ok_or(PairingError::InvalidScheme)?;
        if rest.is_empty() {
            return Err(PairingError::InvalidScheme);
        }

        let mut pairs: Vec<(&str, &str)> = Vec::with_capacity(8);
        let mut v_val: Option<u16> = None;
        let mut pv_val: Option<u16> = None;

        // Stage 1: parse key=value segments and inspect ONLY `v` and `pv` first so future
        // versions carrying additional query keys report `LocalTooOld` rather than `Malformed`.
        for segment in rest.split('&') {
            let Some((k, v)) = segment.split_once('=') else {
                return Err(PairingError::InvalidScheme);
            };
            if k.is_empty() || v.is_empty() || v.contains('=') {
                return Err(PairingError::InvalidScheme);
            }
            match k {
                "v" => {
                    if v_val.is_some() {
                        return Err(PairingError::DuplicateField("v".to_owned()));
                    }
                    let parsed =
                        parse_strict_ascii_u16(v).ok_or(PairingError::InvalidScheme)?;
                    if parsed == 0 {
                        return Err(PairingError::InvalidScheme);
                    }
                    v_val = Some(parsed);
                }
                "pv" => {
                    if pv_val.is_some() {
                        return Err(PairingError::DuplicateField("pv".to_owned()));
                    }
                    let parsed =
                        parse_strict_ascii_u16(v).ok_or(PairingError::InvalidScheme)?;
                    if parsed == 0 {
                        return Err(PairingError::InvalidScheme);
                    }
                    pv_val = Some(parsed);
                }
                _ => {}
            }
            pairs.push((k, v));
        }

        let Some(v) = v_val else {
            return Err(PairingError::MissingField("v"));
        };
        if v == 1 || v == 2 {
            return Err(PairingError::RemoteTooOld {
                local: CNIME_NET_PROTOCOL_VERSION,
                remote: Some(1),
            });
        }
        if v > CNIME_QR_PAIR_URI_VERSION {
            return Err(PairingError::LocalTooOld {
                local: CNIME_NET_PROTOCOL_VERSION,
                remote: pv_val.unwrap_or(v),
            });
        }
        // v == 3: pv is mandatory.
        let Some(pv) = pv_val else {
            return Err(PairingError::MissingField("pv"));
        };
        if pv < CNIME_NET_PROTOCOL_VERSION {
            return Err(PairingError::RemoteTooOld {
                local: CNIME_NET_PROTOCOL_VERSION,
                remote: Some(pv),
            });
        }
        if pv > CNIME_NET_PROTOCOL_VERSION {
            return Err(PairingError::LocalTooOld {
                local: CNIME_NET_PROTOCOL_VERSION,
                remote: pv,
            });
        }

        // Stage 2: strict closed-set key validation for v=3&pv=2.
        let mut fp_raw: Option<&str> = None;
        let mut addr_raw: Option<&str> = None;
        let mut nonce_raw: Option<&str> = None;
        for (k, val) in pairs {
            match k {
                "v" | "pv" => {}
                "fp" => {
                    if fp_raw.replace(val).is_some() {
                        return Err(PairingError::DuplicateField("fp".to_owned()));
                    }
                }
                "addr" => {
                    if addr_raw.replace(val).is_some() {
                        return Err(PairingError::DuplicateField("addr".to_owned()));
                    }
                }
                "nonce" => {
                    if nonce_raw.replace(val).is_some() {
                        return Err(PairingError::DuplicateField("nonce".to_owned()));
                    }
                }
                unknown => {
                    return Err(PairingError::UnknownField(unknown.to_owned()));
                }
            }
        }

        let fp_str = fp_raw.ok_or(PairingError::MissingField("fp"))?;
        if fp_str.len() != QR_FP_B64_LEN || !is_strict_b64url_chars(fp_str) {
            return Err(PairingError::InvalidFingerprint);
        }
        let fp_bytes = URL_SAFE_NO_PAD
            .decode(fp_str)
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

        let nonce_str = nonce_raw.ok_or(PairingError::MissingField("nonce"))?;
        if nonce_str.len() != QR_NONCE_B64_LEN || !is_strict_b64url_chars(nonce_str) {
            return Err(PairingError::InvalidNonce);
        }
        let nonce_bytes = URL_SAFE_NO_PAD
            .decode(nonce_str)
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
#[serde(deny_unknown_fields)]
pub struct PairRequestV3 {
    pub protocol_version: u16,
    pub device_id_hex: String,
    pub device_name: String,
    pub platform: PlatformKind,
    pub proof_b64: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairAckV3 {
    pub protocol_version: u16,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn qr_pairing_two_stage_parser_classifies_versions_and_rejects_malformed_uris() {
        let ticket = QrPairingTicket {
            fingerprint_sha384: [0x11_u8; SHA384_BYTES],
            addr: SocketAddr::from((Ipv4Addr::new(192, 168, 1, 20), 41890)),
            nonce: [0x22_u8; PAIRING_NONCE_BYTES],
        };
        let uri = ticket.to_uri();
        assert!(uri.starts_with("cnime://pair?v=3&pv=2&fp="));
        assert_eq!(
            inspect_pairing_qr_version(&uri),
            PairingQrVersionCheck::CompatibleV2
        );
        assert_eq!(QrPairingTicket::from_uri(&uri), Ok(ticket));

        // Legacy v=2 QR (no pv) -> RemoteTooOld { local_pv: 2, remote_pv: Some(1) }
        let fp = URL_SAFE_NO_PAD.encode([0x11_u8; SHA384_BYTES]);
        let nonce = URL_SAFE_NO_PAD.encode([0x22_u8; PAIRING_NONCE_BYTES]);
        let legacy_v2 = format!("cnime://pair?v=2&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}");
        assert_eq!(
            inspect_pairing_qr_version(&legacy_v2),
            PairingQrVersionCheck::RemoteTooOld {
                local_pv: 2,
                remote_pv: Some(1),
            }
        );

        // Future v=4 with unknown keys -> LocalTooOld (Stage 1 runs BEFORE closed-set key check!)
        let future_v4 = format!(
            "cnime://pair?v=4&pv=3&future_key=xyz&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}"
        );
        assert_eq!(
            inspect_pairing_qr_version(&future_v4),
            PairingQrVersionCheck::LocalTooOld {
                local_pv: 2,
                remote_pv: 3,
            }
        );

        // v=3 with pv=9 -> LocalTooOld even with extra keys
        let future_pv = format!(
            "cnime://pair?v=3&pv=9&extra=1&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}"
        );
        assert_eq!(
            inspect_pairing_qr_version(&future_pv),
            PairingQrVersionCheck::LocalTooOld {
                local_pv: 2,
                remote_pv: 9,
            }
        );

        // v=3 with missing pv -> Malformed
        let missing_pv = format!("cnime://pair?v=3&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}");
        assert!(matches!(
            inspect_pairing_qr_version(&missing_pv),
            PairingQrVersionCheck::Malformed { .. }
        ));

        // v=3&pv=2 with unknown key -> Malformed (no `_ => {}`!)
        let unknown_key = format!(
            "cnime://pair?v=3&pv=2&evil=1&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}"
        );
        assert_eq!(
            QrPairingTicket::from_uri(&unknown_key),
            Err(PairingError::UnknownField("evil".to_owned()))
        );

        // Duplicate key -> Malformed
        let dup_key = format!(
            "cnime://pair?v=3&pv=2&fp={fp}&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}"
        );
        assert_eq!(
            QrPairingTicket::from_uri(&dup_key),
            Err(PairingError::DuplicateField("fp".to_owned()))
        );

        // Fragment `#`, percent encoding `%`, leading zero `03`, non-ASCII digits -> Malformed
        assert!(matches!(
            inspect_pairing_qr_version(&format!("{uri}#frag")),
            PairingQrVersionCheck::Malformed { .. }
        ));
        assert!(matches!(
            inspect_pairing_qr_version(&format!(
                "cnime://pair?v=3&%70v=2&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}"
            )),
            PairingQrVersionCheck::Malformed { .. }
        ));
        assert!(matches!(
            inspect_pairing_qr_version(&format!(
                "cnime://pair?v=03&pv=2&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}"
            )),
            PairingQrVersionCheck::Malformed { .. }
        ));
        assert!(matches!(
            inspect_pairing_qr_version(&format!(
                "cnime://pair?v=3&pv=٢&fp={fp}&addr=192.168.1.20:41890&nonce={nonce}"
            )),
            PairingQrVersionCheck::Malformed { .. }
        ));
    }
}
