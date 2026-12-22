use std::borrow::Cow;
use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use ime_context::ContextFeaturesV2;
use ime_engine::{EngineRequest, EngineWeights, T9EngineRequest, rank_and_format, rank_t9_and_format};
use ime_ipc_protocol::{
    Frame, FrameHeader, HEADER_BYTES, MAX_NEXT_WORD_CANDIDATE_CHARS, MAX_NEXT_WORD_CANDIDATES,
    MAX_NEXT_WORD_CONTEXT_CHARS, MAX_NEXT_WORD_CONTEXT_UTF8_BYTES, MAX_NEXT_WORD_DEADLINE_MS,
    MAX_NEXT_WORD_PREV_CHARS, MAX_RANK_CANDIDATE_CHARS, MAX_RANK_CANDIDATES,
    MAX_RANK_CONTEXT_CHARS, MAX_RANK_CONTEXT_UTF8_BYTES, MAX_RANK_DEADLINE_MS,
    MAX_RANK_PINYIN_BYTES, MAX_RANK_SYLLABLES, MessageKind, NextWordCandidatePayload,
    NextWordRequestPayload, NextWordResponsePayload, RankCandidatePayload, RankRequestPayload,
    RankResponsePayload,
};
use ime_lexicon::hybrid_lm::{HybridLanguageModel, HybridLmBuildInput, encode_hybrid_lm};
use ime_lexicon::{
    Candidate, CandidateResolution, CandidateScoreKind, DecodedLexicalCoverage,
    IncrementalDecoder, Lexicon, LexiconLayerRole, SourceEntry, T9Weights, TolerancePolicy,
    encode, pinyin_matches_raw_input, stable_candidate_id,
};
use ime_lua::{
    LuaCandidate, LuaInputContext, LuaRuleEngine, set_local_utc_offset_minutes,
    validate_proposal_script as validate_lua_proposal,
};
use ime_p2p_quic::selection::{FAST_LAN_SHORTCIRCUIT_MS, FusionTier, fuse_remote_candidates};
use ime_p2p_quic::{
    CLIPBOARD_ACK_KIND, CLIPBOARD_DISABLED_KIND, CLIPBOARD_LATEST_KIND, CLIPBOARD_SYNC_KIND,
    ClipboardSyncItemV1, ClipboardSyncLatestReqV1, ComputePeerProbe, DEFAULT_HUB_BASE_URL,
    DEFAULT_STUN_PROBE_HOST, DEVICE_TOKEN_BYTES, DeviceCredentialsBlob, HubClient,
    HubLinkPollResult, HubLinkSession, HubPeerEntry, MAX_CLIPBOARD_ENVELOPE_BYTES,
    MAX_CLIPBOARD_TEXT_BYTES, MAX_DATAGRAM_FRAME_BYTES, MAX_PAIRING_ENVELOPE_BYTES,
    MAX_PROBE_ENVELOPE_BYTES, MLDSA87_PUBKEY_BYTES, MLDSA87_SEED_BYTES, MlDsa87Identity,
    P2pClient, P2pConnection, P2pRecvStream, PairAckV2, PairRequestV2, PlatformKind,
    QrPairingTicket, SHA384_BYTES, ServerTrustState, SyncEnvelope, TransportError, TrustPolicy,
    TrustedPeer, compute_pair_request_proof, decode_mdns_secret_b64, decode_proof_b64,
    derive_sas_code, encode_hex, encode_proof_b64, export_pairing_ekm, extract_peer_mldsa87_pubkey,
    format_sas_grouped, format_uuid, generate_device_id, match_mdns_tag16, probe_peer_rtt,
    read_envelope_frame, recv_cnip_datagram, sanitize_device_name, select_best_compute_peer,
    send_cnip_datagram, sha384_bytes, verify_pair_ack_proof, write_envelope_frame,
    write_envelope_frame_with_limit,
};
use ime_user_data::{LearningOutcome, TermOrigin, UserData};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
#[allow(unsafe_code)]
#[no_mangle]
pub extern "system" fn Java_link_socie_ime_security_RustlsInit_nativeInit<'local>(
    mut unowned_env: jni::EnvUnowned<'local>,
    _class: jni::objects::JClass<'local>,
    context: jni::objects::JObject<'local>,
) {
    unowned_env
        .with_env(|env| rustls_platform_verifier::android::init_with_env(env, context))
        .resolve::<jni::errors::ThrowRuntimeExAndDefault>();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum InputFieldClass {
    /// Normal input fields (including browser incognito mode with IME_FLAG_NO_PERSONALIZED_LEARNING).
    Normal,
    /// Password / PIN fields: physical network cutoff, zero bytes leave the device.
    Password,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RunMode {
    SmartCollaborative,
    LocalOnly,
    PcGeek,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FfiCandidate {
    pub text: String,
    pub pinyin: String,
    pub annotation: String,
    pub tag: String,
    pub from_remote: bool,
    /// Bytes of the cleaned input (`a`-`z` and `'`) this candidate converts; 0 means the whole input.
    /// Picking a candidate that converts only a prefix leaves the rest of the pinyin composing.
    pub consumed_bytes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct NextWordCandidateFfi {
    pub text: String,
    pub from_personal: bool,
    pub from_pc: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ActivePeerInfoFfi {
    pub device_id_hex: String,
    pub device_name: String,
    pub channel: String,
    pub is_lan: bool,
    pub rtt_ms: u32,
    pub infer_benchmark_ms: u32,
    pub on_ac_power: bool,
    pub has_neural: bool,
    pub clipboard_sync_enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DevicePerformanceReport {
    pub total_ram_mb: u64,
    pub is_low_ram: bool,
    pub benchmark_p95_us: u64,
    pub recommended_mode: RunMode,
    pub allow_local_neural: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct FusedCandidateList {
    pub locked_first: bool,
    pub used_remote: bool,
    pub candidates: Vec<FfiCandidate>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct LocalDecodeResult {
    pub normalized_pinyin: String,
    pub candidates: Vec<FfiCandidate>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct T9SidebarItem {
    pub syllable: String,
    pub consumed_digits: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct T9DecodeResult {
    pub pinyin_display: String,
    pub normalized_pinyin: String,
    pub sidebar: Vec<T9SidebarItem>,
    pub candidates: Vec<FfiCandidate>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DecodedRankResponse {
    pub context_epoch: u64,
    pub generation: u64,
    pub inference_us: u64,
    pub ranked_candidates: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct UserDataSnapshot {
    pub seq: u64,
    pub bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct TrustedPeerSummary {
    pub device_id_hex: String,
    pub device_name: String,
    pub platform: String,
    pub fingerprint_short: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PairingConfirmedOutcome {
    pub updated_credentials_json: Vec<u8>,
    pub peer_device_name: String,
    pub peer_addr: String,
    pub peer_fingerprint_short: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum HubLinkPollOutcome {
    Pending,
    Expired,
    Linked {
        updated_credentials_json: Vec<u8>,
        self_device_id_hex: String,
        peer_count: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct PendingLuaProposalFfi {
    pub from_device_name: String,
    pub sha384_hex: String,
    pub script: String,
}

#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct ClipboardSyncItemFfi {
    pub item_id: String,
    pub origin_device_id_hex: String,
    pub origin_device_name: String,
    pub created_unix_ms: u64,
    pub sha384_hex: String,
    pub text: String,
}

#[derive(uniffi::Object)]
pub struct HubLinkPendingSession {
    client: HubClient,
    session: HubLinkSession,
    blob: Mutex<Option<DeviceCredentialsBlob>>,
}

#[uniffi::export]
pub fn start_hub_link(
    mut local_credentials_json: Vec<u8>,
    local_device_name: String,
) -> Result<Arc<HubLinkPendingSession>, FfiError> {
    let clean_name =
        sanitize_device_name(&local_device_name).map_err(|e| FfiError::Engine(e.to_string()))?;
    let blob_res = DeviceCredentialsBlob::from_json_bytes(&local_credentials_json);
    local_credentials_json.zeroize();
    let blob = blob_res.map_err(|e| FfiError::Engine(format!("invalid credentials json: {e}")))?;
    let identity =
        MlDsa87Identity::from_seed(blob.mldsa87_seed).map_err(|e| FfiError::Engine(e.to_string()))?;
    let base_url = if blob.hub_base_url.trim().is_empty() {
        DEFAULT_HUB_BASE_URL
    } else {
        blob.hub_base_url.trim()
    };
    let client = HubClient::new(base_url).map_err(|e| FfiError::Engine(e.to_string()))?;
    let session = client
        .start_link(&identity, &clean_name, PlatformKind::Android, false)
        .map_err(|e| FfiError::Engine(format!("start_hub_link failed: {e}")))?;
    Ok(Arc::new(HubLinkPendingSession {
        client,
        session,
        blob: Mutex::new(Some(blob)),
    }))
}

#[uniffi::export]
impl HubLinkPendingSession {
    pub fn user_code(&self) -> String {
        self.session.user_code.clone()
    }

    pub fn verify_url(&self) -> String {
        self.session.verify_url.clone()
    }

    pub fn poll_once(&self) -> Result<HubLinkPollOutcome, FfiError> {
        match self
            .client
            .poll_link(&self.session)
            .map_err(|e| FfiError::Engine(format!("poll_link failed: {e}")))?
        {
            HubLinkPollResult::Pending => Ok(HubLinkPollOutcome::Pending),
            HubLinkPollResult::Expired => Ok(HubLinkPollOutcome::Expired),
            HubLinkPollResult::Linked {
                self_device_id,
                device_token,
                peers,
            } => {
                let mut slot = self
                    .blob
                    .lock()
                    .map_err(|_| FfiError::Engine("hub link session mutex poisoned".to_owned()))?;
                let mut blob = slot.take().ok_or_else(|| {
                    FfiError::Engine("hub link session already completed".to_owned())
                })?;
                if self_device_id != [0_u8; 16] {
                    blob.device_id = self_device_id;
                }
                let final_self_id = blob.device_id;
                blob.device_token = Some(device_token);
                let mut merged_count = 0_u32;
                for entry in peers {
                    if entry.device_id == final_self_id {
                        continue;
                    }
                    if entry.trusted_peer.validate().is_err()
                        || blob.is_peer_revoked(&entry.device_id, &entry.trusted_peer.pubkey_sha384)
                    {
                        continue;
                    }
                    // Never allow Hub to overwrite a QR-paired (`!hub_only`) peer's pubkey or device_id.
                    let qr_conflict = blob.trusted_peers.iter().any(|existing| {
                        !existing.hub_only
                            && ((existing.device_id == entry.trusted_peer.device_id
                                && existing.pubkey_sha384 != entry.trusted_peer.pubkey_sha384)
                                || (existing.pubkey_sha384 == entry.trusted_peer.pubkey_sha384
                                    && existing.device_id != entry.trusted_peer.device_id))
                    });
                    if qr_conflict {
                        continue;
                    }
                    if let Some(local_qr) = blob.trusted_peers.iter_mut().find(|existing| {
                        !existing.hub_only
                            && existing.device_id == entry.trusted_peer.device_id
                            && existing.pubkey_sha384 == entry.trusted_peer.pubkey_sha384
                    }) {
                        local_qr.device_name = entry.trusted_peer.device_name.clone();
                        local_qr.can_serve_compute = entry.trusted_peer.can_serve_compute;
                        merged_count = merged_count.saturating_add(1);
                        continue;
                    }
                    let existing_secret = blob
                        .trusted_peers
                        .iter()
                        .find(|existing| {
                            existing.hub_only
                                && existing.device_id == entry.trusted_peer.device_id
                                && existing.pubkey_sha384 == entry.trusted_peer.pubkey_sha384
                        })
                        .and_then(|p| p.mdns_secret);
                    let mut peer = entry.trusted_peer;
                    if peer.mdns_secret.is_none() {
                        peer.mdns_secret = existing_secret;
                    }
                    peer.hub_only = true;
                    blob.trusted_peers.retain(|existing| {
                        !(existing.hub_only
                            && (existing.device_id == peer.device_id
                                || existing.pubkey_sha384 == peer.pubkey_sha384))
                    });
                    blob.trusted_peers.push(peer);
                    merged_count = merged_count.saturating_add(1);
                }
                let updated_credentials_json = blob
                    .to_json_bytes()
                    .map_err(|e| FfiError::Engine(e.to_string()))?;
                Ok(HubLinkPollOutcome::Linked {
                    updated_credentials_json,
                    self_device_id_hex: format_uuid(&final_self_id),
                    peer_count: merged_count,
                })
            }
        }
    }
}

#[uniffi::export]
pub fn is_hub_account_linked(mut credentials_json: Vec<u8>) -> bool {
    let linked = DeviceCredentialsBlob::from_json_bytes(&credentials_json)
        .map(|blob| blob.device_token.is_some())
        .unwrap_or(false);
    credentials_json.zeroize();
    linked
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[uniffi::export]
pub fn unlink_hub_account(mut credentials_json: Vec<u8>) -> Result<Vec<u8>, FfiError> {
    let blob_res = DeviceCredentialsBlob::from_json_bytes(&credentials_json);
    credentials_json.zeroize();
    let mut blob =
        blob_res.map_err(|e| FfiError::Engine(format!("invalid credentials json: {e}")))?;
    if let Some(ref mut tok) = blob.device_token {
        tok.zeroize();
    }
    blob.device_token = None;
    blob.trusted_peers.retain(|p| !p.hub_only);
    blob.to_json_bytes()
        .map_err(|e| FfiError::Engine(e.to_string()))
}

/// Unlinks the Hub account and strips `hub_only` peers ONLY if the persisted `device_token`
/// matches `expected_token_sha384_hex` (constant-time), preventing a delayed HTTP 401 event from
/// wiping a freshly rebound Hub account.
#[uniffi::export]
pub fn unlink_hub_account_if_token_sha384_matches(
    mut credentials_json: Vec<u8>,
    expected_token_sha384_hex: String,
) -> Result<Option<Vec<u8>>, FfiError> {
    let blob_res = DeviceCredentialsBlob::from_json_bytes(&credentials_json);
    credentials_json.zeroize();
    let mut blob =
        blob_res.map_err(|e| FfiError::Engine(format!("invalid credentials json: {e}")))?;
    let expected_hex = expected_token_sha384_hex.trim().to_ascii_lowercase();
    let matches = blob.device_token.as_ref().is_some_and(|tok| {
        let actual_hex = encode_hex(&sha384_bytes(tok));
        constant_time_eq(actual_hex.as_bytes(), expected_hex.as_bytes())
    });
    if !matches {
        return Ok(None);
    }
    if let Some(ref mut tok) = blob.device_token {
        tok.zeroize();
    }
    blob.device_token = None;
    blob.trusted_peers.retain(|p| !p.hub_only);
    let updated = blob
        .to_json_bytes()
        .map_err(|e| FfiError::Engine(e.to_string()))?;
    Ok(Some(updated))
}

struct PendingPairingInner {
    runtime: Option<tokio::runtime::Runtime>,
    client: P2pClient,
    conn: P2pConnection,
    recv: P2pRecvStream,
    blob: DeviceCredentialsBlob,
    ticket: QrPairingTicket,
    ekm: [u8; SHA384_BYTES],
    pc_pubkey: [u8; MLDSA87_PUBKEY_BYTES],
    pc_fp48: [u8; SHA384_BYTES],
    mobile_fp48: [u8; SHA384_BYTES],
}

impl Drop for PendingPairingInner {
    fn drop(&mut self) {
        self.ekm.zeroize();
        self.ticket.nonce.zeroize();
        self.conn.close(0u32.into(), b"pairing-ended");
        self.client.close();
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_background();
        }
    }
}

#[derive(uniffi::Object)]
pub struct PairingPendingSession {
    sas_code: String,
    peer_addr_str: String,
    peer_fp_short: String,
    cancelled: Arc<AtomicBool>,
    cancel_notify: Arc<tokio::sync::Notify>,
    conn_slot: Arc<Mutex<Option<P2pConnection>>>,
    inner: Mutex<Option<PendingPairingInner>>,
}

impl Drop for PairingPendingSession {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn platform_display(platform: PlatformKind) -> &'static str {
    match platform {
        PlatformKind::Windows => "Windows",
        PlatformKind::MacOS => "macOS",
        PlatformKind::Android => "Android",
    }
}

fn decode_hex_16_ffi(hex: &str) -> Result<[u8; 16], FfiError> {
    if hex.len() != 32 {
        return Err(FfiError::Engine("invalid device_id_hex length".to_owned()));
    }
    let mut out = [0_u8; 16];
    let bytes = hex.as_bytes();
    for i in 0..16 {
        let hi = (bytes[i * 2] as char)
            .to_digit(16)
            .ok_or_else(|| FfiError::Engine("invalid hex digit".to_owned()))?;
        let lo = (bytes[i * 2 + 1] as char)
            .to_digit(16)
            .ok_or_else(|| FfiError::Engine("invalid hex digit".to_owned()))?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Ok(out)
}

#[uniffi::export]
pub fn generate_device_credentials() -> Result<Vec<u8>, FfiError> {
    let identity = MlDsa87Identity::generate().map_err(|e| FfiError::Engine(e.to_string()))?;
    let device_id = generate_device_id().map_err(|e| FfiError::Engine(e.to_string()))?;
    let blob = DeviceCredentialsBlob::new_unlinked(device_id, &identity);
    blob.to_json_bytes()
        .map_err(|e| FfiError::Engine(e.to_string()))
}

#[uniffi::export]
pub fn list_trusted_peers(
    mut credentials_json: Vec<u8>,
) -> Result<Vec<TrustedPeerSummary>, FfiError> {
    let blob_res = DeviceCredentialsBlob::from_json_bytes(&credentials_json);
    credentials_json.zeroize();
    let blob = blob_res.map_err(|e| FfiError::Engine(format!("invalid credentials json: {e}")))?;
    Ok(blob
        .trusted_peers
        .iter()
        .map(|p| TrustedPeerSummary {
            device_id_hex: encode_hex(&p.device_id),
            device_name: p.device_name.clone(),
            platform: platform_display(p.platform).to_owned(),
            fingerprint_short: encode_hex(&p.pubkey_sha384).chars().take(16).collect(),
        })
        .collect())
}

#[uniffi::export]
pub fn remove_trusted_peer(
    mut credentials_json: Vec<u8>,
    device_id_hex: String,
) -> Result<Vec<u8>, FfiError> {
    let blob_res = DeviceCredentialsBlob::from_json_bytes(&credentials_json);
    credentials_json.zeroize();
    let mut blob =
        blob_res.map_err(|e| FfiError::Engine(format!("invalid credentials json: {e}")))?;
    let mut removed_entries = Vec::new();
    blob.trusted_peers.retain(|p| {
        let matches = encode_hex(&p.device_id).eq_ignore_ascii_case(&device_id_hex);
        if matches {
            let sha = if p.pubkey_sha384.len() == SHA384_BYTES {
                p.pubkey_sha384.clone()
            } else if p.mldsa87_pubkey.len() == MLDSA87_PUBKEY_BYTES {
                sha384_bytes(&p.mldsa87_pubkey).to_vec()
            } else {
                p.pubkey_sha384.clone()
            };
            removed_entries.push((p.device_id, sha));
        }
        !matches
    });
    for (id, sha) in removed_entries {
        blob.record_revoked_peer(id, &sha);
    }
    blob.to_json_bytes()
        .map_err(|e| FfiError::Engine(e.to_string()))
}

#[uniffi::export]
pub fn match_mdns_peer_tag(mut credentials_json: Vec<u8>, tag16: String) -> Option<String> {
    let blob_res = DeviceCredentialsBlob::from_json_bytes(&credentials_json).ok();
    credentials_json.zeroize();
    let blob = blob_res?;
    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    match_mdns_tag16(&tag16, &blob.trusted_peers, unix_secs)
        .map(|peer| encode_hex(&peer.device_id))
}

#[uniffi::export]
pub fn decode_qr_luma(
    width: u32,
    height: u32,
    row_stride: u32,
    pixel_stride: u32,
    y_plane: Vec<u8>,
) -> Option<String> {
    if width == 0 || height == 0 || pixel_stride == 0 || width > 4096 || height > 4096 {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let rs = row_stride as usize;
    let ps = pixel_stride as usize;
    let last_idx = (h - 1).checked_mul(rs)?.checked_add((w - 1).checked_mul(ps)?)?;
    if y_plane.len() <= last_idx {
        return None;
    }

    let mut img = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
        y_plane[y * rs + x * ps]
    });
    let mut fallback: Option<String> = None;
    for grid in img.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            if content.starts_with("cnime://pair?") {
                return Some(content);
            }
            if fallback.is_none() {
                fallback = Some(content);
            }
        }
    }
    fallback
}

#[uniffi::export]
pub fn connect_pairing_qr(
    uri: String,
    mut local_credentials_json: Vec<u8>,
    local_device_name: String,
) -> Result<Arc<PairingPendingSession>, FfiError> {
    let clean_name =
        sanitize_device_name(&local_device_name).map_err(|e| FfiError::Engine(e.to_string()))?;
    let ticket = QrPairingTicket::from_uri(&uri).map_err(|e| FfiError::Engine(e.to_string()))?;
    let blob_res = DeviceCredentialsBlob::from_json_bytes(&local_credentials_json);
    local_credentials_json.zeroize();
    let blob = blob_res.map_err(|e| FfiError::Engine(format!("invalid credentials json: {e}")))?;
    let identity =
        MlDsa87Identity::from_seed(blob.mldsa87_seed).map_err(|e| FfiError::Engine(e.to_string()))?;
    let mobile_fp48 = identity.fingerprint_sha384();
    let learned_pk = Arc::new(Mutex::new(None));
    let bind_addr = if ticket.addr.is_ipv6() {
        SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0)
    } else {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0)
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(|e| FfiError::Engine(format!("tokio runtime: {e}")))?;
    let client = {
        let _guard = runtime.enter();
        P2pClient::new(
            bind_addr,
            &identity,
            TrustPolicy::PairingFingerprint {
                expected_sha384: ticket.fingerprint_sha384,
                learned_pubkey: Arc::clone(&learned_pk),
            },
        )
        .map_err(|e| FfiError::Engine(e.to_string()))?
    };

    let (conn, recv, ekm, sas_code, pc_pubkey) = runtime.block_on(async {
        let conn = tokio::time::timeout(Duration::from_secs(5), client.connect(ticket.addr))
            .await
            .map_err(|_| FfiError::Engine("连接电脑超时（5 秒），请确认双方处于同一局域网。".to_owned()))?
            .map_err(|e| FfiError::Engine(format!("连接电脑失败：{e}")))?;
        let pc_pubkey = learned_pk
            .lock()
            .ok()
            .and_then(|g| *g)
            .ok_or_else(|| FfiError::Engine("未能验证电脑证书公钥".to_owned()))?;
        let ekm =
            export_pairing_ekm(&conn, &ticket.nonce).map_err(|e| FfiError::Engine(e.to_string()))?;
        let sas_raw = derive_sas_code(&ekm, &ticket.fingerprint_sha384, &mobile_fp48);
        let sas_grouped = format_sas_grouped(&sas_raw);
        let proof =
            compute_pair_request_proof(&ticket.nonce, &ekm, &mobile_fp48, &ticket.fingerprint_sha384);
        let req = PairRequestV2 {
            device_id_hex: encode_hex(&blob.device_id),
            device_name: clean_name,
            platform: PlatformKind::Android,
            proof_b64: encode_proof_b64(&proof),
        };
        let body = serde_json::to_string(&req).map_err(|e| FfiError::Engine(e.to_string()))?;
        let (mut send, recv) = conn
            .open_bi()
            .await
            .map_err(|e| FfiError::Engine(format!("打开配对流失败：{e}")))?;
        write_envelope_frame(
            &mut send,
            &SyncEnvelope {
                kind: "pair.request.v2".to_owned(),
                revision: 2,
                body,
            },
        )
        .await
        .map_err(|e| FfiError::Engine(e.to_string()))?;
        send.finish()
            .map_err(|e| FfiError::Engine(format!("发送配对请求失败：{e}")))?;
        Ok::<_, FfiError>((conn, recv, ekm, sas_grouped, pc_pubkey))
    })?;

    let peer_addr_str = ticket.addr.to_string();
    let peer_fp_short: String = encode_hex(&ticket.fingerprint_sha384).chars().take(16).collect();
    let pc_fp48 = ticket.fingerprint_sha384;
    let conn_slot = Arc::new(Mutex::new(Some(conn.clone())));

    Ok(Arc::new(PairingPendingSession {
        sas_code,
        peer_addr_str,
        peer_fp_short,
        cancelled: Arc::new(AtomicBool::new(false)),
        cancel_notify: Arc::new(tokio::sync::Notify::new()),
        conn_slot,
        inner: Mutex::new(Some(PendingPairingInner {
            runtime: Some(runtime),
            client,
            conn,
            recv,
            blob,
            ticket,
            ekm,
            pc_pubkey,
            pc_fp48,
            mobile_fp48,
        })),
    }))
}

#[uniffi::export]
impl PairingPendingSession {
    pub fn sas_code(&self) -> String {
        self.sas_code.clone()
    }

    pub fn peer_addr(&self) -> String {
        self.peer_addr_str.clone()
    }

    pub fn peer_fingerprint_short(&self) -> String {
        self.peer_fp_short.clone()
    }

    pub fn await_confirmation(&self, timeout_ms: u32) -> Result<PairingConfirmedOutcome, FfiError> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(FfiError::Engine("配对已取消".to_owned()));
        }
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| FfiError::Engine("pairing session poisoned".to_owned()))?
            .take()
            .ok_or_else(|| FfiError::Engine("配对会话已结束或被取消".to_owned()))?;

        let wait = Duration::from_millis(u64::from(timeout_ms.clamp(1_000, 60_000)));
        let cancel_notify = Arc::clone(&self.cancel_notify);
        let cancelled = Arc::clone(&self.cancelled);
        let rt = inner
            .runtime
            .as_ref()
            .ok_or_else(|| FfiError::Engine("pairing runtime unavailable".to_owned()))?;
        let res = rt.block_on(async {
            let env = tokio::select! {
                _ = cancel_notify.notified() => {
                    return Err(FfiError::Engine("配对已取消".to_owned()));
                }
                read_res = tokio::time::timeout(
                    wait,
                    read_envelope_frame(&mut inner.recv, MAX_PAIRING_ENVELOPE_BYTES),
                ) => {
                    read_res
                        .map_err(|_| FfiError::Engine("等待电脑端确认超时，请重新扫码。".to_owned()))?
                        .map_err(|e| FfiError::Engine(format!("未收到电脑端确认：{e}")))?
                }
            };
            if cancelled.load(Ordering::Acquire) {
                return Err(FfiError::Engine("配对已取消".to_owned()));
            }
            if env.kind != "pair.ack.v2" {
                return Err(FfiError::Engine("收到未知的配对响应类型".to_owned()));
            }
            let ack: PairAckV2 =
                serde_json::from_str(&env.body).map_err(|e| FfiError::Engine(e.to_string()))?;
            if !ack.accepted {
                return Err(FfiError::Engine("电脑端拒绝或取消了配对请求".to_owned()));
            }
            let ack_proof =
                decode_proof_b64(&ack.ack_proof_b64).map_err(|e| FfiError::Engine(e.to_string()))?;
            verify_pair_ack_proof(
                &inner.ticket.nonce,
                &inner.ekm,
                &inner.pc_fp48,
                &inner.mobile_fp48,
                &ack_proof,
            )
            .map_err(|e| FfiError::Engine(e.to_string()))?;
            let pc_name = sanitize_device_name(&ack.pc_device_name)
                .map_err(|e| FfiError::Engine(e.to_string()))?;
            let pc_id = decode_hex_16_ffi(&ack.pc_device_id_hex)?;
            let mdns_secret = ack
                .mdns_secret_b64
                .as_deref()
                .and_then(|s| decode_mdns_secret_b64(s).ok());
            if cancelled.load(Ordering::Acquire) {
                return Err(FfiError::Engine("配对已取消".to_owned()));
            }
            let peer = TrustedPeer {
                device_id: pc_id,
                device_name: pc_name.clone(),
                platform: ack.pc_platform,
                can_serve_compute: true,
                pubkey_sha384: inner.pc_fp48.to_vec(),
                mldsa87_pubkey: inner.pc_pubkey.to_vec(),
                mdns_secret,
                hub_only: false,
            };
            inner.blob.unrevoke_peer(&pc_id, &inner.pc_fp48);
            inner
                .blob
                .trusted_peers
                .retain(|p| p.device_id != pc_id && p.pubkey_sha384 != inner.pc_fp48.as_slice());
            inner.blob.trusted_peers.push(peer);
            let updated_credentials_json = inner
                .blob
                .to_json_bytes()
                .map_err(|e| FfiError::Engine(e.to_string()))?;
            Ok(PairingConfirmedOutcome {
                updated_credentials_json,
                peer_device_name: pc_name,
                peer_addr: inner.ticket.addr.to_string(),
                peer_fingerprint_short: self.peer_fp_short.clone(),
            })
        });

        if let Ok(mut c) = self.conn_slot.lock() {
            c.take();
        }
        inner.conn.close(0u32.into(), b"pairing-finished");
        if let Some(rt) = inner.runtime.as_ref() {
            rt.block_on(async {
                tokio::time::sleep(Duration::from_millis(2)).await;
            });
        }
        drop(inner);
        res
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.cancel_notify.notify_waiters();
        if let Ok(mut c) = self.conn_slot.lock() {
            if let Some(conn) = c.take() {
                conn.close(0u32.into(), b"pairing-cancelled");
            }
        }
        if let Ok(mut slot) = self.inner.lock() {
            if let Some(inner) = slot.take() {
                drop(inner);
            }
        }
    }
}

struct MobileUserDataState {
    data: UserData,
    local_node_id: Option<[u8; 8]>,
    dirty_seq: u64,
    saved_seq: u64,
}

impl Default for MobileUserDataState {
    fn default() -> Self {
        Self {
            data: UserData::default(),
            local_node_id: None,
            dirty_seq: 0,
            saved_seq: 0,
        }
    }
}

fn current_learning_time_bucket() -> u32 {
    let days = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400);
    u32::try_from(days).unwrap_or(u32::MAX)
}

fn normalize_space_pinyin(raw: &str) -> String {
    raw.split(|ch: char| ch.is_ascii_whitespace() || ch == '\'')
        .filter(|part| !part.is_empty())
        .map(|part| part.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

fn merge_user_terms_into_resolution(
    user_data: &UserData,
    resolution: &mut CandidateResolution,
) -> std::io::Result<HashSet<u64>> {
    let readings = resolution
        .candidates
        .iter()
        .filter(|candidate| {
            candidate.pinyin.len() <= ime_user_data::MAX_PINYIN_BYTES
                && candidate.pinyin.split_ascii_whitespace().count()
                    <= ime_user_data::MAX_PINYIN_SYLLABLES
        })
        .map(|candidate| (candidate.pinyin.clone(), ()))
        .collect::<BTreeMap<_, ()>>();
    let base_anchor = resolution
        .candidates
        .first()
        .map_or(0.0, |candidate| candidate.weight);
    let mut changed = false;
    let mut own = HashSet::new();
    for reading in readings.keys().take(8) {
        for ranked in user_data.query(reading, 16, false)? {
            let syllables = ranked.entry.pinyin.split_ascii_whitespace().count();
            let stable_id = stable_candidate_id(&ranked.entry.text, &ranked.entry.pinyin);
            let boosted_weight = base_anchor + ranked.score;
            if ranked.entry.origin != TermOrigin::Imported {
                own.insert(stable_id);
            }
            if ranked.entry.origin == TermOrigin::Learned {
                if let Some(existing) = resolution
                    .candidates
                    .iter_mut()
                    .filter(|c| c.stable_id == stable_id)
                    .max_by(|left, right| {
                        left.lexical_coverage
                            .covered_syllables
                            .cmp(&right.lexical_coverage.covered_syllables)
                            .then_with(|| left.weight.total_cmp(&right.weight))
                    })
                {
                    existing.weight = existing.weight.max(boosted_weight);
                    existing.source_role = LexiconLayerRole::Trusted;
                    existing.lexical_coverage = DecodedLexicalCoverage {
                        covered_syllables: syllables,
                        total_syllables: syllables,
                    };
                    changed = true;
                    continue;
                }
            }
            if let Some(existing) = resolution.candidates.iter_mut().find(|candidate| {
                candidate.stable_id == stable_id
                    || (candidate.term == ranked.entry.text
                        && candidate.pinyin == ranked.entry.pinyin)
            }) {
                existing.weight = existing.weight.max(boosted_weight);
                existing.source_role = LexiconLayerRole::Trusted;
                existing.terms = vec![ranked.entry.text.clone()];
                existing.term_pinyin = vec![ranked.entry.pinyin.clone()];
                existing.lexical_coverage = DecodedLexicalCoverage {
                    covered_syllables: syllables,
                    total_syllables: syllables,
                };
                changed = true;
                continue;
            }
            resolution.candidates.push(Candidate {
                stable_id,
                term: ranked.entry.text.clone(),
                pinyin: ranked.entry.pinyin.clone(),
                weight: boosted_weight,
                score_kind: resolution
                    .candidates
                    .first()
                    .map_or(CandidateScoreKind::LexiconFrequency, |c| c.score_kind),
                source_role: LexiconLayerRole::Trusted,
                lexical_coverage: DecodedLexicalCoverage {
                    covered_syllables: syllables,
                    total_syllables: syllables,
                },
                terms: vec![ranked.entry.text],
                term_pinyin: vec![ranked.entry.pinyin],
            });
            changed = true;
        }
    }
    if changed {
        resolution.candidates.sort_by(|left, right| {
            right
                .weight
                .total_cmp(&left.weight)
                .then_with(|| left.term.cmp(&right.term))
                .then_with(|| left.stable_id.cmp(&right.stable_id))
        });
    }
    Ok(own)
}

const LONG_TERM_MIN_CHOICES: f32 = 1.75;

fn apply_mobile_personalization(
    rows: &mut Vec<(Candidate, usize)>,
    expected_consumed: usize,
    fallback_pinyin: &str,
    left_context: &str,
    semantic_tokens: &[String],
    user_data: &UserData,
    time_bucket: u32,
) {
    if rows
        .first()
        .is_none_or(|(_, consumed)| *consumed != expected_consumed)
    {
        return;
    }
    if left_context.is_empty()
        && user_data.learned_candidate_count() == 0
        && user_data.contextual_entry_count() == 0
    {
        return;
    }
    let pool: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter_map(|(idx, (_, consumed))| (*consumed == expected_consumed).then_some(idx))
        .collect();
    if pool.len() < 2 {
        return;
    }

    let mut chosen_index = None;
    let local: Vec<f32> = pool
        .iter()
        .map(|&idx| {
            let py = if rows[idx].0.pinyin.is_empty() {
                Cow::Borrowed(fallback_pinyin)
            } else {
                Cow::Owned(rows[idx].0.pinyin.replace(' ', ""))
            };
            user_data.contextual_candidate_boost_with_tokens(
                time_bucket,
                left_context,
                semantic_tokens,
                &py,
                &rows[idx].0.term,
                false,
            )
        })
        .collect();
    if let Some((best_pos, best_score)) = local
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(&a.0)))
    {
        if *best_score >= 0.20 {
            if best_pos == 0 {
                return;
            }
            if *best_score - local[0] >= 0.20 {
                chosen_index = Some(pool[best_pos]);
            }
        }
    }
    if chosen_index.is_none() {
        let with_context = !left_context.is_empty();
        let counts: Vec<f32> = pool
            .iter()
            .map(|&idx| {
                user_data.candidate_choice_count(
                    rows[idx].0.stable_id,
                    with_context,
                    time_bucket,
                    false,
                )
            })
            .collect();
        if let Some((best_pos, count)) = counts
            .iter()
            .enumerate()
            .skip(1)
            .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(&a.0)))
        {
            if *count >= LONG_TERM_MIN_CHOICES && *count >= 2.0 * counts[0] + 1.0 {
                chosen_index = Some(pool[best_pos]);
            }
        }
    }
    if let Some(idx) = chosen_index.filter(|&i| i > 0) {
        let winner = rows.remove(idx);
        rows.insert(0, winner);
    }
}

#[derive(Debug, uniffi::Error)]
pub enum FfiError {
    Engine(String),
}

impl std::fmt::Display for FfiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Engine(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for FfiError {}

#[uniffi::export]
pub fn evaluate_device_performance(total_ram_mb: u64, is_low_ram: bool) -> DevicePerformanceReport {
    // Run a lightweight deterministic pinyin + Lua micro-benchmark (5 iterations, take P95/max).
    let lua = LuaRuleEngine::with_default_rules().ok();
    let mut samples_us = Vec::with_capacity(5);
    let sample_cands = vec![
        LuaCandidate {
            text: "码农".to_owned(),
            annotation: None,
            tag: None,
            pin: false,
        },
        LuaCandidate {
            text: "输入法".to_owned(),
            annotation: None,
            tag: None,
            pin: false,
        },
    ];
    let table = ime_pinyin::PinyinTable::new_full_pinyin([
        "dang", "ma", "nong", "xiang", "yao", "ge", "shu", "ru", "fa",
    ])
    .ok();
    for _ in 0..5 {
        let start = Instant::now();
        if let Some(ref t) = table {
            let _ = t.segment("dangmanongxiangyaogeshurufa", 8);
        }
        if let Some(ref engine) = lua {
            let ctx = LuaInputContext::now("rq", "");
            let _ = engine.apply_on_candidates(&ctx, sample_cands.clone());
        }
        samples_us.push(start.elapsed().as_micros() as u64);
    }
    samples_us.sort_unstable();
    let benchmark_p95_us = samples_us.last().copied().unwrap_or(0);

    let allow_local_neural = !is_low_ram && total_ram_mb > 6144;
    DevicePerformanceReport {
        total_ram_mb,
        is_low_ram,
        benchmark_p95_us,
        recommended_mode: RunMode::SmartCollaborative,
        allow_local_neural,
    }
}

struct Stage1Assets {
    lexicon: Lexicon,
    hybrid_lm: Arc<HybridLanguageModel>,
    decoder: IncrementalDecoder,
}

fn attach_lm(lexicon: &mut Lexicon, hybrid_lm: &Arc<HybridLanguageModel>) {
    lexicon.set_word_transition_model(
        Arc::clone(hybrid_lm) as Arc<dyn ime_lexicon::WordTransitionModel>,
    );
}

impl Stage1Assets {
    fn embedded_bootstrap() -> Result<Self, FfiError> {
        let entries = vec![
            SourceEntry { term: "当".into(), pinyin: "dang".into(), weight: 8000.0 },
            SourceEntry { term: "码".into(), pinyin: "ma".into(), weight: 8500.0 },
            SourceEntry { term: "农".into(), pinyin: "nong".into(), weight: 7500.0 },
            SourceEntry { term: "码农".into(), pinyin: "ma nong".into(), weight: 65000.0 },
            SourceEntry { term: "马农".into(), pinyin: "ma nong".into(), weight: 5000.0 },
            SourceEntry { term: "想".into(), pinyin: "xiang".into(), weight: 9000.0 },
            SourceEntry { term: "要".into(), pinyin: "yao".into(), weight: 9000.0 },
            SourceEntry { term: "个".into(), pinyin: "ge".into(), weight: 9500.0 },
            SourceEntry { term: "输".into(), pinyin: "shu".into(), weight: 7000.0 },
            SourceEntry { term: "入".into(), pinyin: "ru".into(), weight: 7000.0 },
            SourceEntry { term: "法".into(), pinyin: "fa".into(), weight: 8000.0 },
            SourceEntry { term: "输入法".into(), pinyin: "shu ru fa".into(), weight: 80000.0 },
            SourceEntry {
                term: "当码农想要个输入法".into(),
                pinyin: "dang ma nong xiang yao ge shu ru fa".into(),
                weight: 95000.0,
            },
            SourceEntry { term: "你".into(), pinyin: "ni".into(), weight: 9500.0 },
            SourceEntry { term: "好".into(), pinyin: "hao".into(), weight: 9500.0 },
            SourceEntry { term: "你好".into(), pinyin: "ni hao".into(), weight: 90000.0 },
            SourceEntry { term: "世".into(), pinyin: "shi".into(), weight: 8000.0 },
            SourceEntry { term: "界".into(), pinyin: "jie".into(), weight: 8000.0 },
            SourceEntry { term: "世界".into(), pinyin: "shi jie".into(), weight: 85000.0 },
            SourceEntry { term: "代".into(), pinyin: "dai".into(), weight: 7500.0 },
            SourceEntry { term: "代码".into(), pinyin: "dai ma".into(), weight: 82000.0 },
            SourceEntry { term: "测".into(), pinyin: "ce".into(), weight: 7000.0 },
            SourceEntry { term: "试".into(), pinyin: "shi".into(), weight: 7200.0 },
            SourceEntry { term: "测试".into(), pinyin: "ce shi".into(), weight: 78000.0 },
            SourceEntry { term: "密".into(), pinyin: "mi".into(), weight: 6500.0 },
            SourceEntry { term: "密码".into(), pinyin: "mi ma".into(), weight: 76000.0 },
            SourceEntry { term: "米码".into(), pinyin: "mi ma".into(), weight: 4000.0 },
            SourceEntry { term: "本".into(), pinyin: "ben".into(), weight: 7500.0 },
            SourceEntry { term: "地".into(), pinyin: "di".into(), weight: 8500.0 },
            SourceEntry { term: "本地".into(), pinyin: "ben di".into(), weight: 72000.0 },
            SourceEntry { term: "协".into(), pinyin: "xie".into(), weight: 6000.0 },
            SourceEntry { term: "同".into(), pinyin: "tong".into(), weight: 7500.0 },
            SourceEntry { term: "协同".into(), pinyin: "xie tong".into(), weight: 68000.0 },
            SourceEntry { term: "后".into(), pinyin: "hou".into(), weight: 8000.0 },
            SourceEntry { term: "量".into(), pinyin: "liang".into(), weight: 7000.0 },
            SourceEntry { term: "子".into(), pinyin: "zi".into(), weight: 8000.0 },
            SourceEntry { term: "后量子".into(), pinyin: "hou liang zi".into(), weight: 70000.0 },
            SourceEntry { term: "日".into(), pinyin: "ri".into(), weight: 8000.0 },
            SourceEntry { term: "期".into(), pinyin: "qi".into(), weight: 7500.0 },
            SourceEntry { term: "日期".into(), pinyin: "ri qi".into(), weight: 60000.0 },
            SourceEntry { term: "时".into(), pinyin: "shi".into(), weight: 8500.0 },
            SourceEntry { term: "间".into(), pinyin: "jian".into(), weight: 8000.0 },
            SourceEntry { term: "时间".into(), pinyin: "shi jian".into(), weight: 65000.0 },
        ];
        let lex_bytes = encode(&entries).map_err(|e| FfiError::Engine(e.to_string()))?;
        let mut lexicon =
            Lexicon::from_bytes(lex_bytes).map_err(|e| FfiError::Engine(e.to_string()))?;

        let mut words = vec![
            ("<unk>".to_owned(), 1e-6_f64, 0.9_f64),
            ("<s>".to_owned(), 1e-4_f64, 0.9_f64),
        ];
        let mut seen_words = HashSet::new();
        let mut chars = vec![('\0', 1e-6_f64, 0.9_f64), ('\x01', 1e-4_f64, 0.9_f64)];
        let mut seen_chars = HashSet::new();
        for entry in &entries {
            if seen_words.insert(entry.term.clone()) {
                words.push((entry.term.clone(), 0.01, 0.5));
            }
            for ch in entry.term.chars() {
                if seen_chars.insert(ch) {
                    chars.push((ch, 0.01, 0.5));
                }
            }
        }
        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words,
            chars,
            word_bigrams: Vec::new(),
            word_trigrams: Vec::new(),
            char_bigrams: Vec::new(),
            char_trigrams: Vec::new(),
        })
        .map_err(|e| FfiError::Engine(e.to_string()))?;
        let hybrid_lm = Arc::new(
            HybridLanguageModel::from_bytes(lm_bytes)
                .map_err(|e| FfiError::Engine(e.to_string()))?,
        );
        attach_lm(&mut lexicon, &hybrid_lm);
        Ok(Self {
            lexicon,
            hybrid_lm,
            decoder: IncrementalDecoder::default(),
        })
    }
}

const MAX_SYNC_ENVELOPE_BYTES: usize = 4 * 1024 * 1024;
const SYNC_EXPORT_CHUNK_BYTES: usize = 1024 * 1024;
const MAX_SYNC_CHUNKS_RECV: usize = 2_048;
const MAX_LUA_PROPOSAL_BYTES: usize = 64 * 1024;
const P2P_COOLDOWN_SECS: u64 = 60;
const HUB_PEERS_CACHE_SECS: u64 = 60;
const P2P_LAN_RACE_BUDGET_MS: u64 = 1_500;
const P2P_WAN_RACE_BUDGET_MS: u64 = 3_500;
const P2P_LAN_HEADSTART_MS: u64 = 200;

#[derive(Serialize, Deserialize)]
struct UserDataSyncChunkV2 {
    since_bucket: u32,
    chunk_b64: String,
}

#[derive(Serialize, Deserialize)]
struct UserDataSyncDoneV2 {
    since_bucket: u32,
    chunk_count: u32,
}

#[derive(Serialize, Deserialize)]
struct UserDataSyncAckChunkV2 {
    chunk_b64: String,
}

#[derive(Serialize, Deserialize)]
struct UserDataSyncAckDoneV2 {
    changed: bool,
    chunk_count: u32,
}

#[derive(Serialize, Deserialize)]
struct UserDataSyncResp {
    changed: bool,
    chunks_b64: Vec<String>,
}

#[derive(Serialize, Deserialize)]
struct LuaProposeReq {
    from_device_name: String,
    script: String,
}

async fn resolve_stun_probe_addr() -> Option<SocketAddr> {
    let raw = std::env::var("CNIME_STUN_PROBE_ADDR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_STUN_PROBE_HOST.to_owned());
    tokio::net::lookup_host(raw)
        .await
        .ok()?
        .find(SocketAddr::is_ipv4)
}

fn truncate_left_context_tail(raw: &str, max_chars: usize, max_bytes: usize) -> String {
    let mut chars_kept = 0_usize;
    let mut bytes_kept = 0_usize;
    let mut start_byte = raw.len();
    for (idx, ch) in raw.char_indices().rev() {
        let ch_len = ch.len_utf8();
        if chars_kept + 1 > max_chars || bytes_kept + ch_len > max_bytes {
            break;
        }
        chars_kept += 1;
        bytes_kept += ch_len;
        start_byte = idx;
    }
    raw[start_byte..].to_owned()
}

const MAX_INCOMING_CLIPBOARD_QUEUE: usize = 16;
static MOBILE_CLIP_ITEM_SEQ: AtomicU64 = AtomicU64::new(1);

fn spawn_incoming_bi_listener(
    runtime: &tokio::runtime::Runtime,
    conn: P2pConnection,
    pending_lua: Arc<Mutex<Option<PendingLuaProposalFfi>>>,
    clipboard_sync_enabled: Arc<AtomicBool>,
    incoming_clipboard: Arc<Mutex<Vec<ClipboardSyncItemFfi>>>,
) -> tokio::task::JoinHandle<()> {
    runtime.spawn(async move {
        while let Ok((mut send, mut recv)) = conn.accept_bi().await {
            let Ok(Ok(mut env)) = tokio::time::timeout(
                Duration::from_secs(15),
                read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES),
            )
            .await
            else {
                continue;
            };
            match env.kind.as_str() {
                "sync.lua.propose.v1" => {
                    let parsed = serde_json::from_str::<LuaProposeReq>(&env.body).ok();
                    let valid_req = match parsed {
                        Some(r)
                            if !r.script.trim().is_empty()
                                && r.script.len() <= MAX_LUA_PROPOSAL_BYTES =>
                        {
                            let script_check = r.script.clone();
                            let ok = tokio::task::spawn_blocking(move || {
                                validate_lua_proposal(&script_check).is_ok()
                            })
                            .await
                            .unwrap_or(false);
                            ok.then_some(r)
                        }
                        _ => None,
                    };
                    let resp_env = if let Some(req) = valid_req {
                        let from_name = sanitize_device_name(&req.from_device_name)
                            .unwrap_or_else(|_| "电脑".to_owned());
                        let sha384_hex = encode_hex(&sha384_bytes(req.script.as_bytes()));
                        if let Ok(mut slot) = pending_lua.lock() {
                            *slot = Some(PendingLuaProposalFfi {
                                from_device_name: from_name,
                                sha384_hex,
                                script: req.script,
                            });
                        }
                        SyncEnvelope {
                            kind: "sync.lua.queued.v1".to_owned(),
                            revision: 1,
                            body: r#"{"queued":true}"#.to_owned(),
                        }
                    } else {
                        SyncEnvelope {
                            kind: "sync.error.v1".to_owned(),
                            revision: 1,
                            body: r#"{"error":"invalid_lua_script"}"#.to_owned(),
                        }
                    };
                    if write_envelope_frame(&mut send, &resp_env).await.is_ok() {
                        let _ = send.finish();
                    }
                }
                CLIPBOARD_SYNC_KIND => {
                    let resp_env = if !clipboard_sync_enabled.load(Ordering::Acquire) {
                        env.body.zeroize();
                        SyncEnvelope {
                            kind: CLIPBOARD_DISABLED_KIND.to_owned(),
                            revision: 1,
                            body: r#"{"accepted":false}"#.to_owned(),
                        }
                    } else if let Some(mut item) = serde_json::from_str::<ClipboardSyncItemV1>(&env.body)
                        .ok()
                        .filter(|i| i.validate().is_ok())
                    {
                        env.body.zeroize();
                        let origin_name = sanitize_device_name(&item.origin_device_name)
                            .unwrap_or_else(|_| "PC".to_owned());
                        let ffi_item = ClipboardSyncItemFfi {
                            item_id: std::mem::take(&mut item.item_id),
                            origin_device_id_hex: std::mem::take(&mut item.origin_device_id_hex),
                            origin_device_name: origin_name,
                            created_unix_ms: item.created_unix_ms,
                            sha384_hex: std::mem::take(&mut item.sha384_hex),
                            text: std::mem::take(&mut item.text),
                        };
                        if let Ok(mut queue) = incoming_clipboard.lock() {
                            queue.retain(|q| !q.sha384_hex.eq_ignore_ascii_case(&ffi_item.sha384_hex));
                            queue.push(ffi_item);
                            if queue.len() > MAX_INCOMING_CLIPBOARD_QUEUE {
                                let overflow = queue.len() - MAX_INCOMING_CLIPBOARD_QUEUE;
                                queue.drain(0..overflow);
                            }
                        }
                        SyncEnvelope {
                            kind: CLIPBOARD_ACK_KIND.to_owned(),
                            revision: 1,
                            body: r#"{"accepted":true}"#.to_owned(),
                        }
                    } else {
                        env.body.zeroize();
                        SyncEnvelope {
                            kind: "sync.error.v1".to_owned(),
                            revision: 1,
                            body: r#"{"error":"invalid_clipboard_item"}"#.to_owned(),
                        }
                    };
                    if write_envelope_frame_with_limit(&mut send, &resp_env, MAX_PROBE_ENVELOPE_BYTES)
                        .await
                        .is_ok()
                    {
                        let _ = send.finish();
                    }
                }
                _ => {}
            }
        }
    })
}

const MAX_CONCURRENT_PROBE_PEERS: usize = 3;
const HUB_CLIENT_SHORT_TIMEOUT: Duration = Duration::from_secs(3);
const MULTI_PEER_GRACE_WINDOW_MS: u64 = 150;
const PROBE_PING_TIMEOUT_MS: u64 = 300;
const DRIFT_TIMEOUT_THRESHOLD: u32 = 3;
const DRIFT_REELECT_COOLDOWN_SECS: u64 = 30;

fn is_punch_candidate_ip_allowed(ip: IpAddr) -> bool {
    if ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => !v4.is_link_local() && !v4.is_broadcast(),
        IpAddr::V6(v6) => (v6.segments()[0] & 0xffc0) != 0xfe80,
    }
}

fn collect_local_punch_addrs(v4_port: u16, v6_port: Option<u16>) -> (Vec<String>, Vec<String>) {
    let mut lan = Vec::new();
    let mut ipv6 = Vec::new();
    if v4_port != 0 {
        if let Ok(sock) = std::net::UdpSocket::bind(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))) {
            if sock
                .connect(SocketAddr::from((Ipv4Addr::new(192, 0, 2, 1), 80)))
                .is_ok()
            {
                if let Ok(local) = sock.local_addr() {
                    if is_punch_candidate_ip_allowed(local.ip()) {
                        lan.push(SocketAddr::new(local.ip(), v4_port).to_string());
                    }
                }
            }
        }
    }
    if let Some(port) = v6_port.filter(|&p| p != 0) {
        if let Ok(sock) = std::net::UdpSocket::bind(SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))) {
            if sock
                .connect(SocketAddr::from((
                    Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1),
                    80,
                )))
                .is_ok()
            {
                if let Ok(local) = sock.local_addr() {
                    if is_punch_candidate_ip_allowed(local.ip()) {
                        ipv6.push(SocketAddr::new(local.ip(), port).to_string());
                    }
                }
            }
        }
    }
    (lan, ipv6)
}

