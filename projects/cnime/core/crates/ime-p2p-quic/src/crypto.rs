#![forbid(unsafe_code)]

use std::fmt::{self, Display, Formatter};
use std::net::SocketAddr;
use std::sync::Arc;

use aws_lc_rs::digest::{SHA384, digest};
use aws_lc_rs::rand as aws_rand;
use aws_lc_rs::signature::{
    KeyPair, ML_DSA_87, ML_DSA_87_SIGNING, PqdsaKeyPair, UnparsedPublicKey,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::passport::{
    LAN_DISCOVERY_KEY_BYTES, SignedEnvelope, is_valid_cached_lan_addr,
};

pub const MLDSA87_SEED_BYTES: usize = 32;
pub const MLDSA87_PUBKEY_BYTES: usize = 2592;
pub const MLDSA87_SIG_BYTES: usize = 4627;
pub const SHA384_BYTES: usize = 48;
pub const DEVICE_TOKEN_BYTES: usize = 32;
pub const MDNS_SECRET_BYTES: usize = 32;
pub const MAX_REVOKED_ENTRIES: usize = 1024;
pub const MAX_CACHED_LAN_ADDRS_PER_PEER: usize = 3;
pub const MAX_CACHED_LAN_PEERS: usize = 32;
pub const POP_DOMAIN_PREFIX: &[u8] = b"cnime-link-pop-v1";
pub const DEFAULT_HUB_BASE_URL: &str = "https://imehub.socie.link";

/// OID 2.16.840.1.101.3.4.3.19 (id-ml-dsa-87) DER-encoded TLV.
const MLDSA87_OID_TLV: &[u8] = &[
    0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03, 0x13,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CryptoError {
    KeyGeneration,
    InvalidSeedLength(usize),
    InvalidPublicKeyLength(usize),
    InvalidSignatureLength(usize),
    SigningFailed,
    VerificationFailed,
    CertificateEncoding(String),
    UnsupportedCertificateKey,
    Manifest(String),
}

impl Display for CryptoError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::KeyGeneration => write!(f, "ML-DSA-87 key generation failed"),
            Self::InvalidSeedLength(n) => write!(f, "invalid ML-DSA-87 seed length: {n}"),
            Self::InvalidPublicKeyLength(n) => write!(f, "invalid ML-DSA-87 pubkey length: {n}"),
            Self::InvalidSignatureLength(n) => write!(f, "invalid ML-DSA-87 signature length: {n}"),
            Self::SigningFailed => write!(f, "ML-DSA-87 signing failed"),
            Self::VerificationFailed => write!(f, "ML-DSA-87 verification failed"),
            Self::CertificateEncoding(msg) => write!(f, "certificate error: {msg}"),
            Self::UnsupportedCertificateKey => {
                write!(f, "certificate does not carry a valid ML-DSA-87 public key")
            }
            Self::Manifest(msg) => write!(f, "manifest verification error: {msg}"),
        }
    }
}

impl std::error::Error for CryptoError {}

pub struct MlDsa87Identity {
    seed: [u8; MLDSA87_SEED_BYTES],
    key_pair: PqdsaKeyPair,
}

impl Drop for MlDsa87Identity {
    fn drop(&mut self) {
        self.seed.zeroize();
    }
}

impl MlDsa87Identity {
    pub fn generate() -> Result<Self, CryptoError> {
        let mut seed = [0_u8; MLDSA87_SEED_BYTES];
        aws_rand::fill(&mut seed).map_err(|_| CryptoError::KeyGeneration)?;
        let res = Self::from_seed(seed);
        seed.zeroize();
        res
    }

    pub fn from_seed(seed: [u8; MLDSA87_SEED_BYTES]) -> Result<Self, CryptoError> {
        let key_pair = PqdsaKeyPair::from_seed(&ML_DSA_87_SIGNING, &seed)
            .map_err(|_| CryptoError::KeyGeneration)?;
        Ok(Self { seed, key_pair })
    }