#[derive(Clone)]
struct DialTarget {
    device_id: Option<[u8; 16]>,
    fallback_name: String,
    lan_addrs: Vec<SocketAddr>,
    ipv6_addrs: Vec<SocketAddr>,
    stun_v4: Option<([u8; 16], SocketAddr)>,
    fallback_infer_ms: u32,
    fallback_on_ac: bool,
}

struct ProbedCandidate {
    conn: P2pConnection,
    probe: ComputePeerProbe,
    info: ActivePeerInfoFfi,
}

async fn connect_via_client(
    addr: SocketAddr,
    client_v4: &P2pClient,
    client_v6: Option<&P2pClient>,
) -> Option<P2pConnection> {
    match (addr, client_v6) {
        (SocketAddr::V6(_), Some(c6)) => c6.connect(addr).await.ok(),
        (SocketAddr::V4(_), _) => client_v4.connect(addr).await.ok(),
        _ => None,
    }
}

async fn dial_single_target(
    target: DialTarget,
    client_v4: Arc<P2pClient>,
    client_v6: Option<Arc<P2pClient>>,
    hub_client: Option<HubClient>,
    device_token: Option<[u8; DEVICE_TOKEN_BYTES]>,
    trusted_meta: Arc<Vec<([u8; SHA384_BYTES], [u8; 16], String)>>,
    hub_unauthorized_flag: Arc<AtomicBool>,
    stun_probe_override: Option<SocketAddr>,
) -> Option<ProbedCandidate> {
    let has_lan = !target.lan_addrs.is_empty();
    let lan_addrs = target.lan_addrs.clone();
    let c4_lan = Arc::clone(&client_v4);
    let c6_lan = client_v6.clone();
    let lan_fut = async move {
        for addr in lan_addrs {
            if let Some(conn) = connect_via_client(addr, &c4_lan, c6_lan.as_deref()).await {
                return Some((conn, "LAN", true));
            }
        }
        None
    };

    let ipv6_addrs = target.ipv6_addrs.clone();
    let stun_v4 = target.stun_v4;
    let c4_wan = Arc::clone(&client_v4);
    let c6_wan = client_v6.clone();
    let wan_fut = async move {
        if ipv6_addrs.is_empty() && stun_v4.is_none() {
            return None;
        }
        if has_lan {
            tokio::time::sleep(Duration::from_millis(P2P_LAN_HEADSTART_MS)).await;
        }
        let c4_v6 = Arc::clone(&c4_wan);
        let c6_v6 = c6_wan.clone();
        let v6_fut = async move {
            for addr6 in ipv6_addrs {
                if let Some(conn) = connect_via_client(addr6, &c4_v6, c6_v6.as_deref()).await {
                    return Some((conn, "IPv6", false));
                }
            }
            None
        };
        let punch_fut = async move {
            let (target_id, pc_v4) = stun_v4?;
            let hub = hub_client?;
            let token = Zeroizing::new(device_token?);
            let stun_probe_addr = match stun_probe_override {
                Some(addr) => addr,
                None => resolve_stun_probe_addr().await?,
            };
            let public_v4 = c4_wan
                .stun_mux()
                .probe_public_addr(stun_probe_addr, Duration::from_millis(600))
                .await
                .ok()?;
            let pub_str = public_v4.to_string();
            let v4_port = c4_wan.stun_mux().local_addr().ok().map(|a| a.port()).unwrap_or(0);
            let v6_port = c6_wan
                .as_ref()
                .and_then(|c6| c6.stun_mux().local_addr().ok().map(|a| a.port()));
            let (my_lan, my_v6) = collect_local_punch_addrs(v4_port, v6_port);
            let hub_for_punch = hub.clone();
            let punch_res = tokio::task::spawn_blocking(move || {
                hub_for_punch.request_punch(
                    &token,
                    &target_id,
                    &my_lan,
                    &my_v6,
                    Some(pub_str.as_str()),
                )
            })
            .await
            .ok()?;
            if let Err(err) = punch_res {
                if err.is_unauthorized() {
                    hub_unauthorized_flag.store(true, Ordering::Release);
                }
                return None;
            }
            let targets = [pc_v4];
            let burst = c4_wan.stun_mux().send_punch_burst(&targets);
            let dial = async {
                tokio::time::sleep(Duration::from_millis(60)).await;
                c4_wan.connect(pc_v4).await
            };
            let (_, res) = tokio::join!(burst, dial);
            res.ok().map(|conn| (conn, "STUN", false))
        };
        race_two_tagged(v6_fut, punch_fut).await
    };

    let (conn, channel, is_lan) = race_two_tagged(lan_fut, wan_fut).await?;

    // Resolve peer device_id & fallback name from authenticated ML-DSA-87 leaf cert.
    let (resolved_id, meta_name) = match extract_peer_mldsa87_pubkey(&conn) {
        Ok(pk) => {
            let fp = sha384_bytes(&pk);
            if let Some((_, id, name)) = trusted_meta.iter().find(|(k, _, _)| k == &fp) {
                (*id, Some(name.clone()))
            } else {
                let mut fallback = [0_u8; 16];
                fallback.copy_from_slice(&fp[..16]);
                (target.device_id.unwrap_or(fallback), None)
            }
        }
        Err(_) => (target.device_id.unwrap_or([0_u8; 16]), None),
    };
    let fallback_name = meta_name
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| target.fallback_name.clone());

    let (rtt_ms, device_name, infer_benchmark_ms, on_ac_power, has_neural, clipboard_sync_enabled) =
        match probe_peer_rtt(&conn, Duration::from_millis(PROBE_PING_TIMEOUT_MS)).await {
            Ok((rtt, pong)) => {
                let clean_name = sanitize_device_name(&pong.device_name)
                    .ok()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(fallback_name);
                (
                    rtt,
                    clean_name,
                    pong.infer_benchmark_ms.clamp(1, 200),
                    pong.on_ac_power,
                    pong.has_neural,
                    pong.clipboard_sync_enabled,
                )
            }
            Err(_) => {
                // Backward compatibility with peers predating `probe.ping.v1`.
                let est_rtt = u32::try_from(conn.rtt().as_millis()).unwrap_or(10);
                (
                    est_rtt,
                    fallback_name,
                    target.fallback_infer_ms.clamp(1, 200),
                    target.fallback_on_ac,
                    true,
                    false,
                )
            }
        };

    let probe = ComputePeerProbe {
        device_id: resolved_id,
        quic_rtt_ms: rtt_ms,
        infer_benchmark_ms,
        on_ac_power,
        has_neural,
    };
    let info = ActivePeerInfoFfi {
        device_id_hex: format_uuid(&resolved_id),
        device_name,
        channel: channel.to_owned(),
        is_lan,
        rtt_ms,
        infer_benchmark_ms,
        on_ac_power,
        has_neural,
        clipboard_sync_enabled,
    };
    Some(ProbedCandidate { conn, probe, info })
}

async fn race_two_tagged<F1, F2, T>(f1: F1, f2: F2) -> Option<T>
where
    F1: std::future::Future<Output = Option<T>>,
    F2: std::future::Future<Output = Option<T>>,
{
    let mut done1 = false;
    let mut done2 = false;
    tokio::pin!(f1);
    tokio::pin!(f2);
    while !(done1 && done2) {
        tokio::select! {
            res = &mut f1, if !done1 => {
                done1 = true;
                if let Some(val) = res {
                    return Some(val);
                }
            }
            res = &mut f2, if !done2 => {
                done2 = true;
                if let Some(val) = res {
                    return Some(val);
                }
            }
        }
    }
    None
}

fn rank_hub_compute_candidates(peers: &[HubPeerEntry]) -> Vec<HubPeerEntry> {
    let mut compute_peers: Vec<HubPeerEntry> = peers
        .iter()
        .filter(|e| e.online && e.can_serve_compute)
        .cloned()
        .collect();
    let probes: Vec<ComputePeerProbe> = compute_peers
        .iter()
        .map(|e| ComputePeerProbe {
            device_id: e.device_id,
            quic_rtt_ms: 0,
            infer_benchmark_ms: u32::try_from(e.infer_benchmark_ms.max(0)).unwrap_or(0),
            on_ac_power: e.on_ac_power,
            has_neural: true,
        })
        .collect();
    let best_id = select_best_compute_peer(&probes);
    compute_peers.sort_by_key(|e| {
        let is_best = best_id == Some(e.device_id);
        let penalty = if e.on_ac_power { 0_i32 } else { 15 };
        (!is_best, i32::from(e.infer_benchmark_ms.max(0)) + penalty)
    });
    compute_peers
}

fn select_probed_winner(mut results: Vec<ProbedCandidate>) -> Option<ProbedCandidate> {
    if results.is_empty() {
        return None;
    }
    let probes: Vec<ComputePeerProbe> = results.iter().map(|r| r.probe.clone()).collect();
    let winner_idx = select_best_compute_peer(&probes)
        .and_then(|best_id| results.iter().position(|r| r.probe.device_id == best_id))
        .unwrap_or_else(|| {
            results
                .iter()
                .enumerate()
                .min_by_key(|(_, r)| (r.probe.effective_ms(), r.probe.quic_rtt_ms))
                .map_or(0, |(idx, _)| idx)
        });
    let winner = results.swap_remove(winner_idx);
    for loser in results {
        loser.conn.close(0u32.into(), b"not-selected");
    }
    Some(winner)
}

struct ReconciledHubState {
    active_hub_peers: Vec<HubPeerEntry>,
    pinned_pubkeys: Vec<[u8; MLDSA87_PUBKEY_BYTES]>,
    trusted_meta: Vec<([u8; SHA384_BYTES], [u8; 16], String)>,
}

/// Rebuilds `pinned_pubkeys` and `trusted_meta` strictly as `local_pinned ∪ active_hub_peers`,
/// skipping revoked device IDs/pubkeys and rejecting collisions against local QR-paired devices.
fn reconcile_hub_peers(
    self_device_id: [u8; 16],
    snapshot_peers: &[HubPeerEntry],
    revoked_peer_ids: &HashSet<[u8; 16]>,
    revoked_pubkey_sha384: &HashSet<[u8; SHA384_BYTES]>,
    local_pinned_pubkeys: &[[u8; MLDSA87_PUBKEY_BYTES]],
    local_trusted_meta: &[([u8; SHA384_BYTES], [u8; 16], String)],
) -> ReconciledHubState {
    let mut active_hub_peers = Vec::new();
    let mut pinned_pubkeys = local_pinned_pubkeys.to_vec();
    let mut trusted_meta = local_trusted_meta.to_vec();

    for p in snapshot_peers {
        if self_device_id != [0_u8; 16] && p.device_id == self_device_id {
            continue;
        }
        if p.trusted_peer.validate().is_err() {
            continue;
        }
        let Ok(pk) = <[u8; MLDSA87_PUBKEY_BYTES]>::try_from(p.trusted_peer.mldsa87_pubkey.as_slice())
        else {
            continue;
        };
        let fp = sha384_bytes(&pk);
        if revoked_peer_ids.contains(&p.device_id) || revoked_pubkey_sha384.contains(&fp) {
            continue;
        }
        let qr_conflict = local_trusted_meta
            .iter()
            .any(|(mfp, mid, _)| (*mid == p.device_id && *mfp != fp) || (*mfp == fp && *mid != p.device_id));
        if qr_conflict {
            continue;
        }
        active_hub_peers.push(p.clone());
        if !pinned_pubkeys.iter().any(|k| k == &pk) {
            pinned_pubkeys.push(pk);
        }
        if let Some((_, _, name_slot)) = trusted_meta
            .iter_mut()
            .find(|(mfp, mid, _)| *mfp == fp && *mid == p.device_id)
        {
            if !p.device_name.is_empty() {
                *name_slot = p.device_name.clone();
            }
        } else {
            trusted_meta.push((fp, p.device_id, p.device_name.clone()));
        }
    }

    ReconciledHubState {
        active_hub_peers,
        pinned_pubkeys,
        trusted_meta,
    }
}

/// Builds up to `MAX_CONCURRENT_PROBE_PEERS` (3) dial targets so stale `primary_lan` / `extra_lan`
/// addresses can never starve online Hub compute nodes.
fn build_dial_targets(
    primary_lan: Option<SocketAddr>,
    extra_lan: &[SocketAddr],
    hub_peers: Option<&[HubPeerEntry]>,
) -> Vec<DialTarget> {
    let mut targets: Vec<DialTarget> = Vec::new();
    let mut seen_lan: HashSet<SocketAddr> = HashSet::new();
    let mut primary_added = primary_lan.is_none();

    let ranked = hub_peers.map(rank_hub_compute_candidates).unwrap_or_default();
    let mut hub_targets: Vec<DialTarget> = Vec::with_capacity(ranked.len());
    for entry in ranked {
        let lan: Vec<SocketAddr> = entry
            .lan_addrs
            .iter()
            .filter_map(|s| s.parse::<SocketAddr>().ok())
            .filter(|a| a.port() != 0)
            .collect();
        let v6: Vec<SocketAddr> = entry
            .ipv6_addrs
            .iter()
            .filter_map(|s| s.parse::<SocketAddr>().ok())
            .filter(SocketAddr::is_ipv6)
            .collect();
        let stun = entry
            .stun_ipv4
            .as_deref()
            .and_then(|s| s.trim().parse::<SocketAddr>().ok())
            .filter(SocketAddr::is_ipv4)
            .map(|a| (entry.device_id, a));
        if lan.is_empty() && v6.is_empty() && stun.is_none() {
            continue;
        }
        hub_targets.push(DialTarget {
            device_id: Some(entry.device_id),
            fallback_name: if entry.device_name.is_empty() {
                "PC".to_owned()
            } else {
                entry.device_name.clone()
            },
            lan_addrs: lan,
            ipv6_addrs: v6,
            stun_v4: stun,
            fallback_infer_ms: u32::try_from(entry.infer_benchmark_ms.max(1)).unwrap_or(4),
            fallback_on_ac: entry.on_ac_power,
        });
    }

    // 1. If `primary_lan` matches an online Hub peer, merge and prioritize it first.
    if let Some(p_addr) = primary_lan {
        if let Some(pos) = hub_targets
            .iter()
            .position(|t| t.lan_addrs.contains(&p_addr))
        {
            let matched = hub_targets.remove(pos);
            for a in &matched.lan_addrs {
                seen_lan.insert(*a);
            }
            targets.push(matched);
            primary_added = true;
        }
    }

    // 2. Give online Hub peers guaranteed slots (reserving at most 1 slot for unmatched primary_lan).
    let reserved_for_primary = usize::from(!primary_added);
    for t in hub_targets {
        if targets.len() + reserved_for_primary >= MAX_CONCURRENT_PROBE_PEERS {
            break;
        }
        for a in &t.lan_addrs {
            seen_lan.insert(*a);
        }
        targets.push(t);
    }

    // 3. Add unmatched `primary_lan` (supports offline QR-paired PCs).
    if let Some(p_addr) = primary_lan {
        if !primary_added && targets.len() < MAX_CONCURRENT_PROBE_PEERS && seen_lan.insert(p_addr) {
            targets.push(DialTarget {
                device_id: None,
                fallback_name: "PC".to_owned(),
                lan_addrs: vec![p_addr],
                ipv6_addrs: Vec::new(),
                stun_v4: None,
                fallback_infer_ms: 4,
                fallback_on_ac: true,
            });
        }
    }

    // 4. Fill any remaining slots with deduplicated `extra_lan` candidates.
    for &addr in extra_lan {
        if targets.len() >= MAX_CONCURRENT_PROBE_PEERS {
            break;
        }
        if seen_lan.insert(addr) {
            targets.push(DialTarget {
                device_id: None,
                fallback_name: "PC".to_owned(),
                lan_addrs: vec![addr],
                ipv6_addrs: Vec::new(),
                stun_v4: None,
                fallback_infer_ms: 4,
                fallback_on_ac: true,
            });
        }
    }
    targets
}

struct MobileP2pState {
    runtime: Option<tokio::runtime::Runtime>,
    local_device_id_hex: String,
    identity_seed: [u8; MLDSA87_SEED_BYTES],
    revoked_peer_ids: HashSet<[u8; 16]>,
    revoked_pubkey_sha384: HashSet<[u8; SHA384_BYTES]>,
    local_pinned_pubkeys: Vec<[u8; MLDSA87_PUBKEY_BYTES]>,
    local_trusted_meta: Vec<([u8; SHA384_BYTES], [u8; 16], String)>,
    trust_state: Arc<Mutex<ServerTrustState>>,
    trusted_meta: Arc<Vec<([u8; SHA384_BYTES], [u8; 16], String)>>,
    client_v4: Arc<P2pClient>,
    client_v6: Option<Arc<P2pClient>>,
    peer_addr: Option<SocketAddr>,
    extra_lan_addrs: Vec<SocketAddr>,
    hub_base_url: String,
    hub_client: Option<HubClient>,
    device_token: Option<[u8; DEVICE_TOKEN_BYTES]>,
    conn: Option<P2pConnection>,
    active_peer: Option<ActivePeerInfoFfi>,
    consecutive_timeouts: u32,
    last_election_at: Option<Instant>,
    cooldown_until: Option<Instant>,
    cached_hub_peers: Option<(Instant, Vec<HubPeerEntry>)>,
    hub_unauthorized_token_sha384: Arc<Mutex<Option<String>>>,
    pending_lua: Arc<Mutex<Option<PendingLuaProposalFfi>>>,
    clipboard_sync_enabled: Arc<AtomicBool>,
    incoming_clipboard: Arc<Mutex<Vec<ClipboardSyncItemFfi>>>,
    listener_task: Option<tokio::task::JoinHandle<()>>,
}

impl MobileP2pState {
    fn rt(&self) -> Result<&tokio::runtime::Runtime, FfiError> {
        self.runtime
            .as_ref()
            .ok_or_else(|| FfiError::Engine("P2P runtime shut down".to_owned()))
    }

    fn close_active_conn(&mut self, reason: &[u8]) {
        if let Some(task) = self.listener_task.take() {
            task.abort();
        }
        if let Some(conn) = self.conn.take() {
            conn.close(0u32.into(), reason);
        }
        self.active_peer = None;
    }

    fn rebind_sockets(&mut self) {
        self.close_active_conn(b"network-changed");
        self.consecutive_timeouts = 0;
        let Ok(identity) = MlDsa87Identity::from_seed(self.identity_seed) else {
            return;
        };
        let Some(rt) = self.runtime.as_ref() else {
            return;
        };
        let _guard = rt.enter();
        if let Ok(new_v4) = P2pClient::new(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
            &identity,
            TrustPolicy::DynamicServer(Arc::clone(&self.trust_state)),
        ) {
            self.client_v4.close();
            self.client_v4 = Arc::new(new_v4);
        }
        let new_v6 = P2pClient::new(
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
            &identity,
            TrustPolicy::DynamicServer(Arc::clone(&self.trust_state)),
        )
        .ok()
        .map(Arc::new);
        if let Some(old_v6) = self.client_v6.take() {
            old_v6.close();
        }
        self.client_v6 = new_v6;
    }

    fn ensure_connected(&mut self, bypass_cooldown: bool) -> Result<P2pConnection, FfiError> {
        if let Some(existing) = &self.conn {
            if existing.close_reason().is_none() {
                return Ok(existing.clone());
            }
            self.close_active_conn(b"stale");
        }
        self.elect_and_connect(bypass_cooldown)
    }

    fn handle_hub_unauthorized(&mut self, failed_token: &[u8; DEVICE_TOKEN_BYTES]) {
        let matches = self
            .device_token
            .as_ref()
            .is_some_and(|cur| constant_time_eq(cur, failed_token));
        if !matches {
            return;
        }
        let sha_hex = encode_hex(&sha384_bytes(failed_token));
        if let Ok(mut slot) = self.hub_unauthorized_token_sha384.lock() {
            *slot = Some(sha_hex);
        }
        if let Some(ref mut tok) = self.device_token {
            tok.zeroize();
        }
        self.device_token = None;
        self.hub_client = None;
        self.cached_hub_peers = None;

        let local_pinned = self.local_pinned_pubkeys.clone();
        let local_meta = self.local_trusted_meta.clone();
        let active_conn_revoked = if let Ok(mut guard) = self.trust_state.lock() {
            guard.pinned_pubkeys = local_pinned;
            self.conn.as_ref().is_some_and(|c| {
                extract_peer_mldsa87_pubkey(c)
                    .map(|pk| !guard.pinned_pubkeys.iter().any(|k| k == &pk))
                    .unwrap_or(true)
            })
        } else {
            true
        };
        self.trusted_meta = Arc::new(local_meta);
        if active_conn_revoked {
            self.close_active_conn(b"hub-revoked");
        }
    }

    fn elect_and_connect(&mut self, bypass_cooldown: bool) -> Result<P2pConnection, FfiError> {
        self.elect_and_connect_with_stun(bypass_cooldown, None)
    }

    fn elect_and_connect_with_stun(
        &mut self,
        bypass_cooldown: bool,
        stun_probe_override: Option<SocketAddr>,
    ) -> Result<P2pConnection, FfiError> {
        if !bypass_cooldown && self.cooldown_until.is_some_and(|until| Instant::now() < until) {
            return Err(FfiError::Engine("P2P reconnect cooldown active".to_owned()));
        }
        if self.peer_addr.is_none()
            && self.extra_lan_addrs.is_empty()
            && self.device_token.is_none()
        {
            return Err(FfiError::Engine(
                "no LAN peer address or Hub account configured".to_owned(),
            ));
        }

        let primary_lan = self.peer_addr;
        let extra_lan = self.extra_lan_addrs.clone();
        let hub_base_url = self.hub_base_url.clone();
        if self.hub_client.is_none() && self.device_token.is_some() {
            self.hub_client = HubClient::new_with_timeout(&hub_base_url, HUB_CLIENT_SHORT_TIMEOUT).ok();
        }
        let hub_client_for_peers = self.hub_client.clone();
        let device_token_for_peers = self.device_token;
        let cached_peers = self
            .cached_hub_peers
            .as_ref()
            .filter(|(ts, _)| ts.elapsed() < Duration::from_secs(HUB_PEERS_CACHE_SECS))
            .map(|(_, peers)| peers.clone());
        let race_budget_ms = if device_token_for_peers.is_some() {
            P2P_WAN_RACE_BUDGET_MS
        } else {
            P2P_LAN_RACE_BUDGET_MS
        };
        let overall_deadline = Instant::now() + Duration::from_millis(race_budget_ms);

        // Step 1: Refresh Hub peers first so `trust_state.pinned_pubkeys`, `trusted_meta`, and any
        // currently active connection reflect remote revocations BEFORE dialing targets.
        let hub_peers: Option<Vec<HubPeerEntry>> = if let (Some(token), Some(hub)) =
            (device_token_for_peers, hub_client_for_peers)
        {
            if let Some(cached) = cached_peers {
                Some(cached)
            } else {
                let remaining = overall_deadline
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(1200));
                let hub_for_peers = hub.clone();
                let req_token = Zeroizing::new(token);
                let rt = self.rt()?;
                let fetched = rt.block_on(async move {
                    tokio::time::timeout(
                        remaining,
                        tokio::task::spawn_blocking(move || hub_for_peers.get_peers(&req_token)),
                    )
                    .await
                });
                match fetched {
                    Ok(Ok(Ok(snapshot))) => {
                        let reconciled = reconcile_hub_peers(
                            snapshot.self_device_id,
                            &snapshot.peers,
                            &self.revoked_peer_ids,
                            &self.revoked_pubkey_sha384,
                            &self.local_pinned_pubkeys,
                            &self.local_trusted_meta,
                        );
                        let active_conn_revoked = if let Ok(mut guard) = self.trust_state.lock() {
                            guard.pinned_pubkeys = reconciled.pinned_pubkeys;
                            self.conn.as_ref().is_some_and(|c| {
                                extract_peer_mldsa87_pubkey(c)
                                    .map(|pk| !guard.pinned_pubkeys.iter().any(|k| k == &pk))
                                    .unwrap_or(true)
                            })
                        } else {
                            false
                        };
                        if active_conn_revoked {
                            self.close_active_conn(b"peer-revoked");
                        }
                        self.trusted_meta = Arc::new(reconciled.trusted_meta);
                        self.cached_hub_peers =
                            Some((Instant::now(), reconciled.active_hub_peers.clone()));
                        Some(reconciled.active_hub_peers)
                    }
                    Ok(Ok(Err(err))) if err.is_unauthorized() => {
                        let failed = Zeroizing::new(token);
                        self.handle_hub_unauthorized(&failed);
                        None
                    }
                    _ => None,
                }
            }
        } else {
            None
        };

        // Re-read after `get_peers` so a 401 never dials with a revoked token.
        let hub_client = self.hub_client.clone();
        let device_token = self.device_token;
        let hub_unauthorized_flag = Arc::new(AtomicBool::new(false));
        let targets = build_dial_targets(primary_lan, &extra_lan, hub_peers.as_deref());
        let trusted_meta = Arc::clone(&self.trusted_meta);
        let client_v4 = Arc::clone(&self.client_v4);
        let client_v6 = self.client_v6.clone();
        let rt = self.rt()?;

        let winner = rt.block_on({
            let hub_unauthorized_flag = Arc::clone(&hub_unauthorized_flag);
            async move {
                if targets.is_empty() {
                    return None;
                }
                let total_targets = targets.len();
                let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<ProbedCandidate>>(total_targets);
                let mut handles = Vec::with_capacity(total_targets);
                for target in targets {
                    let tx_i = tx.clone();
                    let c4 = Arc::clone(&client_v4);
                    let c6 = client_v6.clone();
                    let hc = hub_client.clone();
                    let tm = Arc::clone(&trusted_meta);
                    let unauth_i = Arc::clone(&hub_unauthorized_flag);
                    handles.push(tokio::spawn(async move {
                        let res = dial_single_target(
                            target,
                            c4,
                            c6,
                            hc,
                            device_token,
                            tm,
                            unauth_i,
                            stun_probe_override,
                        )
                        .await;
                        let _ = tx_i.send(res).await;
                    }));
                }
                drop(tx);

                let mut collected: Vec<ProbedCandidate> = Vec::new();
                let mut finished = 0_usize;
                let mut grace_deadline: Option<Instant> = None;

                while finished < total_targets {
                    let now = Instant::now();
                    let next_deadline = match grace_deadline {
                        Some(g) => g.min(overall_deadline),
                        None => overall_deadline,
                    };
                    if now >= next_deadline {
                        break;
                    }
                    let wait = next_deadline.saturating_duration_since(now);
                    match tokio::time::timeout(wait, rx.recv()).await {
                        Ok(Some(Some(cand))) => {
                            finished += 1;
                            let is_fast_lan_winner = cand.info.is_lan
                                && cand.probe.on_ac_power
                                && cand.probe.has_neural
                                && cand.probe.effective_ms() <= FAST_LAN_SHORTCIRCUIT_MS;
                            collected.push(cand);
                            if total_targets <= 1 || is_fast_lan_winner {
                                break;
                            }
                            if grace_deadline.is_none() {
                                grace_deadline = Some(
                                    Instant::now() + Duration::from_millis(MULTI_PEER_GRACE_WINDOW_MS),
                                );
                            }
                        }
                        Ok(Some(None)) => {
                            finished += 1;
                        }
                        Ok(None) | Err(_) => break,
                    }
                }

                for h in handles {
                    h.abort();
                }
                // Drain any already-sent results so unselected connections are closed immediately.
                while let Ok(item) = rx.try_recv() {
                    if let Some(cand) = item {
                        collected.push(cand);
                    }
                }
                select_probed_winner(collected)
            }
        });

        self.last_election_at = Some(Instant::now());

        let winner = if hub_unauthorized_flag.load(Ordering::Acquire) {
            if let Some(raw_token) = device_token {
                let failed = Zeroizing::new(raw_token);
                self.handle_hub_unauthorized(&failed);
            }
            match winner {
                Some(probed) => {
                    let still_pinned = self
                        .trust_state
                        .lock()
                        .ok()
                        .is_some_and(|guard| {
                            extract_peer_mldsa87_pubkey(&probed.conn)
                                .is_ok_and(|pk| guard.pinned_pubkeys.iter().any(|k| k == &pk))
                        });
                    if still_pinned {
                        Some(probed)
                    } else {
                        probed.conn.close(0u32.into(), b"hub-revoked");
                        None
                    }
                }
                None => None,
            }
        } else {
            winner
        };

        match winner {
            Some(probed) => {
                self.close_active_conn(b"reelected");
                let rt = self.rt()?;
                self.listener_task = Some(spawn_incoming_bi_listener(
                    rt,
                    probed.conn.clone(),
                    Arc::clone(&self.pending_lua),
                    Arc::clone(&self.clipboard_sync_enabled),
                    Arc::clone(&self.incoming_clipboard),
                ));
                self.cooldown_until = None;
                self.consecutive_timeouts = 0;
                self.active_peer = Some(probed.info);
                self.conn = Some(probed.conn.clone());
                Ok(probed.conn)
            }
            None => {
                self.cooldown_until = Some(Instant::now() + Duration::from_secs(P2P_COOLDOWN_SECS));
                Err(FfiError::Engine(
                    "P2P QUIC connect failed or timed out".to_owned(),
                ))
            }
        }
    }
}

impl Drop for MobileP2pState {
    fn drop(&mut self) {
        self.close_active_conn(b"drop");
        self.client_v4.close();
        if let Some(c6) = self.client_v6.take() {
            c6.close();
        }
        self.identity_seed.zeroize();
        if let Some(tok) = &mut self.device_token {
            tok.zeroize();
        }
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_background();
        }
    }
}

#[derive(uniffi::Object)]
pub struct MobileImeSession {
    assets: Mutex<Stage1Assets>,
    /// Lock ordering: always acquire `assets` before `user_data` if both are needed.
    user_data: RwLock<MobileUserDataState>,
    p2p: Mutex<Option<MobileP2pState>>,
    has_p2p_peer: AtomicBool,
    traditional_output: AtomicBool,
    fuzzy_initials: AtomicBool,
    fuzzy_finals: AtomicBool,
    pending_lua: Arc<Mutex<Option<PendingLuaProposalFfi>>>,
    accepted_lua_script: Arc<Mutex<Option<String>>>,
    hub_unauthorized_token_sha384: Arc<Mutex<Option<String>>>,
    clipboard_sync_enabled: Arc<AtomicBool>,
    incoming_clipboard: Arc<Mutex<Vec<ClipboardSyncItemFfi>>>,
    lua: Mutex<LuaRuleEngine>,
    mode: Mutex<RunMode>,
    context_epoch: Mutex<u64>,
    generation: Mutex<u64>,
}

/// Converts text to Traditional Chinese via compiled-in OpenCC `S2t` when `traditional` is true.
#[uniffi::export]
pub fn convert_script_display(text: String, traditional: bool) -> String {
    ime_script_convert::display(&text, traditional)
}

/// Normalizes Traditional Chinese text to Simplified Chinese via compiled-in OpenCC `T2s`.
#[uniffi::export]
pub fn convert_script_to_simplified(text: String) -> String {
    ime_script_convert::model_context(&text)
}

#[uniffi::export]
impl MobileImeSession {
    #[uniffi::constructor]
    pub fn new(run_mode: RunMode) -> Result<Arc<Self>, FfiError> {
        let assets = Stage1Assets::embedded_bootstrap()?;
        let lua =
            LuaRuleEngine::with_default_rules().map_err(|e| FfiError::Engine(e.to_string()))?;
        Ok(Arc::new(Self {
            assets: Mutex::new(assets),
            user_data: RwLock::new(MobileUserDataState::default()),
            p2p: Mutex::new(None),
            has_p2p_peer: AtomicBool::new(false),
            traditional_output: AtomicBool::new(false),
            fuzzy_initials: AtomicBool::new(false),
            fuzzy_finals: AtomicBool::new(false),
            pending_lua: Arc::new(Mutex::new(None)),
            accepted_lua_script: Arc::new(Mutex::new(None)),
            hub_unauthorized_token_sha384: Arc::new(Mutex::new(None)),
            clipboard_sync_enabled: Arc::new(AtomicBool::new(false)),
            incoming_clipboard: Arc::new(Mutex::new(Vec::new())),
            lua: Mutex::new(lua),
            mode: Mutex::new(run_mode),
            context_epoch: Mutex::new(1),
            generation: Mutex::new(1),
        }))
    }

    pub fn set_traditional_output(&self, traditional: bool) {
        self.traditional_output.store(traditional, Ordering::Release);
    }

    pub fn is_traditional_output(&self) -> bool {
        self.traditional_output.load(Ordering::Acquire)
    }

    pub fn set_fuzzy_pinyin(&self, fuzzy_initials: bool, fuzzy_finals: bool) {
        let prev_i = self.fuzzy_initials.swap(fuzzy_initials, Ordering::AcqRel);
        let prev_f = self.fuzzy_finals.swap(fuzzy_finals, Ordering::AcqRel);
        if prev_i != fuzzy_initials || prev_f != fuzzy_finals {
            if let Ok(mut guard) = self.assets.lock() {
                guard.decoder.reset();
            }
        }
    }

    pub fn is_fuzzy_initials(&self) -> bool {
        self.fuzzy_initials.load(Ordering::Acquire)
    }

    pub fn is_fuzzy_finals(&self) -> bool {
        self.fuzzy_finals.load(Ordering::Acquire)
    }

    pub fn load_lexicon_files(
        &self,
        lexicon_path: String,
        lm_path: Option<String>,
    ) -> Result<(), FfiError> {
        let mut lexicon = Lexicon::open(Path::new(&lexicon_path))
            .map_err(|e| FfiError::Engine(format!("open lexicon: {e}")))?;
        let new_lm = lm_path
            .as_deref()
            .map(|lm| {
                HybridLanguageModel::open(Path::new(lm))
                    .map(Arc::new)
                    .map_err(|e| FfiError::Engine(format!("open hybrid lm: {e}")))
            })
            .transpose()?;
        let mut guard = self
            .assets
            .lock()
            .map_err(|_| FfiError::Engine("assets mutex poisoned".to_owned()))?;
        if let Some(lm) = new_lm {
            attach_lm(&mut lexicon, &lm);
            guard.hybrid_lm = lm;
        } else {
            attach_lm(&mut lexicon, &guard.hybrid_lm);
        }
        guard.lexicon = lexicon;
        guard.decoder.reset();
        Ok(())
    }

    /// Maps the lexicon and language model from byte ranges of already-open files instead of
    /// paths: on Android, uncompressed APK assets (`AssetFileDescriptor` fd, start offset, length),
    /// so the data is never copied out of the APK. Takes ownership of both descriptors.
    #[allow(unsafe_code)]
    pub fn load_lexicon_fds(
        &self,
        lexicon_fd: i32,
        lexicon_offset: u64,
        lexicon_len: u64,
        lm_fd: i32,
        lm_offset: u64,
        lm_len: u64,
    ) -> Result<(), FfiError> {
        #[cfg(unix)]
        {
            use std::os::fd::{FromRawFd, RawFd};
            if lexicon_fd <= 2 || lm_fd <= 2 || lexicon_fd == lm_fd {
                return Err(FfiError::Engine("invalid lexicon descriptors".to_owned()));
            }
            // SAFETY: caller transfers ownership of two distinct open descriptors (`> 2`).
            // Wrap both immediately in `File` before any fallible check so both are guaranteed to
            // close on every success or error path without leaking the original descriptors.
            let lexicon_file = unsafe { std::fs::File::from_raw_fd(lexicon_fd as RawFd) };
            let lm_file = unsafe { std::fs::File::from_raw_fd(lm_fd as RawFd) };
            if !lexicon_file.metadata().map(|m| m.is_file()).unwrap_or(false) {
                return Err(FfiError::Engine(
                    "lexicon descriptor is not a regular file".to_owned(),
                ));
            }
            if !lm_file.metadata().map(|m| m.is_file()).unwrap_or(false) {
                return Err(FfiError::Engine(
                    "lm descriptor is not a regular file".to_owned(),
                ));
            }
            let mut lexicon = unsafe {
                Lexicon::open_file_range_trusted(lexicon_file, lexicon_offset, lexicon_len)
            }
            .map_err(|e| FfiError::Engine(format!("map lexicon: {e}")))?;
            let hybrid_lm = Arc::new(
                unsafe { HybridLanguageModel::open_file_range_trusted(lm_file, lm_offset, lm_len) }
                    .map_err(|e| FfiError::Engine(format!("map hybrid lm: {e}")))?,
            );
            attach_lm(&mut lexicon, &hybrid_lm);
            let mut guard = self
                .assets
                .lock()
                .map_err(|_| FfiError::Engine("assets mutex poisoned".to_owned()))?;
            guard.lexicon = lexicon;
            guard.hybrid_lm = hybrid_lm;
            guard.decoder.reset();
            Ok(())
        }
        #[cfg(not(unix))]
        {
            let _ = (lexicon_fd, lexicon_offset, lexicon_len, lm_fd, lm_offset, lm_len);
            Err(FfiError::Engine(
                "loading from descriptors needs a Unix platform; use load_lexicon_files".to_owned(),
            ))
        }
    }

    pub fn set_timezone_offset_minutes(&self, offset_minutes: i32) {
        set_local_utc_offset_minutes(offset_minutes);
    }

    pub fn configure_p2p_peer(
        &self,
        mut credentials_json: Vec<u8>,
        peer_addr: String,
    ) -> Result<(), FfiError> {
        let blob_res = DeviceCredentialsBlob::from_json_bytes(&credentials_json);
        credentials_json.zeroize();
        let blob = blob_res.map_err(|e| FfiError::Engine(format!("invalid credentials json: {e}")))?;
        let identity = MlDsa87Identity::from_seed(blob.mldsa87_seed)
            .map_err(|e| FfiError::Engine(e.to_string()))?;
        let revoked_peer_ids: HashSet<[u8; 16]> = blob.revoked_peer_ids.iter().copied().collect();
        let revoked_pubkey_sha384: HashSet<[u8; SHA384_BYTES]> = blob
            .revoked_pubkey_sha384
            .iter()
            .filter_map(|v| <[u8; SHA384_BYTES]>::try_from(v.as_slice()).ok())
            .collect();
        let mut trusted_keys = Vec::with_capacity(blob.trusted_peers.len());
        let mut trusted_meta = Vec::with_capacity(blob.trusted_peers.len());
        let mut local_pinned_pubkeys = Vec::new();
        let mut local_trusted_meta = Vec::new();
        for peer in &blob.trusted_peers {
            peer.validate().map_err(|e| FfiError::Engine(e.to_string()))?;
            let pk: [u8; MLDSA87_PUBKEY_BYTES] = peer
                .mldsa87_pubkey
                .as_slice()
                .try_into()
                .map_err(|_| FfiError::Engine("invalid peer ML-DSA-87 pubkey size".to_owned()))?;
            let fp: [u8; SHA384_BYTES] = peer
                .pubkey_sha384
                .as_slice()
                .try_into()
                .map_err(|_| FfiError::Engine("invalid peer SHA-384 fingerprint size".to_owned()))?;
            if revoked_peer_ids.contains(&peer.device_id) || revoked_pubkey_sha384.contains(&fp) {
                continue;
            }
            trusted_meta.push((fp, peer.device_id, peer.device_name.clone()));
            trusted_keys.push(pk);
            if !peer.hub_only {
                local_pinned_pubkeys.push(pk);
                local_trusted_meta.push((fp, peer.device_id, peer.device_name.clone()));
            }
        }
        if trusted_keys.is_empty() && blob.device_token.is_none() {
            return Err(FfiError::Engine(
                "no trusted P2P peer keys or Hub token configured".to_owned(),
            ));
        }
        let trimmed_addr = peer_addr.trim();
        let target: Option<SocketAddr> = if trimmed_addr.is_empty() {
            if blob.device_token.is_none() && blob.trusted_peers.is_empty() {
                return Err(FfiError::Engine(
                    "peer_addr required without Hub token".to_owned(),
                ));
            }
            None
        } else {
            Some(
                trimmed_addr
                    .parse()
                    .map_err(|e| FfiError::Engine(format!("invalid peer_addr: {e}")))?,
            )
        };

        let node_id = ime_user_data::derive_node_id(&blob.device_id);
        if let Ok(mut ud) = self.user_data.write() {
            if ud.local_node_id != Some(node_id) {
                ud.local_node_id = Some(node_id);
                ud.data.set_node_id(node_id);
                ud.dirty_seq = ud.dirty_seq.saturating_add(1);
            }
        }

        let trust_state = Arc::new(Mutex::new(ServerTrustState {
            pinned_pubkeys: trusted_keys,
            active_pairing: None,
        }));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|e| FfiError::Engine(format!("tokio runtime: {e}")))?;
        let (client_v4, client_v6) = {
            let _guard = runtime.enter();
            let c4 = P2pClient::new(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
                &identity,
                TrustPolicy::DynamicServer(Arc::clone(&trust_state)),
            )
            .map_err(|e| FfiError::Engine(e.to_string()))?;
            let c6 = P2pClient::new(
                SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
                &identity,
                TrustPolicy::DynamicServer(Arc::clone(&trust_state)),
            )
            .ok();
            (c4, c6)
        };
        let hub_base_url = if blob.hub_base_url.trim().is_empty() {
            DEFAULT_HUB_BASE_URL.to_owned()
        } else {
            blob.hub_base_url.trim().to_owned()
        };
        let hub_client = blob
            .device_token
            .and_then(|_| HubClient::new_with_timeout(&hub_base_url, HUB_CLIENT_SHORT_TIMEOUT).ok());