    pub fn from_seed_slice(seed: &[u8]) -> Result<Self, CryptoError> {
        let mut arr: [u8; MLDSA87_SEED_BYTES] = seed
            .try_into()
            .map_err(|_| CryptoError::InvalidSeedLength(seed.len()))?;
        let res = Self::from_seed(arr);
        arr.zeroize();
        res
    }

    #[must_use]
    pub fn seed(&self) -> &[u8; MLDSA87_SEED_BYTES] {
        &self.seed
    }

    #[must_use]
    pub fn public_key_bytes(&self) -> &[u8] {
        self.key_pair.public_key().as_ref()
    }

    #[must_use]
    pub fn public_key_array(&self) -> [u8; MLDSA87_PUBKEY_BYTES] {
        self.public_key_bytes()
            .try_into()
            .expect("aws-lc-rs ML-DSA-87 public key must be 2592 bytes")
    }

    #[must_use]
    pub fn fingerprint_sha384(&self) -> [u8; SHA384_BYTES] {
        sha384_bytes(self.public_key_bytes())
    }

    pub fn sign(&self, message: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut sig = vec![0_u8; MLDSA87_SIG_BYTES];
        let written = self
            .key_pair
            .sign(message, &mut sig)
            .map_err(|_| CryptoError::SigningFailed)?;
        sig.truncate(written);
        if sig.len() != MLDSA87_SIG_BYTES {
            return Err(CryptoError::InvalidSignatureLength(sig.len()));
        }
        Ok(sig)
    }

    pub fn sign_link_pop(
        &self,
        link_id: &[u8; 16],
        challenge: &[u8; SHA384_BYTES],
    ) -> Result<Vec<u8>, CryptoError> {
        let msg = build_pop_message(link_id, challenge);
        self.sign(&msg)
    }

    pub fn generate_self_signed_cert(
        &self,
        subject_alt_name: &str,
    ) -> Result<(CertificateDer<'static>, Arc<PrivateKeyDer<'static>>), CryptoError> {
        let pkcs8 = self
            .key_pair
            .to_pkcs8v1()
            .map_err(|_| CryptoError::CertificateEncoding("to_pkcs8v1 failed".to_owned()))?;
        let pkcs8_der = PrivatePkcs8KeyDer::from(pkcs8.as_ref().to_vec());

        let mut params = rcgen::CertificateParams::new(vec![subject_alt_name.to_owned()])
            .map_err(|e| CryptoError::CertificateEncoding(e.to_string()))?;
        params.not_before = rcgen::date_time_ymd(2025, 1, 1);
        params.not_after = rcgen::date_time_ymd(2036, 1, 1);
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, subject_alt_name);
        let cert = params
            .self_signed(&MlDsa87RcgenSigner(self))
            .map_err(|e| CryptoError::CertificateEncoding(e.to_string()))?;
        Ok((
            cert.der().clone(),
            Arc::new(PrivateKeyDer::Pkcs8(pkcs8_der)),
        ))
    }
}

struct MlDsa87RcgenSigner<'a>(&'a MlDsa87Identity);

impl rcgen::PublicKeyData for MlDsa87RcgenSigner<'_> {
    fn der_bytes(&self) -> &[u8] {
        self.0.public_key_bytes()
    }

    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ML_DSA_87
    }
}

impl rcgen::SigningKey for MlDsa87RcgenSigner<'_> {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        self.0.sign(msg).map_err(|_| rcgen::Error::RemoteKeyError)
    }
}

#[must_use]
pub fn sha384_bytes(data: &[u8]) -> [u8; SHA384_BYTES] {
    let out = digest(&SHA384, data);
    out.as_ref()
        .try_into()
        .expect("SHA-384 digest must be 48 bytes")
}

pub fn generate_device_id() -> Result<[u8; 16], CryptoError> {
    let mut id = [0_u8; 16];
    aws_rand::fill(&mut id).map_err(|_| CryptoError::KeyGeneration)?;
    // Stamp UUIDv4 version (4) and RFC 4122 variant (10xx).
    id[6] = (id[6] & 0x0F) | 0x40;
    id[8] = (id[8] & 0x3F) | 0x80;
    Ok(id)
}