        let mut slot = self
            .p2p
            .lock()
            .map_err(|_| FfiError::Engine("p2p mutex poisoned".to_owned()))?;
        *slot = Some(MobileP2pState {
            runtime: Some(runtime),
            local_device_id_hex: encode_hex(&blob.device_id),
            identity_seed: blob.mldsa87_seed,
            revoked_peer_ids,
            revoked_pubkey_sha384,
            local_pinned_pubkeys,
            local_trusted_meta,
            trust_state,
            trusted_meta: Arc::new(trusted_meta),
            client_v4: Arc::new(client_v4),
            client_v6: client_v6.map(Arc::new),
            peer_addr: target,
            extra_lan_addrs: Vec::new(),
            hub_base_url,
            hub_client,
            device_token: blob.device_token,
            conn: None,
            active_peer: None,
            consecutive_timeouts: 0,
            last_election_at: None,
            cooldown_until: None,
            cached_hub_peers: None,
            hub_unauthorized_token_sha384: Arc::clone(&self.hub_unauthorized_token_sha384),
            pending_lua: Arc::clone(&self.pending_lua),
            clipboard_sync_enabled: Arc::clone(&self.clipboard_sync_enabled),
            incoming_clipboard: Arc::clone(&self.incoming_clipboard),
            listener_task: None,
        });
        self.has_p2p_peer.store(true, Ordering::Release);
        Ok(())
    }

    pub fn add_lan_peer_candidates(&self, addrs: Vec<String>) {
        if let Ok(mut slot) = self.p2p.lock() {
            if let Some(state) = slot.as_mut() {
                for raw in addrs {
                    if let Ok(addr) = raw.trim().parse::<SocketAddr>() {
                        if Some(addr) != state.peer_addr && !state.extra_lan_addrs.contains(&addr) {
                            state.extra_lan_addrs.push(addr);
                        }
                    }
                }
            }
        }
    }

    pub fn active_peer_info(&self) -> Option<ActivePeerInfoFfi> {
        self.p2p
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().and_then(|s| s.active_peer.clone()))
    }

    pub fn should_drift_reelect(&self) -> bool {
        let Ok(slot) = self.p2p.lock() else {
            return false;
        };
        let Some(state) = slot.as_ref() else {
            return false;
        };
        state.consecutive_timeouts >= DRIFT_TIMEOUT_THRESHOLD
            && state
                .last_election_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(DRIFT_REELECT_COOLDOWN_SECS))
    }

    pub fn drift_reelect_peer(&self) -> bool {
        let mode = self.mode.lock().map(|g| *g).unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return false;
        }
        let Ok(mut slot) = self.p2p.lock() else {
            return false;
        };
        let Some(state) = slot.as_mut() else {
            return false;
        };
        state.consecutive_timeouts = 0;
        state.cooldown_until = None;
        state.cached_hub_peers = None;
        state.elect_and_connect(true).is_ok()
    }

    pub fn has_configured_peer(&self) -> bool {
        self.has_p2p_peer.load(Ordering::Acquire)
    }

    pub fn wakeup_peer(&self) -> bool {
        let mode = self.mode.lock().map(|g| *g).unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return false;
        }
        let Ok(mut slot) = self.p2p.lock() else {
            return false;
        };
        let Some(state) = slot.as_mut() else {
            return false;
        };
        state.ensure_connected(false).is_ok()
    }

    pub fn notify_network_changed(&self) {
        if let Ok(mut slot) = self.p2p.lock() {
            if let Some(state) = slot.as_mut() {
                state.cooldown_until = None;
                state.cached_hub_peers = None;
                state.rebind_sockets();
            }
        }
    }

    pub fn sync_user_data_now(&self) -> Result<bool, FfiError> {
        let mode = self.mode.lock().map(|g| *g).unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return Err(FfiError::Engine(
                "local-only mode disables P2P user data sync".to_owned(),
            ));
        }

        let chunks_b64: Vec<String> = {
            let guard = self
                .user_data
                .read()
                .map_err(|_| FfiError::Engine("user_data lock poisoned".to_owned()))?;
            guard
                .data
                .export_sync_chunks(0, SYNC_EXPORT_CHUNK_BYTES)
                .map_err(|e| FfiError::Engine(format!("export sync chunks: {e}")))?
                .into_iter()
                .map(|c| BASE64_STD.encode(c))
                .collect()
        };

        let (remote_changed, incoming) = {
            let mut slot = self
                .p2p
                .lock()
                .map_err(|_| FfiError::Engine("p2p mutex poisoned".to_owned()))?;
            let state = slot
                .as_mut()
                .ok_or_else(|| FfiError::Engine("P2P peer not configured".to_owned()))?;
            let conn = state.ensure_connected(true)?;
            let rt = state.rt()?;
            let io_res = rt.block_on(async {
                tokio::time::timeout(Duration::from_secs(15), async {
                    let (mut send, mut recv) = conn
                        .open_bi()
                        .await
                        .map_err(|e| format!("open sync stream: {e}"))?;
                    // Stream one CRDT chunk per envelope frame (<= 4 MiB) so arbitrarily large
                    // user data snapshots synchronize without hitting single-frame limits.
                    for chunk_b64 in &chunks_b64 {
                        let body = serde_json::to_string(&UserDataSyncChunkV2 {
                            since_bucket: 0,
                            chunk_b64: chunk_b64.clone(),
                        })
                        .map_err(|e| format!("encode sync chunk: {e}"))?;
                        write_envelope_frame_with_limit(
                            &mut send,
                            &SyncEnvelope {
                                kind: "sync.userdata.chunk.v2".to_owned(),
                                revision: 2,
                                body,
                            },
                            MAX_SYNC_ENVELOPE_BYTES,
                        )
                        .await
                        .map_err(|e| format!("send sync chunk: {e}"))?;
                    }
                    let done_body = serde_json::to_string(&UserDataSyncDoneV2 {
                        since_bucket: 0,
                        chunk_count: u32::try_from(chunks_b64.len()).unwrap_or(u32::MAX),
                    })
                    .map_err(|e| format!("encode sync done: {e}"))?;
                    write_envelope_frame_with_limit(
                        &mut send,
                        &SyncEnvelope {
                            kind: "sync.userdata.done.v2".to_owned(),
                            revision: 2,
                            body: done_body,
                        },
                        MAX_SYNC_ENVELOPE_BYTES,
                    )
                    .await
                    .map_err(|e| format!("send sync done: {e}"))?;
                    send.finish()
                        .map_err(|e| format!("finish sync stream: {e}"))?;

                    let mut incoming_raw: Vec<Vec<u8>> = Vec::new();
                    let mut total_incoming_bytes: usize = 0;
                    const MAX_INCOMING_SYNC_CHUNK_BYTES: usize = 2 * 1024 * 1024 + 64;
                    const MAX_INCOMING_SYNC_TOTAL_BYTES: usize = 32 * 1024 * 1024;
                    loop {
                        let env = read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES)
                            .await
                            .map_err(|e| format!("read sync ack: {e}"))?;
                        match env.kind.as_str() {
                            "sync.userdata.ack_chunk.v2" => {
                                if incoming_raw.len() >= MAX_SYNC_CHUNKS_RECV {
                                    return Err("too many incoming sync chunks".to_owned());
                                }
                                let item: UserDataSyncAckChunkV2 = serde_json::from_str(&env.body)
                                    .map_err(|e| format!("decode sync ack chunk: {e}"))?;
                                let raw = BASE64_STD
                                    .decode(item.chunk_b64.trim())
                                    .map_err(|e| format!("decode ack chunk b64: {e}"))?;
                                if raw.len() > MAX_INCOMING_SYNC_CHUNK_BYTES {
                                    return Err("incoming sync chunk exceeds limit".to_owned());
                                }
                                total_incoming_bytes = total_incoming_bytes.saturating_add(raw.len());
                                if total_incoming_bytes > MAX_INCOMING_SYNC_TOTAL_BYTES {
                                    return Err("incoming sync stream exceeds total byte limit".to_owned());
                                }
                                incoming_raw.push(raw);
                            }
                            "sync.userdata.ack_done.v2" => {
                                let done: UserDataSyncAckDoneV2 = serde_json::from_str(&env.body)
                                    .map_err(|e| format!("decode sync ack done: {e}"))?;
                                if incoming_raw.len() != done.chunk_count as usize {
                                    return Err("incoming sync chunk count mismatch".to_owned());
                                }
                                return Ok((done.changed, incoming_raw));
                            }
                            "sync.userdata.ack.v1" => {
                                let resp: UserDataSyncResp = serde_json::from_str(&env.body)
                                    .map_err(|e| format!("decode sync ack v1: {e}"))?;
                                for b64 in &resp.chunks_b64 {
                                    let raw = BASE64_STD
                                        .decode(b64.trim())
                                        .map_err(|e| format!("decode chunk b64: {e}"))?;
                                    incoming_raw.push(raw);
                                }
                                return Ok((resp.changed, incoming_raw));
                            }
                            other => {
                                return Err(format!("unexpected user data sync response: {other}"));
                            }
                        }
                    }
                })
                .await
            });
            match io_res {
                Ok(Ok(res)) => res,
                Ok(Err(msg)) => {
                    state.close_active_conn(b"sync-error");
                    return Err(FfiError::Engine(msg));
                }
                Err(_) => {
                    state.close_active_conn(b"sync-timeout");
                    return Err(FfiError::Engine("user data sync timeout".to_owned()));
                }
            }
        };

        let local_changed = if incoming.is_empty() {
            false
        } else {
            let mut guard = self
                .user_data
                .write()
                .map_err(|_| FfiError::Engine("user_data lock poisoned".to_owned()))?;
            let updated = guard
                .data
                .apply_sync_chunks(&incoming)
                .map_err(|e| FfiError::Engine(format!("apply sync chunks: {e}")))?;
            if updated {
                guard.dirty_seq = guard.dirty_seq.saturating_add(1);
            }
            updated
        };
        Ok(local_changed || remote_changed)
    }

    pub fn propose_lua_to_peer(
        &self,
        from_device_name: String,
        script: String,
    ) -> Result<(), FfiError> {
        let mode = self.mode.lock().map(|g| *g).unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return Err(FfiError::Engine(
                "local-only mode disables P2P Lua proposal".to_owned(),
            ));
        }
        if script.trim().is_empty() || script.len() > MAX_LUA_PROPOSAL_BYTES {
            return Err(FfiError::Engine(
                "Lua script must be non-empty and <= 64 KiB".to_owned(),
            ));
        }
        validate_lua_proposal(&script)
            .map_err(|e| FfiError::Engine(format!("Lua script rejected: {e}")))?;
        let clean_name =
            sanitize_device_name(&from_device_name).unwrap_or_else(|_| "Android".to_owned());
        let body = serde_json::to_string(&LuaProposeReq {
            from_device_name: clean_name,
            script,
        })
        .map_err(|e| FfiError::Engine(e.to_string()))?;

        let mut slot = self
            .p2p
            .lock()
            .map_err(|_| FfiError::Engine("p2p mutex poisoned".to_owned()))?;
        let state = slot
            .as_mut()
            .ok_or_else(|| FfiError::Engine("P2P peer not configured".to_owned()))?;
        let conn = state.ensure_connected(true)?;
        let rt = state.rt()?;
        let resp_env = rt
            .block_on(async {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let (mut send, mut recv) = conn
                        .open_bi()
                        .await
                        .map_err(|e| format!("open lua stream: {e}"))?;
                    write_envelope_frame_with_limit(
                        &mut send,
                        &SyncEnvelope {
                            kind: "sync.lua.propose.v1".to_owned(),
                            revision: 1,
                            body,
                        },
                        MAX_SYNC_ENVELOPE_BYTES,
                    )
                    .await
                    .map_err(|e| format!("send lua proposal: {e}"))?;
                    send.finish()
                        .map_err(|e| format!("finish lua stream: {e}"))?;
                    read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES)
                        .await
                        .map_err(|e| format!("read lua ack: {e}"))
                })
                .await
            })
            .map_err(|_| FfiError::Engine("Lua proposal timeout".to_owned()))?
            .map_err(FfiError::Engine)?;

        if resp_env.kind != "sync.lua.queued.v1" {
            return Err(FfiError::Engine(format!(
                "Lua proposal rejected: {}",
                resp_env.kind
            )));
        }
        Ok(())
    }

    pub fn take_hub_unauthorized_token_sha384(&self) -> Option<String> {
        self.hub_unauthorized_token_sha384
            .lock()
            .ok()
            .and_then(|mut g| g.take())
    }

    pub fn peek_pending_lua_proposal(&self) -> Option<PendingLuaProposalFfi> {
        self.pending_lua.lock().ok().and_then(|g| g.clone())
    }

    pub fn respond_pending_lua_proposal(
        &self,
        accept: bool,
        expected_sha384_hex: String,
    ) -> Option<String> {
        let mut slot = self.pending_lua.lock().ok()?;
        let matches = slot
            .as_ref()
            .is_some_and(|p| p.sha384_hex.eq_ignore_ascii_case(expected_sha384_hex.trim()));
        if !matches {
            return None;
        }
        if !accept {
            let _ = slot.take();
            return None;
        }
        let script = {
            let p = slot.as_ref()?;
            if p.script.trim().is_empty()
                || p.script.len() > MAX_LUA_PROPOSAL_BYTES
                || validate_lua_proposal(&p.script).is_err()
            {
                return None;
            }
            p.script.clone()
        };
        // Hold `pending_lua` and `lua` together so loading is atomic with consuming the slot.
        // If `reload_script` fails, keep the proposal slot intact and preserve existing Lua rules.
        {
            let mut lua_guard = self.lua.lock().ok()?;
            if lua_guard.reload_script(&script).is_err() {
                return None;
            }
        }
        let proposal = slot.take()?;
        if let Ok(mut acc) = self.accepted_lua_script.lock() {
            *acc = Some(proposal.script.clone());
        }
        Some(proposal.script)
    }

    pub fn sleep_p2p(&self) {
        if let Ok(mut slot) = self.p2p.lock() {
            if let Some(state) = slot.as_mut() {
                state.close_active_conn(b"idle-sleep");
            }
        }
    }

    pub fn set_clipboard_sync_enabled(&self, enabled: bool) {
        self.clipboard_sync_enabled.store(enabled, Ordering::Release);
        if !enabled {
            if let Ok(mut q) = self.incoming_clipboard.lock() {
                q.clear();
            }
        }
    }

    pub fn is_clipboard_sync_enabled(&self) -> bool {
        self.clipboard_sync_enabled.load(Ordering::Acquire)
    }

    pub fn take_incoming_clipboard_items(&self) -> Vec<ClipboardSyncItemFfi> {
        if !self.clipboard_sync_enabled.load(Ordering::Acquire) {
            return Vec::new();
        }
        self.incoming_clipboard
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    /// Pushes plain UTF-8 text (`1..=64 KiB`) to the active paired PC over PQC QUIC BiDi stream.
    /// Returns `Ok(false)` with zero bytes sent on `Password` fields, `LocalOnly`, or disabled sync.
    pub fn push_clipboard_text_to_peer(
        &self,
        input_class: InputFieldClass,
        local_device_name: String,
        text: String,
    ) -> Result<bool, FfiError> {
        if input_class == InputFieldClass::Password
            || !self.clipboard_sync_enabled.load(Ordering::Acquire)
        {
            return Ok(false);
        }
        let mode = self.mode.lock().map(|g| *g).unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return Ok(false);
        }
        if text.is_empty() || text.len() > MAX_CLIPBOARD_TEXT_BYTES {
            return Ok(false);
        }

        let mut slot = self
            .p2p
            .lock()
            .map_err(|_| FfiError::Engine("p2p mutex poisoned".to_owned()))?;
        let Some(state) = slot.as_mut() else {
            return Ok(false);
        };
        let conn = match state.ensure_connected(false) {
            Ok(c) => c,
            Err(_) => return Ok(false),
        };
        let created_unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));
        let seq = MOBILE_CLIP_ITEM_SEQ.fetch_add(1, Ordering::Relaxed);
        let item = ClipboardSyncItemV1::new(
            format!("mob-{created_unix_ms}-{seq}"),
            state.local_device_id_hex.clone(),
            local_device_name,
            created_unix_ms,
            text,
        )
        .map_err(|e| FfiError::Engine(e.to_string()))?;
        let body = serde_json::to_string(&item).map_err(|e| FfiError::Engine(e.to_string()))?;
        let env = SyncEnvelope {
            kind: CLIPBOARD_SYNC_KIND.to_owned(),
            revision: 1,
            body,
        };
        let rt = state.rt()?;
        let reply = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), async {
                let (mut send, mut recv) = conn
                    .open_bi()
                    .await
                    .map_err(|e| format!("open clipboard stream: {e}"))?;
                write_envelope_frame_with_limit(&mut send, &env, MAX_CLIPBOARD_ENVELOPE_BYTES)
                    .await
                    .map_err(|e| format!("send clipboard item: {e}"))?;
                send.finish()
                    .map_err(|e| format!("finish clipboard stream: {e}"))?;
                read_envelope_frame(&mut recv, MAX_PROBE_ENVELOPE_BYTES)
                    .await
                    .map_err(|e| format!("read clipboard ack: {e}"))
            })
            .await
        });
        match reply {
            Ok(Ok(ack)) => Ok(ack.kind == CLIPBOARD_ACK_KIND),
            _ => Ok(false),
        }
    }

    /// Cold-wake pull (`sync.clipboard.latest.v1`): fetches the PC's last 5-minute RAM clipboard
    /// entry if different from `last_seen_sha384_hex`. Zero bytes sent on `Password` or disabled.
    pub fn pull_latest_clipboard_from_peer(
        &self,
        input_class: InputFieldClass,
        last_seen_sha384_hex: String,
    ) -> Result<Option<ClipboardSyncItemFfi>, FfiError> {
        if input_class == InputFieldClass::Password
            || !self.clipboard_sync_enabled.load(Ordering::Acquire)
        {
            return Ok(None);
        }
        let mode = self.mode.lock().map(|g| *g).unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return Ok(None);
        }
        let mut slot = self
            .p2p
            .lock()
            .map_err(|_| FfiError::Engine("p2p mutex poisoned".to_owned()))?;
        let Some(state) = slot.as_mut() else {
            return Ok(None);
        };
        let conn = match state.conn.as_ref() {
            Some(existing) if existing.close_reason().is_none() => existing.clone(),
            _ => return Ok(None),
        };
        let body = serde_json::to_string(&ClipboardSyncLatestReqV1 {
            last_seen_sha384_hex,
        })
        .map_err(|e| FfiError::Engine(e.to_string()))?;
        let env = SyncEnvelope {
            kind: CLIPBOARD_LATEST_KIND.to_owned(),
            revision: 1,
            body,
        };
        let rt = state.rt()?;
        let reply = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), async {
                let (mut send, mut recv) = conn
                    .open_bi()
                    .await
                    .map_err(|e| format!("open clipboard latest stream: {e}"))?;
                write_envelope_frame_with_limit(&mut send, &env, MAX_PROBE_ENVELOPE_BYTES)
                    .await
                    .map_err(|e| format!("send clipboard latest req: {e}"))?;
                send.finish()
                    .map_err(|e| format!("finish clipboard latest stream: {e}"))?;
                read_envelope_frame(&mut recv, MAX_CLIPBOARD_ENVELOPE_BYTES)
                    .await
                    .map_err(|e| format!("read clipboard latest resp: {e}"))
            })
            .await
        });
        let Ok(Ok(resp)) = reply else {
            return Ok(None);
        };
        if resp.kind != CLIPBOARD_SYNC_KIND {
            return Ok(None);
        }
        let Ok(mut item) = serde_json::from_str::<ClipboardSyncItemV1>(&resp.body) else {
            return Ok(None);
        };
        if item.validate().is_err() {
            return Ok(None);
        }
        let origin_name = sanitize_device_name(&item.origin_device_name)
            .unwrap_or_else(|_| "PC".to_owned());
        Ok(Some(ClipboardSyncItemFfi {
            item_id: std::mem::take(&mut item.item_id),
            origin_device_id_hex: std::mem::take(&mut item.origin_device_id_hex),
            origin_device_name: origin_name,
            created_unix_ms: item.created_unix_ms,
            sha384_hex: std::mem::take(&mut item.sha384_hex),
            text: std::mem::take(&mut item.text),
        }))
    }

    pub fn set_run_mode(&self, run_mode: RunMode) {
        if let Ok(mut guard) = self.mode.lock() {
            *guard = run_mode;
        }
    }

    pub fn update_peer_addr(&self, peer_addr: String) -> Result<(), FfiError> {
        let target: SocketAddr = peer_addr
            .trim()
            .parse()
            .map_err(|e| FfiError::Engine(format!("invalid peer_addr: {e}")))?;
        let mut slot = self
            .p2p
            .lock()
            .map_err(|_| FfiError::Engine("p2p mutex poisoned".to_owned()))?;
        if let Some(state) = slot.as_mut() {
            state.cooldown_until = None;
            if state.peer_addr != Some(target) {
                state.close_active_conn(b"addr-refreshed");
                state.peer_addr = Some(target);
            }
        }
        Ok(())
    }

    pub fn clear_p2p_peer(&self) {
        self.has_p2p_peer.store(false, Ordering::Release);
        if let Ok(mut slot) = self.p2p.lock() {
            *slot = None;
        }
    }

    pub fn trim_memory(&self) {
        if let Ok(mut guard) = self.assets.lock() {
            guard.lexicon.clear_caches();
            guard.decoder.reset();
        }
    }

    pub fn reload_lua_script(&self, script: String) -> Result<(), FfiError> {
        if !script.trim().is_empty() {
            validate_lua_proposal(&script).map_err(|e| FfiError::Engine(e.to_string()))?;
        }
        let mut guard = self
            .lua
            .lock()
            .map_err(|_| FfiError::Engine("lua mutex poisoned".to_owned()))?;
        guard
            .reload_script(&script)
            .map_err(|e| FfiError::Engine(e.to_string()))
    }

    pub fn next_generation(&self, context_epoch: u64) -> u64 {
        if let Ok(mut ep) = self.context_epoch.lock() {
            *ep = context_epoch;
        }
        if let Ok(mut gen) = self.generation.lock() {
            *gen = gen.saturating_add(1);
            *gen
        } else {
            1
        }
    }

    /// Runs full local Stage-1 Chinese decoding (`ime-lexicon` + non-ORT `ime-engine::rank_and_format`
    /// + `ime-user-data`) followed by `LuaRuleEngine` candidate enhancement.
    pub fn decode_local(
        &self,
        raw_pinyin: String,
        left_context: String,
        limit: u32,
    ) -> Result<LocalDecodeResult, FfiError> {
        let lim = usize::try_from(limit).unwrap_or(16).clamp(1, 32);
        let model_left = ime_script_convert::model_context(&left_context);
        let fuzzy_initials = self.fuzzy_initials.load(Ordering::Acquire);
        let fuzzy_finals = self.fuzzy_finals.load(Ordering::Acquire);
        let tolerance_policy = if fuzzy_initials || fuzzy_finals {
            TolerancePolicy::joint_v1().with_fuzzy(fuzzy_initials, fuzzy_finals)
        } else {
            TolerancePolicy::default()
        };
        let traditional = self.traditional_output.load(Ordering::Acquire);
        // Keep the `'` syllable separator: the decoder splits on it (`xian'gai` vs `xiangai`).
        let clean_input: String = raw_pinyin
            .bytes()
            .filter(|b| b.is_ascii_lowercase() || *b == b'\'')
            .map(char::from)
            .collect();
        let engine_input = clean_input.trim_end_matches('\'');
        let has_letters = engine_input.bytes().any(|b| b.is_ascii_lowercase());

        let mut normalized_pinyin = String::new();
        // (text, pinyin, consumed input bytes), in display order.
        let mut base_rows: Vec<(String, String, usize)> = Vec::new();
        if has_letters {
            let mut assets = self
                .assets
                .lock()
                .map_err(|_| FfiError::Engine("assets mutex poisoned".to_owned()))?;
            let user_guard = self
                .user_data
                .read()
                .map_err(|_| FfiError::Engine("user_data lock poisoned".to_owned()))?;
            let active_user: Cow<'_, UserData> = if user_guard.data.learning_enabled() {
                Cow::Borrowed(&user_guard.data)
            } else {
                Cow::Owned(user_guard.data.manual_dictionary_snapshot())
            };
            let Stage1Assets {
                lexicon,
                hybrid_lm,
                decoder,
            } = &mut *assets;
            if let Ok(Some(mut resolution)) = decoder.resolve_with_policy(
                lexicon,
                engine_input,
                lim,
                16,
                tolerance_policy,
            ) {
                if !resolution.candidates.is_empty() {
                    let bucket = current_learning_time_bucket();
                    let personal = merge_user_terms_into_resolution(&active_user, &mut resolution)
                        .unwrap_or_default();
                    let personal_first = resolution.correction_count == 0
                        && resolution.candidates.first().is_some_and(|c| {
                            personal.contains(&c.stable_id)
                                && pinyin_matches_raw_input(&c.pinyin, engine_input)
                        });
                    normalized_pinyin = resolution.candidates[0].pinyin.clone();
                    let whole_consumed = resolution.consumed_input_bytes;
                    if resolution.correction_count > 0 {
                        // `ime-engine::rank_and_format` filters its candidate pool strictly by
                        // `pinyin_matches_raw_input(&cand.pinyin, engine_input)`, which would drop
                        // corrected/fuzzy winners (`zhong wen` for `zongwen`) whenever a rare exact
                        // word (`纵纹`) also exists in the 55 MB lexicon. Preserve `ime-lexicon`'s
                        // corrected + merged exact ordering directly.
                        for cand in &resolution.candidates {
                            if !base_rows.iter().any(|(text, _, _)| *text == cand.term) {
                                base_rows.push((cand.term.clone(), cand.pinyin.clone(), whole_consumed));
                            }
                        }
                    } else {
                        let baseline_rows: Vec<(Candidate, usize)> = resolution
                            .candidates
                            .iter()
                            .map(|c| (c.clone(), resolution.consumed_input_bytes))
                            .collect();
                        let req = EngineRequest {
                            lexicon,
                            hybrid_lm: hybrid_lm.as_ref(),
                            neural: None,
                            user_data: Some(active_user.as_ref()),
                            time_bucket: bucket,
                            personal_term_ids: &personal,
                            raw_pinyin: engine_input,
                            context: &model_left,
                            converted_prefix: "",
                            document_right_context: "",
                            baseline: &resolution,
                            recall_candidates: &resolution.candidates,
                            baseline_rows: &baseline_rows,
                            limit: lim,
                            weights: EngineWeights::default(),
                            locks_first: personal_first,
                            locks_homepage: false,
                            association_scorer: None,
                            explicit_literal_in_context: false,
                            ephemeral_penalties: None,
                            spoken_collocations: None,
                        };
                        if let Ok(mut formatted) = rank_and_format(req) {
                            if let Some(own_idx) = formatted.iter().position(|(cand, consumed)| {
                                *consumed == engine_input.len()
                                    && personal.contains(&cand.stable_id)
                                    && pinyin_matches_raw_input(&cand.pinyin, engine_input)
                            }) {
                                if own_idx > 0 {
                                    let own = formatted.remove(own_idx);
                                    formatted.insert(0, own);
                                }
                            } else {
                                let tokens = ContextFeaturesV2::extract(&model_left).units().to_vec();
                                apply_mobile_personalization(
                                    &mut formatted,
                                    engine_input.len(),
                                    engine_input,
                                    &model_left,
                                    &tokens,
                                    &active_user,
                                    bucket,
                                );
                            }
                            if let Some((first, consumed)) = formatted.first() {
                                if *consumed == engine_input.len() && !first.pinyin.is_empty() {
                                    normalized_pinyin = first.pinyin.clone();
                                }
                            }
                            for (cand, consumed) in formatted {
                                if !base_rows.iter().any(|(text, _, _)| *text == cand.term) {
                                    base_rows.push((cand.term, cand.pinyin, consumed));
                                }
                            }
                            // When fuzzy pinyin is opted in and exact won Top-1, re-attach any
                            // fuzzy alternatives merged into `resolution.candidates` that
                            // `rank_and_format` filtered out for not strictly matching `engine_input`.
                            if fuzzy_initials || fuzzy_finals {
                                let fuzzy_alts: Vec<(String, String, usize)> = resolution
                                    .candidates
                                    .iter()
                                    .filter(|cand| {
                                        !pinyin_matches_raw_input(&cand.pinyin, engine_input)
                                            && !base_rows.iter().any(|(text, _, _)| *text == cand.term)
                                    })
                                    .take(4)
                                    .map(|cand| (cand.term.clone(), cand.pinyin.clone(), whole_consumed))
                                    .collect();
                                if !fuzzy_alts.is_empty() {
                                    let insert_at = base_rows
                                        .iter()
                                        .take_while(|(_, _, cons)| *cons == whole_consumed)
                                        .count()
                                        .min(3);
                                    for (offset, row) in fuzzy_alts.into_iter().enumerate() {
                                        base_rows.insert(insert_at + offset, row);
                                    }
                                    base_rows.truncate(lim);
                                }
                            }
                        }
                        if base_rows.is_empty() {
                            for cand in resolution.candidates {
                                if !base_rows.iter().any(|(text, _, _)| *text == cand.term) {
                                    base_rows.push((cand.term, cand.pinyin, whole_consumed));
                                }
                            }
                        }
                    }
                }
            }
        }
        if base_rows.is_empty() && !raw_pinyin.is_empty() {
            base_rows.push((raw_pinyin.clone(), String::new(), engine_input.len()));
        }
        let candidates = apply_script_display_to_candidates(
            self.apply_rules_keeping_consumed(
                &raw_pinyin,
                &model_left,
                &base_rows,
                engine_input.len(),
            )?,
            traditional,
        );
        Ok(LocalDecodeResult {
            normalized_pinyin,
            candidates,
        })
    }

    /// Runs single-pass shared-frontier Chinese 9-key (T9) decoding (`ime-pinyin::T9Trie` +
    /// `ime-lexicon::resolve_t9` + `ime-engine::rank_t9_and_format` + `ime-user-data`)
    /// followed by `LuaRuleEngine` candidate enhancement.
    ///
    /// `consumed_bytes` follows a strict bijection: `0` = whole input (`locked + digits`),
    /// `1..=L` = prefix of `locked_syllables`, `> L` = all `L` locked syllables plus
    /// `consumed - L` raw bytes of `digits`.
    pub fn decode_t9(
        &self,
        locked_syllables: Vec<String>,
        digits: String,
        left_context: String,
        limit: u32,
    ) -> Result<T9DecodeResult, FfiError> {
        let lim = usize::try_from(limit).unwrap_or(16).clamp(1, 32);
        let model_left = ime_script_convert::model_context(&left_context);
        let traditional = self.traditional_output.load(Ordering::Acquire);
        let clean_locked: Vec<String> = locked_syllables
            .into_iter()
            .map(|s| {
                s.bytes()
                    .filter_map(|b| {
                        let lower = b.to_ascii_lowercase();
                        lower.is_ascii_lowercase().then_some(char::from(lower))
                    })
                    .collect::<String>()
            })
            .filter(|s| !s.is_empty())
            .collect();
        let clean_digits: String = digits
            .bytes()
            .filter_map(|b| match b {
                b'2'..=b'9' | b'\'' => Some(char::from(b)),
                b'1' => Some('\''),
                _ => None,
            })
            .collect();
        let engine_digits = clean_digits.trim_end_matches('\'');
        let has_digits = engine_digits.bytes().any(|b| (b'2'..=b'9').contains(&b));
        let total_units = clean_locked.len() + engine_digits.len();

        let mut normalized_pinyin = String::new();
        let mut pinyin_display = String::new();
        let mut sidebar = Vec::<T9SidebarItem>::new();
        let mut base_rows = Vec::<(String, String, usize)>::new();

        if !clean_locked.is_empty() || has_digits {
            let mut assets = self
                .assets
                .lock()
                .map_err(|_| FfiError::Engine("assets mutex poisoned".to_owned()))?;
            let user_guard = self
                .user_data
                .read()
                .map_err(|_| FfiError::Engine("user_data lock poisoned".to_owned()))?;
            let active_user: Cow<'_, UserData> = if user_guard.data.learning_enabled() {
                Cow::Borrowed(&user_guard.data)
            } else {
                Cow::Owned(user_guard.data.manual_dictionary_snapshot())
            };
            let Stage1Assets {
                lexicon,
                hybrid_lm,
                decoder,
            } = &mut *assets;
            if let Ok(mut t9) = decoder.resolve_t9(
                lexicon,
                &clean_locked,
                engine_digits,
                lim,
                16,
                T9Weights::default(),
            ) {
                sidebar = t9
                    .sidebar
                    .into_iter()
                    .map(|item| T9SidebarItem {
                        syllable: item.syllable,
                        consumed_digits: item.consumed_digits,
                    })
                    .collect();

                if let Some(mut resolution) = t9.resolution.take() {
                    if !resolution.candidates.is_empty() {
                        let full_units = clean_locked.len() + t9.consumed_digits_bytes;
                        let bucket = current_learning_time_bucket();
                        let personal =
                            merge_user_terms_into_resolution(&active_user, &mut resolution)
                                .unwrap_or_default();
                        let personal_first = resolution
                            .candidates
                            .first()
                            .is_some_and(|c| personal.contains(&c.stable_id));
                        normalized_pinyin = resolution.candidates[0].pinyin.clone();

                        let baseline_rows: Vec<(Candidate, usize)> = resolution
                            .candidates
                            .iter()
                            .map(|c| (c.clone(), full_units))
                            .collect();
                        if let Ok(mut formatted) = rank_t9_and_format(T9EngineRequest {
                            lexicon,
                            hybrid_lm: hybrid_lm.as_ref(),
                            neural: None,
                            user_data: Some(active_user.as_ref()),
                            time_bucket: bucket,
                            personal_term_ids: &personal,
                            context: &model_left,
                            converted_prefix: "",
                            baseline: &resolution,
                            recall_candidates: &t9.recall_candidates,
                            baseline_rows: &baseline_rows,
                            prefix_rows: &t9.prefix_candidates,
                            path_penalties: &t9.path_penalties,
                            full_consumed_units: full_units,
                            limit: lim,
                            weights: EngineWeights::default(),
                            locks_first: personal_first,
                        }) {
                            if let Some(own_idx) = formatted.iter().position(|(cand, consumed)| {
                                *consumed == full_units && personal.contains(&cand.stable_id)
                            }) {
                                if own_idx > 0 {
                                    let own = formatted.remove(own_idx);
                                    formatted.insert(0, own);
                                }
                            } else {
                                let tokens =
                                    ContextFeaturesV2::extract(&model_left).units().to_vec();
                                apply_mobile_personalization(
                                    &mut formatted,
                                    full_units,
                                    &normalized_pinyin.replace(' ', ""),
                                    &model_left,
                                    &tokens,
                                    &active_user,
                                    bucket,
                                );
                            }
                            if let Some((first, consumed)) = formatted.first() {
                                if *consumed == full_units && !first.pinyin.is_empty() {
                                    normalized_pinyin = first.pinyin.clone();
                                }
                            }
                            for (cand, consumed) in formatted {
                                if !base_rows.iter().any(|(text, _, _)| *text == cand.term) {
                                    base_rows.push((cand.term, cand.pinyin, consumed));
                                }
                            }
                        }
                        if base_rows.is_empty() {
                            for cand in resolution.candidates {
                                if !base_rows.iter().any(|(text, _, _)| *text == cand.term) {
                                    base_rows.push((cand.term, cand.pinyin, full_units));
                                }
                            }
                        }

                        if !normalized_pinyin.is_empty() {
                            let base_disp = normalized_pinyin.replace(' ', "'");
                            pinyin_display = if t9.consumed_digits_bytes < engine_digits.len() {
                                format!("{base_disp}'{}", &engine_digits[t9.consumed_digits_bytes..])
                            } else if has_digits && clean_digits.ends_with('\'') {
                                format!("{base_disp}'")
                            } else {
                                base_disp
                            };
                        }
                    }
                }
            }
        }

        if pinyin_display.is_empty() && (!clean_locked.is_empty() || !clean_digits.is_empty()) {
            let mut parts = clean_locked.clone();
            if !clean_digits.is_empty() {
                parts.push(clean_digits.clone());
            }
            pinyin_display = parts.join("'");
        }
        if base_rows.is_empty() && (!clean_locked.is_empty() || !clean_digits.is_empty()) {
            let fallback = format!(
                "{}{}",
                clean_locked.concat(),
                clean_digits.replace('\'', "")
            );
            if !fallback.is_empty() {
                base_rows.push((fallback, String::new(), total_units));
            }
        }

        let lua_raw = if !normalized_pinyin.is_empty() {
            normalized_pinyin.replace(' ', "")
        } else {
            clean_digits.replace('\'', "")
        };
        let candidates = apply_script_display_to_candidates(
            self.apply_rules_keeping_consumed(
                &lua_raw,
                &model_left,
                &base_rows,
                total_units,
            )?,
            traditional,
        );
        Ok(T9DecodeResult {
            pinyin_display,
            normalized_pinyin,
            sidebar,
            candidates,
        })
    }

    pub fn load_user_data_bytes(&self, snapshot_bytes: Vec<u8>) -> Result<(), FfiError> {
        let mut data = UserData::decode_snapshot(&snapshot_bytes)
            .map_err(|e| FfiError::Engine(format!("decode user data: {e}")))?;
        let mut guard = self
            .user_data
            .write()
            .map_err(|_| FfiError::Engine("user_data lock poisoned".to_owned()))?;
        let mut dirty_seq = 0_u64;
        if let Some(node_id) = guard.local_node_id {
            if data.node_id() != node_id {
                data.set_node_id(node_id);
                dirty_seq = 1;
            }
        }
        guard.data = data;
        guard.dirty_seq = dirty_seq;
        guard.saved_seq = 0;
        Ok(())
    }

    pub fn has_dirty_user_data(&self) -> bool {
        self.user_data
            .read()
            .map(|guard| guard.dirty_seq > guard.saved_seq)
            .unwrap_or(false)
    }

    pub fn export_user_data_snapshot(&self) -> Result<UserDataSnapshot, FfiError> {
        let guard = self
            .user_data
            .read()
            .map_err(|_| FfiError::Engine("user_data lock poisoned".to_owned()))?;
        let seq = guard.dirty_seq;
        let bytes = guard
            .data
            .encode_snapshot()
            .map_err(|e| FfiError::Engine(format!("encode user data: {e}")))?;
        Ok(UserDataSnapshot { seq, bytes })
    }

    pub fn mark_user_data_saved(&self, seq: u64) {
        if let Ok(mut guard) = self.user_data.write() {
            guard.saved_seq = guard.saved_seq.max(seq);
        }
    }

    pub fn set_learning_enabled(&self, enabled: bool) {
        if let Ok(mut guard) = self.user_data.write() {
            if guard.data.learning_enabled() != enabled {
                guard.data.set_learning_enabled(enabled);
                guard.dirty_seq = guard.dirty_seq.saturating_add(1);
            }
        }
    }

    pub fn is_learning_enabled(&self) -> bool {
        self.user_data
            .read()
            .map(|guard| guard.data.learning_enabled())
            .unwrap_or(true)
    }

    pub fn clear_user_data(&self) {
        if let Ok(mut guard) = self.user_data.write() {
            guard.data.clear_all();
            guard.dirty_seq = guard.dirty_seq.saturating_add(1);
        }
    }

    pub fn record_selection(
        &self,
        input_class: InputFieldClass,
        raw_pinyin: String,
        candidate_text: String,
        candidate_pinyin: String,
        left_context: String,
        rejected_top_text: Option<String>,
    ) -> bool {
        if input_class == InputFieldClass::Password {
            return false;
        }
        let candidate_text = ime_script_convert::model_context(&candidate_text);
        let left_context = ime_script_convert::model_context(&left_context);
        let rejected_top_text = rejected_top_text.map(|r| ime_script_convert::model_context(&r));
        let clean_raw: String = raw_pinyin
            .bytes()
            .filter(|b| b.is_ascii_lowercase() || *b == b'\'')
            .map(char::from)
            .collect();
        let clean_raw = clean_raw.trim_end_matches('\'');
        let effective_pinyin = normalize_space_pinyin(&candidate_pinyin);
        if candidate_text.is_empty() || effective_pinyin.is_empty() {
            return false;
        }

        let is_trusted_dict_entry = self
            .assets
            .lock()
            .ok()
            .and_then(|guard| {
                guard
                    .lexicon
                    .query_dictionary_key(&effective_pinyin, 64)
                    .ok()
            })
            .is_some_and(|rows| {
                rows.iter()
                    .any(|c| c.term == candidate_text && c.source_role.is_trusted())
            });

        let stable_id = stable_candidate_id(&candidate_text, &effective_pinyin);
        let bucket = current_learning_time_bucket();
        let semantic_tokens = ContextFeaturesV2::extract(&left_context).units().to_vec();

        let Ok(mut guard) = self.user_data.write() else {
            return false;
        };
        if !guard.data.learning_enabled() {
            return false;
        }
        let mut updated = false;
        if guard.data.record_candidate_selection(stable_id, bucket, false)
            == LearningOutcome::Updated
        {
            updated = true;
        }
        if guard
            .data
            .record_candidate_choice(stable_id, !left_context.is_empty(), bucket, false)
            == LearningOutcome::Updated
        {
            updated = true;
        }
        if updated {
            let compact_raw = if clean_raw.is_empty() {
                effective_pinyin.replace(' ', "")
            } else {
                clean_raw.to_owned()
            };
            if let Some(rejected) = rejected_top_text
                .as_deref()
                .filter(|r| !r.is_empty() && *r != candidate_text)
            {
                let _ = guard.data.record_contextual_correction_with_tokens(
                    bucket,
                    &left_context,
                    &semantic_tokens,
                    &compact_raw,
                    &candidate_text,
                    rejected,
                    false,
                );
            }
            let is_composed_path =
                candidate_text.chars().count() >= 2 && !is_trusted_dict_entry;
            let _ = guard.data.record_new_term_evidence(
                bucket,
                &left_context,
                &candidate_text,
                &effective_pinyin,
                is_composed_path,
                false,
            );
            let _ = guard
                .data
                .record_global_domain_selection(bucket, &candidate_text, false);
        }
        if let Ok(existing_terms) = guard.data.query(&effective_pinyin, 16, false) {
            if let Some(term) = existing_terms
                .into_iter()
                .find(|t| t.entry.text == candidate_text)
            {
                if guard
                    .data
                    .record_term_selection(term.entry.entry_id, bucket, false)
                    == LearningOutcome::Updated
                {
                    updated = true;
                }
            }
        }
        if updated {
            guard.dirty_seq = guard.dirty_seq.saturating_add(1);
        }
        updated
    }

    pub fn record_composed_term(
        &self,
        input_class: InputFieldClass,
        composed_text: String,
        composed_pinyin: String,
    ) -> bool {
        if input_class == InputFieldClass::Password {
            return false;
        }
        let composed_text = ime_script_convert::model_context(&composed_text);
        let Ok(mut guard) = self.user_data.write() else {
            return false;
        };
        let outcome = guard.data.record_composed_term(
            current_learning_time_bucket(),
            &composed_text,
            &composed_pinyin,
            false,
        );
        if outcome == LearningOutcome::Updated {
            guard.dirty_seq = guard.dirty_seq.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Local zero-copy next-word prediction combining `UserData` personal bigram habits and
    /// `HybridLanguageModel` word 3-gram / word 2-gram / char fallback.
    /// Returns empty on Password fields (ADR-01).
    pub fn predict_next_words_local(
        &self,
        input_class: InputFieldClass,
        left_context: String,
        prev2: String,
        prev1: String,
        limit: u32,
    ) -> Vec<NextWordCandidateFfi> {
        if input_class == InputFieldClass::Password {
            return Vec::new();
        }
        let lim = usize::try_from(limit).unwrap_or(8).clamp(1, 16);
        let traditional = self.traditional_output.load(Ordering::Acquire);
        let model_left = ime_script_convert::model_context(&left_context);
        let lm = match self.assets.lock() {
            Ok(guard) => Arc::clone(&guard.hybrid_lm),
            Err(_) => return Vec::new(),
        };
        let mut eff_prev1 = ime_script_convert::model_context(prev1.trim());
        let mut eff_prev2 = ime_script_convert::model_context(prev2.trim());
        if eff_prev1.is_empty() && !model_left.is_empty() {
            let (e2, e1) = lm.extract_trailing_words(&model_left);
            if let Some(w1) = e1 {
                eff_prev1 = w1;
            }
            if eff_prev2.is_empty() {
                if let Some(w2) = e2 {
                    eff_prev2 = w2;
                }
            }
        } else if !eff_prev1.is_empty() && eff_prev2.is_empty() && !model_left.is_empty() {
            let (e2, e1) = lm.extract_trailing_words(&model_left);
            if e1.as_deref() == Some(eff_prev1.as_str()) {
                if let Some(w2) = e2 {
                    eff_prev2 = w2;
                }
            }
        }
        if eff_prev1.is_empty() {
            return Vec::new();
        }
        let prev2_opt = (!eff_prev2.is_empty()).then_some(eff_prev2.as_str());
        let bucket = current_learning_time_bucket();

        let mut merged: std::collections::HashMap<String, (f32, bool)> =
            std::collections::HashMap::with_capacity(24);
        if let Ok(user_guard) = self.user_data.read() {
            if user_guard.data.learning_enabled() {
                for (word, boost) in user_guard
                    .data
                    .predict_next_word_pairs(&eff_prev1, bucket, lim.max(16))
                {
                    // Same baseline scale as Windows Host (`-2.5 + boost`).
                    merged.insert(word, (-2.5 + boost, true));
                }
            }
            for cand in lm.predict_next_words(prev2_opt, &eff_prev1, lim.saturating_mul(2).max(16))
            {
                let personal_boost = if user_guard.data.learning_enabled() {
                    user_guard
                        .data
                        .next_word_pair_boost(&eff_prev1, &cand.text, bucket)
                } else {
                    0.0
                };
                let combined = cand.score + personal_boost;
                let from_personal = personal_boost > 0.01;
                merged
                    .entry(cand.text)
                    .and_modify(|(s, fp)| {
                        if combined > *s {
                            *s = combined;
                        }
                        *fp |= from_personal;
                    })
                    .or_insert((combined, from_personal));
            }
        } else {
            for cand in lm.predict_next_words(prev2_opt, &eff_prev1, lim) {
                merged.insert(cand.text, (cand.score, false));
            }
        }

        let mut ranked: Vec<(String, f32, bool)> = merged
            .into_iter()
            .map(|(text, (score, from_personal))| (text, score, from_personal))
            .collect();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        ranked.truncate(lim);
        let mut seen_display = HashSet::with_capacity(ranked.len());
        ranked
            .into_iter()
            .filter_map(|(text, _, from_personal)| {
                let display_text = ime_script_convert::display(&text, traditional);
                seen_display.insert(display_text.clone()).then_some(NextWordCandidateFfi {
                    text: display_text,
                    from_personal,
                    from_pc: false,
                })
            })
            .collect()
    }

    /// Records a personal contiguous Chinese bigram `(prev_word, next_word)` for next-word prediction.
    /// Returns `false` with zero state change on Password fields or when learning is disabled.
    pub fn record_next_word_pair(
        &self,
        input_class: InputFieldClass,
        prev_word: String,
        next_word: String,
    ) -> bool {
        if input_class == InputFieldClass::Password {
            return false;
        }
        let prev_word = ime_script_convert::model_context(prev_word.trim());
        let next_word = ime_script_convert::model_context(next_word.trim());
        let Ok(mut guard) = self.user_data.write() else {
            return false;
        };
        let outcome = guard.data.record_next_word_pair(
            &prev_word,
            &next_word,
            current_learning_time_bucket(),
            false,
        );
        if outcome == LearningOutcome::Updated {
            guard.dirty_seq = guard.dirty_seq.saturating_add(1);
            true
        } else {
            false
        }
    }

    /// Sends a CNIP `NextWordRequest` (pure-rerank mode) over the live PQC QUIC connection
    /// and applies three-tier anti-jump candidate fusion.
    /// Zero bytes leave the device on `Password` fields or in `LocalOnly` mode.
    #[allow(clippy::too_many_arguments)]
    pub fn request_remote_next_word_rerank(
        &self,
        input_class: InputFieldClass,
        context_epoch: u64,
        generation: u64,
        left_context: String,
        prev1: String,
        local_candidates: Vec<String>,
        timeout_ms: u32,
    ) -> Result<FusedCandidateList, FfiError> {
        let local_fallback = || FusedCandidateList {
            locked_first: false,
            used_remote: false,
            candidates: local_candidates
                .iter()
                .map(|text| FfiCandidate {
                    text: text.clone(),
                    pinyin: String::new(),
                    annotation: String::new(),
                    tag: String::new(),
                    from_remote: false,
                    consumed_bytes: 0,
                })
                .collect(),
        };

        let Some(req_frame) = self.build_remote_next_word_frame(
            input_class,
            context_epoch,
            generation,
            &left_context,
            &prev1,
            &local_candidates,
        )?
        else {
            return Ok(local_fallback());
        };

        let budget_ms = u64::from(timeout_ms.clamp(5, 120));
        let started = Instant::now();
        let remote_resp: Option<NextWordResponsePayload> = {
            let Ok(mut slot) = self.p2p.lock() else {
                return Ok(local_fallback());
            };
            let Some(state) = slot.as_mut() else {
                return Ok(local_fallback());
            };
            let conn = match state.conn.as_ref() {
                Some(existing) if existing.close_reason().is_none() => existing.clone(),
                _ => return Ok(local_fallback()),
            };
            if let Err(err) = send_cnip_datagram(&conn, &req_frame) {
                if !matches!(err, TransportError::FrameTooLarge { .. }) {
                    state.close_active_conn(b"datagram-send-err");
                }
                return Ok(local_fallback());
            }
            let Ok(rt) = state.rt() else {
                return Ok(local_fallback());
            };
            let recv_res = rt.block_on(async {
                tokio::time::timeout(Duration::from_millis(budget_ms), async {
                    loop {
                        let frame = recv_cnip_datagram(&conn).await?;
                        if frame.header.kind == MessageKind::NextWordResponse
                            && frame.header.generation == generation
                        {
                            let resp = NextWordResponsePayload::decode(&frame.payload)
                                .map_err(|e| TransportError::Protocol(e.to_string()))?;
                            return Ok::<_, TransportError>(resp);
                        }
                    }
                })
                .await
            });
            match recv_res {
                Ok(Ok(resp)) => {
                    state.consecutive_timeouts = 0;
                    Some(resp)
                }
                _ => {
                    state.consecutive_timeouts = state.consecutive_timeouts.saturating_add(1);
                    None
                }
            }
        };

        let Some(resp) = remote_resp else {
            return Ok(local_fallback());
        };
        let elapsed_ms = started.elapsed().as_millis() as u32;
        if let Ok(mut slot) = self.p2p.lock() {
            if let Some(state) = slot.as_mut() {
                if let Some(info) = state.active_peer.as_mut() {
                    info.rtt_ms = elapsed_ms;
                }
            }
        }
        let mut scored: Vec<(f32, String)> = resp
            .entries
            .iter()
            .filter_map(|entry| {
                let idx = usize::try_from(entry.stable_id.checked_sub(1)?).ok()?;
                let text = local_candidates.get(idx)?.clone();
                Some((entry.score, text))
            })
            .collect();
        if scored.is_empty() {
            return Ok(local_fallback());
        }
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        let ranked_candidates: Vec<String> = scored.into_iter().map(|(_, t)| t).collect();
        Ok(self.fuse_remote_candidates(
            local_candidates,
            ranked_candidates,
            elapsed_ms,
            resp.context_epoch,
            resp.pool_revision,
        ))
    }

    /// Decodes a CNIP `RankResponse` frame back into ordered candidate strings matching `request_candidates`.
    pub fn decode_remote_rank_response(
        &self,
        frame_bytes: Vec<u8>,
        request_candidates: Vec<String>,
    ) -> Result<DecodedRankResponse, FfiError> {
        if frame_bytes.len() < HEADER_BYTES {
            return Err(FfiError::Engine("truncated CNIP RankResponse frame".to_owned()));
        }
        let header = FrameHeader::decode(&frame_bytes[..HEADER_BYTES])
            .map_err(|e| FfiError::Engine(e.to_string()))?;
        if header.kind != MessageKind::RankResponse {
            return Err(FfiError::Engine("unexpected CNIP message kind".to_owned()));
        }
        let payload = &frame_bytes[HEADER_BYTES..];
        if usize::try_from(header.payload_len).ok() != Some(payload.len()) {
            return Err(FfiError::Engine("CNIP RankResponse length mismatch".to_owned()));
        }
        let resp = RankResponsePayload::decode(payload).map_err(|e| FfiError::Engine(e.to_string()))?;
        let mut scored: Vec<(f32, String)> = resp
            .scores
            .iter()
            .filter_map(|item| {
                let idx = usize::try_from(item.stable_id.checked_sub(1)?).ok()?;
                let text = request_candidates.get(idx)?.clone();
                Some((item.score, text))
            })
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        Ok(DecodedRankResponse {
            context_epoch: resp.context_epoch,
            generation: resp.pool_revision,
            inference_us: resp.inference_us,
            ranked_candidates: scored.into_iter().map(|(_, t)| t).collect(),
        })
    }

    /// Sends a CNIP `RankRequest` over the PQC QUIC connection (when permitted and configured),
    /// awaits the response within `timeout_ms` (clamped <= 120 ms), and fuses candidates.
    /// Returns local candidates unchanged (`used_remote = false`) with zero bytes sent on `Password`.
    #[allow(clippy::too_many_arguments)]
    pub fn request_remote_rerank(
        &self,
        input_class: InputFieldClass,
        context_epoch: u64,
        generation: u64,
        normalized_pinyin: String,
        left_context: String,
        local_candidates: Vec<String>,
        timeout_ms: u32,
    ) -> Result<FusedCandidateList, FfiError> {
        let local_fallback = || FusedCandidateList {
            locked_first: false,
            used_remote: false,
            candidates: local_candidates
                .iter()
                .map(|text| FfiCandidate {
                    text: text.clone(),
                    pinyin: String::new(),
                    annotation: String::new(),
                    tag: String::new(),
                    from_remote: false,
                    consumed_bytes: 0,
                })
                .collect(),
        };

        let Some(req_bytes) = self.prepare_remote_rank_request(
            input_class,
            context_epoch,
            generation,
            normalized_pinyin,
            left_context,
            local_candidates.clone(),
        )?
        else {
            return Ok(local_fallback());
        };

        let req_frame = {
            let hdr = FrameHeader::decode(&req_bytes[..HEADER_BYTES])
                .map_err(|e| FfiError::Engine(e.to_string()))?;
            Frame::new(
                hdr.kind,
                req_bytes[HEADER_BYTES..].to_vec(),
                hdr.session_nonce,
                hdr.request_id,
                hdr.context_id,
                hdr.generation,
            )
            .map_err(|e| FfiError::Engine(e.to_string()))?
        };

        let budget_ms = u64::from(timeout_ms.clamp(5, 120));
        let started = Instant::now();
        let remote_resp_bytes: Option<Vec<u8>> = {
            let Ok(mut slot) = self.p2p.lock() else {
                return Ok(local_fallback());
            };
            let Some(state) = slot.as_mut() else {
                return Ok(local_fallback());
            };
            // Never trigger a cold multi-second reconnect on the interactive typing hot path;
            // reconnects run asynchronously via `wakeup_peer` / `sync_user_data_now`.
            let conn = match state.conn.as_ref() {
                Some(existing) if existing.close_reason().is_none() => existing.clone(),
                _ => return Ok(local_fallback()),
            };
            if let Err(err) = send_cnip_datagram(&conn, &req_frame) {
                if !matches!(err, TransportError::FrameTooLarge { .. }) {
                    state.close_active_conn(b"datagram-send-err");
                }
                return Ok(local_fallback());
            }
            let Ok(rt) = state.rt() else {
                return Ok(local_fallback());
            };
            let recv_res = rt.block_on(async {
                tokio::time::timeout(Duration::from_millis(budget_ms), async {
                    loop {
                        let frame = recv_cnip_datagram(&conn).await?;
                        if frame.header.kind == MessageKind::RankResponse
                            && frame.header.generation == generation
                        {
                            return frame.encode().map_err(|e| {
                                ime_p2p_quic::TransportError::Protocol(e.to_string())
                            });
                        }
                    }
                })
                .await
            });
            match recv_res {
                Ok(Ok(bytes)) => {
                    state.consecutive_timeouts = 0;
                    Some(bytes)
                }
                _ => {
                    state.consecutive_timeouts = state.consecutive_timeouts.saturating_add(1);
                    None
                }
            }
        };

        let Some(resp_bytes) = remote_resp_bytes else {
            return Ok(local_fallback());
        };
        let elapsed_ms = started.elapsed().as_millis() as u32;
        if let Ok(mut slot) = self.p2p.lock() {
            if let Some(state) = slot.as_mut() {
                if let Some(info) = state.active_peer.as_mut() {
                    info.rtt_ms = elapsed_ms;
                }
            }
        }
        let Ok(decoded) = self.decode_remote_rank_response(resp_bytes, local_candidates.clone())
        else {
            return Ok(local_fallback());
        };
        Ok(self.fuse_remote_candidates(
            local_candidates,
            decoded.ranked_candidates,
            elapsed_ms,
            decoded.context_epoch,
            decoded.generation,
        ))
    }

    /// Runs local Lua candidate rules over stage-1 base candidates (works identically offline and in incognito mode).
    pub fn apply_local_rules(
        &self,
        raw_pinyin: String,
        left_context: String,
        base_candidates: Vec<String>,
    ) -> Result<Vec<FfiCandidate>, FfiError> {
        let rows: Vec<(String, String, usize)> = base_candidates
            .into_iter()
            .map(|text| (text, String::new(), 0))
            .collect();
        self.apply_rules_keeping_consumed(&raw_pinyin, &left_context, &rows, 0)
    }

    /// Encodes a CNIP RankRequest frame when network collaboration is permitted.
    /// Returns `None` on Password fields (physical cutoff) or when `RunMode::LocalOnly` is active.
    pub fn prepare_remote_rank_request(
        &self,
        input_class: InputFieldClass,
        context_epoch: u64,
        generation: u64,
        normalized_pinyin: String,
        left_context: String,
        candidates: Vec<String>,
    ) -> Result<Option<Vec<u8>>, FfiError> {
        if input_class == InputFieldClass::Password {
            return Ok(None);
        }
        let mode = self
            .mode
            .lock()
            .map(|g| *g)
            .unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return Ok(None);
        }
        if context_epoch == 0
            || generation == 0
            || normalized_pinyin.is_empty()
            || normalized_pinyin.len() > MAX_RANK_PINYIN_BYTES
            || candidates.len() < 2
        {
            return Ok(None);
        }

        let raw_syllables = normalized_pinyin.split_ascii_whitespace().count();
        if raw_syllables == 0 || raw_syllables > MAX_RANK_SYLLABLES {
            return Ok(None);
        }
        let syllable_count = raw_syllables as u8;
        let consumed_letters = normalized_pinyin
            .bytes()
            .filter(u8::is_ascii_lowercase)
            .count() as u16;
        if consumed_letters == 0 {
            return Ok(None);
        }
        let model_left = ime_script_convert::model_context(&left_context);
        let truncated_context = truncate_left_context_tail(
            &model_left,
            MAX_RANK_CONTEXT_CHARS,
            MAX_RANK_CONTEXT_UTF8_BYTES,
        );
        let mut seen_texts = std::collections::HashSet::new();
        let mut rank_cands = Vec::new();
        for (orig_idx, text) in candidates.into_iter().enumerate() {
            if rank_cands.len() >= MAX_RANK_CANDIDATES {
                break;
            }
            let model_text = ime_script_convert::model_context(&text);
            let chars = model_text.chars().count();
            if chars == 0 || chars > MAX_RANK_CANDIDATE_CHARS || !seen_texts.insert(model_text.clone()) {
                continue;
            }
            let rank = rank_cands.len();
            rank_cands.push(RankCandidatePayload {
                // Bind `stable_id` to the ORIGINAL `candidates` index + 1 so
                // `decode_remote_rank_response` maps every score back to the exact candidate
                // even when long/duplicate items were skipped or converted for Simplified scoring.
                stable_id: (orig_idx as u64) + 1,
                text: model_text,
                base_score: -(rank as f32),
                base_rank: rank as u8,
                consumed_input_bytes: consumed_letters,
            });
        }
        if rank_cands.len() < 2 {
            return Ok(None);
        }

        loop {
            let payload = RankRequestPayload {
                context_epoch,
                pool_revision: generation,
                deadline_ms: MAX_RANK_DEADLINE_MS,
                syllable_count,
                normalized_pinyin: normalized_pinyin.clone(),
                left_context: truncated_context.clone(),
                candidates: rank_cands.clone(),
            };
            let encoded_payload = payload
                .encode()
                .map_err(|e| FfiError::Engine(e.to_string()))?;
            let frame = Frame::new(
                MessageKind::RankRequest,
                encoded_payload,
                1,
                generation,
                1,
                generation,
            )
            .map_err(|e| FfiError::Engine(e.to_string()))?;
            let bytes = frame
                .encode()
                .map_err(|e| FfiError::Engine(e.to_string()))?;
            if bytes.len() <= MAX_DATAGRAM_FRAME_BYTES {
                return Ok(Some(bytes));
            }
            if rank_cands.len() <= 2 {
                return Ok(None);
            }
            rank_cands.pop();
        }
    }

    /// Merges remote PC candidates into local candidates according to the three-tier anti-jump policy.
    pub fn fuse_remote_candidates(
        &self,
        local_candidates: Vec<String>,
        remote_candidates: Vec<String>,
        elapsed_ms: u32,
        resp_epoch: u64,
        resp_generation: u64,
    ) -> FusedCandidateList {
        let cur_epoch = self.context_epoch.lock().map(|g| *g).unwrap_or(0);
        let cur_gen = self.generation.lock().map(|g| *g).unwrap_or(0);
        let outcome = fuse_remote_candidates(
            &local_candidates,
            &remote_candidates,
            elapsed_ms,
            cur_epoch,
            cur_gen,
            resp_epoch,
            resp_generation,
        );
        let locked_first = outcome.tier == FusionTier::CollabLockedFirst;
        let used_remote = outcome.tier != FusionTier::FallbackLocalOnly;
        let remote_top = remote_candidates.first().cloned();
        FusedCandidateList {
            locked_first,
            used_remote,
            candidates: outcome
                .candidates
                .into_iter()
                .map(|text| {
                    let is_remote_hit = used_remote && remote_top.as_deref() == Some(text.as_str());
                    FfiCandidate {
                        text,
                        pinyin: String::new(),
                        annotation: if is_remote_hit && locked_first {
                            "⚡PC".to_owned()
                        } else {
                            String::new()
                        },
                        tag: if is_remote_hit {
                            "pc".to_owned()
                        } else {
                            String::new()
                        },
                        from_remote: is_remote_hit,
                        consumed_bytes: 0,
                    }
                })
                .collect(),
        }
    }
}

impl MobileImeSession {
    fn build_remote_next_word_frame(
        &self,
        input_class: InputFieldClass,
        context_epoch: u64,
        generation: u64,
        left_context: &str,
        prev1: &str,
        local_candidates: &[String],
    ) -> Result<Option<Frame>, FfiError> {
        if input_class == InputFieldClass::Password {
            return Ok(None);
        }
        let mode = self
            .mode
            .lock()
            .map(|g| *g)
            .unwrap_or(RunMode::LocalOnly);
        if mode == RunMode::LocalOnly {
            return Ok(None);
        }
        if context_epoch == 0 || generation == 0 || local_candidates.len() < 2 {
            return Ok(None);
        }
        let model_left = ime_script_convert::model_context(left_context);
        let truncated_context = truncate_left_context_tail(
            &model_left,
            MAX_NEXT_WORD_CONTEXT_CHARS,
            MAX_NEXT_WORD_CONTEXT_UTF8_BYTES,
        );
        let model_prev1 = ime_script_convert::model_context(prev1.trim());
        let eff_prev1 = if !model_prev1.is_empty() {
            truncate_left_context_tail(
                &model_prev1,
                MAX_NEXT_WORD_PREV_CHARS,
                MAX_NEXT_WORD_PREV_CHARS * 4,
            )
        } else if let Ok(guard) = self.assets.lock() {
            guard
                .hybrid_lm
                .extract_trailing_words(&truncated_context)
                .1
                .unwrap_or_default()
        } else {
            String::new()
        };
        if truncated_context.is_empty() && eff_prev1.is_empty() {
            return Ok(None);
        }
        let mut seen = HashSet::new();
        let mut req_cands = Vec::new();
        for (orig_idx, text) in local_candidates.iter().enumerate() {
            if req_cands.len() >= MAX_NEXT_WORD_CANDIDATES {
                break;
            }
            let model_text = ime_script_convert::model_context(text);
            let chars = model_text.chars().count();
            if chars == 0 || chars > MAX_NEXT_WORD_CANDIDATE_CHARS || !seen.insert(model_text.clone()) {
                continue;
            }
            let rank = req_cands.len();
            req_cands.push(NextWordCandidatePayload {
                stable_id: (orig_idx as u64) + 1,
                text: model_text,
                base_score: -(rank as f32),
                base_rank: rank as u8,
            });
        }
        if req_cands.len() < 2 {
            return Ok(None);
        }
        loop {
            let payload = NextWordRequestPayload {
                context_epoch,
                pool_revision: generation,
                deadline_ms: MAX_NEXT_WORD_DEADLINE_MS,
                max_candidates: 0, // Pure neural rerank mode.
                flags: 0,
                prev2: String::new(),
                prev1: eff_prev1.clone(),
                left_context: truncated_context.clone(),
                candidates: req_cands.clone(),
            };
            let encoded = payload
                .encode()
                .map_err(|e| FfiError::Engine(e.to_string()))?;
            let frame = Frame::new(
                MessageKind::NextWordRequest,
                encoded,
                1,
                generation,
                1,
                generation,
            )
            .map_err(|e| FfiError::Engine(e.to_string()))?;
            let wire_len = HEADER_BYTES + frame.payload.len();
            if wire_len <= MAX_DATAGRAM_FRAME_BYTES {
                return Ok(Some(frame));
            }
            if req_cands.len() <= 2 {
                return Ok(None);
            }
            req_cands.pop();
        }
    }