pub fn generate_mdns_secret() -> Result<[u8; MDNS_SECRET_BYTES], CryptoError> {
    let mut secret = [0_u8; MDNS_SECRET_BYTES];
    aws_rand::fill(&mut secret).map_err(|_| CryptoError::KeyGeneration)?;
    Ok(secret)
}

#[must_use]
pub fn build_pop_message(link_id: &[u8; 16], challenge: &[u8; SHA384_BYTES]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(POP_DOMAIN_PREFIX.len() + 16 + SHA384_BYTES);
    msg.extend_from_slice(POP_DOMAIN_PREFIX);
    msg.extend_from_slice(link_id);
    msg.extend_from_slice(challenge);
    msg
}

pub fn verify_mldsa87(pubkey: &[u8], message: &[u8], signature: &[u8]) -> Result<(), CryptoError> {
    if pubkey.len() != MLDSA87_PUBKEY_BYTES {
        return Err(CryptoError::InvalidPublicKeyLength(pubkey.len()));
    }
    if signature.len() != MLDSA87_SIG_BYTES {
        return Err(CryptoError::InvalidSignatureLength(signature.len()));
    }
    let pk = UnparsedPublicKey::new(&ML_DSA_87, pubkey);
    pk.verify(message, signature)
        .map_err(|_| CryptoError::VerificationFailed)
}

pub fn verify_link_pop(
    pubkey: &[u8],
    link_id: &[u8; 16],
    challenge: &[u8; SHA384_BYTES],
    signature: &[u8],
) -> Result<(), CryptoError> {
    let msg = build_pop_message(link_id, challenge);
    verify_mldsa87(pubkey, &msg, signature)
}

/// Extracts a raw 2592-byte ML-DSA-87 public key from an X.509 DER certificate's SubjectPublicKeyInfo.
pub fn extract_mldsa87_pubkey_from_cert(
    cert_der: &[u8],
) -> Result<[u8; MLDSA87_PUBKEY_BYTES], CryptoError> {
    let (cert_body, outer_rest) = der_read_tlv(cert_der, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("outer cert".to_owned()))?;
    if !outer_rest.is_empty() {
        return Err(CryptoError::UnsupportedCertificateKey);
    }
    let (tbs_tlv, after_tbs) = der_read_tlv_with_outer(cert_body, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("tbs outer".to_owned()))?;
    // Verify trailing Certificate fields (`signatureAlgorithm` SEQUENCE + `signatureValue` BIT STRING)
    // with no trailing garbage bytes.
    let (_, after_outer_sig_alg) = der_read_tlv_with_outer(after_tbs, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("outer sig_alg".to_owned()))?;
    let (_, cert_rest) = der_read_tlv_with_outer(after_outer_sig_alg, 0x03)
        .map_err(|_| CryptoError::CertificateEncoding("outer sig_val".to_owned()))?;
    if !cert_rest.is_empty() {
        return Err(CryptoError::UnsupportedCertificateKey);
    }

    let (mut tbs, tbs_outer_rest) = der_read_tlv(tbs_tlv, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("tbs body".to_owned()))?;
    if !tbs_outer_rest.is_empty() {
        return Err(CryptoError::UnsupportedCertificateKey);
    }

    // Optional explicit [0] version
    if tbs.first().copied() == Some(0xA0) {
        let (_, rest) = der_read_tlv_with_outer(tbs, 0xA0)
            .map_err(|_| CryptoError::CertificateEncoding("version".to_owned()))?;
        tbs = rest;
    }
    // serialNumber (INTEGER)
    let (_, rest) = der_read_tlv_with_outer(tbs, 0x02)
        .map_err(|_| CryptoError::CertificateEncoding("serial".to_owned()))?;
    // signature AlgorithmIdentifier (SEQUENCE)
    let (_, rest) = der_read_tlv_with_outer(rest, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("sig_alg".to_owned()))?;
    // issuer (SEQUENCE)
    let (_, rest) = der_read_tlv_with_outer(rest, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("issuer".to_owned()))?;
    // validity (SEQUENCE)
    let (_, rest) = der_read_tlv_with_outer(rest, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("validity".to_owned()))?;
    // subject (SEQUENCE)
    let (_, rest) = der_read_tlv_with_outer(rest, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("subject".to_owned()))?;
    // subjectPublicKeyInfo (SEQUENCE)
    let (spki_tlv, _) = der_read_tlv_with_outer(rest, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("spki".to_owned()))?;
    let (spki_body, spki_outer_rest) = der_read_tlv(spki_tlv, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("spki body".to_owned()))?;
    if !spki_outer_rest.is_empty() {
        return Err(CryptoError::UnsupportedCertificateKey);
    }

    let (alg_tlv, after_alg) = der_read_tlv_with_outer(spki_body, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("spki alg".to_owned()))?;
    let (alg_seq_body, alg_outer_rest) = der_read_tlv(alg_tlv, 0x30)
        .map_err(|_| CryptoError::CertificateEncoding("spki alg body".to_owned()))?;
    if !alg_outer_rest.is_empty() || alg_seq_body != MLDSA87_OID_TLV {
        return Err(CryptoError::UnsupportedCertificateKey);
    }

    let (bit_str_body, spki_rest) = der_read_tlv(after_alg, 0x03)
        .map_err(|_| CryptoError::CertificateEncoding("spki bitstring".to_owned()))?;
    if !spki_rest.is_empty()
        || bit_str_body.len() != 1 + MLDSA87_PUBKEY_BYTES
        || bit_str_body[0] != 0x00
    {
        return Err(CryptoError::UnsupportedCertificateKey);
    }
    let pk: [u8; MLDSA87_PUBKEY_BYTES] = bit_str_body[1..]
        .try_into()
        .map_err(|_| CryptoError::UnsupportedCertificateKey)?;
    Ok(pk)
}