    /// Runs the Lua candidate hook and carries each base row's pinyin and consumed byte count through it.
    /// Rows the hook adds (a date for `rq`, say) convert `whole` bytes.
    fn apply_rules_keeping_consumed(
        &self,
        raw_pinyin: &str,
        left_context: &str,
        rows: &[(String, String, usize)],
        whole: usize,
    ) -> Result<Vec<FfiCandidate>, FfiError> {
        let lua_guard = self
            .lua
            .lock()
            .map_err(|_| FfiError::Engine("lua mutex poisoned".to_owned()))?;
        let ctx = LuaInputContext::now(raw_pinyin.to_owned(), left_context.to_owned());
        let input: Vec<LuaCandidate> = rows
            .iter()
            .map(|(text, _, _)| LuaCandidate {
                text: text.clone(),
                annotation: None,
                tag: None,
                pin: false,
            })
            .collect();
        let out = lua_guard
            .apply_on_candidates(&ctx, input)
            .map_err(|e| FfiError::Engine(e.to_string()))?;
        Ok(out
            .into_iter()
            .map(|c| {
                let (pinyin, consumed) = rows
                    .iter()
                    .find(|(text, _, _)| *text == c.text)
                    .map_or((String::new(), whole), |(_, py, consumed)| (py.clone(), *consumed));
                FfiCandidate {
                    // A row that converts the whole input reports 0, so callers need not know the length.
                    consumed_bytes: if consumed >= whole {
                        0
                    } else {
                        u32::try_from(consumed).unwrap_or(0)
                    },
                    text: c.text,
                    pinyin,
                    annotation: c.annotation.unwrap_or_default(),
                    tag: c.tag.unwrap_or_default(),
                    from_remote: false,
                }
            })
            .collect())
    }
}