fn der_read_tlv(input: &[u8], expected_tag: u8) -> Result<(&[u8], &[u8]), CryptoError> {
    if input.is_empty() || input[0] != expected_tag {
        return Err(CryptoError::UnsupportedCertificateKey);
    }
    let (len, hdr_len) = der_read_len(&input[1..])?;
    let start = 1 + hdr_len;
    let end = start
        .checked_add(len)
        .ok_or(CryptoError::UnsupportedCertificateKey)?;
    if end > input.len() {
        return Err(CryptoError::UnsupportedCertificateKey);
    }
    Ok((&input[start..end], &input[end..]))
}

fn der_read_tlv_with_outer(input: &[u8], expected_tag: u8) -> Result<(&[u8], &[u8]), CryptoError> {
    if input.is_empty() || input[0] != expected_tag {
        return Err(CryptoError::UnsupportedCertificateKey);
    }
    let (len, hdr_len) = der_read_len(&input[1..])?;
    let end = 1usize
        .checked_add(hdr_len)
        .and_then(|v| v.checked_add(len))
        .ok_or(CryptoError::UnsupportedCertificateKey)?;
    if end > input.len() {
        return Err(CryptoError::UnsupportedCertificateKey);
    }
    Ok((&input[..end], &input[end..]))
}

fn der_read_len(input: &[u8]) -> Result<(usize, usize), CryptoError> {
    let first = *input.first().ok_or(CryptoError::UnsupportedCertificateKey)?;
    if first & 0x80 == 0 {
        return Ok((usize::from(first), 1));
    }
    let num_bytes = usize::from(first & 0x7F);
    if num_bytes == 0 || num_bytes > std::mem::size_of::<usize>() || input.len() < 1 + num_bytes {
        return Err(CryptoError::UnsupportedCertificateKey);
    }
    // Enforce minimal DER length encoding: no leading 0x00 byte, and long form only for >= 128.
    if input[1] == 0 {
        return Err(CryptoError::UnsupportedCertificateKey);
    }
    let mut len = 0usize;
    for &b in &input[1..1 + num_bytes] {
        len = (len << 8) | usize::from(b);
    }
    if len < 128 {
        return Err(CryptoError::UnsupportedCertificateKey);
    }
    Ok((len, 1 + num_bytes))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlatformKind {
    Windows,
    MacOS,
    Android,
}

fn is_false(v: &bool) -> bool {
    !*v
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedPeer {
    pub device_id: [u8; 16],
    pub device_name: String,
    pub platform: PlatformKind,
    pub can_serve_compute: bool,
    pub pubkey_sha384: Vec<u8>,
    pub mldsa87_pubkey: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mdns_secret: Option<[u8; MDNS_SECRET_BYTES]>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub hub_only: bool,
}

impl fmt::Debug for TrustedPeer {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("TrustedPeer")
            .field("device_id", &encode_hex(&self.device_id))
            .field("device_name", &self.device_name)
            .field("platform", &self.platform)
            .field("can_serve_compute", &self.can_serve_compute)
            .field("pubkey_sha384_len", &self.pubkey_sha384.len())
            .field("mldsa87_pubkey_len", &self.mldsa87_pubkey.len())
            .field(
                "mdns_secret",
                &self.mdns_secret.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl Drop for TrustedPeer {
    fn drop(&mut self) {
        if let Some(sec) = &mut self.mdns_secret {
            sec.zeroize();
        }
    }
}

impl TrustedPeer {
    pub fn validate(&self) -> Result<(), CryptoError> {
        if self.pubkey_sha384.len() != SHA384_BYTES {
            return Err(CryptoError::UnsupportedCertificateKey);
        }
        if self.mldsa87_pubkey.len() != MLDSA87_PUBKEY_BYTES {
            return Err(CryptoError::InvalidPublicKeyLength(
                self.mldsa87_pubkey.len(),
            ));
        }
        if sha384_bytes(&self.mldsa87_pubkey).as_slice() != self.pubkey_sha384.as_slice() {
            return Err(CryptoError::VerificationFailed);
        }
        Ok(())
    }
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

/// Authenticated LAN `ip:port` cache entry populated ONLY after mutual ML-DSA-87 handshake (§4.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedLanPeerAddrs {
    pub device_id: [u8; 16],
    pub addrs: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCredentialsBlob {
    pub version: u16,
    pub device_id: [u8; 16],
    pub mldsa87_seed: [u8; MLDSA87_SEED_BYTES],
    pub device_token: Option<[u8; DEVICE_TOKEN_BYTES]>,
    pub hub_base_url: String,
    pub trusted_peers: Vec<TrustedPeer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mdns_secret: Option<[u8; MDNS_SECRET_BYTES]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_peer_ids: Vec<[u8; 16]>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_pubkey_sha384: Vec<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<[u8; 16]>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub user_epoch: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub dir_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lan_discovery_key: Option<[u8; LAN_DISCOVERY_KEY_BYTES]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_directory_sha384: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passport: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub passport_expires_at_unix: i64,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub passport_refreshed_at_unix: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_map_envelope: Option<SignedEnvelope>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub relay_map_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_map_sha384: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cached_lan_addrs: Vec<CachedLanPeerAddrs>,
}

impl fmt::Debug for DeviceCredentialsBlob {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceCredentialsBlob")
            .field("version", &self.version)
            .field("device_id", &encode_hex(&self.device_id))
            .field("mldsa87_seed", &"<redacted>")
            .field(
                "device_token",
                &self.device_token.as_ref().map(|_| "<redacted>"),
            )
            .field("hub_base_url", &self.hub_base_url)
            .field("trusted_peers_len", &self.trusted_peers.len())
            .field(
                "mdns_secret",
                &self.mdns_secret.as_ref().map(|_| "<redacted>"),
            )
            .field("revoked_peer_ids_len", &self.revoked_peer_ids.len())
            .field(
                "revoked_pubkey_sha384_len",
                &self.revoked_pubkey_sha384.len(),
            )
            .field("user_id", &self.user_id.as_ref().map(|u| encode_hex(u)))
            .field("user_epoch", &self.user_epoch)
            .field("dir_seq", &self.dir_seq)
            .field(
                "lan_discovery_key",
                &self.lan_discovery_key.as_ref().map(|_| "<redacted>"),
            )
            .field("passport", &self.passport.as_ref().map(|_| "<redacted>"))
            .field("passport_expires_at_unix", &self.passport_expires_at_unix)
            .field("relay_map_seq", &self.relay_map_seq)
            .field("cached_lan_addrs_len", &self.cached_lan_addrs.len())
            .finish()
    }
}

impl Drop for DeviceCredentialsBlob {
    fn drop(&mut self) {
        self.mldsa87_seed.zeroize();
        if let Some(tok) = &mut self.device_token {
            tok.zeroize();
        }
        if let Some(sec) = &mut self.mdns_secret {
            sec.zeroize();
        }
        if let Some(key) = &mut self.lan_discovery_key {
            key.zeroize();
        }
        if let Some(pass) = &mut self.passport {
            pass.zeroize();
        }
    }
}

impl DeviceCredentialsBlob {
    pub fn new_unlinked(device_id: [u8; 16], identity: &MlDsa87Identity) -> Self {
        Self {
            version: 1,
            device_id,
            mldsa87_seed: *identity.seed(),
            device_token: None,
            hub_base_url: DEFAULT_HUB_BASE_URL.to_owned(),
            trusted_peers: Vec::new(),
            mdns_secret: generate_mdns_secret().ok(),
            revoked_peer_ids: Vec::new(),
            revoked_pubkey_sha384: Vec::new(),
            user_id: None,
            user_epoch: 0,
            dir_seq: 0,
            lan_discovery_key: None,
            peer_directory_sha384: None,
            passport: None,
            passport_expires_at_unix: 0,
            passport_refreshed_at_unix: 0,
            relay_map_envelope: None,
            relay_map_seq: 0,
            relay_map_sha384: None,
            cached_lan_addrs: Vec::new(),
        }
    }

    /// Zeroizes and clears all Hub account credentials, offline Passport, `PeerDirectory`
    /// anti-rollback state, `lan_discovery_key`, and `hub_only` trusted peers while preserving
    /// locally QR-paired (`!hub_only`) peers and the public `RelayMap`.
    pub fn clear_hub_account_state(&mut self) {
        if let Some(tok) = &mut self.device_token {
            tok.zeroize();
        }
        self.device_token = None;
        if let Some(pass) = &mut self.passport {
            pass.zeroize();
        }
        self.passport = None;
        self.passport_expires_at_unix = 0;
        self.passport_refreshed_at_unix = 0;
        if let Some(key) = &mut self.lan_discovery_key {
            key.zeroize();
        }
        self.lan_discovery_key = None;
        self.user_id = None;
        self.user_epoch = 0;
        self.dir_seq = 0;
        self.peer_directory_sha384 = None;
        self.trusted_peers.retain(|p| !p.hub_only);
        let remaining_ids: Vec<[u8; 16]> = self.trusted_peers.iter().map(|p| p.device_id).collect();
        self.cached_lan_addrs
            .retain(|c| remaining_ids.contains(&c.device_id));
    }

    /// Records a LAN `ip:port` for `device_id` ONLY after completing mutual ML-DSA-87 authentication.
    /// Keeps at most `MAX_CACHED_LAN_ADDRS_PER_PEER` (3) most-recent addresses per peer.
    pub fn record_authenticated_lan_addr(
        &mut self,
        device_id: [u8; 16],
        addr: SocketAddr,
        allow_test_local: bool,
    ) -> bool {
        let normalized = match addr {
            SocketAddr::V4(_) => addr,
            SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
                Some(v4) => SocketAddr::new(std::net::IpAddr::V4(v4), v6.port()),
                None => addr,
            },
        };
        if device_id == [0_u8; 16] || !is_valid_cached_lan_addr(normalized, allow_test_local) {
            return false;
        }
        let addr_str = normalized.to_string();
        if let Some(entry) = self
            .cached_lan_addrs
            .iter_mut()
            .find(|e| e.device_id == device_id)
        {
            if entry.addrs.first().map(String::as_str) == Some(addr_str.as_str()) {
                return false;
            }
            entry.addrs.retain(|a| a != &addr_str);
            entry.addrs.insert(0, addr_str);
            entry.addrs.truncate(MAX_CACHED_LAN_ADDRS_PER_PEER);
            return true;
        }
        if self.cached_lan_addrs.len() >= MAX_CACHED_LAN_PEERS {
            self.cached_lan_addrs.remove(0);
        }
        self.cached_lan_addrs.push(CachedLanPeerAddrs {
            device_id,
            addrs: vec![addr_str],
        });
        true
    }

    /// Records both `device_id` and `pubkey_sha384` in the bounded revocation lists, and
    /// immediately purges any cached LAN endpoints for `device_id`.
    pub fn record_revoked_peer(&mut self, device_id: [u8; 16], pubkey_sha384: &[u8]) {
        self.cached_lan_addrs.retain(|c| c.device_id != device_id);
        if !self.revoked_peer_ids.contains(&device_id) {
            if self.revoked_peer_ids.len() >= MAX_REVOKED_ENTRIES {
                self.revoked_peer_ids.remove(0);
            }
            self.revoked_peer_ids.push(device_id);
        }
        if pubkey_sha384.len() == SHA384_BYTES
            && !self
                .revoked_pubkey_sha384
                .iter()
                .any(|h| h.as_slice() == pubkey_sha384)
        {
            if self.revoked_pubkey_sha384.len() >= MAX_REVOKED_ENTRIES {
                self.revoked_pubkey_sha384.remove(0);
            }
            self.revoked_pubkey_sha384.push(pubkey_sha384.to_vec());
        }
    }

    /// Returns `true` if either the `device_id` or the `pubkey_sha384` digest is revoked.
    #[must_use]
    pub fn is_peer_revoked(&self, device_id: &[u8; 16], pubkey_sha384: &[u8]) -> bool {
        self.revoked_peer_ids.contains(device_id)
            || self
                .revoked_pubkey_sha384
                .iter()
                .any(|h| h.as_slice() == pubkey_sha384)
    }

    /// Clears revocation entries after an explicit in-person QR + SAS re-pairing.
    pub fn unrevoke_peer(&mut self, device_id: &[u8; 16], pubkey_sha384: &[u8]) {
        self.revoked_peer_ids.retain(|id| id != device_id);
        self.revoked_pubkey_sha384
            .retain(|h| h.as_slice() != pubkey_sha384);
    }

    pub fn to_json_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    pub fn from_json_bytes(raw: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(raw)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PqcManifestPayload {
    pub product: String,
    pub version: String,
    pub artifact_name: String,
    pub size: u64,
    pub sha384_hex: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PqcSignedManifest {
    pub payload: PqcManifestPayload,
    pub mldsa87_sig: Vec<u8>,
}

impl PqcSignedManifest {
    pub fn sign(payload: PqcManifestPayload, identity: &MlDsa87Identity) -> Result<Self, CryptoError> {
        let canonical = serde_json::to_vec(&payload)
            .map_err(|e| CryptoError::Manifest(e.to_string()))?;
        let sig = identity.sign(&canonical)?;
        Ok(Self {
            payload,
            mldsa87_sig: sig,
        })
    }

    pub fn verify(&self, release_pubkey: &[u8], artifact_bytes: &[u8]) -> Result<(), CryptoError> {
        if artifact_bytes.len() as u64 != self.payload.size {
            return Err(CryptoError::Manifest("artifact byte size mismatch".to_owned()));
        }
        let actual_hex = encode_hex(&sha384_bytes(artifact_bytes));
        if !actual_hex.eq_ignore_ascii_case(&self.payload.sha384_hex) {
            return Err(CryptoError::Manifest("artifact SHA-384 mismatch".to_owned()));
        }
        let canonical = serde_json::to_vec(&self.payload)
            .map_err(|e| CryptoError::Manifest(e.to_string()))?;
        verify_mldsa87(release_pubkey, &canonical, &self.mldsa87_sig)
    }
}

#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}