fn apply_script_display_to_candidates(
    candidates: Vec<FfiCandidate>,
    traditional: bool,
) -> Vec<FfiCandidate> {
    if !traditional {
        return candidates;
    }
    let mut seen = HashSet::with_capacity(candidates.len());
    candidates
        .into_iter()
        .filter_map(|mut c| {
            c.text = ime_script_convert::display(&c.text, true);
            if !c.annotation.is_empty() {
                c.annotation = ime_script_convert::display(&c.annotation, true);
            }
            seen.insert((c.text.clone(), c.consumed_bytes)).then_some(c)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_field_physically_blocks_remote_while_normal_allows_it() {
        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("init session");
        let gen = session.next_generation(10);

        let blocked = session
            .prepare_remote_rank_request(
                InputFieldClass::Password,
                10,
                gen,
                "mi ma".to_owned(),
                String::new(),
                vec!["密码".to_owned(), "米码".to_owned()],
            )
            .expect("password call");
        assert!(blocked.is_none());

        let allowed = session
            .prepare_remote_rank_request(
                InputFieldClass::Normal,
                10,
                gen,
                "ma nong".to_owned(),
                "当".to_owned(),
                vec!["码农".to_owned(), "马农".to_owned()],
            )
            .expect("normal call")
            .expect("payload generated");
        assert!(allowed.starts_with(b"CNIP"));
        assert!(allowed.len() <= 1100);
    }

    #[test]
    fn decode_keeps_separator_and_reports_consumed_bytes() {
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        let decoded = session
            .decode_local("ma'nong".to_owned(), String::new(), 8)
            .expect("decode with separator");
        assert_eq!(decoded.normalized_pinyin, "ma nong");
        let whole = decoded
            .candidates
            .iter()
            .find(|c| c.text == "码农")
            .expect("码农 for ma'nong");
        assert_eq!(whole.consumed_bytes, 0, "a whole-input row reports 0");
        assert_eq!(whole.pinyin, "ma nong");

        // Trailing `'` still runs full decoding & stage-2 ranking rather than dropping out.
        let trailing = session
            .decode_local("ma'nong'".to_owned(), String::new(), 8)
            .expect("decode trailing separator");
        assert_eq!(trailing.normalized_pinyin, "ma nong");
        let trailing_whole = trailing
            .candidates
            .iter()
            .find(|c| c.text == "码农")
            .expect("码农 for ma'nong'");
        assert_eq!(trailing_whole.consumed_bytes, 0);
        assert_eq!(trailing_whole.pinyin, "ma nong");

        // Every partial row converts a proper prefix of the cleaned input.
        let input = "nihaoshi";
        let partial = session
            .decode_local(input.to_owned(), String::new(), 16)
            .expect("decode");
        assert!(!partial.candidates.is_empty());
        for cand in &partial.candidates {
            assert!((cand.consumed_bytes as usize) < input.len(), "{cand:?}");
        }

        // A lone separator is not input.
        let lone = session
            .decode_local("'".to_owned(), String::new(), 8)
            .expect("decode lone separator");
        assert!(lone.normalized_pinyin.is_empty());
    }

    #[test]
    fn load_lexicon_files_attaches_word_transition_model_to_lexicon() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("cnime-ffi-lm-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let lex_path = dir.join("test.lexicon");
        let lm_path = dir.join("test.lm");

        // Unigram weight alone favors 甲乙 (200) over 甲丙 (100), while LM gives a strong transition 甲 -> 丙.
        let lex_bytes = encode(&[
            SourceEntry { term: "甲".into(), pinyin: "jia".into(), weight: 100.0 },
            SourceEntry { term: "乙".into(), pinyin: "yi".into(), weight: 200.0 },
            SourceEntry { term: "丙".into(), pinyin: "yi".into(), weight: 100.0 },
        ])
        .expect("encode lexicon");
        std::fs::write(&lex_path, lex_bytes).expect("write lexicon");

        let lm_bytes = encode_hybrid_lm(HybridLmBuildInput {
            words: vec![
                ("<unk>".into(), 1e-6, 0.9),
                ("<s>".into(), 1e-4, 0.9),
                ("甲".into(), 0.2, 0.5),
                ("乙".into(), 0.2, 0.5),
                ("丙".into(), 0.2, 0.5),
            ],
            chars: vec![
                ('\0', 1e-6, 0.9),
                ('\x01', 1e-4, 0.9),
                ('甲', 0.2, 0.5),
                ('乙', 0.2, 0.5),
                ('丙', 0.2, 0.5),
            ],
            // word/char IDs: 0=<unk>, 1=<s>, 2=甲, 3=乙, 4=丙
            word_bigrams: vec![(2, 4, 0.95, 0.1)],
            word_trigrams: Vec::new(),
            char_bigrams: vec![(2, 4, 0.95, 0.1)],
            char_trigrams: Vec::new(),
        })
        .expect("encode lm");
        std::fs::write(&lm_path, lm_bytes).expect("write lm");

        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        session
            .load_lexicon_files(
                lex_path.to_string_lossy().into_owned(),
                Some(lm_path.to_string_lossy().into_owned()),
            )
            .expect("load_lexicon_files");

        // Check directly via Stage-1 IncrementalDecoder on guard.lexicon so we prove Lexicon has LM attached.
        {
            let guard = session.assets.lock().expect("assets lock");
            let stage1 = IncrementalDecoder::default()
                .resolve(&guard.lexicon, "jiayi", 4, 8)
                .expect("stage1 resolve")
                .expect("some stage1 resolution");
            assert_eq!(stage1.candidates.first().map(|c| c.term.as_str()), Some("甲丙"));
        }

        let decoded = session
            .decode_local("jiayi".to_owned(), String::new(), 4)
            .expect("decode_local");
        assert_eq!(decoded.candidates.first().map(|c| c.text.as_str()), Some("甲丙"));
        assert_eq!(decoded.candidates.first().map(|c| c.pinyin.as_str()), Some("jia yi"));

        drop(session);
        std::fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn device_ram_gating_and_lua_fusion_work() {
        let low = evaluate_device_performance(4096, false);
        assert!(!low.allow_local_neural);
        assert_eq!(low.recommended_mode, RunMode::SmartCollaborative);

        let high = evaluate_device_performance(12288, false);
        assert!(high.allow_local_neural);

        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("session");
        let gen = session.next_generation(5);
        let local = session
            .apply_local_rules("rq".to_owned(), String::new(), vec!["日期".to_owned()])
            .expect("lua");
        assert_eq!(local[0].tag, "lua");

        let fused = session.fuse_remote_candidates(
            vec!["本地".to_owned(), "奔地".to_owned()],
            vec!["PC优选".to_owned(), "本地".to_owned()],
            65,
            5,
            gen,
        );
        assert!(fused.locked_first);
        assert!(fused.used_remote);
        assert_eq!(fused.candidates[0].text, "本地");
        assert_eq!(fused.candidates[1].text, "PC优选");
        assert!(fused.candidates[1].from_remote);
    }

    #[test]
    fn mobile_session_stage1_decode_and_pqc_quic_rerank_work() {
        use ime_ipc_protocol::RankScorePayload;
        use ime_p2p_quic::{P2pServer, PlatformKind, TrustedPeer, sha384_bytes};

        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("session");
        session.set_timezone_offset_minutes(540);
        let decoded = session
            .decode_local("manong".to_owned(), "当".to_owned(), 8)
            .expect("stage-1 decode");
        assert_eq!(decoded.normalized_pinyin, "ma nong");
        assert!(
            decoded.candidates.iter().any(|c| c.text == "码农"),
            "unexpected stage-1 candidates: {:?}",
            decoded.candidates
        );

        let mobile_id = MlDsa87Identity::generate().expect("mobile id");
        let pc_id = MlDsa87Identity::generate().expect("pc id");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let (server, server_addr) = {
            let _g = rt.enter();
            let s = P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![mobile_id.public_key_array()]),
            )
            .expect("bind mock pc");
            let addr = s.local_addr().expect("addr");
            (s, addr)
        };
        let packets_seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let packets_seen_srv = Arc::clone(&packets_seen);
        let server_handle = std::thread::spawn(move || {
            rt.block_on(async move {
                if let Ok(Some(conn)) = server.accept().await {
                    while let Ok(frame) = recv_cnip_datagram(&conn).await {
                        if frame.header.kind == MessageKind::RankRequest {
                            packets_seen_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                            let req = RankRequestPayload::decode(&frame.payload).expect("decode req");
                            // Invert order so last candidate becomes #1 on remote rerank.
                            let scores: Vec<RankScorePayload> = req
                                .candidates
                                .iter()
                                .rev()
                                .enumerate()
                                .map(|(idx, c)| RankScorePayload {
                                    stable_id: c.stable_id,
                                    score: 100.0 - idx as f32,
                                })
                                .collect();
                            let resp_payload = RankResponsePayload {
                                context_epoch: req.context_epoch,
                                pool_revision: req.pool_revision,
                                model_id: "cnime-host-pqc".to_owned(),
                                model_version: "1".to_owned(),
                                inference_us: 350,
                                scores,
                            }
                            .encode()
                            .expect("encode resp");
                            let reply = Frame::new(
                                MessageKind::RankResponse,
                                resp_payload,
                                frame.header.session_nonce,
                                frame.header.request_id,
                                frame.header.context_id,
                                frame.header.generation,
                            )
                            .expect("reply frame");
                            send_cnip_datagram(&conn, &reply).expect("send reply");
                        }
                    }
                }
                server.close();
            });
        });

        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mobile_id);
        blob.trusted_peers.push(TrustedPeer {
            device_id: [0x02; 16],
            device_name: "Test-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: sha384_bytes(pc_id.public_key_bytes()).to_vec(),
            mldsa87_pubkey: pc_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
        });
        session
            .configure_p2p_peer(blob.to_json_bytes().expect("json"), server_addr.to_string())
            .expect("configure p2p");
        assert!(session.has_configured_peer());
        assert!(session.wakeup_peer());

        let epoch = 42_u64;
        let gen = session.next_generation(epoch);
        let cands: Vec<String> = decoded.candidates.iter().map(|c| c.text.clone()).collect();
        let last_cand = cands.last().cloned().expect("non-empty candidates");
        assert!(cands.len() >= 2);

        let fused = session
            .request_remote_rerank(
                InputFieldClass::Normal,
                epoch,
                gen,
                decoded.normalized_pinyin.clone(),
                "当".to_owned(),
                cands.clone(),
                100,
            )
            .expect("remote rerank");
        assert!(fused.used_remote);
        assert_eq!(fused.candidates[0].text, last_cand);
        let after_normal = packets_seen.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(after_normal, 1);

        // Password fields must enforce physical cutoff (0 network packets transmitted).
        let gen_pw = session.next_generation(epoch + 1);
        let pw = session
            .request_remote_rerank(
                InputFieldClass::Password,
                epoch + 1,
                gen_pw,
                decoded.normalized_pinyin,
                String::new(),
                cands.clone(),
                100,
            )
            .expect("password call");
        assert!(!pw.used_remote);
        assert_eq!(
            packets_seen.load(std::sync::atomic::Ordering::SeqCst),
            after_normal,
            "password field sent network packets!"
        );

        session.sleep_p2p();
        drop(session);
        server_handle.join().expect("server thread finish");
    }

    #[test]
    fn user_data_selection_persists_promotes_and_clears() {
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        let before = session
            .decode_local("manong".to_owned(), String::new(), 8)
            .expect("before decode");
        assert_eq!(before.candidates.first().map(|c| c.text.as_str()), Some("码农"));

        for _ in 0..2 {
            assert!(session.record_selection(
                InputFieldClass::Normal,
                "manong".to_owned(),
                "马农".to_owned(),
                "ma nong".to_owned(),
                String::new(),
                Some("码农".to_owned()),
            ));
        }
        assert!(session.has_dirty_user_data());

        let promoted_empty = session
            .decode_local("manong".to_owned(), String::new(), 8)
            .expect("after empty ctx decode");
        assert_eq!(
            promoted_empty.candidates.first().map(|c| c.text.as_str()),
            Some("马农")
        );

        let snap = session.export_user_data_snapshot().expect("export");
        session.mark_user_data_saved(snap.seq);
        assert!(!session.has_dirty_user_data());

        let restored = MobileImeSession::new(RunMode::LocalOnly).expect("restored session");
        restored.load_user_data_bytes(snap.bytes).expect("load");
        let after_restore = restored
            .decode_local("manong".to_owned(), String::new(), 8)
            .expect("restored decode");
        assert_eq!(
            after_restore.candidates.first().map(|c| c.text.as_str()),
            Some("马农")
        );

        // Contextual selection also promotes inside matching left context.
        for _ in 0..2 {
            assert!(restored.record_selection(
                InputFieldClass::Normal,
                "manong".to_owned(),
                "马农".to_owned(),
                "ma nong".to_owned(),
                "我喜欢".to_owned(),
                Some("码农".to_owned()),
            ));
        }
        let after_ctx = restored
            .decode_local("manong".to_owned(), "我喜欢".to_owned(), 8)
            .expect("ctx decode");
        assert_eq!(after_ctx.candidates.first().map(|c| c.text.as_str()), Some("马农"));

        restored.clear_user_data();
        assert!(restored.has_dirty_user_data());
        let after_clear = restored
            .decode_local("manong".to_owned(), String::new(), 8)
            .expect("clear decode");
        assert_eq!(after_clear.candidates.first().map(|c| c.text.as_str()), Some("码农"));
    }

    #[test]
    fn user_data_composed_term_leads_future_decodes() {
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        let before = session
            .decode_local("mashi".to_owned(), String::new(), 16)
            .expect("before mashi");
        assert_ne!(before.candidates.first().map(|c| c.text.as_str()), Some("码试"));

        assert!(session.record_composed_term(
            InputFieldClass::Normal,
            "码试".to_owned(),
            "ma shi".to_owned(),
        ));
        let decoded = session
            .decode_local("mashi".to_owned(), String::new(), 16)
            .expect("decode mashi");
        assert_eq!(decoded.candidates.first().map(|c| c.text.as_str()), Some("码试"));
    }

    #[test]
    fn password_field_never_learns_or_dirties_user_data() {
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        assert!(!session.record_selection(
            InputFieldClass::Password,
            "manong".to_owned(),
            "马农".to_owned(),
            "ma nong".to_owned(),
            String::new(),
            Some("码农".to_owned()),
        ));
        assert!(!session.record_selection(
            InputFieldClass::Password,
            "manong".to_owned(),
            "马农".to_owned(),
            "ma nong".to_owned(),
            "密码".to_owned(),
            Some("码农".to_owned()),
        ));
        assert!(!session.record_composed_term(
            InputFieldClass::Password,
            "码试".to_owned(),
            "ma shi".to_owned(),
        ));
        assert!(!session.has_dirty_user_data());
        let decoded = session
            .decode_local("manong".to_owned(), String::new(), 8)
            .expect("decode");
        assert_eq!(decoded.candidates.first().map(|c| c.text.as_str()), Some("码农"));
        let decoded_mashi = session
            .decode_local("mashi".to_owned(), String::new(), 16)
            .expect("decode mashi");
        assert_ne!(
            decoded_mashi.candidates.first().map(|c| c.text.as_str()),
            Some("码试")
        );
    }

    #[test]
    fn toggling_learning_hides_and_restores_learned_preferences() {
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        for _ in 0..2 {
            assert!(session.record_selection(
                InputFieldClass::Normal,
                "manong".to_owned(),
                "马农".to_owned(),
                "ma nong".to_owned(),
                String::new(),
                Some("码农".to_owned()),
            ));
        }
        assert!(session.record_composed_term(
            InputFieldClass::Normal,
            "码试".to_owned(),
            "ma shi".to_owned(),
        ));

        session.set_learning_enabled(false);
        assert!(!session.is_learning_enabled());
        assert!(!session.record_selection(
            InputFieldClass::Normal,
            "manong".to_owned(),
            "马农".to_owned(),
            "ma nong".to_owned(),
            String::new(),
            None,
        ));
        let disabled_manong = session
            .decode_local("manong".to_owned(), String::new(), 8)
            .expect("disabled manong");
        assert_eq!(disabled_manong.candidates.first().map(|c| c.text.as_str()), Some("码农"));
        let disabled_mashi = session
            .decode_local("mashi".to_owned(), String::new(), 16)
            .expect("disabled mashi");
        assert_ne!(
            disabled_mashi.candidates.first().map(|c| c.text.as_str()),
            Some("码试")
        );

        session.set_learning_enabled(true);
        assert!(session.is_learning_enabled());
        let reenabled_manong = session
            .decode_local("manong".to_owned(), String::new(), 8)
            .expect("reenabled manong");
        assert_eq!(
            reenabled_manong.candidates.first().map(|c| c.text.as_str()),
            Some("马农")
        );
        let reenabled_mashi = session
            .decode_local("mashi".to_owned(), String::new(), 16)
            .expect("reenabled mashi");
        assert_eq!(
            reenabled_mashi.candidates.first().map(|c| c.text.as_str()),
            Some("码试")
        );
    }

    #[test]
    fn decode_qr_luma_reads_padded_stride_pairing_qr() {
        let id = MlDsa87Identity::generate().expect("id");
        let ticket = QrPairingTicket {
            fingerprint_sha384: id.fingerprint_sha384(),
            addr: SocketAddr::from((Ipv4Addr::new(192, 168, 1, 88), 41890)),
            nonce: [0x5A; ime_p2p_quic::PAIRING_NONCE_BYTES],
        };
        let uri = ticket.to_uri();
        let code = qrcode::QrCode::new(uri.as_bytes()).expect("qr");
        let mod_w = code.width();
        let quiet = 4usize;
        let scale = 4usize;
        let w = (mod_w + quiet * 2) * scale;
        let h = w;
        let row_stride = w + 17; // Padded stride just like Camera2 YUV_420_888 planes.
        let mut y_plane = vec![240_u8; row_stride * h];
        for r in 0..mod_w {
            for c in 0..mod_w {
                if code[(c, r)] == qrcode::Color::Dark {
                    let y0 = (r + quiet) * scale;
                    let x0 = (c + quiet) * scale;
                    for dy in 0..scale {
                        for dx in 0..scale {
                            y_plane[(y0 + dy) * row_stride + (x0 + dx)] = 15;
                        }
                    }
                }
            }
        }
        assert_eq!(
            decode_qr_luma(w as u32, h as u32, row_stride as u32, 1, y_plane),
            Some(uri)
        );
        // Out-of-bounds stride must return None safely without panicking.
        assert_eq!(decode_qr_luma(100, 100, 100, 1, vec![0; 50]), None);
    }

    #[test]
    fn mobile_two_phase_qr_pairing_and_peer_management_roundtrip() {
        use ime_p2p_quic::{
            P2pServer, ServerTrustState, compute_pair_ack_proof, sha384_bytes,
            verify_pair_request_proof,
        };

        let mobile_creds = generate_device_credentials().expect("generate mobile creds");
        assert!(list_trusted_peers(mobile_creds.clone()).expect("empty peers").is_empty());

        let pc_id = MlDsa87Identity::generate().expect("pc id");
        let pc_fp = pc_id.fingerprint_sha384();
        let nonce = [0x3C; ime_p2p_quic::PAIRING_NONCE_BYTES];
        let trust_state = Arc::new(Mutex::new(ServerTrustState {
            pinned_pubkeys: Vec::new(),
            active_pairing: Some(ime_p2p_quic::PairingWindow {
                nonce,
                expires_at: Instant::now() + Duration::from_secs(60),
                active_quarantined: 0,
            }),
        }));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let (server, server_addr) = {
            let _g = rt.enter();
            let s = P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::DynamicServer(Arc::clone(&trust_state)),
            )
            .expect("bind");
            let addr = s.local_addr().expect("addr");
            (s, addr)
        };

        let uri = QrPairingTicket {
            fingerprint_sha384: pc_fp,
            addr: server_addr,
            nonce,
        }
        .to_uri();

        let trust_srv = Arc::clone(&trust_state);
        let server_sas_holder = Arc::new(Mutex::new(String::new()));
        let server_sas_srv = Arc::clone(&server_sas_holder);
        let srv_handle = std::thread::spawn(move || {
            rt.block_on(async move {
                let peer = server.accept_classified().await.unwrap().unwrap();
                let ime_p2p_quic::PeerAuth::Quarantined { nonce, permit } = peer.auth else {
                    panic!("expected quarantined");
                };
                let (mut send, mut recv) = peer.conn.accept_bi().await.unwrap();
                let env = read_envelope_frame(&mut recv, MAX_PAIRING_ENVELOPE_BYTES)
                    .await
                    .unwrap();
                let req: PairRequestV2 = serde_json::from_str(&env.body).unwrap();
                assert_eq!(req.device_name, "SH-51C");

                let ekm = export_pairing_ekm(&peer.conn, &nonce).unwrap();
                let mob_fp = sha384_bytes(&peer.peer_pubkey);
                let proof = decode_proof_b64(&req.proof_b64).unwrap();
                verify_pair_request_proof(&nonce, &ekm, &mob_fp, &pc_fp, &proof).unwrap();
                *server_sas_srv.lock().unwrap() =
                    format_sas_grouped(&derive_sas_code(&ekm, &pc_fp, &mob_fp));

                {
                    let mut g = trust_srv.lock().unwrap();
                    g.pinned_pubkeys.push(peer.peer_pubkey);
                    g.active_pairing = None;
                }
                drop(permit);

                let ack_proof = compute_pair_ack_proof(&nonce, &ekm, &pc_fp, &mob_fp);
                let ack = PairAckV2 {
                    accepted: true,
                    pc_device_id_hex: "bc".repeat(16),
                    pc_device_name: "Home-Win11".to_owned(),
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
                let _ = peer.conn.closed().await;
                server.close();
            });
        });

        let pending = connect_pairing_qr(uri, mobile_creds, " SH-51C\x07 ".to_owned())
            .expect("connect pairing");
        assert_eq!(pending.peer_addr(), server_addr.to_string());
        let outcome = pending.await_confirmation(5_000).expect("await confirm");
        assert_eq!(outcome.peer_device_name, "Home-Win11");
        srv_handle.join().expect("server thread finish");
        assert_eq!(pending.sas_code(), *server_sas_holder.lock().unwrap());

        let peers = list_trusted_peers(outcome.updated_credentials_json.clone()).expect("list peers");
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].device_name, "Home-Win11");
        assert_eq!(peers[0].platform, "Windows");

        let tag_now = ime_p2p_quic::compute_mdns_tag16(
            &pc_id.public_key_array(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        );
        assert_eq!(
            match_mdns_peer_tag(outcome.updated_credentials_json.clone(), tag_now),
            Some("bc".repeat(16))
        );

        let cleared = remove_trusted_peer(
            outcome.updated_credentials_json,
            peers[0].device_id_hex.clone(),
        )
        .expect("remove peer");
        assert!(list_trusted_peers(cleared).expect("list after remove").is_empty());
    }

    #[test]
    fn t9_decode_sidebar_locking_bijection_learning_and_p2p_rerank_work() {
        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("session");

        // 1) "64426" -> 你好, "626664" -> 码农
        let res_nihao = session
            .decode_t9(Vec::new(), "64426".to_owned(), String::new(), 16)
            .expect("decode 64426");
        assert_eq!(res_nihao.normalized_pinyin, "ni hao");
        assert_eq!(res_nihao.pinyin_display, "ni'hao");
        let whole_nihao = res_nihao
            .candidates
            .iter()
            .find(|c| c.text == "你好")
            .expect("你好 in 64426");
        assert_eq!(whole_nihao.consumed_bytes, 0);
        // Partial leading single char 你 consumes 2 digits ("64").
        let partial_ni = res_nihao
            .candidates
            .iter()
            .find(|c| c.text == "你")
            .expect("partial 你 in 64426");
        assert_eq!(partial_ni.consumed_bytes, 2);
        assert!(
            res_nihao.sidebar.iter().any(|s| s.syllable == "ni" && s.consumed_digits == 2),
            "sidebar={:?}",
            res_nihao.sidebar
        );

        let res_manong = session
            .decode_t9(Vec::new(), "626664".to_owned(), String::new(), 16)
            .expect("decode 626664");
        assert_eq!(res_manong.candidates[0].text, "码农");
        assert_eq!(res_manong.normalized_pinyin, "ma nong");

        // 2) Sidebar locking ["mi"] + "62" -> 密码 / 米码, with exact bijection consumed_bytes=1 for 密.
        let res_locked = session
            .decode_t9(vec!["mi".to_owned()], "62".to_owned(), String::new(), 16)
            .expect("decode locked mi + 62");
        assert_eq!(res_locked.normalized_pinyin, "mi ma");
        let mima = res_locked
            .candidates
            .iter()
            .find(|c| c.text == "密码")
            .expect("密码");
        assert_eq!(mima.consumed_bytes, 0);
        let mi_partial = res_locked
            .candidates
            .iter()
            .find(|c| c.text == "密")
            .expect("partial 密");
        assert_eq!(mi_partial.consumed_bytes, 1, "L=1 locked syllable bijection");

        // 3) Learning selection on T9 ("米码") carries over to 26-key decode_local!
        for _ in 0..3 {
            assert!(session.record_selection(
                InputFieldClass::Normal,
                "mi'ma".to_owned(),
                "米码".to_owned(),
                "mi ma".to_owned(),
                String::new(),
                Some("密码".to_owned()),
            ));
        }
        let after_t9 = session
            .decode_t9(Vec::new(), "6462".to_owned(), String::new(), 8)
            .expect("t9 after learning");
        assert_eq!(after_t9.candidates[0].text, "米码");
        let after_26 = session
            .decode_local("mima".to_owned(), String::new(), 8)
            .expect("26k after t9 learning");
        assert_eq!(after_26.candidates[0].text, "米码");

        // 4) P2P RankRequest works unchanged with T9 normalized_pinyin & candidates.
        let gen = session.next_generation(42);
        let req_frame = session
            .prepare_remote_rank_request(
                InputFieldClass::Normal,
                42,
                gen,
                res_manong.normalized_pinyin.clone(),
                "当".to_owned(),
                res_manong
                    .candidates
                    .iter()
                    .filter(|c| c.consumed_bytes == 0)
                    .map(|c| c.text.clone())
                    .collect(),
            )
            .expect("prepare remote rank");
        assert!(req_frame.is_some());
    }

    #[test]
    fn hub_credentials_flags_and_unlink_roundtrip() {
        let creds = generate_device_credentials().expect("creds");
        assert!(!is_hub_account_linked(creds.clone()));
        let mut blob = DeviceCredentialsBlob::from_json_bytes(&creds).expect("parse");
        blob.device_token = Some([0x24; DEVICE_TOKEN_BYTES]);
        let linked_bytes = blob.to_json_bytes().expect("linked bytes");
        assert!(is_hub_account_linked(linked_bytes.clone()));
        let unlinked_bytes = unlink_hub_account(linked_bytes).expect("unlink");
        assert!(!is_hub_account_linked(unlinked_bytes));
    }

    #[test]
    fn crdt_user_data_sync_lua_review_and_cooldown_reset_work_end_to_end() {
        use ime_p2p_quic::P2pServer;

        let mobile_creds = generate_device_credentials().expect("mobile creds");
        let mut mobile_blob = DeviceCredentialsBlob::from_json_bytes(&mobile_creds).expect("blob");
        let pc_id = MlDsa87Identity::generate().expect("pc id");
        let pc_device_id = generate_device_id().expect("pc dev id");
        mobile_blob.trusted_peers.push(TrustedPeer {
            device_id: pc_device_id,
            device_name: "Sync-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: sha384_bytes(pc_id.public_key_bytes()).to_vec(),
            mldsa87_pubkey: pc_id.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
        });
        let configured_creds = mobile_blob.to_json_bytes().expect("configured creds");

        // Pre-seed PC UserData with 5 selections of "马农" on node_pc.
        let pc_node = ime_user_data::derive_node_id(&pc_device_id);
        let mut pc_ud_init = UserData::default();
        pc_ud_init.set_node_id(pc_node);
        let bucket = current_learning_time_bucket();
        let cand_id = stable_candidate_id("马农", "ma nong");
        for _ in 0..5 {
            pc_ud_init.record_candidate_selection(cand_id, bucket, false);
            pc_ud_init.record_candidate_choice(cand_id, false, bucket, false);
        }
        let pc_ud = Arc::new(Mutex::new(pc_ud_init));

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("rt");
        let (server, server_addr) = {
            let _g = rt.enter();
            let s = P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &pc_id,
                TrustPolicy::PinnedPubkeys(vec![
                    MlDsa87Identity::from_seed(mobile_blob.mldsa87_seed)
                        .expect("id")
                        .public_key_array(),
                ]),
            )
            .expect("bind");
            let addr = s.local_addr().expect("addr");
            (s, addr)
        };

        let pc_ud_srv = Arc::clone(&pc_ud);
        let srv_handle = std::thread::spawn(move || {
            rt.block_on(async move {
                let Ok(Some(conn)) = server.accept().await else {
                    panic!("accept failed");
                };
                // Wait for three streaming CRDT sync streams (answering probe.ping.v1 along the way)
                // and then push a Lua proposal from PC -> phone.
                let mut sync_rounds = 0_usize;
                while sync_rounds < 3 {
                    let Ok((mut send, mut recv)) = conn.accept_bi().await else {
                        break;
                    };
                    let mut incoming: Vec<Vec<u8>> = Vec::new();
                    let mut since_bucket = 0_u32;
                    let mut is_probe = false;
                    loop {
                        let Ok(env) = read_envelope_frame(&mut recv, MAX_SYNC_ENVELOPE_BYTES).await
                        else {
                            break;
                        };
                        if env.kind == ime_p2p_quic::PROBE_PING_KIND {
                            is_probe = true;
                            let ping: ime_p2p_quic::ProbePingV1 =
                                serde_json::from_str(&env.body).unwrap();
                            let pong = ime_p2p_quic::ProbePongV1 {
                                client_ts_us: ping.client_ts_us,
                                device_name: "Sync-PC".to_owned(),
                                infer_benchmark_ms: 4,
                                on_ac_power: true,
                                has_neural: true,
                                clipboard_sync_enabled: false,
                            };
                            let _ = write_envelope_frame_with_limit(
                                &mut send,
                                &SyncEnvelope {
                                    kind: ime_p2p_quic::PROBE_PONG_KIND.to_owned(),
                                    revision: 1,
                                    body: serde_json::to_string(&pong).unwrap(),
                                },
                                ime_p2p_quic::MAX_PROBE_ENVELOPE_BYTES,
                            )
                            .await;
                            let _ = send.finish();
                            break;
                        } else if env.kind == "sync.userdata.chunk.v2" {
                            let item: UserDataSyncChunkV2 =
                                serde_json::from_str(&env.body).unwrap();
                            since_bucket = item.since_bucket;
                            incoming.push(BASE64_STD.decode(item.chunk_b64).unwrap());
                        } else if env.kind == "sync.userdata.done.v2" {
                            let done: UserDataSyncDoneV2 = serde_json::from_str(&env.body).unwrap();
                            assert_eq!(incoming.len(), done.chunk_count as usize);
                            since_bucket = done.since_bucket;
                            break;
                        }
                    }
                    if is_probe {
                        continue;
                    }
                    sync_rounds += 1;
                    let (changed, outgoing) = {
                        let mut g = pc_ud_srv.lock().unwrap();
                        let ch = g.apply_sync_chunks(&incoming).unwrap();
                        let out = g
                            .export_sync_chunks(since_bucket, SYNC_EXPORT_CHUNK_BYTES)
                            .unwrap();
                        (ch, out)
                    };
                    let out_count = outgoing.len() as u32;
                    for chunk in outgoing {
                        write_envelope_frame_with_limit(
                            &mut send,
                            &SyncEnvelope {
                                kind: "sync.userdata.ack_chunk.v2".to_owned(),
                                revision: 2,
                                body: serde_json::to_string(&UserDataSyncAckChunkV2 {
                                    chunk_b64: BASE64_STD.encode(chunk),
                                })
                                .unwrap(),
                            },
                            MAX_SYNC_ENVELOPE_BYTES,
                        )
                        .await
                        .unwrap();
                    }
                    write_envelope_frame_with_limit(
                        &mut send,
                        &SyncEnvelope {
                            kind: "sync.userdata.ack_done.v2".to_owned(),
                            revision: 2,
                            body: serde_json::to_string(&UserDataSyncAckDoneV2 {
                                changed,
                                chunk_count: out_count,
                            })
                            .unwrap(),
                        },
                        MAX_SYNC_ENVELOPE_BYTES,
                    )
                    .await
                    .unwrap();
                    send.finish().unwrap();
                }
                // Propose a Lua script back to mobile; phone must stage it without auto-applying.
                let (mut lsend, mut lrecv) = conn.open_bi().await.unwrap();
                write_envelope_frame(
                    &mut lsend,
                    &SyncEnvelope {
                        kind: "sync.lua.propose.v1".to_owned(),
                        revision: 1,
                        body: serde_json::to_string(&LuaProposeReq {
                            from_device_name: "Sync-PC".to_owned(),
                            script: "return candidates".to_owned(),
                        })
                        .unwrap(),
                    },
                )
                .await
                .unwrap();
                lsend.finish().unwrap();
                let lresp = read_envelope_frame(&mut lrecv, MAX_SYNC_ENVELOPE_BYTES)
                    .await
                    .unwrap();
                assert_eq!(lresp.kind, "sync.lua.queued.v1");
                tokio::time::sleep(Duration::from_millis(80)).await;
                server.close();
            });
        });

        let session = MobileImeSession::new(RunMode::SmartCollaborative).expect("session");
        // Verify cooldown triggers on dead address and notify_network_changed resets it immediately.
        session
            .configure_p2p_peer(configured_creds.clone(), "127.0.0.1:1".to_owned())
            .expect("configure dead");
        assert!(!session.wakeup_peer());
        assert!(!session.wakeup_peer()); // blocked by cooldown
        session.notify_network_changed();
        session.update_peer_addr(server_addr.to_string()).expect("update addr");

        // Record 5 phone selections of "马农" on node_phone.
        for _ in 0..5 {
            assert!(session.record_selection(
                InputFieldClass::Normal,
                "manong".to_owned(),
                "马农".to_owned(),
                "ma nong".to_owned(),
                String::new(),
                None,
            ));
        }

        // Sync #1: 5 (phone) + 5 (PC) -> 10 on both sides!
        assert!(session.sync_user_data_now().expect("sync #1"));
        assert_eq!(
            pc_ud.lock().unwrap().candidate_choice_count(cand_id, false, bucket, false),
            10.0
        );
        assert_eq!(
            session
                .user_data
                .read()
                .unwrap()
                .data
                .candidate_choice_count(cand_id, false, bucket, false),
            10.0
        );

        // Sync #2 (idempotent): still 10 on both sides.
        let _ = session.sync_user_data_now().expect("sync #2");
        assert_eq!(
            pc_ud.lock().unwrap().candidate_choice_count(cand_id, false, bucket, false),
            10.0
        );
        assert_eq!(
            session
                .user_data
                .read()
                .unwrap()
                .data
                .candidate_choice_count(cand_id, false, bucket, false),
            10.0
        );

        // Clear on phone increments clear_epoch and propagates wipe on Sync #3.
        session.clear_user_data();
        assert!(session.sync_user_data_now().expect("sync #3 after clear"));
        assert_eq!(pc_ud.lock().unwrap().learned_candidate_count(), 0);
        assert_eq!(
            pc_ud.lock().unwrap().candidate_choice_count(cand_id, false, bucket, false),
            0.0
        );

        // Wait briefly for server's Lua proposal to arrive on listener_task, then verify non-silent review & TOCTOU hash pinning.
        std::thread::sleep(Duration::from_millis(80));
        let pending = session.peek_pending_lua_proposal().expect("pending lua");
        assert_eq!(pending.from_device_name, "Sync-PC");
        assert_eq!(pending.script, "return candidates");
        // Mismatched SHA-384 must NOT accept or drop the proposal!
        assert!(session.respond_pending_lua_proposal(true, "00".repeat(48)).is_none());
        assert!(session.peek_pending_lua_proposal().is_some());
        assert_eq!(
            session
                .respond_pending_lua_proposal(true, pending.sha384_hex)
                .as_deref(),
            Some("return candidates")
        );
        assert!(session.peek_pending_lua_proposal().is_none());

        // Verify prepare_remote_rank_request preserves original indices when skipping >8-char items
        // and tail-truncates >64-char left_context without overflowing datagram cap.
        let long_ctx = "中".repeat(120);
        let mixed_cands = vec![
            "这是一个超过八个字的长候选词".to_owned(),
            "你好".to_owned(),
            "泥嚎".to_owned(),
        ];
        let req_bytes = session
            .prepare_remote_rank_request(
                InputFieldClass::Normal,
                1,
                2,
                "ni hao".to_owned(),
                long_ctx,
                mixed_cands.clone(),
            )
            .expect("prepare mixed")
            .expect("some frame");
        assert!(req_bytes.len() <= MAX_DATAGRAM_FRAME_BYTES);
        let decoded_req = RankRequestPayload::decode(&req_bytes[HEADER_BYTES..]).unwrap();
        assert_eq!(decoded_req.left_context.chars().count(), MAX_RANK_CONTEXT_CHARS);
        assert_eq!(decoded_req.candidates[0].stable_id, 2); // index 1 + 1 ("你好")
        assert_eq!(decoded_req.candidates[1].stable_id, 3); // index 2 + 1 ("泥嚎")

        session.sleep_p2p();
        drop(session);
        srv_handle.join().expect("server thread");
    }

    #[test]
    fn concurrent_multi_pc_election_picks_best_ac_neural_desktop_and_closes_losers() {
        use ime_p2p_quic::{
            MAX_PROBE_ENVELOPE_BYTES, PROBE_PING_KIND, PROBE_PONG_KIND, P2pServer, ProbePingV1,
            ProbePongV1,
        };

        let mobile_id = MlDsa87Identity::generate().unwrap();
        let laptop_id = MlDsa87Identity::generate().unwrap();
        let desktop_id = MlDsa87Identity::generate().unwrap();
        let slow_wan_id = MlDsa87Identity::generate().unwrap();
        let mobile_pk = mobile_id.public_key_array();

        let (addr_tx, addr_rx) = std::sync::mpsc::channel();
        let loser_closed = Arc::new(AtomicBool::new(false));
        let loser_closed_srv = Arc::clone(&loser_closed);

        let laptop_seed = *laptop_id.seed();
        let desktop_seed = *desktop_id.seed();
        let slow_seed = *slow_wan_id.seed();

        let srv_handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let id_l = MlDsa87Identity::from_seed(laptop_seed).unwrap();
                let id_d = MlDsa87Identity::from_seed(desktop_seed).unwrap();
                let id_s = MlDsa87Identity::from_seed(slow_seed).unwrap();

                let s_laptop = P2pServer::bind(
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                    &id_l,
                    TrustPolicy::PinnedPubkeys(vec![mobile_pk]),
                )
                .unwrap();
                let s_desktop = P2pServer::bind(
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                    &id_d,
                    TrustPolicy::PinnedPubkeys(vec![mobile_pk]),
                )
                .unwrap();
                let s_slow = P2pServer::bind(
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                    &id_s,
                    TrustPolicy::PinnedPubkeys(vec![mobile_pk]),
                )
                .unwrap();

                let addrs = (
                    s_laptop.local_addr().unwrap(),
                    s_desktop.local_addr().unwrap(),
                    s_slow.local_addr().unwrap(),
                );
                addr_tx.send(addrs).unwrap();

                async fn serve_probe(
                    server: P2pServer,
                    name: &'static str,
                    delay_ms: u64,
                    infer_ms: u32,
                    on_ac: bool,
                    has_neural: bool,
                    watch_close: Option<Arc<AtomicBool>>,
                ) {
                    if let Ok(Ok(Some(conn))) =
                        tokio::time::timeout(Duration::from_secs(5), server.accept()).await
                    {
                        if let Ok(Ok((mut send, mut recv))) =
                            tokio::time::timeout(Duration::from_secs(3), conn.accept_bi()).await
                        {
                            if let Ok(env) =
                                read_envelope_frame(&mut recv, MAX_PROBE_ENVELOPE_BYTES).await
                            {
                                if env.kind == PROBE_PING_KIND {
                                    if delay_ms > 0 {
                                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                                    }
                                    let ping: ProbePingV1 =
                                        serde_json::from_str(&env.body).unwrap();
                                    let pong = ProbePongV1 {
                                        client_ts_us: ping.client_ts_us,
                                        device_name: name.to_owned(),
                                        infer_benchmark_ms: infer_ms,
                                        on_ac_power: on_ac,
                                        has_neural,
                                        clipboard_sync_enabled: false,
                                    };
                                    let reply = SyncEnvelope {
                                        kind: PROBE_PONG_KIND.to_owned(),
                                        revision: 1,
                                        body: serde_json::to_string(&pong).unwrap(),
                                    };
                                    let _ = write_envelope_frame_with_limit(
                                        &mut send,
                                        &reply,
                                        MAX_PROBE_ENVELOPE_BYTES,
                                    )
                                    .await;
                                    let _ = send.finish();
                                }
                            }
                        }
                        if let Some(flag) = watch_close {
                            let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed())
                                .await;
                            if conn.close_reason().is_some() {
                                flag.store(true, Ordering::Release);
                            }
                        } else {
                            tokio::time::sleep(Duration::from_millis(250)).await;
                        }
                    }
                    server.close();
                }

                // Battery laptop answers immediately (0ms delay, 28ms infer + 15ms battery = 43ms > 20ms,
                // so it cannot short-circuit and opens the 150ms grace window). AC desktop answers ~10ms
                // later (~10-20ms RTT under Windows timer granularity + 2ms infer << 43ms) and strictly wins!
                // Slow WAN PC is 90ms + no neural.
                tokio::join!(
                    serve_probe(
                        s_laptop,
                        "Battery-Laptop",
                        0,
                        28,
                        false,
                        true,
                        Some(loser_closed_srv)
                    ),
                    serve_probe(s_desktop, "AC-Desktop", 10, 2, true, true, None),
                    serve_probe(s_slow, "Slow-WAN", 90, 20, true, false, None),
                );
            });
        });

        let (laptop_addr, desktop_addr, slow_addr) = addr_rx.recv().unwrap();
        let make_trusted = |id: &MlDsa87Identity, byte: u8, name: &str| TrustedPeer {
            device_id: [byte; 16],
            device_name: name.to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            mldsa87_pubkey: id.public_key_bytes().to_vec(),
            pubkey_sha384: id.fingerprint_sha384().to_vec(),
            mdns_secret: None,
            hub_only: false,
        };
        let blob = DeviceCredentialsBlob {
            version: 1,
            device_id: [0x99; 16],
            mldsa87_seed: *mobile_id.seed(),
            hub_base_url: DEFAULT_HUB_BASE_URL.to_owned(),
            device_token: None,
            mdns_secret: None,
            revoked_peer_ids: Vec::new(),
            revoked_pubkey_sha384: Vec::new(),
            trusted_peers: vec![
                make_trusted(&laptop_id, 0x11, "Battery-Laptop"),
                make_trusted(&desktop_id, 0x22, "AC-Desktop"),
                make_trusted(&slow_wan_id, 0x33, "Slow-WAN"),
            ],
        };

        let session = MobileImeSession::new(RunMode::PcGeek).expect("session");
        // Primary LAN addr is the battery laptop; add desktop & slow WAN as extra candidates.
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), laptop_addr.to_string())
            .expect("configure multi peers");
        session.add_lan_peer_candidates(vec![desktop_addr.to_string(), slow_addr.to_string()]);

        assert!(session.wakeup_peer(), "election should connect");
        let active = session.active_peer_info().expect("active peer info");
        // Battery laptop has effective_ms >= 0 + 6 + 15 = 21 (cannot short-circuit <= 20ms,
        // triggers 150ms grace window); AC desktop has ~35 + 4 = 39 vs laptop? Wait:
        // let's check both possibilities: laptop was 0ms + 6 + 15 = 21ms, desktop was 35ms + 4 = 39ms!
        // Make desktop faster overall (delay 8ms -> 8 + 4 = 12ms < laptop 21ms) so AC Desktop strictly wins!
        assert_eq!(active.device_name, "AC-Desktop");
        assert!(active.on_ac_power);
        assert!(active.has_neural);
        assert_eq!(active.channel, "LAN");

        std::thread::sleep(Duration::from_millis(80));
        session.sleep_p2p();
        drop(session);
        srv_handle.join().expect("server thread");
        assert!(
            loser_closed.load(Ordering::Acquire),
            "unselected battery laptop connection must be closed promptly"
        );
    }

    #[test]
    fn local_next_word_prediction_personal_bigram_and_password_cutoff() {
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        // Password field must never learn or predict.
        assert!(!session.record_next_word_pair(
            InputFieldClass::Password,
            "码农".to_owned(),
            "输入法".to_owned(),
        ));
        assert!(
            session
                .predict_next_words_local(
                    InputFieldClass::Password,
                    "码农".to_owned(),
                    String::new(),
                    "码农".to_owned(),
                    8,
                )
                .is_empty()
        );

        // Normal field records personal bigram and recalls it immediately.
        assert!(session.record_next_word_pair(
            InputFieldClass::Normal,
            "码农".to_owned(),
            "输入法".to_owned(),
        ));
        assert!(session.has_dirty_user_data());
        let preds = session.predict_next_words_local(
            InputFieldClass::Normal,
            "码农".to_owned(),
            String::new(),
            "码农".to_owned(),
            8,
        );
        assert!(
            preds
                .iter()
                .any(|c| c.text == "输入法" && c.from_personal && !c.from_pc),
            "personal bigram should appear in local next-word predictions: {preds:?}"
        );
        // RMM fallback when prev1 is empty still finds "码农" from left_context.
        let rmm_preds = session.predict_next_words_local(
            InputFieldClass::Normal,
            "当码农".to_owned(),
            String::new(),
            String::new(),
            8,
        );
        assert!(
            rmm_preds.iter().any(|c| c.text == "输入法"),
            "RMM extraction should recover trailing word from left_context: {rmm_preds:?}"
        );
    }

    #[test]
    fn remote_next_word_rerank_over_pqc_quic_fuses_and_blocks_password() {
        use ime_ipc_protocol::{NEXT_WORD_RESULT_FLAG_NEURAL, NextWordResultEntryPayload};
        use ime_p2p_quic::{
            MAX_PROBE_ENVELOPE_BYTES, P2pServer, PROBE_PING_KIND, PROBE_PONG_KIND, ProbePingV1,
            ProbePongV1,
        };

        let mobile_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mobile_pk: [u8; MLDSA87_PUBKEY_BYTES] =
            mobile_id.public_key_bytes().try_into().unwrap();
        let pc_seed = *pc_id.seed();

        let (addr_tx, addr_rx) = std::sync::mpsc::channel();
        let received_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let received_srv = Arc::clone(&received_count);

        let srv_handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let id = MlDsa87Identity::from_seed(pc_seed).unwrap();
                let server = P2pServer::bind(
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                    &id,
                    TrustPolicy::PinnedPubkeys(vec![mobile_pk]),
                )
                .unwrap();
                addr_tx.send(server.local_addr().unwrap()).unwrap();

                if let Ok(Ok(Some(conn))) =
                    tokio::time::timeout(Duration::from_secs(5), server.accept()).await
                {
                    let bi_conn = conn.clone();
                    let bi_task = tokio::spawn(async move {
                        if let Ok((mut send, mut recv)) = bi_conn.accept_bi().await {
                            if let Ok(env) =
                                read_envelope_frame(&mut recv, MAX_PROBE_ENVELOPE_BYTES).await
                            {
                                if env.kind == PROBE_PING_KIND {
                                    let ping: ProbePingV1 =
                                        serde_json::from_str(&env.body).unwrap();
                                    let pong = ProbePongV1 {
                                        client_ts_us: ping.client_ts_us,
                                        device_name: "NextWord-PC".to_owned(),
                                        infer_benchmark_ms: 3,
                                        on_ac_power: true,
                                        has_neural: true,
                                        clipboard_sync_enabled: false,
                                    };
                                    let reply = SyncEnvelope {
                                        kind: PROBE_PONG_KIND.to_owned(),
                                        revision: 1,
                                        body: serde_json::to_string(&pong).unwrap(),
                                    };
                                    let _ = write_envelope_frame_with_limit(
                                        &mut send,
                                        &reply,
                                        MAX_PROBE_ENVELOPE_BYTES,
                                    )
                                    .await;
                                    let _ = send.finish();
                                }
                            }
                        }
                    });
                    if let Ok(Ok(frame)) =
                        tokio::time::timeout(Duration::from_secs(3), recv_cnip_datagram(&conn))
                            .await
                    {
                        assert_eq!(frame.header.kind, MessageKind::NextWordRequest);
                        let req = NextWordRequestPayload::decode(&frame.payload).unwrap();
                        assert_eq!(req.max_candidates, 0);
                        assert_eq!(req.prev1, "今天");
                        received_srv.fetch_add(1, Ordering::AcqRel);
                        // Promote candidate #2 ("天气") above #1 ("我们").
                        let entries = req
                            .candidates
                            .iter()
                            .map(|c| NextWordResultEntryPayload {
                                stable_id: c.stable_id,
                                text: String::new(),
                                score: if c.text == "天气" { 9.0 } else { -1.0 },
                                flags: NEXT_WORD_RESULT_FLAG_NEURAL,
                                subtitle: None,
                            })
                            .collect();
                        let resp = NextWordResponsePayload {
                            context_epoch: req.context_epoch,
                            pool_revision: req.pool_revision,
                            inference_us: 1200,
                            entries,
                        };
                        let reply = Frame::new(
                            MessageKind::NextWordResponse,
                            resp.encode().unwrap(),
                            frame.header.session_nonce,
                            frame.header.request_id,
                            frame.header.context_id,
                            frame.header.generation,
                        )
                        .unwrap();
                        send_cnip_datagram(&conn, &reply).unwrap();
                    }
                    let _ = bi_task.await;
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
                server.close();
            });
        });

        let pc_addr = addr_rx.recv().unwrap();
        let blob = DeviceCredentialsBlob {
            version: 1,
            device_id: [0x55; 16],
            mldsa87_seed: *mobile_id.seed(),
            hub_base_url: DEFAULT_HUB_BASE_URL.to_owned(),
            device_token: None,
            mdns_secret: None,
            revoked_peer_ids: Vec::new(),
            revoked_pubkey_sha384: Vec::new(),
            trusted_peers: vec![TrustedPeer {
                device_id: [0x66; 16],
                device_name: "NextWord-PC".to_owned(),
                platform: PlatformKind::Windows,
                can_serve_compute: true,
                mldsa87_pubkey: pc_id.public_key_bytes().to_vec(),
                pubkey_sha384: pc_id.fingerprint_sha384().to_vec(),
                mdns_secret: None,
                hub_only: false,
            }],
        };

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), pc_addr.to_string())
            .unwrap();
        assert!(session.wakeup_peer());

        // Password field must send ZERO datagrams.
        let gen1 = session.next_generation(1);
        let pwd_res = session
            .request_remote_next_word_rerank(
                InputFieldClass::Password,
                1,
                gen1,
                "今天".to_owned(),
                "今天".to_owned(),
                vec!["我们".to_owned(), "天气".to_owned()],
                120,
            )
            .unwrap();
        assert!(!pwd_res.used_remote);
        assert_eq!(received_count.load(Ordering::Acquire), 0);

        // Normal field sends NextWordRequest and promotes "天气" with `from_remote == true`.
        let gen2 = session.next_generation(1);
        let normal_res = session
            .request_remote_next_word_rerank(
                InputFieldClass::Normal,
                1,
                gen2,
                "今天".to_owned(),
                "今天".to_owned(),
                vec!["我们".to_owned(), "天气".to_owned()],
                120,
            )
            .unwrap();
        assert!(normal_res.used_remote);
        assert_eq!(received_count.load(Ordering::Acquire), 1);
        assert!(
            normal_res
                .candidates
                .iter()
                .any(|c| c.text == "天气" && c.from_remote)
        );

        session.sleep_p2p();
        drop(session);
        srv_handle.join().unwrap();
    }

    #[test]
    fn mobile_clipboard_sync_push_receive_pull_and_password_cutoff() {
        use ime_p2p_quic::{
            CLIPBOARD_EMPTY_KIND, P2pServer, PROBE_PING_KIND, PROBE_PONG_KIND, ProbePingV1,
            ProbePongV1,
        };

        let mobile_id = MlDsa87Identity::generate().unwrap();
        let pc_id = MlDsa87Identity::generate().unwrap();
        let mobile_pk: [u8; MLDSA87_PUBKEY_BYTES] =
            mobile_id.public_key_bytes().try_into().unwrap();
        let pc_seed = *pc_id.seed();

        let (addr_tx, addr_rx) = std::sync::mpsc::channel();
        let received_from_mobile = Arc::new(Mutex::new(Vec::<String>::new()));
        let recv_srv = Arc::clone(&received_from_mobile);
        let push_ack_kinds = Arc::new(Mutex::new(Vec::<String>::new()));
        let ack_srv = Arc::clone(&push_ack_kinds);

        let srv_handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let id = MlDsa87Identity::from_seed(pc_seed).unwrap();
                let server = P2pServer::bind(
                    SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                    &id,
                    TrustPolicy::PinnedPubkeys(vec![mobile_pk]),
                )
                .unwrap();
                addr_tx.send(server.local_addr().unwrap()).unwrap();

                if let Ok(Ok(Some(conn))) =
                    tokio::time::timeout(Duration::from_secs(5), server.accept()).await
                {
                    let pc_item = ClipboardSyncItemV1::new(
                        "pc-live-1".to_owned(),
                        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_owned(),
                        "Win11-Workstation".to_owned(),
                        1_765_091_234_567,
                        "电脑端推送文本".to_owned(),
                    )
                    .unwrap();
                    let pc_item_latest = pc_item.clone();
                    let conn_push = conn.clone();

                    // Accept probe + push + latest from mobile.
                    for _ in 0..3 {
                        let Ok(Ok((mut send, mut recv))) =
                            tokio::time::timeout(Duration::from_secs(3), conn.accept_bi()).await
                        else {
                            break;
                        };
                        let Ok(env) = read_envelope_frame(&mut recv, MAX_CLIPBOARD_ENVELOPE_BYTES)
                            .await
                        else {
                            continue;
                        };
                        match env.kind.as_str() {
                            PROBE_PING_KIND => {
                                let ping: ProbePingV1 = serde_json::from_str(&env.body).unwrap();
                                let pong = ProbePongV1 {
                                    client_ts_us: ping.client_ts_us,
                                    device_name: "Win11-Workstation".to_owned(),
                                    infer_benchmark_ms: 4,
                                    on_ac_power: true,
                                    has_neural: true,
                                    clipboard_sync_enabled: true,
                                };
                                let reply = SyncEnvelope {
                                    kind: PROBE_PONG_KIND.to_owned(),
                                    revision: 1,
                                    body: serde_json::to_string(&pong).unwrap(),
                                };
                                let _ = write_envelope_frame_with_limit(
                                    &mut send,
                                    &reply,
                                    MAX_PROBE_ENVELOPE_BYTES,
                                )
                                .await;
                                let _ = send.finish();

                                // After probe completes, push PC clipboard item to mobile!
                                let pc_push = pc_item.clone();
                                let cp = conn_push.clone();
                                let asrv = Arc::clone(&ack_srv);
                                tokio::spawn(async move {
                                    tokio::time::sleep(Duration::from_millis(60)).await;
                                    if let Ok((mut ps, mut pr)) = cp.open_bi().await {
                                        let push_env = SyncEnvelope {
                                            kind: CLIPBOARD_SYNC_KIND.to_owned(),
                                            revision: 1,
                                            body: serde_json::to_string(&pc_push).unwrap(),
                                        };
                                        let _ = write_envelope_frame_with_limit(
                                            &mut ps,
                                            &push_env,
                                            MAX_CLIPBOARD_ENVELOPE_BYTES,
                                        )
                                        .await;
                                        let _ = ps.finish();
                                        if let Ok(ack) = read_envelope_frame(
                                            &mut pr,
                                            MAX_PROBE_ENVELOPE_BYTES,
                                        )
                                        .await
                                        {
                                            asrv.lock().unwrap().push(ack.kind);
                                        }
                                    }
                                });
                            }
                            CLIPBOARD_SYNC_KIND => {
                                let item: ClipboardSyncItemV1 =
                                    serde_json::from_str(&env.body).unwrap();
                                assert!(item.validate().is_ok());
                                recv_srv.lock().unwrap().push(item.text.clone());
                                let _ = write_envelope_frame_with_limit(
                                    &mut send,
                                    &SyncEnvelope {
                                        kind: CLIPBOARD_ACK_KIND.to_owned(),
                                        revision: 1,
                                        body: r#"{"accepted":true}"#.to_owned(),
                                    },
                                    MAX_PROBE_ENVELOPE_BYTES,
                                )
                                .await;
                                let _ = send.finish();
                            }
                            CLIPBOARD_LATEST_KIND => {
                                let req: ClipboardSyncLatestReqV1 =
                                    serde_json::from_str(&env.body).unwrap();
                                let reply = if req.last_seen_sha384_hex == pc_item_latest.sha384_hex
                                {
                                    SyncEnvelope {
                                        kind: CLIPBOARD_EMPTY_KIND.to_owned(),
                                        revision: 1,
                                        body: "{}".to_owned(),
                                    }
                                } else {
                                    SyncEnvelope {
                                        kind: CLIPBOARD_SYNC_KIND.to_owned(),
                                        revision: 1,
                                        body: serde_json::to_string(&pc_item_latest).unwrap(),
                                    }
                                };
                                let _ = write_envelope_frame_with_limit(
                                    &mut send,
                                    &reply,
                                    MAX_CLIPBOARD_ENVELOPE_BYTES,
                                )
                                .await;
                                let _ = send.finish();
                            }
                            _ => {}
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(120)).await;
                }
                server.close();
            });
        });

        let pc_addr = addr_rx.recv().unwrap();
        let blob = DeviceCredentialsBlob {
            version: 1,
            device_id: [0x77; 16],
            mldsa87_seed: *mobile_id.seed(),
            hub_base_url: DEFAULT_HUB_BASE_URL.to_owned(),
            device_token: None,
            mdns_secret: None,
            revoked_peer_ids: Vec::new(),
            revoked_pubkey_sha384: Vec::new(),
            trusted_peers: vec![TrustedPeer {
                device_id: [0x88; 16],
                device_name: "Win11-Workstation".to_owned(),
                platform: PlatformKind::Windows,
                can_serve_compute: true,
                mldsa87_pubkey: pc_id.public_key_bytes().to_vec(),
                pubkey_sha384: pc_id.fingerprint_sha384().to_vec(),
                mdns_secret: None,
                hub_only: false,
            }],
        };

        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        // Default must be false!
        assert!(!session.is_clipboard_sync_enabled());
        session
            .configure_p2p_peer(blob.to_json_bytes().unwrap(), pc_addr.to_string())
            .unwrap();
        // Enable opt-in BEFORE connecting so the PC push is accepted.
        session.set_clipboard_sync_enabled(true);
        assert!(session.wakeup_peer());

        // Password field must NEVER push or pull.
        assert!(
            !session
                .push_clipboard_text_to_peer(
                    InputFieldClass::Password,
                    "Pixel".to_owned(),
                    "secret-pwd".to_owned(),
                )
                .unwrap()
        );
        assert!(
            session
                .pull_latest_clipboard_from_peer(InputFieldClass::Password, String::new())
                .unwrap()
                .is_none()
        );

        // Normal field pushes to PC & pulls latest from PC.
        assert!(
            session
                .push_clipboard_text_to_peer(
                    InputFieldClass::Normal,
                    "Pixel".to_owned(),
                    "手机复制内容".to_owned(),
                )
                .unwrap()
        );
        let latest = session
            .pull_latest_clipboard_from_peer(InputFieldClass::Normal, String::new())
            .unwrap()
            .expect("latest item");
        assert_eq!(latest.text, "电脑端推送文本");

        // Wait briefly for the live PC -> mobile push to land in incoming queue.
        let mut received = Vec::new();
        for _ in 0..40 {
            received = session.take_incoming_clipboard_items();
            if !received.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].text, "电脑端推送文本");
        assert_eq!(received[0].origin_device_name, "Win11-Workstation");

        session.sleep_p2p();
        drop(session);
        srv_handle.join().unwrap();

        assert_eq!(*received_from_mobile.lock().unwrap(), vec!["手机复制内容"]);
        assert_eq!(*push_ack_kinds.lock().unwrap(), vec![CLIPBOARD_ACK_KIND]);
    }

    #[test]
    fn traditional_output_converts_local_t9_and_next_word_while_learning_stays_simplified() {
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        assert!(!session.is_traditional_output());
        assert_eq!(convert_script_display("头发".to_owned(), true), "頭髮");
        assert_eq!(convert_script_display("头发".to_owned(), false), "头发");
        assert_eq!(convert_script_to_simplified("頭髮".to_owned()), "头发");

        // Simplified baseline
        let simp = session
            .decode_local("manong".to_owned(), String::new(), 8)
            .expect("decode simplified");
        assert_eq!(simp.candidates[0].text, "码农");

        // Enable Traditional output
        session.set_traditional_output(true);
        assert!(session.is_traditional_output());

        let trad = session
            .decode_local("manong".to_owned(), "當".to_owned(), 8)
            .expect("decode traditional");
        assert_eq!(trad.candidates[0].text, "碼農");

        // T9 decode also converts to Traditional
        let t9 = session
            .decode_t9(Vec::new(), "626664".to_owned(), String::new(), 8)
            .expect("t9 traditional");
        assert!(
            t9.candidates.iter().any(|c| c.text == "碼農"),
            "expected 碼農 in T9 candidates: {:?}",
            t9.candidates
        );

        // Recording a Traditional bigram normalizes to Simplified internally and recalls in both modes
        assert!(session.record_next_word_pair(
            InputFieldClass::Normal,
            "碼農".to_owned(),
            "輸入法".to_owned(),
        ));
        let next_trad = session.predict_next_words_local(
            InputFieldClass::Normal,
            "當碼農".to_owned(),
            String::new(),
            "碼農".to_owned(),
            8,
        );
        assert!(
            next_trad.iter().any(|c| c.text == "輸入法"),
            "expected 輸入法 in traditional next-word predictions: {next_trad:?}"
        );

        // Switch back to Simplified: previously learned Traditional pair still recalls as Simplified!
        session.set_traditional_output(false);
        let next_simp = session.predict_next_words_local(
            InputFieldClass::Normal,
            "当码农".to_owned(),
            String::new(),
            "码农".to_owned(),
            8,
        );
        assert!(
            next_simp.iter().any(|c| c.text == "输入法"),
            "expected 输入法 in simplified next-word predictions: {next_simp:?}"
        );

        // Remote rank request normalizes Traditional candidates & context to Simplified on wire
        let collab = MobileImeSession::new(RunMode::SmartCollaborative).expect("collab");
        let gen = collab.next_generation(1);
        let frame_bytes = collab
            .prepare_remote_rank_request(
                InputFieldClass::Normal,
                1,
                gen,
                "ma nong".to_owned(),
                "當".to_owned(),
                vec!["碼農".to_owned(), "馬農".to_owned()],
            )
            .expect("rank request")
            .expect("frame bytes");
        let payload = RankRequestPayload::decode(&frame_bytes[HEADER_BYTES..]).expect("decode payload");
        assert_eq!(payload.left_context, "当");
        assert_eq!(payload.candidates[0].text, "码农");
        assert_eq!(payload.candidates[1].text, "马农");
    }

    #[test]
    fn fuzzy_pinyin_toggles_initials_and_finals_and_resets_decoder() {
        let session = MobileImeSession::new(RunMode::LocalOnly).expect("session");
        assert!(!session.is_fuzzy_initials());
        assert!(!session.is_fuzzy_finals());

        // With fuzzy off, `lihao` (l vs n, non-neighbor) should not recall `你好`
        // and `bengdi` (eng vs en) should not recall `本地`.
        let strict_i = session
            .decode_local("lihao".to_owned(), String::new(), 8)
            .expect("strict initial");
        assert!(
            strict_i.candidates.iter().all(|c| c.text != "你好"),
            "strict mode should not fuzzy-match lihao -> 你好: {:?}",
            strict_i.candidates
        );
        let strict_f = session
            .decode_local("bengdi".to_owned(), String::new(), 8)
            .expect("strict final");
        assert!(
            strict_f.candidates.iter().all(|c| c.text != "本地"),
            "strict mode should not fuzzy-match bengdi -> 本地: {:?}",
            strict_f.candidates
        );

        // Enable fuzzy initials only
        session.set_fuzzy_pinyin(true, false);
        assert!(session.is_fuzzy_initials());
        assert!(!session.is_fuzzy_finals());
        let fuzzy_i = session
            .decode_local("lihao".to_owned(), String::new(), 8)
            .expect("fuzzy initial");
        assert!(
            fuzzy_i.candidates.iter().any(|c| c.text == "你好"),
            "fuzzy initials should match lihao -> 你好: {:?}",
            fuzzy_i.candidates
        );

        // Enable fuzzy finals
        session.set_fuzzy_pinyin(false, true);
        assert!(!session.is_fuzzy_initials());
        assert!(session.is_fuzzy_finals());
        let fuzzy_f = session
            .decode_local("bengdi".to_owned(), String::new(), 8)
            .expect("fuzzy final");
        assert!(
            fuzzy_f.candidates.iter().any(|c| c.text == "本地"),
            "fuzzy finals should match bengdi -> 本地: {:?}",
            fuzzy_f.candidates
        );

        // Disable both: decoder resets cleanly and strict mode returns
        session.set_fuzzy_pinyin(false, false);
        let strict_again = session
            .decode_local("lihao".to_owned(), String::new(), 8)
            .expect("strict again");
        assert!(
            strict_again.candidates.iter().all(|c| c.text != "你好"),
            "disabling fuzzy must restore strict matching: {:?}",
            strict_again.candidates
        );

        // Regression test: when a rare exact word (`宗文`) coexists with a high-frequency fuzzy
        // word (`中文`) in a full lexicon, `decode_local` must NOT drop `中文` inside `rank_and_format`.
        let tmp_dir = std::env::temp_dir().join(format!(
            "cnime-ffi-fuzzy-exact-{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let lex_path = tmp_dir.join("fuzzy.lexicon");
        let entries = vec![
            SourceEntry { term: "宗".into(), pinyin: "zong".into(), weight: 500.0 },
            SourceEntry { term: "文".into(), pinyin: "wen".into(), weight: 5000.0 },
            SourceEntry { term: "宗文".into(), pinyin: "zong wen".into(), weight: 20.0 },
            SourceEntry { term: "中".into(), pinyin: "zhong".into(), weight: 20_000.0 },
            SourceEntry { term: "中文".into(), pinyin: "zhong wen".into(), weight: 80_000.0 },
        ];
        std::fs::write(&lex_path, encode(&entries).expect("encode")).expect("write lex");
        session
            .load_lexicon_files(lex_path.to_string_lossy().into_owned(), None)
            .expect("load lex");
        let _ = std::fs::remove_dir_all(&tmp_dir);

        // Strict mode stays on `宗文`
        session.set_fuzzy_pinyin(false, false);
        let strict_zw = session
            .decode_local("zongwen".to_owned(), String::new(), 8)
            .expect("strict zongwen");
        assert_eq!(strict_zw.candidates[0].text, "宗文");
        assert!(strict_zw.candidates.iter().all(|c| c.text != "中文"));

        // Fuzzy initials opted in recalls `中文` at Top-1 even though `宗文` exists!
        session.set_fuzzy_pinyin(true, false);
        let fuzzy_zw = session
            .decode_local("zongwen".to_owned(), String::new(), 8)
            .expect("fuzzy zongwen");
        assert_eq!(
            fuzzy_zw.candidates[0].text, "中文",
            "expected 中文 at Top-1 over rare exact 宗文: {:?}",
            fuzzy_zw.candidates
        );
        assert!(
            fuzzy_zw.candidates.iter().any(|c| c.text == "宗文"),
            "exact 宗文 should remain reachable: {:?}",
            fuzzy_zw.candidates
        );
    }

    #[test]
    fn mobile_revocation_hub_eviction_and_active_conn_cutoff() {
        let mob_id = MlDsa87Identity::generate().unwrap();
        let qr_pc = MlDsa87Identity::generate().unwrap();
        let hub_pc = MlDsa87Identity::generate().unwrap();
        let evil_pc = MlDsa87Identity::generate().unwrap();
        let rev_pc = MlDsa87Identity::generate().unwrap();

        let mut blob = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        let qr_uuid = [0x11; 16];
        let hub_uuid = [0x22; 16];
        let rev_uuid = [0x33; 16];
        blob.trusted_peers.push(TrustedPeer {
            device_id: qr_uuid,
            device_name: "QR-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: qr_pc.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: qr_pc.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
        });
        blob.trusted_peers.push(TrustedPeer {
            device_id: hub_uuid,
            device_name: "Hub-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: hub_pc.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: hub_pc.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: true,
        });
        blob.trusted_peers.push(TrustedPeer {
            device_id: rev_uuid,
            device_name: "Rev-PC".to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: rev_pc.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: rev_pc.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only: false,
        });

        // Removing rev_pc records both device_id AND pubkey_sha384.
        let updated_json = remove_trusted_peer(blob.to_json_bytes().unwrap(), encode_hex(&rev_uuid)).unwrap();
        let updated = DeviceCredentialsBlob::from_json_bytes(&updated_json).unwrap();
        assert!(updated.is_peer_revoked(&rev_uuid, &[0; SHA384_BYTES]));
        assert!(updated.is_peer_revoked(&[0; 16], &rev_pc.fingerprint_sha384()));

        // Reconcile against Hub returning:
        // - revoked pubkey under a fresh device_id -> skipped!
        // - attacker key colliding with QR-PC device_id -> skipped!
        // - hub_pc omitted -> evicted!
        let make_entry = |id: [u8; 16], name: &str, kp: &MlDsa87Identity| HubPeerEntry {
            device_id: id,
            device_name: name.to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            online: true,
            lan_addrs: Vec::new(),
            ipv6_addrs: Vec::new(),
            stun_ipv4: None,
            infer_benchmark_ms: 4,
            on_ac_power: true,
            trusted_peer: TrustedPeer {
                device_id: id,
                device_name: name.to_owned(),
                platform: PlatformKind::Windows,
                can_serve_compute: true,
                pubkey_sha384: kp.fingerprint_sha384().to_vec(),
                mldsa87_pubkey: kp.public_key_bytes().to_vec(),
                mdns_secret: None,
                hub_only: true,
            },
        };
        let rev_ids: HashSet<[u8; 16]> = updated.revoked_peer_ids.iter().copied().collect();
        let rev_shas: HashSet<[u8; SHA384_BYTES]> = updated
            .revoked_pubkey_sha384
            .iter()
            .filter_map(|v| <[u8; SHA384_BYTES]>::try_from(v.as_slice()).ok())
            .collect();
        let local_pinned = vec![qr_pc.public_key_array()];
        let local_meta = vec![(qr_pc.fingerprint_sha384(), qr_uuid, "QR-PC".to_owned())];

        let rec = reconcile_hub_peers(
            [0x99; 16],
            &[
                make_entry([0x44; 16], "Rev-Reborn", &rev_pc),
                make_entry(qr_uuid, "Evil-QR-Overwrite", &evil_pc),
            ],
            &rev_ids,
            &rev_shas,
            &local_pinned,
            &local_meta,
        );
        assert!(rec.active_hub_peers.is_empty());
        assert_eq!(rec.pinned_pubkeys, vec![qr_pc.public_key_array()]);

        // Stale primary_lan + extra_lan must NOT starve online Hub peers.
        let stale_p = "10.0.0.1:41890".parse().unwrap();
        let stale_e = vec![
            "10.0.0.2:41890".parse().unwrap(),
            "10.0.0.3:41890".parse().unwrap(),
        ];
        let mut online1 = make_entry([0x51; 16], "Hub1", &hub_pc);
        online1.lan_addrs = vec!["192.168.1.10:41890".to_owned()];
        let mut online2 = make_entry([0x52; 16], "Hub2", &evil_pc);
        online2.lan_addrs = vec!["192.168.1.20:41890".to_owned()];
        let targets = build_dial_targets(Some(stale_p), &stale_e, Some(&[online1, online2]));
        assert_eq!(targets.len(), 3);
        assert!(targets.iter().any(|t| t.device_id == Some([0x51; 16])));
        assert!(targets.iter().any(|t| t.device_id == Some([0x52; 16])));

        // Live `elect_and_connect` against a loopback Hub that omits `hub_pc` must close the
        // currently active connection to `hub_pc` with `peer-revoked`.
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let hub_url = format!("http://{}", listener.local_addr().unwrap());
        let hub_srv = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = read_mock_http_request(&mut stream);
                let body = r#"{"self_device_id":"99999999-9999-9999-9999-999999999999","peers":[]}"#;
                write_mock_http_response(&mut stream, "200 OK", body);
            }
        });

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &hub_pc,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let srv_addr = server.local_addr().unwrap();

        let mut cfg_blob = updated;
        cfg_blob.hub_base_url = hub_url;
        cfg_blob.device_token = Some([0x55; DEVICE_TOKEN_BYTES]);
        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session
            .configure_p2p_peer(cfg_blob.to_json_bytes().unwrap(), srv_addr.to_string())
            .unwrap();
        let conn = {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            // Pretend we connected while Hub still listed hub_pc (populate cache to connect first).
            let cached_entry = make_entry(hub_uuid, "Hub-PC", &hub_pc);
            st.cached_hub_peers = Some((Instant::now(), vec![cached_entry]));
            st.elect_and_connect(true).unwrap()
        };
        assert!(conn.close_reason().is_none());
        // Invalidate cache so next `elect_and_connect` fetches empty Hub peer list -> evicts hub_pc!
        {
            let mut slot = session.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_hub_peers = None;
            let _ = st.elect_and_connect(true);
            assert!(st.conn.is_none());
            assert!(
                !st.trust_state
                    .lock()
                    .unwrap()
                    .pinned_pubkeys
                    .contains(&hub_pc.public_key_array())
            );
        }
        assert!(conn.close_reason().is_some());
        server.close();
        drop(rt);
        let _ = hub_srv.join();
    }

    #[test]
    fn respond_pending_lua_proposal_keeps_slot_when_invalid_and_rejects_bidi() {
        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        let bad_bidi = "function on_candidates(ctx, list) return list end -- \u{202E}x";
        let sha = encode_hex(&sha384_bytes(bad_bidi.as_bytes()));
        *session.pending_lua.lock().unwrap() = Some(PendingLuaProposalFfi {
            from_device_name: "PC".to_owned(),
            sha384_hex: sha.clone(),
            script: bad_bidi.to_owned(),
        });
        assert!(session.respond_pending_lua_proposal(true, sha.clone()).is_none());
        // Slot must remain intact when validation fails before removal.
        assert!(session.peek_pending_lua_proposal().is_some());
        // Rejecting explicitly clears the slot.
        assert!(session.respond_pending_lua_proposal(false, sha).is_none());
        assert!(session.peek_pending_lua_proposal().is_none());

        assert!(!is_punch_candidate_ip_allowed("127.0.0.1".parse().unwrap()));
        assert!(!is_punch_candidate_ip_allowed("169.254.1.2".parse().unwrap()));
        assert!(!is_punch_candidate_ip_allowed("fe80::1".parse().unwrap()));
        assert!(is_punch_candidate_ip_allowed("192.168.1.50".parse().unwrap()));
        assert!(is_punch_candidate_ip_allowed("2001:db8::5".parse().unwrap()));
    }

    fn read_mock_http_request(stream: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut raw = Vec::with_capacity(4096);
        let mut chunk = [0_u8; 4096];
        let mut expected_total: Option<usize> = None;
        let mut chunked_body_start: Option<usize> = None;
        loop {
            if let Some(target) = expected_total {
                if raw.len() >= target {
                    break;
                }
            }
            if let Some(start) = chunked_body_start {
                if raw[start..].windows(5).any(|w| w == b"0\r\n\r\n") {
                    break;
                }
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
            if expected_total.is_none() && chunked_body_start.is_none() {
                if let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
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
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    fn write_mock_http_response(stream: &mut std::net::TcpStream, status: &str, body: &str) {
        use std::io::{Read, Write};
        let resp = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes());
        let _ = stream.flush();
        let _ = stream.shutdown(std::net::Shutdown::Write);
        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
        let mut drain = [0_u8; 64];
        while matches!(stream.read(&mut drain), Ok(n) if n > 0) {}
    }

    #[test]
    fn hub_401_unauthorized_in_get_peers_and_request_punch_evicts_hub_only_preserves_qr_and_emits_token_sha384() {
        use std::net::{TcpListener, UdpSocket};

        let make_peer = |id: [u8; 16], name: &str, kp: &MlDsa87Identity, hub_only: bool| TrustedPeer {
            device_id: id,
            device_name: name.to_owned(),
            platform: PlatformKind::Windows,
            can_serve_compute: true,
            pubkey_sha384: kp.fingerprint_sha384().to_vec(),
            mldsa87_pubkey: kp.public_key_bytes().to_vec(),
            mdns_secret: None,
            hub_only,
        };
        let make_entry = |id: [u8; 16], name: &str, kp: &MlDsa87Identity, lan: Vec<String>, stun: Option<String>| {
            HubPeerEntry {
                device_id: id,
                device_name: name.to_owned(),
                platform: PlatformKind::Windows,
                can_serve_compute: true,
                online: true,
                lan_addrs: lan,
                ipv6_addrs: Vec::new(),
                stun_ipv4: stun,
                infer_benchmark_ms: 4,
                on_ac_power: true,
                trusted_peer: make_peer(id, name, kp, true),
            }
        };

        let spawn_401_hub = |expected_path: &'static str| {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base_url = format!("http://{}", listener.local_addr().unwrap());
            let hit = Arc::new(AtomicBool::new(false));
            let hit_srv = Arc::clone(&hit);
            let done = Arc::new(AtomicBool::new(false));
            let done_srv = Arc::clone(&done);
            let handle = std::thread::spawn(move || {
                listener.set_nonblocking(true).unwrap();
                let deadline = Instant::now() + Duration::from_secs(5);
                while !done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let req = read_mock_http_request(&mut stream);
                            if req.contains(expected_path) {
                                hit_srv.store(true, Ordering::Release);
                            }
                            let body = r#"{"error":{"code":"unauthorized","message":"token revoked"}}"#;
                            write_mock_http_response(&mut stream, "401 Unauthorized", body);
                        }
                        Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            (base_url, hit, done, handle)
        };

        let mob_id = MlDsa87Identity::generate().unwrap();
        let qr_pc = MlDsa87Identity::generate().unwrap();
        let hub_pc = MlDsa87Identity::generate().unwrap();
        let qr_uuid = [0x11; 16];
        let hub_uuid = [0x22; 16];
        let token = [0x7A; DEVICE_TOKEN_BYTES];
        let other_token = [0x9B; DEVICE_TOKEN_BYTES];
        let expected_sha_hex = encode_hex(&sha384_bytes(&token));

        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let server = {
            let _g = rt.enter();
            ime_p2p_quic::P2pServer::bind(
                SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                &hub_pc,
                TrustPolicy::PinnedPubkeys(vec![mob_id.public_key_array()]),
            )
            .unwrap()
        };
        let srv_addr = server.local_addr().unwrap();

        // Case A: HTTP 401 from `get_peers`.
        let (hub_url_peers, hit_peers, done_peers, srv_peers) = spawn_401_hub("/api/v1/ime/peers");
        let mut blob_a = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob_a.hub_base_url = hub_url_peers;
        blob_a.device_token = Some(token);
        blob_a.trusted_peers.push(make_peer(qr_uuid, "QR-PC", &qr_pc, false));
        blob_a.trusted_peers.push(make_peer(hub_uuid, "Hub-PC", &hub_pc, true));
        let creds_a_json = blob_a.to_json_bytes().unwrap();

        let session_a = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session_a
            .configure_p2p_peer(creds_a_json.clone(), String::new())
            .unwrap();
        let active_conn_a = {
            let mut slot = session_a.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_hub_peers = Some((
                Instant::now(),
                vec![make_entry(hub_uuid, "Hub-PC", &hub_pc, vec![srv_addr.to_string()], None)],
            ));
            st.elect_and_connect(true).unwrap()
        };
        assert!(active_conn_a.close_reason().is_none());
        {
            let mut slot = session_a.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_hub_peers = None;
            assert!(st.elect_and_connect(true).is_err());
            assert!(st.device_token.is_none());
            assert!(st.hub_client.is_none());
            assert!(st.cached_hub_peers.is_none());
            assert!(st.conn.is_none());
            let pinned = st.trust_state.lock().unwrap().pinned_pubkeys.clone();
            assert_eq!(pinned, vec![qr_pc.public_key_array()]);
            assert_eq!(st.trusted_meta.len(), 1);
            assert_eq!(st.trusted_meta[0].1, qr_uuid);
        }
        assert!(hit_peers.load(Ordering::Acquire));
        assert!(active_conn_a.close_reason().is_some());
        assert_eq!(
            session_a.take_hub_unauthorized_token_sha384(),
            Some(expected_sha_hex.clone())
        );
        assert!(session_a.take_hub_unauthorized_token_sha384().is_none());
        done_peers.store(true, Ordering::Release);
        let _ = srv_peers.join();

        // Verify `unlink_hub_account_if_token_sha384_matches` protects rebound tokens and clears matches.
        let mut rebound_blob = blob_a.clone();
        rebound_blob.device_token = Some(other_token);
        let rebound_json = rebound_blob.to_json_bytes().unwrap();
        assert!(
            unlink_hub_account_if_token_sha384_matches(rebound_json, expected_sha_hex.clone())
                .unwrap()
                .is_none()
        );
        let unlinked_json = unlink_hub_account_if_token_sha384_matches(
            creds_a_json,
            expected_sha_hex.to_ascii_uppercase(),
        )
        .unwrap()
        .expect("matching token digest must unlink");
        let unlinked_blob = DeviceCredentialsBlob::from_json_bytes(&unlinked_json).unwrap();
        assert!(unlinked_blob.device_token.is_none());
        assert_eq!(unlinked_blob.trusted_peers.len(), 1);
        assert_eq!(unlinked_blob.trusted_peers[0].device_id, qr_uuid);

        // Case B: HTTP 401 from `request_punch`.
        let stun_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let stun_addr = stun_sock.local_addr().unwrap();
        let stun_done = Arc::new(AtomicBool::new(false));
        let stun_done_srv = Arc::clone(&stun_done);
        let stun_srv = std::thread::spawn(move || {
            stun_sock.set_nonblocking(true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut pkt = [0_u8; 128];
            while !stun_done_srv.load(Ordering::Acquire) && Instant::now() < deadline {
                match stun_sock.recv_from(&mut pkt) {
                    Ok((n, from)) if n == ime_p2p_quic::STUN_REQ_BYTES => {
                        let mut tx_id = [0_u8; 16];
                        tx_id.copy_from_slice(&pkt[8..24]);
                        let resp = ime_p2p_quic::encode_probe_response(from, tx_id);
                        let _ = stun_sock.send_to(&resp, from);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    _ => {}
                }
            }
        });
        let dead_udp = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let (hub_url_punch, hit_punch, done_punch, srv_punch) = spawn_401_hub("/api/v1/ime/punch");
        let mut blob_b = DeviceCredentialsBlob::new_unlinked([0x01; 16], &mob_id);
        blob_b.hub_base_url = hub_url_punch;
        blob_b.device_token = Some(token);
        blob_b.trusted_peers.push(make_peer(qr_uuid, "QR-PC", &qr_pc, false));
        blob_b.trusted_peers.push(make_peer(hub_uuid, "Hub-PC", &hub_pc, true));
        let session_b = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        session_b
            .configure_p2p_peer(blob_b.to_json_bytes().unwrap(), String::new())
            .unwrap();
        let active_conn_b = {
            let mut slot = session_b.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            st.cached_hub_peers = Some((
                Instant::now(),
                vec![make_entry(hub_uuid, "Hub-PC", &hub_pc, vec![srv_addr.to_string()], None)],
            ));
            st.elect_and_connect(true).unwrap()
        };
        assert!(active_conn_b.close_reason().is_none());
        {
            let mut slot = session_b.p2p.lock().unwrap();
            let st = slot.as_mut().unwrap();
            // Switch cached entry to STUN-only so `dial_single_target` calls `request_punch`.
            st.cached_hub_peers = Some((
                Instant::now(),
                vec![make_entry(
                    hub_uuid,
                    "Hub-PC",
                    &hub_pc,
                    Vec::new(),
                    Some(dead_udp.to_string()),
                )],
            ));
            assert!(st.elect_and_connect_with_stun(true, Some(stun_addr)).is_err());
            assert!(st.device_token.is_none());
            assert!(st.hub_client.is_none());
            assert!(st.cached_hub_peers.is_none());
            assert!(st.conn.is_none());
            let pinned = st.trust_state.lock().unwrap().pinned_pubkeys.clone();
            assert_eq!(pinned, vec![qr_pc.public_key_array()]);
            assert_eq!(st.trusted_meta.len(), 1);
            assert_eq!(st.trusted_meta[0].1, qr_uuid);
        }
        assert!(hit_punch.load(Ordering::Acquire));
        assert!(active_conn_b.close_reason().is_some());
        assert_eq!(
            session_b.take_hub_unauthorized_token_sha384(),
            Some(expected_sha_hex)
        );
        done_punch.store(true, Ordering::Release);
        stun_done.store(true, Ordering::Release);
        let _ = srv_punch.join();
        let _ = stun_srv.join();

        server.close();
        drop(rt);
    }

    #[test]
    fn respond_pending_lua_proposal_atomically_loads_vm_and_preserves_defaults_on_error() {
        let session = MobileImeSession::new(RunMode::SmartCollaborative).unwrap();
        let default_res = session
            .apply_local_rules("rq".to_owned(), String::new(), vec!["日期".to_owned()])
            .unwrap();
        assert_eq!(default_res[0].tag, "lua");

        // Syntactically valid script that fails at runtime (`error(...)`):
        // must keep proposal slot intact AND preserve built-in default `on_candidates`.
        let runtime_fail = "error('boom')";
        let fail_sha = encode_hex(&sha384_bytes(runtime_fail.as_bytes()));
        *session.pending_lua.lock().unwrap() = Some(PendingLuaProposalFfi {
            from_device_name: "PC".to_owned(),
            sha384_hex: fail_sha.clone(),
            script: runtime_fail.to_owned(),
        });
        assert!(session.respond_pending_lua_proposal(true, fail_sha).is_none());
        assert!(session.peek_pending_lua_proposal().is_some());
        assert!(session.accepted_lua_script.lock().unwrap().is_none());
        let still_default = session
            .apply_local_rules("rq".to_owned(), String::new(), vec!["日期".to_owned()])
            .unwrap();
        assert_eq!(still_default[0].tag, "lua");

        // `reload_lua_script` must also reject BiDi/control characters without disturbing defaults.
        let bidi = "function on_candidates(ctx, list) return list end -- \u{202E}evil";
        assert!(session.reload_lua_script(bidi.to_owned()).is_err());
        let still_default_2 = session
            .apply_local_rules("rq".to_owned(), String::new(), vec!["日期".to_owned()])
            .unwrap();
        assert_eq!(still_default_2[0].tag, "lua");

        // Valid script atomically reloads VM, consumes proposal slot, and updates accepted script.
        let good = "function on_candidates(ctx, list) return {{text='ATOMIC', tag='custom', pin=true}} end";
        let good_sha = encode_hex(&sha384_bytes(good.as_bytes()));
        *session.pending_lua.lock().unwrap() = Some(PendingLuaProposalFfi {
            from_device_name: "PC".to_owned(),
            sha384_hex: good_sha.clone(),
            script: good.to_owned(),
        });
        assert_eq!(
            session.respond_pending_lua_proposal(true, good_sha),
            Some(good.to_owned())
        );
        assert!(session.peek_pending_lua_proposal().is_none());
        assert_eq!(
            session.accepted_lua_script.lock().unwrap().as_deref(),
            Some(good)
        );
        let applied = session
            .apply_local_rules("rq".to_owned(), String::new(), vec!["日期".to_owned()])
            .unwrap();
        assert_eq!(applied[0].text, "ATOMIC");
        assert_eq!(applied[0].tag, "custom");
    }
}
